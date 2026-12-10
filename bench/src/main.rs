//! Runs the same search workloads against Lexicon and external engines, through
//! `laravel::search`, the way an application uses them. `bench/run.sh` drives it; each phase runs
//! as its own process so cold starts and memory are measured from a fresh process:
//!
//! - `truth`: the exact nearest neighbors of each semantic query, for recall.
//! - `seed`: writes the dataset's rows to the SQLite database.
//! - `import`: creates the index and runs `search:import`, synchronously or through the queue.
//! - `search`: times the first search of a new process, then each search workload.
//! - `report`: prints the run's stamp and results as Markdown, as `BENCHMARKS.md` holds them.
//!
//! Settings come from environment variables: `BENCH_ENGINE` (`lexicon`, `meilisearch`, or
//! `typesense`), `BENCH_LABEL` (its column in the results), `BENCH_COMMIT` (the Lexicon commit
//! measured), `BENCH_WORKLOAD` (`text` or `semantic`), `BENCH_ROWS`, `BENCH_QUERIES`,
//! `BENCH_QUEUED`, `BENCH_DATA` (the prepared dataset), `BENCH_WORK` (the database, Lexicon's
//! disk, `run.json`, and `results.jsonl`), `BENCH_SERVER_PID` (an external engine's process, for
//! its memory), `BENCH_TIMEOUT` (how long an import may take, in seconds), and `BENCH_COLD_SINCE`
//! (when the cold start began, in Unix milliseconds). Each engine's own variables, such as
//! `MEILISEARCH_HOST`, pass through.

mod dataset;
mod memory;
mod report;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::db::Vector;
use laravel::http::client;
use laravel::model::{model, row};
use laravel::search::Searchable;
use laravel::testing::prelude::*;
use laravel_lexicon::LexiconServiceProvider;
use serde_json::{Value as Json, json};

use crate::dataset::{CORPUS, Dataset, K, Query, Truth};
use crate::memory::{Counting, Heap, Resident};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

laravel::db::migrations!(fn migrations = "migrations");

/// A text-only index of the dataset.
#[model(searchable(index = "articles"))]
pub struct Article {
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

impl Searchable for Article {}

/// The same rows with their embeddings, in an index of their own.
#[model(
    table = "articles",
    searchable(index = "embedded_articles", embedding(dimensions = 1536))
)]
pub struct EmbeddedArticle {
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

impl Searchable for EmbeddedArticle {
    /// The embedder looks each row's embedding up in the dataset by its row number.
    fn embedding_input(&self) -> Option<String> {
        Some(format!("row {}", self.id - 1))
    }
}

struct Settings {
    engine: String,
    /// The engine's column in the results, such as `lexicon (1G)`.
    label: String,
    /// The Lexicon commit that the results measure, from `bench/run.sh`.
    commit: String,
    workload: String,
    rows: usize,
    queries: usize,
    queued: bool,
    data: PathBuf,
    work: PathBuf,
    server_pid: Option<u32>,
    timeout: Duration,
}

impl Settings {
    fn from_env() -> Self {
        let var =
            |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
        let bench = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rows: usize = var("BENCH_ROWS", "99000").parse().unwrap();
        assert!(rows <= CORPUS, "BENCH_ROWS is at most {CORPUS}");

        let engine = var("BENCH_ENGINE", "lexicon");
        Self {
            label: var("BENCH_LABEL", &engine),
            commit: var("BENCH_COMMIT", "unknown"),
            engine,
            workload: var("BENCH_WORKLOAD", "text"),
            rows,
            queries: var("BENCH_QUERIES", "100").parse().unwrap(),
            queued: var("BENCH_QUEUED", "false") == "true",
            data: std::env::var("BENCH_DATA")
                .map_or_else(|_| bench.join("data/dbpedia"), PathBuf::from),
            work: std::env::var("BENCH_WORK")
                .map_or_else(|_| bench.join("data/work"), PathBuf::from),
            timeout: Duration::from_secs(var("BENCH_TIMEOUT", "1200").parse().unwrap()),
            server_pid: std::env::var("BENCH_SERVER_PID")
                .ok()
                .and_then(|pid| pid.parse().ok()),
        }
    }

