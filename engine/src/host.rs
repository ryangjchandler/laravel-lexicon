//! What the engine needs from the program it runs in: somewhere to store files, a lock that every
//! process sees, and a way to run work in the background.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;

use crate::Result;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A file's contents, a chunk at a time, so a large file needn't be held whole.
pub type Chunks = Box<dyn Iterator<Item = Bytes> + Send>;

/// Where the engine stores its indexes, such as an object storage bucket. Every process that
/// shares an index must use the same storage.
///
/// Paths separate directories with `/`. A directory exists while it holds a file, as on object
/// storage, so the engine never creates one.
pub trait Storage: Send + Sync + 'static {
    /// The file's contents, or `None` when it's missing.
    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Bytes>>>;

    /// Write `contents` to `path`, replacing any file there.
    fn put<'a>(&'a self, path: &'a str, contents: Bytes) -> BoxFuture<'a, Result<()>>;

    /// Write `chunks` to `path` in order, replacing any file there.
    fn put_chunks<'a>(&'a self, path: &'a str, chunks: Chunks) -> BoxFuture<'a, Result<()>>;

    /// The paths of the files directly in `dir`, or none when it's missing.
    fn files<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>>;

    /// The paths of the directories directly in `dir`, or none when it's missing.
    fn directories<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>>;

    /// The file's size in bytes.
    fn size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<u64>>;

    /// Delete the file, if it exists.
    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;

    /// Delete `dir` and everything in it, returning whether it existed.
    fn delete_directory<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<bool>>;
}

/// The program the engine runs in.
pub trait Host: Send + Sync + 'static {
    /// Run `work` while holding the lock `name`, which every process that shares the storage
    /// sees, for at most `ttl`, returning whether it ran. When another process holds the lock,
    /// `work` doesn't run.
    fn locked<'a>(
        &'a self,
        name: &'a str,
        ttl: Duration,
        work: BoxFuture<'a, Result<()>>,
    ) -> BoxFuture<'a, Result<bool>>;

    /// Run `work` in the background, such as a compaction a write made due. The program should
    /// let it finish before it exits, or a deploy may stop it halfway, which costs only time:
    /// the next compaction starts again.
    fn background(&self, work: BoxFuture<'static, Result<()>>) -> Result<()>;
}
