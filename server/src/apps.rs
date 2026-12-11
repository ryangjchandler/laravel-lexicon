//! Apps: each one a namespace of indexes with its own keys, so one server can serve several
//! environments, such as production and staging, without either seeing the other's indexes.
//!
//! An app's record lives in the storage, at `{path}/apps/{app}.json`, and holds the SHA-256
//! hashes of its keys, never the keys themselves. Its indexes live in `{path}/indexes/{app}/`.
//! A key reads `lxk_{app}_{secret}`, so the server finds its record with one read and no
//! listing. Whatever provisions the server creates, rotates, and revokes
//! keys by writing the record, even while the server is stopped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use lexicon_engine::{Error, Lexicon, Options, Result, Storage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tokio_util::task::TaskTracker;

use crate::host::ServerHost;
use crate::storage::ObjectStorage;

/// The app that `LEXICON_KEY` opens, or every request when no key is set.
pub const DEFAULT_APP: &str = "default";

/// How long the server trusts a key it checked, so most requests read nothing from the storage.
/// A revoked key stops working within this long.
const TRUST_KEYS_FOR: Duration = Duration::from_secs(60);

/// An app's record in the storage.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Record {
    /// The SHA-256 of each key, in lowercase hex.
    #[serde(default)]
    pub keys: Vec<String>,
}

/// One app's indexes, as this server holds them.
pub(crate) struct App {
    pub lexicon: Arc<Lexicon>,
    /// The directory in the storage that holds the app's indexes.
    pub path: String,
    /// Each index's settings, read from the storage on first use.
    pub indexes: Mutex<HashMap<String, Arc<crate::api::Loaded>>>,
    /// Each index whose search results may have changed, for agents' caches.
    pub changes: broadcast::Sender<Change>,
    /// Each index's change count as of the last change sent.
    sent: Mutex<HashMap<String, u64>>,
}

impl App {
    /// Tell agents that the index's search results may have changed.
    pub(crate) fn publish(&self, index: &str) {
        self.send(index, false);
    }

    /// Tell agents that the index's settings changed, or it was deleted, so a copy of it they
    /// hold no longer matches it.
    pub(crate) fn publish_settings(&self, index: &str) {
        self.send(index, true);
    }

    fn send(&self, index: &str, settings: bool) {
        if let Some(count) = self.lexicon.changes(index) {
            lock(&self.sent).insert(index.to_owned(), count);
        }
        let _ = self.changes.send(Change {
            index: index.to_owned(),
            settings,
        });
    }

    /// Tell agents about each index whose documents changed without a request here, such as by
    /// a writer's writes that a refresh read.
    fn publish_changed(&self) {
        let names: Vec<String> = lock(&self.indexes).keys().cloned().collect();
        for name in names {
            let count = self.lexicon.changes(&name);
            if count.is_some() && count != lock(&self.sent).get(&name).copied() {
                self.publish(&name);
            }
        }
    }
}

/// A change to one of an app's indexes, as agents hear of it.
#[derive(Debug, Clone)]
pub(crate) struct Change {
    pub index: String,
    /// Whether the index's settings changed or it was deleted, beside its documents.
    pub settings: bool,
}

/// Why a request's key doesn't open an app.
pub(crate) enum Refused {
    Unauthorized,
    Failed(Error),
}

pub(crate) struct Apps {
    storage: ObjectStorage,
    path: String,
    compact_after: usize,
    /// Whether this process only stores writes, never loading or compacting an index.
    writer: bool,
    tasks: TaskTracker,
    /// `LEXICON_KEY`, which opens the default app, or `None` to open it to every request.
    default_key: Option<String>,
    apps: Mutex<HashMap<String, Arc<App>>>,
    /// The hash of each key checked lately, with its app and when it was checked.
    trusted: Mutex<HashMap<String, (String, Instant)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hash(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether two strings are equal, taking as long whichever byte differs.
fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0, |differs, (left, right)| differs | (left ^ right))
            == 0
}

/// Whether `name` can name an app: it names a directory, and a key separates it from the secret
/// with `_`.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

impl Apps {
    pub(crate) fn new(
        storage: ObjectStorage,
        path: &str,
        compact_after: usize,
        writer: bool,
        tasks: TaskTracker,
        default_key: Option<String>,
    ) -> Self {
        Self {
            storage,
            path: path.trim_matches('/').to_owned(),
            compact_after,
            writer,
            tasks,
            default_key,
            apps: Mutex::new(HashMap::new()),
            trusted: Mutex::new(HashMap::new()),
        }
    }

