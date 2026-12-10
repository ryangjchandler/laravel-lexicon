use std::path::PathBuf;

use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::foundation::ApplicationBuilder;
use laravel::model::{create, model, update};
use laravel::search::{self, Searchable};
use laravel::testing::prelude::*;
use laravel_lexicon::LexiconServiceProvider;

laravel::db::migrations!(fn migrations = "tests/migrations");

#[model(searchable)]
pub struct Post {
    pub id: i64,
    #[search(weight = 3)]
    pub title: String,
    #[search]
    pub body: String,
    #[search(text, filterable)]
    pub category: String,
    #[search(filterable, sortable)]
    pub views: i64,
    #[search(filterable)]
    pub published: bool,
}

impl Searchable for Post {}

/// A directory for one test's indexes, removed when the test ends.
struct Storage(PathBuf);

impl Storage {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("lexicon-{}", ulid::Ulid::new())))
    }

    /// Files under `path` in the directory.
    fn files(&self, path: &str) -> Vec<String> {
        std::fs::read_dir(self.0.join(path))
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An application that searches with Lexicon, keeping its indexes in `storage`. Two applications
/// with the same storage act as two processes of one deploy.
fn configure(storage: &Storage) -> ApplicationBuilder {
    let root = storage.0.clone();
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", "sqlite::memory:"),
            ("SEARCH_ENGINE", "lexicon"),
            ("CACHE_STORE", "memory"),
            ("LEXICON_DISK", "lexicon"),
        ])
        .with_config(move |config, _| {
            config
                .section_mut::<Filesystems>()
                .add_disk("lexicon", LocalDisk::new(root));
        })
        .with_providers(|providers| {
            providers.add(LexiconServiceProvider);
        })
        .with_migrations(migrations())
        .refresh_database()
}

async fn post(title: &str, body: &str, category: &str, views: i64) -> laravel::Result<Post> {
    create!(Post {
        title,
        body,
        category,
        views,
        published: true,
    })
    .await
}

