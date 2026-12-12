//! The Lexicon search engine: each index's documents in memory, and on a [`Storage`], such as an
//! object storage bucket, as immutable segments, a manifest that lists them, and a log of the
//! writes since. It has no server: the program that searches runs it, and every process that
//! shares the storage shares the indexes.
//!
//! An index lives in `{path}/{index}` on the storage:
//!
//! - `manifest/{version}.json`: the segments that hold the index and the log files they cover.
//!   The newest manifest counts.
//! - `segments/{id}.idx` and `segments/{id}.docs`: a segment's built word index and columns, and
//!   its documents. Segment files never change.
//! - `log/{version}.json`: one file per write, named by its version, a ULID.
//! - `latest`: a new ULID after every write and compaction, so a refresh reads one small file
//!   and lists the directories above only when it changed.
//!
//! The engine leaves any other file in an index's directory alone, so a program may keep its
//! own there, such as the index's settings.
//!
//! A process loads an index from the storage on its first search or write, answers every search from
//! memory, and applies its own writes to memory as it stores them. It reads other processes'
//! writes, such as a queue worker's, on every [`refresh`](Lexicon::refresh). Once enough log files collect,
//! or they reach [`COMPACT_BYTES`], compaction writes them as a new segment, and merges small
//! segments once there are many. A refresh compacts, and so does a write that makes compaction
//! due, in the background, so a long import compacts as it goes even in a console command,
//! which runs no refreshes.

mod codec;
mod collection;
mod column;
mod error;
mod highlight;
mod host;
mod query;
mod segment;
mod stats;
mod terms;
mod text;
mod vector;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use ulid::{Generator, Ulid};

use self::codec::corrupt;
use self::collection::{Change, Collection};
pub use self::error::{Error, Result};
pub use self::highlight::Highlighter;
pub use self::host::{BoxFuture, Chunks, Host, Storage};
pub use self::query::{Document, Field, Filter, Index, Operator, Query, Ranking, Results, Sort};
use self::segment::{Builder, DocsWriter, Schema, Segment};
pub use self::stats::{IndexStats, SegmentStats};
use self::vector::Embedding;

/// How long a merge keeps a deleted document's version, so a write older than the deletion that
/// arrives late can't bring the document back.
const KEEP_DELETIONS_FOR: Duration = Duration::from_secs(60 * 60);

/// How long a segment or manifest file stays after the newest manifest stops using it, so a
/// process still reading an older manifest finds its files.
const GRACE: Duration = Duration::from_secs(60 * 60);

/// How many bytes of uncompacted log files an index holds before compaction writes them as a
/// segment, whatever `LEXICON_COMPACT_AFTER` says, so a large import doesn't fill the memory.
const COMPACT_BYTES: usize = 4 << 20;

/// How many segments small enough to merge an index holds before compaction merges them.
const MERGE_AT: usize = 10;

/// About the most memory a merged segment takes, which a merge holds twice while it runs: the
/// segments it merges, and the merged one. A segment over half of it stays as it is until changes
/// and deletions leave less than half of its documents current.
const MERGE_BYTES: usize = 32 << 20;

/// About the memory each document takes in a segment besides its embedding's codes.
const ROW_BYTES: usize = 400;

/// The newest version of the manifest's layout that this version reads. An index of a model
/// with embeddings writes version 2, which Lexicon 0.1 refuses, so a 0.1 process still running in a
/// rolling deploy can't compact the index into segments without its embeddings.
const MANIFEST_FORMAT: u16 = 2;

/// How long a compaction may hold its lock before another process may take it.
const COMPACT_LOCK: Duration = Duration::from_secs(5 * 60);

/// How long a refresh trusts an index's `latest` file before it lists the index's directories
/// anyway, so it also finds writes from processes that don't change `latest`, such as one still
/// running Lexicon 0.4 in a rolling deploy.
const LIST_ANYWAY_AFTER: Duration = Duration::from_secs(60);

/// The segments that hold an index, as of one compaction.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    format: u16,
    /// Every document written at or before this version is removed.
    #[serde(default)]
    flushed: Option<Ulid>,
    /// The segment IDs, oldest first.
    #[serde(default)]
    segments: Vec<String>,
    /// The log files the segments hold, which the next compaction deletes.
    #[serde(default)]
    covered: Vec<String>,
}

/// Where an engine keeps its indexes and when it compacts them.
#[derive(Debug, Clone)]
pub struct Options {
    /// The directory on the storage that holds the indexes, one directory each.
    pub path: String,
    /// How many log files an index collects before the engine compacts them into a segment.
    pub compact_after: usize,
    /// Whether this process compacts. A process that only stores writes for another to compact
    /// turns it off, so it never loads an index or writes a segment.
    pub compact: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            path: "lexicon".to_owned(),
            compact_after: 100,
            compact: true,
        }
    }
}

