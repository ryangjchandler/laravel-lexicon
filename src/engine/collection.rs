//! One index's documents in memory: the segments it loaded, a memtable of the writes since, and
//! the search that runs over both.
//!
//! Every write carries a version, a ULID, and each key resolves to its newest copy, wherever it
//! is. A write that arrives late, such as one another process stored a moment before this one,
//! can't replace a newer one, so applying writes in any order, or twice, ends in the same state.

use std::cmp::Ordering;
use std::collections::hash_map::Entry as Slot;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Arc;

use laravel::search::{Filter, Index, Operator, Ranking, Search, Sort};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use ulid::Ulid;

use super::codec::corrupt;
use super::segment::{Schema, Segment};
use super::text::{self, TextIndex};

/// How many results a search returns without `limit`, as the framework's engines do.
const DEFAULT_LIMIT: u64 = 1000;

/// The source number of the memtable, after every segment's.
const MEMTABLE: u32 = u32::MAX;

static NULL: Json = Json::Null;

/// A document as Lexicon stores it: its key, its marked fields, and the version that wrote it.
/// A deleted document keeps its version without fields, so an older write can't bring it back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub version: Ulid,
    pub key: Json,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Map<String, Json>>,
}

/// A change to an index, as one write stores it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Change {
    /// Add or replace these documents.
    Upsert {
        documents: Vec<(Json, Map<String, Json>)>,
    },
    /// Remove the documents with these keys.
    Delete { keys: Vec<Json> },
    /// Remove every document written before this change.
    Flush,
}

/// Where a key's newest copy is: a segment's slot, or the memtable's.
#[derive(Clone, Copy)]
struct Location {
    source: u32,
    slot: u32,
    version: Ulid,
}

/// One index's documents.
pub(crate) struct Collection {
    schema: Schema,
    segments: Vec<Arc<Segment>>,
    /// Whether each slot of each segment holds its key's newest copy.
    live: Vec<Vec<bool>>,
    /// The writes since the segments, one slot per key.
    memtable: Vec<Option<Entry>>,
    free: Vec<u32>,
    text: TextIndex,
    latest: HashMap<String, Location>,
    flushed: Option<Ulid>,
}

/// The identity of a key in the collection: its JSON, so `5` and `"5"` stay apart.
fn id(key: &Json) -> String {
    key.to_string()
}

/// Where a search reads a field it filters or orders by.
#[derive(Clone, Copy)]
enum Field {
    Key,
    Column(usize),
    Missing,
}

/// A document a search reads.
#[derive(Clone, Copy)]
enum Doc<'a> {
    Memtable(&'a Json, &'a Map<String, Json>),
    Segment(&'a Segment, usize),
}

impl<'a> Doc<'a> {
    fn value(&self, field: Field, schema: &'a Schema) -> &'a Json {
        match (*self, field) {
            (Doc::Memtable(key, _), Field::Key) => key,
            (Doc::Memtable(_, fields), Field::Column(column)) => {
                fields.get(&schema.columns[column]).unwrap_or(&NULL)
            }
            (Doc::Segment(segment, slot), Field::Key) => &segment.keys[slot],
            (Doc::Segment(segment, slot), Field::Column(column)) => &segment.columns[column][slot],
            (_, Field::Missing) => &NULL,
        }
    }
}

/// A document that a search found, with the values it orders by.
struct Hit<'a> {
    key: &'a Json,
    score: f32,
    values: Vec<&'a Json>,
    sorts: &'a [Sort],
}

impl Collection {
    /// The documents of `segments`, each key at its newest copy, without those written at or
    /// before `flushed`.
    pub(crate) fn new(schema: Schema, segments: Vec<Arc<Segment>>, flushed: Option<Ulid>) -> Self {
        let mut live: Vec<Vec<bool>> = segments
            .iter()
            .map(|segment| vec![false; segment.len()])
            .collect();
        let mut latest: HashMap<String, Location> =
            HashMap::with_capacity(segments.iter().map(|segment| segment.len()).sum());
        for (source, segment) in segments.iter().enumerate() {
            for (slot, version) in segment.versions.iter().enumerate() {
                if flushed.is_some_and(|flushed| *version <= flushed) {
                    continue;
                }
                let location = Location {
                    source: source as u32,
                    slot: slot as u32,
                    version: *version,
                };
                match latest.entry(id(&segment.keys[slot])) {
                    Slot::Occupied(mut current) => {
                        if current.get().version >= *version {
                            continue;
                        }
                        let older = current.insert(location);
                        live[older.source as usize][older.slot as usize] = false;
                    }
                    Slot::Vacant(vacant) => {
                        vacant.insert(location);
                    }
                }
                live[source][slot] = true;
            }
        }

        Self {
            text: TextIndex::new(schema.text.clone()),
            schema,
            segments,
            live,
            memtable: Vec::new(),
            free: Vec::new(),
            latest,
            flushed,
        }
    }