    fn semantic(&self) -> bool {
        self.workload == "semantic"
    }

    fn model(&self) -> &'static str {
        if self.semantic() {
            "EmbeddedArticle"
        } else {
            "Article"
        }
    }

    /// Writes each measurement as a line of `results.jsonl`.
    fn record(&self, metric: &str, value: f64, unit: &str) {
        use std::io::Write;

        eprintln!(
            "{:<12} {:<9} {metric:<48} {value:>12.2} {unit}",
            self.label, self.workload
        );
        let line = json!({
            "commit": self.commit,
            "engine": self.label,
            "workload": self.workload,
            "rows": self.rows,
            "metric": metric,
            "value": value,
            "unit": unit,
        });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.work.join("results.jsonl"))
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    /// Records the memory of this process and, for an external engine, of its server.
    fn memory(&self, stage: &str) {
        const MIB: f64 = 1024.0 * 1024.0;
        let app = Resident::of(None).unwrap_or_default();
        let heap = Heap::now();
        self.record(&format!("app RSS {stage}"), app.rss as f64 / MIB, "MiB");
        self.record(
            &format!("app peak RSS {stage}"),
            app.peak as f64 / MIB,
            "MiB",
        );
        self.record(&format!("app heap {stage}"), heap.live as f64 / MIB, "MiB");
        self.record(
            &format!("app peak heap {stage}"),
            heap.peak as f64 / MIB,
            "MiB",
        );
        if let Some(server) = self.server_pid.and_then(|pid| Resident::of(Some(pid))) {
            self.record(
                &format!("engine RSS {stage}"),
                server.rss as f64 / MIB,
                "MiB",
            );
            self.record(
                &format!("engine peak RSS {stage}"),
                server.peak as f64 / MIB,
                "MiB",
            );
        }
    }
}

fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(Settings::from_env)
}

/// The held-out row each query title names, for the embedder.
fn query_rows() -> &'static HashMap<String, usize> {
    static ROWS: OnceLock<HashMap<String, usize>> = OnceLock::new();
    ROWS.get_or_init(|| {
        Dataset::new(&settings().data)
            .queries(settings().queries)
            .into_iter()
            .map(|query| (query.title, query.row))
            .collect()
    })
}

/// The embedding of a document's `row N` input or of a query's title.
fn embed(text: &str) -> laravel::Result<Vector> {
    let row = match text.strip_prefix("row ") {
        Some(row) => row
            .parse()
            .map_err(|error: std::num::ParseIntError| laravel::Error::msg(error.to_string()))?,
        None => *query_rows()
            .get(text)
            .ok_or_else(|| laravel::Error::msg(format!("no embedding for `{text}`")))?,
    };

    Ok(Vector::from(dataset::vector(
        &Dataset::new(&settings().data).vectors_path(),
        row,
    )))
}

fn app() -> Application {
    let settings = settings();
    let disk = settings.work.join("lexicon");
    let database = format!(
        "sqlite://{}?mode=rwc",
        settings.work.join("database.sqlite").display()
    );
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", database.as_str()),
            ("SEARCH_ENGINE", settings.engine.as_str()),
            ("SEARCH_PREFIX", "bench_"),
            (
                "SEARCH_QUEUE",
                if settings.queued { "true" } else { "false" },
            ),
            ("QUEUE_CONNECTION", "database"),
            ("CACHE_STORE", "memory"),
            ("LEXICON_DISK", "lexicon"),
        ])
        .with_config(move |config, _| {
            config
                .section_mut::<Filesystems>()
                .add_disk("lexicon", LocalDisk::new(disk));
        })
        .with_providers(|providers| {
            providers.add(LexiconServiceProvider);
        })
        .with_services(|app| {
            app.search().embed_with(|texts: Vec<String>| async move {
                texts.iter().map(|text| embed(text)).collect()
            });
        })
        .with_migrations(migrations())
        .create()
}

