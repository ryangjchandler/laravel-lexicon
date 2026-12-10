//! One index's documents in memory, and the search that runs over them.
//!
//! Every write carries a version, a ULID, and a document keeps the newest write it has seen. A
//! write that arrives late, such as one another process stored a moment before this one, can't
//! replace a newer one, so applying writes in any order, or twice, ends in the same state.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use laravel::search::{Filter, Index, Operator, Ranking, Search, Sort};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use ulid::Ulid;

use super::text::{TextField, TextIndex};

/// How many results a search returns without `limit`, as the framework's engines do.
const DEFAULT_LIMIT: u64 = 1000;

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

/// Everything an index holds, as a snapshot stores it.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    #[serde(default)]
    pub flushed: Option<Ulid>,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

/// One index's documents, and the inverted index of their text, built on the first search.
///
/// Each document lives in a numbered slot, which the inverted index numbers its postings by, so
/// a search finds documents without hashing keys.
#[derive(Default)]
pub(crate) struct Collection {
    slots: Vec<Option<Entry>>,
    free: Vec<u32>,
    by_id: HashMap<String, u32>,
    flushed: Option<Ulid>,
    text: Option<TextIndex>,
}

/// The identity of a key in the collection: its JSON, so `5` and `"5"` stay apart.
fn id(key: &Json) -> String {
    key.to_string()
}

/// A document that a search found, with the values it orders by.
struct Hit<'a> {
    entry: &'a Entry,
    score: f32,
    values: Vec<&'a Json>,
    sorts: &'a [Sort],
}

