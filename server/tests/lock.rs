//! The compaction lock in the storage, held by two hosts on one storage as two servers would be
//! while a deploy replaces one with the other.

use std::sync::Arc;
use std::time::Duration;

use lexicon_engine::Host;
use lexicon_server::ServerHost;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use serde_json::json;
use tokio::sync::oneshot;
use tokio_util::task::TaskTracker;

const TTL: Duration = Duration::from_secs(300);

fn stores(test: &str) -> Vec<(&'static str, Arc<dyn ObjectStore>)> {
    let dir = std::env::temp_dir().join(format!("lexicon-lock-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    vec![
        ("memory", Arc::new(InMemory::new())),
        (
            "local",
            Arc::new(LocalFileSystem::new_with_prefix(dir).unwrap()),
        ),
    ]
}

async fn files(store: &Arc<dyn ObjectStore>) -> Vec<Path> {
    let listed = store
        .list_with_delimiter(Some(&Path::from("locks")))
        .await
        .unwrap();
    listed
        .objects
        .into_iter()
        .map(|object| object.location)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_host_at_a_time_holds_a_lock() {
    for (kind, store) in stores("one") {
        let first = Arc::new(ServerHost::new(
            TaskTracker::new(),
            Arc::clone(&store),
            "locks",
        ));
        let second = ServerHost::new(TaskTracker::new(), Arc::clone(&store), "locks");

        // While the first host compacts, the second can't take the lock...
        let (started, running) = oneshot::channel();
        let (finish, finished) = oneshot::channel::<()>();
        let holder = Arc::clone(&first);
        let held = tokio::spawn(async move {
            holder
                .locked(
                    "lexicon:compact:posts",
                    TTL,
                    Box::pin(async move {
                        started.send(()).unwrap();
                        finished.await.unwrap();
                        Ok(())
                    }),
                )
                .await
        });
        running.await.unwrap();
        let ran = second
            .locked("lexicon:compact:posts", TTL, Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert!(!ran, "{kind}: two hosts held the lock");
        // ...though another index's lock is free.
        let other = second
            .locked("lexicon:compact:recipes", TTL, Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert!(other, "{kind}");

        // Once the first finishes, it releases the lock, and the second takes it.
        finish.send(()).unwrap();
        assert!(held.await.unwrap().unwrap(), "{kind}");
        assert!(
            files(&store).await.is_empty(),
            "{kind}: the lock file stayed"
        );
        let ran = second
            .locked("lexicon:compact:posts", TTL, Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert!(ran, "{kind}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lock_left_by_a_stopped_host_expires() {
    for (kind, store) in stores("expires") {
        let host = ServerHost::new(TaskTracker::new(), Arc::clone(&store), "locks");

        // A host that stops mid-compaction leaves its lock file behind; while it's unexpired, the
        // lock stays taken...
        let ran = host
            .locked("lexicon:compact:posts", TTL, Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert!(ran, "{kind}");
        let (started, running) = oneshot::channel();
        let stuck = ServerHost::new(TaskTracker::new(), Arc::clone(&store), "locks");
        let stopped = tokio::spawn(async move {
            stuck
                .locked(
                    "lexicon:compact:posts",
                    TTL,
                    Box::pin(async move {
                        started.send(()).unwrap();
                        std::future::pending::<()>().await;
                        Ok(())
                    }),
                )
                .await
        });
        running.await.unwrap();
        stopped.abort();
        let _ = stopped.await;
        let left = files(&store).await;
        assert_eq!(left.len(), 1, "{kind}");
        let ran = host
            .locked("lexicon:compact:posts", TTL, Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert!(!ran, "{kind}: took an unexpired lock");

        // ...and once it expires, another host takes it over.
        let expired = json!({ "name": "lexicon:compact:posts", "owner": "gone", "expires_at": 1 });
        store
            .put(&left[0], expired.to_string().into())
            .await
            .unwrap();
        let ran = host
            .locked("lexicon:compact:posts", TTL, Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert!(ran, "{kind}: an expired lock stayed taken");
        assert!(files(&store).await.is_empty(), "{kind}");
    }
}
