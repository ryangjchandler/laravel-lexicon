use std::path::PathBuf;

use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::db::Vector;
use laravel::foundation::ApplicationBuilder;
use laravel::http::Request;
use laravel::model::{create, model, update};
use laravel::search::{self, Searchable};
use laravel::testing::prelude::*;
use laravel_lexicon::{Dashboard, DashboardGate, Lexicon, LexiconConfig, LexiconServiceProvider};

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

/// `Post` as an older deploy marked it: only the title, as text. A deploy of `Post` with
/// `SEARCH_PREFIX=old_` reads the same index.
#[model(table = "posts", searchable(index = "old_posts"))]
pub struct OldPost {
    pub id: i64,
    #[search]
    pub title: String,
    pub body: String,
    pub category: String,
    pub views: i64,
    pub published: bool,
}

impl Searchable for OldPost {}

/// A bookmark with its tags in one comma-separated column.
#[model(searchable)]
pub struct Bookmark {
    pub id: i64,
    #[search]
    pub title: String,
    #[search]
    pub tags: String,
    #[search(filterable)]
    pub owner: String,
}

impl Searchable for Bookmark {}

/// A recipe, embedded from its body by [`meaning`].
#[model(searchable(embedding(dimensions = 70)))]
pub struct Recipe {
    pub id: i64,
    #[search]
    pub title: String,
    #[search]
    pub body: String,
    #[search(filterable)]
    pub published: bool,
}

impl Searchable for Recipe {
    fn embedding_input(&self) -> Option<String> {
        Some(self.body.clone())
    }
}

/// `Recipe` as an older deploy marked it: the same embeddings, but nothing filterable. A deploy of
/// `Recipe` with `SEARCH_PREFIX=old_` reads the same index.
#[model(
    table = "recipes",
    searchable(index = "old_recipes", embedding(dimensions = 70))
)]
pub struct OldRecipe {
    pub id: i64,
    #[search]
    pub title: String,
    #[search]
    pub body: String,
    pub published: bool,
}

impl Searchable for OldRecipe {
    fn embedding_input(&self) -> Option<String> {
        Some(self.body.clone())
    }
}

/// A stand-in for an embedding model: each word about pasta, soup, or dessert adds to that
/// meaning's dimension, and every text has a little of the last one, so none is all zeros. The
/// dimensions span two 64-bit words of sign bits.
fn meaning(text: &str) -> Vector {
    let mut vector = vec![0.0_f32; 70];
    vector[69] = 0.1;
    for word in text.split(|character: char| !character.is_alphanumeric()) {
        let dimension = match word.to_lowercase().as_str() {
            "carbonara" | "spaghetti" | "guanciale" | "lasagne" => 0,
            "ramen" | "pho" | "broth" | "stock" | "soup" => 1,
            "tiramisu" | "mascarpone" | "cake" => 2,
            _ => continue,
        };
        vector[dimension] += 1.0;
    }
    Vector::from(vector)
}

async fn recipe(title: &str, body: &str, published: bool) -> laravel::Result<i64> {
    Ok(create!(Recipe {
        title,
        body,
        published,
    })
    .await?
    .id)
}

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
        .with_services(|app| {
            app.search().embed_with(|texts: Vec<String>| async move {
                Ok(texts.iter().map(|text| meaning(text)).collect())
            });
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
async fn searches_tolerate_typos_by_word_length() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "1")
        .create();
    let [carbonara, ramen, house, horse, clock] = app
        .scope(async || {
            Ok::<_, laravel::Error>([
                post("Carbonara", "Guanciale.", "pasta", 1).await?.id,
                post("Weeknight ramen", "Broth.", "soup", 1).await?.id,
                post("House salad", "Leaves.", "salad", 1).await?.id,
                post("Horse gram", "Lentils.", "beans", 1).await?.id,
                post("Kitchen clock", "Clinical.", "tools", 1).await?.id,
            ])
        })
        .await?;

    // The same searches, on new writes and once compaction stores them as a segment...
    for compacted in [false, true] {
        if compacted {
            app.tick("lexicon-refresh").await?;
            assert!(!storage.files("lexicon/posts/segments").is_empty());
        }
        app.scope(async || {
            // Two typos in a word of nine letters or more, one in five to eight, none below...
            assert_eq!(Post::search("crabonera").keys().await?, [carbonara]);
            assert!(Post::search("crabonerra").keys().await?.is_empty());
            assert_eq!(Post::search("raemn").keys().await?, [ramen]);
            assert!(Post::search("rmen").keys().await?.is_empty());
            // ...but never in the first letter...
            assert!(Post::search("famen").keys().await?.is_empty());
            // ...and the last word, a prefix, may hold them too...
            assert_eq!(Post::search("weekngh").keys().await?, [ramen]);
            // ...while a word spelled as searched ranks first.
            assert_eq!(Post::search("house").keys().await?, [house, horse]);
            assert_eq!(Post::search("horse").keys().await?, [horse, house]);
            // A word too far from the search, "clinical", skips only the words that share its
            // start, not "clock"...
            assert_eq!(Post::search("celock").keys().await?, [clock]);
            Ok::<_, laravel::Error>(())
        })
        .await?;
    }

    Ok(())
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
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "4")
        .create();
    let ids = app
        .scope(async || {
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
            Ok::<_, laravel::Error>([popular.id, quiet.id, soup.id, draft.id])
        })
        .await?;

    // The same searches from the memtable, then from a segment's typed columns...
    app.scope(async || assert_filters_and_orders(ids).await)
        .await?;
    app.tick("lexicon-refresh").await?;
    assert_eq!(manifest(&storage)["segments"].as_array().unwrap().len(), 1);
    configure(&storage)
        .create()
        .scope(async || assert_filters_and_orders(ids).await)
        .await
}

