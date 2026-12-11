//! The engine's [`Storage`] on an object store: an S3-compatible bucket in production, or a local
//! directory or memory for development and tests.

use std::sync::Arc;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use lexicon_engine::{BoxFuture, Chunks, Error, Result, Storage};
use object_store::aws::AmazonS3Builder;
use object_store::buffered::BufWriter;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::prefix::PrefixStore;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use tokio::io::AsyncWriteExt;

/// An object store that holds the indexes.
#[derive(Clone)]
pub struct ObjectStorage(Arc<dyn ObjectStore>);

impl ObjectStorage {
    pub fn new(store: Arc<dyn ObjectStore>) -> Self {
        Self(store)
    }

    /// The object store itself.
    #[must_use]
    pub fn store(&self) -> Arc<dyn ObjectStore> {
        Arc::clone(&self.0)
    }

    /// The store `url` names:
    ///
    /// - `s3://bucket` or `s3://bucket/prefix`: an S3-compatible bucket, configured by the usual
    ///   `AWS_*` variables, such as `AWS_ENDPOINT` for a bucket outside AWS.
    /// - `file:///path`: a local directory, which is created when missing.
    /// - `memory://`: memory, which a restart empties.
    ///
    /// # Errors
    ///
    /// Fails for another scheme, or when the store can't be configured.
    pub fn from_url(url: &str) -> Result<Self> {
        let (scheme, rest) = url.split_once("://").ok_or_else(|| {
            Error::msg(format!("`{url}` isn't a storage URL, such as s3://bucket"))
        })?;
        let store: Arc<dyn ObjectStore> = match scheme {
            "s3" => {
                let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
                let bucket = AmazonS3Builder::from_env()
                    .with_url(format!("s3://{bucket}"))
                    .build()
                    .map_err(Error::other)?;
                if prefix.trim_matches('/').is_empty() {
                    Arc::new(bucket)
                } else {
                    Arc::new(PrefixStore::new(bucket, prefix.trim_matches('/')))
                }
            }
            "file" => {
                std::fs::create_dir_all(rest).map_err(Error::other)?;
                Arc::new(LocalFileSystem::new_with_prefix(rest).map_err(Error::other)?)
            }
            "memory" => Arc::new(InMemory::new()),
            _ => {
                return Err(Error::msg(format!(
                    "Lexicon can't store indexes at `{url}`; use s3://, file://, or memory://"
                )));
            }
        };

        Ok(Self(store))
    }
}

fn path(path: &str) -> Path {
    Path::from(path)
}

fn missing(error: &object_store::Error) -> bool {
    matches!(error, object_store::Error::NotFound { .. })
}

impl Storage for ObjectStorage {
    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Bytes>>> {
        Box::pin(async move {
            match self.0.get(&self::path(path)).await {
                Ok(found) => Ok(Some(found.bytes().await.map_err(Error::other)?)),
                Err(error) if missing(&error) => Ok(None),
                Err(error) => Err(Error::other(error)),
            }
        })
    }

    fn put<'a>(&'a self, path: &'a str, contents: Bytes) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.0
                .put(&self::path(path), PutPayload::from(contents))
                .await
                .map_err(Error::other)?;
            Ok(())
        })
    }

    fn put_chunks<'a>(&'a self, path: &'a str, chunks: Chunks) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // A small file is one PUT, and a large one a multipart upload, so a segment's file is
            // never held whole...
            let mut writer = BufWriter::new(Arc::clone(&self.0), self::path(path));
            for chunk in chunks {
                if let Err(error) = writer.put(chunk).await {
                    let _ = writer.abort().await;
                    return Err(Error::other(error));
                }
            }
            writer.shutdown().await.map_err(Error::other)
        })
    }

    fn files<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let listed = self
                .0
                .list_with_delimiter(Some(&path(dir)))
                .await
                .map_err(Error::other)?;
            Ok(listed
                .objects
                .into_iter()
                .map(|object| object.location.to_string())
                .collect())
        })
    }

    fn directories<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let listed = self
                .0
                .list_with_delimiter(Some(&path(dir)))
                .await
                .map_err(Error::other)?;
            Ok(listed
                .common_prefixes
                .into_iter()
                .map(|prefix| prefix.to_string())
                .collect())
        })
    }

    fn size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            Ok(self
                .0
                .head(&self::path(path))
                .await
                .map_err(Error::other)?
                .size)
        })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match self.0.delete(&self::path(path)).await {
                Err(error) if !missing(&error) => Err(Error::other(error)),
                _ => Ok(()),
            }
        })
    }

    fn delete_directory<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let files = self
                .0
                .list(Some(&path(dir)))
                .map_ok(|object| object.location);
            let mut deleted = self.0.delete_stream(files.boxed());
            let mut existed = false;
            while let Some(result) = deleted.next().await {
                match result {
                    Ok(_) => existed = true,
                    Err(error) if missing(&error) => {}
                    Err(error) => return Err(Error::other(error)),
                }
            }
            Ok(existed)
        })
    }
}
