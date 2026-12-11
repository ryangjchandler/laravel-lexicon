use std::time::Instant;

use laravel::console::{Console, command};
use laravel::db::{self, values};
use laravel::search;

use crate::documents::rows;
use crate::models::Document;

/// Fill the `documents` table with generated rows, then sync them to the search engine, timing
/// both.
#[command("bench:seed")]
pub async fn seed(
    /// How many documents to generate.
    #[arg(long, default_value_t = 100_000)]
    rows: i64,
    /// Insert the rows without syncing them, to time `search:import` on its own.
    #[arg(long)]
    no_sync: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let started = Instant::now();
    db::table("documents").truncate().await?;
    let all: Vec<_> = self::rows(rows).collect();
    for chunk in all.chunks(1_000) {
        let values: Vec<_> = chunk
            .iter()
            .map(|row| {
                values! {
                    id: row.id,
                    title: row.title.as_str(),
                    body: row.body.as_str(),
                    category: row.category,
                    views: row.views,
                    published: row.published,
                }
            })
            .collect();
        db::table("documents").insert(values).await?;
    }
    console.info(format!(
        "Inserted {rows} rows in {:.1?}.",
        started.elapsed()
    ));
    if no_sync {
        return Ok(());
    }

    // With `SEARCH_QUEUE=true` this only queues the jobs; the workers' logs time the rest...
    let started = Instant::now();
    search::sync(Document::query()).await?;
    console.success(format!(
        "Synced {rows} rows to the search engine in {:.1?}.",
        started.elapsed()
    ));

    Ok(())
}
