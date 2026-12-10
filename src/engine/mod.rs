//! The Lexicon search engine: each index's documents in memory, and on a storage disk as a log of
//! writes and a snapshot that compacts them.
//!
//! An index lives in `{LEXICON_PATH}/{index}` on `LEXICON_DISK`:
//!
//! - `log/{version}.json`: one file per write, named by its version, a ULID.
//! - `snapshots/{version}.json`: every document as of a compaction, which replaces the log files it
//!   holds. Only the newest snapshot counts.
//!
//! A process loads an index from the disk on its first search or write, answers every search from
//! memory, and applies its own writes to memory as it stores them. It reads other processes'
//! writes, such as a queue worker's, every `LEXICON_REFRESH_EVERY`.

mod collection;
mod text;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use laravel::search::{Document, Engine, Hits, Index, Search};
use laravel::storage::{self, Disk, NotFound};
use laravel::stream::TryStreamExt;
use laravel::time::ToSpan;
use serde_json::Value as Json;
use ulid::{Generator, Ulid};

use self::collection::{Change, Collection, Snapshot};
use crate::LexiconConfig;

/// The largest file Lexicon reads: snapshots hold whole indexes, so they may be large.
const READ_LIMIT: u64 = 1 << 40;

/// How long a snapshot keeps a deleted document's version, so a write older than the deletion
/// that arrives late can't bring the document back.
const KEEP_DELETIONS_FOR: Duration = Duration::from_secs(60 * 60);

/// Every index this process has loaded, kept in memory and in sync with the storage disk.
///
/// The application holds one, which `Inject<Lexicon>` resolves.
pub struct Lexicon {
    config: LexiconConfig,
    indexes: Mutex<HashMap<String, Arc<Shard>>>,
    versions: Mutex<Generator>,
}

/// One loaded index.
#[derive(Default)]
struct Shard {
    state: RwLock<State>,
    /// Held while reading the disk, so one refresh of an index runs at a time.
    refreshing: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    collection: Collection,
    /// The log files the collection holds.
    applied: HashSet<String>,
    /// The snapshot file the collection holds.
    snapshot: Option<String>,
    loaded: bool,
}

impl Lexicon {
    /// An engine that stores its indexes as `config` says.
    #[must_use]
    pub fn new(config: LexiconConfig) -> Self {
        Self {
            config,
            indexes: Mutex::new(HashMap::new()),
            versions: Mutex::new(Generator::new()),
        }
    }

    /// Read every loaded index's new writes from the disk, and compact an index whose log has
    /// `LEXICON_COMPACT_AFTER` files or more. Each server and queue worker runs it every
    /// `LEXICON_REFRESH_EVERY`.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be read or written, after refreshing the other indexes.
    pub async fn refresh(&self) -> laravel::Result<()> {
        let shards: Vec<(String, Arc<Shard>)> = lock(&self.indexes)
            .iter()
            .map(|(name, shard)| (name.clone(), Arc::clone(shard)))
            .collect();
        let mut failure = None;
        for (name, shard) in shards {
            let refreshed = match self.load(&name, &shard).await {
                Ok(logs) if logs >= self.config.compact_after => self.compact(&name, &shard).await,
                Ok(_) => Ok(()),
                Err(error) => Err(error),
            };
            if let Err(error) = refreshed {
                failure.get_or_insert(error);
            }
        }

        failure.map_or(Ok(()), Err)
    }

    fn disk(&self) -> laravel::Result<Disk> {
        storage::disk(&self.config.disk)
    }

    fn dir(&self, name: &str) -> String {
        let root = self.config.path.trim_matches('/');
        if root.is_empty() {
            name.to_owned()
        } else {
            format!("{root}/{name}")
        }
    }

    /// A new version, later than every version this process made before.
    fn version(&self) -> Ulid {
        lock(&self.versions)
            .generate()
            .unwrap_or_else(|_| Ulid::new())
    }

    /// The index named `name`, loaded from the disk on first use.
    async fn shard(&self, name: &str) -> laravel::Result<Arc<Shard>> {
        let shard = Arc::clone(lock(&self.indexes).entry(name.to_owned()).or_default());
        if !read(&shard.state).loaded {
            self.load(name, &shard).await?;
        }

        Ok(shard)
    }

    /// Store `change` to the index named `name`, then apply it in memory.
    async fn write(&self, name: &str, change: Change) -> laravel::Result<()> {
        let shard = self.shard(name).await?;
        let version = self.version();
        let file = format!("{version}.json");
        self.disk()?
            .put(
                &format!("{}/log/{file}", self.dir(name)),
                serde_json::to_vec(&change)?,
            )
            .await?;

        let mut state = write(&shard.state);
        state.collection.apply(version, &change);
        state.applied.insert(file);

        Ok(())
    }