/// Every index this process has loaded, kept in memory and in sync with the storage.
///
/// A program holds one, and runs [`refresh`](Self::refresh) every second or so in each process
/// that searches or writes, to read other processes' writes.
pub struct Lexicon {
    config: Options,
    storage: Box<dyn Storage>,
    host: Box<dyn Host>,
    indexes: Mutex<HashMap<String, Arc<Shard>>>,
    versions: Mutex<Clock>,
    /// What the dashboard remembers between requests, so it rarely reads the storage.
    dashboard: stats::Cache,
}

/// Makes versions: a hybrid clock, so a version is later than every version this process made and
/// every version it has read from another process, even when that process's clock runs ahead.
struct Clock {
    generator: Generator,
    /// The newest version this process made.
    last: Ulid,
    /// The newest version this process read from the storage.
    seen: Ulid,
}

/// One index this process searched or wrote. A process that only writes, such as a queue worker,
/// loads it only to compact.
struct Shard {
    /// What the model's marks ask of the index, which a process's code fixes.
    schema: Schema,
    state: RwLock<State>,
    /// Held while reading the storage, so one refresh of an index runs at a time.
    refreshing: tokio::sync::Mutex<()>,
    /// Held while compacting, so a refresh waits for a background compaction rather than
    /// running beside it.
    compacting: tokio::sync::Mutex<()>,
    /// Whether a write has scheduled a background compaction that hasn't finished.
    scheduled: AtomicBool,
    /// How many searches and writes this process ran on the index, and the searches' total time
    /// in microseconds, for the dashboard.
    searches: AtomicU64,
    search_micros: AtomicU64,
    writes: AtomicU64,
    /// Whether this process searched the index, so it keeps the index loaded.
    searched: AtomicBool,
    /// The log files and bytes this process wrote while the index wasn't loaded, since it last
    /// compacted, so a process that only writes compacts as it goes.
    unloaded_writes: AtomicU64,
    unloaded_bytes: AtomicU64,
    /// `writes` as of the last refresh, so a refresh can tell whether this process stopped
    /// writing.
    writes_at_refresh: AtomicU64,
    /// How many times the index's documents changed in this process's memory, by its own writes
    /// or ones a refresh read, so a program can tell when a search's results may have changed.
    changes: AtomicU64,
}

struct State {
    collection: Collection,
    /// The manifest file the collection holds.
    manifest: Option<String>,
    /// The log files that manifest covers.
    covered: HashSet<String>,
    /// The segments that manifest lists, oldest first.
    segments: Vec<(String, Arc<Segment>)>,
    /// Segments this process built, which a manifest may list next.
    built: HashMap<String, Arc<Segment>>,
    /// The version and size of each log file no manifest covers yet, by file. The memtable
    /// holds their changes.
    logs: BTreeMap<String, (Ulid, usize)>,
    loaded: bool,
    /// The `latest` file as of the last time this process listed the index's directories, and
    /// when that was.
    listed: Option<(Vec<u8>, Instant)>,
}

impl State {
    /// Whether the index is due for compaction: `compact_after` log files no manifest covers, or
    /// [`COMPACT_BYTES`] of them, or a segment this process had to build again.
    fn due(&self, compact_after: usize) -> bool {
        let bytes: usize = self.logs.values().map(|(_, size)| size).sum();
        self.logs.len() >= compact_after
            || bytes >= COMPACT_BYTES
            || self.segments.iter().any(|(_, segment)| segment.rebuilt)
    }

    fn new(schema: &Schema) -> Self {
        Self {
            collection: Collection::new(schema.clone(), Vec::new(), None),
            manifest: None,
            covered: HashSet::new(),
            segments: Vec::new(),
            built: HashMap::new(),
            logs: BTreeMap::new(),
            loaded: false,
            listed: None,
        }
    }
}

impl Lexicon {
    /// An engine that stores its indexes on `storage` as `config` says, and runs on `host`.
    #[must_use]
    pub fn new(config: Options, storage: impl Storage, host: impl Host) -> Self {
        Self {
            config,
            storage: Box::new(storage),
            host: Box::new(host),
            indexes: Mutex::new(HashMap::new()),
            versions: Mutex::new(Clock {
                generator: Generator::new(),
                last: Ulid::nil(),
                seen: Ulid::nil(),
            }),
            dashboard: stats::Cache::default(),
        }
    }

