//! Embeddings, as Lexicon stores and compares them: each one normalized to length 1 and rounded
//! to 8-bit codes with a scale, so a code times the scale approximates each component. A
//! segment also keeps each embedding's sign bits, one per dimension, which a semantic search
//! compares first to pick the candidates it scores with the codes.
//!
//! On real `text-embedding-3-small` embeddings, the codes' cosine similarity stays within 0.0015
//! of the exact one, and scoring the 1,000 nearest by sign bits finds 99.5% of the true top 10.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value as Json;

use super::codec::{Reader, Writer, base64, corrupt, unbase64};

/// An embedding: its 8-bit codes and their scale.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Embedding {
    scale: f32,
    codes: Vec<i8>,
}

impl Embedding {
    /// The embedding of `values`, or `None` when they're all zero or not finite.
    pub(crate) fn of(values: &[f32]) -> Option<Self> {
        let norm = values.iter().map(|value| value * value).sum::<f32>().sqrt();
        let max = values.iter().fold(0_f32, |max, value| max.max(value.abs()));
        if !norm.is_finite() || max == 0.0 {
            return None;
        }
        let scale = max / norm / 127.0;
        Some(Self {
            scale,
            codes: values
                .iter()
                .map(|value| (value / norm / scale).round() as i8)
                .collect(),
        })
    }

    /// The embedding of a JSON array of numbers, as the framework puts in a document.
    pub(crate) fn from_json(value: &Json) -> Option<Self> {
        let values: Vec<f32> = value
            .as_array()?
            .iter()
            .map(|value| value.as_f64().map(|value| value as f32))
            .collect::<Option<_>>()?;
        Self::of(&values)
    }

    pub(crate) fn dimensions(&self) -> usize {
        self.codes.len()
    }

    /// The cosine similarity of two embeddings of the same dimensions.
    pub(crate) fn similarity(&self, other: &Self) -> f32 {
        dot(&self.codes, &other.codes) as f32 * self.scale * other.scale
    }

    /// The sign bits, which [`Vectors::distance`] compares.
    pub(crate) fn bits(&self) -> Vec<u64> {
        signs(&self.codes).collect()
    }
}

/// A log file and a `.docs` file store an embedding as base64 of its scale's bytes, then its codes.
impl Serialize for Embedding {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut bytes = Vec::with_capacity(4 + self.codes.len());
        bytes.extend_from_slice(&self.scale.to_le_bytes());
        bytes.extend(self.codes.iter().map(|code| *code as u8));
        serializer.serialize_str(&base64(&bytes))
    }
}

impl<'de> Deserialize<'de> for Embedding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        let bytes = unbase64(&text).ok_or_else(|| D::Error::custom("an embedding isn't base64"))?;
        let (scale, codes) = bytes
            .split_first_chunk::<4>()
            .ok_or_else(|| D::Error::custom("an embedding is truncated"))?;
        Ok(Self {
            scale: f32::from_le_bytes(*scale),
            codes: codes.iter().map(|code| *code as i8).collect(),
        })
    }
}

/// The embeddings of a segment's slots that have one, in slot order.
#[derive(Default)]
pub(crate) struct Vectors {
    dimensions: usize,
    /// Each row's slot.
    slots: Vec<u32>,
    scales: Vec<f32>,
    /// Each row's codes, `dimensions` each.
    codes: Vec<i8>,
    /// Each row's sign bits, [`words`](Self::words) each.
    bits: Vec<u64>,
}

impl Vectors {
    /// Vectors of `dimensions`, or none at all for a model without embeddings.
    pub(crate) fn new(dimensions: Option<u32>) -> Self {
        Self {
            dimensions: dimensions.unwrap_or(0) as usize,
            ..Self::default()
        }
    }

