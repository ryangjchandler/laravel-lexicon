//! The inverted index that answers a search's terms: each word of each text field, the documents
//! that hold it, and how often, scored with BM25.
//!
//! Documents are numbered slots, which the collection assigns. Each word's postings are one flat
//! list sorted by slot, so a search intersects words by merging lists, and a bulk load appends.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use serde_json::{Map, Value as Json};

/// BM25's term-frequency saturation.
const K1: f32 = 1.2;
/// BM25's length normalization.
const B: f32 = 0.75;

/// The lowercase words of `text`: runs of letters and digits. A word that is already lowercase
/// is borrowed.
fn words(text: &str) -> impl Iterator<Item = Cow<'_, str>> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            if word.chars().any(char::is_uppercase) {
                Cow::Owned(word.to_lowercase())
            } else {
                Cow::Borrowed(word)
            }
        })
}

/// FxHash, the hash `rustc` uses: much faster than the default SipHash on short words, which
/// an index looks up for every word of every document. Words come from the application's own
/// rows, so the index needn't resist collisions crafted by an attacker...
#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for chunk in chunks {
            let word = u64::from_le_bytes(*chunk);
            self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(SEED);
        }
        for byte in remainder {
            self.0 = (self.0.rotate_left(5) ^ u64::from(*byte)).wrapping_mul(SEED);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type Words = HashMap<Box<str>, u32, BuildHasherDefault<FxHasher>>;

/// A field that a search matches as text, with how much a match in it counts.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TextField {
    pub name: String,
    pub weight: f32,
}

/// One word's occurrences in one field of one document.
#[derive(Clone, Copy)]
struct Posting {
    slot: u32,
    field: u16,
    count: u16,
}

/// The words of every document's text fields, built for one set of fields.
pub(crate) struct TextIndex {
    fields: Vec<TextField>,
    /// Each word's ID.
    ids: Words,
    /// Each word by ID.
    names: Vec<Box<str>>,
    /// Word IDs in the words' order, for prefix searches, without `unsorted`.
    sorted: Vec<u32>,
    /// Word IDs added since `sorted` was last merged.
    unsorted: Vec<u32>,
    /// Each word's postings, by ID, sorted by slot and field.
    postings: Vec<Vec<Posting>>,
    /// How many documents hold each word, by ID.
    frequencies: Vec<u32>,
    /// The word IDs each slot holds, to remove the slot's postings.
    slot_words: Vec<Vec<u32>>,
    /// The number of words in each slot's fields: `lengths[slot * fields + field]`.
    lengths: Vec<u32>,
    total_lengths: Vec<u64>,
    documents: u32,
    /// Each word and field of the document being inserted, reused between inserts.
    scratch: Vec<(u32, u16)>,
}

impl TextIndex {
    pub(crate) fn new(fields: Vec<TextField>) -> Self {
        let total_lengths = vec![0; fields.len()];
        Self {
            fields,
            ids: Words::default(),
            names: Vec::new(),
            sorted: Vec::new(),
            unsorted: Vec::new(),
            postings: Vec::new(),
            frequencies: Vec::new(),
            slot_words: Vec::new(),
            lengths: Vec::new(),
            total_lengths,
            documents: 0,
            scratch: Vec::new(),
        }
    }

    /// The fields this index was built for.
    pub(crate) fn fields(&self) -> &[TextField] {
        &self.fields
    }

    /// Whether every word is in the prefix order, so searches can run without changing it.
    pub(crate) fn is_sorted(&self) -> bool {
        self.unsorted.is_empty()
    }

    /// Merge the words added since the last search into the prefix order.
    pub(crate) fn sort(&mut self) {
        if self.unsorted.is_empty() {
            return;
        }
        let names = &self.names;
        let mut added = std::mem::take(&mut self.unsorted);
        added.sort_unstable_by(|left, right| names[*left as usize].cmp(&names[*right as usize]));
        let mut merged = Vec::with_capacity(self.sorted.len() + added.len());
        let (mut old, mut new) = (self.sorted.iter().peekable(), added.iter().peekable());
        while let (Some(left), Some(right)) = (old.peek(), new.peek()) {
            if names[**left as usize] <= names[**right as usize] {
                merged.push(*old.next().expect("peeked"));
            } else {
                merged.push(*new.next().expect("peeked"));
            }
        }
        merged.extend(old);
        merged.extend(new);
        self.sorted = merged;
    }

    fn id(&mut self, word: &str) -> u32 {
        if let Some(id) = self.ids.get(word) {
            return *id;
        }
        let id =
            u32::try_from(self.names.len()).expect("an index holds fewer than 4 billion words");
        let name: Box<str> = word.into();
        self.ids.insert(name.clone(), id);
        self.names.push(name);
        self.postings.push(Vec::new());
        self.frequencies.push(0);
        self.unsorted.push(id);
        id
    }

