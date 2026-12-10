//! The inverted index that answers a search's terms: each word of each text field, the documents
//! that hold it, and how often, scored with BM25.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value as Json};

/// BM25's term-frequency saturation.
const K1: f32 = 1.2;
/// BM25's length normalization.
const B: f32 = 0.75;

/// The lowercase words of `text`: runs of letters and digits.
pub(crate) fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

/// A field that a search matches as text, with how much a match in it counts.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TextField {
    pub name: String,
    pub weight: f32,
}

/// Where a word occurs: in which documents, and how often in each of their fields.
type Postings = HashMap<u32, Vec<(u16, u32)>>;

/// One document in the inverted index.
struct Slot {
    id: String,
    lengths: Vec<u32>,
    words: Vec<String>,
}

/// The words of every document's text fields, built for one set of fields.
pub(crate) struct TextIndex {
    fields: Vec<TextField>,
    words: BTreeMap<String, Postings>,
    slots: Vec<Option<Slot>>,
    free: Vec<u32>,
    by_id: HashMap<String, u32>,
    total_lengths: Vec<u64>,
}

impl TextIndex {
    pub(crate) fn new(fields: Vec<TextField>) -> Self {
        let total_lengths = vec![0; fields.len()];
        Self {
            fields,
            words: BTreeMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            by_id: HashMap::new(),
            total_lengths,
        }
    }

    /// The fields this index was built for.
    pub(crate) fn fields(&self) -> &[TextField] {
        &self.fields
    }

    /// Index the text fields of the document `id`, replacing what it held before.
    pub(crate) fn insert(&mut self, id: &str, values: &Map<String, Json>) {
        self.remove(id);

        let mut counts: HashMap<String, Vec<(u16, u32)>> = HashMap::new();
        let mut lengths = vec![0; self.fields.len()];
        for (position, field) in self.fields.iter().enumerate() {
            let Some(Json::String(text)) = values.get(&field.name) else {
                continue;
            };
            let field_index = u16::try_from(position).unwrap_or(u16::MAX);
            for word in words(text) {
                lengths[position] += 1;
                let occurrences = counts.entry(word).or_default();
                match occurrences.last_mut() {
                    Some((last, count)) if *last == field_index => *count += 1,
                    _ => occurrences.push((field_index, 1)),
                }
            }
        }

        let slot = self.free.pop().unwrap_or_else(|| {
            self.slots.push(None);
            u32::try_from(self.slots.len() - 1)
                .expect("an index holds fewer than 4 billion documents")
        });
        for (position, length) in lengths.iter().enumerate() {
            self.total_lengths[position] += u64::from(*length);
        }
        let mut slot_words = Vec::with_capacity(counts.len());
        for (word, occurrences) in counts {
            self.words
                .entry(word.clone())
                .or_default()
                .insert(slot, occurrences);
            slot_words.push(word);
        }
        self.slots[slot as usize] = Some(Slot {
            id: id.to_owned(),
            lengths,
            words: slot_words,
        });
        self.by_id.insert(id.to_owned(), slot);
    }

    /// Remove the document `id`, if the index holds it.
    pub(crate) fn remove(&mut self, id: &str) {
        let Some(slot) = self.by_id.remove(id) else {
            return;
        };
        let Some(removed) = self.slots[slot as usize].take() else {
            return;
        };
        for word in removed.words {
            if let Some(postings) = self.words.get_mut(&word) {
                postings.remove(&slot);
                if postings.is_empty() {
                    self.words.remove(&word);
                }
            }
        }
        for (position, length) in removed.lengths.iter().enumerate() {
            self.total_lengths[position] -= u64::from(*length);
        }
        self.free.push(slot);
    }

    /// The documents that hold every word of `terms`, the last word as a prefix of one of
    /// theirs, with their BM25 scores. Terms without a word match nothing.
    pub(crate) fn search(&self, terms: &str) -> Vec<(&str, f32)> {
        let query: Vec<String> = words(terms).collect();
        let Some(last) = query.len().checked_sub(1) else {
            return Vec::new();
        };

        let mut matches: Vec<HashMap<u32, f32>> = query
            .iter()
            .enumerate()
            .map(|(position, word)| {
                let mut scores: HashMap<u32, f32> = HashMap::new();
                let found: Box<dyn Iterator<Item = &Postings>> = if position == last {
                    Box::new(
                        self.words
                            .range(word.clone()..)
                            .take_while(|(candidate, _)| candidate.starts_with(word.as_str()))
                            .map(|(_, postings)| postings),
                    )
                } else {
                    Box::new(self.words.get(word).into_iter())
                };
                // A prefix that several words share scores each document by its best word...
                for postings in found {
                    for (slot, score) in self.score(postings) {
                        let best = scores.entry(slot).or_insert(0.0);
                        *best = best.max(score);
                    }
                }
                scores
            })
            .collect();

        matches.sort_by_key(HashMap::len);
        let (smallest, others) = matches.split_first().expect("the terms have a word");
        smallest
            .iter()
            .filter_map(|(slot, score)| {
                let mut total = *score;
                for other in others {
                    total += other.get(slot)?;
                }
                let id = self.slots[*slot as usize].as_ref()?.id.as_str();
                Some((id, total))
            })
            .collect()
    }

    /// The BM25 score of one word in each document that holds it, across its weighted fields.
    fn score<'a>(&'a self, postings: &'a Postings) -> impl Iterator<Item = (u32, f32)> + 'a {
        let documents = self.by_id.len() as f32;
        let frequency = postings.len() as f32;
        let idf = (1.0 + (documents - frequency + 0.5) / (frequency + 0.5)).ln();

        postings.iter().filter_map(move |(slot, occurrences)| {
            let lengths = &self.slots[*slot as usize].as_ref()?.lengths;
            let score = occurrences
                .iter()
                .map(|(field, count)| {
                    let field = *field as usize;
                    let average = (self.total_lengths[field] as f32 / documents).max(1.0);
                    let count = *count as f32;
                    let length = lengths[field] as f32;
                    let saturated =
                        count * (K1 + 1.0) / (count + K1 * (1.0 - B + B * length / average));
                    self.fields[field].weight * idf * saturated
                })
                .sum();
            Some((*slot, score))
        })
    }
}
