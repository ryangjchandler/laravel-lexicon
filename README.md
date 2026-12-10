# laravel-lexicon

An embedded search engine for Laravel Rust, backed by object storage.

Lexicon is a search engine for Laravel's [search](https://laravel.com/rust/docs/search) that runs inside your application. It keeps each index in memory and answers searches without a network request. It stores every write on one of your storage disks, such as `local` or `s3`, so queue workers, other servers, and new deploys share the same index. There's no search service to run.

Your models and search queries stay the same as with any other engine:

```rust
let posts = Post::search("carbonara")
    .filter(Post::published.eq(true))
    .latest(Post::created_at)
    .paginate(15)
    .await?;
```

## Installation

Add the crate to your Laravel Rust application. Your application already enables `laravel-rust`'s `search` feature and a database driver:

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

Then choose Lexicon as your search engine in `.env`:

```ini
SEARCH_ENGINE=lexicon
```

Lexicon needs no `search:index` step, though running it does no harm. Import your existing rows once:

```shell
laravel search:import Post
```

From then on, Laravel keeps the index in sync as your models change, during the request or from queued jobs with `SEARCH_QUEUE=true`. `search:flush`, `search:import --fresh`, and `search:delete-index` work as they do on every engine.

## How it works

Each index lives in its own directory on the disk, `lexicon/posts` for example:

- **Writes** go to `log/`, one small file per sync. The process that writes applies the change to its memory at the same time, so it sees its own writes straight away.
- **Other processes' writes** reach each server and queue worker within `LEXICON_REFRESH_EVERY` (1 second by default). A tick in each process reads only the log files it hasn't seen.
- **Compaction** writes the log as a new segment in `segments/` once it holds `LEXICON_COMPACT_AFTER` files or 4 MiB, so a large import never piles up in memory, and a new manifest in `manifest/` that lists the index's segments. A segment holds the built word index and a column for each filterable or sortable field, so a process that starts later loads it without reading every document's text. Once an index has 10 segments, compaction merges them into one, reading one segment's documents at a time.
- **Searches** never touch the disk. A process loads an index from the disk on its first search or write, then answers every search from memory, across its segments and the writes since.

Every write carries a version, a ULID from the writing server's clock, so writes may arrive in any order, or twice, and every process ends with the same documents. Segment files never change. Compaction deletes a log file only at the compaction after the one that wrote it into a segment, and a segment file an hour after the newest manifest stops listing it, so a process that is still reading an older manifest finds its files. Compaction holds a [cache lock](https://laravel.com/rust/docs/cache#atomic-locks), so in production use a shared cache store such as `database` or `redis`, as queued syncs already need.

## Searching

Lexicon matches whole words and treats the last word of the search terms as a prefix, so `carbonara at ho` finds "Carbonara at home". Every word must match. Matching ignores case and punctuation.

