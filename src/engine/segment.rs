//! A segment: an immutable part of an index that holds its documents' built word index, so a
//! process loads it without reading every document's text again.
//!
//! A segment is two files:
//!
//! - `{id}.idx`: the magic bytes, the format version, and tagged sections, then a CRC-32 of
//!   everything before it. A reader skips a section whose tag it doesn't know, so a later version
//!   can add one. The sections are the schema, the keys, the versions, the word index, one
//!   column of values for each filterable or sortable field, each word's positions, and, for a
//!   model with embeddings, each document's embedding as 8-bit codes.
//! - `{id}.docs`: every document's marked fields as JSON, in blocks of 1,024 compressed with LZ4,
//!   without its embedding, which the `.idx` file holds.
//!   A process reads it only to build the segment again after the model's marks change, or to
//!   merge segments, one block at a time.

use std::sync::Arc;

use laravel::search::Index;
use laravel::storage::Bytes;
use laravel::stream::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use ulid::Ulid;

use super::codec::{Reader, Writer, corrupt, crc32, crc32_extend};
use super::collection::Entry;
use super::column::Column;
use super::text::{TOKENIZER, TextIndex};
use super::vector::Vectors;

const MAGIC: &[u8; 8] = b"LEXICON\0";

/// The version of the `.idx` layout. A reader refuses a newer major layout.
const FORMAT: u16 = 1;

const SCHEMA: u8 = 1;
const KEYS: u8 = 2;
const VERSIONS: u8 = 3;
const TEXT: u8 = 4;
const COLUMNS: u8 = 5;
const VECTORS: u8 = 6;
/// Each word's positions, for phrases. Lexicon 0.2 skips it.
const POSITIONS: u8 = 7;

/// What a segment is built for: the fields a search matches as text, in order, the fields it
/// filters or orders by, and the dimensions of the model's embeddings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Schema {
    pub text: Vec<String>,
    pub columns: Vec<String>,
    /// Absent for a model without embeddings, so its segments read as Lexicon 0.1 wrote them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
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
            dimensions: index.dimensions,
        }
    }
}

/// A segment in memory, numbered by slot.
pub(crate) struct Segment {
    pub schema: Schema,
    pub tokenizer: u16,
    pub keys: Column,
    pub versions: Vec<Ulid>,
    /// Whether each slot holds a deletion rather than a document.
    pub deleted: Vec<bool>,
    pub text: TextIndex,
    /// The values of each of the schema's columns, by slot.
    pub columns: Vec<Column>,
    pub vectors: Vectors,
    /// Whether this process built the segment again from its documents, because its file was
    /// built for other marks or another tokenizer, so compaction should rewrite it.
    pub rebuilt: bool,
}

/// Builds a segment one entry at a time, so a merge needn't hold every document at once.
pub(crate) struct Builder {
    schema: Schema,
    keys: Vec<Json>,
    versions: Vec<Ulid>,
    deleted: Vec<bool>,
    text: TextIndex,
    columns: Vec<Vec<Json>>,
    vectors: Vectors,
}

impl Builder {
    pub(crate) fn new(schema: &Schema) -> Self {
        Self {
            schema: schema.clone(),
            keys: Vec::new(),
            versions: Vec::new(),
            deleted: Vec::new(),
            text: TextIndex::sealed(schema.text.clone()),
            columns: vec![Vec::new(); schema.columns.len()],
            vectors: Vectors::new(schema.dimensions),
        }
    }

    /// Add `entry` at the next slot.
    pub(crate) fn push(&mut self, entry: &Entry) {
        let slot = u32::try_from(self.keys.len()).unwrap_or(u32::MAX);
        // A deletion has no text, so the word index never holds its slot...
        if let Some(fields) = &entry.fields {
            self.text.insert(slot, fields);
            if let Some(embedding) = &entry.embedding {
                self.vectors.push(slot, embedding);
            }
        }
        for (column, name) in self.columns.iter_mut().zip(&self.schema.columns) {
            let value = entry
                .fields
                .as_ref()
                .and_then(|fields| fields.get(name))
                .cloned()
                .unwrap_or(Json::Null);
            column.push(value);
        }
        self.keys.push(entry.key.clone());
        self.versions.push(entry.version);
        self.deleted.push(entry.fields.is_none());
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Make room for `rows` more embeddings.
    pub(crate) fn reserve_vectors(&mut self, rows: usize) {
        self.vectors.reserve(rows);
    }

    pub(crate) fn finish(mut self) -> Segment {
        self.text.sort();
        self.text.pack();
        Segment {
            schema: self.schema,
            tokenizer: TOKENIZER,
            keys: Column::new(self.keys),
            versions: self.versions,
            deleted: self.deleted,
            text: self.text,
            columns: self.columns.into_iter().map(Column::new).collect(),
            vectors: self.vectors,
            rebuilt: false,
        }
    }
}

impl Segment {
    /// How many slots the segment holds, documents and deletions.
    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the segment can answer searches of `schema` as it is.
    pub(crate) fn fits(&self, schema: &Schema) -> bool {
        self.tokenizer == TOKENIZER && self.schema == *schema
    }

    /// The `.idx` file, as a stream of chunks, so a merge never holds the whole file beside the
    /// segment it encodes: everything before the vectors comes first, then about a mebibyte of
    /// vectors at a time, then the checksum.
    pub(crate) fn encode(
        self: Arc<Self>,
    ) -> laravel::Result<impl Stream<Item = laravel::Result<Bytes>> + Send + 'static> {
        let mut out = Writer::default();
        out.0.extend_from_slice(MAGIC);
        out.0.extend_from_slice(&FORMAT.to_le_bytes());
        out.0.extend_from_slice(&self.tokenizer.to_le_bytes());

