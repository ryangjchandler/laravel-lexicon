//! The `lexicon` engine when `LEXICON_URL` is set: every write and search goes to a Lexicon server,
//! or to an agent beside the application, over HTTP, instead of to an engine in this process.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use laravel::http::client::{self, Error, PendingRequest, Response};
use laravel::search::{Document, EMBEDDING_COLUMN, Engine, Hits, Index, Search};
use lexicon_engine::{Operator, Ranking};
use serde_json::{Value as Json, json};

use crate::engine::query;

/// How many times a request is sent when the server can't be reached, such as while it restarts.
const ATTEMPTS: u32 = 3;

/// How long a request's attempts may take in all, so a stalled server can't hold a request
/// longer than one attempt could.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);

/// The search engine that `SEARCH_ENGINE=lexicon` chooses when `LEXICON_URL` names a server.
pub(crate) struct RemoteEngine {
    server: PendingRequest,
    url: String,
    /// Each index's settings as this process last sent them, so it sends them once, before the
    /// index's first write or search, and again only when a deploy changes the model's marks.
    sent: Mutex<HashMap<String, Json>>,
}

impl RemoteEngine {
    pub(crate) fn new(url: &str, key: Option<&str>) -> Self {
        let url = url.trim_end_matches('/').to_owned();
        let server = client::base_url(&url).accept_json();
        Self {
            server: match key {
                Some(key) => server.token(key),
                None => server,
            },
            url,
            sent: Mutex::new(HashMap::new()),
        }
    }

    /// Send `request`, retrying only when the server can't be reached, and return its response
    /// whatever its status.
    async fn send(&self, request: PendingRequest) -> laravel::Result<Response> {
        let sent = request
            .retry(ATTEMPTS, Duration::from_millis(100))
            .retry_when(|error, _| matches!(error, Error::Connection(_)))
            .total_timeout(TOTAL_TIMEOUT)
            .await;
        match sent {
            Ok(response) => Ok(response),
            Err(Error::Status(response)) => Ok(*response),
            Err(error) => Err(laravel::Error::msg(format!(
                "Lexicon couldn't reach its server at {}, which LEXICON_URL names: {error}",
                self.url
            ))),
        }
    }

    /// Send a request about `index`, first sending the index's settings if this process hasn't.
    /// If the server doesn't know the index, such as after someone deleted it, it sends the
    /// settings and the request again.
    async fn about(
        &self,
        index: &Index,
        request: impl Fn(&PendingRequest) -> PendingRequest,
    ) -> laravel::Result<Response> {
        self.settle(index, false).await?;
        let response = self.send(request(&self.server)).await?;
        if response.status() != 404 {
            return answer(response);
        }
        self.settle(index, true).await?;
        answer(self.send(request(&self.server)).await?)
    }