    /// Read the newest snapshot and the log files the shard doesn't hold yet, returning how many
    /// log files the index has.
    async fn load(&self, name: &str, shard: &Shard) -> laravel::Result<usize> {
        let _refreshing = shard.refreshing.lock().await;
        let disk = self.disk()?;
        let dir = self.dir(name);

        let snapshots: Vec<String> = disk
            .files(&format!("{dir}/snapshots"))
            .try_collect()
            .await?;
        let logs: HashSet<String> = disk
            .files(&format!("{dir}/log"))
            .map_ok(|path| file_name(&path))
            .try_collect()
            .await?;
        let newest = snapshots.iter().map(|path| file_name(path)).max();

        // Another process deleted the index...
        if newest.is_none() && logs.is_empty() {
            let mut state = write(&shard.state);
            if state.snapshot.is_some() || !state.applied.is_empty() || !state.collection.is_empty()
            {
                *state = State::default();
            }
            state.loaded = true;
            return Ok(0);
        }

        if let Some(newest) = newest
            && read(&shard.state).snapshot.as_ref() != Some(&newest)
            && let Some(bytes) = get(&disk, &format!("{dir}/snapshots/{newest}")).await?
        {
            let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
            let mut state = write(&shard.state);
            state.collection.merge(snapshot);
            state.snapshot = Some(newest);
        }

        let mut pending: Vec<&String> = {
            let state = read(&shard.state);
            logs.iter()
                .filter(|file| !state.applied.contains(*file))
                .collect()
        };
        pending.sort();
        for file in pending {
            let Some(version) = file
                .strip_suffix(".json")
                .and_then(|stem| Ulid::from_string(stem).ok())
            else {
                continue;
            };
            // A compaction may have removed the file since the listing, into a newer snapshot...
            let Some(bytes) = get(&disk, &format!("{dir}/log/{file}")).await? else {
                continue;
            };
            let change: Change = serde_json::from_slice(&bytes)?;
            let mut state = write(&shard.state);
            state.collection.apply(version, &change);
            state.applied.insert(file.clone());
        }

        let mut state = write(&shard.state);
        state.applied.retain(|file| logs.contains(file));
        state.loaded = true;

        Ok(logs.len())
    }

    /// Replace the index's log files with a snapshot of every document, while holding a cache
    /// lock so that two processes don't compact the same index at once.
    async fn compact(&self, name: &str, shard: &Shard) -> laravel::Result<()> {
        let dir = self.dir(name);
        laravel::cache::lock(&format!("lexicon:compact:{dir}"), 5.minutes())?
            .get(async || {
                // Read what another process compacted or wrote before taking the lock...
                if self.load(name, shard).await? < self.config.compact_after {
                    return Ok(());
                }
                let forget_before = Ulid::from_datetime(SystemTime::now() - KEEP_DELETIONS_FOR);
                let (snapshot, compacted) = {
                    let state = read(&shard.state);
                    (
                        state.collection.snapshot(forget_before),
                        state.applied.iter().cloned().collect::<Vec<_>>(),
                    )
                };
                let file = format!("{}.json", self.version());
                let disk = self.disk()?;
                disk.put(
                    &format!("{dir}/snapshots/{file}"),
                    serde_json::to_vec(&snapshot)?,
                )
                .await?;
                write(&shard.state).snapshot = Some(file.clone());

                let older: Vec<String> = disk
                    .files(&format!("{dir}/snapshots"))
                    .try_filter(|path| std::future::ready(file_name(path) != file))
                    .try_collect()
                    .await?;
                for path in older {
                    disk.delete(&path).await?;
                }
                for log in compacted {
                    disk.delete(&format!("{dir}/log/{log}")).await?;
                }

                Ok(())
            })
            .await?;

        Ok(())
    }
}

/// The search engine that `SEARCH_ENGINE=lexicon` chooses, backed by the application's
/// [`Lexicon`].
pub(crate) struct LexiconEngine(pub(crate) Arc<Lexicon>);

impl Engine for LexiconEngine {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> laravel::Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        let documents = documents
            .iter()
            .map(|document| (document.key.clone(), document.fields.clone()))
            .collect();

        self.0
            .write(&index.name, Change::Upsert { documents })
            .await
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> laravel::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }

        self.0
            .write(
                &index.name,
                Change::Delete {
                    keys: keys.to_vec(),
                },
            )
            .await
    }

    async fn search(&self, index: &Index, search: &Search) -> laravel::Result<Hits> {
        let fields = collection::text_fields(index, search)?;
        let shard = self.0.shard(&index.name).await?;

        // Most searches share the lock; the first search after the text marks change builds the
        // inverted index under the exclusive one...
        {
            let state = read(&shard.state);
            if state.collection.ready(search, &fields) {
                let (keys, total, raw) = state.collection.search(index, search);
                return Ok(Hits::new(keys, total).raw(raw));
            }
        }
        let mut state = write(&shard.state);
        state.collection.prepare(&fields);
        let (keys, total, raw) = state.collection.search(index, search);

        Ok(Hits::new(keys, total).raw(raw))
    }

    async fn flush(&self, index: &Index) -> laravel::Result<()> {
        self.0.write(&index.name, Change::Flush).await
    }

    async fn sync_index(&self, index: &Index) -> laravel::Result<()> {
        // An index needs no settings: each search reads the model's marks...
        self.0.shard(&index.name).await?;

        Ok(())
    }

    async fn delete_index(&self, name: &str) -> laravel::Result<bool> {
        lock(&self.0.indexes).remove(name);
        let disk = self.0.disk()?;
        let dir = self.0.dir(name);
        if !disk.directory_exists(&dir).await? {
            return Ok(false);
        }
        disk.delete_directory(&dir).await?;

        Ok(true)
    }
}

/// The file's contents, or `None` when it's missing.
async fn get(disk: &Disk, path: &str) -> laravel::Result<Option<laravel::storage::Bytes>> {
    match disk.get_with_limit(path, READ_LIMIT).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.is::<NotFound>() => Ok(None),
        Err(error) => Err(error),
    }
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}
