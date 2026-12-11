//! The agent: a process beside an application that speaks the server's API, forwards every request
//! to the server over pooled connections, answers repeated searches from a cache, and searches
//! copies of the app's hot indexes itself (see [`copies`]).
//!
//! A cached result is exact, never stale: the agent follows each app's `GET /changes` stream from
//! the server, drops an index's results when the server says it changed, and caches nothing for
//! an app while its stream is down. A result is stored only if no change arrived while its
//! request was in flight, and is kept at most [`KEEP_FOR`], so a key the server revoked stops
//! working within that long.

mod copies;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::{SearchRequest, query, respond};

/// How long a cached result is kept, at most: as long as the server trusts a key it checked.
const KEEP_FOR: Duration = Duration::from_secs(60);

/// The most apps, by key, whose changes the agent follows.
const MOST_KEYS: usize = 64;

/// How long the agent waits for a line on a change stream; the server sends one every 15 seconds.
const STREAM_TIMEOUT: Duration = Duration::from_secs(45);

/// How long the agent waits before following a change stream again after it ends.
const RECONNECT_AFTER: Duration = Duration::from_secs(1);

/// The largest request the agent forwards, as the server takes.
const BODY_LIMIT: usize = 64 << 20;

#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// The server's URL, such as `http://search.internal:7700`.
    pub upstream: String,
    /// How many bytes of search results the agent caches.
    pub cache_bytes: usize,
    /// How many bytes of index files the agent copies to search itself, or 0 for none.
    pub index_bytes: usize,
}

/// What the agent knows of one key's app.
#[derive(Default)]
struct Follow {
    /// Whether the change stream is live, so results may be cached.
    live: bool,
    /// Bumped whenever every cached result of the app becomes stale.
    epoch: u64,
    /// Bumped whenever an index's cached results become stale.
    generations: HashMap<String, u64>,
}

impl Follow {
    fn stamp(&self, index: &str) -> (u64, u64) {
        (
            self.epoch,
            self.generations.get(index).copied().unwrap_or(0),
        )
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    /// The SHA-256 of the request's `Authorization` header, so one app never reads another's.
    key: [u8; 32],
    index: String,
    body: Bytes,
}

struct Entry {
    stamp: (u64, u64),
    at: Instant,
    body: Bytes,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<CacheKey, Entry>,
    /// Keys in the order they were stored, so the oldest go first when the cache is full.
    order: VecDeque<CacheKey>,
    bytes: usize,
}

impl Cache {
    fn size(key: &CacheKey, entry: &Entry) -> usize {
        key.index.len() + key.body.len() + entry.body.len() + 128
    }

    fn insert(&mut self, key: CacheKey, entry: Entry, budget: usize) {
        let size = Self::size(&key, &entry);
        if size > budget {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= Self::size(&key, &old);
        }
        while self.bytes + size > budget {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest) {
                self.bytes -= Self::size(&oldest, &old);
            }
        }
        self.bytes += size;
        self.order.push_back(key.clone());
        self.entries.insert(key, entry);
    }

    fn remove(&mut self, key: &CacheKey) {
        if let Some(old) = self.entries.remove(key) {
            self.bytes -= Self::size(key, &old);
        }
    }
}

struct Inner {
    config: AgentConfig,
    client: reqwest::Client,
    streams: reqwest::Client,
    follows: Mutex<HashMap<[u8; 32], Follow>>,
    cache: Mutex<Cache>,
    locals: Mutex<HashMap<[u8; 32], copies::Local>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, axum::Json(json!({ "error": message.into() }))).into_response()
}

/// The agent's routes: `/health`, and every other request forwarded to the server.
///
/// # Panics
///
/// Panics when the HTTP client can't be built, which only a broken system causes.
pub fn router(config: AgentConfig) -> Router {
    let client = reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(90))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("the agent's HTTP client builds");
    let streams = reqwest::Client::builder()
        .read_timeout(STREAM_TIMEOUT)
        .build()
        .expect("the agent's HTTP client builds");
    let inner = Arc::new(Inner {
        config: AgentConfig {
            upstream: config.upstream.trim_end_matches('/').to_owned(),
            ..config
        },
        client,
        streams,
        follows: Mutex::new(HashMap::new()),
        cache: Mutex::new(Cache::default()),
        locals: Mutex::new(HashMap::new()),
    });

    Router::new()
        .route(
            "/health",
            axum::routing::get(async || axum::Json(json!({ "status": "ok", "mode": "agent", "version": env!("CARGO_PKG_VERSION") }))),
        )
        .fallback(forward)
        .with_state(inner)
}

