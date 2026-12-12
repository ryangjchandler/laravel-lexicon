//! The HTTP API: an index's settings, its documents, and searches of it.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Extension;
use axum::extract::{DefaultBodyLimit, Path, Query as Params, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use lexicon_engine::{Document, Field, Filter, Index, Operator, Query, Ranking, Sort, Storage};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::apps::{App, Apps, Refused};
use crate::storage::ObjectStorage;
use futures_util::stream;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

/// The largest request body: 500 documents with 1,536-dimension embeddings take about 8 MiB.
const BODY_LIMIT: usize = 64 << 20;

struct Inner {
    apps: Arc<Apps>,
    storage: ObjectStorage,
    /// Cancelled when the server stops, which ends agents' change streams.
    stopping: CancellationToken,
}

pub(crate) struct Loaded {
    settings: Settings,
    index: Index,
}

/// The app a request's key opened, which every handler but `/health` works in.
#[derive(Clone)]
struct Scope {
    app: Arc<App>,
    storage: ObjectStorage,
    stopping: CancellationToken,
}

type Shared = Extension<Scope>;

pub(crate) fn router(
    apps: Arc<Apps>,
    storage: ObjectStorage,
    writer: bool,
    stopping: CancellationToken,
) -> Router {
    let state = Arc::new(Inner {
        apps,
        storage,
        stopping,
    });
    // A writer serves only what it can do without loading an index...
    let api = if writer {
        Router::new()
            .route("/indexes", get(only_on_server))
            .route(
                "/indexes/{name}",
                get(get_settings).put(put_settings).delete(only_on_server),
            )
            .route("/indexes/{name}/search", post(only_on_server))
            .route("/changes", get(only_on_server))
            .route("/storage/get", get(only_on_server))
            .route("/storage/list", get(only_on_server))
    } else {
        Router::new()
            .route("/indexes", get(indexes))
            .route(
                "/indexes/{name}",
                get(get_settings).put(put_settings).delete(delete_index),
            )
            .route("/indexes/{name}/search", post(search))
            .route("/changes", get(changes))
            .route("/storage/get", get(storage_get))
            .route("/storage/list", get(storage_list))
    };
    let api = api
        .route("/indexes/{name}/documents", post(upsert).delete(flush))
        .route("/indexes/{name}/documents/delete", post(delete_documents))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            authorize,
        ));

    Router::new()
        .route("/health", get(health))
        .merge(api)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(state)
}

/// An index's fields and what searches do with them. Changing them makes the engine build the
/// index's segments again on its next load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The name of the documents' key, which filters and sorts may name.
    #[serde(default = "default_key")]
    pub key: String,
    #[serde(default)]
    pub fields: Vec<FieldSettings>,
    /// The dimensions of the documents' embeddings, for semantic and hybrid search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSettings {
    pub name: String,
    /// Whether a search matches the field's words.
    #[serde(default)]
    pub text: bool,
    /// How much a match in this field counts against the other text fields.
    #[serde(default = "one")]
    pub weight: u32,
    #[serde(default)]
    pub filter: bool,
    #[serde(default)]
    pub sort: bool,
}

fn default_key() -> String {
    "id".to_owned()
}

const fn one() -> u32 {
    1
}

const fn one_f64() -> f64 {
    1.0
}

impl Settings {
    fn validate(&self) -> ApiResult<()> {
        if self.key.is_empty() {
            return Err(invalid("`key` can't be empty"));
        }
        let mut names = HashSet::new();
        for field in &self.fields {
            if field.name.is_empty() || field.name == self.key {
                return Err(invalid(format!(
                    "a field can't be named `{}`; give each field a name other than the key",
                    field.name
                )));
            }
            if !names.insert(field.name.as_str()) {
                return Err(invalid(format!(
                    "the field `{}` is listed twice",
                    field.name
                )));
            }
            if field.weight == 0 {
                return Err(invalid(format!(
                    "the field `{}` has weight 0; weights start at 1",
                    field.name
                )));
            }
        }
        if self
            .dimensions
            .is_some_and(|dimensions| !(1..=16_384).contains(&dimensions))
        {
            return Err(invalid("`dimensions` must be from 1 to 16,384"));
        }

        Ok(())
    }

    pub(crate) fn index(&self, name: &str) -> Index {
        Index {
            name: name.to_owned(),
            model: name.to_owned().into(),
            key: self.key.clone().into(),
            fields: self
                .fields
                .iter()
                .map(|field| Field {
                    name: field.name.clone().into(),
                    text: field.text,
                    weight: field.weight,
                    filter: field.filter,
                    sort: field.sort,
                })
                .collect(),
            dimensions: self.dimensions,
        }
    }
}