    /// Add the embedding of `slot`, which comes after every slot added before, unless it has
    /// other dimensions, as one written before the model's dimensions changed does.
    pub(crate) fn push(&mut self, slot: u32, embedding: &Embedding) {
        if self.dimensions == 0 || embedding.dimensions() != self.dimensions {
            return;
        }
        self.slots.push(slot);
        self.scales.push(embedding.scale);
        self.codes.extend_from_slice(&embedding.codes);
        self.bits.extend(signs(&embedding.codes));
    }

    /// Make room for `rows` more embeddings at once, so a large segment's codes aren't copied
    /// each time they outgrow their buffer.
    pub(crate) fn reserve(&mut self, rows: usize) {
        if self.dimensions == 0 {
            return;
        }
        self.slots.reserve_exact(rows);
        self.scales.reserve_exact(rows);
        self.codes.reserve_exact(rows * self.dimensions);
        self.bits.reserve_exact(rows * self.words());
    }

    /// How many of the rows `live` keeps, by slot.
    pub(crate) fn live(&self, live: &[bool]) -> usize {
        self.slots
            .iter()
            .filter(|slot| live.get(**slot as usize).copied().unwrap_or(false))
            .count()
    }

    pub(crate) const fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    fn words(&self) -> usize {
        self.dimensions.div_ceil(64)
    }

    /// The embedding of `slot`, if it has one.
    pub(crate) fn get(&self, slot: u32) -> Option<Embedding> {
        let row = self.slots.binary_search(&slot).ok()?;
        Some(Embedding {
            scale: self.scales[row],
            codes: self.codes[row * self.dimensions..][..self.dimensions].to_vec(),
        })
    }

    pub(crate) fn slot(&self, row: usize) -> u32 {
        self.slots[row]
    }

    /// How many sign bits of each row differ from `bits`: the fewer, the closer.
    pub(crate) fn distances(&self, bits: &[u64]) -> Vec<u32> {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("popcnt") {
            // SAFETY: the CPU counts bits with `popcnt`, as checked above...
            return unsafe { distances_popcnt(&self.bits, bits, self.words()) };
        }
        distances(&self.bits, bits, self.words())
    }

    /// The cosine similarity of each row to `query`.
    pub(crate) fn similarities(&self, query: &Embedding) -> Vec<f32> {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU has AVX2, as checked above...
            return unsafe { similarities_avx2(self, query) };
        }
        similarities(self, query)
    }

    /// The cosine similarity of the row to `query`.
    pub(crate) fn similarity(&self, row: usize, query: &Embedding) -> f32 {
        let codes = &self.codes[row * self.dimensions..][..self.dimensions];
        dot(codes, &query.codes) as f32 * self.scales[row] * query.scale
    }

    /// How many bytes [`encode_head`](Self::encode_head) and [`encode_rows`](Self::encode_rows)
    /// write for every row.
    pub(crate) fn encoded_len(&self) -> usize {
        let varint = |value: u64| (64 - value.max(1).leading_zeros() as usize).div_ceil(7);
        varint(self.dimensions as u64)
            + varint(self.len() as u64)
            + self
                .slots
                .iter()
                .map(|slot| varint(u64::from(*slot)) + 4 + self.dimensions)
                .sum::<usize>()
    }

    pub(crate) fn encode_head(&self, out: &mut Writer) {
        out.varint(self.dimensions as u64);
        out.varint(self.len() as u64);
    }

    pub(crate) fn encode_rows(&self, rows: std::ops::Range<usize>, out: &mut Writer) {
        for row in rows {
            out.varint(u64::from(self.slots[row]));
            out.0.extend_from_slice(&self.scales[row].to_le_bytes());
            out.0.extend(
                self.codes[row * self.dimensions..][..self.dimensions]
                    .iter()
                    .map(|code| *code as u8),
            );
        }
    }

    /// Read vectors that [`encode`](Self::encode) wrote for a segment of `slots` slots and a
    /// model of `dimensions`.
    pub(crate) fn decode(
        dimensions: Option<u32>,
        input: &mut Reader<'_>,
        slots: usize,
    ) -> laravel::Result<Self> {
        let mut vectors = Self::new(dimensions);
        if input.u32()? as usize != vectors.dimensions {
            return Err(corrupt());
        }
        let rows = input.count()?;
        let mut previous = None;
        for _ in 0..rows {
            let slot = input.u32()?;
            if slot as usize >= slots || previous.is_some_and(|previous| previous >= slot) {
                return Err(corrupt());
            }
            previous = Some(slot);
            let scale: [u8; 4] = input.take(4)?.try_into().map_err(|_| corrupt())?;
            let codes = input.take(vectors.dimensions)?;
            vectors.push(
                slot,
                &Embedding {
                    scale: f32::from_le_bytes(scale),
                    codes: codes.iter().map(|code| *code as i8).collect(),
                },
            );
        }
        Ok(vectors)
    }
}