#[laravel::test]
async fn searches_match_every_word_and_treat_the_last_as_a_prefix() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        let carbonara = post(
            "Carbonara at home",
            "Eggs, cheese, and guanciale.",
            "pasta",
            10,
        )
        .await?;
        let ramen = post("Weeknight ramen", "A quick broth at home.", "soup", 5).await?;
        let scones = post("Cheddar scones", "Bake until golden.", "bread", 1).await?;

        assert_eq!(Post::search("carbonara").keys().await?, [carbonara.id]);
        assert_eq!(Post::search("CARBON").keys().await?, [carbonara.id]);
        assert_eq!(Post::search("quick bro").keys().await?, [ramen.id]);
        // Every word must match, so "home" alone finds both, and "home ramen" one...
        assert_eq!(Post::search("ramen home").keys().await?, [ramen.id]);
        assert!(Post::search("carbonara ramen").keys().await?.is_empty());
        // Only the last word is a prefix...
        assert!(Post::search("carb home").keys().await?.is_empty());
        // A prefix finds every word it starts, here "cheese" and "cheddar"...
        let mut found = Post::search("ch").keys().await?;
        found.sort_unstable();
        assert_eq!(found, [carbonara.id, scones.id]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn queued_syncs_index_through_jobs() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage)
        .with_envs([("SEARCH_QUEUE", "true"), ("QUEUE_CONNECTION", "sync")])
        .create();
    app.scope(async || {
        let lasagne = post("Lasagne", "Layers.", "pasta", 1).await?;
        assert_eq!(Post::search("lasagne").keys().await?, [lasagne.id]);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn heavier_fields_rank_first() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        // A match in a short field scores higher than one in a long field, and the newer key
        // comes first between equal scores, so only the title's weight puts it first...
        let in_title = post(
            "A long and slow guide to seasoning a rust resistant carbon steel pan",
            "Notes.",
            "kitchen",
            1,
        )
        .await?;
        let in_body = post("Pans", "Rust.", "kitchen", 1).await?;

        assert_eq!(
            Post::search("rust").keys().await?,
            [in_title.id, in_body.id]
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn updates_and_deletes_reach_the_index() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        let mut first = post("Sourdough starter", "Flour and water.", "bread", 1).await?;
        let second = post("Sourdough loaf", "Bake it hot.", "bread", 1).await?;

        update!(first { title: "Focaccia" }).await?;
        assert_eq!(Post::search("sourdough").keys().await?, [second.id]);
        assert_eq!(Post::search("focaccia").keys().await?, [first.id]);

        second.delete().await?;
        assert!(Post::search("sourdough").keys().await?.is_empty());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn searches_filter_and_order_with_terms() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        let popular = post("Pasta night", "", "pasta", 300).await?;
        let quiet = post("Pasta for one", "", "pasta", 20).await?;
        let soup = post("Pasta soup", "", "soup", 900).await?;
        let draft = create!(Post {
            title: "Pasta draft",
            body: "",
            category: "pasta",
            views: 5000,
            published: false,
        })
        .await?;

        // Turbopuffer refuses an order with terms; Lexicon orders the matches...
        assert_eq!(
            Post::search("pasta")
                .order_by(Post::views.desc())
                .keys()
                .await?,
            [draft.id, soup.id, popular.id, quiet.id]
        );
        assert_eq!(
            Post::search("pasta")
                .filter(Post::published.eq(true))
                .filter(Post::category.eq("pasta"))
                .order_by(Post::views.asc())
                .keys()
                .await?,
            [quiet.id, popular.id]
        );
        assert_eq!(
            Post::search("pasta")
                .filter(Post::views.ge(300))
                .filter(Post::category.is_in(["soup", "pasta"]))
                .filter(Post::id.ne(draft.id))
                .order_by(Post::views.desc())
                .keys()
                .await?,
            [soup.id, popular.id]
        );
        // Blank terms match every document...
        assert_eq!(
            Post::search("")
                .order_by(Post::views.asc())
                .keys()
                .await?
                .len(),
            4
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn pages_count_every_match() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        let mut ids = Vec::new();
        for views in 0..5 {
            ids.push(post(&format!("Tip {views}"), "", "tips", views).await?.id);
        }

        let page = Post::search("tip")
            .order_by(Post::views.asc())
            .limit(2)
            .keys()
            .await?;
        assert_eq!(page, ids[..2]);
        let found = Post::search("tip").paginate(2).await?;
        assert_eq!(found.total(), 5);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn another_process_loads_the_index_from_storage() -> laravel::Result<()> {
    let storage = Storage::new();
    let writer = configure(&storage).create();
    let reader = configure(&storage).create();

    // The reader loads the index before the writer writes...
    let empty = reader
        .scope(async || Post::search("gnocchi").keys().await)
        .await?;
    assert!(empty.is_empty());
    let gnocchi = writer
        .scope(async || post("Gnocchi", "Potato dumplings.", "pasta", 1).await)
        .await?;

    // ...and sees the write once it refreshes, as each server does every `LEXICON_REFRESH_EVERY`...
    let before = reader
        .scope(async || Post::search("gnocchi").keys().await)
        .await?;
    assert!(before.is_empty());
    reader.tick("lexicon-refresh").await?;
    let after = reader
        .scope(async || Post::search("gnocchi").keys().await)
        .await?;
    assert_eq!(after, [gnocchi.id]);

    // A process that starts later loads everything on its first search...
    let late = configure(&storage).create();
    let found = late
        .scope(async || Post::search("dumpling").keys().await)
        .await?;
    assert_eq!(found, [gnocchi.id]);

    Ok(())
}

#[laravel::test]
async fn compaction_replaces_the_log_with_a_snapshot() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "3")
        .create();
    let kept = app
        .scope(async || {
            let kept = post("Risotto", "Stir often.", "rice", 1).await?;
            let removed = post("Paella", "Do not stir.", "rice", 1).await?;
            removed.delete().await?;
            Ok::<_, laravel::Error>(kept)
        })
        .await?;
    assert_eq!(storage.files("lexicon/posts/log").len(), 3);

    app.tick("lexicon-refresh").await?;
    assert!(storage.files("lexicon/posts/log").is_empty());
    assert_eq!(storage.files("lexicon/posts/snapshots").len(), 1);

    let fresh = configure(&storage).create();
    let (risotto, paella) = fresh
        .scope(async || {
            Ok::<_, laravel::Error>((
                Post::search("risotto").keys().await?,
                Post::search("paella").keys().await?,
            ))
        })
        .await?;
    assert_eq!(risotto, [kept.id]);
    assert!(paella.is_empty());

    Ok(())
}

#[laravel::test]
async fn flushing_and_deleting_the_index() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || post("Tiramisu", "Coffee and mascarpone.", "dessert", 1).await)
        .await?;

    app.command("search:flush Post").await.assert_successful();
    let flushed = app
        .scope(async || Post::search("tiramisu").keys().await)
        .await?;
    assert!(flushed.is_empty());

    app.command("search:import Post").await.assert_successful();
    let imported = app
        .scope(async || Post::search("tiramisu").keys().await)
        .await?;
    assert_eq!(imported.len(), 1);

    app.command("search:delete-index Post")
        .await
        .assert_successful();
    assert!(storage.files("lexicon").is_empty());
    let deleted = app
        .scope(async || Post::search("tiramisu").keys().await)
        .await?;
    assert!(deleted.is_empty());

    Ok(())
}

#[laravel::test]
async fn bulk_syncs_index_many_rows_at_once() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        search::without_syncing(async || {
            for number in 0..20 {
                post(&format!("Bulk {number}"), "", "bulk", number).await?;
            }
            Ok(())
        })
        .await?;
        assert!(Post::search("bulk").keys().await?.is_empty());

        search::sync(Post::query()).await?;
        assert_eq!(Post::search("bulk").keys().await?.len(), 20);

        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert_eq!(storage.files("lexicon/posts/log").len(), 1);

    Ok(())
}
