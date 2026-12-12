//! The inverted index that answers a search's terms: each word of each text field, the documents
//! that hold it, and how often, scored with BM25.
//!
//! Documents are numbered slots, which the collection assigns. Each word's postings are one flat
//! list sorted by slot, so a search intersects words by merging lists, and a bulk load appends.
//! A segment's index never changes once built, so it packs every list into one buffer of varints,
//! about a third of the size of the lists the memtable edits.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::OnceLock;

use serde_json::{Map, Value as Json};

use crate::codec::{Reader, Writer, corrupt};

/// BM25's term-frequency saturation.
const K1: f32 = 1.2;
/// BM25's length normalization.
const B: f32 = 0.75;

/// How much each typo scales a word's score, so a word spelled as searched ranks above one it
/// takes a typo to reach.
const TYPO: f32 = 0.25;

/// How many typos a query word of `length` letters may hold to match: none below 5 letters, one
/// below 9, and two from 9, as Meilisearch allows by default.
pub(crate) fn typos_allowed(length: usize) -> u32 {
    match length {
        0..5 => 0,
        5..9 => 1,
        _ => 2,
    }
}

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
pub(crate) struct FxHasher(u64);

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

/// An index's words, which prefix and typo searches walk in order.
enum Vocabulary {
    /// Words added one at a time, as a memtable's are: each word's ID, each word by ID, the IDs
    /// in the words' order, and the IDs added since that order was last merged.
    Open {
        ids: Words,
        names: Vec<Box<str>>,
        sorted: Vec<u32>,
        unsorted: Vec<u32>,
    },
    /// A segment's words, in order, each word's ID its place: every word in one buffer, where
    /// each starts, then the end, and how many bytes each shares with the one before, up to 255.
    /// A walk reads them in sequence, and skips every word that starts with some letters by
    /// reading only `shared`.
    Sealed {
        text: String,
        starts: Vec<u32>,
        shared: Vec<u8>,
    },
}

impl Vocabulary {
    /// How many words the order holds.
    fn len(&self) -> usize {
        match self {
            Self::Open { sorted, .. } => sorted.len(),
            Self::Sealed { shared, .. } => shared.len(),
        }
    }

    /// The ID and name of the word at `at` in the order.
    fn at(&self, at: usize) -> (u32, &str) {
        match self {
            Self::Open { names, sorted, .. } => (sorted[at], &names[sorted[at] as usize]),
            Self::Sealed { .. } => (at as u32, self.name(at as u32)),
        }
    }

    fn name(&self, id: u32) -> &str {
        match self {
            Self::Open { names, .. } => &names[id as usize],
            Self::Sealed { text, starts, .. } => {
                &text[starts[id as usize] as usize..starts[id as usize + 1] as usize]
            }
        }
    }

    /// The ID of `word`, if the index holds it.
    fn id(&self, word: &str) -> Option<u32> {
        match self {
            Self::Open { ids, .. } => ids.get(word).copied(),
            Self::Sealed { .. } => {
                let at = self.seek(word);
                (at < self.len() && self.name(at as u32) == word).then_some(at as u32)
            }
        }
    }

