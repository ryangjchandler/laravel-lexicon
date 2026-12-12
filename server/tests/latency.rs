//! Search latency over HTTP against the same searches run on the engine in-process, as the
//! embedded Laravel adapter runs them, on the 100,000 documents of the adapter's `tests/bench.rs`.
//! Run it with
//!
//! ```shell
//! cargo test --release -p lexicon-server --test latency -- --ignored --nocapture
//! ```
//!
//! With `LEXICON_BENCH_URL` and `LEXICON_BENCH_KEY`, it imports into and searches a running
//! server instead, such as a container, and skips the in-process numbers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lexicon_engine::{Filter, Index, Lexicon, Operator, Query, Ranking, Sort};
use lexicon_server::{Config, ObjectStorage, Server};
use object_store::memory::InMemory;
use serde_json::{Value, json};

const DOCUMENTS: usize = 100_000;
const BATCH: usize = 500;
const RUNS: usize = 200;
const CATEGORIES: [&str; 4] = ["pasta", "soup", "bread", "coffee"];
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

/// The same generated documents as the adapter's benchmark.
fn documents() -> Vec<Value> {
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
    (1..=DOCUMENTS)
        .map(|id| {
            json!({ "key": id, "fields": {
                "title": text(6),
                "body": text(60),
                "category": CATEGORIES[id % 4],
                "views": (id * 7919) % 10_000,
                "published": id % 3 != 0,
            } })
        })
        .collect()
}

fn settings() -> Value {
    json!({ "fields": [
        { "name": "title", "text": true, "weight": 3 },
        { "name": "body", "text": true },
        { "name": "category", "text": true, "filter": true },
        { "name": "views", "filter": true, "sort": true },
        { "name": "published", "filter": true },
    ] })
}

/// Each search as the server's request body.
fn searches() -> Vec<(&'static str, Value)> {
    vec![
        ("word, 1,000 keys", json!({ "q": "rust42" })),
        ("word, 15 keys", json!({ "q": "rust42", "limit": 15 })),
        ("two words", json!({ "q": "rust42 pasta7", "limit": 15 })),
        ("prefix `rust4`", json!({ "q": "rust4", "limit": 15 })),
        ("prefix `carb`", json!({ "q": "carb", "limit": 15 })),
        (
            "word + filter",
            json!({ "q": "rust42", "limit": 15,
                    "filters": [{ "field": "published", "value": true }] }),
        ),
        (
            "word + order_by",
            json!({ "q": "rust42", "limit": 15,
                    "sort": [{ "field": "views", "descending": true }] }),
        ),
        (
            "prefix `carb` + order_by",
            json!({ "q": "carb", "limit": 15,
                    "sort": [{ "field": "views", "descending": true }] }),
        ),
        (
            "blank + filter + order_by",
            json!({ "limit": 15,
                    "filters": [{ "field": "category", "value": "pasta" }],
                    "sort": [{ "field": "views", "descending": true }] }),
        ),
    ]
}

/// The same search as the engine's query, as the embedded adapter builds it.
fn query(body: &Value) -> Query<'_> {
    Query {
        terms: body["q"].as_str().unwrap_or_default(),
        ranking: Ranking::Text,
        filters: body["filters"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|filter| Filter {
                field: filter["field"].as_str().unwrap(),
                operator: Operator::Eq,
                value: &filter["value"],
            })
            .collect(),
        sort: body["sort"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|sort| Sort {
                field: sort["field"].as_str().unwrap(),
                descending: sort["descending"].as_bool().unwrap_or(false),
            })
            .collect(),
        offset: 0,
        limit: body["limit"].as_u64(),
        facets: Vec::new(),
        facet_limit: None,
    }
}

