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