async fn assert_filters_and_orders([popular, quiet, soup, draft]: [i64; 4]) -> laravel::Result<()> {
    // Turbopuffer refuses an order with terms; Lexicon orders the matches...
    assert_eq!(
        Post::search("pasta")
            .order_by(Post::views.desc())
            .keys()
            .await?,
        [draft, soup, popular, quiet]
    );
    assert_eq!(
        Post::search("pasta")
            .filter(Post::published.eq(true))
            .filter(Post::category.eq("pasta"))
            .order_by(Post::views.asc())
            .keys()
            .await?,
        [quiet, popular]
    );
    assert_eq!(
        Post::search("pasta")
            .filter(Post::views.ge(300))
            .filter(Post::category.is_in(["soup", "pasta"]))
            .filter(Post::id.ne(draft))
            .order_by(Post::views.desc())
            .keys()
            .await?,
        [soup, popular]
    );
    assert_eq!(
        Post::search("pasta")
            .filter(Post::category.ne("pasta"))
            .filter(Post::published.ne(false))
            .keys()
            .await?,
        [soup]
    );
    // Blank terms match every document...
    assert_eq!(
        Post::search("").order_by(Post::views.asc()).keys().await?,
        [quiet, popular, soup, draft]
    );

    Ok(())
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

/// The keys that `terms` finds in a process that loads the index from `storage` now.
async fn fresh_search(storage: &Storage, terms: &str) -> laravel::Result<Vec<i64>> {
    let app = configure(storage).create();
    let mut keys = app.scope(async || Post::search(terms).keys().await).await?;
    keys.sort_unstable();
    Ok(keys)
}

/// The newest manifest of the `posts` index.
fn manifest(storage: &Storage) -> serde_json::Value {
    manifest_of(storage, "posts")
}

/// The newest manifest of the index `name`.
fn manifest_of(storage: &Storage, name: &str) -> serde_json::Value {
    let dir = format!("lexicon/{name}/manifest");
    let newest = storage
        .files(&dir)
        .into_iter()
        .max()
        .expect("the index has a manifest");
    let bytes = std::fs::read(storage.0.join(&dir).join(newest)).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[laravel::test]
async fn searches_match_quoted_words_as_phrases() -> laravel::Result<()> {
    let storage = Storage::new();
    // Two posts compact into a segment and the third stays in memory, so phrases read both...
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "2")
        .create();
    let (recovery, pointers) = app
        .scope(async || {
            let recovery = post("Point in time recovery", "Restore.", "ops", 1).await?;
            let pointers = post("Time to point at recovery", "In a pinch.", "ops", 1).await?;
            Ok::<_, laravel::Error>((recovery.id, pointers.id))
        })
        .await?;
    app.tick("lexicon-refresh").await?;
    assert_eq!(manifest(&storage)["segments"].as_array().unwrap().len(), 1);
    app.scope(async || {
        let carbonara = post(
            "Carbonara",
            "Point in time, carbonara cooks fast.",
            "pasta",
            1,
        )
        .await?
        .id;
        let search = async |terms: &str| {
            let mut keys: Vec<i64> = Post::search(terms).keys().await?;
            keys.sort_unstable();
            Ok::<_, laravel::Error>(keys)
        };

        // Unquoted, the words may come in any order and field...
        assert_eq!(search("point time").await?, [recovery, pointers, carbonara]);
        // ...but a phrase's words must follow each other in one field, in order...
        assert_eq!(search("\"point in time\"").await?, [recovery, carbonara]);
        assert_eq!(search("\"point in time\" recovery").await?, [recovery]);
        assert!(search("\"time in point\"").await?.is_empty());
        assert!(search("\"recovery restore\"").await?.is_empty());
        // ...spelled as written, without typos or a prefix.
        assert_eq!(search("\"carbonara\"").await?, [carbonara]);
        assert!(search("\"crabonara\"").await?.is_empty());
        assert!(search("\"carbon\"").await?.is_empty());
        assert_eq!(search("\"point in tim").await?, Vec::<i64>::new());
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn searches_filter_by_fields_typed_in_the_terms() -> laravel::Result<()> {
    let storage = Storage::new();
    // Three bookmarks compact into a segment and the fourth stays in memory, so the filters read
    // both...
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "3")
        .create();
    let ids = app
        .scope(async || {
            let bookmark = async |title: &str, tags: &str, owner: &str| {
                Ok::<_, laravel::Error>(create!(Bookmark { title, tags, owner }).await?.id)
            };
            let nightly = bookmark("Nightly backups", "database,postgres", "Ryan").await?;
            let offsite = bookmark("Offsite backups", "storage,s3", "Ryan").await?;
            let restore = bookmark("Database backups at 10:30", "ops", "Taylor").await?;
            let tuning = bookmark("Query tuning", "database,performance", "Taylor").await?;
            Ok::<_, laravel::Error>((nightly, offsite, restore, tuning))
        })
        .await?;
    app.tick("lexicon-refresh").await?;
    assert_eq!(
        manifest_of(&storage, "bookmarks")["segments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (nightly, offsite, restore, tuning) = ids;
    app.scope(async || {
        let search = async |terms: &str| {
            let mut keys: Vec<i64> = Bookmark::search(terms).keys().await?;
            keys.sort_unstable();
            Ok::<_, laravel::Error>(keys)
        };

        // The field filter keeps bookmarks tagged "database", not those that only mention it...
        assert_eq!(search("backups tags:database").await?, [nightly]);
        assert_eq!(search("tags:database backups").await?, [nightly]);
        assert_eq!(search("tags:database").await?, [nightly, tuning]);
        // ...with a prefix and typos, unless the value is quoted...
        assert_eq!(search("backups tags:datab").await?, [nightly]);
        assert!(search("backups tags:\"datab\"").await?.is_empty());
        assert_eq!(search("backups tags:databse").await?, [nightly]);
        assert!(search("backups tags:\"databse\"").await?.is_empty());
        assert_eq!(search("tags:\"database\" backups").await?, [nightly]);
        // A quoted value of several words is a phrase in that field...
        assert_eq!(search("tags:\"database postgres\"").await?, [nightly]);
        assert!(search("tags:\"postgres database\"").await?.is_empty());
        // ...every filter must pass, and a filterable field compares its whole value...
        assert_eq!(search("tags:database owner:taylor").await?, [tuning]);
        assert_eq!(search("backups owner:\"ryan\"").await?, [nightly, offsite]);
        assert!(search("owner:ry").await?.is_empty());
        // ...while a name that isn't a field stays a search word.
        assert_eq!(search("10:30").await?, [restore]);
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn searches_count_facets_across_every_match() -> laravel::Result<()> {
    let storage = Storage::new();
    // Three bookmarks compact into a segment and the fourth stays in memory, so the counts read
    // both...
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "3")
        .create();
    let (mut offsite, restore) = app
        .scope(async || {
            create!(Bookmark {
                title: "Nightly backups",
                tags: "database,postgres",
                owner: "Ryan",
            })
            .await?;
            let offsite = create!(Bookmark {
                title: "Offsite backups",
                tags: "storage,s3",
                owner: "Ryan",
            })
            .await?;
            let restore = create!(Bookmark {
                title: "Restoring backups",
                tags: "ops",
                owner: "Taylor",
            })
            .await?;
            create!(Bookmark {
                title: "Query tuning",
                tags: "database,performance",
                owner: "Taylor",
            })
            .await?;
            Ok::<_, laravel::Error>((offsite, restore))
        })
        .await?;
    app.tick("lexicon-refresh").await?;
    app.scope(async || {
        let facets = async |terms: &str, options: serde_json::Value| {
            let raw = Bookmark::search(terms).options(options).raw().await?;
            Ok::<_, laravel::Error>(raw["facets"].clone())
        };
        let counts = |pairs: &[(&str, u64)]| {
            serde_json::Value::from(
                pairs
                    .iter()
                    .map(|(value, count)| serde_json::json!({ "value": value, "count": count }))
                    .collect::<Vec<_>>(),
            )
        };

        // A text field counts its words, and a filterable field its whole values, among every
        // match, the most common first...
        let all = facets("", serde_json::json!({ "facets": ["tags", "owner"] })).await?;
        assert_eq!(
            all["tags"],
            counts(&[
                ("database", 2),
                ("ops", 1),
                ("performance", 1),
                ("postgres", 1),
                ("s3", 1),
                ("storage", 1),
            ])
        );
        assert_eq!(all["owner"], counts(&[("Ryan", 2), ("Taylor", 2)]));
        // ...up to `facet_limit`, and only of the documents that match the terms and filters.
        let limited = serde_json::json!({ "facets": ["tags"], "facet_limit": 2 });
        assert_eq!(
            facets("", limited).await?["tags"],
            counts(&[("database", 2), ("ops", 1)])
        );
        let owners = serde_json::json!({ "facets": ["owner"] });
        assert_eq!(
            facets("backups", owners.clone()).await?["owner"],
            counts(&[("Ryan", 2), ("Taylor", 1)])
        );
        assert_eq!(
            facets("tags:database", owners).await?["owner"],
            counts(&[("Ryan", 1), ("Taylor", 1)])
        );

        // An edit counts only the newest copy of a document, and a deleted one counts no more...
        update!(offsite {
            tags: "database,s3"
        })
        .await?;
        restore.delete().await?;
        assert_eq!(
            facets("backups", serde_json::json!({ "facets": ["tags"] })).await?["tags"],
            counts(&[("database", 2), ("postgres", 1), ("s3", 1)])
        );

        // ...and a field that isn't marked, or an option Lexicon doesn't know, fails the search.
        let error = Bookmark::search("backups")
            .options(serde_json::json!({ "facets": ["id"] }))
            .raw()
            .await
            .unwrap_err();
        assert!(error.to_string().contains("can't count `id`"), "{error}");
        let error = Bookmark::search("backups")
            .options(serde_json::json!({ "matchingStrategy": "all" }))
            .raw()
            .await
            .unwrap_err();
        assert!(error.to_string().contains("`matchingStrategy`"), "{error}");
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn compaction_writes_segments_that_another_process_loads() -> laravel::Result<()> {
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
    assert_eq!(manifest(&storage)["segments"].as_array().unwrap().len(), 1);
    assert_eq!(storage.files("lexicon/posts/segments").len(), 2);
    assert_eq!(fresh_search(&storage, "risotto").await?, [kept.id]);
    assert!(fresh_search(&storage, "paella").await?.is_empty());

    // The next compaction deletes the logs that the first segment holds...
    let more = app
        .scope(async || {
            let mut ids = Vec::new();
            for title in ["Orzo", "Farro", "Barley"] {
                ids.push(post(title, "Grains.", "grain", 1).await?.id);
            }
            Ok::<_, laravel::Error>(ids)
        })
        .await?;
    app.tick("lexicon-refresh").await?;
    assert_eq!(storage.files("lexicon/posts/log").len(), 3);
    assert_eq!(manifest(&storage)["segments"].as_array().unwrap().len(), 2);
    assert_eq!(fresh_search(&storage, "grains").await?, more);
    assert_eq!(fresh_search(&storage, "risotto").await?, [kept.id]);

    // A flush after compaction removes what the segments hold...
    app.command("search:flush Post").await.assert_successful();
    assert!(fresh_search(&storage, "grains").await?.is_empty());
    assert!(fresh_search(&storage, "risotto").await?.is_empty());

    Ok(())
}

#[laravel::test]
async fn a_large_write_compacts_before_the_log_fills() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    let body = "broth ".repeat(800_000);
    app.scope(async || post("Pho", &body, "soup", 1).await)
        .await?;

    // One log file is far from `LEXICON_COMPACT_AFTER`, but it holds 4 MiB...
    app.tick("lexicon-refresh").await?;
    assert_eq!(manifest(&storage)["segments"].as_array().unwrap().len(), 1);

    Ok(())
}

#[laravel::test]
async fn compaction_merges_segments_once_there_are_ten() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "1")
        .create();
    let mut ids = Vec::new();
    let mut first = None;
    for round in 0..12 {
        let created = app
            .scope(async || post(&format!("Stew {round}"), "Slow.", "pot", round).await)
            .await?;
        ids.push(created.id);
        first.get_or_insert(created);
        app.tick("lexicon-refresh").await?;
    }
    // Ten segments merge into one at the tenth compaction, and two more follow...
    assert_eq!(manifest(&storage)["segments"].as_array().unwrap().len(), 3);
    assert_eq!(fresh_search(&storage, "stew").await?, ids);

    // A merged segment keeps a newer write over an older one...
    let first = first.unwrap();
    app.scope(async || {
        let mut first = first;
        update!(first { title: "Braise" }).await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.tick("lexicon-refresh").await?;
    assert_eq!(fresh_search(&storage, "stew").await?, ids[1..]);
    assert_eq!(fresh_search(&storage, "braise").await?, ids[..1]);

    Ok(())
}

#[laravel::test]
async fn a_deploy_with_new_marks_reads_segments_written_under_old_ones() -> laravel::Result<()> {
    let storage = Storage::new();
    let old = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "1")
        .create();
    let carbonara = old
        .scope(async || {
            create!(OldPost {
                id: 1000,
                title: "Carbonara",
                body: "Guanciale.",
                category: "pasta",
                views: 1,
                published: true,
            })
            .await
        })
        .await?;
    old.tick("lexicon-refresh").await?;
    assert_eq!(storage.files("lexicon/old_posts/segments").len(), 2);

    // The new deploy marks more fields, so it builds the segment again from its documents...
    let new = configure(&storage)
        .with_env("SEARCH_PREFIX", "old_")
        .create();
    new.scope(async || {
        assert_eq!(Post::search("carbonara").keys().await?, [carbonara.id]);
        // The old deploy never stored the body, until `search:import` writes it...
        assert!(Post::search("guanciale").keys().await?.is_empty());

        let ramen = post("Ramen", "Tonkotsu broth.", "soup", 9).await?;
        assert_eq!(Post::search("tonkotsu").keys().await?, [ramen.id]);
        assert_eq!(
            Post::search("").order_by(Post::views.desc()).keys().await?,
            [ramen.id, carbonara.id]
        );
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn compactors_without_a_shared_lock_lose_no_writes() -> laravel::Result<()> {
    let storage = Storage::new();
    // Each application has its own memory cache, so their compaction locks don't meet...
    let first = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "2")
        .create();
    let second = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "2")
        .create();
    let mut ids = Vec::new();
    for round in 0..3 {
        for app in [&first, &second] {
            for number in 0..2 {
                // Each application has its own database, so their keys come from one counter...
                let id = 1000 + ids.len() as i64;
                let title = format!("Soup {round} {number}");
                app.scope(async || {
                    create!(Post {
                        id,
                        title: title.as_str(),
                        body: "",
                        category: "soup",
                        views: 1,
                        published: true,
                    })
                    .await
                })
                .await?;
                ids.push(id);
            }
        }
        let (left, right) = tokio::join!(
            first.tick("lexicon-refresh"),
            second.tick("lexicon-refresh")
        );
        left?;
        right?;
    }
    ids.sort_unstable();

    assert_eq!(fresh_search(&storage, "soup").await?, ids);

    Ok(())
}

#[laravel::test]
async fn a_process_keeps_its_writes_when_another_compacts() -> laravel::Result<()> {
    let storage = Storage::new();
    let server = configure(&storage).create();
    let worker = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "1")
        .create();
    let soup = |id: i64| async move {
        create!(Post {
            id,
            title: "Soup",
            body: "",
            category: "soup",
            views: 1,
            published: true,
        })
        .await
        .map(|_| ())
    };
    server.scope(async || soup(1).await).await?;
    worker.scope(async || soup(2).await).await?;
    worker.tick("lexicon-refresh").await?;
    // The worker's segment holds both writes, but not this one...
    server.scope(async || soup(3).await).await?;

    server.tick("lexicon-refresh").await?;
    let mut keys = server
        .scope(async || Post::search("soup").keys().await)
        .await?;
    keys.sort_unstable();
    assert_eq!(keys, [1, 2, 3]);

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

#[laravel::test]
async fn without_a_disk_lexicon_uses_the_default_disk() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage)
        .with_config(|config, _| {
            config.section_mut::<Filesystems>().default = "lexicon".into();
            config.section_mut::<LexiconConfig>().disk = None;
        })
        .create();
    let tart = app
        .scope(async || post("Tart", "Lemon.", "dessert", 1).await)
        .await?;

    assert_eq!(storage.files("lexicon/posts/log").len(), 1);
    assert_eq!(fresh_search(&storage, "tart").await?, [tart.id]);

    Ok(())
}

/// Boot an application in production that searches with Lexicon on a local disk, with `envs`.
async fn boot_in_production(storage: &Storage, envs: &[(&str, &str)]) -> laravel::Result<()> {
    let root = storage.0.clone();
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "production"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SEARCH_ENGINE", "lexicon"),
            ("LEXICON_DISK", "lexicon"),
        ])
        .with_envs(envs.iter().copied())
        .with_config(move |config, _| {
            config
                .section_mut::<Filesystems>()
                .add_disk("lexicon", LocalDisk::new(root));
        })
        .with_providers(|providers| {
            providers.add(LexiconServiceProvider);
        })
        .create()
        .boot()
        .await
}

#[laravel::test]
async fn production_refuses_a_local_disk_unless_allowed() -> laravel::Result<()> {
    let storage = Storage::new();
    let refused = boot_in_production(&storage, &[]).await.unwrap_err();
    assert!(
        refused.to_string().contains("LEXICON_ALLOW_LOCAL_DISK"),
        "{refused}"
    );

    boot_in_production(&storage, &[("LEXICON_ALLOW_LOCAL_DISK", "true")]).await?;
    // An application that installs Lexicon but searches with another engine boots...
    boot_in_production(&storage, &[("SEARCH_ENGINE", "database")]).await
}

#[laravel::test]
async fn semantic_searches_rank_by_meaning() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "4")
        .create();
    let ids = app
        .scope(async || {
            Ok::<_, laravel::Error>([
                recipe("Carbonara", "Guanciale and pecorino.", true).await?,
                recipe("Ramen", "Pork broth.", true).await?,
                recipe("Tiramisu", "Mascarpone.", true).await?,
                recipe("Al forno", "Lasagne sheets.", false).await?,
            ])
        })
        .await?;

    // The same searches from the memtable, then from a segment's vectors...
    app.scope(async || assert_ranks_by_meaning(ids).await)
        .await?;
    app.tick("lexicon-refresh").await?;
    assert_eq!(storage.files("lexicon/recipes/segments").len(), 2);
    configure(&storage)
        .create()
        .scope(async || assert_ranks_by_meaning(ids).await)
        .await?;

    // A model without embeddings can't search by meaning...
    let error = app
        .scope(async || Post::search("pasta").semantic().keys().await)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("embedding"), "{error}");

    Ok(())
}

async fn assert_ranks_by_meaning(
    [carbonara, ramen, tiramisu, lasagne]: [i64; 4],
) -> laravel::Result<()> {
    // No recipe says "spaghetti", but two are pasta; equal similarities put the newest first...
    assert_eq!(
        Recipe::search("spaghetti").semantic().keys().await?,
        [lasagne, carbonara, tiramisu, ramen]
    );
    assert_eq!(
        Recipe::search("spaghetti")
            .semantic()
            .min_similarity(0.5)
            .filter(Recipe::published.eq(true))
            .keys()
            .await?,
        [carbonara]
    );
    let page = Recipe::search("soup")
        .semantic()
        .min_similarity(0.5)
        .paginate(15)
        .await?;
    assert_eq!(page.total(), 1);

    Ok(())
}

#[laravel::test]
async fn hybrid_searches_fuse_words_and_meaning() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        let ramen = recipe("Ramen", "Pork stock.", true).await?;
        let pho = recipe("Pho", "Beef broth.", true).await?;
        let market = recipe("Stock market", "Shares.", true).await?;
        recipe("Tiramisu", "Mascarpone.", true).await?;

        // "Stock" is a word of the ramen and the market, and a meaning of the ramen and the pho...
        let keys = Recipe::search("stock")
            .hybrid()
            .min_similarity(0.5)
            .keys()
            .await?;
        assert_eq!(keys[0], ramen);
        let mut found = keys.clone();
        found.sort_unstable();
        assert_eq!(found, [ramen, pho, market]);
        let page = Recipe::search("stock")
            .hybrid()
            .min_similarity(0.5)
            .paginate(15)
            .await?;
        assert_eq!(page.total(), 3);

        // Without a cutoff, every recipe has a meaning to rank...
        let page = Recipe::search("stock").hybrid().paginate(15).await?;
        assert_eq!(page.total(), 4);

        // Meaning counts a hundred times as much, so the newest of the two soups comes first...
        assert_eq!(
            Recipe::search("stock")
                .hybrid()
                .weights(0.01, 1.0)
                .keys()
                .await?[0],
            pho
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn merges_and_new_marks_keep_embeddings() -> laravel::Result<()> {
    let storage = Storage::new();
    let old = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "1")
        .create();
    let mut pasta = Vec::new();
    for round in 0..11 {
        let body = if round % 2 == 0 {
            "Spaghetti."
        } else {
            "Broth."
        };
        let id = old
            .scope(async || {
                Ok::<_, laravel::Error>(
                    create!(OldRecipe {
                        title: format!("Dish {round}"),
                        body,
                        published: true,
                    })
                    .await?
                    .id,
                )
            })
            .await?;
        if round % 2 == 0 {
            pasta.push(id);
        }
        old.tick("lexicon-refresh").await?;
    }
    // Ten segments merged into one, and the eleventh followed...
    let segments = manifest_of(&storage, "old_recipes")["segments"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(segments, 2);

    // The new deploy marks a filterable field, so it builds both segments again...
    let new = configure(&storage)
        .with_env("SEARCH_PREFIX", "old_")
        .create();
    let mut found = new
        .scope(async || {
            Recipe::search("carbonara")
                .semantic()
                .min_similarity(0.5)
                .keys()
                .await
        })
        .await?;
    found.sort_unstable();
    assert_eq!(found, pasta);

    Ok(())
}

/// Opens the dashboard to requests that carry an `x-admin` header.
struct Admins;

impl DashboardGate for Admins {
    async fn allows(&self, request: &Request) -> laravel::Result<bool> {
        Ok(request.header("x-admin").is_some())
    }
}

#[laravel::test]
async fn the_dashboard_opens_only_to_requests_its_gate_allows() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();

    // Without a gate, only `local` opens it, and tests run in `testing`...
    app.get("/lexicon").await.assert_forbidden();
    app.get("/lexicon/api/stats").await.assert_forbidden();

    // An application registers its gate in `with_services`...
    let app = configure(&storage)
        .with_services(|app| {
            app.instance(Dashboard::gate(Admins));
        })
        .create();
    app.get("/lexicon/api/stats").await.assert_forbidden();
    app.get("/lexicon")
        .header("x-admin", "1")
        .await
        .assert_ok()
        .assert_see("/lexicon/api/stats");

    // `refresh_database` refuses `local`, so this application has no database...
    let root = storage.0.clone();
    let local = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "local"),
            ("SEARCH_ENGINE", "lexicon"),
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
        .create();
    local.get("/lexicon/api/stats").await.assert_ok();

    Ok(())
}

#[laravel::test]
async fn the_dashboard_reports_each_index() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage)
        .with_envs([
            ("LEXICON_COMPACT_AFTER", "2"),
            ("LEXICON_DASHBOARD_PATH", "/admin/search/"),
        ])
        .create();
    app.swap(Dashboard::gate(Admins));
    app.scope(async || {
        let carbonara = post("Carbonara", "Guanciale.", "pasta", 1).await?;
        post("Ramen", "Broth.", "soup", 1).await?;
        post("Scones", "Butter.", "bread", 1).await?;
        carbonara.delete().await?;
        Post::search("ramen").keys().await?;
        app.resolve::<Lexicon>().await.refresh().await?;

        app.get("/lexicon/api/stats")
            .header("x-admin", "1")
            .await
            .assert_not_found();
        app.get("/admin/search/api/stats")
            .header("x-admin", "1")
            .await
            .assert_ok()
            .assert_json_path("indexes.0.name", "posts")
            .assert_json_path("indexes.0.loaded", true)
            .assert_json_path("indexes.0.documents", 2)
            .assert_json_path("indexes.0.searches", 1)
            .assert_json_path("indexes.0.writes", 4)
            .assert_json_path_where("indexes.0.segments", |segments: Vec<serde_json::Value>| {
                !segments.is_empty()
                    && segments
                        .iter()
                        .all(|segment| segment["bytes"].as_u64().is_some_and(|bytes| bytes > 0))
            })
            .assert_json_path("config.disk", "lexicon");

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn a_process_that_only_writes_keeps_the_index_on_the_disk() -> laravel::Result<()> {
    let storage = Storage::new();
    let worker = configure(&storage)
        .with_env("LEXICON_COMPACT_AFTER", "3")
        .create();
    let loaded = async || -> laravel::Result<bool> {
        let lexicon = worker.resolve::<Lexicon>().await;
        let stats = worker.scope(async || lexicon.stats().await).await?;
        Ok(stats.iter().any(|index| index.loaded))
    };

    // A queue worker that syncs posts stores each write without loading the index...
    let mut ids = Vec::new();
    for title in ["Risotto", "Paella"] {
        ids.push(
            worker
                .scope(async || post(title, "Rice.", "rice", 1).await)
                .await?
                .id,
        );
    }
    assert!(!loaded().await?);
    worker.tick("lexicon-refresh").await?;
    assert!(storage.files("lexicon/posts/segments").is_empty());

    // ...compacts once its writes are due, keeping the index while it writes, and drops it
    // once a refresh passes without a write...
    ids.push(
        worker
            .scope(async || post("Arancini", "Rice.", "rice", 1).await)
            .await?
            .id,
    );
    worker.tick("lexicon-refresh").await?;
    assert_eq!(manifest(&storage)["segments"].as_array().unwrap().len(), 1);
    assert!(loaded().await?);
    worker.tick("lexicon-refresh").await?;
    assert!(!loaded().await?);
    let mut found = fresh_search(&storage, "rice").await?;
    found.sort_unstable();
    assert_eq!(found, ids);

    // ...while a process that searches keeps it.
    let found = worker
        .scope(async || Post::search("arancini").keys().await)
        .await?;
    assert_eq!(found, ids[2..]);
    worker.tick("lexicon-refresh").await?;
    assert!(loaded().await?);

    Ok(())
}

#[laravel::test]
async fn a_write_orders_after_writes_from_a_clock_that_runs_ahead() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    let soup = app
        .scope(async || post("Soup", "Broth.", "soup", 1).await)
        .await?;

    // Another replica, its clock ten minutes ahead, renames the post...
    let ahead = ulid::Ulid::from_parts(
        ulid::Ulid::new().timestamp_ms() + 10 * 60 * 1000,
        ulid::Ulid::new().random(),
    );
    let dir = storage.0.join("lexicon/posts");
    let change = serde_json::json!({
        "op": "upsert",
        "documents": [[soup.id, {
            "title": "Stew", "body": "Broth.", "category": "soup", "views": 1, "published": true,
        }]],
    });
    std::fs::write(
        dir.join(format!("log/{ahead}.json")),
        serde_json::to_vec(&change).unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("latest"), ahead.to_string()).unwrap();

    // ...and an edit this replica makes after its next refresh still wins.
    app.tick("lexicon-refresh").await?;
    app.scope(async || {
        let mut soup = soup.clone();
        update!(soup { title: "Chowder" }).await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert_eq!(fresh_search(&storage, "chowder").await?, [soup.id]);
    assert!(fresh_search(&storage, "stew").await?.is_empty());

    Ok(())
}

/// A Lexicon server on memory storage, opened by the key `secret`, serving until the test ends.
/// It returns the server's URL.
async fn server() -> String {
    let server = lexicon_server::Server::new(
        lexicon_server::Config {
            key: Some("secret".to_owned()),
            ..lexicon_server::Config::default()
        },
        lexicon_server::ObjectStorage::new(std::sync::Arc::new(
            object_store::memory::InMemory::new(),
        )),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, server.router).await });
    url
}

/// An application that sends its writes and searches to the server at `url`.
fn configure_remote(storage: &Storage, url: &str) -> ApplicationBuilder {
    configure(storage).with_envs([("LEXICON_URL", url), ("LEXICON_KEY", "secret")])
}

#[laravel::test]
async fn with_a_server_url_the_server_runs_writes_and_searches() -> laravel::Result<()> {
    let storage = Storage::new();
    let url = server().await;
    let app = configure_remote(&storage, &url).create();
    let ids = app
        .scope(async || {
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
            Ok::<_, laravel::Error>([popular.id, quiet.id, soup.id, draft.id])
        })
        .await?;

    // Searches filter, order, page, and change with the models, as on the embedded engine...
    app.scope(async || {
        assert_filters_and_orders(ids).await?;
        assert_eq!(Post::search("pasta").paginate(2).await?.total(), 4);
        assert_eq!(Post::search("pasta category:soup").keys().await?, [ids[2]]);
        let raw = Post::search("pasta")
            .options(serde_json::json!({ "facets": ["category"] }))
            .raw()
            .await?;
        assert_eq!(
            raw["facets"]["category"],
            serde_json::json!([{ "value": "pasta", "count": 3 }, { "value": "soup", "count": 1 }])
        );

        let mut first = post("Sourdough starter", "Flour and water.", "bread", 1).await?;
        let second = post("Sourdough loaf", "Bake it hot.", "bread", 1).await?;
        update!(first { title: "Focaccia" }).await?;
        assert_eq!(Post::search("sourdough").keys().await?, [second.id]);
        second.delete().await?;
        assert!(Post::search("sourdough").keys().await?.is_empty());
        assert_eq!(Post::search("focaccia").keys().await?, [first.id]);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // ...and the indexes live on the server, not the disk.
    assert!(storage.files("lexicon").is_empty());
    let searched = || async {
        app.scope(async || Post::search("focaccia").keys().await)
            .await
    };
    app.command("search:flush Post").await.assert_successful();
    assert!(searched().await?.is_empty());
    app.command("search:import Post").await.assert_successful();
    assert_eq!(searched().await?.len(), 1);
    // Another process deletes the index, and this one sends its settings again...
    configure_remote(&storage, &url)
        .create()
        .command("search:delete-index Post")
        .await
        .assert_successful();
    assert!(searched().await?.is_empty());
    app.scope(async || post("Focaccia", "", "bread", 1).await)
        .await?;
    assert_eq!(searched().await?.len(), 1);

    Ok(())
}

#[laravel::test]
async fn with_a_server_url_searches_rank_by_meaning() -> laravel::Result<()> {
    let storage = Storage::new();
    let url = server().await;
    let app = configure_remote(&storage, &url).create();
    app.scope(async || {
        let ids = [
            recipe("Carbonara", "Guanciale and pecorino.", true).await?,
            recipe("Ramen", "Pork broth.", true).await?,
            recipe("Tiramisu", "Mascarpone.", true).await?,
            recipe("Al forno", "Lasagne sheets.", false).await?,
        ];
        assert_ranks_by_meaning(ids).await?;

        // A search the embedded engine refuses fails alike before reaching the server.
        let error = Post::search("pasta").semantic().keys().await.unwrap_err();
        assert!(error.to_string().contains("embedding"), "{error}");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn with_a_server_url_a_deploy_sends_its_new_marks() -> laravel::Result<()> {
    let storage = Storage::new();
    let url = server().await;
    let carbonara = configure_remote(&storage, &url)
        .create()
        .scope(async || {
            create!(OldPost {
                id: 1000,
                title: "Carbonara",
                body: "Guanciale.",
                category: "pasta",
                views: 1,
                published: true,
            })
            .await
        })
        .await?;

    // The new deploy marks more fields, which reach the server before its first search...
    configure_remote(&storage, &url)
        .with_env("SEARCH_PREFIX", "old_")
        .create()
        .scope(async || {
            assert_eq!(Post::search("carbonara").keys().await?, [carbonara.id]);
            assert!(Post::search("guanciale").keys().await?.is_empty());
            let ramen = post("Ramen", "Tonkotsu broth.", "soup", 9).await?;
            assert_eq!(Post::search("tonkotsu").keys().await?, [ramen.id]);
            assert_eq!(
                Post::search("")
                    .filter(Post::category.eq("soup"))
                    .order_by(Post::views.desc())
                    .keys()
                    .await?,
                [ramen.id]
            );
            Ok::<_, laravel::Error>(())
        })
        .await
}

#[laravel::test]
async fn with_a_server_url_errors_name_the_server() -> laravel::Result<()> {
    let storage = Storage::new();
    let url = server().await;

    let error = configure(&storage)
        .with_envs([("LEXICON_URL", url.as_str()), ("LEXICON_KEY", "wrong")])
        .create()
        .scope(async || Post::search("pasta").keys().await)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("401"), "{error}");

    // A port nothing listens on...
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let error = configure_remote(&storage, &closed)
        .create()
        .scope(async || Post::search("pasta").keys().await)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("LEXICON_URL"), "{error}");

    Ok(())
}

#[laravel::test]
async fn with_a_server_url_the_dashboard_reports_the_servers_indexes() -> laravel::Result<()> {
    let storage = Storage::new();
    let url = server().await;
    let app = configure_remote(&storage, &url).create();
    app.swap(Dashboard::gate(Admins));
    app.scope(async || {
        post("Ramen", "Broth.", "soup", 1).await?;
        Post::search("ramen").keys().await?;

        app.get("/lexicon/api/stats")
            .header("x-admin", "1")
            .await
            .assert_ok()
            .assert_json_path("indexes.0.name", "posts")
            .assert_json_path("indexes.0.documents", 1)
            .assert_json_path("indexes.0.searches", 1)
            .assert_json_path("config.server", url.as_str());

        Ok::<_, laravel::Error>(())
    })
    .await
}

#[laravel::test]
async fn the_highlighter_marks_what_a_search_matched_in_loaded_models() -> laravel::Result<()> {
    let storage = Storage::new();
    let app = configure(&storage).create();
    app.scope(async || {
        create!(Bookmark {
            title: "Nightly database backups",
            tags: "database,postgres",
            owner: "Ryan",
        })
        .await?;

        // A typo and the last word's prefix match, and the typed `tags:` filter isn't highlighted...
        let terms = "bakcups nigh tags:database";
        let found = Bookmark::search(terms).get().await?;
        assert_eq!(found.len(), 1);
        let highlighter = laravel_lexicon::highlighter::<Bookmark>(terms);
        assert_eq!(
            highlighter.highlight(&found[0].title, "<mark>", "</mark>"),
            "<mark>Nightly</mark> database <mark>backups</mark>"
        );
        Ok(())
    })
    .await
}
