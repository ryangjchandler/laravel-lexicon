//! Local copies of an app's hot indexes, which the agent searches itself.
//!
//! An index becomes hot once the agent forwards [`HOT_AFTER`] searches of it. The agent then
//! loads it into an engine of its own, reading the index's files through the server's
//! `/storage` endpoints, so it never holds the storage's credentials, and only if the index's
//! files fit the memory budget. A copy answers a search only while it's as new as the last
//! change the server announced, by the same stamps as the result cache, and while the server
//! accepted the app's key within [`KEEP_FOR`]. When a change arrives, searches go to the server
//! while the copy reads the new writes in the background.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{HeaderValue, StatusCode, header};
use bytes::Bytes;
use lexicon_engine::{BoxFuture, Chunks, Error, Host, Index, Lexicon, Options, Result, Storage};
use serde_json::Value;

use super::{Inner, KEEP_FOR, lock};
use crate::api::Settings;

/// How many forwarded searches make an index hot.
const HOT_AFTER: u32 = 3;

/// How long a copy goes unsearched before another index may take its memory.
const IDLE: Duration = Duration::from_secs(5 * 60);

/// A request to the server with the app's key.
fn upstream(
    client: &reqwest::Client,
    upstream: &str,
    authorization: Option<&HeaderValue>,
    path: &str,
) -> reqwest::RequestBuilder {
    let request = client.get(format!("{upstream}{path}"));
    match authorization {
        Some(authorization) => request.header(header::AUTHORIZATION, authorization),
        None => request,
    }
}

/// The index files of one app, read through the server with the app's key.
struct ProxyStorage {
    client: reqwest::Client,
    upstream: String,
    authorization: Option<HeaderValue>,
}

impl ProxyStorage {
    fn request(&self, path: &str) -> reqwest::RequestBuilder {
        upstream(
            &self.client,
            &self.upstream,
            self.authorization.as_ref(),
            path,
        )
    }

    async fn list(&self, dir: &str, directories: bool) -> Result<Vec<String>> {
        let response = self
            .request("/storage/list")
            .query(&[("dir", dir), ("directories", &directories.to_string())])
            .send()
            .await
            .map_err(Error::other)?;
        if !response.status().is_success() {
            return Err(Error::msg(format!(
                "the server refused to list `{dir}`: {}",
                response.status()
            )));
        }
        let listed: Value = response.json().await.map_err(Error::other)?;
        Ok(listed["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|path| path.as_str().map(str::to_owned))
            .collect())
    }
}

fn read_only<T>() -> Result<T> {
    Err(Error::msg("an agent's copy of an index only reads"))
}

impl Storage for ProxyStorage {
    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Bytes>>> {
        Box::pin(async move {
            let response = self
                .request("/storage/get")
                .query(&[("path", path)])
                .send()
                .await
                .map_err(Error::other)?;
            match response.status() {
                StatusCode::NOT_FOUND => Ok(None),
                status if status.is_success() => {
                    Ok(Some(response.bytes().await.map_err(Error::other)?))
                }
                status => Err(Error::msg(format!(
                    "the server refused to read `{path}`: {status}"
                ))),
            }
        })
    }

    fn put<'a>(&'a self, _: &'a str, _: Bytes) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { read_only() })
    }

    fn put_chunks<'a>(&'a self, _: &'a str, _: Chunks) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { read_only() })
    }

    fn files<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(self.list(dir, false))
    }

    fn directories<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(self.list(dir, true))
    }

    fn size<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async { read_only() })
    }

    fn delete<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { read_only() })
    }

    fn delete_directory<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { read_only() })
    }
}

/// A copy never compacts, so it needs no lock.
struct AgentHost;

impl Host for AgentHost {
    fn locked<'a>(
        &'a self,
        _: &'a str,
        _: Duration,
        _: BoxFuture<'a, Result<()>>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn background(&self, work: BoxFuture<'static, Result<()>>) -> Result<()> {
        tokio::spawn(work);
        Ok(())
    }
}

/// One index the agent holds, or is loading.
struct Copy {
    /// `None` while loading.
    index: Option<Index>,
    /// The stamp of the last change the copy has read, or `None` while loading.
    stamp: Option<(u64, u64)>,
    /// The size of the index's files on the storage, charged against the budget.
    bytes: usize,
    used: Instant,
    refreshing: bool,
}

