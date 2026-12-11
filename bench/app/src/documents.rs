//! The documents and embeddings the benchmark generates: the same words, seed, and shape as
//! Lexicon's own benchmarks, so the numbers compare with theirs.

use laravel::db::Vector;

/// The words documents are made of, each with a number from 0 to 499, as in `rust42`.
pub const WORDS: [&str; 20] = [
    "rust",
    "pasta",
    "laravel",
    "search",
    "engine",
    "storage",
    "object",
    "memory",
    "index",
    "query",
    "carbonara",
    "ramen",
    "bread",
    "coffee",
    "guide",
    "home",
    "quick",
    "slow",
    "pan",
    "steel",
];

pub const CATEGORIES: [&str; 4] = ["pasta", "soup", "bread", "coffee"];

/// One generated row.
pub struct Row {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub category: &'static str,
    pub views: i64,
    pub published: bool,
}

/// The rows with IDs 1 to `count`, the same on every run.
pub fn rows(count: i64) -> impl Iterator<Item = Row> {
    let mut seed: u64 = 7;
    let mut next = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    (1..=count).map(move |id| {
        let mut text = |words: usize| {
            (0..words)
                .map(|_| format!("{}{}", WORDS[next() % 20], next() % 500))
                .collect::<Vec<_>>()
                .join(" ")
        };
        Row {
            id,
            title: text(6),
            body: text(60),
            category: CATEGORIES[id as usize % 4],
            views: (id * 7919) % 10_000,
            published: id % 3 != 0,
        }
    })
}

/// A stand-in for an embedding model: each word adds to the dimension its letters pick, so texts
/// that share words point the same way. It costs nothing to run, so imports time Lexicon rather
/// than an embedding API.
pub fn embed(text: &str) -> Vector {
    let mut vector = vec![0.0_f32; 64];
    vector[63] = 0.1;
    for word in text.split_whitespace() {
        let stem = word.trim_end_matches(|c: char| c.is_ascii_digit());
        let hash = stem.bytes().fold(2166136261_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(16777619)
        });
        vector[hash as usize % 63] += 1.0;
    }
    Vector::from(vector)
}