/// The index a path names, and whether it's a search.
fn index_of(path: &str) -> Option<(&str, bool)> {
    let rest = path.strip_prefix("/indexes/")?;
    let (index, tail) = rest.split_once('/').unwrap_or((rest, ""));
    (!index.is_empty()).then_some((index, tail == "search"))
}

async fn forward(State(inner): State<Arc<Inner>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the request body is too large",
        );
    };
    let authorization = parts.headers.get(header::AUTHORIZATION).cloned();
    let key: [u8; 32] = Sha256::digest(
        authorization
            .as_ref()
            .map_or(&b""[..], HeaderValue::as_bytes),
    )
    .into();
    let path = parts.uri.path().to_owned();
    let target = format!(
        "{}{}",
        inner.config.upstream,
        parts.uri.path_and_query().map_or("/", |path| path.as_str())
    );
    follow(&inner, key, authorization.clone());

    // A search the agent answered since its index last changed comes from the cache...
    let search = (parts.method == Method::POST)
        .then(|| index_of(&path))
        .flatten()
        .filter(|(_, search)| *search)
        .map(|(index, _)| CacheKey {
            key,
            index: index.to_owned(),
            body: body.clone(),
        });
    let mut stamp = None;
    if let Some(cache_key) = &search {
        let current = {
            let follows = lock(&inner.follows);
            follows
                .get(&key)
                .filter(|follow| follow.live)
                .map(|follow| follow.stamp(&cache_key.index))
        };
        if let Some(current) = current {
            let mut cache = lock(&inner.cache);
            match cache.entries.get(cache_key) {
                Some(entry) if entry.stamp == current && entry.at.elapsed() < KEEP_FOR => {
                    return answered(entry.body.clone(), "hit");
                }
                Some(_) => cache.remove(cache_key),
                None => {}
            }
            stamp = Some(current);
        }
    }

    // ...a search of an index the agent holds as new as the server comes from its copy...
    if let (Some(cache_key), Some(current)) = (&search, stamp)
        && let Some((lexicon, index)) = copies::local(
            &inner,
            key,
            authorization.as_ref(),
            &cache_key.index,
            current,
        )
        && let Ok(request) = serde_json::from_slice::<SearchRequest>(&body)
        && let Ok(query) = query(&index, &request)
        && let Ok(results) = lexicon.search(&index, &query).await
    {
        let answer = Bytes::from(respond(results).to_string());
        let entry = Entry {
            stamp: current,
            at: Instant::now(),
            body: answer.clone(),
        };
        lock(&inner.cache).insert(cache_key.clone(), entry, inner.config.cache_bytes);
        return answered(answer, "local");
    }

    // ...and everything else goes to the server.
    let mut upstream = inner.client.request(parts.method.clone(), &target);
    if let Some(authorization) = authorization {
        upstream = upstream.header(header::AUTHORIZATION, authorization);
    }
    if let Some(content_type) = parts.headers.get(header::CONTENT_TYPE) {
        upstream = upstream.header(header::CONTENT_TYPE, content_type);
    }
    let response = match upstream.body(body).send().await {
        Ok(response) => response,
        Err(failure) => {
            tracing::warn!(error = %failure, "the server didn't answer");
            return error(
                StatusCode::BAD_GATEWAY,
                format!("the Lexicon server didn't answer: {failure}"),
            );
        }
    };
    let status = response.status();
    let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
    let Ok(answer) = response.bytes().await else {
        return error(
            StatusCode::BAD_GATEWAY,
            "the Lexicon server's answer was cut off",
        );
    };

    if status.is_success() {
        copies::checked(&inner, key);
        match (search, stamp) {
            // A search's result is stored only if nothing changed while it ran...
            (Some(cache_key), Some(stamp)) => {
                let unchanged = lock(&inner.follows)
                    .get(&key)
                    .is_some_and(|follow| follow.live && follow.stamp(&cache_key.index) == stamp);
                if unchanged {
                    let entry = Entry {
                        stamp,
                        at: Instant::now(),
                        body: answer.clone(),
                    };
                    lock(&inner.cache).insert(cache_key, entry, inner.config.cache_bytes);
                }
            }
            // ...and the app's own write drops its index's results at once, before the server's
            // change arrives, so it reads what it wrote.
            _ if parts.method != Method::GET => {
                if let Some((index, _)) = index_of(&path) {
                    changed(&inner, key, Some(index));
                }
            }
            _ => {}
        }
    }

    let mut headers = HeaderMap::new();
    if let Some(content_type) = content_type {
        headers.insert(header::CONTENT_TYPE, content_type);
    }
    headers.insert("x-lexicon-cache", HeaderValue::from_static("miss"));
    (status, headers, Body::from(answer)).into_response()
}

