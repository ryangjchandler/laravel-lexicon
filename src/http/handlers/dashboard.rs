use laravel::config::Section;
use laravel::config::filesystems::Filesystems;
use laravel::container::Inject;
use laravel::http::Json;
use laravel::view::Html;
use serde_json::{Value, json};

use crate::{Lexicon, LexiconConfig};

/// `GET /lexicon`: the dashboard, one page that reads [`stats`] every few seconds.
pub async fn show(config: Section<LexiconConfig>) -> Html {
    Html::raw(include_str!("../../../resources/dashboard.html").replace(
        "__LEXICON_STATS_URL__",
        &format!("/{}/api/stats", config.dashboard_path.trim_matches('/')),
    ))
}

/// `GET /lexicon/api/stats`: every index this process loaded or the disk holds, the settings
/// Lexicon runs with, and this process's memory.
///
/// # Errors
///
/// Fails when the disk can't be read.
pub async fn stats(
    lexicon: Inject<Lexicon>,
    config: Section<LexiconConfig>,
    filesystems: Section<Filesystems>,
) -> laravel::Result<Json<Value>> {
    Ok(Json(json!({
        "indexes": lexicon.stats().await?,
        "config": {
            "disk": config.disk.as_deref().unwrap_or(&filesystems.default),
            "path": config.path,
            "refresh_every_seconds": config.refresh_every.as_secs(),
            "compact_after": config.compact_after,
        },
        "memory": {
            "resident_bytes": resident_bytes(),
            "limit_bytes": limit_bytes(),
        },
    })))
}

/// This process's resident memory, where the system reports it.
fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kibibytes: u64 = line.split_whitespace().nth(1)?.parse().ok()?;

    Some(kibibytes * 1024)
}

/// The container's memory limit, such as a Laravel Cloud instance's, where cgroups set one.
fn limit_bytes() -> Option<u64> {
    [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .iter()
    .find_map(|path| std::fs::read_to_string(path).ok()?.trim().parse().ok())
    // cgroup v1 reports no limit as a huge number...
    .filter(|limit| *limit < 1 << 60)
}