impl Collection {
    /// Whether the collection holds nothing, not even a deletion.
    pub(crate) fn is_empty(&self) -> bool {
        self.by_id.is_empty() && self.flushed.is_none()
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

    /// Merge a snapshot, keeping the newer version of each document.
    pub(crate) fn merge(&mut self, snapshot: Snapshot) {
        if let Some(flushed) = snapshot.flushed {
            self.flush(flushed);
        }
        self.slots.reserve(snapshot.entries.len());
        self.by_id.reserve(snapshot.entries.len());
        for entry in snapshot.entries {
            self.put(entry);
        }
    }

    /// The collection as a snapshot, leaving out deletions older than `forget_before`, which no
    /// late write can still be racing.
    pub(crate) fn snapshot(&self, forget_before: Ulid) -> Snapshot {
        Snapshot {
            flushed: self.flushed,
            entries: self
                .slots
                .iter()
                .flatten()
                .filter(|entry| entry.fields.is_some() || entry.version >= forget_before)
                .cloned()
                .collect(),
        }
    }

    fn put(&mut self, entry: Entry) {
        if self.flushed.is_some_and(|flushed| entry.version <= flushed) {
            return;
        }
        let id = id(&entry.key);
        let slot = match self.by_id.get(&id) {
            Some(slot) => {
                let current = self.slots[*slot as usize].as_ref();
                if current.is_some_and(|current| current.version >= entry.version) {
                    return;
                }
                if let Some(text) = &mut self.text {
                    text.remove(*slot);
                }
                *slot
            }
            None => {
                let slot = self.free.pop().unwrap_or_else(|| {
                    self.slots.push(None);
                    u32::try_from(self.slots.len() - 1)
                        .expect("an index holds fewer than 4 billion documents")
                });
                self.by_id.insert(id, slot);
                slot
            }
        };
        if let (Some(text), Some(fields)) = (&mut self.text, &entry.fields) {
            text.insert(slot, fields);
        }
        self.slots[slot as usize] = Some(entry);
    }

    fn flush(&mut self, version: Ulid) {
        if self.flushed.is_some_and(|flushed| flushed >= version) {
            return;
        }
        self.flushed = Some(version);
        for (slot, held) in self.slots.iter_mut().enumerate() {
            let Some(entry) = held else {
                continue;
            };
            if entry.version > version {
                continue;
            }
            let slot = u32::try_from(slot).unwrap_or(u32::MAX);
            if let Some(text) = &mut self.text {
                text.remove(slot);
            }
            self.by_id.remove(&id(&entry.key));
            *held = None;
            self.free.push(slot);
        }
    }

    /// Whether a search of `fields` can run under a shared lock: it has no terms, or the inverted
    /// index is built for those fields and holds every word in order.
    pub(crate) fn ready(&self, search: &Search, fields: &[TextField]) -> bool {
        search.terms.trim().is_empty()
            || self
                .text
                .as_ref()
                .is_some_and(|text| text.fields() == fields && text.is_sorted())
    }

    /// Build the inverted index of `fields`, again when the model's text marks changed, and put
    /// new words in order.
    pub(crate) fn prepare(&mut self, fields: &[TextField]) {
        if self
            .text
            .as_ref()
            .is_none_or(|text| text.fields() != fields)
        {
            let mut text = TextIndex::new(fields.to_vec());
            for (slot, entry) in self.slots.iter().enumerate() {
                if let Some(values) = entry.as_ref().and_then(|entry| entry.fields.as_ref()) {
                    text.insert(u32::try_from(slot).unwrap_or(u32::MAX), values);
                }
            }
            self.text = Some(text);
        }
        if let Some(text) = &mut self.text {
            text.sort();
        }
    }

    /// The keys of the documents that match `search`, in order, with the total that match and a
    /// response that lists each hit's score. Call [`prepare`](Self::prepare) first.
    pub(crate) fn search(&self, index: &Index, search: &Search) -> (Vec<Json>, u64, Json) {
        let candidates: Box<dyn Iterator<Item = (u32, f32)>> = if search.terms.trim().is_empty() {
            Box::new(
                (0..self.slots.len()).map(|slot| (u32::try_from(slot).unwrap_or(u32::MAX), 0.0)),
            )
        } else {
            Box::new(
                self.text
                    .as_ref()
                    .map(|text| text.search(&search.terms))
                    .unwrap_or_default()
                    .into_iter(),
            )
        };

        let offset = usize::try_from(search.offset).unwrap_or(usize::MAX);
        let limit = usize::try_from(search.limit.unwrap_or(DEFAULT_LIMIT)).unwrap_or(usize::MAX);
        let end = offset.saturating_add(limit);

        // Count every match, and keep only the page and what comes before it: the heap holds the
        // best `end` hits with the worst on top, so most matches are dropped after one comparison
        // and without allocating...
        let mut total = 0_u64;
        let mut best: BinaryHeap<Hit<'_>> = BinaryHeap::with_capacity(end.min(4096) + 1);
        let mut scratch: Vec<&Json> = Vec::with_capacity(search.sort.len());
        for (slot, score) in candidates {
            let Some(entry) = self.slots.get(slot as usize).and_then(Option::as_ref) else {
                continue;
            };
            let Some(fields) = entry.fields.as_ref() else {
                continue;
            };
            if !search
                .filters
                .iter()
                .all(|filter| passes(filter, value(index, entry, fields, &filter.field)))
            {
                continue;
            }
            total += 1;
            if end == 0 {
                continue;
            }
            scratch.clear();
            scratch.extend(
                search
                    .sort
                    .iter()
                    .map(|sort| value(index, entry, fields, &sort.field)),
            );
            let hit = Hit {
                entry,
                score,
                values: std::mem::take(&mut scratch),
                sorts: &search.sort,
            };
            if best.len() == end {
                let mut worst = best.peek_mut().expect("the heap is full");
                if hit >= *worst {
                    scratch = hit.values;
                    continue;
                }
                scratch = std::mem::replace(&mut *worst, hit).values;
            } else {
                best.push(hit);
            }
        }

        let found = best.into_sorted_vec();
        let page = found.get(offset..).unwrap_or_default();
        let keys = page.iter().map(|hit| hit.entry.key.clone()).collect();
        let raw = json!({
            "hits": page
                .iter()
                .map(|hit| json!({ "key": hit.entry.key, "score": hit.score }))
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
            .then_with(|| compare(&other.entry.key, &self.entry.key))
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

/// The text fields that a search of `index` matches, after checking that Lexicon can run it.
pub(crate) fn text_fields(index: &Index, search: &Search) -> laravel::Result<Vec<TextField>> {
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
    let fields: Vec<TextField> = index
        .fields
        .iter()
        .filter(|field| field.text.is_some())
        .map(|field| TextField {
            name: field.name.to_owned(),
            weight: field.weight.max(1) as f32,
        })
        .collect();
    if fields.is_empty() {
        return Err(laravel::Error::msg(format!(
            "`{}` has no field that a search matches as text; mark one with `#[search]`",
            index.model
        )));
    }

    Ok(fields)
}

/// The value of `field` in a document: its key, or a marked field's value, or `null` when the
/// document was written before the field was marked.
fn value<'a>(
    index: &Index,
    entry: &'a Entry,
    fields: &'a Map<String, Json>,
    field: &str,
) -> &'a Json {
    if field == index.key {
        return &entry.key;
    }
    fields.get(field).unwrap_or(&Json::Null)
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
