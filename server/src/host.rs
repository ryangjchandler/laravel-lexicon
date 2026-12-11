//! The engine's [`Host`] on the server: one process owns the indexes, so its locks live in memory,
//! and background compactions run on a tracker that shutdown waits for.

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use lexicon_engine::{BoxFuture, Host, Result};
use tokio_util::task::TaskTracker;

pub struct ServerHost {
    locks: Mutex<HashSet<String>>,
    tasks: TaskTracker,
}

impl ServerHost {
    #[must_use]
    pub fn new(tasks: TaskTracker) -> Self {
        Self {
            locks: Mutex::new(HashSet::new()),
            tasks,
        }
    }
}

/// Releases a lock when the work ends, even when the request that ran it is dropped.
struct Held<'a>(&'a Mutex<HashSet<String>>, &'a str);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(self.1);
    }
}

impl Host for ServerHost {
    fn locked<'a>(
        &'a self,
        name: &'a str,
        _ttl: Duration,
        work: BoxFuture<'a, Result<()>>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let taken = self
                .locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned());
            if !taken {
                return Ok(false);
            }
            let _held = Held(&self.locks, name);
            work.await.map(|()| true)
        })
    }

    fn background(&self, work: BoxFuture<'static, Result<()>>) -> Result<()> {
        self.tasks.spawn(async move {
            if let Err(error) = work.await {
                tracing::warn!(%error, "a background compaction failed; the next refresh tries again");
            }
        });
        Ok(())
    }
}
