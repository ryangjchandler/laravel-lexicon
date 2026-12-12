//! Lexicon's engine, `lexicon-engine`, plugged into Laravel: it stores its indexes on a storage
//! disk, compacts under a cache lock, and runs `laravel::search`'s searches.

use std::sync::Arc;
use std::time::Duration;

use laravel::search::{self, Document, EMBEDDING_COLUMN, Engine, Hits, Index, Search};
use laravel::storage::{self, Bytes, Disk, NotFound};
use laravel::stream::{self as stream, TryStreamExt};
use laravel::time::ExactDuration;
use lexicon_engine::{BoxFuture, Chunks, Host, Lexicon, Storage};
use serde_json::Value as Json;

/// The largest file Lexicon reads: segments hold whole indexes, so they may be large.
const READ_LIMIT: u64 = 1 << 40;

/// The storage disk `LEXICON_DISK` names, or the application's default disk.
pub(crate) struct DiskStorage(pub(crate) Option<String>);

impl DiskStorage {
    fn disk(&self) -> laravel::Result<Disk> {
        match &self.0 {
            Some(name) => storage::disk(name),
            None => storage::default_disk(),
        }
    }
}

/// Runs `future`, turning its error into the engine's.
fn run<'a, T: Send + 'a>(
    future: impl Future<Output = laravel::Result<T>> + Send + 'a,
) -> BoxFuture<'a, lexicon_engine::Result<T>> {
    Box::pin(async move { future.await.map_err(lexicon_engine::Error::other) })
}

impl Storage for DiskStorage {
    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, lexicon_engine::Result<Option<Bytes>>> {
        run(async move {
            match self.disk()?.get_with_limit(path, READ_LIMIT).await {
                Ok(bytes) => Ok(Some(bytes)),
                Err(error) if error.is::<NotFound>() => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    fn put<'a>(
        &'a self,
        path: &'a str,
        contents: Bytes,
    ) -> BoxFuture<'a, lexicon_engine::Result<()>> {
        run(async move { self.disk()?.put(path, contents).await })
    }

    fn put_chunks<'a>(
        &'a self,
        path: &'a str,
        chunks: Chunks,
    ) -> BoxFuture<'a, lexicon_engine::Result<()>> {
        run(async move {
            self.disk()?
                .write_stream(path, stream::iter(chunks.map(Ok::<_, laravel::Error>)))
                .await
        })
    }

    fn files<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, lexicon_engine::Result<Vec<String>>> {
        run(async move { self.disk()?.files(dir).try_collect().await })
    }

    fn directories<'a>(
        &'a self,
        dir: &'a str,
    ) -> BoxFuture<'a, lexicon_engine::Result<Vec<String>>> {
        run(async move {
            let disk = self.disk()?;
            if !disk.directory_exists(dir).await? {
                return Ok(Vec::new());
            }
            disk.directories(dir).try_collect().await
        })
    }

    fn size<'a>(&'a self, path: &'a str) -> BoxFuture<'a, lexicon_engine::Result<u64>> {
        run(async move { self.disk()?.size(path).await })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, lexicon_engine::Result<()>> {
        run(async move { self.disk()?.delete(path).await })
    }

    fn delete_directory<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, lexicon_engine::Result<bool>> {
        run(async move {
            let disk = self.disk()?;
            if !disk.directory_exists(dir).await? {
                return Ok(false);
            }
            disk.delete_directory(dir).await?;
            Ok(true)
        })
    }
}

/// Locks with the application's cache, and runs background work as the application's
/// background tasks, which a graceful shutdown waits for.
pub(crate) struct LaravelHost;

impl Host for LaravelHost {
    fn locked<'a>(
        &'a self,
        name: &'a str,
        ttl: Duration,
        work: BoxFuture<'a, lexicon_engine::Result<()>>,
    ) -> BoxFuture<'a, lexicon_engine::Result<bool>> {
        run(async move {
            let ran = laravel::cache::lock(name, ExactDuration::from(ttl))?
                .get(async || Ok(work.await?))
                .await?;
            Ok(ran.is_some())
        })
    }

    fn background(
        &self,
        work: BoxFuture<'static, lexicon_engine::Result<()>>,
    ) -> lexicon_engine::Result<()> {
        laravel::task::background(async move { Ok(work.await?) })
            .map_err(lexicon_engine::Error::other)
    }
}

/// The search engine that `SEARCH_ENGINE=lexicon` chooses, backed by the application's
/// [`Lexicon`].
pub(crate) struct LexiconEngine(pub(crate) Arc<Lexicon>);

impl Engine for LexiconEngine {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> laravel::Result<()> {
        let documents = documents
            .iter()
            .map(|document| {
                // The embedding leaves the fields, for the engine to store as 8-bit codes...
                let mut fields = document.fields.clone();
                let embedding = index
                    .dimensions
                    .and_then(|_| fields.remove(EMBEDDING_COLUMN))
                    .and_then(|vector| {
                        vector
                            .as_array()?
                            .iter()
                            .map(|value| value.as_f64().map(|value| value as f32))
                            .collect()
                    });
                lexicon_engine::Document {
                    key: document.key.clone(),
                    fields,
                    embedding,
                }
            })
            .collect();

        Ok(self.0.upsert(&of(index), documents).await?)
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> laravel::Result<()> {
        Ok(self.0.delete(&of(index), keys.to_vec()).await?)
    }

    async fn search(&self, index: &Index, search: &Search) -> laravel::Result<Hits> {
        let query = query(index, search)?;
        let results = self.0.search(&of(index), &query).await?;

        Ok(Hits::new(results.keys, results.total).raw(results.raw))
    }

    async fn flush(&self, index: &Index) -> laravel::Result<()> {
        Ok(self.0.flush(&of(index)).await?)
    }