    /// Whether the collection holds nothing, not even a deletion.
    pub(crate) fn is_empty(&self) -> bool {
        self.latest.is_empty() && self.segments.is_empty() && self.flushed.is_none()
    }

    /// The version at or before which every document is removed, if the index was flushed.
    pub(crate) const fn flushed(&self) -> Option<Ulid> {
        self.flushed
    }

    /// Apply `change`, written at `version`.
    pub(crate) fn apply(&mut self, version: Ulid, change: &Change) {
        match change {
            Change::Upsert { documents } => {
                for (key, fields) in documents {
                    self.put(Entry {
                        version,
                        key: key.clone(),
                        fields: Some(fields.clone()),
                    });
                }
            }
            Change::Delete { keys } => {
                for key in keys {
                    self.put(Entry {
                        version,
                        key: key.clone(),
                        fields: None,
                    });
                }
            }
            Change::Flush => self.flush(version),
        }
    }

    fn put(&mut self, entry: Entry) {
        if self.flushed.is_some_and(|flushed| entry.version <= flushed) {
            return;
        }
        let id = id(&entry.key);
        let slot = match self.latest.get(&id).copied() {
            Some(current) if current.version >= entry.version => return,
            Some(Location {
                source: MEMTABLE,
                slot,
                ..
            }) => {
                self.text.remove(slot);
                slot
            }
            Some(Location { source, slot, .. }) => {
                self.live[source as usize][slot as usize] = false;
                self.allocate()
            }
            None => self.allocate(),
        };
        if let Some(fields) = &entry.fields {
            self.text.insert(slot, fields);
        }
        self.latest.insert(
            id,
            Location {
                source: MEMTABLE,
                slot,
                version: entry.version,
            },
        );
        self.memtable[slot as usize] = Some(entry);
    }

    fn allocate(&mut self) -> u32 {
        self.free.pop().unwrap_or_else(|| {
            self.memtable.push(None);
            u32::try_from(self.memtable.len() - 1)
                .expect("a memtable holds fewer than 4 billion documents")
        })
    }

    fn flush(&mut self, version: Ulid) {
        if self.flushed.is_some_and(|flushed| flushed >= version) {
            return;
        }
        self.flushed = Some(version);
        let Self {
            latest,
            memtable,
            free,
            text,
            live,
            ..
        } = self;
        latest.retain(|_, location| {
            if location.version > version {
                return true;
            }
            if location.source == MEMTABLE {
                text.remove(location.slot);
                memtable[location.slot as usize] = None;
                free.push(location.slot);
            } else {
                live[location.source as usize][location.slot as usize] = false;
            }
            false
        });
    }

    /// The memtable's documents and deletions, which compaction writes as a segment.
    pub(crate) fn memtable(&self) -> Vec<Entry> {
        self.memtable.iter().flatten().cloned().collect()
    }

    /// Every key's newest copy, from `docs`, each segment's entries in slot order, and from the
    /// memtable, leaving out deletions older than `forget_before`, which no late write can still
    /// be racing. A merge of every segment writes them.
    pub(crate) fn merged(
        &self,
        docs: &[Vec<Entry>],
        forget_before: Ulid,
    ) -> laravel::Result<Vec<Entry>> {
        let mut entries = Vec::with_capacity(self.latest.len());
        for location in self.latest.values() {
            let entry = if location.source == MEMTABLE {
                self.memtable[location.slot as usize].as_ref()
            } else {
                docs.get(location.source as usize)
                    .and_then(|docs| docs.get(location.slot as usize))
            }
            .ok_or_else(corrupt)?;
            if entry.fields.is_none() && entry.version < forget_before {
                continue;
            }
            entries.push(entry.clone());
        }

        Ok(entries)
    }