pub(crate) struct ApiError(StatusCode, String);

type ApiResult<T> = Result<T, ApiError>;

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<lexicon_engine::Error> for ApiError {
    fn from(error: lexicon_engine::Error) -> Self {
        tracing::error!(%error, "a request failed");
        Self(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(error: serde_json::Error) -> Self {
        lexicon_engine::Error::other(error).into()
    }
}

async fn authorize(State(state): State<Arc<Inner>>, mut request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    match state.apps.authenticate(given).await {
        Ok(app) => {
            request.extensions_mut().insert(Scope {
                app,
                storage: state.storage.clone(),
                stopping: state.stopping.clone(),
            });
            next.run(request).await
        }
        Err(Refused::Unauthorized) => ApiError(
            StatusCode::UNAUTHORIZED,
            "send an app's key as `Authorization: Bearer {key}`".to_owned(),
        )
        .into_response(),
        Err(Refused::Failed(error)) => ApiError::from(error).into_response(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An index name names a directory in the storage, so it's kept to characters every store takes.
fn check_name(name: &str) -> ApiResult<()> {
    let valid = (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte));
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "`{name}` isn't a valid index name; use up to 128 letters, digits, `-`, `_`, and `.`"
        )))
    }
}

impl Scope {
    fn settings_path(&self, name: &str) -> String {
        format!("{}/{name}/settings.json", self.app.path)
    }

    async fn load(&self, name: &str) -> ApiResult<Arc<Loaded>> {
        check_name(name)?;
        if let Some(loaded) = lock(&self.app.indexes).get(name) {
            return Ok(Arc::clone(loaded));
        }
        let Some(bytes) = self.storage.get(&self.settings_path(name)).await? else {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                format!("the index `{name}` doesn't exist; create it with `PUT /indexes/{name}`"),
            ));
        };
        let settings: Settings = serde_json::from_slice(&bytes)?;
        let loaded = Arc::new(Loaded {
            index: settings.index(name),
            settings,
        });
        lock(&self.app.indexes).insert(name.to_owned(), Arc::clone(&loaded));

        Ok(loaded)
    }
}

/// `GET /indexes`: every index this server loaded or the storage holds, with its documents,
/// segments, sizes, and searches.
async fn indexes(Extension(state): Shared) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "indexes": state.app.lexicon.stats().await? })))
}

/// `GET /health`: whether the server is up, and its memory against its container's limit, for
/// whatever runs it to show and to size it up before it runs out. It needs no key.
async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "memory": {
            "resident_bytes": lexicon_engine::resident_bytes(),
            "limit_bytes": lexicon_engine::limit_bytes(),
        },
    }))
}

/// How often a change stream sends a line with no change, so an agent can tell the server is
/// still there.
const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(15);

/// `GET /changes`: a stream of the app's index changes, for an agent's cache. Each line is JSON:
/// `{"hello": true}` once the stream is live, `{"index": "posts"}` when an index's search results
/// may have changed, `{"reset": true}` when changes were missed, so every cached result is stale,
/// and `{}` as a heartbeat.
async fn changes(Extension(state): Shared) -> Response {
    let receiver = state.app.changes.subscribe();
    let mut heartbeat = tokio::time::interval(HEARTBEAT);
    heartbeat.reset();
    let lines = stream::unfold(
        (Some(receiver), heartbeat, state.stopping, true),
        |(receiver, mut heartbeat, stopping, hello)| async move {
            let mut receiver = receiver?;
            let line = if hello {
                json!({ "hello": true })
            } else {
                tokio::select! {
                    () = stopping.cancelled() => return None,
                    _ = heartbeat.tick() => json!({}),
                    change = receiver.recv() => match change {
                        Ok(change) if change.settings => json!({ "index": change.index, "settings": true }),
                        Ok(change) => json!({ "index": change.index }),
                        Err(RecvError::Lagged(_)) => json!({ "reset": true }),
                        Err(RecvError::Closed) => return None,
                    },
                }
            };
            let line = Ok::<_, std::convert::Infallible>(Bytes::from(format!("{line}\n")));
            Some((line, (Some(receiver), heartbeat, stopping, false)))
        },
    );

    (
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        axum::body::Body::from_stream(lines),
    )
        .into_response()
}

#[derive(Deserialize)]
struct StoragePath {
    path: String,
}

