//! A segment: an immutable part of an index that holds its documents' built word index, so a
//! process loads it without reading every document's text again.
//!
//! A segment is two files:
//!
//! - `{id}.idx`: the magic bytes, the format version, and tagged sections, then a CRC-32 of
//!   everything before it. A reader skips a section whose tag it doesn't know, so a later version
//!   can add one. The sections are the schema, the keys, the versions, the word index, and one
//!   column of values for each filterable or sortable field.
//! - `{id}.docs`: every document's marked fields as JSON, compressed with LZ4. A process reads it
//!   only to build the segment again after the model's marks change, or to merge segments.

use laravel::search::Index;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use ulid::Ulid;

use super::codec::{Reader, Writer, corrupt, crc32};
use super::collection::Entry;
use super::text::{TOKENIZER, TextIndex};

const MAGIC: &[u8; 8] = b"LEXICON\0";

/// The version of the `.idx` layout. A reader refuses a newer major layout.
const FORMAT: u16 = 1;

const SCHEMA: u8 = 1;
const KEYS: u8 = 2;
const VERSIONS: u8 = 3;
const TEXT: u8 = 4;
const COLUMNS: u8 = 5;

/// What a segment is built for: the fields a search matches as text, in order, and the fields it
/// filters or orders by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Schema {
    pub text: Vec<String>,
    pub columns: Vec<String>,
}

impl Schema {
    /// The schema of the model's marks.
    pub(crate) fn of(index: &Index) -> Self {
        Self {
            text: index
                .fields
                .iter()
                .filter(|field| field.text.is_some())
                .map(|field| field.name.to_owned())
                .collect(),
            columns: index
                .fields
                .iter()
                .filter(|field| field.filter || field.sort)
                .map(|field| field.name.to_owned())
                .collect(),
        }
    }
}

/// A segment in memory, numbered by slot.
pub(crate) struct Segment {
    pub schema: Schema,
    pub tokenizer: u16,
    pub keys: Vec<Json>,
    pub versions: Vec<Ulid>,
    /// Whether each slot holds a deletion rather than a document.
    pub deleted: Vec<bool>,
    pub text: TextIndex,
    /// The values of each of the schema's columns, by slot.
    pub columns: Vec<Vec<Json>>,
}

impl Segment {
    /// A segment of `entries`, built for `schema`.
    pub(crate) fn build(entries: &[Entry], schema: &Schema) -> Self {
        let mut text = TextIndex::new(schema.text.clone());
        let mut columns = vec![Vec::with_capacity(entries.len()); schema.columns.len()];
        for (slot, entry) in entries.iter().enumerate() {
            // A deletion has no text, so the word index never holds its slot...
            if let Some(fields) = &entry.fields {
                text.insert(u32::try_from(slot).unwrap_or(u32::MAX), fields);
            }
            for (column, name) in columns.iter_mut().zip(&schema.columns) {
                let value = entry
                    .fields
                    .as_ref()
                    .and_then(|fields| fields.get(name))
                    .cloned()
                    .unwrap_or(Json::Null);
                column.push(value);
            }
        }
        text.sort();

        Self {
            schema: schema.clone(),
            tokenizer: TOKENIZER,
            keys: entries.iter().map(|entry| entry.key.clone()).collect(),
            versions: entries.iter().map(|entry| entry.version).collect(),
            deleted: entries.iter().map(|entry| entry.fields.is_none()).collect(),
            text,
            columns,
        }
    }

    /// How many slots the segment holds, documents and deletions.
    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the segment can answer searches of `schema` as it is.
    pub(crate) fn fits(&self, schema: &Schema) -> bool {
        self.tokenizer == TOKENIZER && self.schema == *schema
    }