    fn join(&self, rest: &str) -> String {
        if self.path.is_empty() {
            rest.to_owned()
        } else {
            format!("{}/{rest}", self.path)
        }
    }

    fn record_path(&self, app: &str) -> String {
        self.join(&format!("apps/{app}.json"))
    }

    /// The app `name`, with an engine that this server holds from now on.
    pub(crate) fn app(&self, name: &str) -> Arc<App> {
        let mut apps = lock(&self.apps);
        Arc::clone(apps.entry(name.to_owned()).or_insert_with(|| {
            let path = self.join(&format!("indexes/{name}"));
            Arc::new(App {
                lexicon: Arc::new(Lexicon::new(
                    Options {
                        path: path.clone(),
                        compact_after: self.compact_after,
                        compact: !self.writer,
                    },
                    self.storage.clone(),
                    ServerHost::new(
                        self.tasks.clone(),
                        self.storage.store(),
                        &self.join("locks"),
                    ),
                )),
                path,
                indexes: Mutex::new(HashMap::new()),
                changes: broadcast::channel(1024).0,
                sent: Mutex::new(HashMap::new()),
            })
        }))
    }

    /// The app that `key`, from a request's `Authorization: Bearer` header, opens.
    pub(crate) async fn authenticate(&self, key: Option<&str>) -> Result<Arc<App>, Refused> {
        let Some(key) = key else {
            return match self.default_key {
                None => Ok(self.app(DEFAULT_APP)),
                Some(_) => Err(Refused::Unauthorized),
            };
        };
        if let Some(default) = &self.default_key
            && same(key.as_bytes(), default.as_bytes())
        {
            return Ok(self.app(DEFAULT_APP));
        }
        let Some((name, _secret)) = key
            .strip_prefix("lxk_")
            .and_then(|rest| rest.split_once('_'))
            .filter(|(name, secret)| valid_name(name) && !secret.is_empty())
        else {
            return Err(Refused::Unauthorized);
        };

        let hashed = hash(key);
        let trusted = lock(&self.trusted)
            .get(&hashed)
            .is_some_and(|(app, at)| app == name && at.elapsed() < TRUST_KEYS_FOR);
        if !trusted {
            let record = self
                .storage
                .get(&self.record_path(name))
                .await
                .map_err(Refused::Failed)?;
            let Some(record) = record else {
                return Err(Refused::Unauthorized);
            };
            let record: Record = serde_json::from_slice(&record)
                .map_err(|error| Refused::Failed(Error::other(error)))?;
            if !record
                .keys
                .iter()
                .any(|known| same(known.as_bytes(), hashed.as_bytes()))
            {
                lock(&self.trusted).remove(&hashed);
                return Err(Refused::Unauthorized);
            }
            let mut trusted = lock(&self.trusted);
            trusted.retain(|_, (_, at)| at.elapsed() < TRUST_KEYS_FOR);
            trusted.insert(hashed, (name.to_owned(), Instant::now()));
        }

        Ok(self.app(name))
    }

    /// Add a new key to the app `name`, creating it when it's missing, and return the key. The
    /// app's other keys keep working, so a key can be rotated without downtime.
    pub(crate) async fn create_key(&self, name: &str) -> Result<String> {
        if !valid_name(name) {
            return Err(Error::msg(format!(
                "`{name}` isn't a valid app name; use up to 64 lowercase letters, digits, and `-`"
            )));
        }
        let mut secret = [0_u8; 24];
        getrandom::fill(&mut secret).map_err(|error| Error::msg(error.to_string()))?;
        let secret: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        let key = format!("lxk_{name}_{secret}");

        let path = self.record_path(name);
        let mut record: Record = match self.storage.get(&path).await? {
            Some(bytes) => serde_json::from_slice(&bytes)?,
            None => Record::default(),
        };
        record.keys.push(hash(&key));
        self.storage
            .put(&path, Bytes::from(serde_json::to_vec_pretty(&record)?))
            .await?;

        Ok(key)
    }

    /// Read each app's new writes and compact what's due, as the engine's refresh does.
    pub(crate) async fn refresh(&self) -> Result<()> {
        let apps: Vec<Arc<App>> = lock(&self.apps).values().cloned().collect();
        let mut failure = None;
        for app in apps {
            if let Err(error) = app.lexicon.refresh().await {
                failure.get_or_insert(error);
            }
            app.publish_changed();
        }
        failure.map_or(Ok(()), Err)
    }
}