#[derive(Deserialize)]
struct StorageList {
    dir: String,
    #[serde(default)]
    directories: bool,
}

impl Scope {
    /// Where `path`, relative to the app's directory, is in the storage, refusing a path that
    /// would leave it, so a key reads only its own app's indexes.
    fn storage_path(&self, path: &str) -> ApiResult<String> {
        let path = path.trim_matches('/');
        if path.is_empty() {
            return Ok(self.app.path.clone());
        }
        let mut parts = path.split('/');
        let index = parts.next().unwrap_or_default();
        check_name(index)?;
        if parts.any(|part| part.is_empty() || part == "." || part == "..") {
            return Err(invalid(format!("`{path}` isn't a path inside the app")));
        }
        Ok(format!("{}/{path}", self.app.path))
    }
}

/// `GET /storage/get?path=posts/latest`: a file of the app's indexes, for an agent that keeps a
/// copy of an index, so agents read the storage without holding its credentials.
async fn storage_get(
    Extension(state): Shared,
    Params(params): Params<StoragePath>,
) -> ApiResult<Response> {
    let path = state.storage_path(&params.path)?;
    match state.storage.get(&path).await? {
        Some(bytes) => Ok(bytes.into_response()),
        None => Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("`{}` doesn't exist", params.path),
        )),
    }
}

/// `GET /storage/list?dir=posts/log`: the paths of the files, or with `directories=true` the
/// directories, directly in a directory of the app's indexes, relative to the app's directory.
async fn storage_list(
    Extension(state): Shared,
    Params(params): Params<StorageList>,
) -> ApiResult<Json<Value>> {
    let dir = state.storage_path(&params.dir)?;
    let listed = if params.directories {
        state.storage.directories(&dir).await?
    } else {
        state.storage.files(&dir).await?
    };
    let prefix = format!("{}/", state.app.path);
    let paths: Vec<&str> = listed
        .iter()
        .filter_map(|path| path.strip_prefix(&prefix))
        .collect();

    Ok(Json(json!({ "paths": paths })))
}

/// A writer's answer to what only the server does.
async fn only_on_server() -> ApiError {
    ApiError(
        StatusCode::MISDIRECTED_REQUEST,
        "this process is a writer, which only stores writes; send searches and index changes to the server"
            .to_owned(),
    )
}

/// `GET /indexes/{name}`: the index's settings.
async fn get_settings(
    Extension(state): Shared,
    Path(name): Path<String>,
) -> ApiResult<Json<Settings>> {
    Ok(Json(state.load(&name).await?.settings.clone()))
}

/// `PUT /indexes/{name}`: create the index, or change its settings. Sending the same settings
/// again changes nothing, so a deploy may send them every time.
async fn put_settings(
    Extension(state): Shared,
    Path(name): Path<String>,
    Json(settings): Json<Settings>,
) -> ApiResult<(StatusCode, Json<Settings>)> {
    check_name(&name)?;
    settings.validate()?;
    let current = match state.load(&name).await {
        Ok(loaded) => Some(loaded),
        Err(error) if error.0 == StatusCode::NOT_FOUND => None,
        Err(error) => return Err(error),
    };
    if current
        .as_ref()
        .is_some_and(|current| current.settings == settings)
    {
        return Ok((StatusCode::OK, Json(settings)));
    }

    state
        .storage
        .put(
            &state.settings_path(&name),
            Bytes::from(serde_json::to_vec(&settings)?),
        )
        .await?;
    lock(&state.app.indexes).insert(
        name.clone(),
        Arc::new(Loaded {
            index: settings.index(&name),
            settings: settings.clone(),
        }),
    );
    // ...and the engine loads the index again for its new fields, building its segments again
    // when they hold other ones.
    state.app.lexicon.unload(&name);
    state.app.publish_settings(&name);

    let status = if current.is_some() {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(settings)))
}