    /// The `.idx` file.
    pub(crate) fn encode(&self) -> laravel::Result<Vec<u8>> {
        let mut out = Writer::default();
        out.0.extend_from_slice(MAGIC);
        out.0.extend_from_slice(&FORMAT.to_le_bytes());
        out.0.extend_from_slice(&self.tokenizer.to_le_bytes());

        let mut section = |tag: u8, write: &dyn Fn(&mut Writer)| {
            let mut body = Writer::default();
            write(&mut body);
            out.0.push(tag);
            out.bytes(&body.0);
        };
        let schema = serde_json::to_vec(&self.schema)?;
        section(SCHEMA, &|body| body.0.extend_from_slice(&schema));
        section(KEYS, &|body| {
            body.varint(self.keys.len() as u64);
            for key in &self.keys {
                body.json(key);
            }
        });
        section(VERSIONS, &|body| {
            for (version, deleted) in self.versions.iter().zip(&self.deleted) {
                body.0.extend_from_slice(&version.0.to_le_bytes());
                body.0.push(u8::from(*deleted));
            }
        });
        section(TEXT, &|body| self.text.encode(body));
        section(COLUMNS, &|body| {
            for column in &self.columns {
                for value in column {
                    body.json(value);
                }
            }
        });

        let checksum = crc32(&out.0);
        out.0.extend_from_slice(&checksum.to_le_bytes());
        Ok(out.0)
    }

    /// Read a `.idx` file.
    pub(crate) fn decode(bytes: &[u8]) -> laravel::Result<Self> {
        let (body, checksum) = bytes.split_last_chunk::<4>().ok_or_else(corrupt)?;
        if crc32(body) != u32::from_le_bytes(*checksum) {
            return Err(corrupt());
        }
        let mut input = Reader::new(body);
        if input.take(8)? != MAGIC {
            return Err(laravel::Error::msg("the file isn't a Lexicon segment"));
        }
        let format = u16::from_le_bytes(input.take(2)?.try_into().map_err(|_| corrupt())?);
        if format > FORMAT {
            return Err(laravel::Error::msg(format!(
                "a Lexicon segment has format {format}, which a newer version of Lexicon wrote; this version \
                 reads format {FORMAT}, so deploy the newer version to every process"
            )));
        }
        let tokenizer = u16::from_le_bytes(input.take(2)?.try_into().map_err(|_| corrupt())?);

        let (mut schema, mut keys, mut versions, mut text, mut columns) =
            (None, None, None, None, None);
        while !input.is_empty() {
            let tag = input.byte()?;
            let body = input.bytes()?;
            let mut section = Reader::new(body);
            match tag {
                SCHEMA => schema = Some(serde_json::from_slice::<Schema>(body)?),
                KEYS => {
                    let count = section.count()?;
                    let mut read = Vec::with_capacity(count);
                    for _ in 0..count {
                        read.push(section.json()?);
                    }
                    keys = Some(read);
                }
                VERSIONS => versions = Some(section),
                TEXT => text = Some(section),
                COLUMNS => columns = Some(section),
                // A section from a later version of the format...
                _ => {}
            }
        }
        let (
            Some(schema),
            Some(keys),
            Some(mut versions_input),
            Some(mut text_input),
            Some(mut columns_input),
        ) = (schema, keys, versions, text, columns)
        else {
            return Err(corrupt());
        };

        let slots = keys.len();
        let mut versions = Vec::with_capacity(slots);
        let mut deleted = Vec::with_capacity(slots);
        for _ in 0..slots {
            let version: [u8; 16] = versions_input.take(16)?.try_into().map_err(|_| corrupt())?;
            versions.push(Ulid(u128::from_le_bytes(version)));
            deleted.push(versions_input.byte()? != 0);
        }
        let text = TextIndex::decode(schema.text.clone(), &mut text_input)?;
        let mut columns = Vec::with_capacity(schema.columns.len());
        for _ in &schema.columns {
            let mut column = Vec::with_capacity(slots);
            for _ in 0..slots {
                column.push(columns_input.json()?);
            }
            columns.push(column);
        }

        Ok(Self {
            schema,
            tokenizer,
            keys,
            versions,
            deleted,
            text,
            columns,
        })
    }
}

/// The `.docs` file of `entries`.
pub(crate) fn encode_docs(entries: &[Entry]) -> laravel::Result<Vec<u8>> {
    Ok(lz4_flex::compress_prepend_size(&serde_json::to_vec(
        entries,
    )?))
}

/// The entries of a `.docs` file.
pub(crate) fn decode_docs(bytes: &[u8]) -> laravel::Result<Vec<Entry>> {
    let json = lz4_flex::decompress_size_prepended(bytes).map_err(|_| corrupt())?;
    Ok(serde_json::from_slice(&json)?)
}
