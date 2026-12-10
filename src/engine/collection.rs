//! One index's documents in memory, and the search that runs over them.
//!
//! Every write carries a version, a ULID, and a document keeps the newest write it has seen. A
//! write that arrives late, such as one another process stored a moment before this one, can't
//! replace a newer one, so applying writes in any order, or twice, ends in the same state.

use std::cmp::Ordering;
use std::collections::HashMap;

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
#[derive(Default)]
pub(crate) struct Collection {
    entries: HashMap<String, Entry>,
    flushed: Option<Ulid>,
    text: Option<TextIndex>,
}

/// The identity of a key in the collection: its JSON, so `5` and `"5"` stay apart.
fn id(key: &Json) -> String {
    key.to_string()
}

impl Collection {
    /// Whether the collection holds nothing, not even a deletion.
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.flushed.is_none()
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
                .entries
                .values()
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
        if self
            .entries
            .get(&id)
            .is_some_and(|current| current.version >= entry.version)
        {
            return;
        }
        if let Some(text) = &mut self.text {
            match &entry.fields {
                Some(fields) => text.insert(&id, fields),
                None => text.remove(&id),
            }
        }
        self.entries.insert(id, entry);
    }

    fn flush(&mut self, version: Ulid) {
        if self.flushed.is_some_and(|flushed| flushed >= version) {
            return;
        }
        self.flushed = Some(version);
        let text = &mut self.text;
        self.entries.retain(|id, entry| {
            let keep = entry.version > version;
            if !keep && let Some(text) = text.as_mut() {
                text.remove(id);
            }
            keep
        });
    }

    /// Whether a search of `fields` can run under a shared lock: it has no terms, or the inverted
    /// index is built for those fields.
    pub(crate) fn ready(&self, search: &Search, fields: &[TextField]) -> bool {
        search.terms.trim().is_empty()
            || self
                .text
                .as_ref()
                .is_some_and(|text| text.fields() == fields)
    }

    /// Build the inverted index of `fields`, again when the model's text marks changed.
    pub(crate) fn prepare(&mut self, fields: &[TextField]) {
        if self
            .text
            .as_ref()
            .is_some_and(|text| text.fields() == fields)
        {
            return;
        }
        let mut text = TextIndex::new(fields.to_vec());
        for (id, entry) in &self.entries {
            if let Some(values) = &entry.fields {
                text.insert(id, values);
            }
        }
        self.text = Some(text);
    }

    /// The keys of the documents that match `search`, in order, with the total that match and a
    /// response that lists each hit's score. Call [`prepare`](Self::prepare) first.
    pub(crate) fn search(&self, index: &Index, search: &Search) -> (Vec<Json>, u64, Json) {
        let candidates: Vec<(&str, f32)> = if search.terms.trim().is_empty() {
            self.entries
                .iter()
                .filter(|(_, entry)| entry.fields.is_some())
                .map(|(id, _)| (id.as_str(), 0.0))
                .collect()
        } else {
            self.text
                .as_ref()
                .map(|text| text.search(&search.terms))
                .unwrap_or_default()
        };

        let mut found: Vec<(&Entry, f32)> = candidates
            .into_iter()
            .filter_map(|(id, score)| {
                let entry = self.entries.get(id)?;
                let fields = entry.fields.as_ref()?;
                let passes = search
                    .filters
                    .iter()
                    .all(|filter| passes(filter, value(index, entry, fields, &filter.field)));
                passes.then_some((entry, score))
            })
            .collect();
        // The application's orders come first, then relevance, then the newest keys, as the
        // `database` engine orders...
        found.sort_by(|(left, left_score), (right, right_score)| {
            order(index, &search.sort, left, right)
                .then_with(|| right_score.total_cmp(left_score))
                .then_with(|| compare(&right.key, &left.key))
        });

        let total = found.len() as u64;
        let offset = usize::try_from(search.offset).unwrap_or(usize::MAX);
        let limit = usize::try_from(search.limit.unwrap_or(DEFAULT_LIMIT)).unwrap_or(usize::MAX);
        let page: Vec<(&Entry, f32)> = found.into_iter().skip(offset).take(limit).collect();
        let keys = page.iter().map(|(entry, _)| entry.key.clone()).collect();
        let raw = json!({
            "hits": page
                .iter()
                .map(|(entry, score)| json!({ "key": entry.key, "score": score }))
                .collect::<Vec<_>>(),
            "total": total,
        });

        (keys, total, raw)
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

fn order(index: &Index, sorts: &[Sort], left: &Entry, right: &Entry) -> Ordering {
    let (Some(left_fields), Some(right_fields)) = (&left.fields, &right.fields) else {
        return Ordering::Equal;
    };
    sorts
        .iter()
        .map(|sort| {
            let ordering = compare(
                value(index, left, left_fields, &sort.field),
                value(index, right, right_fields, &sort.field),
            );
            if sort.descending {
                ordering.reverse()
            } else {
                ordering
            }
        })
        .find(|ordering| ordering.is_ne())
        .unwrap_or(Ordering::Equal)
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