Results are ranked by [BM25](https://en.wikipedia.org/wiki/Okapi_BM25) relevance, and a field's `#[search(weight = 3)]` counts three times as much as a field with the default weight of 1. Lexicon treats `#[search(prefix)]` and `#[search(full_text)]` as it treats `#[search]`.

### Beyond Turbopuffer

Lexicon runs every search in your application and checks each segment against your model's marks when it loads, so it lifts several limits of hosted engines:

- **Ordering works with search terms.** `order_by`, `latest`, and `oldest` sort the matches, and relevance breaks ties.
- **Changing a field's type or marks never needs `search:delete-index`.** A segment stores the documents it was built from, so a process whose marks differ builds the segment again from them when it loads, until the next merge rewrites it. A changed weight costs nothing, because searches apply weights. Run `search:import` to rewrite existing rows' values after you mark a new field or change a field's type.
- **Pagination counts every match exactly**, with no cap on how deep a page may go.
- **Filters work on the primary key** with every operator: `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_in`, and `is_not_in`.

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `LEXICON_DISK` | Your default disk | The [storage disk](https://laravel.com/rust/docs/filesystem) that holds the indexes. Without it, Lexicon uses your application's default disk, which `FILESYSTEM_DISK` or Laravel Cloud's default bucket chooses. Use a shared disk, such as `s3`, when you run more than one server. |
| `LEXICON_PATH` | `lexicon` | The directory on the disk that holds the indexes, one directory each. |
| `LEXICON_REFRESH_EVERY` | `1` | How often, in seconds, each server and queue worker reads other processes' writes. On S3, each refresh lists each loaded index's directories. |
| `LEXICON_COMPACT_AFTER` | `100` | How many log files an index collects before Lexicon compacts them into a segment. |
| `LEXICON_ALLOW_LOCAL_DISK` | `false` | Whether Lexicon may boot with a local disk outside the `local` and `testing` environments. See [Running in production](#running-in-production). |

`SEARCH_PREFIX` prefixes Lexicon's index directories as it does every engine's index names.

You can also override the configuration in `src/app.rs`:

```rust
Application::configure()
    .with_config(|config, _| {
        config.section_mut::<laravel_lexicon::LexiconConfig>().disk = Some("s3".into());
    })
```

## Running in production

**Keep the indexes on object storage.** A container's disk is reset on every deploy, as on Laravel Cloud, so an index on a local disk is lost each time. When `SEARCH_ENGINE=lexicon` and `APP_ENV` is anything but `local` or `testing`, Lexicon refuses to boot if its disk stores files on the server. On Laravel Cloud, attach a bucket and make it your default disk, and Lexicon uses it with no setting. Anywhere else, set `FILESYSTEM_DISK`, or give Lexicon its own disk:

```ini
LEXICON_DISK=s3
```

If your application runs on one long-lived server whose disk survives deploys, set `LEXICON_ALLOW_LOCAL_DISK=true` instead.

**Sync from queued jobs.** Set `SEARCH_QUEUE=true` so that model writes sync the index from a queued job:

```ini
SEARCH_QUEUE=true
```

A sync during the request runs after the database write. If the process stops between the two, for example when a deploy replaces it, or the disk fails that one write, Laravel reports the error but doesn't retry, and the index misses that row until the next `search:import`. A queued job retries until the write reaches the disk. Nothing else is at risk in a deploy: a write reaches the disk before Lexicon applies it to memory, so a process that stops has nothing left to save, and the new process loads every write from the disk.

**Use a shared cache store**, such as `database` or `redis`, so that one process at a time compacts an index. Queued syncs need one already.

## Limits

- **Every server holds each index it searches in memory.** That suits indexes of up to a few hundred thousand rows. A 100,000-document index of posts with a title and a 60-word body takes about 40 MiB of memory once loaded, so it fits a 512 MiB instance alongside your application. Importing it takes up to about 150 MiB while compaction merges segments, and the allocator may keep some of that afterwards. On the same index, a page of results for a whole word takes under half a millisecond, a short prefix that matches nearly every document about 5 ms, and a search without terms that filters and orders every document about 1.3 ms. A process loads it from its segment in about 150 ms on a local disk; on S3, add the time to download its 19 MB segment.
- **Semantic and hybrid search aren't supported yet.** `semantic()`, `hybrid()`, and engine `options` fail with an error that says so. `raw()` returns each hit's key and score, and the total.
- **There's no typo tolerance yet.**
- **Ticks run in servers and queue workers.** A long-running console command that searches sees other processes' writes only if it runs ticks, with `#[command(.., long_running, with_ticks)]`. You may also call `Lexicon::refresh` yourself through `Inject<laravel_lexicon::Lexicon>`.

## Testing

Run your application's tests on the `database` or `discard` engine as Laravel's search guide describes. To test against Lexicon, set `SEARCH_ENGINE=lexicon` and point `LEXICON_DISK` at a disk whose root is a temporary directory, as Lexicon's own tests in `tests/package.rs` do.

To work on Lexicon itself:

```shell
cargo test
```

To benchmark searches on 100,000 generated documents:

```shell
cargo test --release --test bench -- --ignored --nocapture
```

## License

The MIT License (MIT). See [LICENSE.md](LICENSE.md) for more information.