fn answered(body: Bytes, from: &'static str) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (
                header::HeaderName::from_static("x-lexicon-cache"),
                HeaderValue::from_static(from),
            ),
        ],
        Body::from(body),
    )
        .into_response()
}

/// Mark `index`'s cached results stale for the key, or all of them with `None`.
fn changed(inner: &Inner, key: [u8; 32], index: Option<&str>) {
    let mut follows = lock(&inner.follows);
    let Some(follow) = follows.get_mut(&key) else {
        return;
    };
    match index {
        Some(index) => *follow.generations.entry(index.to_owned()).or_default() += 1,
        None => {
            follow.epoch += 1;
            follow.generations.clear();
        }
    }
}

/// Follow the key's change stream, unless the agent already does, or follows as many keys as it
/// may.
fn follow(inner: &Arc<Inner>, key: [u8; 32], authorization: Option<HeaderValue>) {
    {
        let mut follows = lock(&inner.follows);
        if follows.contains_key(&key) || follows.len() >= MOST_KEYS {
            return;
        }
        follows.insert(key, Follow::default());
    }
    let inner = Arc::clone(inner);
    tokio::spawn(async move {
        loop {
            let refused = stream(&inner, key, authorization.as_ref()).await;
            // The stream ended, so changes may be missed until it's back...
            {
                let mut follows = lock(&inner.follows);
                if let Some(follow) = follows.get_mut(&key) {
                    follow.live = false;
                }
            }
            changed(&inner, key, None);
            copies::drop_all(&inner, key);
            // ...unless the server refused the key, which the next request follows again.
            if refused {
                lock(&inner.follows).remove(&key);
                return;
            }
            tokio::time::sleep(RECONNECT_AFTER).await;
        }
    });
}

/// Read one connection of the key's change stream until it ends, returning whether the server
/// refused the key.
async fn stream(inner: &Inner, key: [u8; 32], authorization: Option<&HeaderValue>) -> bool {
    let mut request = inner
        .streams
        .get(format!("{}/changes", inner.config.upstream));
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(_) => return false,
    };
    if matches!(
        response.status(),
        StatusCode::UNAUTHORIZED | StatusCode::MISDIRECTED_REQUEST | StatusCode::NOT_FOUND
    ) {
        return true;
    }
    if !response.status().is_success() {
        return false;
    }

    let mut chunks = response.bytes_stream();
    let mut pending = Vec::new();
    while let Some(Ok(chunk)) = chunks.next().await {
        pending.extend_from_slice(&chunk);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let Ok(line) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if line.get("hello").is_some() {
                // Changes made before the stream was live are unknown, so start afresh...
                changed(inner, key, None);
                if let Some(follow) = lock(&inner.follows).get_mut(&key) {
                    follow.live = true;
                }
            } else if line.get("reset").is_some() {
                // ...and after missed changes, a copy's settings may be out of date too.
                changed(inner, key, None);
                copies::drop_all(inner, key);
            } else if let Some(index) = line.get("index").and_then(Value::as_str) {
                changed(inner, key, Some(index));
                if line.get("settings").is_some() {
                    copies::drop_copy(inner, key, index);
                }
            }
        }
    }

    false
}
