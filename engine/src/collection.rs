//! One index's documents in memory: the segments it loaded, a memtable of the writes since, and
//! the text, semantic, and hybrid searches that run over both.
//!
//! Every write carries a version, a ULID, and each key resolves to its newest copy, wherever it
//! is. A write that arrives late, such as one another process stored a moment before this one,
//! can't replace a newer one, so applying writes in any order, or twice, ends in the same state.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::hash::BuildHasherDefault;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use ulid::Ulid;

use crate::column::Value;
use crate::query::{Filter, Index, Operator, Query, Ranking, Sort};
use crate::segment::{Schema, Segment};
use crate::terms;
use crate::text::{self, FxHasher, TextIndex};
use crate::vector::{Embedding, RESCORE};
use crate::{Error, Result};

/// How many results a search returns without `limit`, as the framework's engines do.
const DEFAULT_LIMIT: u64 = 1000;

/// The source number of the memtable, after every segment's.
const MEMTABLE: u32 = u32::MAX;

/// A document's source and slot, and its score.
type Scored = (u32, u32, f32);

/// A segment document's sign-bit distance from a query, its source, its row, and its slot.
type Candidate = (u32, u32, u32, u32);

/// How many values of each facet a search counts without `facet_limit`.
const DEFAULT_FACET_LIMIT: u64 = 10;

/// Damps the reciprocal rank fusion of a hybrid search, as the framework's engines do, so the
/// first few ranks don't outweigh the rest.
const RANK_CONSTANT: f64 = 60.0;

/// A document as Lexicon stores it: its key, its marked fields, and the version that wrote it.
/// A deleted document keeps its version without fields, so an older write can't bring it back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub version: Ulid,
    pub key: Json,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Map<String, Json>>,
    /// The document's embedding, for a model with embeddings whose text isn't blank. A `.docs`
    /// file leaves it out, because its segment's vectors hold it.
    #[serde(skip)]
    pub embedding: Option<Embedding>,
}

/// A change to an index, as one write stores it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Change {
    /// Add or replace these documents.
    Upsert {
        documents: Vec<(Json, Map<String, Json>)>,
        /// Each document's embedding, or empty when none has one. Lexicon 0.1 ignores it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        embeddings: Vec<Option<Embedding>>,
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
    latest: Latest,
    flushed: Option<Ulid>,
}

/// Where each key's newest copy is. Most keys are integers, which take a fraction of the memory
/// of their text; any other key is its JSON, so `5` and `"5"` stay apart.
#[derive(Default)]
struct Latest {
    ints: HashMap<i64, Location, BuildHasherDefault<FxHasher>>,
    others: HashMap<String, Location>,
}

impl Latest {
    fn get(&self, key: Value<'_>) -> Option<Location> {
        match key {
            Value::Int(key) => self.ints.get(&key).copied(),
            other => self.others.get(&other.to_json().to_string()).copied(),
        }
    }

    fn insert(&mut self, key: Value<'_>, location: Location) {
        match key {
            Value::Int(key) => self.ints.insert(key, location),
            other => self.others.insert(other.to_json().to_string(), location),
        };
    }

    fn is_empty(&self) -> bool {
        self.ints.is_empty() && self.others.is_empty()
    }

    fn retain(&mut self, mut keep: impl FnMut(&Location) -> bool) {
        self.ints.retain(|_, location| keep(location));
        self.others.retain(|_, location| keep(location));
    }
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
    fn value(&self, field: Field, schema: &'a Schema) -> Value<'a> {
        match (*self, field) {
            (Doc::Memtable(key, _), Field::Key) => Value::of(key),
            (Doc::Memtable(_, fields), Field::Column(column)) => fields
                .get(&schema.columns[column])
                .map_or(Value::Null, Value::of),
            (Doc::Segment(segment, slot), Field::Key) => segment.keys.get(slot),
            (Doc::Segment(segment, slot), Field::Column(column)) => {
                segment.columns[column].get(slot)
            }
            (_, Field::Missing) => Value::Null,
        }
    }
}

/// A document that a search found, with the values it orders by.
struct Hit<'a> {
    key: Value<'a>,
    score: f32,
    values: Vec<Value<'a>>,
    sorts: &'a [Sort<'a>],
}

