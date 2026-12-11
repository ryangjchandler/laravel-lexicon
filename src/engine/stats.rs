//! A snapshot of each index for the dashboard: what this process holds in memory, what the disk
//! holds, and how many searches and writes this process ran.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use laravel::stream::TryStreamExt;
use serde::Serialize;

use super::{Lexicon, Shard, file_name, lock, read};

/// How long the dashboard reuses its listing of the index directories on the disk. An index this
/// process loaded shows at once; one only on the disk shows within this long.
const LIST_EVERY: Duration = Duration::from_secs(60);

/// What the dashboard remembers between requests: each segment's file size, which never changes
/// because segment files never do, and the index directories on the disk.
#[derive(Default)]
pub(super) struct Cache {
    sizes: Mutex<HashMap<String, u64>>,
    indexes: Mutex<Option<(Instant, Vec<String>)>>,
}

impl Cache {
    /// List the index directories again on the next request, such as after an index is deleted.
    pub(super) fn forget_indexes(&self) {
        *lock(&self.indexes) = None;
    }
}

/// One index, as this process sees it.
#[derive(Debug, Clone, Serialize)]
pub struct IndexStats {
    /// The index's name, with the application's `SEARCH_PREFIX`.
    pub name: String,
    /// Whether this process has loaded the index. An index only on the disk has no other
    /// numbers until a search or write here loads it.
    pub loaded: bool,
    /// The current documents, in segments and in writes not yet compacted.
    pub documents: usize,
    /// The fields searches match as text, in order.
    pub text_fields: Vec<String>,
    /// The fields searches filter or sort by.
    pub columns: Vec<String>,
    /// The dimensions of the model's embeddings, if it has any.
    pub dimensions: Option<u32>,
    /// The segments the newest manifest lists, oldest first.
    pub segments: Vec<SegmentStats>,
    /// The write log files no segment holds yet, and their total size in bytes.
    pub pending_writes: usize,
    pub pending_bytes: usize,
    /// When the newest manifest was written, in milliseconds since the Unix epoch.
    pub compacted_at: Option<u64>,
    /// How many searches and writes this process ran since it started, and the searches'
    /// average time in milliseconds.
    pub searches: u64,
    pub average_search_ms: f64,
    pub writes: u64,
}

/// One segment of an index.
#[derive(Debug, Clone, Serialize)]
pub struct SegmentStats {
    pub id: String,
    /// The current documents the segment holds.
    pub documents: usize,
    /// Its slots, which include documents a later write replaced or deleted.
    pub slots: usize,
    /// The size of its `.idx` and `.docs` files on the disk, in bytes.
    pub bytes: u64,
}

impl Lexicon {
    /// A snapshot of every index this process loaded or the disk holds, by name.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be read.
    pub async fn stats(&self) -> laravel::Result<Vec<IndexStats>> {
        let disk = self.disk()?;
        let cached = lock(&self.dashboard.indexes)
            .as_ref()
            .filter(|(listed, _)| listed.elapsed() < LIST_EVERY)
            .map(|(_, names)| names.clone());
        let mut names = match cached {
            Some(names) => names,
            None => {
                let root = self.config.path.trim_matches('/');
                let names: Vec<String> = if disk.directory_exists(root).await? {
                    disk.directories(root)
                        .map_ok(|path| file_name(&path))
                        .try_collect()
                        .await?
                } else {
                    Vec::new()
                };
                *lock(&self.dashboard.indexes) = Some((Instant::now(), names.clone()));
                names
            }
        };
        let shards: Vec<(String, Arc<Shard>)> = lock(&self.indexes)
            .iter()
            .map(|(name, shard)| (name.clone(), Arc::clone(shard)))
            .collect();
        names.extend(shards.iter().map(|(name, _)| name.clone()));
        names.sort();
        names.dedup();

        let mut stats = Vec::with_capacity(names.len());
        let mut current = HashSet::new();
        for name in names {
            let Some(shard) = shards
                .iter()
                .find(|(loaded, shard)| *loaded == name && read(&shard.state).loaded)
                .map(|(_, shard)| shard)
            else {
                stats.push(IndexStats {
                    name,
                    loaded: false,
                    documents: 0,
                    text_fields: Vec::new(),
                    columns: Vec::new(),
                    dimensions: None,
                    segments: Vec::new(),
                    pending_writes: 0,
                    pending_bytes: 0,
                    compacted_at: None,
                    searches: 0,
                    average_search_ms: 0.0,
                    writes: 0,
                });
                continue;
            };

            let (segments, memtable, pending_writes, pending_bytes, manifest) = {
                let state = read(&shard.state);
                let (documents, memtable) = state.collection.documents();
                let segments: Vec<(String, usize, usize)> = state
                    .segments
                    .iter()
                    .zip(documents)
                    .map(|((id, segment), documents)| (id.clone(), documents, segment.len()))
                    .collect();
                (
                    segments,
                    memtable,
                    state.logs.len(),
                    state.logs.values().map(|(_, size)| size).sum(),
                    state.manifest.clone(),
                )
            };
            let dir = self.dir(&name);
            let mut listed = Vec::with_capacity(segments.len());
            for (id, documents, slots) in segments {
                let path = format!("{dir}/segments/{id}");
                let known = lock(&self.dashboard.sizes).get(&path).copied();
                let bytes = match known {
                    Some(bytes) => bytes,
                    None => {
                        // A compaction elsewhere may have removed an old segment's files since,
                        // so only a size both files report is kept...
                        let idx = disk.size(&format!("{path}.idx")).await;
                        let docs = disk.size(&format!("{path}.docs")).await;
                        match (idx, docs) {
                            (Ok(idx), Ok(docs)) => {
                                lock(&self.dashboard.sizes).insert(path.clone(), idx + docs);
                                idx + docs
                            }
                            (idx, docs) => idx.unwrap_or(0) + docs.unwrap_or(0),
                        }
                    }
                };
                current.insert(path);
                listed.push(SegmentStats {
                    id,
                    documents,
                    slots,
                    bytes,
                });
            }
            let searches = shard.searches.load(Ordering::Relaxed);
            let micros = shard.search_micros.load(Ordering::Relaxed);
            stats.push(IndexStats {
                name,
                loaded: true,
                documents: listed
                    .iter()
                    .map(|segment| segment.documents)
                    .sum::<usize>()
                    + memtable,
                text_fields: shard.schema.text.clone(),
                columns: shard.schema.columns.clone(),
                dimensions: shard.schema.dimensions,
                segments: listed,
                pending_writes,
                pending_bytes,
                compacted_at: manifest
                    .as_deref()
                    .and_then(|file| file.strip_suffix(".json"))
                    .and_then(|stem| ulid::Ulid::from_string(stem).ok())
                    .map(|version| version.timestamp_ms()),
                searches,
                #[allow(clippy::cast_precision_loss)]
                average_search_ms: if searches == 0 {
                    0.0
                } else {
                    micros as f64 / searches as f64 / 1000.0
                },
                writes: shard.writes.load(Ordering::Relaxed),
            });
        }

        // ...and a segment no loaded index lists any more is forgotten.
        lock(&self.dashboard.sizes).retain(|path, _| current.contains(path));

        Ok(stats)
    }
}