    /// Whether a search can run under a shared lock: it has no terms, or the memtable's words
    /// are in order.
    pub(crate) fn ready(&self, search: &Search) -> bool {
        search.terms.trim().is_empty() || self.text.is_sorted()
    }

    /// Put the memtable's new words in order.
    pub(crate) fn prepare(&mut self) {
        self.text.sort();
    }

    /// The keys of the documents that match `search`, in order, with the total that match and a
    /// response that lists each hit's score. Call [`prepare`](Self::prepare) first.
    pub(crate) fn search(
        &self,
        index: &Index,
        search: &Search,
        weights: &[f32],
    ) -> (Vec<Json>, u64, Json) {
        let locate = |name: &str| {
            if name == index.key {
                Field::Key
            } else {
                self.schema
                    .columns
                    .iter()
                    .position(|column| column == name)
                    .map_or(Field::Missing, Field::Column)
            }
        };
        let filters: Vec<(&Filter, Field)> = search
            .filters
            .iter()
            .map(|filter| (filter, locate(&filter.field)))
            .collect();
        let sorts: Vec<Field> = search.sort.iter().map(|sort| locate(&sort.field)).collect();

        // A document that's alive, or `None`...
        let document = |source: u32, slot: u32| -> Option<Doc<'_>> {
            if source == MEMTABLE {
                let entry = self.memtable.get(slot as usize)?.as_ref()?;
                Some(Doc::Memtable(&entry.key, entry.fields.as_ref()?))
            } else {
                let segment = &self.segments[source as usize];
                let slot = slot as usize;
                (self.live[source as usize][slot] && !segment.deleted[slot])
                    .then_some(Doc::Segment(segment, slot))
            }
        };

        let offset = usize::try_from(search.offset).unwrap_or(usize::MAX);
        let limit = usize::try_from(search.limit.unwrap_or(DEFAULT_LIMIT)).unwrap_or(usize::MAX);
        let end = offset.saturating_add(limit);

        // Count every match, and keep only the page and what comes before it: the heap holds the
        // best `end` hits with the worst on top, so most matches are dropped after one comparison
        // and without allocating...
        let mut total = 0_u64;
        let mut best: BinaryHeap<Hit<'_>> = BinaryHeap::with_capacity(end.min(4096) + 1);
        let mut scratch: Vec<&Json> = Vec::with_capacity(sorts.len());
        let mut consider = |source: u32, slot: u32, score: f32| {
            let Some(document) = document(source, slot) else {
                return;
            };
            let value = |field| document.value(field, &self.schema);
            if !filters
                .iter()
                .all(|(filter, field)| passes(filter, value(*field)))
            {
                return;
            }
            total += 1;
            if end == 0 {
                return;
            }
            scratch.clear();
            scratch.extend(sorts.iter().map(|field| value(*field)));
            let hit = Hit {
                key: document.value(Field::Key, &self.schema),
                score,
                values: std::mem::take(&mut scratch),
                sorts: &search.sort,
            };
            if best.len() == end {
                let mut worst = best.peek_mut().expect("the heap is full");
                if hit >= *worst {
                    scratch = hit.values;
                    return;
                }
                scratch = std::mem::replace(&mut *worst, hit).values;
            } else {
                best.push(hit);
            }
        };

        if search.terms.trim().is_empty() {
            for (source, segment) in self.segments.iter().enumerate() {
                for slot in 0..segment.len() {
                    consider(source as u32, slot as u32, 0.0);
                }
            }
            for slot in 0..self.memtable.len() {
                consider(MEMTABLE, slot as u32, 0.0);
            }
        } else {
            let indexes: Vec<&TextIndex> = self
                .segments
                .iter()
                .map(|segment| &segment.text)
                .chain([&self.text])
                .collect();
            let found = text::search(&indexes, &search.terms, weights);
            for (position, hits) in found.into_iter().enumerate() {
                let source = if position == self.segments.len() {
                    MEMTABLE
                } else {
                    position as u32
                };
                for (slot, score) in hits {
                    consider(source, slot, score);
                }
            }
        }

        let found = best.into_sorted_vec();
        let page = found.get(offset..).unwrap_or_default();
        let keys = page.iter().map(|hit| hit.key.clone()).collect();
        let raw = json!({
            "hits": page
                .iter()
                .map(|hit| json!({ "key": hit.key, "score": hit.score }))
                .collect::<Vec<_>>(),
            "total": total,
        });