    /// Read every loaded index's new writes from the storage, and compact an index whose log has
    /// [`compact_after`](Options::compact_after) uncompacted files or more.
    ///
    /// # Errors
    ///
    /// Fails when the storage can't be read or written, after refreshing the other indexes.
    pub async fn refresh(&self) -> Result<()> {
        let shards: Vec<(String, Arc<Shard>)> = lock(&self.indexes)
            .iter()
            .map(|(name, shard)| (name.clone(), Arc::clone(shard)))
            .collect();
        let mut failure = None;
        for (name, shard) in shards {
            let writes = shard.writes.load(Ordering::Acquire);
            let idle = shard.writes_at_refresh.swap(writes, Ordering::AcqRel) == writes;
            // An index this process only writes stays on the storage, until its writes are due,
            // though its newest version still moves this process's clock...
            if !read(&shard.state).loaded {
                match self.get(&format!("{}/latest", self.dir(&name))).await {
                    Ok(Some(latest)) => self.observe_latest(&latest),
                    Ok(None) => {}
                    Err(error) => {
                        failure.get_or_insert(error);
                    }
                }
                if self.config.compact
                    && self.writes_due(&shard)
                    && let Err(error) = self.compact_written(&name, &shard).await
                {
                    failure.get_or_insert(error);
                }
                continue;
            }
            let refreshed = match self.load(&name, &shard, false).await {
                Ok(true) if self.config.compact => self.compact(&name, &shard).await,
                Ok(_) => Ok(()),
                Err(error) => Err(error),
            };
            if let Err(error) = refreshed {
                failure.get_or_insert(error);
            }
            // ...and a process that stopped writing it, and never searched it, drops it.
            if idle {
                self.unload_unsearched(&shard).await;
            }
        }

        failure.map_or(Ok(()), Err)
    }

    /// The file's contents, or `None` when it's missing.
    async fn get(&self, path: &str) -> Result<Option<Bytes>> {
        self.storage.get(path).await
    }

    /// The names of the files in `dir`.
    async fn files(&self, dir: &str) -> Result<Vec<String>> {
        Ok(self
            .storage
            .files(dir)
            .await?
            .iter()
            .map(|path| file_name(path))
            .collect())
    }

    fn dir(&self, name: &str) -> String {
        let root = self.config.path.trim_matches('/');
        if root.is_empty() {
            name.to_owned()
        } else {
            format!("{root}/{name}")
        }
    }

    /// Tell other processes' refreshes that the index changed, after a write or compaction stored
    /// its files.
    /// It names the write's version, or a new one for a compaction, so other processes'
    /// clocks move past it.
    async fn touch(&self, dir: &str, version: Ulid) -> Result<()> {
        self.storage
            .put(&format!("{dir}/latest"), Bytes::from(version.to_string()))
            .await
    }

    /// A new version, later than every version this process made or read before.
    fn version(&self) -> Ulid {
        let mut clock = lock(&self.versions);
        let mut version = clock.generator.generate().unwrap_or_else(|_| Ulid::new());
        if version <= clock.seen {
            // A millisecond past another process's version, with new random bits, so two
            // processes that read the same version don't make the same one...
            version = Ulid::from_parts(clock.seen.timestamp_ms() + 1, Ulid::new().random());
        }
        if version <= clock.last {
            version = clock.last.increment().unwrap_or(version);
        }
        clock.last = version;
        version
    }

    /// Move the clock past `version`, which another process may have made.
    fn observe(&self, version: Ulid) {
        let mut clock = lock(&self.versions);
        if version > clock.seen {
            clock.seen = version;
        }
    }

    /// Move the clock past the version the index's `latest` file names.
    fn observe_latest(&self, latest: &[u8]) {
        if let Some(version) = std::str::from_utf8(latest)
            .ok()
            .and_then(|latest| Ulid::from_string(latest.trim()).ok())
        {
            self.observe(version);
        }
    }

    /// Whether the writes this process made while the index wasn't loaded are due for
    /// compaction, as [`State::due`] decides for a loaded index.
    fn writes_due(&self, shard: &Shard) -> bool {
        shard.unloaded_writes.load(Ordering::Acquire) >= self.config.compact_after as u64
            || shard.unloaded_bytes.load(Ordering::Acquire) >= COMPACT_BYTES as u64
    }

    /// Compact the index, loading it if this process hasn't, then forget the writes this process
    /// made while it wasn't loaded. The index stays loaded while writes continue, so an import's
    /// compactions don't each read it again, and a refresh drops it once they stop.
    async fn compact_written(&self, name: &str, shard: &Shard) -> Result<()> {
        let (writes, bytes) = (
            shard.unloaded_writes.load(Ordering::Acquire),
            shard.unloaded_bytes.load(Ordering::Acquire),
        );
        let compacted = self.compact(name, shard).await;
        if compacted.is_ok() {
            // ...keeping any made while it ran, once even when another task compacted them too.
            for (counter, done) in [
                (&shard.unloaded_writes, writes),
                (&shard.unloaded_bytes, bytes),
            ] {
                let mut count = counter.load(Ordering::Acquire);
                while let Err(actual) = counter.compare_exchange_weak(
                    count,
                    count.saturating_sub(done),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    count = actual;
                }
            }
        }
        compacted
    }