    /// The place in the order of the first word at or after `word`.
    fn seek(&self, word: &str) -> usize {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if self.at(middle).1 < word {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    /// The place of the first word after `at` that doesn't start with `prefix`, which the word at
    /// `at` starts with.
    fn past(&self, at: usize, prefix: &str) -> usize {
        match self {
            Self::Open { names, sorted, .. } => {
                at + sorted[at..].partition_point(|id| names[*id as usize].starts_with(prefix))
            }
            Self::Sealed { shared, .. } if prefix.len() < 255 => {
                let mut end = at + 1;
                while shared
                    .get(end)
                    .is_some_and(|bytes| usize::from(*bytes) >= prefix.len())
                {
                    end += 1;
                }
                end
            }
            Self::Sealed { .. } => {
                let mut end = at + 1;
                while end < self.len() && self.name(end as u32).starts_with(prefix) {
                    end += 1;
                }
                end
            }
        }
    }
}

/// How many leading bytes `left` and `right` share, up to 255.
fn shared(left: &str, right: &str) -> u8 {
    let bytes = left
        .bytes()
        .zip(right.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    u8::try_from(bytes).unwrap_or(u8::MAX)
}

/// One word's occurrences in one field of one document.
#[derive(Clone, Copy)]
struct Posting {
    slot: u32,
    field: u16,
    count: u16,
}

/// The version of how [`words`] splits text and what the index keeps of it, which a segment
/// records, so a segment built another way is built again. Version 2 keeps each word's positions,
/// for phrases.
pub(crate) const TOKENIZER: u16 = 2;

/// The words of every document's text fields, built for one set of fields.
///
/// A field's weight isn't part of the index: a search passes the weights, so changing one needs
/// no rebuild.
pub(crate) struct TextIndex {
    fields: Vec<String>,
    words: Vocabulary,
    /// Each word's postings, by ID, sorted by slot and field, until [`pack`](Self::pack).
    postings: Vec<Vec<Posting>>,
    /// Each word's postings once packed: where each word's start in `packed`, by ID, then the
    /// end. Each posting is the varint of its slot's distance from the previous posting's slot,
    /// then the varint of its count shifted left by [`field_bits`] and or'd with its field.
    starts: Vec<u32>,
    packed: Vec<u8>,
    /// Each word's positions, by ID, until [`pack`](Self::pack): each of its postings' positions
    /// in its field, in order, `count` of them each. A position is the word's place among its
    /// field's words, from 0.
    positions: Vec<Vec<u32>>,
    /// Each word's positions once packed: where each word's start in `packed_positions`, by ID,
    /// then the end. Each posting's positions are varints, the first as it is and each other as
    /// its distance from the one before.
    position_starts: Vec<u32>,
    packed_positions: Vec<u8>,
    /// How many documents hold each word, by ID.
    frequencies: Vec<u32>,
    /// The word IDs each slot holds, to remove the slot's postings. Empty for a segment, which
    /// never removes a document.
    slot_words: Vec<Vec<u32>>,
    /// Whether the index keeps `slot_words`.
    removable: bool,
    /// The number of words in each slot's fields: `lengths[slot * fields + field]`.
    lengths: Vec<u32>,
    total_lengths: Vec<u64>,
    documents: u32,
    /// Each word, field, and position of the document being inserted, reused between inserts.
    scratch: Vec<(u32, u16, u32)>,
    /// The IDs of the words in each field, which a facet counts, found once for an index that
    /// never changes.
    field_words: OnceLock<Vec<Vec<u32>>>,
}

impl TextIndex {
    pub(crate) fn new(fields: Vec<String>) -> Self {
        let total_lengths = vec![0; fields.len()];
        Self {
            fields,
            words: Vocabulary::Open {
                ids: Words::default(),
                names: Vec::new(),
                sorted: Vec::new(),
                unsorted: Vec::new(),
            },
            postings: Vec::new(),
            starts: Vec::new(),
            packed: Vec::new(),
            positions: Vec::new(),
            position_starts: Vec::new(),
            packed_positions: Vec::new(),
            frequencies: Vec::new(),
            slot_words: Vec::new(),
            removable: true,
            lengths: Vec::new(),
            total_lengths,
            documents: 0,
            scratch: Vec::new(),
            field_words: OnceLock::new(),
        }
    }

    /// An index that never removes a slot, such as a segment's, so it needn't remember each
    /// slot's words.
    pub(crate) fn sealed(fields: Vec<String>) -> Self {
        Self {
            removable: false,
            ..Self::new(fields)
        }
    }

    /// Pack the postings of an index that never changes again, such as a segment's.
    pub(crate) fn pack(&mut self) {
        debug_assert!(!self.removable);
        self.sort();
        let bits = field_bits(self.fields.len());
        let mut out = Writer::default();
        let mut positions_out = Writer::default();
        self.starts.reserve(self.postings.len() + 1);
        self.position_starts.reserve(self.postings.len() + 1);

        // Each word's ID becomes its place in the order, so the words go in one buffer...
        let mut postings: Vec<Option<Vec<Posting>>> = std::mem::take(&mut self.postings)
            .into_iter()
            .map(Some)
            .collect();
        let mut positions: Vec<Option<Vec<u32>>> = std::mem::take(&mut self.positions)
            .into_iter()
            .map(Some)
            .collect();
        let frequencies = std::mem::take(&mut self.frequencies);
        let order: Vec<u32> = (0..self.words.len())
            .map(|at| self.words.at(at).0)
            .filter(|id| frequencies[*id as usize] > 0)
            .collect();
        let mut text = String::new();
        let mut starts = Vec::with_capacity(order.len() + 1);
        let mut shared_bytes = Vec::with_capacity(order.len());
        let mut previous = "";
        for id in &order {
            let name = self.words.name(*id);
            shared_bytes.push(shared(previous, name));
            starts.push(offset(text.len()));
            text.push_str(name);
            previous = name;
        }
        starts.push(offset(text.len()));
        text.shrink_to_fit();
        self.frequencies = order.iter().map(|id| frequencies[*id as usize]).collect();
        let lists: Vec<(Vec<Posting>, Vec<u32>)> = order
            .iter()
            .map(|id| {
                let id = *id as usize;
                (
                    postings[id].take().unwrap_or_default(),
                    positions[id].take().unwrap_or_default(),
                )
            })
            .collect();
        self.words = Vocabulary::Sealed {
            text,
            starts,
            shared: shared_bytes,
        };

        for (postings, positions) in lists {
            self.starts.push(offset(out.0.len()));
            self.position_starts.push(offset(positions_out.0.len()));
            let mut previous = 0;
            let mut positions = positions.into_iter();
            for posting in postings {
                out.varint(u64::from(posting.slot - previous));
                out.varint(u64::from(posting.count) << bits | u64::from(posting.field));
                previous = posting.slot;
                let mut before = 0;
                for position in positions.by_ref().take(usize::from(posting.count)) {
                    positions_out.varint(u64::from(position - before));
                    before = position;
                }
            }
        }
        self.starts.push(offset(out.0.len()));
        self.position_starts.push(offset(positions_out.0.len()));
        out.0.shrink_to_fit();
        positions_out.0.shrink_to_fit();
        self.packed = out.0;
        self.packed_positions = positions_out.0;
    }

    /// The slots among `candidates`, which are sorted, where the words `ids` follow each other
    /// in order in one field, or in `field` when it's given.
    fn phrase(&self, ids: &[u32], candidates: &[u32], field: Option<usize>) -> Vec<u32> {
        if ids.len() < 2 {
            return candidates.to_vec();
        }
        // The slots and fields that hold every word...
        let pairs = |id: u32| -> Vec<(u32, u16)> {
            self.postings(id)
                .filter(|posting| {
                    candidates.binary_search(&posting.slot).is_ok()
                        && field.is_none_or(|field| usize::from(posting.field) == field)
                })
                .map(|posting| (posting.slot, posting.field))
                .collect()
        };
        let mut wanted = pairs(ids[0]);
        for id in &ids[1..] {
            let other = pairs(*id);
            wanted.retain(|pair| other.binary_search(pair).is_ok());
        }
        // ...where some position of the first word has each other word just after it.
        let positions: Vec<(Vec<u32>, Vec<u32>)> = ids
            .iter()
            .map(|id| self.positions_of(*id, &wanted))
            .collect();

        let mut slots: Vec<u32> = Vec::new();
        for (at, (slot, _)) in wanted.iter().enumerate() {
            if slots.last() == Some(slot) {
                continue;
            }
            let follows = of(&positions[0], at).iter().any(|start| {
                positions[1..].iter().enumerate().all(|(offset, word)| {
                    of(word, at)
                        .binary_search(&(start + offset as u32 + 1))
                        .is_ok()
                })
            });
            if follows {
                slots.push(*slot);
            }
        }
        slots
    }

    /// The ID and name of `word`, if a document holds it.
    fn exact(&self, word: &str) -> Option<(u32, &str)> {
        self.words
            .id(word)
            .filter(|id| self.frequencies[*id as usize] > 0)
            .map(|id| (id, self.words.name(id)))
    }

    /// The positions of each of `wanted`'s slots and fields among the postings of the word `id`,
    /// which holds every one of them, in one buffer: those of `wanted[at]` are
    /// `flat[starts[at]..starts[at + 1]]`. `wanted` is sorted by slot and field.
    fn positions_of(&self, id: u32, wanted: &[(u32, u16)]) -> (Vec<u32>, Vec<u32>) {
        let index = id as usize;
        let mut flat = Vec::new();
        let mut starts = Vec::with_capacity(wanted.len() + 1);
        starts.push(0);
        let mut wanted = wanted.iter().peekable();
        let mut list = self.positions.get(index).map_or(&[][..], Vec::as_slice);
        let mut packed = if self.position_starts.is_empty() {
            &[][..]
        } else {
            &self.packed_positions
                [self.position_starts[index] as usize..self.position_starts[index + 1] as usize]
        };
        for posting in self.postings(id) {
            if wanted.peek().is_none() {
                break;
            }
            let count = usize::from(posting.count);
            let keep = wanted
                .next_if(|next| **next == (posting.slot, posting.field))
                .is_some();
            if self.position_starts.is_empty() {
                let (positions, rest) = list.split_at(count.min(list.len()));
                if keep {
                    flat.extend_from_slice(positions);
                }
                list = rest;
            } else {
                let mut position = 0_u32;
                for _ in 0..count {
                    position = position.wrapping_add(varint(&mut packed) as u32);
                    if keep {
                        flat.push(position);
                    }
                }
            }
            if keep {
                starts.push(offset(flat.len()));
            }
        }
        (flat, starts)
    }

    /// The postings of the word `id`, in order.
    fn postings(&self, id: u32) -> Postings<'_> {
        let id = id as usize;
        if self.starts.is_empty() {
            Postings {
                list: &self.postings[id],
                packed: &[],
                slot: 0,
                bits: 0,
            }
        } else {
            Postings {
                list: &[],
                packed: &self.packed[self.starts[id] as usize..self.starts[id + 1] as usize],
                slot: 0,
                bits: field_bits(self.fields.len()),
            }
        }
    }

    /// Add to `counts` how many of the slots that `matched` holds have each word in the field at
    /// `field`.
    pub(crate) fn count_words<'a>(
        &'a self,
        field: usize,
        matched: impl Fn(u32) -> bool,
        counts: &mut HashMap<&'a str, u64>,
    ) {
        let mut count = |id: u32| {
            // A document has one posting per word and field...
            let found = self
                .postings(id)
                .filter(|posting| posting.field as usize == field && matched(posting.slot))
                .count() as u64;
            if found > 0 {
                *counts.entry(self.words.name(id)).or_default() += found;
            }
        };
        if self.removable {
            for id in 0..self.frequencies.len() as u32 {
                if self.frequencies[id as usize] > 0 {
                    count(id);
                }
            }
            return;
        }
        let lists = self.field_words.get_or_init(|| {
            let mut lists = vec![Vec::new(); self.fields.len()];
            for id in 0..self.frequencies.len() as u32 {
                for posting in self.postings(id) {
                    let list: &mut Vec<u32> = &mut lists[posting.field as usize];
                    if list.last() != Some(&id) {
                        list.push(id);
                    }
                }
            }
            lists
        });
        for id in &lists[field] {
            count(*id);
        }
    }

    /// Whether every word is in the prefix order, so searches can run without changing it.
    pub(crate) fn is_sorted(&self) -> bool {
        match &self.words {
            Vocabulary::Open { unsorted, .. } => unsorted.is_empty(),
            Vocabulary::Sealed { .. } => true,
        }
    }

    /// Merge the words added since the last search into the prefix order.
    pub(crate) fn sort(&mut self) {
        let Vocabulary::Open {
            names,
            sorted,
            unsorted,
            ..
        } = &mut self.words
        else {
            return;
        };
        if unsorted.is_empty() {
            return;
        }
        let mut added = std::mem::take(unsorted);
        added.sort_unstable_by(|left, right| names[*left as usize].cmp(&names[*right as usize]));
        let mut merged = Vec::with_capacity(sorted.len() + added.len());
        let (mut old, mut new) = (sorted.iter().peekable(), added.iter().peekable());
        while let (Some(left), Some(right)) = (old.peek(), new.peek()) {
            if names[**left as usize] <= names[**right as usize] {
                merged.push(*old.next().expect("peeked"));
            } else {
                merged.push(*new.next().expect("peeked"));
            }
        }
        merged.extend(old);
        merged.extend(new);
        *sorted = merged;
    }

    fn id(&mut self, word: &str) -> u32 {
        let Vocabulary::Open {
            ids,
            names,
            unsorted,
            ..
        } = &mut self.words
        else {
            unreachable!("a packed index takes no more documents");
        };
        if let Some(id) = ids.get(word) {
            return *id;
        }
        let id = u32::try_from(names.len()).expect("an index holds fewer than 4 billion words");
        let name: Box<str> = word.into();
        ids.insert(name.clone(), id);
        names.push(name);
        unsorted.push(id);
        self.postings.push(Vec::new());
        self.positions.push(Vec::new());
        self.frequencies.push(0);
        id
    }

    /// Index the text fields of `slot`, which holds nothing.
    pub(crate) fn insert(&mut self, slot: u32, values: &Map<String, Json>) {
        let width = self.fields.len();
        let index = slot as usize;
        if self.lengths.len() < (index + 1) * width {
            self.lengths.resize((index + 1) * width, 0);
        }
        if self.removable && self.slot_words.len() <= index {
            self.slot_words.resize_with(index + 1, Vec::new);
        }

        let mut occurrences = std::mem::take(&mut self.scratch);
        occurrences.clear();
        for position in 0..width {
            let Some(Json::String(text)) = values.get(&self.fields[position]) else {
                continue;
            };
            let field = u16::try_from(position).unwrap_or(u16::MAX);
            let mut length = 0;
            for word in words(text) {
                let id = self.id(&word);
                occurrences.push((id, field, length));
                length += 1;
            }
            self.lengths[index * width + position] = length;
            self.total_lengths[position] += u64::from(length);
        }
        occurrences.sort_unstable();

        let mut held = Vec::new();
        let mut start = 0;
        while start < occurrences.len() {
            let (id, field, _) = occurrences[start];
            let end = occurrences[start..]
                .iter()
                .position(|occurrence| (occurrence.0, occurrence.1) != (id, field))
                .map_or(occurrences.len(), |offset| start + offset);
            let count = u16::try_from(end - start).unwrap_or(u16::MAX);
            let posting = Posting { slot, field, count };
            let added = occurrences[start..end]
                .iter()
                .take(usize::from(count))
                .map(|occurrence| occurrence.2);
            let postings = &mut self.postings[id as usize];
            let positions = &mut self.positions[id as usize];
            match postings.last() {
                Some(last) if (last.slot, last.field) > (slot, field) => {
                    let at =
                        postings.partition_point(|other| (other.slot, other.field) < (slot, field));
                    let before: usize = postings[..at]
                        .iter()
                        .map(|other| usize::from(other.count))
                        .sum();
                    postings.insert(at, posting);
                    positions.splice(before..before, added);
                }
                _ => {
                    postings.push(posting);
                    positions.extend(added);
                }
            }
            if held.last() != Some(&id) {
                held.push(id);
                self.frequencies[id as usize] += 1;
            }
            start = end;
        }
        if self.removable {
            self.slot_words[index] = held;
        }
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
            let count = |postings: &[Posting]| -> usize {
                postings
                    .iter()
                    .map(|posting| usize::from(posting.count))
                    .sum()
            };
            let before = count(&postings[..start]);
            let removed = count(&postings[start..end]);
            postings.drain(start..end);
            self.positions[id as usize].drain(before..before + removed);
            self.frequencies[id as usize] -= 1;
        }
        let width = self.fields.len();
        for position in 0..width {
            let length = std::mem::take(&mut self.lengths[index * width + position]);
            self.total_lengths[position] -= u64::from(length);
        }
        self.documents -= 1;
    }

