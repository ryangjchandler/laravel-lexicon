//! The Lexicon search engine as an HTTP server: one process that owns a set of indexes, answers
//! searches from memory, and stores every write on object storage, for applications in any
//! language.
//!
//! A write's response returns once its log file is stored, so a server that stops, restarts, or
//! moves loses nothing: the next one loads the indexes from the storage. Only one server should
//! use a storage location at a time, because its compaction lock lives in its memory.

mod api;
mod host;
pub mod storage;

use std::sync::Arc;

use axum::Router;
use lexicon_engine::{Lexicon, Options};
use tokio_util::task::TaskTracker;

pub use api::{FieldSettings, Settings};
pub use host::ServerHost;
pub use storage::ObjectStorage;

#[derive(Debug, Clone)]
pub struct Config {
    /// The directory in the storage that holds the indexes, one directory each.
    pub path: String,
    /// How many log files an index collects before the engine compacts them into a segment.
    pub compact_after: usize,
    /// The key every request but `/health` must send as `Authorization: Bearer {key}`, or `None`
    /// to accept any request.
    pub api_key: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        let options = Options::default();
        Self {
            path: options.path,
            compact_after: options.compact_after,
            api_key: None,
        }
    }
}

/// The server's routes, its engine, and the background work it waits for when it stops.
pub struct Server {
    pub router: Router,
    pub lexicon: Arc<Lexicon>,
    pub tasks: TaskTracker,
}

impl Server {
    #[must_use]
    pub fn new(config: Config, storage: ObjectStorage) -> Self {
        let tasks = TaskTracker::new();
        let lexicon = Arc::new(Lexicon::new(
            Options {
                path: config.path.clone(),
                compact_after: config.compact_after,
            },
            storage.clone(),
            ServerHost::new(tasks.clone()),
        ));
        let router = api::router(Arc::clone(&lexicon), storage, config.path, config.api_key);

        Self {
            router,
            lexicon,
            tasks,
        }
    }
}