/// `DELETE /indexes/{name}`: delete the index, its documents, and its settings.
async fn delete_index(
    Extension(state): Shared,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    check_name(&name)?;
    let deleted = state.app.lexicon.delete_index(&name).await?;
    lock(&state.app.indexes).remove(&name);
    state.app.publish_settings(&name);
    if !deleted {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("the index `{name}` doesn't exist"),
        ));
    }

    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upsert {
    documents: Vec<DocumentRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentRequest {
    key: Value,
    #[serde(default)]
    fields: Map<String, Value>,
    #[serde(default)]
    embedding: Option<Vec<f32>>,
}

/// A key is text or an integer, as a database's primary key is.
fn check_key(key: &Value) -> Result<(), String> {
    match key {
        Value::String(key) if !key.is_empty() => Ok(()),
        Value::Number(key) if key.is_i64() || key.is_u64() => Ok(()),
        _ => Err(format!("the key {key} isn't text or an integer")),
    }
}

fn check_vector(index: &Index, vector: &[f32]) -> Result<(), String> {
    let Some(dimensions) = index.dimensions else {
        return Err(
            "the index has no embeddings; set `dimensions` in its settings first".to_owned(),
        );
    };
    if vector.len() != dimensions as usize {
        return Err(format!(
            "the vector has {} dimensions, but the index's embeddings have {dimensions}",
            vector.len()
        ));
    }
    if !vector.iter().all(|value| value.is_finite()) {
        return Err("the vector holds a value that isn't a finite number".to_owned());
    }

    Ok(())
}

/// `POST /indexes/{name}/documents`: store documents, each replacing any with the same key. Only
/// the fields the settings name are kept.
async fn upsert(
    Extension(state): Shared,
    Path(name): Path<String>,
    Json(body): Json<Upsert>,
) -> ApiResult<Json<Value>> {
    let loaded = state.load(&name).await?;
    let index = &loaded.index;
    let declared: HashSet<&str> = index
        .fields
        .iter()
        .map(|field| field.name.as_ref())
        .collect();
    let mut documents = Vec::with_capacity(body.documents.len());
    for (at, document) in body.documents.into_iter().enumerate() {
        check_key(&document.key).map_err(|error| invalid(format!("document {at}: {error}")))?;
        if let Some(embedding) = &document.embedding {
            check_vector(index, embedding)
                .map_err(|error| invalid(format!("document {at}: {error}")))?;
        }
        documents.push(Document {
            key: document.key,
            fields: document
                .fields
                .into_iter()
                .filter(|(name, _)| declared.contains(name.as_str()))
                .collect(),
            embedding: document.embedding,
        });
    }
    let count = documents.len();
    state.app.lexicon.upsert(index, documents).await?;
    state.app.publish(&name);

    Ok(Json(json!({ "upserted": count })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Keys {
    keys: Vec<Value>,
}

/// `POST /indexes/{name}/documents/delete`: remove the documents with the keys.
async fn delete_documents(
    Extension(state): Shared,
    Path(name): Path<String>,
    Json(body): Json<Keys>,
) -> ApiResult<Json<Value>> {
    let loaded = state.load(&name).await?;
    for key in &body.keys {
        check_key(key).map_err(invalid)?;
    }
    let count = body.keys.len();
    state.app.lexicon.delete(&loaded.index, body.keys).await?;
    state.app.publish(&name);

    Ok(Json(json!({ "deleted": count })))
}

/// `DELETE /indexes/{name}/documents`: remove every document, keeping the settings.
async fn flush(Extension(state): Shared, Path(name): Path<String>) -> ApiResult<Json<Value>> {
    let loaded = state.load(&name).await?;
    state.app.lexicon.flush(&loaded.index).await?;
    state.app.publish(&name);

    Ok(Json(json!({ "flushed": true })))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RankingKind {
    #[default]
    Text,
    Semantic,
    Hybrid,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Op {
    #[default]
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
}

/// At most how many values of each facet a search may ask for.
const MAX_FACET_LIMIT: u64 = 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchRequest {
    /// What the user typed, with any quoted phrases and filters such as `tag:database`.
    #[serde(default)]
    q: String,
    #[serde(default)]
    ranking: RankingKind,
    /// The embedding of `q`, for a semantic or hybrid search.
    vector: Option<Vec<f32>>,
    min_similarity: Option<f64>,
    #[serde(default = "one_f64")]
    text_weight: f64,
    #[serde(default = "one_f64")]
    semantic_weight: f64,
    #[serde(default)]
    filters: Vec<FilterRequest>,
    #[serde(default)]
    sort: Vec<SortRequest>,
    #[serde(default)]
    offset: u64,
    limit: Option<u64>,
    /// The fields to count values of across every match.
    #[serde(default)]
    facets: Vec<String>,
    facet_limit: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilterRequest {
    field: String,
    #[serde(default)]
    op: Op,
    value: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SortRequest {
    field: String,
    #[serde(default)]
    descending: bool,
}

/// `POST /indexes/{name}/search`: the keys of the documents that match, in order, with how many
/// match in all and each hit's score.
async fn search(
    Extension(state): Shared,
    Path(name): Path<String>,
    Json(body): Json<SearchRequest>,
) -> ApiResult<Json<Value>> {
    let loaded = state.load(&name).await?;
    let index = &loaded.index;
    let query = query(index, &body)?;
    let results = state.app.lexicon.search(index, &query).await?;

    Ok(Json(respond(results)))
}

/// The engine's query for a search request, after checking it against the index's settings. The
/// agent builds its local searches with it too, so both answer alike.
pub(crate) fn query<'a>(index: &Index, body: &'a SearchRequest) -> ApiResult<Query<'a>> {
    let field = |name: &str| index.fields.iter().find(|field| field.name == name);

    if !matches!(body.ranking, RankingKind::Semantic) && !index.fields.iter().any(|f| f.text) {
        return Err(invalid(
            "the index has no field that a search matches as text; set `\"text\": true` on one",
        ));
    }
    let vector = match body.ranking {
        RankingKind::Text => None,
        RankingKind::Semantic | RankingKind::Hybrid => {
            let vector = body
                .vector
                .as_deref()
                .ok_or_else(|| invalid("a semantic or hybrid search needs the `vector` of `q`"))?;
            check_vector(index, vector).map_err(invalid)?;
            if vector.iter().all(|value| *value == 0.0) {
                return Err(invalid(
                    "the `vector` is all zeros, which has no meaning to compare",
                ));
            }
            Some(vector)
        }
    };
    if body
        .min_similarity
        .is_some_and(|least| !(0.0..=1.0).contains(&least))
    {
        return Err(invalid("`min_similarity` must be from 0 to 1"));
    }

    let mut filters = Vec::with_capacity(body.filters.len());
    for filter in &body.filters {
        if filter.field != index.key && !field(&filter.field).is_some_and(|field| field.filter) {
            return Err(invalid(format!(
                "`{}` isn't filterable; set `\"filter\": true` on it in the settings",
                filter.field
            )));
        }
        let operator = match filter.op {
            Op::Eq => Operator::Eq,
            Op::Ne => Operator::Ne,
            Op::Lt => Operator::Lt,
            Op::Le => Operator::Le,
            Op::Gt => Operator::Gt,
            Op::Ge => Operator::Ge,
            Op::In => Operator::In,
            Op::NotIn => Operator::NotIn,
        };
        if matches!(operator, Operator::In | Operator::NotIn) && !filter.value.is_array() {
            return Err(invalid(format!(
                "the `in` and `not_in` filter on `{}` needs an array of values",
                filter.field
            )));
        }
        filters.push(Filter {
            field: &filter.field,
            operator,
            value: &filter.value,
        });
    }
    let mut sort = Vec::with_capacity(body.sort.len());
    for order in &body.sort {
        if order.field != index.key && !field(&order.field).is_some_and(|field| field.sort) {
            return Err(invalid(format!(
                "`{}` isn't sortable; set `\"sort\": true` on it in the settings",
                order.field
            )));
        }
        sort.push(Sort {
            field: &order.field,
            descending: order.descending,
        });
    }

    for facet in &body.facets {
        if !field(facet).is_some_and(|field| field.text || field.filter) {
            return Err(invalid(format!(
                "`{facet}` can't be a facet; set `\"filter\": true` or `\"text\": true` on it in the settings"
            )));
        }
    }
    if body
        .facet_limit
        .is_some_and(|limit| !(1..=MAX_FACET_LIMIT).contains(&limit))
    {
        return Err(invalid(format!(
            "`facet_limit` must be from 1 to {MAX_FACET_LIMIT}"
        )));
    }

    let ranking = match body.ranking {
        RankingKind::Text => Ranking::Text,
        RankingKind::Semantic => Ranking::Semantic {
            vector,
            min_similarity: body.min_similarity,
        },
        RankingKind::Hybrid => Ranking::Hybrid {
            vector,
            min_similarity: body.min_similarity,
            text_weight: body.text_weight,
            semantic_weight: body.semantic_weight,
        },
    };
    Ok(Query {
        terms: &body.q,
        ranking,
        filters,
        sort,
        offset: body.offset,
        limit: body.limit,
        facets: body.facets.iter().map(String::as_str).collect(),
        facet_limit: body.facet_limit,
    })
}

/// A search's response body.
pub(crate) fn respond(results: lexicon_engine::Results) -> Value {
    let mut body = json!({
        "keys": results.keys,
        "total": results.total,
        "hits": results.raw.get("hits").cloned().unwrap_or_default(),
    });
    if let Some(facets) = results.raw.get("facets") {
        body["facets"] = facets.clone();
    }

    body
}