    /// How many slots the index numbers, holding a document or not.
    fn slots(&self) -> usize {
        self.lengths.len() / self.fields.len().max(1)
    }

    /// The IDs and names of the words that start with `prefix` and that a document holds.
    fn prefixed<'a, 'p>(
        &'a self,
        prefix: &'p str,
    ) -> impl Iterator<Item = (u32, &'a str)> + use<'a, 'p> {
        (self.words.seek(prefix)..self.words.len())
            .map(|at| self.words.at(at))
            .take_while(move |(_, name)| name.starts_with(prefix))
            .filter(|(id, _)| self.frequencies[*id as usize] > 0)
    }

    /// The IDs and names of the words that a document holds and that match `word` with at most
    /// [`typos_allowed`] typos, or that start with such a match when `prefix` is set, with how
    /// many typos each takes.
    ///
    /// A typo is a letter added, removed, changed, or swapped with the next one, and the first
    /// letter must be right. The words are sorted, so each word reuses the distances of the
    /// letters it shares with the one before, and once a run of letters is too far from `word`,
    /// every word that starts with them is skipped.
    fn similar<'a>(&'a self, word: &str, prefix: bool) -> Vec<(u32, &'a str, u32)> {
        let query: Vec<char> = word.chars().collect();
        let allowed = typos_allowed(query.len());
        if allowed == 0 {
            if prefix {
                return self
                    .prefixed(word)
                    .map(|(id, name)| (id, name, 0))
                    .collect();
            }
            return self
                .exact(word)
                .map(|(id, name)| (id, name, 0))
                .into_iter()
                .collect();
        }

        let Some(first) = query.first() else {
            return Vec::new();
        };
        let mut buffer = [0; 4];
        let first = &*first.encode_utf8(&mut buffer);
        let mut at = self.words.seek(first);

        // `rows[depth * width + j]` is the distance from the word's first `depth` letters to the
        // query's first `j`...
        let width = query.len() + 1;
        let mut rows: Vec<u32> = (0..width as u32).collect();
        let mut previous: Vec<char> = Vec::new();
        let mut letters: Vec<char> = Vec::new();
        let mut found = Vec::new();
        while at < self.words.len() {
            let (_, name) = self.words.at(at);
            if !name.starts_with(first) {
                break;
            }
            letters.clear();
            letters.extend(name.chars());
            // A whole word longer or shorter than `word` by more than the typos can't match...
            if !prefix && letters.len().abs_diff(query.len()) > allowed as usize {
                at += 1;
                continue;
            }
            let shared = previous
                .iter()
                .zip(&letters)
                .take_while(|(left, right)| left == right)
                .count()
                .min(rows.len() / width - 1);
            rows.truncate((shared + 1) * width);

            let mut pruned = None;
            for depth in shared + 1..=letters.len() {
                let letter = letters[depth - 1];
                let above = (depth - 1) * width;
                rows.push(depth as u32);
                let mut closest = depth as u32;
                for j in 1..width {
                    let mut distance = (rows[above + j] + 1)
                        .min(rows[above + width + j - 1] + 1)
                        .min(rows[above + j - 1] + u32::from(letter != query[j - 1]));
                    if depth > 1
                        && j > 1
                        && letter == query[j - 2]
                        && letters[depth - 2] == query[j - 1]
                    {
                        distance = distance.min(rows[above - width + j - 2] + 1);
                    }
                    rows.push(distance);
                    closest = closest.min(distance);
                }
                if closest > allowed {
                    pruned = Some(depth);
                    break;
                }
            }
            std::mem::swap(&mut previous, &mut letters);

            let typos = if prefix {
                // ...where a word matches if one of its starts does...
                rows.chunks(width)
                    .map(|row| row[width - 1])
                    .min()
                    .unwrap_or(u32::MAX)
            } else {
                rows[rows.len() - 1]
            };
            let end = match pruned {
                // ...and the words that start with letters too far from `word` take only more
                // typos past them, so they all match as this one does, or none does...
                Some(depth) => {
                    let bytes: usize = previous[..depth]
                        .iter()
                        .map(|letter| letter.len_utf8())
                        .sum();
                    self.words.past(at, &name[..bytes])
                }
                None => at + 1,
            };
            if typos <= allowed && (prefix || pruned.is_none()) {
                for (id, name) in (at..end).map(|at| self.words.at(at)) {
                    if self.frequencies[id as usize] > 0 {
                        found.push((id, name, typos));
                    }
                }
            }
            at = end;
        }
        found
    }

    /// The slots with one of the words, each scored by its best one.
    fn best(&self, words: &[(u32, f32)], stats: &Stats<'_>) -> Vec<(u32, f32)> {
        match words {
            [] => Vec::new(),
            [(id, idf)] => self.scores(*id, *idf, stats).collect(),
            _ => {
                // Scores are positive, so 0 marks a slot without a match...
                let mut best = vec![0.0_f32; self.slots()];
                for (id, idf) in words {
                    for (slot, score) in self.scores(*id, *idf, stats) {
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
    fn scores<'a>(
        &'a self,
        id: u32,
        idf: f32,
        stats: &'a Stats<'_>,
    ) -> impl Iterator<Item = (u32, f32)> + 'a {
        let width = self.fields.len();
        let mut postings = self.postings(id).peekable();

        std::iter::from_fn(move || {
            let slot = postings.peek()?.slot;
            let mut score = 0.0;
            while let Some(posting) = postings.next_if(|posting| posting.slot == slot) {
                let field = posting.field as usize;
                let count = f32::from(posting.count);
                let length = self.lengths[slot as usize * width + field] as f32;
                let saturated = count * (K1 + 1.0)
                    / (count + K1 * (1.0 - B + B * length / stats.averages[field]));
                score += stats.weights[field] * idf * saturated;
            }
            Some((slot, score))
        })
    }

    /// Write the index, which must be sorted and packed, as a segment stores it.
    pub(crate) fn encode(&self, out: &mut Writer) {
        debug_assert!(self.is_sorted() && !self.starts.is_empty());
        let held: Vec<u32> = (0..self.words.len())
            .map(|at| self.words.at(at).0)
            .filter(|id| self.frequencies[*id as usize] > 0)
            .collect();
        out.varint(u64::from(self.documents));
        out.varint(held.len() as u64);
        for id in held {
            out.bytes(self.words.name(id).as_bytes());
            let id = id as usize;
            out.bytes(&self.packed[self.starts[id] as usize..self.starts[id + 1] as usize]);
        }
        out.varint(self.lengths.len() as u64);
        for length in &self.lengths {
            out.varint(u64::from(*length));
        }
    }

    /// Write each word's positions, in the order [`encode`](Self::encode) writes the words.
    pub(crate) fn encode_positions(&self, out: &mut Writer) {
        for id in (0..self.words.len())
            .map(|at| self.words.at(at).0)
            .filter(|id| self.frequencies[*id as usize] > 0)
        {
            let id = id as usize;
            out.bytes(
                &self.packed_positions
                    [self.position_starts[id] as usize..self.position_starts[id + 1] as usize],
            );
        }
    }

    /// Read an index that [`encode`](Self::encode) wrote for `fields`, with the positions that
    /// [`encode_positions`](Self::encode_positions) wrote, if the segment holds them.
    pub(crate) fn decode(
        fields: Vec<String>,
        input: &mut Reader<'_>,
        mut positions: Option<Reader<'_>>,
    ) -> crate::Result<Self> {
        let width = fields.len();
        let mut index = Self::sealed(fields);
        index.documents = input.u32()?;
        let words = input.count()?;
        let mut text = String::new();
        let mut starts = Vec::with_capacity(words + 1);
        let mut shared_bytes = Vec::with_capacity(words);
        index.frequencies.reserve(words);
        index.starts.reserve(words + 1);
        let mut packed = Writer::default();
        let mut packed_positions = Writer::default();
        let mut slots = 0_u32;
        let mut previous_name: Option<&str> = None;
        for id in 0..words {
            let name = input.str()?;
            // Words are stored in order, which prefix searches rely on...
            if previous_name.is_some_and(|previous| previous >= name) {
                return Err(corrupt());
            }
            shared_bytes.push(shared(previous_name.unwrap_or_default(), name));
            starts.push(offset(text.len()));
            text.push_str(name);
            previous_name = Some(name);

            // Check the postings once, so searches can read them without checks...
            let bytes = input.bytes()?;
            let mut postings = Reader::new(bytes);
            let mut slot = 0_u32;
            let mut frequency = 0;
            let mut occurrences = 0_u64;
            while !postings.is_empty() {
                let delta = postings.u32()?;
                if frequency == 0 || delta > 0 {
                    frequency += 1;
                }
                slot = slot.checked_add(delta).ok_or_else(corrupt)?;
                let packed = postings.varint()?;
                let bits = field_bits(width);
                if packed & ((1 << bits) - 1) >= width as u64
                    || packed >> bits > u64::from(u16::MAX)
                {
                    return Err(corrupt());
                }
                occurrences += packed >> bits;
            }
            // ...and that the word has a position for each occurrence, each fitting a `u32`...
            if let Some(positions) = &mut positions {
                let bytes = positions.bytes()?;
                let mut reader = Reader::new(bytes);
                let mut read = 0;
                while !reader.is_empty() {
                    reader.u32()?;
                    read += 1;
                }
                if read != occurrences {
                    return Err(corrupt());
                }
                index.position_starts.push(offset(packed_positions.0.len()));
                packed_positions.0.extend_from_slice(bytes);
            }
            if frequency > 0 {
                slots = slots.max(slot + 1);
            }
            index.starts.push(offset(packed.0.len()));
            packed.0.extend_from_slice(bytes);

            u32::try_from(id).map_err(|_| corrupt())?;
            index.frequencies.push(frequency);
        }
        starts.push(offset(text.len()));
        index.words = Vocabulary::Sealed {
            text,
            starts,
            shared: shared_bytes,
        };
        index.starts.push(offset(packed.0.len()));
        index.packed = packed.0;
        if positions.is_some() {
            index.position_starts.push(offset(packed_positions.0.len()));
            index.packed_positions = packed_positions.0;
        }
        let lengths = input.count()?;
        if (width == 0 && lengths != 0) || (width != 0 && lengths % width != 0) {
            return Err(corrupt());
        }
        index.lengths.reserve(lengths);
        for position in 0..lengths {
            let length = input.u32()?;
            index.total_lengths[position % width] += u64::from(length);
            index.lengths.push(length);
        }
        if slots as usize > lengths.checked_div(width).unwrap_or(0) {
            return Err(corrupt());
        }

        Ok(index)
    }
}

/// What a search's scores share across every index it reads: the average length of each field
/// and each field's weight.
struct Stats<'a> {
    averages: Vec<f32>,
    weights: &'a [f32],
}

/// The slots of each index that hold every word of `terms`, the last word as a prefix of one of
/// theirs, allowing [`typos_allowed`] typos in each, with their BM25 scores, in slot order. Words
/// in quotes match as spelled, and must follow each other in one field. Terms
/// without a word match nothing.
///
/// The indexes are built for the same fields, in the order of `weights`. Their documents count
/// together, so a document scores the same whichever index holds it.
pub(crate) fn search(indexes: &[&TextIndex], terms: &str, weights: &[f32]) -> Vec<Vec<(u32, f32)>> {
    let nothing = || vec![Vec::new(); indexes.len()];
    // Each word, and the phrase it's quoted in, if any. An unclosed quote runs to the end...
    let mut query: Vec<(Cow<'_, str>, Option<usize>)> = Vec::new();
    let mut phrases = 0;
    for (part, piece) in terms.split('"').enumerate() {
        let quoted = part % 2 == 1;
        let start = query.len();
        query.extend(words(piece).map(|word| (word, quoted.then_some(phrases))));
        if quoted && query.len() > start {
            phrases += 1;
        }
    }
    if query.is_empty() {
        return nothing();
    }
    let documents: u32 = indexes.iter().map(|index| index.documents).sum();
    if documents == 0 {
        return nothing();
    }
    let documents = documents as f32;
    let idf = |frequency: u32| {
        let frequency = frequency as f32;
        (1.0 + (documents - frequency + 0.5) / (frequency + 0.5)).ln()
    };
    let stats = Stats {
        averages: (0..weights.len())
            .map(|field| {
                let total: u64 = indexes.iter().map(|index| index.total_lengths[field]).sum();
                (total as f32 / documents).max(1.0)
            })
            .collect(),
        weights,
    };

    // Each query word's matches in each index, and each matching word's documents and typos
    // across them, so a word scores the same whichever index holds it...
    let mut matches = Vec::with_capacity(query.len());
    let mut totals = Vec::with_capacity(query.len());
    for (position, (word, phrase)) in query.iter().enumerate() {
        // A quoted word matches as it's spelled, without typos or a prefix...
        let prefix = position == query.len() - 1;
        let found: Vec<Vec<(u32, &str, u32)>> = indexes
            .iter()
            .map(|index| match phrase {
                Some(_) => index
                    .exact(word)
                    .map(|(id, name)| (id, name, 0))
                    .into_iter()
                    .collect(),
                None => index.similar(word, prefix),
            })
            .collect();
        let mut total: HashMap<&str, (u32, u32)> = HashMap::new();
        for (index, found) in indexes.iter().zip(&found) {
            for (id, name, typos) in found {
                total.entry(name).or_insert((0, *typos)).0 += index.frequencies[*id as usize];
            }
        }
        if total.is_empty() {
            return nothing();
        }
        matches.push(found);
        totals.push(total);
    }

    indexes
        .iter()
        .enumerate()
        .map(|(position, index)| {
            let mut lists = Vec::with_capacity(query.len());
            for (found, total) in matches.iter().zip(&totals) {
                let words: Vec<(u32, f32)> = found[position]
                    .iter()
                    .map(|(id, name, typos)| {
                        let (frequency, _) = total[name];
                        (*id, idf(frequency) * TYPO.powi(*typos as i32))
                    })
                    .collect();
                if words.is_empty() {
                    return Vec::new();
                }
                lists.push(index.best(&words, &stats));
            }

            lists.sort_by_key(Vec::len);
            let mut lists = lists.into_iter();
            let mut found = lists.next().unwrap_or_default();
            for other in lists {
                found = intersect(found, &other);
                if found.is_empty() {
                    break;
                }
            }

            // ...and a phrase's words must follow each other in one field.
            for phrase in 0..phrases {
                if found.is_empty() {
                    break;
                }
                let ids: Option<Vec<u32>> = query
                    .iter()
                    .filter(|(_, quoted)| *quoted == Some(phrase))
                    .map(|(word, _)| index.exact(word).map(|(id, _)| id))
                    .collect();
                let Some(ids) = ids else {
                    return Vec::new();
                };
                let candidates: Vec<u32> = found.iter().map(|(slot, _)| *slot).collect();
                let kept = index.phrase(&ids, &candidates, None);
                found.retain(|(slot, _)| kept.binary_search(slot).is_ok());
            }
            found
        })
        .collect()
}

/// The slots of each index whose field at `field` holds every word of `value`, in slot order.
/// With `exact`, the words must follow each other as a phrase; otherwise they may hold typos as a
/// search's do, and with `prefix`, the last word matches as a prefix. A value without a word matches nothing.
pub(crate) fn within(
    indexes: &[&TextIndex],
    field: usize,
    value: &str,
    exact: bool,
    prefix: bool,
) -> Vec<Vec<u32>> {
    let query: Vec<Cow<'_, str>> = words(value).collect();
    indexes
        .iter()
        .map(|index| {
            let mut found: Option<Vec<u32>> = None;
            for (position, word) in query.iter().enumerate() {
                let ids: Vec<u32> = if exact {
                    index.words.id(word).into_iter().collect()
                } else {
                    let prefix = prefix && position == query.len() - 1;
                    index
                        .similar(word, prefix)
                        .into_iter()
                        .map(|(id, _, _)| id)
                        .collect()
                };
                let mut slots: Vec<u32> = ids
                    .into_iter()
                    .flat_map(|id| index.postings(id))
                    .filter(|posting| posting.field as usize == field)
                    .map(|posting| posting.slot)
                    .collect();
                slots.sort_unstable();
                slots.dedup();
                found = Some(match found {
                    None => slots,
                    Some(found) => found
                        .into_iter()
                        .filter(|slot| slots.binary_search(slot).is_ok())
                        .collect(),
                });
            }
            let found = found.unwrap_or_default();
            if !exact {
                return found;
            }
            let ids: Option<Vec<u32>> = query
                .iter()
                .map(|word| index.exact(word).map(|(id, _)| id))
                .collect();
            ids.map_or_else(Vec::new, |ids| index.phrase(&ids, &found, Some(field)))
        })
        .collect()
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

/// One word's postings, from the memtable's list or a segment's packed buffer.
struct Postings<'a> {
    list: &'a [Posting],
    packed: &'a [u8],
    slot: u32,
    bits: u32,
}

impl Iterator for Postings<'_> {
    type Item = Posting;

    fn next(&mut self) -> Option<Posting> {
        if let Some((first, rest)) = self.list.split_first() {
            self.list = rest;
            return Some(*first);
        }
        if self.packed.is_empty() {
            return None;
        }
        // `decode` checked every varint...
        self.slot += varint(&mut self.packed) as u32;
        let packed = varint(&mut self.packed);
        Some(Posting {
            slot: self.slot,
            field: (packed & ((1 << self.bits) - 1)) as u16,
            count: (packed >> self.bits) as u16,
        })
    }
}

/// The positions of `wanted[at]` in what [`TextIndex::positions_of`] returns.
fn of((flat, starts): &(Vec<u32>, Vec<u32>), at: usize) -> &[u32] {
    &flat[starts[at] as usize..starts[at + 1] as usize]
}

/// Read a varint from the front of `bytes`, which holds a whole one.
fn varint(bytes: &mut &[u8]) -> u64 {
    let mut value = 0_u64;
    let mut shift = 0;
    loop {
        let byte = bytes[0];
        *bytes = &bytes[1..];
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

/// How many low bits of a packed posting hold its field.
fn field_bits(fields: usize) -> u32 {
    fields.next_power_of_two().trailing_zeros()
}

fn offset(length: usize) -> u32 {
    u32::try_from(length).expect("a segment's postings take less than 4 GiB")
}
