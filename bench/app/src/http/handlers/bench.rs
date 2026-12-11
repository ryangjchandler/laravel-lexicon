use std::time::{Duration, Instant};

use laravel::config::Section;
use laravel::http::client;
use laravel::http::{Json, Query, Request};
use laravel_lexicon::LexiconConfig;
use serde_json::{Value, json};

use crate::config::Bench;
use crate::models::Document;

#[laravel::query]
pub struct BenchParams {
    /// How many times to run each search.
    #[default = 200]
    #[validate(min_value(1), max_value(10_000))]
    runs: u32,
    /// Give each run of a search different words, so an agent's cache can't answer it.
    #[default]
    distinct: bool,
}

#[laravel::query]
pub struct SearchParams {
    #[default]
    q: String,
}

/// Answers 403 unless the request carries `BENCH_TOKEN`.
fn authorize(request: &Request, bench: &Bench) -> laravel::Result<()> {
    match (&bench.token, request.bearer_token()) {
        (Some(token), Some(sent)) if token == sent => Ok(()),
        _ => laravel::abort!(403, "send BENCH_TOKEN as a bearer token"),
    }
}

/// One search to time: its name, and the search for run `n`.
type Case = (
    &'static str,
    fn(u32) -> std::pin::Pin<Box<dyn Future<Output = laravel::Result<usize>> + Send>>,
);

/// A word for run `n`: `rust42` every time, or a different number each run when `distinct`.
fn word(prefix: &str, n: u32) -> String {
    format!("{prefix}{}", 42 + n % 450)
}

/// The searches, the same ones as Lexicon's other benchmarks, plus semantic and hybrid.
fn cases() -> Vec<Case> {
    vec![
        ("word", |n| {
            Box::pin(async move { Ok(Document::search(word("rust", n)).keys().await?.len()) })
        }),
        ("two words", |n| {
            Box::pin(async move {
                let terms = format!("{} {}", word("rust", n), word("pasta", n));
                Ok(Document::search(terms).keys().await?.len())
            })
        }),
        ("prefix", |n| {
            Box::pin(async move {
                let terms = format!("rust{}", n % 10);
                Ok(Document::search(terms).keys().await?.len())
            })
        }),
        ("word + filter", |n| {
            Box::pin(async move {
                Ok(Document::search(word("rust", n))
                    .filter(Document::published.eq(true))
                    .keys()
                    .await?
                    .len())
            })
        }),
        ("word + order_by", |n| {
            Box::pin(async move {
                Ok(Document::search(word("rust", n))
                    .order_by(Document::views.desc())
                    .limit(15)
                    .keys()
                    .await?
                    .len())
            })
        }),
        ("blank + filter + order_by", |n| {
            Box::pin(async move {
                let category = crate::documents::CATEGORIES[n as usize % 4];
                Ok(Document::search("")
                    .filter(Document::category.eq(category))
                    .order_by(Document::views.desc())
                    .limit(15)
                    .keys()
                    .await?
                    .len())
            })
        }),
        ("paginate, loading models", |n| {
            Box::pin(async move {
                Ok(Document::search(word("rust", n))
                    .paginate(15)
                    .await?
                    .items()
                    .len())
            })
        }),
        ("semantic", |n| {
            Box::pin(async move {
                Ok(Document::search(word("carbonara", n))
                    .semantic()
                    .limit(15)
                    .keys()
                    .await?
                    .len())
            })
        }),
        ("hybrid", |n| {
            Box::pin(async move {
                Ok(Document::search(word("carbonara", n))
                    .hybrid()
                    .limit(15)
                    .keys()
                    .await?
                    .len())
            })
        }),
    ]
}

fn ms(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 1_000_000.0).round() / 1_000.0
}

/// The p50, p99, and mean of `times`, in milliseconds.
fn summary(mut times: Vec<Duration>) -> Value {
    times.sort();
    let at = |share: f64| times[((times.len() - 1) as f64 * share).round() as usize];
    let mean = times.iter().sum::<Duration>() / times.len() as u32;
    json!({ "p50_ms": ms(at(0.5)), "p99_ms": ms(at(0.99)), "mean_ms": ms(mean) })
}

/// `GET /api/bench?runs=200&distinct=false`: each search's latency inside the app, after one
/// warm-up run, and with `LEXICON_URL` set, the round trip to its `/health` on its own.
///
/// # Errors
///
/// Fails when a search fails.
pub async fn run(
    Query(params): Query<BenchParams>,
    bench: Section<Bench>,
    lexicon: Section<LexiconConfig>,
    request: Request,
) -> laravel::Result<Json<Value>> {
    authorize(&request, &bench)?;
    let run = |n: u32| if params.distinct { n } else { 0 };

    let mut searches = Vec::new();
    for (name, search) in cases() {
        let hits = search(run(0)).await?;
        let mut times = Vec::with_capacity(params.runs as usize);
        for n in 1..=params.runs {
            let started = Instant::now();
            search(run(n)).await?;
            times.push(started.elapsed());
        }
        let mut result = summary(times);
        result["name"] = json!(name);
        result["hits"] = json!(hits);
        searches.push(result);
    }

    // The network on its own, without the engine's work...
    let round_trip = match &lexicon.url {
        Some(url) => {
            let health = format!("{}/health", url.trim_end_matches('/'));
            client::get(&health).await?;
            let mut times = Vec::with_capacity(params.runs as usize);
            for _ in 0..params.runs {
                let started = Instant::now();
                client::get(&health).ensure_successful().await?;
                times.push(started.elapsed());
            }
            summary(times)
        }
        None => Value::Null,
    };

    Ok(Json(json!({
        "mode": if lexicon.url.is_some() { "remote" } else { "embedded" },
        "server": lexicon.url,
        "documents": Document::query().count().await?,
        "runs": params.runs,
        "distinct": params.distinct,
        "searches": searches,
        "health_round_trip": round_trip,
        "app_resident_bytes": lexicon_engine_resident(),
    })))
}

/// `GET /api/search?q=rust42`: one search, for a load generator such as `oha` to hit.
///
/// # Errors
///
/// Fails when the search fails.
pub async fn search(
    Query(params): Query<SearchParams>,
    bench: Section<Bench>,
    request: Request,
) -> laravel::Result<Json<Value>> {
    authorize(&request, &bench)?;
    let keys = Document::search(params.q).limit(15).keys().await?;

    Ok(Json(json!({ "keys": keys })))
}

/// This process's resident memory, which in embedded mode includes the indexes.
fn lexicon_engine_resident() -> Option<u64> {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|statm| statm.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map(|pages| pages * 4096)
}