    async fn sync_index(&self, index: &Index) -> laravel::Result<()> {
        self.0.register(&of(index));

        Ok(())
    }

    async fn delete_index(&self, name: &str) -> laravel::Result<bool> {
        Ok(self.0.delete_index(name).await?)
    }
}

/// The engine's index for a model's marks.
fn of(index: &Index) -> lexicon_engine::Index {
    lexicon_engine::Index {
        name: index.name.clone(),
        model: index.model.into(),
        key: index.key.into(),
        fields: index
            .fields
            .iter()
            .map(|field| lexicon_engine::Field {
                name: field.name.into(),
                text: field.text.is_some(),
                weight: field.weight,
                filter: field.filter,
                sort: field.sort,
            })
            .collect(),
        dimensions: index.dimensions,
    }
}

/// The engine's query for `search`, after checking that Lexicon can run it, with errors that say
/// how to fix the model.
pub(crate) fn query<'a>(
    index: &Index,
    search: &'a Search,
) -> laravel::Result<lexicon_engine::Query<'a>> {
    let model = index.model;
    if let Some(option) = search
        .options
        .keys()
        .find(|option| !matches!(option.as_str(), "facets" | "facet_limit"))
    {
        return Err(laravel::Error::msg(format!(
            "Lexicon takes only `facets` and `facet_limit` in `options`, so a search of `{model}` can't pass \
             `{option}`; use `filter`, `order_by`, and `limit` instead"
        )));
    }
    let names = || {
        laravel::Error::msg(format!(
            "`facets` in a search of `{model}` must be an array of field names, as in \
             `json!({{\"facets\": [\"tags\"]}})`"
        ))
    };
    let facets = match search.options.get("facets") {
        None => Vec::new(),
        Some(Json::Array(facets)) => facets
            .iter()
            .map(|facet| {
                let name = facet.as_str().ok_or_else(names)?;
                if !index
                    .fields
                    .iter()
                    .any(|field| field.name == name && (field.filter || field.text.is_some()))
                {
                    return Err(laravel::Error::msg(format!(
                        "a search of `{model}` can't count `{name}` as a facet; mark it \
                         `#[search(filterable)]` to count its values, or `#[search]` to count its words"
                    )));
                }
                Ok(name)
            })
            .collect::<laravel::Result<_>>()?,
        Some(_) => return Err(names()),
    };
    let facet_limit = match search.options.get("facet_limit") {
        None => None,
        Some(limit) => Some(
            limit
                .as_u64()
                .filter(|limit| (1..=1000).contains(limit))
                .ok_or_else(|| {
                    laravel::Error::msg(format!(
                        "`facet_limit` in a search of `{model}` must be a whole number from 1 to 1000"
                    ))
                })?,
        ),
    };
    let by_text = !matches!(search.ranking, search::Ranking::Semantic { .. });
    if by_text && !index.fields.iter().any(|field| field.text.is_some()) {
        return Err(laravel::Error::msg(format!(
            "`{model}` has no field that a search matches as text; mark one with `#[search]`"
        )));
    }
    let embedding = |vector: &'a Option<laravel::db::Vector>| {
        vector.as_deref().ok_or_else(|| {
            laravel::Error::msg(format!(
                "a semantic or hybrid search of `{model}` on Lexicon needs embeddings; declare them with \
                 `#[model(searchable(embedding(dimensions = 1536)))]` and register an embedder with \
                 `app.search().embed_with(..)`"
            ))
        })
    };
    let ranking = match &search.ranking {
        search::Ranking::Text => lexicon_engine::Ranking::Text,
        search::Ranking::Semantic {
            vector,
            min_similarity,
        } => lexicon_engine::Ranking::Semantic {
            vector: Some(embedding(vector)?),
            min_similarity: *min_similarity,
        },
        search::Ranking::Hybrid {
            vector,
            min_similarity,
            text_weight,
            semantic_weight,
        } => lexicon_engine::Ranking::Hybrid {
            vector: Some(embedding(vector)?),
            min_similarity: *min_similarity,
            text_weight: *text_weight,
            semantic_weight: *semantic_weight,
        },
        _ => {
            return Err(laravel::Error::msg(format!(
                "a search of `{model}` ranks in a way this version of Lexicon doesn't know; upgrade Lexicon"
            )));
        }
    };
    let filters = search
        .filters
        .iter()
        .map(|filter| {
            let operator = match filter.operator {
                search::Operator::Eq => lexicon_engine::Operator::Eq,
                search::Operator::Ne => lexicon_engine::Operator::Ne,
                search::Operator::Lt => lexicon_engine::Operator::Lt,
                search::Operator::Le => lexicon_engine::Operator::Le,
                search::Operator::Gt => lexicon_engine::Operator::Gt,
                search::Operator::Ge => lexicon_engine::Operator::Ge,
                search::Operator::In => lexicon_engine::Operator::In,
                search::Operator::NotIn => lexicon_engine::Operator::NotIn,
                _ => {
                    return Err(laravel::Error::msg(format!(
                        "a search of `{model}` filters `{}` in a way this version of Lexicon doesn't know; \
                         upgrade Lexicon",
                        filter.field
                    )));
                }
            };
            Ok(lexicon_engine::Filter {
                field: &filter.field,
                operator,
                value: &filter.value,
            })
        })
        .collect::<laravel::Result<_>>()?;

    Ok(lexicon_engine::Query {
        terms: &search.terms,
        ranking,
        filters,
        sort: search
            .sort
            .iter()
            .map(|sort| lexicon_engine::Sort {
                field: &sort.field,
                descending: sort.descending,
            })
            .collect(),
        offset: search.offset,
        limit: search.limit,
        facets,
        facet_limit,
    })
}
