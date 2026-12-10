//! The DBpedia dataset that `prepare.sh` converts: each row's title and text, and its OpenAI
//! `text-embedding-3-small` embedding.
//!
//! The first [`CORPUS`] rows are the documents an import indexes, and the queries come from the
//! last 1,000 rows, which no index holds. Row `n` is the article with ID `n + 1`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

pub const DIMENSIONS: usize = 1536;

/// The most rows an import indexes; the rows after it are held out for queries.
pub const CORPUS: usize = 99_000;

#[derive(Deserialize)]
pub struct Document {
    pub title: String,
    pub text: String,
}

/// The synthetic fields each row gets for filters and sorts, the same on every engine.
pub fn category(row: usize) -> &'static str {
    ["history", "science", "sport", "arts"][row % 4]
}

pub fn views(row: usize) -> i64 {
    (row as i64 * 7919) % 10_000
}

pub fn published(row: usize) -> bool {
    !row.is_multiple_of(3)
}

/// One search, made from a held-out row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Query {
    pub row: usize,
    /// The row's title, which semantic and hybrid searches use as their terms.
    pub title: String,
    /// The title's first word of four letters or more.
    pub word: String,
    /// The title's first two words, or `word` when it has one.
    pub words: String,
    /// The first three letters of `word`.
    pub prefix: String,
}

pub struct Dataset {
    dir: PathBuf,
}

impl Dataset {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn documents(&self) -> impl Iterator<Item = Document> {
        let file = File::open(self.dir.join("documents.jsonl")).unwrap_or_else(|error| {
            panic!("{}: {error}; run bench/prepare.sh", self.dir.display())
        });
        BufReader::new(file)
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
    }

    /// `count` queries from the held-out rows, skipping titles without a usable word and repeated
    /// titles, so each title names one row.
    pub fn queries(&self, count: usize) -> Vec<Query> {
        let mut seen = std::collections::HashSet::new();
        self.documents()
            .enumerate()
            .skip(CORPUS)
            .filter_map(|(row, document)| {
                let words: Vec<String> = document
                    .title
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|word| word.chars().count() >= 2)
                    .map(str::to_lowercase)
                    .collect();
                let word = words
                    .iter()
                    .find(|word| {
                        word.chars().count() >= 4 && word.chars().all(char::is_alphabetic)
                    })?
                    .clone();
                if !seen.insert(document.title.clone()) {
                    return None;
                }
                Some(Query {
                    row,
                    words: if words.len() >= 2 {
                        words[..2].join(" ")
                    } else {
                        word.clone()
                    },
                    prefix: word.chars().take(3).collect(),
                    word,
                    title: document.title,
                })
            })
            .take(count)
            .collect()
    }

    pub fn vectors_path(&self) -> PathBuf {
        self.dir.join("vectors.f32")
    }
}

/// Reads one row's embedding from `vectors.f32` without holding the file in memory, so the
/// embedder adds nothing to a process's memory.
pub fn vector(path: &Path, row: usize) -> Vec<f32> {
    static FILE: OnceLock<File> = OnceLock::new();
    let file = FILE.get_or_init(|| File::open(path).unwrap());
    let mut bytes = vec![0_u8; DIMENSIONS * 4];
    file.read_exact_at(&mut bytes, (row * DIMENSIONS * 4) as u64)
        .unwrap();
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

/// The exact 10 nearest rows to each query, by cosine similarity, among every row and among the
/// published rows, as article IDs.
#[derive(Debug, Serialize, Deserialize)]
pub struct Truth {
    pub rows: usize,
    pub nearest: HashMap<usize, Nearest>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Nearest {
    pub all: Vec<i64>,
    pub published: Vec<i64>,
}

pub const K: usize = 10;

impl Truth {
    /// Compare each query with each of the first `rows` rows. Holds every embedding in memory,
    /// about 600 MB, so run it outside the benchmark's memory limit.
    pub fn compute(dataset: &Dataset, rows: usize, queries: &[Query]) -> Self {
        let bytes = std::fs::read(dataset.vectors_path()).unwrap();
        let all: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        drop(bytes);
        let row = |n: usize| &all[n * DIMENSIONS..(n + 1) * DIMENSIONS];
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        let norms: Vec<f32> = (0..rows).map(|n| dot(row(n), row(n)).sqrt()).collect();

        let nearest = queries
            .iter()
            .map(|query| {
                let q = row(query.row);
                let q_norm = dot(q, q).sqrt();
                let mut scores: Vec<(f32, usize)> = (0..rows)
                    .map(|n| (dot(row(n), q) / (norms[n] * q_norm), n))
                    .collect();
                scores.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
                let ids = |keep: &dyn Fn(usize) -> bool| -> Vec<i64> {
                    scores
                        .iter()
                        .filter(|(_, n)| keep(*n))
                        .take(K)
                        .map(|(_, n)| *n as i64 + 1)
                        .collect()
                };
                (
                    query.row,
                    Nearest {
                        all: ids(&|_| true),
                        published: ids(&published),
                    },
                )
            })
            .collect();

        Self { rows, nearest }
    }
}