        // Each section's length is five varint bytes, so it can be filled in once the section is
        // written...
        let length = |out: &mut Writer, at: usize, mut length: usize| {
            for byte in &mut out.0[at..at + 5] {
                *byte = (length & 0x7f) as u8 | 0x80;
                length >>= 7;
            }
            out.0[at + 4] &= 0x7f;
        };
        let mut section = |tag: u8, write: &dyn Fn(&mut Writer)| {
            out.0.push(tag);
            let start = out.0.len();
            out.0.extend_from_slice(&[0; 5]);
            write(&mut out);
            let written = out.0.len() - start - 5;
            length(&mut out, start, written);
        };
        let schema = serde_json::to_vec(&self.schema)?;
        section(SCHEMA, &|body| body.0.extend_from_slice(&schema));
        section(KEYS, &|body| {
            body.varint(self.len() as u64);
            for slot in 0..self.len() {
                body.json(&self.keys.get(slot).to_json());
            }
        });
        section(VERSIONS, &|body| {
            for (version, deleted) in self.versions.iter().zip(&self.deleted) {
                body.0.extend_from_slice(&version.0.to_le_bytes());
                body.0.push(u8::from(*deleted));
            }
        });
        section(TEXT, &|body| self.text.encode(body));
        section(POSITIONS, &|body| self.text.encode_positions(body));
        section(COLUMNS, &|body| {
            for column in &self.columns {
                for slot in 0..self.len() {
                    body.json(&column.get(slot).to_json());
                }
            }
        });
        // ...except the vectors', which is counted up front, because their rows follow later.
        let rows = if self.schema.dimensions.is_some() {
            out.0.push(VECTORS);
            let start = out.0.len();
            out.0.extend_from_slice(&[0; 5]);
            length(&mut out, start, self.vectors.encoded_len());
            self.vectors.encode_head(&mut out);
            self.vectors.len()
        } else {
            0
        };

        let mut checksum = crc32_extend(0, &out.0);
        let head = Bytes::from(out.0);
        let per_chunk = ((1 << 20) / (self.vectors.dimensions() + 9)).max(1);
        let mut next = 0;
        let mut finished = false;
        let chunks = std::iter::from_fn(move || {
            if next < rows {
                let end = (next + per_chunk).min(rows);
                let mut out = Writer::default();
                self.vectors.encode_rows(next..end, &mut out);
                checksum = crc32_extend(checksum, &out.0);
                next = end;
                Some(Bytes::from(out.0))
            } else if !finished {
                finished = true;
                Some(Bytes::copy_from_slice(&checksum.to_le_bytes()))
            } else {
                None
            }
        });
        Ok(laravel::stream::iter(
            std::iter::once(head).chain(chunks).map(Ok),
        ))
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

        let (mut schema, mut keys, mut versions, mut text, mut columns, mut vectors) =
            (None, None, None, None, None, None);
        let mut positions = None;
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
                    keys = Some(Column::new(read));
                }
                VERSIONS => versions = Some(section),
                TEXT => text = Some(section),
                COLUMNS => columns = Some(section),
                VECTORS => vectors = Some(section),
                POSITIONS => positions = Some(section),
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
        // A segment of an older tokenizer holds no positions, and is built again...
        if tokenizer >= 2 && positions.is_none() {
            return Err(corrupt());
        }
        let text = TextIndex::decode(schema.text.clone(), &mut text_input, positions)?;
        let mut columns = Vec::with_capacity(schema.columns.len());
        for _ in &schema.columns {
            let mut column = Vec::with_capacity(slots);
            for _ in 0..slots {
                column.push(columns_input.json()?);
            }
            columns.push(Column::new(column));
        }
        let vectors = match vectors {
            Some(mut input) => Vectors::decode(schema.dimensions, &mut input, slots)?,
            None => Vectors::new(schema.dimensions),
        };

        Ok(Self {
            schema,
            tokenizer,
            keys,
            versions,
            deleted,
            text,
            columns,
            vectors,
            rebuilt: false,
        })
    }
}

/// How many entries a block of a `.docs` file holds.
const DOCS_BLOCK: usize = 1024;

/// Writes a `.docs` file: blocks of up to [`DOCS_BLOCK`] entries, each a JSON array compressed
/// with LZ4 and prefixed with its length, so a reader decodes one block at a time.
#[derive(Default)]
pub(crate) struct DocsWriter {
    out: Writer,
    block: Vec<u8>,
    count: usize,
}

impl DocsWriter {
    pub(crate) fn push(&mut self, entry: &Entry) -> laravel::Result<()> {
        self.block.push(if self.count == 0 { b'[' } else { b',' });
        serde_json::to_writer(&mut self.block, entry)?;
        self.count += 1;
        if self.count == DOCS_BLOCK {
            self.end_block();
        }
        Ok(())
    }

    fn end_block(&mut self) {
        if self.count == 0 {
            return;
        }
        self.block.push(b']');
        self.out
            .bytes(&lz4_flex::compress_prepend_size(&self.block));
        self.block.clear();
        self.count = 0;
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.end_block();
        self.out.0
    }
}

/// Call `each` with every entry of a `.docs` file, in slot order.
pub(crate) fn read_docs(
    bytes: &[u8],
    mut each: impl FnMut(Entry) -> laravel::Result<()>,
) -> laravel::Result<()> {
    let mut input = Reader::new(bytes);
    while !input.is_empty() {
        let json = lz4_flex::decompress_size_prepended(input.bytes()?).map_err(|_| corrupt())?;
        let entries: Vec<Entry> = serde_json::from_slice(&json)?;
        for entry in entries {
            each(entry)?;
        }
    }
    Ok(())
}
