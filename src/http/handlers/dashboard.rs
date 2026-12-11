use laravel::config::Section;
use laravel::config::filesystems::Filesystems;
use laravel::container::Inject;
use laravel::http::Json;
use laravel::view::Html;
use serde_json::{Value, json};

use crate::remote::RemoteEngine;
use crate::{Lexicon, LexiconConfig};

/// `GET /lexicon`: the dashboard, one page that reads [`stats`] every few seconds.
pub async fn show(config: Section<LexiconConfig>) -> Html {
    Html::raw(include_str!("../../../resources/dashboard.html").replace(
        "__LEXICON_STATS_URL__",
        &format!("/{}/api/stats", config.dashboard_path.trim_matches('/')),
    ))
}

/// `GET /lexicon/api/stats`: every index this process loaded or the disk holds, the settings
/// Lexicon runs with, and this process's memory. With `LEXICON_URL` set, the server's indexes and
/// memory instead.
///
/// # Errors
///
/// Fails when the disk or the server can't be read.
pub async fn stats(
    lexicon: Inject<Lexicon>,
    config: Section<LexiconConfig>,
    filesystems: Section<Filesystems>,
) -> laravel::Result<Json<Value>> {
    if let Some(url) = &config.url {
        let (indexes, memory) = RemoteEngine::new(url, config.key.as_deref())
            .stats()
            .await?;
        return Ok(Json(json!({
            "indexes": indexes,
            "config": { "server": url },
            "memory": memory,
        })));
    }

    Ok(Json(json!({
        "indexes": lexicon.stats().await?,
        "config": {
            "disk": config.disk.as_deref().unwrap_or(&filesystems.default),
            "path": config.path,
            "refresh_every_seconds": config.refresh_every.as_secs(),
            "compact_after": config.compact_after,
        },
        "memory": {
            "resident_bytes": lexicon_engine::resident_bytes(),
            "limit_bytes": lexicon_engine::limit_bytes(),
        },
    })))
}