    /// Drop the index from memory in a process that never searched it, such as a queue worker
    /// that stopped writing, unless writes wait for compaction.
    async fn unload_unsearched(&self, shard: &Shard) {
        if shard.searched.load(Ordering::Acquire) {
            return;
        }
        // Not while another task compacts or loads it, taking the locks in their order...
        let _compacting = shard.compacting.lock().await;
        let _refreshing = shard.refreshing.lock().await;
        let mut state = write(&shard.state);
        if state.loaded && state.logs.is_empty() && !shard.searched.load(Ordering::Acquire) {
            *state = State::new(&shard.schema);
            drop(state);
            release_memory();
        }
    }

    /// The index of `index`, as this process holds it, loaded or not.
    fn entry(&self, index: &Index) -> Arc<Shard> {
        Arc::clone(
            lock(&self.indexes)
                .entry(index.name.clone())
                .or_insert_with(|| {
                    let schema = Schema::of(index);
                    Arc::new(Shard {
                        state: RwLock::new(State::new(&schema)),
                        schema,
                        refreshing: tokio::sync::Mutex::new(()),
                        compacting: tokio::sync::Mutex::new(()),
                        scheduled: AtomicBool::new(false),
                        searches: AtomicU64::new(0),
                        search_micros: AtomicU64::new(0),
                        writes: AtomicU64::new(0),
                        searched: AtomicBool::new(false),
                        unloaded_writes: AtomicU64::new(0),
                        unloaded_bytes: AtomicU64::new(0),
                        writes_at_refresh: AtomicU64::new(0),
                        changes: AtomicU64::new(0),
                    })
                }),
        )
    }

    /// The index of `index`, loaded from the storage on first use.
    async fn shard(&self, index: &Index) -> Result<Arc<Shard>> {
        let shard = self.entry(index);
        if !read(&shard.state).loaded {
            self.load(&index.name, &shard, true).await?;
        }

        Ok(shard)
    }

    /// Store `change` to the index, then apply it in memory if this process loaded the index, and
    /// compact in the background once that makes compaction due. A process that hasn't loaded
    /// the index, such as a queue worker, only stores the change, and loads the index to compact
    /// once its own writes make compaction due.
    async fn write(self: &Arc<Self>, index: &Index, change: Change) -> Result<()> {
        let shard = self.entry(index);
        let dir = self.dir(&index.name);
        let version = self.version();
        let file = format!("{version}.json");
        let bytes = serde_json::to_vec(&change)?;
        let size = bytes.len();
        self.storage
            .put(&format!("{dir}/log/{file}"), Bytes::from(bytes))
            .await?;
        self.touch(&dir, version).await?;

        shard.writes.fetch_add(1, Ordering::Relaxed);
        let due = {
            let mut state = write(&shard.state);
            if state.loaded {
                state.collection.apply(version, &change);
                state.logs.insert(file, (version, size));
                shard.changes.fetch_add(1, Ordering::AcqRel);
                state.due(self.config.compact_after)
            } else {
                shard.unloaded_writes.fetch_add(1, Ordering::AcqRel);
                shard
                    .unloaded_bytes
                    .fetch_add(size as u64, Ordering::AcqRel);
                self.writes_due(&shard)
            }
        };
        if due && self.config.compact && !shard.scheduled.swap(true, Ordering::AcqRel) {
            let lexicon = Arc::clone(self);
            let name = index.name.clone();
            self.host.background(Box::pin(async move {
                let compacted = lexicon.compact_written(&name, &shard).await;
                shard.scheduled.store(false, Ordering::Release);
                compacted
            }))?;
        }

        Ok(())
    }