/// The median and 99th percentile of `times`.
fn percentiles(mut times: Vec<Duration>) -> (Duration, Duration) {
    times.sort();
    (times[times.len() / 2], times[times.len() * 99 / 100])
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark"]
async fn latency() {
    let external = std::env::var("LEXICON_BENCH_URL").ok();
    let key = std::env::var("LEXICON_BENCH_KEY").unwrap_or_else(|_| "bench".to_owned());
    let mut local: Option<(Arc<Lexicon>, Index)> = None;
    let url = match external {
        Some(url) => url.trim_end_matches('/').to_owned(),
        None => {
            let server = Server::new(
                Config {
                    key: Some(key.clone()),
                    ..Config::default()
                },
                ObjectStorage::new(Arc::new(InMemory::new())),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let lexicon = server.lexicon(lexicon_server::DEFAULT_APP);
            tokio::spawn(async move { axum::serve(listener, server.router).await });
            local = Some((
                lexicon,
                Index {
                    name: String::new(),
                    model: "".into(),
                    key: "id".into(),
                    fields: Vec::new(),
                    dimensions: None,
                },
            ));
            format!("http://{address}")
        }
    };
    let client = reqwest::Client::new();
    let call = |path: &str| client.post(format!("{url}{path}")).bearer_auth(&key);

    let index = format!("bench-{}", std::process::id());
    let created = client
        .put(format!("{url}/indexes/{index}"))
        .bearer_auth(&key)
        .json(&settings())
        .send()
        .await
        .unwrap();
    assert!(
        created.status().is_success(),
        "{}",
        created.text().await.unwrap()
    );

    // An import in batches of 500, as `search:import` sends them...
    let documents = documents();
    let started = Instant::now();
    for batch in documents.chunks(BATCH) {
        let response = call(&format!("/indexes/{index}/documents"))
            .json(&json!({ "documents": batch }))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{}",
            response.text().await.unwrap()
        );
    }
    let imported = started.elapsed();
    eprintln!(
        "import: {DOCUMENTS} documents in {:.1}s, {:.1} ms per batch of {BATCH}",
        imported.as_secs_f64(),
        ms(imported) / (DOCUMENTS / BATCH) as f64,
    );

    // ...then compaction, so both sides search segments, as a server does once it's idle.
    if let Some((lexicon, _)) = &local {
        lexicon.refresh().await.unwrap();
    } else {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    // The engine's index for the in-process side, as the server holds it.
    if let Some((_, engine_index)) = &mut local {
        let settings = client
            .get(format!("{url}/indexes/{index}"))
            .bearer_auth(&key)
            .send()
            .await
            .unwrap();
        assert!(settings.status().is_success());
        *engine_index = Index {
            name: index.clone(),
            model: index.clone().into(),
            key: "id".into(),
            fields: settings::fields(),
            dimensions: None,
        };
    }

    eprintln!();
    eprintln!(
        "{:<28} {:>10} {:>10} {:>10} {:>10} {:>10}",
        "search", "engine p50", "engine p99", "HTTP p50", "HTTP p99", "overhead"
    );
    for (name, body) in searches() {
        let path = format!("/indexes/{index}/search");
        // Warm both up, so the first search's sort of new words isn't counted...
        let expected = call(&path).json(&body).send().await.unwrap();
        let expected: Value = expected.json().await.unwrap();

        let engine = match &local {
            Some((lexicon, engine_index)) => {
                let query = query(&body);
                let found = lexicon.search(engine_index, &query).await.unwrap();
                assert_eq!(json!(found.keys), expected["keys"], "{name}");
                let mut times = Vec::with_capacity(RUNS);
                for _ in 0..RUNS {
                    let started = Instant::now();
                    lexicon.search(engine_index, &query).await.unwrap();
                    times.push(started.elapsed());
                }
                Some(percentiles(times))
            }
            None => None,
        };

        let mut times = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let started = Instant::now();
            let response = call(&path).json(&body).send().await.unwrap();
            let _: Value = response.json().await.unwrap();
            times.push(started.elapsed());
        }
        let (http50, http99) = percentiles(times);
        match engine {
            Some((engine50, engine99)) => eprintln!(
                "{name:<28} {:>9.3}ms {:>9.3}ms {:>9.3}ms {:>9.3}ms {:>9.3}ms",
                ms(engine50),
                ms(engine99),
                ms(http50),
                ms(http99),
                ms(http50) - ms(engine50),
            ),
            None => eprintln!(
                "{name:<28} {:>10} {:>10} {:>9.3}ms {:>9.3}ms {:>10}",
                "-",
                "-",
                ms(http50),
                ms(http99),
                "-"
            ),
        }
    }

    client
        .delete(format!("{url}/indexes/{index}"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
}

mod settings {
    use lexicon_engine::Field;

    /// The fields of [`super::settings`], as the server builds them.
    pub fn fields() -> Vec<Field> {
        let field = |name: &'static str, text: bool, weight: u32, filter: bool, sort: bool| Field {
            name: name.into(),
            text,
            weight,
            filter,
            sort,
        };
        vec![
            field("title", true, 3, false, false),
            field("body", true, 1, false, false),
            field("category", true, 1, true, false),
            field("views", false, 1, true, true),
            field("published", false, 1, true, false),
        ]
    }
}