/// One app's copies, in an engine that reads through the server with the app's key.
pub(super) struct Local {
    lexicon: Arc<Lexicon>,
    copies: HashMap<String, Copy>,
    /// Forwarded searches of each index not copied yet.
    searches: HashMap<String, u32>,
    /// When the server last accepted the key, so a key it revoked stops working here too.
    checked: Option<Instant>,
}

impl Local {
    fn new(inner: &Inner, authorization: Option<&HeaderValue>) -> Self {
        let storage = ProxyStorage {
            client: inner.client.clone(),
            upstream: inner.config.upstream.clone(),
            authorization: authorization.cloned(),
        };
        Self {
            lexicon: Arc::new(Lexicon::new(
                Options {
                    path: String::new(),
                    compact_after: usize::MAX,
                    compact: false,
                },
                storage,
                AgentHost,
            )),
            copies: HashMap::new(),
            searches: HashMap::new(),
            checked: None,
        }
    }
}

/// The copy of `index` to search, if the agent holds one as new as `stamp`. Otherwise it counts
/// the search toward copying the index, or starts reading a stale copy's new writes.
pub(super) fn local(
    inner: &Arc<Inner>,
    key: [u8; 32],
    authorization: Option<&HeaderValue>,
    index: &str,
    stamp: (u64, u64),
) -> Option<(Arc<Lexicon>, Index)> {
    if inner.config.index_bytes == 0 {
        return None;
    }
    let mut locals = lock(&inner.locals);
    let local = locals
        .entry(key)
        .or_insert_with(|| Local::new(inner, authorization));
    let checked = local
        .checked
        .is_some_and(|checked| checked.elapsed() < KEEP_FOR);
    match local.copies.get_mut(index) {
        Some(copy) => match (&copy.index, copy.stamp) {
            (Some(found), Some(read)) if read == stamp && checked => {
                copy.used = Instant::now();
                Some((Arc::clone(&local.lexicon), found.clone()))
            }
            (Some(_), Some(read)) if read != stamp && !copy.refreshing => {
                copy.refreshing = true;
                tokio::spawn(refresh(Arc::clone(inner), key, index.to_owned()));
                None
            }
            _ => None,
        },
        None => {
            let searches = local.searches.entry(index.to_owned()).or_default();
            *searches += 1;
            if *searches >= HOT_AFTER {
                local.searches.remove(index);
                local.copies.insert(
                    index.to_owned(),
                    Copy {
                        index: None,
                        stamp: None,
                        bytes: 0,
                        used: Instant::now(),
                        refreshing: false,
                    },
                );
                tokio::spawn(load(
                    Arc::clone(inner),
                    key,
                    Arc::clone(&local.lexicon),
                    authorization.cloned(),
                    index.to_owned(),
                ));
            }
            None
        }
    }
}

/// Note that the server just accepted the key.
pub(super) fn checked(inner: &Inner, key: [u8; 32]) {
    if let Some(local) = lock(&inner.locals).get_mut(&key) {
        local.checked = Some(Instant::now());
    }
}

/// The stamp of `index` for the key, while its change stream is live.
fn stamp(inner: &Inner, key: [u8; 32], index: &str) -> Option<(u64, u64)> {
    lock(&inner.follows)
        .get(&key)
        .filter(|follow| follow.live)
        .map(|follow| follow.stamp(index))
}

/// The key's copies, if they're still the ones in `lexicon`, rather than dropped since.
fn current<'a>(
    locals: &'a mut HashMap<[u8; 32], Local>,
    key: [u8; 32],
    lexicon: &Arc<Lexicon>,
) -> Option<&'a mut Local> {
    locals
        .get_mut(&key)
        .filter(|local| Arc::ptr_eq(&local.lexicon, lexicon))
}

/// Read the key's new writes, then mark `index`'s copy as new as the stamp read before.
async fn refresh(inner: Arc<Inner>, key: [u8; 32], index: String) {
    let read = stamp(&inner, key, &index);
    let Some(lexicon) = lock(&inner.locals)
        .get(&key)
        .map(|local| Arc::clone(&local.lexicon))
    else {
        return;
    };
    let refreshed = read.is_some() && lexicon.refresh().await.is_ok();
    let mut locals = lock(&inner.locals);
    if let Some(copy) =
        current(&mut locals, key, &lexicon).and_then(|local| local.copies.get_mut(&index))
    {
        copy.refreshing = false;
        if refreshed {
            copy.stamp = read;
        }
    }
}