    /// Read the newest manifest, its segments, and the log files the shard doesn't hold yet,
    /// returning whether the log files no manifest covers are due for compaction. Unless `force`
    /// is set, it skips all of that while the index's `latest` file is as it was when this
    /// process last read it, for up to [`LIST_ANYWAY_AFTER`].
    async fn load(&self, name: &str, shard: &Shard, force: bool) -> Result<bool> {
        let _refreshing = shard.refreshing.lock().await;
        let dir = self.dir(name);

        // A writer changes `latest` after storing its file, so a `latest` read before listing
        // that hasn't changed since means nothing new was stored since that listing...
        let latest = self
            .get(&format!("{dir}/latest"))
            .await?
            .map(|bytes| bytes.to_vec())
            .unwrap_or_default();
        self.observe_latest(&latest);
        {
            let state = read(&shard.state);
            let unchanged = state
                .listed
                .as_ref()
                .is_some_and(|(seen, at)| *seen == latest && at.elapsed() < LIST_ANYWAY_AFTER);
            if !force && state.loaded && unchanged {
                return Ok(state.due(self.config.compact_after));
            }
        }
        let seen = Some((latest, Instant::now()));

        let newest = self.newest_manifest(&dir).await?;
        let listed = self.files(&format!("{dir}/log")).await?;

        // Another process deleted the index...
        if newest.is_none() && listed.is_empty() {
            let mut state = write(&shard.state);
            if state.manifest.is_some() || !state.collection.is_empty() {
                *state = State::new(&shard.schema);
                shard.changes.fetch_add(1, Ordering::AcqRel);
            }
            state.loaded = true;
            state.listed = seen;
            return Ok(false);
        }

        let current = read(&shard.state).manifest.clone();
        let mut rebuild = None;
        if let Some(file) = newest.filter(|newest| Some(newest) != current.as_ref()) {
            let bytes = self
                .get(&format!("{dir}/manifest/{file}"))
                .await?
                .ok_or_else(|| {
                    Error::msg(format!(
                        "the Lexicon manifest `{dir}/manifest/{file}` disappeared while loading; \
                         the next refresh reads the newer one"
                    ))
                })?;
            let manifest: Manifest = serde_json::from_slice(&bytes)?;
            if manifest.format > MANIFEST_FORMAT {
                return Err(Error::msg(format!(
                    "the Lexicon index `{name}` has manifest format {}, which a newer version of Lexicon wrote; \
                     deploy the newer version to every process",
                    manifest.format
                )));
            }
            let known: HashMap<String, Arc<Segment>> = {
                let state = read(&shard.state);
                state
                    .segments
                    .iter()
                    .map(|(id, segment)| (id.clone(), Arc::clone(segment)))
                    .chain(
                        state
                            .built
                            .iter()
                            .map(|(id, segment)| (id.clone(), Arc::clone(segment))),
                    )
                    .collect()
            };
            let mut segments = Vec::with_capacity(manifest.segments.len());
            let mut fetched = false;
            for id in &manifest.segments {
                let segment = match known.get(id) {
                    Some(segment) => Arc::clone(segment),
                    None => {
                        fetched = true;
                        Arc::new(self.fetch_segment(&dir, id, &shard.schema).await?)
                    }
                };
                segments.push((id.clone(), segment));
            }
            // A segment's file is read whole before it's decoded, so free the files' memory...
            if fetched {
                release_memory();
            }
            rebuild = Some((file, manifest, segments));
        }

        let covered: HashSet<String> = match &rebuild {
            Some((_, manifest, _)) => manifest.covered.iter().cloned().collect(),
            None => read(&shard.state).covered.clone(),
        };
        let pending: Vec<String> = {
            let state = read(&shard.state);
            listed
                .into_iter()
                .filter(|file| !covered.contains(file) && !state.logs.contains_key(file))
                .collect()
        };
        let mut read_logs = Vec::with_capacity(pending.len());
        for file in pending {
            let Some(version) = file
                .strip_suffix(".json")
                .and_then(|stem| Ulid::from_string(stem).ok())
            else {
                continue;
            };
            // A compaction may have removed the file since the listing, into a newer segment...
            let Some(bytes) = self.get(&format!("{dir}/log/{file}")).await? else {
                continue;
            };
            let change: Change = serde_json::from_slice(&bytes)?;
            self.observe(version);
            read_logs.push((file, version, bytes.len(), change));
        }

        let mut state = write(&shard.state);
        let state = &mut *state;
        if rebuild.is_some() || !read_logs.is_empty() {
            shard.changes.fetch_add(1, Ordering::AcqRel);
        }
        // A log file that the manifest covers is in its segments...
        state.logs.retain(|file, _| !covered.contains(file));
        if let Some((file, manifest, segments)) = rebuild {
            let collection = Collection::new(
                shard.schema.clone(),
                segments
                    .iter()
                    .map(|(_, segment)| Arc::clone(segment))
                    .collect(),
                manifest.flushed,
            );
            // ...and the memtable holds the writes it doesn't cover...
            let versions: HashSet<Ulid> =
                state.logs.values().map(|(version, _)| *version).collect();
            let old = std::mem::replace(&mut state.collection, collection);
            state.collection.carry(old, &versions);
            state.manifest = Some(file);
            state.covered = covered;
            state.built.retain(|id, _| !manifest.segments.contains(id));
            state.segments = segments;
        }
        for (file, version, size, change) in read_logs {
            state.collection.apply(version, &change);
            state.logs.insert(file, (version, size));
        }
        state.loaded = true;
        state.listed = seen;

        Ok(state.due(self.config.compact_after))
    }

