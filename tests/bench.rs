//! A benchmark of Lexicon on 100,000 documents. Run it with
//! `cargo test --release --test bench -- --ignored --nocapture`.

use std::path::PathBuf;
use std::time::Instant;

use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::model::model;
use laravel::search::Searchable;
use laravel::testing::prelude::*;
use laravel_lexicon::LexiconServiceProvider;
use serde_json::json;

laravel::db::migrations!(fn migrations = "tests/migrations");

#[model(searchable)]
pub struct Post {
    pub id: i64,
    #[search(weight = 3)]
    pub title: String,
    #[search]
    pub body: String,
    #[search(text, filterable)]
    pub category: String,
    #[search(filterable, sortable)]
    pub views: i64,
    #[search(filterable)]
    pub published: bool,
}

impl Searchable for Post {}

const DOCUMENTS: i64 = 100_000;
const WORDS: [&str; 20] = [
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

fn write_snapshot(root: &std::path::Path) {
    let mut seed: u64 = 7;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    let mut text = |count: usize| {
        (0..count)
            .map(|_| format!("{}{}", WORDS[next() % 20], next() % 500))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let version = ulid::Ulid::new().to_string();
    let entries: Vec<_> = (1..=DOCUMENTS)
        .map(|id| {
            let category = ["pasta", "soup", "bread", "coffee"][id as usize % 4];
            json!({
                "version": version,
                "key": id,
                "fields": {
                    "title": text(6),
                    "body": text(60),
                    "category": category,
                    "views": (id * 7919) % 10_000,
                    "published": id % 3 != 0,
                },
            })
        })
        .collect();
    let dir = root.join("lexicon/posts/snapshots");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{version}.json")),
        serde_json::to_vec(&json!({ "entries": entries })).unwrap(),
    )
    .unwrap();
}

fn create(root: PathBuf) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", "sqlite::memory:"),
            ("SEARCH_ENGINE", "lexicon"),
            ("CACHE_STORE", "memory"),
            ("LEXICON_DISK", "lexicon"),
        ])
        .with_config(move |config, _| {
            config
                .section_mut::<Filesystems>()
                .add_disk("lexicon", LocalDisk::new(root));
        })
        .with_providers(|providers| {
            providers.add(LexiconServiceProvider);
        })
        .with_migrations(migrations())
        .refresh_database()
        .create()
}

async fn time<T>(
    name: &str,
    runs: u32,
    search: impl AsyncFn() -> laravel::Result<T>,
) -> laravel::Result<T> {
    let start = Instant::now();
    let mut result = None;
    for _ in 0..runs {
        result = Some(search().await?);
    }
    eprintln!("{name:<40} {:>10.3?}", start.elapsed() / runs);
    Ok(result.unwrap())
}

#[laravel::test]
#[ignore = "benchmark"]
async fn bench() -> laravel::Result<()> {
    let root = std::env::temp_dir().join(format!("lexicon-bench-{}", ulid::Ulid::new()));
    let start = Instant::now();
    write_snapshot(&root);
    let size = std::fs::read_dir(root.join("lexicon/posts/snapshots"))?
        .next()
        .unwrap()?
        .metadata()?
        .len();
    eprintln!(
        "snapshot: {} MB, written in {:?}",
        size / 1_000_000,
        start.elapsed()
    );

    let app = create(root.clone());
    app.scope(async || {
        time("cold: first search (load + build)", 1, async || {
            Post::search("rust42").keys().await
        })
        .await?;
        let hits = time("word", 100, async || Post::search("rust42").keys().await).await?;
        eprintln!("  {} hits", hits.len());
        time("two words", 100, async || {
            Post::search("rust42 pasta7").keys().await
        })
        .await?;
        time("prefix `rust4`", 20, async || {
            Post::search("rust4").keys().await
        })
        .await?;
        time("prefix `carb`", 10, async || {
            Post::search("carb").keys().await
        })
        .await?;
        time("word + filter", 100, async || {
            Post::search("rust42")
                .filter(Post::published.eq(true))
                .keys()
                .await
        })
        .await?;
        time("word + order_by", 100, async || {
            Post::search("rust42")
                .order_by(Post::views.desc())
                .limit(15)
                .keys()
                .await
        })
        .await?;
        time("prefix `carb` + order_by", 10, async || {
            Post::search("carb")
                .order_by(Post::views.desc())
                .limit(15)
                .keys()
                .await
        })
        .await?;
        time("blank + filter + order_by", 10, async || {
            Post::search("")
                .filter(Post::category.eq("pasta"))
                .order_by(Post::views.desc())
                .limit(15)
                .keys()
                .await
        })
        .await?;
        time("paginate word", 100, async || {
            Post::search("rust42").paginate(15).await.map(|_| ())
        })
        .await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
