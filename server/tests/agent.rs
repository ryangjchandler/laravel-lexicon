//! The agent between a client and a running server: what it answers from its cache, and when the
//! server's changes make it ask the server again.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lexicon_server::agent::{self, AgentConfig};
use lexicon_server::{Config, ObjectStorage, Server};
use object_store::memory::InMemory;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

struct Client {
    http: reqwest::Client,
    url: String,
}

impl Client {
    /// The response's status, whether the agent's cache answered, and its body.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> (u16, bool, Value) {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let hit = response
            .headers()
            .get("x-lexicon-cache")
            .is_some_and(|value| value == "hit");
        let body = response.json().await.unwrap_or(Value::Null);
        (status, hit, body)
    }

    async fn search(&self, key: &str, q: &str) -> (u16, bool, Value) {
        self.send(
            reqwest::Method::POST,
            "/indexes/posts/search",
            key,
            Some(json!({ "q": q })),
        )
        .await
    }

    async fn write(&self, key: &str, id: u64, title: &str) {
        let (status, _, body) = self
            .send(
                reqwest::Method::POST,
                "/indexes/posts/documents",
                key,
                Some(json!({ "documents": [{ "key": id, "fields": { "title": title } }] })),
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }

    /// Who answered a search, by the agent's `x-lexicon-cache` header, and the response's body.
    async fn answered(&self, key: &str, q: &str) -> (String, Value) {
        let response = self
            .http
            .post(format!("{}/indexes/posts/search", self.url))
            .bearer_auth(key)
            .json(&json!({ "q": q }))
            .send()
            .await
            .unwrap();
        let from = response
            .headers()
            .get("x-lexicon-cache")
            .map_or("", |value| value.to_str().unwrap())
            .to_owned();
        (from, response.json().await.unwrap())
    }

    /// Search until the agent's copy answers with `total` matches, for at most five seconds,
    /// returning the last answer.
    async fn until_local(&self, key: &str, q: &str, total: u64) -> (String, Value) {
        let started = Instant::now();
        loop {
            let found = self.answered(key, q).await;
            if (found.0 == "local" && found.1["total"] == total)
                || started.elapsed() > Duration::from_secs(5)
            {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Search until `done` holds, for at most two seconds, as a pushed change takes a moment.
    async fn until(
        &self,
        key: &str,
        q: &str,
        done: impl Fn(&(u16, bool, Value)) -> bool,
    ) -> (u16, bool, Value) {
        let started = Instant::now();
        loop {
            let found = self.search(key, q).await;
            if done(&found) || started.elapsed() > Duration::from_secs(2) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn serve(router: axum::Router) -> (String, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await
    });
    (url, stop)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_caches_searches_until_the_server_says_they_changed() {
    let store = Arc::new(InMemory::new());
    let config = |writer| Config {
        key: Some("secret".to_owned()),
        writer,
        ..Config::default()
    };
    let server = Server::new(config(false), ObjectStorage::new(Arc::clone(&store) as _));
    let staging = server.create_key("staging").await.unwrap();
    let (upstream, stop_server) = serve(server.router.clone()).await;
    let (url, _stop_agent) = serve(agent::router(AgentConfig {
        upstream: upstream.clone(),
        cache_bytes: 1 << 20,
        index_bytes: 0,
    }))
    .await;
    let agent = Client {
        http: reqwest::Client::new(),
        url,
    };
    let direct = Client {
        http: reqwest::Client::new(),
        url: upstream,
    };

    let settings = json!({ "fields": [{ "name": "title", "text": true }] });
    let (status, _, _) = agent
        .send(
            reqwest::Method::PUT,
            "/indexes/posts",
            "secret",
            Some(settings),
        )
        .await;
    assert_eq!(status, 201);
    agent.write("secret", 1, "rust backups").await;

    // Once the agent follows the app's changes, a repeated search comes from its cache...
    let (_, hit, found) = agent.until("secret", "rust", |found| found.1).await;
    assert!(hit, "the agent never cached a search");
    assert_eq!(found["keys"], json!([1]));

    // ...until the app writes through the agent, which it reads at once...
    agent.write("secret", 2, "rust queues").await;
    let (_, hit, found) = agent.search("secret", "rust").await;
    assert!(!hit);
    assert_eq!(found["total"], 2);

    // ...or the server takes a write the agent didn't see, which it pushes...
    direct.write("secret", 3, "rust storage").await;
    let (_, _, found) = agent
        .until("secret", "rust", |found| found.2["total"] == 3)
        .await;
    assert_eq!(found["total"], 3, "the agent served a stale result");

    // ...or a refresh reads a writer's write, stored while no request reached the server.
    let writer = Server::new(config(true), ObjectStorage::new(Arc::clone(&store) as _));
    let (writer_url, _stop_writer) = serve(writer.router.clone()).await;
    let writer_client = Client {
        http: reqwest::Client::new(),
        url: writer_url,
    };
    agent.until("secret", "rust", |found| found.1).await;
    writer_client.write("secret", 4, "rust writers").await;
    server.refresh().await.unwrap();
    let (_, _, found) = agent
        .until("secret", "rust", |found| found.2["total"] == 4)
        .await;
    assert_eq!(
        found["total"], 4,
        "the agent served a stale result after a refresh"
    );

    // Another app's key never reads this app's cached results.
    let (status, hit, _) = agent.search(&staging, "rust").await;
    assert_eq!((status, hit), (404, false));

    // Once the server stops, the agent stops caching, so nothing stale outlives it.
    agent.until("secret", "rust", |found| found.1).await;
    server.stopping.cancel();
    stop_server.send(()).unwrap();
    let (status, hit, _) = agent.until("secret", "rust", |found| !found.1).await;
    assert!(
        !hit,
        "the agent answered from its cache with the server gone"
    );
    assert_eq!(status, 502);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_searches_copies_of_hot_indexes_that_are_never_stale() {
    let store = Arc::new(InMemory::new());
    let config = |writer| Config {
        key: Some("secret".to_owned()),
        writer,
        ..Config::default()
    };
    let server = Server::new(config(false), ObjectStorage::new(Arc::clone(&store) as _));
    let staging = server.create_key("staging").await.unwrap();
    let (upstream, _stop_server) = serve(server.router.clone()).await;
    // With no result cache, every answer the agent gives itself comes from its copy.
    let (url, _stop_agent) = serve(agent::router(AgentConfig {
        upstream: upstream.clone(),
        cache_bytes: 0,
        index_bytes: 64 << 20,
    }))
    .await;
    let agent = Client {
        http: reqwest::Client::new(),
        url,
    };
    let direct = Client {
        http: reqwest::Client::new(),
        url: upstream,
    };

    let settings = json!({ "fields": [{ "name": "title", "text": true }] });
    let (status, _, _) = agent
        .send(
            reqwest::Method::PUT,
            "/indexes/posts",
            "secret",
            Some(settings),
        )
        .await;
    assert_eq!(status, 201);
    agent.write("secret", 1, "rust backups").await;
    agent.write("secret", 2, "go backups").await;

    // A searched index is copied, and its copy answers as the server does...
    let (from, found) = agent.until_local("secret", "rust backups", 1).await;
    assert_eq!(from, "local", "the agent never searched a copy");
    let (_, _, expected) = direct.search("secret", "rust backups").await;
    assert_eq!(found, expected);

    // ...and reads the app's write through the agent before answering again...
    agent.write("secret", 3, "rust queues").await;
    let (_, found) = agent.answered("secret", "rust").await;
    assert_eq!(
        found["total"], 2,
        "the agent's copy missed the app's own write"
    );
    let (from, found) = agent.until_local("secret", "rust", 2).await;
    assert_eq!(
        (from.as_str(), &found["total"]),
        ("local", &json!(2)),
        "the copy never caught up with the app's write"
    );

    // ...a write the server took directly...
    direct.write("secret", 4, "rust storage").await;
    let (_, _, found) = agent
        .until("secret", "rust", |found| found.2["total"] == 3)
        .await;
    assert_eq!(found["total"], 3, "the agent served a stale copy");
    let (from, found) = agent.until_local("secret", "rust", 3).await;
    assert_eq!(
        (from.as_str(), &found["total"]),
        ("local", &json!(3)),
        "the copy never caught up with the server"
    );

    // ...a writer's write, which the server's refresh read...
    let writer = Server::new(config(true), ObjectStorage::new(Arc::clone(&store) as _));
    let (writer_url, _stop_writer) = serve(writer.router.clone()).await;
    let writer_client = Client {
        http: reqwest::Client::new(),
        url: writer_url,
    };
    writer_client.write("secret", 5, "rust writers").await;
    server.refresh().await.unwrap();
    let (_, _, found) = agent
        .until("secret", "rust", |found| found.2["total"] == 4)
        .await;
    assert_eq!(
        found["total"], 4,
        "the agent served a stale copy after a refresh"
    );
    let (from, found) = agent.until_local("secret", "rust", 4).await;
    assert_eq!(
        (from.as_str(), &found["total"]),
        ("local", &json!(4)),
        "the copy never read the writer's write"
    );

    // ...and a change to the index's settings, which drops the copy.
    let settings = json!({ "fields": [
        { "name": "title", "filter": true },
        { "name": "body", "text": true },
    ] });
    let (status, _, _) = direct
        .send(
            reqwest::Method::PUT,
            "/indexes/posts",
            "secret",
            Some(settings),
        )
        .await;
    assert_eq!(status, 200);
    let (_, _, expected) = direct.search("secret", "rust").await;
    assert_eq!(expected["total"], 0);
    let (_, _, found) = agent
        .until("secret", "rust", |found| found.2["total"] == 0)
        .await;
    assert_eq!(
        found["total"], 0,
        "the agent searched a copy with old settings"
    );
    let (from, found) = agent.until_local("secret", "rust", 0).await;
    assert_eq!(from, "local", "the agent never copied the index again");
    assert_eq!(found, expected);

    // An app's key reads only its own app's files through the server.
    let file = |key: String, path: &'static str| {
        let direct = &direct;
        async move {
            direct
                .http
                .get(format!("{}/storage/get", direct.url))
                .query(&[("path", path)])
                .bearer_auth(key)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(file("secret".to_owned(), "posts/latest").await, 200);
    assert_eq!(file(staging.clone(), "posts/latest").await, 404);
    assert_eq!(file(staging.clone(), "../default/posts/latest").await, 422);
    assert_eq!(file(staging, "posts/../../default/posts/latest").await, 422);
}