/// The candidates a semantic search scores, nearest by sign bits, out of every document.
pub(crate) const RESCORE: usize = 1000;

/// Inlined into its callers, so each compiles with their target features.
#[inline(always)]
fn distances(rows: &[u64], bits: &[u64], words: usize) -> Vec<u32> {
    if words == 0 {
        return Vec::new();
    }
    rows.chunks_exact(words)
        .map(|row| {
            row.iter()
                .zip(bits)
                .map(|(left, right)| (left ^ right).count_ones())
                .sum()
        })
        .collect()
}

/// [`distances`] with the `popcnt` instruction, which baseline x86-64 builds don't assume, and
/// without which counting bits takes several times as long.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "popcnt")]
fn distances_popcnt(rows: &[u64], bits: &[u64], words: usize) -> Vec<u32> {
    distances(rows, bits, words)
}

/// Inlined into its callers, so each compiles with their target features. Plain loops, not
/// closures, so nothing it calls lands in another codegen unit, out of their reach.
#[inline(always)]
fn similarities(vectors: &Vectors, query: &Embedding) -> Vec<f32> {
    let mut out = Vec::with_capacity(vectors.len());
    for row in 0..vectors.len() {
        let codes = &vectors.codes[row * vectors.dimensions..][..vectors.dimensions];
        out.push(dot(codes, &query.codes) as f32 * vectors.scales[row] * query.scale);
    }
    out
}

/// [`similarities`] with AVX2, which baseline x86-64 builds don't assume, and which multiplies
/// codes about three times as fast.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn similarities_avx2(vectors: &Vectors, query: &Embedding) -> Vec<f32> {
    similarities(vectors, query)
}

/// One bit per code, set when the code is positive, 64 to a word.
fn signs(codes: &[i8]) -> impl Iterator<Item = u64> + '_ {
    codes.chunks(64).map(|chunk| {
        chunk.iter().enumerate().fold(0_u64, |word, (bit, code)| {
            word | (u64::from(*code > 0) << bit)
        })
    })
}

/// The dot product of two lists of codes of the same length, in 32 lanes of 16-bit products, so
/// the compiler vectorizes it into multiply-and-add instructions.
#[inline(always)]
fn dot(left: &[i8], right: &[i8]) -> i32 {
    let (left_chunks, left_rest) = left.as_chunks::<32>();
    let (right_chunks, right_rest) = right.as_chunks::<32>();
    let mut sums = [0_i32; 32];
    for chunk in 0..left_chunks.len().min(right_chunks.len()) {
        let (left, right) = (&left_chunks[chunk], &right_chunks[chunk]);
        for lane in 0..32 {
            sums[lane] += i32::from(i16::from(left[lane]) * i16::from(right[lane]));
        }
    }
    let mut sum = 0;
    for lane in sums {
        sum += lane;
    }
    for position in 0..left_rest.len().min(right_rest.len()) {
        sum += i32::from(left_rest[position]) * i32::from(right_rest[position]);
    }
    sum
}
