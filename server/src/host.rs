//! The engine's [`Host`] on the server. A compaction lock is a file in the storage, created only
//! when it's missing, so two servers that briefly share a storage location, such as while a
//! deploy replaces one with the other, never compact the same index at once. Background
//! compactions run on a tracker that shutdown waits for.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lexicon_engine::{BoxFuture, Error, Host, Result};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, UpdateVersion};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::task::TaskTracker;

pub struct ServerHost {
    /// The locks this process holds, so its own tasks don't ask the storage.
    held: Mutex<HashSet<String>>,
    store: Arc<dyn ObjectStore>,
    /// The directory in the storage that holds the lock files.
    locks: String,
    tasks: TaskTracker,
}

/// A lock file: who holds it, and until when.
#[derive(Serialize, Deserialize)]
struct Lock {
    name: String,
    owner: String,
    /// Milliseconds since the Unix epoch.
    expires_at: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

fn token() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| Error::msg(error.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl ServerHost {
    /// A host whose lock files live in `locks` on `store`.
    #[must_use]
    pub fn new(tasks: TaskTracker, store: Arc<dyn ObjectStore>, locks: &str) -> Self {
        Self {
            held: Mutex::new(HashSet::new()),
            store,
            locks: locks.trim_matches('/').to_owned(),
            tasks,
        }
    }

    fn path(&self, name: &str) -> Path {
        let hash: String = Sha256::digest(name.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Path::from(format!("{}/{hash}.json", self.locks))
    }

    /// Take the lock file for `owner`, returning whether it did.
    async fn acquire(&self, path: &Path, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let body = |owner: &str| -> Result<PutPayload> {
            let lock = Lock {
                name: name.to_owned(),
                owner: owner.to_owned(),
                expires_at: now_ms().saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(0)),
            };
            Ok(PutPayload::from(serde_json::to_vec(&lock)?))
        };
        let create = PutOptions::from(PutMode::Create);
        match self
            .store
            .put_opts(path, body(owner)?, create.clone())
            .await
        {
            Ok(_) => return Ok(true),
            Err(object_store::Error::AlreadyExists { .. }) => {}
            Err(error) => return Err(Error::other(error)),
        }

        // Another process holds the lock, unless it stopped without releasing it...
        let current = match self.store.get(path).await {
            Ok(current) => current,
            Err(object_store::Error::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(Error::other(error)),
        };
        let version = UpdateVersion {
            e_tag: current.meta.e_tag.clone(),
            version: current.meta.version.clone(),
        };
        let bytes = current.bytes().await.map_err(Error::other)?;
        let expired =
            serde_json::from_slice::<Lock>(&bytes).map_or(true, |lock| lock.expires_at <= now_ms());
        if !expired {
            return Ok(false);
        }

        // ...so replace it only if it's still the file just read, which two processes taking
        // it over at once can't both do.
        let replace = PutOptions::from(PutMode::Update(version));
        match self.store.put_opts(path, body(owner)?, replace).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::Precondition { .. }) => Ok(false),
            // A local directory can't replace a file conditionally, but it serves one host...
            Err(object_store::Error::NotImplemented { .. }) => {
                let _ = self.store.delete(path).await;
                match self.store.put_opts(path, body(owner)?, create).await {
                    Ok(_) => Ok(true),
                    Err(object_store::Error::AlreadyExists { .. }) => Ok(false),
                    Err(error) => Err(Error::other(error)),
                }
            }
            Err(error) => Err(Error::other(error)),
        }
    }

    /// Delete the lock file if `owner` still holds it.
    async fn release(&self, path: &Path, owner: &str) {
        let Ok(current) = self.store.get(path).await else {
            return;
        };
        let Ok(bytes) = current.bytes().await else {
            return;
        };
        if serde_json::from_slice::<Lock>(&bytes).is_ok_and(|lock| lock.owner == owner)
            && let Err(error) = self.store.delete(path).await
        {
            tracing::warn!(%error, "a compaction lock wasn't released; it expires on its own");
        }
    }
}

/// Forgets a lock this process holds when the work ends, even when the request that ran it is
/// dropped.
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
        ttl: Duration,
        work: BoxFuture<'a, Result<()>>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let taken = self
                .held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned());
            if !taken {
                return Ok(false);
            }
            let _held = Held(&self.held, name);

            let path = self.path(name);
            let owner = token()?;
            if !self.acquire(&path, name, &owner, ttl).await? {
                return Ok(false);
            }
            let ran = work.await;
            self.release(&path, &owner).await;
            ran.map(|()| true)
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
