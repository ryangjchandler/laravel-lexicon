//! Runs the Lexicon server, configured by environment variables. See the README.

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use lexicon_server::{Config, ObjectStorage, Server};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("lexicon-server {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let defaults = Config::default();
    let storage_url = env("LEXICON_STORAGE").unwrap_or_else(|| "file://./storage".to_owned());
    let config = Config {
        path: env("LEXICON_PATH").unwrap_or(defaults.path),
        compact_after: parse("LEXICON_COMPACT_AFTER", defaults.compact_after)?,
        key: env("LEXICON_KEY"),
        writer: match env("LEXICON_MODE").as_deref() {
            None | Some("server") => false,
            Some("writer") => true,
            Some("agent") => return agent().await,
            Some(other) => {
                return Err(
                    format!("`LEXICON_MODE={other}` isn't `server`, `writer`, or `agent`").into(),
                );
            }
        },
    };
    let writer = config.writer;
    let refresh_every = Duration::from_millis(parse("LEXICON_REFRESH_EVERY_MS", 1000)?);
    let listen = env("LEXICON_LISTEN").unwrap_or_else(|| {
        format!(
            "0.0.0.0:{}",
            env("PORT").unwrap_or_else(|| "7700".to_owned())
        )
    });

    let server = Server::new(config, ObjectStorage::from_url(&storage_url)?);

    // `lexicon-server create-key {app}` adds a key to an app, creating it, and prints the key.
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {}
        ["create-key", app] => {
            println!("{}", server.create_key(app).await?);
            return Ok(());
        }
        _ => return Err("usage: lexicon-server [create-key <app> | --version]".into()),
    }
    if env("LEXICON_KEY").is_none() {
        tracing::warn!(
            "LEXICON_KEY isn't set, so anyone who can reach this server can read and change the default app's indexes"
        );
    }

    // Read writes stored straight to the storage, such as by a writer while this server was
    // stopped, and compact the indexes whose logs are due. A writer does neither...
    let stopping = CancellationToken::new();
    let server = Arc::new(server);
    let refresher = Arc::clone(&server);
    let refreshing = stopping.clone();
    if !writer {
        server.tasks.spawn(async move {
            let mut ticks = tokio::time::interval(refresh_every);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    () = refreshing.cancelled() => break,
                    _ = ticks.tick() => {
                        if let Err(error) = refresher.refresh().await {
                            tracing::warn!(%error, "a refresh failed; the next one tries again");
                        }
                    }
                }
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(&listen).await?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), %listen, storage = %storage_url, mode = if writer { "writer" } else { "server" }, "Lexicon is listening");
    axum::serve(listener, server.router.clone())
        .with_graceful_shutdown({
            // ...ending agents' change streams first, which would otherwise hold it open...
            let streams = server.stopping.clone();
            async move {
                shutdown().await;
                streams.cancel();
            }
        })
        .await?;

    // ...and on the way out, let the refresh and compactions in progress finish. Every write a
    // client saw succeed is already in the storage.
    stopping.cancel();
    server.tasks.close();
    server.tasks.wait().await;

    Ok(())
}

/// Run as an agent beside an application, forwarding to the server `LEXICON_UPSTREAM` names.
async fn agent() -> Result<(), Box<dyn std::error::Error>> {
    let upstream = env("LEXICON_UPSTREAM").ok_or(
        "an agent needs LEXICON_UPSTREAM, the server's URL, such as http://search.internal:7700",
    )?;
    if !upstream.starts_with("http://") {
        return Err("LEXICON_UPSTREAM must be an http:// URL on the private network".into());
    }
    let cache_bytes = parse("LEXICON_AGENT_CACHE_MB", 32_usize)? << 20;
    let index_bytes = parse("LEXICON_AGENT_INDEX_MB", 128_usize)? << 20;
    // An agent serves the application beside it, so it listens only on this machine...
    let listen = env("LEXICON_LISTEN").unwrap_or_else(|| {
        format!(
            "127.0.0.1:{}",
            env("PORT").unwrap_or_else(|| "7700".to_owned())
        )
    });
    let router = lexicon_server::agent::router(lexicon_server::agent::AgentConfig {
        upstream: upstream.clone(),
        cache_bytes,
        index_bytes,
    });
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), %listen, %upstream, cache_mb = cache_bytes >> 20, index_mb = index_bytes >> 20, mode = "agent", "Lexicon is listening");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown())
        .await?;

    Ok(())
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn parse<T: FromStr>(name: &str, default: T) -> Result<T, String> {
    env(name).map_or(Ok(default), |value| {
        value
            .trim()
            .parse()
            .map_err(|_| format!("`{name}={value}` isn't a valid number"))
    })
}

async fn shutdown() {
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = terminate => {}
    }
    tracing::info!("stopping: finishing requests, the refresh, and compactions in progress");
}