async fn command(app: &Application, line: &str) -> laravel::Result<()> {
    let result = app.command(line).await;
    if result.exit_code() != 0 {
        return Err(laravel::Error::msg(format!(
            "`{line}` failed: {}",
            result.output()
        )));
    }
    Ok(())
}

async fn seed() -> laravel::Result<()> {
    let settings = settings();
    let app = app();
    command(&app, "migrate").await?;
    let documents: Vec<_> = Dataset::new(&settings.data)
        .documents()
        .take(settings.rows)
        .collect();
    app.scope(async || {
        for (chunk, documents) in documents.chunks(1000).enumerate() {
            let rows = documents.iter().enumerate().map(|(offset, document)| {
                let row = chunk * 1000 + offset;
                row!(Article {
                    title: document.title.clone(),
                    body: document.text.clone(),
                    category: dataset::category(row),
                    views: dataset::views(row),
                    published: dataset::published(row),
                })
            });
            Article::insert(rows).await?;
        }
        let last = Article::query().max(Article::id).await?;
        // Ground truth names rows by ID, so row `n` must be ID `n + 1`...
        assert_eq!(last, Some(settings.rows as i64));
        Ok::<_, laravel::Error>(())
    })
    .await
}

async fn import() -> laravel::Result<()> {
    let settings = settings();
    let model = settings.model();
    let app = app();
    settings.memory("before import");
    command(&app, &format!("search:delete-index {model}")).await?;
    command(&app, &format!("search:index {model}")).await?;

    let start = Instant::now();
    command(&app, &format!("search:import {model}")).await?;
    let mode = if settings.queued { "queued" } else { "sync" };
    if settings.queued {
        settings.record(
            &format!("import ({mode}): dispatch"),
            start.elapsed().as_secs_f64(),
            "s",
        );
        command(&app, "queue:work --stop-when-empty").await?;
    }
    if let Err(error) = app
        .scope(async || indexed(settings, start, mode).await)
        .await
    {
        // The engine's memory when it timed out shows how far it got...
        settings.memory(&format!("after import ({mode})"));
        return Err(error);
    }
    let elapsed = start.elapsed().as_secs_f64();
    settings.record(&format!("import ({mode}): until searchable"), elapsed, "s");
    settings.record(
        &format!("import ({mode}): throughput"),
        settings.rows as f64 / elapsed,
        "rows/s",
    );

    if settings.engine == "lexicon" {
        // Writes are durable and searchable as log files; a refresh compacts any due remainder...
        let start = Instant::now();
        app.tick("lexicon-refresh").await?;
        settings.record(
            &format!("import ({mode}): final compaction"),
            start.elapsed().as_secs_f64(),
            "s",
        );
    }
    settings.memory(&format!("after import ({mode})"));

    Ok(())
}