        (keys, total, raw)
    }
}

impl Hit<'_> {
    /// Where the hit comes in the results: the application's orders first, then relevance, then
    /// the newest keys, as the `database` engine orders.
    fn order(&self, other: &Self) -> Ordering {
        self.sorts
            .iter()
            .zip(self.values.iter().zip(&other.values))
            .map(|(sort, (left, right))| {
                let ordering = compare(left, right);
                if sort.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            })
            .find(|ordering| ordering.is_ne())
            .unwrap_or(Ordering::Equal)
            .then_with(|| other.score.total_cmp(&self.score))
            .then_with(|| compare(other.key, self.key))
    }
}

impl PartialEq for Hit<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.order(other).is_eq()
    }
}

impl Eq for Hit<'_> {}

impl PartialOrd for Hit<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Hit<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.order(other)
    }
}

/// The weights of the fields that a search of `index` matches as text, in the order of
/// [`Schema::of`], after checking that Lexicon can run it.
pub(crate) fn weights(index: &Index, search: &Search) -> laravel::Result<Vec<f32>> {
    if !matches!(search.ranking, Ranking::Text) {
        return Err(laravel::Error::msg(format!(
            "Lexicon doesn't run semantic or hybrid searches yet, so a search of `{}` can't call `semantic` or \
             `hybrid`; search by text, or set `SEARCH_ENGINE` to an engine that compares meanings",
            index.model
        )));
    }
    if let Some(option) = search.options.keys().next() {
        return Err(laravel::Error::msg(format!(
            "Lexicon takes no engine options, so a search of `{}` can't pass `{option}` to `options`; use \
             `filter`, `order_by`, and `limit` instead",
            index.model
        )));
    }
    let weights: Vec<f32> = index
        .fields
        .iter()
        .filter(|field| field.text.is_some())
        .map(|field| field.weight.max(1) as f32)
        .collect();
    if weights.is_empty() {
        return Err(laravel::Error::msg(format!(
            "`{}` has no field that a search matches as text; mark one with `#[search]`",
            index.model
        )));
    }

    Ok(weights)
}

fn passes(filter: &Filter, value: &Json) -> bool {
    let equals = |other: &Json| compare(value, other).is_eq();
    // A comparison with `null` matches nothing, as SQL's does, except `eq` and `ne`...
    let ordered = |test: fn(Ordering) -> bool| {
        !value.is_null() && !filter.value.is_null() && test(compare(value, &filter.value))
    };
    match filter.operator {
        Operator::Eq => equals(&filter.value),
        Operator::Ne => !equals(&filter.value),
        Operator::Lt => ordered(Ordering::is_lt),
        Operator::Le => ordered(Ordering::is_le),
        Operator::Gt => ordered(Ordering::is_gt),
        Operator::Ge => ordered(Ordering::is_ge),
        Operator::In => filter
            .value
            .as_array()
            .is_some_and(|values| values.iter().any(equals)),
        Operator::NotIn => filter
            .value
            .as_array()
            .is_none_or(|values| !values.iter().any(equals)),
        _ => false,
    }
}

/// Order JSON values: `null` first, then booleans, numbers, and text, each by value. Numbers
/// compare by value whatever their representation, so `5` equals `5.0`.
pub(crate) fn compare(left: &Json, right: &Json) -> Ordering {
    fn rank(value: &Json) -> u8 {
        match value {
            Json::Null => 0,
            Json::Bool(_) => 1,
            Json::Number(_) => 2,
            Json::String(_) => 3,
            Json::Array(_) => 4,
            Json::Object(_) => 5,
        }
    }

    match (left, right) {
        (Json::Bool(left), Json::Bool(right)) => left.cmp(right),
        (Json::Number(left), Json::Number(right)) => match (left.as_i64(), right.as_i64()) {
            (Some(left), Some(right)) => left.cmp(&right),
            _ => match (left.as_u64(), right.as_u64()) {
                (Some(left), Some(right)) => left.cmp(&right),
                _ => {
                    let left = left.as_f64().unwrap_or(f64::NAN);
                    let right = right.as_f64().unwrap_or(f64::NAN);
                    left.total_cmp(&right)
                }
            },
        },
        (Json::String(left), Json::String(right)) => left.cmp(right),
        _ => rank(left).cmp(&rank(right)),
    }
}
