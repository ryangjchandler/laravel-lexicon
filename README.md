# Lexicon for Laravel Rust

An embedded search engine for Laravel Rust, backed by object storage.

Lexicon is an engine for Laravel's [search](https://laravel.com/rust/docs/search) that runs inside your application, for both full-text and semantic search. It answers searches from memory and stores the index on one of your storage disks, so every server, queue worker, and new deploy shares it. There's no search service to run.

```rust
let posts = Post::search("carbonara")
    .filter(Post::published.eq(true))
    .latest(Post::created_at)
    .paginate(15)
    .await?;
```

## Installation

```shell
cargo add laravel-lexicon
```

Register the service provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_lexicon::LexiconServiceProvider);
    })
```

Choose Lexicon in `.env`, then import your existing rows:

```ini
SEARCH_ENGINE=lexicon
```

```shell
laravel search:import Post
```

From then on, Laravel keeps the index in sync as your models change.

## Searching

Every word of the search must match, and the last word matches as a prefix, so `carbonara at ho` finds "Carbonara at home". Words of 5 to 8 letters may hold one typo and longer words two, though never in the first letter, so `crabonara` finds "Carbonara" too. Words in quotes match as spelled and in order, so `"point in time"` finds that phrase, but not "time to point". Results are ranked by relevance, with exact spellings first, and `#[search(weight = 3)]` makes a field count three times as much.

You may order results with `order_by`, `latest`, and `oldest` alongside search terms, and page totals are exact. Changing a field's type or marks never needs `search:delete-index`.

### Field filters

A search may filter on a marked field by name. `backups tags:database` finds backups whose `tags` field holds the word "database", with the same prefix and typo rules as other words. Quote the value for an exact match: `tags:"database"` allows no typos or prefix, and `tags:"point in time"` matches the phrase. A `filterable` field, such as `owner:"taylor"`, compares its whole value, ignoring case. Any other `name:`, such as in `10:30`, searches as text.

