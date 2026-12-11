//! The Lexicon search engine as an HTTP server: one process that owns a set of indexes, answers
//! searches from memory, and stores every write on object storage, for applications in any
//! language.
//!
//! A write's response returns once its log file is stored, so a server that stops, restarts, or
//! moves loses nothing: the next one loads the indexes from the storage. Compaction takes a lock
//! file in the storage, so two servers that briefly share it, such as during a deploy, never
//! compact the same index at once.
//!
//! A server holds apps, each a namespace of indexes with its own keys, stored as
//! `{path}/apps/{app}.json` and `{path}/indexes/{app}/`. See [`apps`](crate::Record).

pub mod agent;
mod api;
mod apps;
mod host;
pub mod storage;

use std::sync::Arc;

use axum::Router;
use lexicon_engine::{Lexicon, Options, Result};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub use api::{FieldSettings, Settings};
pub use apps::{DEFAULT_APP, Record, valid_name};
pub use host::ServerHost;
pub use storage::ObjectStorage;

#[derive(Debug, Clone)]
pub struct Config {
    /// The directory in the storage that holds the indexes, one directory each.
    pub path: String,
    /// How many log files an index collects before the engine compacts them into a segment.
    pub compact_after: usize,
    /// A key that opens the default app, for a server with one app, or `None` to open the
    /// default app to requests without a key. Other apps' keys always work.
    pub key: Option<String>,
    /// Whether this process is a writer: it stores documents, deletions, flushes, and settings
    /// for a server to apply, but never searches, loads, or compacts an index. Any number of
    /// writers can run beside one server, or while it's stopped.
    pub writer: bool,
}

impl Default for Config {
    fn default() -> Self {
        let options = Options::default();
        Self {
            path: options.path,
            compact_after: options.compact_after,
            key: None,
            writer: false,
        }
    }
}

/// The server's routes, its apps, and the background work it waits for when it stops.
pub struct Server {
    pub router: Router,
    pub tasks: TaskTracker,
    /// Cancel it when the server starts to stop, which ends agents' change streams so the
    /// server's graceful shutdown doesn't wait for them.
    pub stopping: CancellationToken,
    apps: Arc<apps::Apps>,
}

impl Server {
    #[must_use]
    pub fn new(config: Config, storage: ObjectStorage) -> Self {
        let tasks = TaskTracker::new();
        let apps = Arc::new(apps::Apps::new(
            storage.clone(),
            &config.path,
            config.compact_after,
            config.writer,
            tasks.clone(),
            config.key,
        ));
        let stopping = CancellationToken::new();
        let router = api::router(Arc::clone(&apps), storage, config.writer, stopping.clone());

        Self {
            router,
            tasks,
            stopping,
            apps,
        }
    }

    /// The engine that holds the app `name`'s indexes.
    #[must_use]
    pub fn lexicon(&self, app: &str) -> Arc<Lexicon> {
        Arc::clone(&self.apps.app(app).lexicon)
    }

    /// Read every app's writes stored without this server, and compact what's due.
    ///
    /// # Errors
    ///
    /// Fails when the storage can't be read or written, after refreshing the other apps.
    pub async fn refresh(&self) -> Result<()> {
        self.apps.refresh().await
    }

    /// Add a key to the app `name`, creating the app when it's missing, and return the key.
    ///
    /// # Errors
    ///
    /// Fails for an invalid name, or when the storage can't be read or written.
    pub async fn create_key(&self, app: &str) -> Result<String> {
        self.apps.create_key(app).await
    }
}