/// Waits until the engine has indexed every write: Meilisearch indexes in the background, while
/// Lexicon and Typesense have when the import returns. Gives up `BENCH_TIMEOUT` seconds after
/// the import started, 1,200 by default.
async fn indexed(settings: &Settings, start: Instant, mode: &str) -> laravel::Result<()> {
    if settings.engine != "meilisearch" {
        return Ok(());
    }
    let host = std::env::var("MEILISEARCH_HOST").unwrap_or_else(|_| "http://localhost:7700".into());
    loop {
        let response = client::get(format!("{host}/tasks?statuses=enqueued,processing&limit=1"))
            .send()
            .await?;
        let tasks: Json = response.json()?;
        if tasks["results"].as_array().is_some_and(Vec::is_empty) {
            break;
        }
        if start.elapsed() > settings.timeout {
            settings.record(
                &format!("import ({mode}): timed out after"),
                settings.timeout.as_secs_f64(),
                "s",
            );
            let index = if settings.semantic() {
                "embedded_articles"
            } else {
                "articles"
            };
            let response = client::get(format!("{host}/indexes/bench_{index}/stats"))
                .send()
                .await?;
            let stats: Json = response.json()?;
            settings.record(
                &format!("import ({mode}): rows indexed by the timeout"),
                stats["numberOfDocuments"].as_f64().unwrap_or_default(),
                "",
            );
            return Err(laravel::Error::msg(
                "the engine didn't finish indexing in time",
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let response = client::get(format!("{host}/tasks?statuses=failed&limit=1"))
        .send()
        .await?;
    let failed: Json = response.json()?;
    if let Some(task) = failed["results"].as_array().and_then(|tasks| tasks.first()) {
        return Err(laravel::Error::msg(format!(
            "Meilisearch failed a task: {task}"
        )));
    }

    Ok(())
}

type Keys = Pin<Box<dyn Future<Output = laravel::Result<Vec<i64>>> + Send>>;

/// One search workload, run once per query.
struct Case {
    name: &'static str,
    search: fn(&Query) -> Keys,
    /// The exact results to compare with for recall, if any.
    truth: Option<fn(&dataset::Nearest) -> &Vec<i64>>,
}

fn text_cases() -> Vec<Case> {
    vec![
        Case {
            name: "word",
            search: |query| Article::search(&query.word).limit(10).keys(),
            truth: None,
        },
        Case {
            name: "two words",
            search: |query| Article::search(&query.words).limit(10).keys(),
            truth: None,
        },
        Case {
            name: "prefix (3 letters)",
            search: |query| Article::search(&query.prefix).limit(10).keys(),
            truth: None,
        },
        Case {
            name: "word + 2 filters",
            search: |query| {
                Article::search(&query.word)
                    .filter(Article::published.eq(true))
                    .filter(Article::views.ge(5000))
                    .limit(10)
                    .keys()
            },
            truth: None,
        },
        Case {
            name: "word + sort",
            search: |query| {
                Article::search(&query.word)
                    .order_by(Article::views.desc())
                    .limit(10)
                    .keys()
            },
            truth: None,
        },
        Case {
            name: "prefix + filter + sort",
            search: |query| {
                Article::search(&query.prefix)
                    .filter(Article::published.eq(true))
                    .order_by(Article::views.desc())
                    .limit(10)
                    .keys()
            },
            truth: None,
        },
        Case {
            name: "blank + filter + sort",
            search: |_| {
                Article::search("")
                    .filter(Article::category.eq("science"))
                    .order_by(Article::views.desc())
                    .limit(10)
                    .keys()
            },
            truth: None,
        },
    ]
}

fn semantic_cases() -> Vec<Case> {
    vec![
        Case {
            name: "semantic",
            search: |query| {
                EmbeddedArticle::search(&query.title)
                    .semantic()
                    .limit(10)
                    .keys()
            },
            truth: Some(|nearest| &nearest.all),
        },
        Case {
            name: "semantic + filter",
            search: |query| {
                EmbeddedArticle::search(&query.title)
                    .semantic()
                    .filter(EmbeddedArticle::published.eq(true))
                    .limit(10)
                    .keys()
            },
            truth: Some(|nearest| &nearest.published),
        },
        Case {
            name: "semantic + min_similarity 0.4",
            search: |query| {
                EmbeddedArticle::search(&query.title)
                    .semantic()
                    .min_similarity(0.4)
                    .limit(10)
                    .keys()
            },
            truth: None,
        },
        Case {
            name: "hybrid",
            search: |query| {
                EmbeddedArticle::search(&query.title)
                    .hybrid()
                    .limit(10)
                    .keys()
            },
            truth: None,
        },
        Case {
            name: "text on the embedded index",
            search: |query| EmbeddedArticle::search(&query.word).limit(10).keys(),
            truth: None,
        },
    ]
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

async fn search() -> laravel::Result<()> {
    let settings = settings();
    let started = Instant::now();
    let queries = Dataset::new(&settings.data).queries(settings.queries);
    query_rows();
    let truth: Option<Truth> = settings.semantic().then(|| {
        let path = settings.work.join(format!("truth-{}.json", settings.rows));
        serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|error| {
            panic!(
                "{}: {error}; run `lexicon-bench truth` first",
                path.display()
            )
        }))
        .unwrap()
    });
    let setup = started.elapsed();
    let cases = if settings.semantic() {
        semantic_cases()
    } else {
        text_cases()
    };

    let app = app();
    app.scope(async || {
        // The first search loads the index: Lexicon reads it from the disk, and an external
        // engine's client opens its first connection...
        let start = Instant::now();
        let first = (cases[0].search)(&queries[0]).await?;
        settings.record(
            "cold: first search",
            start.elapsed().as_secs_f64() * 1000.0,
            "ms",
        );
        settings.record(
            "cold: process start to first result",
            (started.elapsed() - setup).as_secs_f64() * 1000.0,
            "ms",
        );
        if let Ok(since) = std::env::var("BENCH_COLD_SINCE") {
            let since: u128 = since
                .parse()
                .map_err(|error: std::num::ParseIntError| laravel::Error::msg(error.to_string()))?;
            settings.record(
                "cold: engine start to first result",
                (unix_millis() - since) as f64 - setup.as_secs_f64() * 1000.0,
                "ms",
            );
        }
        assert!(
            !first.is_empty() || !settings.semantic(),
            "the first semantic search found nothing"
        );
        settings.memory("after first search");

        for case in &cases {
            // Warm up on a few queries, then time each query once...
            for query in queries.iter().take(5) {
                (case.search)(query).await?;
            }
            let mut times = Vec::with_capacity(queries.len());
            let mut found = 0;
            let mut hits = 0;
            for query in &queries {
                let start = Instant::now();
                let keys = (case.search)(query).await?;
                times.push(start.elapsed());
                hits += keys.len();
                if let (Some(pick), Some(truth)) = (case.truth, &truth) {
                    let expected = pick(&truth.nearest[&query.row]);
                    found += keys
                        .iter()
                        .take(K)
                        .filter(|key| expected.contains(key))
                        .count();
                }
            }
            times.sort();
            let percentile = |p: f64| times[((times.len() - 1) as f64 * p).round() as usize];
            let mean = times.iter().sum::<Duration>() / times.len() as u32;
            let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
            settings.record(&format!("{}: p50", case.name), ms(percentile(0.5)), "ms");
            settings.record(&format!("{}: p95", case.name), ms(percentile(0.95)), "ms");
            settings.record(&format!("{}: mean", case.name), ms(mean), "ms");
            settings.record(
                &format!("{}: hits per query", case.name),
                hits as f64 / queries.len() as f64,
                "",
            );
            if case.truth.is_some() {
                settings.record(
                    &format!("{}: recall@10", case.name),
                    found as f64 / (queries.len() * K) as f64 * 100.0,
                    "%",
                );
            }
        }
        settings.memory("after searches");

        Ok::<_, laravel::Error>(())
    })
    .await
}

fn truth() {
    let settings = settings();
    let dataset = Dataset::new(&settings.data);
    let queries = dataset.queries(settings.queries);
    let truth = Truth::compute(&dataset, settings.rows, &queries);
    std::fs::create_dir_all(&settings.work).unwrap();
    std::fs::write(
        settings.work.join(format!("truth-{}.json", settings.rows)),
        serde_json::to_vec(&truth).unwrap(),
    )
    .unwrap();
}

fn main() -> std::process::ExitCode {
    let phase = std::env::args().nth(1).unwrap_or_default();
    let settings = settings();
    std::fs::create_dir_all(&settings.work).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let result = match phase.as_str() {
        "truth" => {
            truth();
            Ok(())
        }
        "seed" => runtime.block_on(seed()),
        "import" => runtime.block_on(import()),
        "search" => runtime.block_on(search()),
        "report" => report::print(&settings.work),
        _ => Err(laravel::Error::msg(
            "usage: lexicon-bench truth|seed|import|search|report",
        )),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{phase} failed: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