Tags in one comma-separated column work as they are, marked `#[search]`. For tags in a list or a relation, join them into a field of a [search document](https://laravel.com/rust/docs/search), loading a relation in `indexed`:

```rust
#[model(searchable(document = PostDocument))]
pub struct Post { /* ... */ }

#[derive(search::Document)]
pub struct PostDocument {
    #[search]
    title: String,
    #[search]
    tags: String,
}

impl From<&Post> for PostDocument {
    fn from(post: &Post) -> Self {
        Self {
            title: post.title.clone(),
            tags: post.tags.join(" "),
        }
    }
}
```

### Highlighting

`laravel_lexicon::highlighter` marks the words a search matched in the models it loaded, by the same rules: typos, the last word's prefix, phrases, and leaving out typed filters such as `tags:database`. It works on text your app already has, so it reads no storage, and it works the same with `LEXICON_URL` set.

```rust
let posts = Post::search(&terms).paginate(15).await?;
let highlighter = laravel_lexicon::highlighter::<Post>(&terms);

for post in posts.items() {
    let title = highlighter.highlight(&post.title, "<mark>", "</mark>");
    let excerpt = highlighter.snippet(&post.body, 20, "<mark>", "</mark>");
}
```

Both escape the text for HTML, and `snippet` returns the 20 words around the most matches, with `…` where it cut the text. `highlighter.matches(&text)` returns the matches' byte ranges instead, to mark them some other way.

### Facets

Pass `facets` to count the values of fields across every match, such as tags to show beside the results with their counts. `raw` returns each field's most common values first, 10 by default or up to `facet_limit`:

```rust
use serde_json::json;

let response = Bookmark::search("backups")
    .options(json!({ "facets": ["tags", "owner"], "facet_limit": 20 }))
    .raw()
    .await?;

// [{"value": "database", "count": 12}, {"value": "s3", "count": 4}, ...]
let tags = &response["facets"]["tags"];
```

A field marked `#[search]` counts its words, so tags joined into one field count each tag, and a reader's pick goes back into the terms as `tags:database`. A `filterable` field counts its whole values, which `owner:"taylor"` filters by. Counts cover every match of the terms and filters, not only the page, and add about 1 to 2 ms per field when a search matches 100,000 documents.

## Semantic search

Declare your model's embeddings and register an embedder, as [Laravel's search guide](https://laravel.com/rust/docs/search#embedding-your-models) describes, then run `search:import` to embed your existing rows:

```rust
let posts = Post::search("pasta recipes")
    .semantic()
    .filter(Post::published.eq(true))
    .paginate(15)
    .await?;
```

Lexicon compares every document's embedding, so filters, `min_similarity`, and page totals are exact. `hybrid()` combines text and semantic matches. Each embedding takes about 1.7 KB at 1,536 dimensions, and a semantic search of 100,000 documents takes about 5 ms.

When you add embeddings to a model, upgrade every process to Lexicon 0.2 or later first, because Lexicon 0.1 can't read an index with embeddings.

## Dashboard

Lexicon's dashboard, at `/lexicon`, shows each index's documents, segments, fields, size on the disk, and writes waiting for compaction, along with how many searches this process ran, how long they took, and its memory. Its Metrics page charts searches, search time, writes, and memory while it's open. It reads the process that answers the request, so on a deploy with several servers, each shows its own searches and memory.

In the `local` environment, anyone may open it. Elsewhere, it answers `403` until you register a gate in `src/app.rs` that decides who may:

```rust
use laravel::http::Request;
use laravel_lexicon::{Dashboard, DashboardGate};

struct Admins;

impl DashboardGate for Admins {
    async fn allows(&self, request: &Request) -> laravel::Result<bool> {
        let user: Option<User> = request.user().await?;

        Ok(user.is_some_and(|user| user.email == "taylor@laravel.com"))
    }
}

Application::configure()
    .with_services(|app| {
        app.instance(Dashboard::gate(Admins));
    })
```

## Production

**Store the index on object storage.** A container's disk is wiped on every deploy, so outside the `local` and `testing` environments, Lexicon refuses to boot on a local disk. On Laravel Cloud, attach a bucket as your default disk and Lexicon uses it automatically. Elsewhere, set `FILESYSTEM_DISK` or `LEXICON_DISK`, such as `LEXICON_DISK=s3`. On a single long-lived server, you may set `LEXICON_ALLOW_LOCAL_DISK=true` instead.

**Set `SEARCH_QUEUE=true`**, so a sync retries if a deploy stops the process mid-write. A queue worker that only syncs never holds the index in memory: it stores each write, and loads the index only to compact its writes, dropping it again afterwards.

**Refreshes stay cheap on object storage.** Every `LEXICON_REFRESH_EVERY`, each process reads one small `latest` file per index it searches or writes, and lists the files of an index it searches only when a write or compaction changed it, or once a minute. An idle index costs about one GET a second per process.

**Use a shared cache store**, such as `database` or `redis`, so only one process compacts an index at a time.

## Using a Lexicon server

Instead of holding indexes in every process, an app can send its writes and searches to a [Lexicon server](https://github.com/ryangjchandler/laravel-lexicon/blob/main/server/README.md). Set its URL and the key its `create-key` command printed:

```ini
LEXICON_URL=http://search.internal:7700
LEXICON_KEY=lxk_production_...
```

Models, searches, `SEARCH_QUEUE`, and the `search:*` commands work unchanged. Each process sends a model's fields to the server before the index's first write or search, and again after a deploy changes them. The dashboard then shows the server's indexes and memory. To answer repeated searches beside the app, point `LEXICON_URL` at an [agent](https://github.com/ryangjchandler/laravel-lexicon/blob/main/server/README.md#agents) instead of at the server.

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `LEXICON_URL` | None | A Lexicon server or agent to send writes and searches to. When set, the settings below it don't apply. |
| `LEXICON_KEY` | None | The key sent to `LEXICON_URL`. |
| `LEXICON_DISK` | Your default disk | The storage disk that holds the indexes. |
| `LEXICON_PATH` | `lexicon` | The directory on the disk for the indexes. |
| `LEXICON_REFRESH_EVERY` | `1` | How often, in seconds, each process picks up other processes' writes. |
| `LEXICON_COMPACT_AFTER` | `100` | How many writes an index collects before Lexicon compacts them. |
| `LEXICON_ALLOW_LOCAL_DISK` | `false` | Allow a local disk outside `local` and `testing`. |
| `LEXICON_DASHBOARD_PATH` | `lexicon` | The URI of the dashboard. |

## Limits

- **Each process that searches holds its indexes in memory**, so every replica of an autoscaled app holds its own copy, which suits up to a few hundred thousand rows. A 100,000-post index takes about 50 MiB, or about 250 MiB with 1,536-dimension embeddings. Importing them peaks at about 470 MiB for 100,000 rows, which fits a 512 MiB instance.
- **Replicas see each other's writes within `LEXICON_REFRESH_EVERY`**, so a search on another server may miss a write for up to a second.
- **Long-running console commands** only see other processes' writes if they run ticks, with `#[command(.., long_running, with_ticks)]`.

## License

The MIT License (MIT). See [LICENSE.md](LICENSE.md) for more information.