    /// Write the log files no manifest covers as a new segment, merging the small segments into it
    /// once there are [`MERGE_AT`], then write a manifest that lists them. It holds a cache lock
    /// so that two processes don't compact the same index at once.
    async fn compact(&self, name: &str, shard: &Shard) -> Result<()> {
        let _compacting = shard.compacting.lock().await;
        release_memory();
        let dir = self.dir(name);
        let lock = format!("lexicon:compact:{dir}");
        self.host
            .locked(
                &lock,
                COMPACT_LOCK,
                Box::pin(async {
                    // Read what another process compacted or wrote before taking the lock...
                    if !self.load(name, shard, true).await? {
                        return Ok(());
                    }
                    let (base, previous, segments, live, memtable, covered, flushed) = {
                        let state = read(&shard.state);
                        (
                            state.manifest.clone(),
                            state.covered.iter().cloned().collect::<Vec<_>>(),
                            state
                                .segments
                                .iter()
                                .map(|(id, segment)| (id.clone(), Arc::clone(segment)))
                                .collect::<Vec<_>>(),
                            state.collection.live(),
                            state.collection.memtable(),
                            state.logs.keys().cloned().collect::<Vec<_>>(),
                            state.collection.flushed(),
                        )
                    };

                    // A merge takes the segments still small enough to merge, smallest first, while
                    // the merged segment stays under `MERGE_BYTES`, so it never holds more than that
                    // twice while it runs...
                    let (segments, loaded): (Vec<String>, Vec<Arc<Segment>>) =
                        segments.into_iter().unzip();
                    let counts: Vec<usize> = live
                        .iter()
                        .map(|live| live.iter().filter(|live| **live).count())
                        .collect();
                    let most =
                        MERGE_BYTES / (ROW_BYTES + shard.schema.dimensions.unwrap_or(0) as usize);
                    let mut small: Vec<usize> = (0..segments.len())
                        .filter(|source| counts[*source] < most / 2)
                        .collect();
                    // A segment this process built again from its documents is rewritten, so later
                    // processes needn't build it again, as many at a time as fit `MERGE_BYTES`...
                    let mut merging = vec![false; segments.len()];
                    let mut rows = memtable.len();
                    for source in (0..segments.len()).filter(|source| loaded[*source].rebuilt) {
                        if !merging.contains(&true) || rows + counts[source] <= most {
                            rows += counts[source];
                            merging[source] = true;
                        }
                    }
                    small.retain(|source| !merging[*source]);
                    if small.len() + 1 >= MERGE_AT {
                        small.sort_by_key(|source| counts[*source]);
                        for (taken, source) in small.into_iter().enumerate() {
                            if taken >= 2 && rows + counts[source] > most {
                                break;
                            }
                            rows += counts[source];
                            merging[source] = true;
                        }
                    }

                    // ...keeps each key's newest copy, reading one segment's documents at a time, and
                    // drops deletions older than any write that could still be racing them, unless a
                    // segment it leaves holds an older copy that the deletion still hides...
                    let forget_before = Ulid::from_datetime(SystemTime::now() - KEEP_DELETIONS_FOR);
                    let mut forget = HashSet::new();
                    if merging.contains(&true) {
                        for (source, segment) in loaded.iter().enumerate() {
                            for slot in (0..segment.len()).filter(|slot| {
                                merging[source]
                                    && live[source][*slot]
                                    && segment.deleted[*slot]
                                    && segment.versions[*slot] < forget_before
                            }) {
                                forget.insert(segment.keys.get(slot).to_json().to_string());
                            }
                        }
                        forget.extend(
                            memtable
                                .iter()
                                .filter(|entry| {
                                    entry.fields.is_none() && entry.version < forget_before
                                })
                                .map(|entry| entry.key.to_string()),
                        );
                        for (source, segment) in loaded.iter().enumerate() {
                            if !merging[source] && !forget.is_empty() {
                                for slot in 0..segment.len() {
                                    forget.remove(&segment.keys.get(slot).to_json().to_string());
                                }
                            }
                        }
                    }
                    let forget = Arc::new(forget);
                    let keep = move |entry: &collection::Entry| {
                        entry.fields.is_some() || !forget.contains(&entry.key.to_string())
                    };

                    let mut builder = Builder::new(&shard.schema);
                    let embedded = memtable
                        .iter()
                        .filter(|entry| entry.embedding.is_some())
                        .count()
                        + loaded
                            .iter()
                            .zip(&live)
                            .zip(&merging)
                            .filter(|(_, merging)| **merging)
                            .map(|((segment, live), _)| segment.vectors.live(live))
                            .sum::<usize>();
                    builder.reserve_vectors(embedded);
                    let mut docs = DocsWriter::default();
                    // ...with each embedding from the loaded segment's vectors...
                    let mut listed = Vec::new();
                    for (((id, live), segment), merging) in
                        segments.into_iter().zip(live).zip(loaded).zip(merging)
                    {
                        if !merging {
                            listed.push(id);
                            continue;
                        }
                        let bytes = self
                            .get(&format!("{dir}/segments/{id}.docs"))
                            .await?
                            .ok_or_else(|| missing(&dir, &id))?;
                        let keep = keep.clone();
                        (builder, docs) = tokio::task::spawn_blocking(move || {
                            let mut slot = 0;
                            segment::read_docs(&bytes, |mut entry| {
                                if *live.get(slot).ok_or_else(corrupt)? && keep(&entry) {
                                    entry.embedding = segment.vectors.get(slot as u32);
                                    builder.push(&entry);
                                    docs.push(&entry)?;
                                }
                                slot += 1;
                                Ok(())
                            })?;
                            if slot != live.len() {
                                return Err(corrupt());
                            }
                            Ok::<_, Error>((builder, docs))
                        })
                        .await??;
                    }
                    let built = tokio::task::spawn_blocking(move || {
                        for entry in memtable.iter().filter(|entry| keep(entry)) {
                            builder.push(entry);
                            docs.push(entry)?;
                        }
                        if builder.is_empty() {
                            return Ok(None);
                        }
                        Ok::<_, Error>(Some((Arc::new(builder.finish()), docs.finish())))
                    })
                    .await??;

                    if let Some((segment, docs)) = built {
                        let id = self.version().to_string();
                        self.storage
                            .put(&format!("{dir}/segments/{id}.docs"), Bytes::from(docs))
                            .await?;
                        // The merged segments' buffers are gone by now, so stream the `.idx` file
                        // rather than encoding all of it beside the segment...
                        let idx = Arc::clone(&segment).encode()?;
                        self.storage
                            .put_chunks(&format!("{dir}/segments/{id}.idx"), idx)
                            .await?;
                        write(&shard.state).built.insert(id.clone(), segment);
                        listed.push(id);
                    }

                    // Another compactor wrote a manifest since this one loaded: its manifest wins, and
                    // the logs stay for the next compaction...
                    if self.newest_manifest(&dir).await? != base {
                        return Ok(());
                    }
                    let manifest = Manifest {
                        format: if shard.schema.dimensions.is_some() {
                            MANIFEST_FORMAT
                        } else {
                            1
                        },
                        flushed,
                        segments: listed,
                        covered,
                    };
                    let file = format!("{}.json", self.version());
                    self.storage
                        .put(
                            &format!("{dir}/manifest/{file}"),
                            Bytes::from(serde_json::to_vec(&manifest)?),
                        )
                        .await?;
                    self.touch(&dir, self.version()).await?;

                    // The base manifest's segments, or a merge of them, hold the logs it covered...
                    for log in previous {
                        self.storage.delete(&format!("{dir}/log/{log}")).await?;
                    }
                    let expired = |path: &str| {
                        let stem = file_name(path);
                        let stem = stem.split('.').next().unwrap_or_default();
                        Ulid::from_string(stem).is_ok_and(|id| {
                            SystemTime::now()
                                .duration_since(id.datetime())
                                .is_ok_and(|age| age > GRACE)
                        })
                    };
                    let manifests = self.storage.files(&format!("{dir}/manifest")).await?;
                    for path in manifests {
                        if file_name(&path) != file && expired(&path) {
                            self.storage.delete(&path).await?;
                        }
                    }
                    let files = self.storage.files(&format!("{dir}/segments")).await?;
                    for path in files {
                        let name = file_name(&path);
                        let id = name.split('.').next().unwrap_or_default();
                        if !manifest.segments.iter().any(|listed| listed == id) && expired(&path) {
                            self.storage.delete(&path).await?;
                        }
                    }

                    self.load(name, shard, true).await?;
                    Ok(())
                }),
            )
            .await?;
        release_memory();

        Ok(())
    }