    /// Send the index's settings, unless this process already sent the same ones and `force` isn't
    /// set.
    async fn settle(&self, index: &Index, force: bool) -> laravel::Result<()> {
        let settings = settings(index);
        if !force && lock(&self.sent).get(&index.name) == Some(&settings) {
            return Ok(());
        }
        let request = self
            .server
            .put("/indexes/{name}")
            .url_parameters([("name", &index.name)])
            .json(&settings);
        answer(self.send(request).await?)?;
        lock(&self.sent).insert(index.name.clone(), settings);

        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The response, or the server's error as the application's.
fn answer(response: Response) -> laravel::Result<Response> {
    if response.successful() {
        return Ok(response);
    }
    let message = response
        .json::<Json>()
        .ok()
        .and_then(|body| body["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| response.text().into_owned());
    Err(laravel::Error::msg(format!(
        "the Lexicon server answered {}: {message}",
        response.status()
    )))
}

/// The server's settings for a model's marks, as the embedded engine reads them.
fn settings(index: &Index) -> Json {
    let fields: Vec<Json> = index
        .fields
        .iter()
        .map(|field| {
            json!({
                "name": field.name,
                "text": field.text.is_some(),
                "weight": field.weight,
                "filter": field.filter,
                "sort": field.sort,
            })
        })
        .collect();
    let mut settings = json!({ "key": index.key, "fields": fields });
    if let Some(dimensions) = index.dimensions {
        settings["dimensions"] = json!(dimensions);
    }
    settings
}

impl Engine for RemoteEngine {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> laravel::Result<()> {
        let documents: Vec<Json> = documents
            .iter()
            .map(|document| {
                let mut fields = document.fields.clone();
                let embedding = index
                    .dimensions
                    .and_then(|_| fields.remove(EMBEDDING_COLUMN));
                let mut document = json!({ "key": document.key, "fields": fields });
                if let Some(embedding) = embedding.filter(|embedding| !embedding.is_null()) {
                    document["embedding"] = embedding;
                }
                document
            })
            .collect();
        let body = json!({ "documents": documents });
        self.about(index, |server| {
            server
                .post("/indexes/{name}/documents")
                .url_parameters([("name", &index.name)])
                .json(&body)
        })
        .await?;

        Ok(())
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> laravel::Result<()> {
        let body = json!({ "keys": keys });
        self.about(index, |server| {
            server
                .post("/indexes/{name}/documents/delete")
                .url_parameters([("name", &index.name)])
                .json(&body)
        })
        .await?;

        Ok(())
    }

    async fn search(&self, index: &Index, search: &Search) -> laravel::Result<Hits> {
        // The same checks as the embedded engine, so a search fails alike in both...
        let query = query(index, search)?;
        let mut body = json!({
            "q": query.terms,
            "filters": query.filters.iter().map(|filter| json!({
                "field": filter.field,
                "op": operator(filter.operator),
                "value": filter.value,
            })).collect::<Vec<_>>(),
            "sort": query.sort.iter().map(|sort| json!({
                "field": sort.field,
                "descending": sort.descending,
            })).collect::<Vec<_>>(),
            "offset": query.offset,
        });
        if let Some(limit) = query.limit {
            body["limit"] = json!(limit);
        }
        if !query.facets.is_empty() {
            body["facets"] = json!(query.facets);
            body["facet_limit"] = json!(query.facet_limit);
        }
        match query.ranking {
            Ranking::Text => {}
            Ranking::Semantic {
                vector,
                min_similarity,
            } => {
                body["ranking"] = json!("semantic");
                body["vector"] = json!(vector);
                body["min_similarity"] = json!(min_similarity);
            }
            Ranking::Hybrid {
                vector,
                min_similarity,
                text_weight,
                semantic_weight,
            } => {
                body["ranking"] = json!("hybrid");
                body["vector"] = json!(vector);
                body["min_similarity"] = json!(min_similarity);
                body["text_weight"] = json!(text_weight);
                body["semantic_weight"] = json!(semantic_weight);
            }
        }

        let found: Json = self
            .about(index, |server| {
                server
                    .post("/indexes/{name}/search")
                    .url_parameters([("name", &index.name)])
                    .json(&body)
            })
            .await?
            .json()?;
        let keys = found["keys"].as_array().cloned().unwrap_or_default();
        let total = found["total"].as_u64().unwrap_or_default();

        let mut raw = json!({ "hits": found["hits"], "total": total });
        if let Some(facets) = found.get("facets") {
            raw["facets"] = facets.clone();
        }

        Ok(Hits::new(keys, total).raw(raw))
    }

    async fn flush(&self, index: &Index) -> laravel::Result<()> {
        self.about(index, |server| {
            server
                .delete("/indexes/{name}/documents")
                .url_parameters([("name", &index.name)])
        })
        .await?;

        Ok(())
    }

    async fn sync_index(&self, index: &Index) -> laravel::Result<()> {
        self.settle(index, true).await
    }

    async fn delete_index(&self, name: &str) -> laravel::Result<bool> {
        lock(&self.sent).remove(name);
        let request = self
            .server
            .delete("/indexes/{name}")
            .url_parameters([("name", name)]);
        let response = self.send(request).await?;
        if response.status() == 404 {
            return Ok(false);
        }
        answer(response)?;

        Ok(true)
    }
}

fn operator(operator: Operator) -> &'static str {
    match operator {
        Operator::Eq => "eq",
        Operator::Ne => "ne",
        Operator::Lt => "lt",
        Operator::Le => "le",
        Operator::Gt => "gt",
        Operator::Ge => "ge",
        Operator::In => "in",
        Operator::NotIn => "not_in",
    }
}

impl RemoteEngine {
    /// The server's indexes and memory, for the dashboard.
    pub(crate) async fn stats(&self) -> laravel::Result<(Json, Json)> {
        let indexes: Json = answer(self.send(self.server.get("/indexes")).await?)?.json()?;
        let health: Json = answer(self.send(self.server.get("/health")).await?)?.json()?;
        Ok((indexes["indexes"].clone(), health["memory"].clone()))
    }
}