    /// Index the text fields of `slot`, which holds nothing.
    pub(crate) fn insert(&mut self, slot: u32, values: &Map<String, Json>) {
        let width = self.fields.len();
        let index = slot as usize;
        if self.slot_words.len() <= index {
            self.slot_words.resize_with(index + 1, Vec::new);
            self.lengths.resize((index + 1) * width, 0);
        }

        let mut occurrences = std::mem::take(&mut self.scratch);
        occurrences.clear();
        for position in 0..width {
            let Some(Json::String(text)) = values.get(&self.fields[position].name) else {
                continue;
            };
            let field = u16::try_from(position).unwrap_or(u16::MAX);
            let mut length = 0;
            for word in words(text) {
                length += 1;
                let id = self.id(&word);
                occurrences.push((id, field));
            }
            self.lengths[index * width + position] = length;
            self.total_lengths[position] += u64::from(length);
        }
        occurrences.sort_unstable();

        let mut held = Vec::new();
        let mut start = 0;
        while start < occurrences.len() {
            let (id, field) = occurrences[start];
            let end = occurrences[start..]
                .iter()
                .position(|occurrence| *occurrence != (id, field))
                .map_or(occurrences.len(), |offset| start + offset);
            let count = u16::try_from(end - start).unwrap_or(u16::MAX);
            let posting = Posting { slot, field, count };
            let postings = &mut self.postings[id as usize];
            match postings.last() {
                Some(last) if (last.slot, last.field) > (slot, field) => {
                    let at =
                        postings.partition_point(|other| (other.slot, other.field) < (slot, field));
                    postings.insert(at, posting);
                }
                _ => postings.push(posting),
            }
            if held.last() != Some(&id) {
                held.push(id);
                self.frequencies[id as usize] += 1;
            }
            start = end;
        }
        self.slot_words[index] = held;
        self.documents += 1;
        self.scratch = occurrences;
    }

    /// Remove what `slot` holds, if anything.
    pub(crate) fn remove(&mut self, slot: u32) {
        let index = slot as usize;
        let Some(held) = self.slot_words.get_mut(index).map(std::mem::take) else {
            return;
        };
        if held.is_empty() {
            return;
        }
        for id in held {
            let postings = &mut self.postings[id as usize];
            let start = postings.partition_point(|posting| posting.slot < slot);
            let end = start + postings[start..].partition_point(|posting| posting.slot == slot);
            postings.drain(start..end);
            self.frequencies[id as usize] -= 1;
        }
        let width = self.fields.len();
        for position in 0..width {
            let length = std::mem::take(&mut self.lengths[index * width + position]);
            self.total_lengths[position] -= u64::from(length);
        }
        self.documents -= 1;
    }

    /// The slots that hold every word of `terms`, the last word as a prefix of one of theirs,
    /// with their BM25 scores, in slot order. Terms without a word match nothing.
    pub(crate) fn search(&self, terms: &str) -> Vec<(u32, f32)> {
        let query: Vec<Cow<'_, str>> = words(terms).collect();
        let Some((last, exact)) = query.split_last() else {
            return Vec::new();
        };

        let mut lists = Vec::with_capacity(query.len());
        for word in exact {
            let Some(id) = self.ids.get(word.as_ref()) else {
                return Vec::new();
            };
            lists.push(self.scores(*id).collect::<Vec<_>>());
        }
        lists.push(self.prefix(last));

        lists.sort_by_key(Vec::len);
        let mut lists = lists.into_iter();
        let mut found = lists.next().unwrap_or_default();
        for other in lists {
            found = intersect(found, &other);
            if found.is_empty() {
                break;
            }
        }

        found
    }

    /// The slots with a word that starts with `prefix`, each scored by its best such word.
    fn prefix(&self, prefix: &str) -> Vec<(u32, f32)> {
        let start = self
            .sorted
            .partition_point(|id| *self.names[*id as usize] < *prefix);
        let ids: Vec<u32> = self.sorted[start..]
            .iter()
            .take_while(|id| self.names[**id as usize].starts_with(prefix))
            .copied()
            .filter(|id| !self.postings[*id as usize].is_empty())
            .collect();
        match ids.as_slice() {
            [] => Vec::new(),
            [id] => self.scores(*id).collect(),
            _ => {
                // Scores are positive, so 0 marks a slot without a match...
                let mut best = vec![0.0_f32; self.slot_words.len()];
                for id in ids {
                    for (slot, score) in self.scores(id) {
                        let current = &mut best[slot as usize];
                        *current = current.max(score);
                    }
                }
                best.into_iter()
                    .enumerate()
                    .filter(|(_, score)| *score > 0.0)
                    .map(|(slot, score)| (u32::try_from(slot).unwrap_or(u32::MAX), score))
                    .collect()
            }
        }
    }

    /// The BM25 score of the word `id` in each slot that holds it, across its weighted fields,
    /// in slot order.
    fn scores(&self, id: u32) -> impl Iterator<Item = (u32, f32)> + '_ {
        let documents = self.documents as f32;
        let frequency = self.frequencies[id as usize] as f32;
        let idf = (1.0 + (documents - frequency + 0.5) / (frequency + 0.5)).ln();
        let width = self.fields.len();
        let averages: Vec<f32> = self
            .total_lengths
            .iter()
            .map(|total| (*total as f32 / documents).max(1.0))
            .collect();
        let postings = &self.postings[id as usize];

        let mut position = 0;
        std::iter::from_fn(move || {
            let slot = postings.get(position)?.slot;
            let mut score = 0.0;
            while let Some(posting) = postings
                .get(position)
                .filter(|posting| posting.slot == slot)
            {
                let field = posting.field as usize;
                let count = f32::from(posting.count);
                let length = self.lengths[slot as usize * width + field] as f32;
                let saturated =
                    count * (K1 + 1.0) / (count + K1 * (1.0 - B + B * length / averages[field]));
                score += self.fields[field].weight * idf * saturated;
                position += 1;
            }
            Some((slot, score))
        })
    }
}

/// The slots of `left` that `right` holds too, with both scores added. Both are in slot order.
fn intersect(left: Vec<(u32, f32)>, right: &[(u32, f32)]) -> Vec<(u32, f32)> {
    let mut rest = right;
    left.into_iter()
        .filter_map(|(slot, score)| {
            // Skip ahead in `right`, which is usually the longer list...
            let skip = rest.partition_point(|(other, _)| *other < slot);
            rest = &rest[skip..];
            let (other, other_score) = rest.first()?;
            (*other == slot).then_some((slot, score + other_score))
        })
        .collect()
}
