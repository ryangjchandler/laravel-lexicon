# Lexicon for Laravel Rust

An embedded search engine for Laravel Rust, backed by object storage.

Lexicon is an engine for Laravel's [search](https://laravel.com/rust/docs/search) that runs inside your application. It answers searches from memory and stores the index on one of your storage disks, so every server, queue worker, and new deploy shares it. There's no search service to run.

Your models and queries stay the same as with any other engine:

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

From then on, Laravel keeps the index in sync as your models change. Every `search:*` command works as it does on other engines.

## Searching

Every word of the search must match, and the last word matches as a prefix, so `carbonara at ho` finds "Carbonara at home". Results are ranked by relevance, and `#[search(weight = 3)]` makes a field count three times as much.

Lexicon also does a few things hosted engines like Turbopuffer don't:

- `order_by`, `latest`, and `oldest` work alongside search terms.
- Changing a field's type or marks never needs `search:delete-index`.
- Page totals are exact, however deep you paginate.
- Filters work on the primary key with every operator.

## Production

**Store the index on object storage.** A container's disk is wiped on every deploy, so in any environment other than `local` or `testing`, Lexicon refuses to boot on a local disk. On Laravel Cloud, attach a bucket as your default disk and Lexicon uses it automatically. Elsewhere, set `FILESYSTEM_DISK` or `LEXICON_DISK`, such as `LEXICON_DISK=s3`. On a single long-lived server, you can set `LEXICON_ALLOW_LOCAL_DISK=true` instead.

**Set `SEARCH_QUEUE=true`.** A queued sync retries if a deploy stops the process mid-write; a sync during the request doesn't.

**Use a shared cache store**, such as `database` or `redis`, so only one process compacts an index at a time.

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `LEXICON_DISK` | Your default disk | The storage disk that holds the indexes. |
| `LEXICON_PATH` | `lexicon` | The directory on the disk for the indexes. |
| `LEXICON_REFRESH_EVERY` | `1` | How often, in seconds, each process picks up other processes' writes. |
| `LEXICON_COMPACT_AFTER` | `100` | How many writes an index collects before Lexicon compacts them. |
| `LEXICON_ALLOW_LOCAL_DISK` | `false` | Allow a local disk outside `local` and `testing`. |

## How it works

Each write is stored as a small file on the disk and applied to the writing process's memory at once. Other processes pick it up within `LEXICON_REFRESH_EVERY`. In the background, Lexicon compacts these files into prebuilt index segments, so a new process loads an index in a fraction of a second instead of rebuilding it.

## Limits

- **Each process holds its indexes in memory**, which suits up to a few hundred thousand rows. A 100,000-post index takes about 40 MiB and answers most searches in about a millisecond.
- **Semantic and hybrid search aren't supported yet**, and there's no typo tolerance.
- **Long-running console commands** only see other processes' writes if they run ticks, with `#[command(.., long_running, with_ticks)]`.

## Contributing

```shell
cargo test
cargo test --release --test bench -- --ignored --nocapture
```

The second command benchmarks searches on 100,000 generated documents.

## License

The MIT License (MIT). See [LICENSE.md](LICENSE.md) for more information.