/// Load `name` into the key's engine, if its files fit the budget, making room from copies
/// unsearched for [`IDLE`].
async fn load(
    inner: Arc<Inner>,
    key: [u8; 32],
    lexicon: Arc<Lexicon>,
    authorization: Option<HeaderValue>,
    name: String,
) {
    let started = Instant::now();
    let loaded = async {
        let get = |path: &str| {
            upstream(
                &inner.client,
                &inner.config.upstream,
                authorization.as_ref(),
                path,
            )
            .send()
        };
        let settings: Settings = get(&format!("/indexes/{name}"))
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(Error::other)?
            .json()
            .await
            .map_err(Error::other)?;
        // The server has loaded the index, since it answered the searches that made it hot.
        let stats: Value = get("/indexes")
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(Error::other)?
            .json()
            .await
            .map_err(Error::other)?;
        let stats = stats["indexes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|stats| stats["name"] == name.as_str() && stats["loaded"] == true)
            .ok_or_else(|| Error::msg("the server hasn't loaded the index"))?;
        let bytes = stats["segments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|segment| segment["bytes"].as_u64())
            .sum::<u64>()
            + stats["pending_bytes"].as_u64().unwrap_or(0);
        let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
        reserve(&inner, key, &lexicon, &name, bytes)?;

        // The stamp is read before the storage, so a change announced while loading leaves the
        // copy stale rather than marked newer than it is.
        let read =
            stamp(&inner, key, &name).ok_or_else(|| Error::msg("the change stream isn't live"))?;
        let index = settings.index(&name);
        lexicon.preload(&index).await?;
        Ok::<_, Error>((index, read))
    }
    .await;

    let mut locals = lock(&inner.locals);
    let Some(local) = current(&mut locals, key, &lexicon) else {
        return;
    };
    match loaded {
        Ok((index, read)) => match local.copies.get_mut(&name) {
            Some(copy) => {
                tracing::debug!(index = %name, bytes = copy.bytes, ms = started.elapsed().as_millis(), "the agent copied an index");
                copy.index = Some(index);
                copy.stamp = Some(read);
                copy.used = Instant::now();
            }
            None => lexicon.unload(&name),
        },
        Err(error) => {
            tracing::debug!(%error, index = %name, "the agent didn't copy an index");
            local.copies.remove(&name);
            lexicon.unload(&name);
        }
    }
}

/// Charge `bytes` for the key's copy of `name` against the budget every app's copies share,
/// first dropping copies unsearched for [`IDLE`] if it's needed.
fn reserve(
    inner: &Inner,
    key: [u8; 32],
    lexicon: &Arc<Lexicon>,
    name: &str,
    bytes: usize,
) -> Result<()> {
    let mut locals = lock(&inner.locals);
    let used = |locals: &HashMap<[u8; 32], Local>| -> usize {
        locals
            .values()
            .flat_map(|local| local.copies.values())
            .map(|copy| copy.bytes)
            .sum()
    };
    if used(&locals) + bytes > inner.config.index_bytes {
        for local in locals.values_mut() {
            let idle: Vec<String> = local
                .copies
                .iter()
                .filter(|(_, copy)| copy.stamp.is_some() && copy.used.elapsed() > IDLE)
                .map(|(copied, _)| copied.clone())
                .collect();
            for copied in idle {
                local.copies.remove(&copied);
                local.lexicon.unload(&copied);
            }
        }
    }
    if used(&locals) + bytes > inner.config.index_bytes {
        return Err(Error::msg(
            "the index doesn't fit the agent's memory budget",
        ));
    }
    current(&mut locals, key, lexicon)
        .and_then(|local| local.copies.get_mut(name))
        .ok_or_else(|| Error::msg("the copy was dropped while loading"))?
        .bytes = bytes;
    Ok(())
}

/// Drop the key's copy of `index`, such as after its settings changed or it was deleted.
pub(super) fn drop_copy(inner: &Inner, key: [u8; 32], index: &str) {
    if let Some(local) = lock(&inner.locals).get_mut(&key) {
        local.copies.remove(index);
        local.searches.remove(index);
        local.lexicon.unload(index);
    }
}

/// Drop every copy the key holds, such as when changes may have been missed, settings among
/// them.
pub(super) fn drop_all(inner: &Inner, key: [u8; 32]) {
    lock(&inner.locals).remove(&key);
}
