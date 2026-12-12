# Lexicon server

The Lexicon search engine as an HTTP server, for applications in any language. It keeps each index in memory, answers searches without touching storage, and stores every write on object storage before it responds. Restarting or moving the server loses nothing, because the next one loads its indexes from storage.

Run one server per storage location. Two servers may share one briefly, such as while a deploy replaces one with the other: compaction takes a lock file in the storage, `{LEXICON_PATH}/locks/`, created only if it's missing, so they never compact the same index at once. A lock left by a server that stopped mid-compaction expires after five minutes. On S3, the lock relies on conditional writes, which AWS S3, Cloudflare R2, and MinIO support.

## Running it

Each [release](https://github.com/ryangjchandler/laravel-lexicon/releases) has a prebuilt `lexicon-server` for Linux on x86_64 and arm64, which needs glibc 2.28 or newer, and for macOS on Apple silicon and Intel. Each archive comes with a `.sha256` checksum.

```shell
curl -LO https://github.com/ryangjchandler/laravel-lexicon/releases/download/v0.6.0/lexicon-server-v0.6.0-x86_64-unknown-linux-gnu.tar.gz
tar xzf lexicon-server-v0.6.0-x86_64-unknown-linux-gnu.tar.gz
LEXICON_STORAGE=s3://my-bucket/search LEXICON_KEY=secret ./lexicon-server-v0.6.0-x86_64-unknown-linux-gnu/lexicon-server
```

Or build and run it from this repository with `cargo run --release -p lexicon-server`.

| Variable | Default | Meaning |
| --- | --- | --- |
| `LEXICON_STORAGE` | `file://./storage` | Where indexes live: `s3://bucket/prefix`, `file:///path`, or `memory://`. S3 reads the usual `AWS_*` variables; set `AWS_ENDPOINT` for an S3-compatible bucket outside AWS |
| `LEXICON_KEY` | none | A key for the built-in `default` app, for a server with one app. Without it, requests with no key open the `default` app |
| `LEXICON_LISTEN` | `0.0.0.0:$PORT`, or port 7700 | The address to listen on |
| `LEXICON_PATH` | `lexicon` | The directory in the storage that holds the indexes |
| `LEXICON_COMPACT_AFTER` | `100` | How many write log files an index collects before they are compacted into a segment |
| `LEXICON_MODE` | `server` | `server`; `writer` for a process that only stores writes; or `agent` for a cache beside an application. See below |
| `LEXICON_REFRESH_EVERY_MS` | `1000` | How often the server reads writes that were stored without it, and compacts |

On SIGTERM, the server finishes the requests in flight, the current refresh, and any running compactions before it exits.

### Writers

A process started with `LEXICON_MODE=writer` stores documents, deletions, flushes, and index settings in the storage, then returns. It never loads an index, compacts, or searches: searches, `GET /indexes`, and deleting an index get a 421 that points to the server. Writers keep no state, so any number can run, including while the server is stopped. The server reads their writes when it starts, or on its next refresh if it's running, and compacts them.

A writer applies index settings it has already read until it restarts, so change settings through the server, or restart writers after changing them.

### Agents

A process started with `LEXICON_MODE=agent` runs beside an application and speaks the same API. The application points at the agent instead of the server, and the agent forwards every request to the server over pooled connections. It answers repeated searches from a cache, and searches its own copies of the app's most-searched indexes.

```shell
LEXICON_MODE=agent LEXICON_UPSTREAM=http://search.internal:7700 lexicon-server
```

| Variable | Default | Meaning |
| --- | --- | --- |
| `LEXICON_UPSTREAM` | required | The server's `http://` URL on the private network |
| `LEXICON_AGENT_CACHE_MB` | `32` | How much memory the cache of search results may use; the oldest results go first |
| `LEXICON_AGENT_INDEX_MB` | `128` | How much of the indexes' size on storage the agent may copy to search itself, or `0` for no copies |
| `LEXICON_LISTEN` | `127.0.0.1:$PORT`, or port 7700 | The address to listen on, only on this machine by default |

A cached result is never stale. The agent follows each app's `GET /changes` stream from the server, drops an index's results when the server reports a change to it, including writes a writer stored that the server read on a refresh, and caches nothing for an app while its stream is down. Results are cached per key, so one app never reads another's, and for at most a minute, so a revoked key stops working within a minute. An application's own writes through the agent drop that index's results at once, so it reads what it wrote. Responses say who answered in an `x-lexicon-cache` header: `hit` for the cache, `local` for a copy, and `miss` for the server.

After three searches of an index, the agent copies it, if its files fit `LEXICON_AGENT_INDEX_MB`, making room by dropping copies unsearched for five minutes. It reads the files through the server's `/storage` endpoints with the app's key, so it needs no storage credentials. A copy follows the same rules as the cache: it answers only while it has read every change the server announced, and only while the server accepted the key in the last minute. After a change, searches go to the server while the copy reads the new writes in the background, usually within milliseconds. A settings change drops the copy, and so does a break in the change stream, because the agent can't tell which changes it missed.

On the 100,000-document benchmark below, a repeated search through the agent took about 0.1 ms, against 3.6–6 ms from the server. A copy answers new searches in the engine's time, 2–6 ms on that benchmark, without the round trip to the server. A search that neither can answer costs one extra local hop.

### With Docker

Build the image from the repository root:

```shell
docker build -f server/Dockerfile -t lexicon-server .
docker run -p 7700:7700 -e LEXICON_STORAGE=s3://my-bucket/search -e LEXICON_KEY=secret lexicon-server
```

The image runs as a non-root user and listens on `$PORT`, 7700 by default. Without `LEXICON_STORAGE`, it keeps indexes in `/data/indexes`, which is lost when the container is replaced unless `/data` is a volume.

## Latency

`tests/latency.rs` runs the adapter benchmark's 100,000 documents and searches twice: through the engine in-process, as the embedded Laravel adapter does, and over HTTP with a keep-alive client. Run it with `cargo test --release -p lexicon-server --test latency -- --ignored --nocapture`. Set `LEXICON_BENCH_URL` and `LEXICON_BENCH_KEY` to measure a running server, such as the container.

Measured in an 8-vCPU orb, median of 200 runs, with searches returning 15 keys unless noted:

| Search | In-process | HTTP, loopback | HTTP, Docker container |
| --- | --- | --- | --- |
| One word, 1,000 keys | 4.15 ms | 5.31 ms | 5.39 ms |
| One word | 3.22 ms | 3.58 ms | 3.64 ms |
| Two words | 5.24 ms | 5.58 ms | 5.71 ms |
| Prefix `carb` | 4.83 ms | 5.21 ms | 5.34 ms |
| Word + filter | 3.40 ms | 3.73 ms | 4.02 ms |
| Word + sort | 3.96 ms | 4.23 ms | 4.54 ms |
| Blank + filter + sort | 1.61 ms | 1.83 ms | 1.98 ms |

HTTP adds 0.2–0.5 ms per search, from the request and its JSON. A response of 1,000 keys with their scores adds about 1.2 ms. A network between regions or availability zones adds its own round trip on top. Importing the documents in batches of 500 took 13–15 ms per batch, and the container used 124 MiB for the 100,000 documents.

## Apps and keys

A server holds apps. Each app is a separate set of indexes with its own keys, so production and staging can share one server without seeing each other's indexes. A request opens the app its key belongs to, sent as `Authorization: Bearer {key}` on every request except `/health`.

App keys look like `lxk_{app}_{secret}`. Create one with:

```shell
lexicon-server create-key production
```

This creates the app if it's missing and prints a new key. The app's other keys keep working, so a key rotates without downtime. Keys are stored only as SHA-256 hashes, in `{LEXICON_PATH}/apps/{app}.json`, and the app's indexes live in `{LEXICON_PATH}/indexes/{app}/`. Whatever provisions the server can manage keys by writing that file, even while the server is stopped. To revoke a key, remove its hash. The server caches a checked key for up to a minute, so a revoked key stops working within a minute.

## API

Every body is JSON. Errors return `{"error": "..."}` with a 4xx or 5xx status.

**`GET /changes`** streams the app's index changes as lines of JSON, for agents: `{"hello": true}` once live, `{"index": "posts"}` when an index's results may have changed, `{"reset": true}` when changes were missed, and `{}` every 15 seconds. A change to an index's settings, or its deletion, adds `"settings": true`.

**`GET /storage/get?path=posts/latest`** and **`GET /storage/list?dir=posts/log`** read the app's index files, for agents that copy indexes. Paths are relative to the app's directory and can't leave it. `list` returns `{"paths": [...]}`, of directories instead of files with `&directories=true`. A writer answers both with 421.

**`GET /health`** needs no key. It returns `{"status": "ok", "version": "0.6.0", "memory": {"resident_bytes": ..., "limit_bytes": ...}}`: the server's version, the process's resident memory and its container's memory limit, or `null` where the system doesn't report one. Whatever runs the server can use it to show memory use and move to a larger size before the server runs out.

**`PUT /indexes/{name}`** creates an index or changes its settings. Sending the same settings again changes nothing, so a deploy can send them every time. If the fields change, the index's segments are rebuilt on its next load.

```json
{
  "key": "id",
  "fields": [
    { "name": "title", "text": true, "weight": 3 },
    { "name": "tags", "text": true },
    { "name": "views", "filter": true, "sort": true }
  ],
  "dimensions": 1536
}
```

**`GET /indexes/{name}`** returns the settings. **`DELETE /indexes/{name}`** deletes the index and its documents. **`GET /indexes`** lists every index with its documents, segments, sizes, and search counts.

**`POST /indexes/{name}/documents`** stores documents. Each one replaces any document with the same key, and fields the settings don't name are dropped. A key is text or an integer.

```json
{ "documents": [{ "key": 1, "fields": { "title": "Database backups", "views": 10 }, "embedding": [0.1, ...] }] }
```

**`POST /indexes/{name}/documents/delete`** with `{"keys": [1, 2]}` removes documents. **`DELETE /indexes/{name}/documents`** removes every document and keeps the settings.

**`POST /indexes/{name}/search`** returns the matching keys in order, the total number of matches, and each hit's score:

```json
{
  "q": "backups tags:database",
  "ranking": "text",
  "filters": [{ "field": "views", "op": "ge", "value": 10 }],
  "sort": [{ "field": "views", "descending": true }],
  "offset": 0,
  "limit": 20,
  "facets": ["tags"]
}
```

`q` takes quoted phrases and field filters, such as `tags:database`. `ranking` is `text`, `semantic`, or `hybrid`. The last two need `vector`, the embedding of `q`, and also take `min_similarity`, `text_weight`, and `semantic_weight`. The filter `op` values are `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `in`, and `not_in`. Filters and sorts may name the key, or a field marked `filter` or `sort`. Without `limit`, a search returns up to 1,000 keys. `facets` names fields to count values of across every match, which the response returns as `"facets": {"tags": [{"value": "database", "count": 12}, ...]}`, the most common first: a field marked `filter` counts its whole values, and a field marked only `text` counts its words. `facet_limit`, from 1 to 1,000, sets how many values each returns, 10 by default.