    /// The name of the index's newest manifest file, if it has one.
    async fn newest_manifest(&self, dir: &str) -> Result<Option<String>> {
        Ok(self
            .files(&format!("{dir}/manifest"))
            .await?
            .into_iter()
            .filter(|file| file.ends_with(".json"))
            .max())
    }

    /// Read the segment `id`, building it again from its documents when it was built for other
    /// fields or another tokenizer.
    async fn fetch_segment(&self, dir: &str, id: &str, schema: &Schema) -> Result<Segment> {
        let bytes = self
            .get(&format!("{dir}/segments/{id}.idx"))
            .await?
            .ok_or_else(|| missing(dir, id))?;
        let segment = tokio::task::spawn_blocking(move || Segment::decode(&bytes)).await??;
        if segment.fits(schema) {
            return Ok(segment);
        }

        let bytes = self
            .get(&format!("{dir}/segments/{id}.docs"))
            .await?
            .ok_or_else(|| missing(dir, id))?;
        // The old segment's vectors keep each embedding, unless the dimensions changed...
        let mut builder = Builder::new(schema);
        tokio::task::spawn_blocking(move || {
            let mut slot = 0;
            segment::read_docs(&bytes, |mut entry| {
                entry.embedding = segment.vectors.get(slot);
                builder.push(&entry);
                slot += 1;
                Ok(())
            })?;
            Ok::<_, Error>(Segment {
                rebuilt: true,
                ..builder.finish()
            })
        })
        .await?
    }

