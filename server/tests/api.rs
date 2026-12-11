//! The server's HTTP API, driven the way a client drives it, on one storage that a second server
//! reads after the first stops, as a restart or a scale-from-zero does.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use lexicon_server::{Config, ObjectStorage, Server};
use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_with(router, method, uri, body, Some("secret")).await
}

async fn call_with(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    key: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(key) = key {
        request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn server(store: &Arc<InMemory>) -> Server {
    Server::new(
        Config {
            key: Some("secret".to_owned()),
            compact_after: 2,
            ..Config::default()
        },
        ObjectStorage::new(Arc::clone(store) as _),
    )
}

fn settings() -> Value {
    json!({
        "fields": [
            { "name": "title", "text": true, "weight": 3 },
            { "name": "body", "text": true },
            { "name": "tags", "text": true },
            { "name": "views", "filter": true, "sort": true },
        ],
        "dimensions": 3,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn indexes_survive_a_restart_through_the_storage() {
    let store = Arc::new(InMemory::new());
    let first = server(&store);
    let api = &first.router;

    // Creating an index is idempotent, so a deploy can send its settings every time...
    let (status, _) = call(api, Method::PUT, "/indexes/posts", Some(settings())).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = call(api, Method::PUT, "/indexes/posts", Some(settings())).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(
        api,
        Method::POST,
        "/indexes/posts/documents",
        Some(json!({ "documents": [
            { "key": 1, "fields": { "title": "Database backups", "body": "nightly", "tags": "ops", "views": 10 }, "embedding": [1.0, 0.0, 0.0] },
            { "key": 2, "fields": { "title": "Pasta", "body": "backups of sauce", "tags": "database", "views": 50 }, "embedding": [0.0, 1.0, 0.0] },
            { "key": 3, "fields": { "title": "Queues", "body": "workers", "tags": "ops", "views": 30, "ignored": true }, "embedding": [0.0, 0.0, 1.0] },
        ] })),
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "upserted": 3 })));

    // A title match outranks a body match, and a write is searchable at once...
    let (_, found) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "q": "backups" })),
    )
    .await;
    assert_eq!(found["keys"], json!([1, 2]));
    assert_eq!(found["total"], 2);

    // ...with field filters typed in the terms, request filters, and sorts.
    let (_, found) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "q": "backups tags:database" })),
    )
    .await;
    assert_eq!(found["keys"], json!([2]));
    let (_, found) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "filters": [{ "field": "views", "op": "ge", "value": 30 }], "sort": [{ "field": "views", "descending": true }] })),
    )
    .await;
    assert_eq!(found["keys"], json!([2, 3]));
    let (_, found) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "ranking": "semantic", "vector": [0.1, 0.0, 0.9], "limit": 1 })),
    )
    .await;
    assert_eq!(found["keys"], json!([3]));

    let (status, _) = call(
        api,
        Method::POST,
        "/indexes/posts/documents/delete",
        Some(json!({ "keys": [3] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // A second server on the same storage, as after a restart, finds every write...
    first.tasks.close();
    first.tasks.wait().await;
    drop(first);
    let second = server(&store);
    let api = &second.router;
    let (_, found) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "q": "" })),
    )
    .await;
    assert_eq!(found["total"], 2);
    let (_, kept) = call(api, Method::GET, "/indexes/posts", None).await;
    assert_eq!(kept["dimensions"], 3);

    // ...and flushing keeps the index, while deleting removes it.
    let (status, _) = call(api, Method::DELETE, "/indexes/posts/documents", None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, found) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "q": "" })),
    )
    .await;
    assert_eq!(found["total"], 0);
    let (status, _) = call(api, Method::DELETE, "/indexes/posts", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "q": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn requests_need_the_key_and_valid_input() {
    let store = Arc::new(InMemory::new());
    let server = server(&store);
    let api = &server.router;

    let (status, health) = call_with(api, Method::GET, "/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");
    if cfg!(target_os = "linux") {
        assert!(
            health["memory"]["resident_bytes"].as_u64().unwrap() > 0,
            "{health}"
        );
    }
    let (status, _) = call_with(api, Method::GET, "/indexes", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call_with(api, Method::GET, "/indexes", None, Some("wrong")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = call(api, Method::PUT, "/indexes/..", Some(settings())).await;
    assert_ne!(status, StatusCode::CREATED);
    call(api, Method::PUT, "/indexes/posts", Some(settings())).await;

    // A vector of other dimensions, a filter on an unmarked field, and a semantic search without
    // a vector are refused with what to fix...
    let (status, body) = call(
        api,
        Method::POST,
        "/indexes/posts/documents",
        Some(json!({ "documents": [{ "key": 1, "embedding": [1.0, 2.0] }] })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"].as_str().unwrap().contains("dimensions"),
        "{body}"
    );
    let (status, _) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "filters": [{ "field": "title", "value": "x" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "ranking": "semantic" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // ...and a missing index is a 404.
    let (status, _) = call(
        api,
        Method::POST,
        "/indexes/missing/search",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn apps_keep_their_indexes_apart() {
    let store = Arc::new(InMemory::new());
    let server = server(&store);
    let api = &server.router;
    let production = server.create_key("production").await.unwrap();
    let staging = server.create_key("staging").await.unwrap();
    assert!(production.starts_with("lxk_production_"), "{production}");

    // Each app has its own `posts` index...
    for (key, title) in [(&production, "live backups"), (&staging, "test backups")] {
        let key = Some(key.as_str());
        let (status, _) =
            call_with(api, Method::PUT, "/indexes/posts", Some(settings()), key).await;
        assert_eq!(status, StatusCode::CREATED);
        call_with(
            api,
            Method::POST,
            "/indexes/posts/documents",
            Some(json!({ "documents": [{ "key": 1, "fields": { "title": title } }] })),
            key,
        )
        .await;
    }
    let search = |key: &str| {
        let key = key.to_owned();
        async move {
            call_with(
                api,
                Method::POST,
                "/indexes/posts/search",
                Some(json!({ "q": "live" })),
                Some(&key),
            )
            .await
            .1["total"]
                .clone()
        }
    };
    assert_eq!(search(&production).await, 1);
    assert_eq!(search(&staging).await, 0);
    // ...which the default app doesn't see either.
    let (status, _) = call(api, Method::POST, "/indexes/posts/search", Some(json!({}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A second key works beside the first, so keys rotate without downtime...
    let rotated = server.create_key("production").await.unwrap();
    assert_eq!(search(&rotated).await, 1);
    assert_eq!(search(&production).await, 1);

    // ...and a key with another app's name, a made-up secret, or a missing app is refused.
    let secret = production.rsplit('_').next().unwrap();
    for forged in [
        format!("lxk_staging_{secret}"),
        "lxk_production_0000".to_owned(),
        format!("lxk_missing_{secret}"),
    ] {
        let (status, _) = call_with(api, Method::GET, "/indexes", None, Some(&forged)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{forged}");
    }

    // Revoking a key is a write to the app's record, which a server reads on its next check.
    store
        .put(
            &object_store::path::Path::from("lexicon/apps/production.json"),
            json!({ "keys": [] }).to_string().into(),
        )
        .await
        .unwrap();
    let fresh = self::server(&store);
    let (status, _) = call_with(
        &fresh.router,
        Method::GET,
        "/indexes",
        None,
        Some(&production),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_writer_stores_writes_for_a_stopped_server() {
    let store = Arc::new(InMemory::new());
    let key = Some("secret");
    let writer = Server::new(
        Config {
            key: Some("secret".to_owned()),
            compact_after: 2,
            writer: true,
            ..Config::default()
        },
        ObjectStorage::new(Arc::clone(&store) as _),
    );
    let api = &writer.router;

    // A writer takes settings and writes, past the point a server would compact...
    let (status, _) = call_with(api, Method::PUT, "/indexes/posts", Some(settings()), key).await;
    assert_eq!(status, StatusCode::CREATED);
    for id in 1..=5 {
        let (status, _) = call_with(
            api,
            Method::POST,
            "/indexes/posts/documents",
            Some(json!({ "documents": [{ "key": id, "fields": { "title": format!("backup {id}") } }] })),
            key,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    call_with(
        api,
        Method::POST,
        "/indexes/posts/documents/delete",
        Some(json!({ "keys": [5] })),
        key,
    )
    .await;
    writer.tasks.close();
    writer.tasks.wait().await;

    // ...but never compacts, and sends searches to the server.
    let segments = store
        .list_with_delimiter(Some(&object_store::path::Path::from(
            "lexicon/indexes/default/posts/segments",
        )))
        .await
        .unwrap();
    assert!(segments.objects.is_empty(), "a writer compacted");
    let (status, _) = call_with(
        api,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({})),
        key,
    )
    .await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);

    // A server that starts later finds every write, and compacts them.
    let server = server(&store);
    let (_, found) = call(
        &server.router,
        Method::POST,
        "/indexes/posts/search",
        Some(json!({ "q": "backup" })),
    )
    .await;
    assert_eq!(found["total"], 4);
    server.refresh().await.unwrap();
    let segments = store
        .list_with_delimiter(Some(&object_store::path::Path::from(
            "lexicon/indexes/default/posts/segments",
        )))
        .await
        .unwrap();
    assert!(!segments.objects.is_empty(), "the server didn't compact");
}