impl Collection {
    /// The documents of `segments`, each key at its newest copy, without those written at or
    /// before `flushed`.
    pub(crate) fn new(schema: Schema, segments: Vec<Arc<Segment>>, flushed: Option<Ulid>) -> Self {
        let mut live: Vec<Vec<bool>> = segments
            .iter()
            .map(|segment| vec![false; segment.len()])
            .collect();
        let mut latest = Latest::default();
        latest
            .ints
            .reserve(segments.iter().map(|segment| segment.len()).sum());
        for (source, segment) in segments.iter().enumerate() {
            for (slot, version) in segment.versions.iter().enumerate() {
                if flushed.is_some_and(|flushed| *version <= flushed) {
                    continue;
                }
                let key = segment.keys.get(slot);
                match latest.get(key) {
                    Some(current) if current.version >= *version => continue,
                    Some(older) => live[older.source as usize][older.slot as usize] = false,
                    None => {}
                }
                latest.insert(
                    key,
                    Location {
                        source: source as u32,
                        slot: slot as u32,
                        version: *version,
                    },
                );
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
            Change::Upsert {
                documents,
                embeddings,
            } => {
                for (position, (key, fields)) in documents.iter().enumerate() {
                    self.put(Entry {
                        version,
                        key: key.clone(),
                        fields: Some(fields.clone()),
                        embedding: embeddings.get(position).cloned().flatten(),
                    });
                }
            }
            Change::Delete { keys } => {
                for key in keys {
                    self.put(Entry {
                        version,
                        key: key.clone(),
                        fields: None,
                        embedding: None,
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
        let slot = match self.latest.get(Value::of(&entry.key)) {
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
            Value::of(&entry.key),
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
        latest.retain(|location| {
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

    /// How many current documents each segment holds, and how many the memtable holds.
    pub(crate) fn documents(&self) -> (Vec<usize>, usize) {
        let segments = self
            .segments
            .iter()
            .zip(&self.live)
            .map(|(segment, live)| {
                live.iter()
                    .zip(&segment.deleted)
                    .filter(|(live, deleted)| **live && !**deleted)
                    .count()
            })
            .collect();
        let memtable = self
            .memtable
            .iter()
            .flatten()
            .filter(|entry| entry.fields.is_some())
            .count();

        (segments, memtable)
    }

    /// Whether each slot of each segment holds its key's newest copy, which a merge of every
    /// segment keeps.
    pub(crate) fn live(&self) -> Vec<Vec<bool>> {
        self.live.clone()
    }

    /// Move the memtable entries of `from` that writes at `versions` made into this collection,
    /// with its flush. A process that loads a newer manifest carries over the writes that it
    /// doesn't cover, rather than keeping each write's change or reading it again.
    pub(crate) fn carry(&mut self, from: Self, versions: &HashSet<Ulid>) {
        if let Some(flushed) = from.flushed {
            self.flush(flushed);
        }
        for entry in from.memtable.into_iter().flatten() {
            if versions.contains(&entry.version) {
                self.put(entry);
            }
        }
    }

    /// Whether a search can run under a shared lock: it has no terms, or the memtable's words
    /// are in order.
    pub(crate) fn ready(&self, search: &Query<'_>) -> bool {
        search.terms.trim().is_empty() || self.text.is_sorted()
    }

    /// Put the memtable's new words in order.
    pub(crate) fn prepare(&mut self) {
        self.text.sort();
    }

    /// The keys of the documents that match `search` as `plan` says, in order, with the total
    /// that match and a response that lists each hit's score. Call [`prepare`](Self::prepare)
    /// first.
    pub(crate) fn search(
        &self,
        index: &Index,
        search: &Query<'_>,
        plan: &Plan,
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
        let filters: Vec<(&Filter<'_>, Field)> = search
            .filters
            .iter()
            .map(|filter| (filter, locate(filter.field)))
            .collect();
        let sorts: Vec<Field> = search.sort.iter().map(|sort| locate(sort.field)).collect();

        // The filters typed among the terms, such as `tags:database`, each as the slots whose
        // text field holds the words, or a column's value to compare...
        let (words, typed) = terms::parse(search.terms, |name| {
            self.schema.text.iter().any(|field| field == name)
                || self.schema.columns.iter().any(|column| column == name)
        });
        let indexes: Vec<&TextIndex> = self
            .segments
            .iter()
            .map(|segment| &segment.text)
            .chain([&self.text])
            .collect();
        let typed: Vec<Typed<'_>> = typed
            .iter()
            .map(|filter| {
                let text = self
                    .schema
                    .text
                    .iter()
                    .position(|field| field == filter.field);
                let column = self
                    .schema
                    .columns
                    .iter()
                    .position(|column| column == filter.field);
                match (text, column) {
                    (Some(text), column) if !filter.exact || column.is_none() => Typed::Slots(
                        text::within(&indexes, text, filter.value, filter.exact, filter.last),
                    ),
                    (_, column) => {
                        Typed::Equals(column.map_or(Field::Missing, Field::Column), filter.value)
                    }
                }
            })
            .collect();

        // A document that's alive and passes the filters, or `None`...
        let admit = |source: u32, slot: u32| -> Option<Doc<'_>> {
            let document = if source == MEMTABLE {
                let entry = self.memtable.get(slot as usize)?.as_ref()?;
                Doc::Memtable(&entry.key, entry.fields.as_ref()?)
            } else {
                let segment = &self.segments[source as usize];
                let slot = slot as usize;
                (self.live[source as usize][slot] && !segment.deleted[slot])
                    .then_some(Doc::Segment(segment, slot))?
            };
            let position = if source == MEMTABLE {
                self.segments.len()
            } else {
                source as usize
            };
            (filters
                .iter()
                .all(|(filter, field)| passes(filter, document.value(*field, &self.schema)))
                && typed.iter().all(|typed| match typed {
                    Typed::Slots(slots) => slots[position].binary_search(&slot).is_ok(),
                    Typed::Equals(field, text) => {
                        equals_text(document.value(*field, &self.schema), text)
                    }
                }))
            .then_some(document)
        };
        let key = |source: u32, slot: u32| {
            admit(source, slot).map_or(Value::Null, |document| {
                document.value(Field::Key, &self.schema)
            })
        };

        let offset = usize::try_from(search.offset).unwrap_or(usize::MAX);
        let limit = usize::try_from(search.limit.unwrap_or(DEFAULT_LIMIT)).unwrap_or(usize::MAX);
        let end = offset.saturating_add(limit);

        // Count every match, and keep only the page and what comes before it: the heap holds the
        // best `end` hits with the worst on top, so most matches are dropped after one comparison
        // and without allocating...
        let mut total = 0_u64;
        let mut best: BinaryHeap<Hit<'_>> = BinaryHeap::with_capacity(end.min(4096) + 1);
        let mut scratch: Vec<Value<'_>> = Vec::with_capacity(sorts.len());
        // Each match, by source then slot, for the facets to count...
        let mut matched = Matched::new(&self.segments, self.memtable.len(), &search.facets);
        let mut consider = |source: u32, slot: u32, score: f32| {
            let Some(document) = admit(source, slot) else {
                return;
            };
            total += 1;
            matched.mark(source, slot);
            if end == 0 {
                return;
            }
            scratch.clear();
            scratch.extend(
                sorts
                    .iter()
                    .map(|field| document.value(*field, &self.schema)),
            );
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

        // Documents that match but that a semantic search doesn't score...
        let mut unscored = 0;
        match plan {
            Plan::Text(_) if words.is_empty() => {
                for (source, segment) in self.segments.iter().enumerate() {
                    for slot in 0..segment.len() {
                        consider(source as u32, slot as u32, 0.0);
                    }
                }
                for slot in 0..self.memtable.len() {
                    consider(MEMTABLE, slot as u32, 0.0);
                }
            }
            Plan::Text(weights) => {
                for (source, slot, score) in self.text_hits(&words, weights) {
                    consider(source, slot, score);
                }
            }
            Plan::Semantic {
                query,
                min_similarity,
            } => {
                let admitted = |source, slot| admit(source, slot).is_some();
                let (scored, rest) = self.semantic(query, *min_similarity, end, admitted, key);
                for (source, slot, similarity) in scored {
                    consider(source, slot, similarity);
                }
                unscored = rest.len() as u64;
                for (_, source, _, slot) in rest {
                    matched.mark(source, slot);
                }
            }
            Plan::Hybrid {
                weights,
                query,
                min_similarity,
                text_weight,
                semantic_weight,
            } => {
                // Rank the text matches and the semantic matches under the same filters, then
                // fuse every one of them by weighted reciprocal rank...
                let mut text: Vec<Scored> = self
                    .text_hits(&words, weights)
                    .into_iter()
                    .filter(|(source, slot, _)| admit(*source, *slot).is_some())
                    .collect();
                text.sort_by(|left, right| {
                    right
                        .2
                        .total_cmp(&left.2)
                        .then_with(|| key(right.0, right.1).cmp(key(left.0, left.1)))
                });
                let admitted = |source, slot| admit(source, slot).is_some();
                let (scored, mut rest) = self.semantic(query, *min_similarity, end, admitted, key);
                rest.sort_unstable();
                let mut fused: HashMap<(u32, u32), f64> = HashMap::new();
                let ranked = |ranking: &mut dyn Iterator<Item = (u32, u32)>,
                              weight: f64,
                              fused: &mut HashMap<(u32, u32), f64>| {
                    for (rank, document) in ranking.enumerate() {
                        *fused.entry(document).or_default() +=
                            weight / (RANK_CONSTANT + rank as f64 + 1.0);
                    }
                };
                ranked(
                    &mut text.iter().map(|(source, slot, _)| (*source, *slot)),
                    *text_weight,
                    &mut fused,
                );
                ranked(
                    &mut scored
                        .iter()
                        .map(|(source, slot, _)| (*source, *slot))
                        .chain(rest.iter().map(|(_, source, _, slot)| (*source, *slot))),
                    *semantic_weight,
                    &mut fused,
                );
                for ((source, slot), score) in fused {
                    consider(source, slot, score as f32);
                }
            }
        }
        total += unscored;

        let found = best.into_sorted_vec();
        let page = found.get(offset..).unwrap_or_default();
        let keys = page.iter().map(|hit| hit.key.to_json()).collect();
        let mut raw = json!({
            "hits": page
                .iter()
                .map(|hit| json!({ "key": hit.key.to_json(), "score": hit.score }))
                .collect::<Vec<_>>(),
            "total": total,
        });
        if !search.facets.is_empty() {
            raw["facets"] = self.facets(index, search, &matched, &locate).into();
        }

        (keys, total, raw)
    }

    /// Each facet's most common values among the matches, as `{"value": .., "count": ..}`, most
    /// common first, then by value.
    fn facets(
        &self,
        index: &Index,
        search: &Query<'_>,
        matched: &Matched,
        locate: &dyn Fn(&str) -> Field,
    ) -> Map<String, Json> {
        let limit = usize::try_from(search.facet_limit.unwrap_or(DEFAULT_FACET_LIMIT))
            .unwrap_or(usize::MAX);
        let mut facets = Map::new();
        for name in &search.facets {
            let Some(field) = index.fields.iter().find(|field| field.name == *name) else {
                continue;
            };
            let text = self.schema.text.iter().position(|text| text == name);
            let mut counts: Vec<(Value<'_>, u64)> = match text {
                // A field a search only matches as text counts its words...
                Some(text) if !field.filter => {
                    let mut words: HashMap<&str, u64> = HashMap::new();
                    for (source, segment) in self.segments.iter().enumerate() {
                        segment.text.count_words(
                            text,
                            |slot| matched.has(source, slot),
                            &mut words,
                        );
                    }
                    let memtable = self.segments.len();
                    self.text
                        .count_words(text, |slot| matched.has(memtable, slot), &mut words);
                    words
                        .into_iter()
                        .map(|(word, count)| (Value::Str(word), count))
                        .collect()
                }
                _ => {
                    let column = locate(name);
                    let mut values: HashMap<Counted<'_>, u64> = HashMap::new();
                    let mut count = |value, seen| {
                        if let Some(value) = Counted::of(value) {
                            *values.entry(value).or_default() += seen;
                        }
                    };
                    for (source, segment) in self.segments.iter().enumerate() {
                        match column {
                            Field::Column(column) => {
                                segment.columns[column].count(matched.slots(source), &mut count);
                            }
                            _ => {
                                for slot in matched.slots(source) {
                                    count(
                                        Doc::Segment(segment, slot).value(column, &self.schema),
                                        1,
                                    );
                                }
                            }
                        }
                    }
                    for slot in matched.slots(self.segments.len()) {
                        if let Some(Entry {
                            key,
                            fields: Some(fields),
                            ..
                        }) = &self.memtable[slot]
                        {
                            count(Doc::Memtable(key, fields).value(column, &self.schema), 1);
                        }
                    }
                    values
                        .into_iter()
                        .map(|(value, count)| (value.value(), count))
                        .collect()
                }
            };
            counts.sort_unstable_by(|left, right| {
                right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0))
            });
            counts.truncate(limit);
            facets.insert(
                (*name).to_owned(),
                counts
                    .into_iter()
                    .map(|(value, count)| json!({ "value": value.to_json(), "count": count }))
                    .collect(),
            );
        }

        facets
    }

    /// Each source and slot whose text matches `terms`, with its BM25 score.
    fn text_hits(&self, terms: &str, weights: &[f32]) -> Vec<Scored> {
        let indexes: Vec<&TextIndex> = self
            .segments
            .iter()
            .map(|segment| &segment.text)
            .chain([&self.text])
            .collect();
        text::search(&indexes, terms, weights)
            .into_iter()
            .enumerate()
            .flat_map(|(position, hits)| {
                let source = if position == self.segments.len() {
                    MEMTABLE
                } else {
                    position as u32
                };
                hits.into_iter()
                    .map(move |(slot, score)| (source, slot, score))
            })
            .collect()
    }

    /// The documents with an embedding that `admitted` lets through, nearest to `query` first.
    ///
    /// Without `min_similarity`, it compares every segment document's sign bits with the query's
    /// and scores the nearest [`RESCORE`], or twice `end` when that's more, by their codes. It
    /// returns those with their cosine similarity, best first and then the newest key, and the
    /// rest unordered; sorting them ranks them by sign bits. With `min_similarity`, it scores
    /// every document, so the cutoff and the total are exact, and returns only those at the
    /// cutoff or above.
    fn semantic<'a>(
        &'a self,
        query: &Embedding,
        min_similarity: Option<f32>,
        end: usize,
        admitted: impl Fn(u32, u32) -> bool,
        key: impl Fn(u32, u32) -> Value<'a>,
    ) -> (Vec<Scored>, Vec<Candidate>) {
        let bits = query.bits();
        let mut scored = Vec::new();
        let mut candidates: Vec<Candidate> = Vec::new();
        for (source, segment) in self.segments.iter().enumerate() {
            let vectors = &segment.vectors;
            if vectors.dimensions() != query.dimensions() {
                continue;
            }
            let source = source as u32;
            let (distances, similarities) = if min_similarity.is_none() {
                (vectors.distances(&bits), Vec::new())
            } else {
                (Vec::new(), vectors.similarities(query))
            };
            for row in 0..vectors.len() {
                let slot = vectors.slot(row);
                if !admitted(source, slot) {
                    continue;
                }
                match min_similarity {
                    Some(least) => {
                        let similarity = similarities.get(row).copied().unwrap_or(f32::MIN);
                        if similarity >= least {
                            scored.push((source, slot, similarity));
                        }
                    }
                    None => candidates.push((
                        distances.get(row).copied().unwrap_or(u32::MAX),
                        source,
                        row as u32,
                        slot,
                    )),
                }
            }
        }
        // The memtable is small, so its documents are always scored...
        for (slot, entry) in self.memtable.iter().enumerate() {
            let Some(Entry {
                embedding: Some(embedding),
                ..
            }) = entry
            else {
                continue;
            };
            let slot = slot as u32;
            if embedding.dimensions() != query.dimensions() || !admitted(MEMTABLE, slot) {
                continue;
            }
            let similarity = query.similarity(embedding);
            if min_similarity.is_none_or(|least| similarity >= least) {
                scored.push((MEMTABLE, slot, similarity));
            }
        }

        let budget = RESCORE.max(end.saturating_mul(2));
        let rest = if candidates.len() > budget {
            candidates.select_nth_unstable(budget);
            candidates.split_off(budget)
        } else {
            Vec::new()
        };
        for (_, source, row, slot) in candidates {
            let similarity = self.segments[source as usize]
                .vectors
                .similarity(row as usize, query);
            scored.push((source, slot, similarity));
        }
        scored.sort_by(|left, right| {
            right
                .2
                .total_cmp(&left.2)
                .then_with(|| key(right.0, right.1).cmp(key(left.0, left.1)))
        });

        (scored, rest)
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
                let ordering = left.cmp(*right);
                if sort.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            })
            .find(|ordering| ordering.is_ne())
            .unwrap_or(Ordering::Equal)
            .then_with(|| other.score.total_cmp(&self.score))
            .then_with(|| other.key.cmp(self.key))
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

/// How a search ranks its matches, checked against what Lexicon can run.
pub(crate) enum Plan {
    /// By the text fields' BM25 scores, with each field's weight in the order of
    /// [`Schema::of`].
    Text(Vec<f32>),
    /// By the cosine similarity of each document's embedding to the terms'.
    Semantic {
        query: Embedding,
        min_similarity: Option<f32>,
    },
    /// By both, fused by weighted reciprocal rank.
    Hybrid {
        weights: Vec<f32>,
        query: Embedding,
        min_similarity: Option<f32>,
        text_weight: f64,
        semantic_weight: f64,
    },
}

/// How a search of `index` ranks, after checking that Lexicon can run it.
pub(crate) fn plan(index: &Index, search: &Query<'_>) -> Result<Plan> {
    let model = &index.model;
    let weights = || {
        let weights: Vec<f32> = index
            .fields
            .iter()
            .filter(|field| field.text)
            .map(|field| field.weight.max(1) as f32)
            .collect();
        if weights.is_empty() {
            return Err(Error::msg(format!(
                "`{model}` has no field that a search matches as text"
            )));
        }
        Ok(weights)
    };
    let meaning = |vector: Option<&[f32]>| {
        let Some(vector) = vector else {
            return Err(Error::msg(format!(
                "a semantic or hybrid search of `{model}` needs the embedding of its terms"
            )));
        };
        Embedding::of(vector).ok_or_else(|| {
            Error::msg(format!(
                "the embedding of a search of `{model}` is all zeros, which has no meaning to compare"
            ))
        })
    };

    match &search.ranking {
        Ranking::Text => Ok(Plan::Text(weights()?)),
        Ranking::Semantic {
            vector,
            min_similarity,
        } => Ok(Plan::Semantic {
            query: meaning(*vector)?,
            min_similarity: min_similarity.map(|least| least as f32),
        }),
        Ranking::Hybrid {
            vector,
            min_similarity,
            text_weight,
            semantic_weight,
        } => Ok(Plan::Hybrid {
            weights: weights()?,
            query: meaning(*vector)?,
            min_similarity: min_similarity.map(|least| least as f32),
            text_weight: *text_weight,
            semantic_weight: *semantic_weight,
        }),
    }
}

/// The slots a search matched in each source, the memtable's last, kept only for a search that
/// counts facets.
struct Matched(Vec<Vec<u64>>);

impl Matched {
    fn new(segments: &[Arc<Segment>], memtable: usize, facets: &[&str]) -> Self {
        if facets.is_empty() {
            return Self(Vec::new());
        }
        Self(
            segments
                .iter()
                .map(|segment| segment.len())
                .chain([memtable])
                .map(|slots| vec![0; slots.div_ceil(64)])
                .collect(),
        )
    }

    fn mark(&mut self, source: u32, slot: u32) {
        let source = if source == MEMTABLE {
            self.0.len().wrapping_sub(1)
        } else {
            source as usize
        };
        if let Some(bits) = self.0.get_mut(source) {
            bits[slot as usize / 64] |= 1 << (slot % 64);
        }
    }

    fn has(&self, source: usize, slot: u32) -> bool {
        self.0
            .get(source)
            .and_then(|bits| bits.get(slot as usize / 64))
            .is_some_and(|word| word & (1 << (slot % 64)) != 0)
    }

    fn slots(&self, source: usize) -> impl Iterator<Item = usize> + '_ {
        self.0
            .get(source)
            .into_iter()
            .flatten()
            .enumerate()
            .flat_map(|(at, word)| {
                let mut rest = *word;
                std::iter::from_fn(move || {
                    let bit = (rest != 0).then(|| rest.trailing_zeros() as usize)?;
                    rest &= rest - 1;
                    Some(at * 64 + bit)
                })
            })
    }
}

/// A facet's value, which counts alike however a document stored it: a float that is a whole
/// number counts as that integer.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Counted<'a> {
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(u64),
    Str(&'a str),
}

impl<'a> Counted<'a> {
    /// The value to count, or `None` for `null`, an array, or an object.
    fn of(value: Value<'a>) -> Option<Self> {
        Some(match value {
            Value::Bool(value) => Self::Bool(value),
            Value::Int(value) => Self::Int(value),
            Value::Uint(value) => Self::Uint(value),
            Value::Float(value) if value.fract() == 0.0 && value.abs() < 9.0e18 => {
                Self::Int(value as i64)
            }
            Value::Float(value) => Self::Float(value.to_bits()),
            Value::Str(text) => Self::Str(text),
            Value::Null | Value::Json(_) => return None,
        })
    }

    const fn value(self) -> Value<'a> {
        match self {
            Self::Bool(value) => Value::Bool(value),
            Self::Int(value) => Value::Int(value),
            Self::Uint(value) => Value::Uint(value),
            Self::Float(bits) => Value::Float(f64::from_bits(bits)),
            Self::Str(text) => Value::Str(text),
        }
    }
}

/// A filter typed among a search's terms.
enum Typed<'a> {
    /// The slots of each segment, then the memtable, that pass.
    Slots(Vec<Vec<u32>>),
    /// A column's value, which must equal the text, ignoring case.
    Equals(Field, &'a str),
}

/// Whether `value` equals `text` as a search box types it: text ignoring case, and numbers and
/// booleans as written.
fn equals_text(value: Value<'_>, text: &str) -> bool {
    match value {
        Value::Str(value) => value.to_lowercase() == text.to_lowercase(),
        Value::Int(value) => text.parse() == Ok(value),
        Value::Uint(value) => text.parse() == Ok(value),
        Value::Float(value) => text.parse() == Ok(value),
        Value::Bool(value) => text.eq_ignore_ascii_case(if value { "true" } else { "false" }),
        Value::Null | Value::Json(_) => false,
    }
}

fn passes(filter: &Filter<'_>, value: Value<'_>) -> bool {
    let target = Value::of(filter.value);
    let equals = |other: &Json| value.cmp(Value::of(other)).is_eq();
    // A comparison with `null` matches nothing, as SQL's does, except `eq` and `ne`...
    let ordered = |test: fn(Ordering) -> bool| {
        !value.is_null() && !target.is_null() && test(value.cmp(target))
    };
    match filter.operator {
        Operator::Eq => equals(filter.value),
        Operator::Ne => !equals(filter.value),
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
    }
}