    /// Store `documents` in the index, each replacing any document with the same key. An
    /// embedding of zeros, or in an index without dimensions, is left out.
    ///
    /// # Errors
    ///
    /// Fails when the storage can't be written.
    pub async fn upsert(self: &Arc<Self>, index: &Index, documents: Vec<Document>) -> Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        // The embedding is stored as 8-bit codes...
        let mut embeddings = Vec::with_capacity(documents.len());
        let documents = documents
            .into_iter()
            .map(|document| {
                embeddings.push(
                    index
                        .dimensions
                        .and(document.embedding)
                        .and_then(|vector| Embedding::of(&vector)),
                );
                (document.key, document.fields)
            })
            .collect();
        if embeddings.iter().all(Option::is_none) {
            embeddings.clear();
        }

        self.write(
            index,
            Change::Upsert {
                documents,
                embeddings,
            },
        )
        .await
    }

    /// Remove the documents with `keys` from the index.
    ///
    /// # Errors
    ///
    /// Fails when the storage can't be written.
    pub async fn delete(self: &Arc<Self>, index: &Index, keys: Vec<Json>) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }

        self.write(index, Change::Delete { keys }).await
    }

    /// Remove every document from the index.
    ///
    /// # Errors
    ///
    /// Fails when the storage can't be written.
    pub async fn flush(self: &Arc<Self>, index: &Index) -> Result<()> {
        self.write(index, Change::Flush).await
    }

    /// The documents in the index that match `query`, loading the index from the storage on
    /// first use.
    ///
    /// # Errors
    ///
    /// Fails when the query ranks by meaning without an embedding, or by text in an index
    /// without text fields, or when the index can't be loaded.
    pub async fn search(&self, index: &Index, query: &Query<'_>) -> Result<Results> {
        let plan = collection::plan(index, query)?;
        let shard = self.entry(index);
        shard.searched.store(true, Ordering::Release);
        let shard = self.shard(index).await?;
        let started = Instant::now();

        // Most searches share the lock; the first search after new words reach the memtable
        // puts them in order under the exclusive one...
        let found = {
            let state = read(&shard.state);
            state
                .collection
                .ready(query)
                .then(|| state.collection.search(index, query, &plan))
        };
        let (keys, total, raw) = found.unwrap_or_else(|| {
            let mut state = write(&shard.state);
            state.collection.prepare();
            state.collection.search(index, query, &plan)
        });
        shard.searches.fetch_add(1, Ordering::Relaxed);
        shard.search_micros.fetch_add(
            u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );

        Ok(Results { keys, total, raw })
    }

    /// Get ready to search and write the index, without reading the storage: an index needs no
    /// settings, because it reads its fields from `index`.
    pub fn register(&self, index: &Index) {
        self.entry(index);
    }

    /// Load the index from the storage, if this process hasn't, and keep it loaded, as a search
    /// does, without searching it.
    ///
    /// # Errors
    ///
    /// Fails when the index can't be loaded.
    pub async fn preload(&self, index: &Index) -> Result<()> {
        self.entry(index).searched.store(true, Ordering::Release);
        self.shard(index).await.map(|_| ())
    }

    /// How many times the index's documents changed in this process's memory, or `None` when
    /// this process doesn't hold the index. A search's results can differ only after it changes.
    #[must_use]
    pub fn changes(&self, name: &str) -> Option<u64> {
        lock(&self.indexes)
            .get(name)
            .map(|shard| shard.changes.load(Ordering::Acquire))
    }

    /// Drop the index from memory, so the next search or write loads it again for the fields it
    /// names, such as after the index's fields change. Its storage is left as it is.
    pub fn unload(&self, name: &str) {
        lock(&self.indexes).remove(name);
    }

    /// Delete the index from memory and the storage, returning whether the storage held it.
    ///
    /// # Errors
    ///
    /// Fails when the storage can't be written.
    pub async fn delete_index(&self, name: &str) -> Result<bool> {
        lock(&self.indexes).remove(name);
        self.dashboard.forget_indexes();
        self.storage.delete_directory(&self.dir(name)).await
    }
}

/// This process's resident memory, where the system reports it, such as on Linux.
#[must_use]
pub fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kibibytes: u64 = line.split_whitespace().nth(1)?.parse().ok()?;

    Some(kibibytes * 1024)
}

/// The container's memory limit, where cgroups set one.
#[must_use]
pub fn limit_bytes() -> Option<u64> {
    [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .iter()
    .find_map(|path| std::fs::read_to_string(path).ok()?.trim().parse().ok())
    // cgroup v1 reports no limit as a huge number...
    .filter(|limit| *limit < 1 << 60)
}

/// Hand freed memory back to the operating system, after reading segments, and before and after a
/// compaction. glibc's
/// allocator keeps freed memory for the thread that freed it, so on a small instance, the writes
/// since the last compaction and the segments a compaction replaces would otherwise stay resident
/// beside the segments it builds.
fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: `malloc_trim` only returns free memory to the system.
        unsafe {
            malloc_trim(0);
        }
    }
}

fn missing(dir: &str, id: &str) -> Error {
    Error::msg(format!(
        "the Lexicon segment `{dir}/segments/{id}` is missing; the next refresh reads the newest manifest"
    ))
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
