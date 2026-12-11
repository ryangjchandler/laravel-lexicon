# Lexicon server

The Lexicon search engine as an HTTP server, for applications in any language. It keeps each index in memory, answers searches without touching storage, and stores every write on object storage before it responds. Restarting or moving the server loses nothing, because the next one loads its indexes from storage.

Run one server per storage location. Its compaction lock lives in memory, so two servers on the same bucket could compact the same index at once.

## Running it

```shell
LEXICON_STORAGE=s3://my-bucket/search LEXICON_API_KEY=secret cargo run --release -p lexicon-server
```

| Variable | Default | Meaning |
| --- | --- | --- |
| `LEXICON_STORAGE` | `file://./storage` | Where indexes live: `s3://bucket/prefix`, `file:///path`, or `memory://`. S3 reads the usual `AWS_*` variables; set `AWS_ENDPOINT` for an S3-compatible bucket outside AWS |
| `LEXICON_API_KEY` | none | The key every request except `/health` must send as `Authorization: Bearer {key}` |
| `LEXICON_LISTEN` | `0.0.0.0:$PORT`, or port 7700 | The address to listen on |
| `LEXICON_PATH` | `lexicon` | The directory in the storage that holds the indexes |
| `LEXICON_COMPACT_AFTER` | `100` | How many write log files an index collects before they are compacted into a segment |
| `LEXICON_REFRESH_EVERY_MS` | `1000` | How often the server reads writes that were stored without it, and compacts |

On SIGTERM, the server finishes the requests in flight, the current refresh, and any running compactions before it exits.

## API

Every body is JSON. Errors return `{"error": "..."}` with a 4xx or 5xx status.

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
  "limit": 20
}
```

`q` takes quoted phrases and field filters, such as `tags:database`. `ranking` is `text`, `semantic`, or `hybrid`. The last two need `vector`, the embedding of `q`, and also take `min_similarity`, `text_weight`, and `semantic_weight`. The filter `op` values are `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `in`, and `not_in`. Filters and sorts may name the key, or a field marked `filter` or `sort`. Without `limit`, a search returns up to 1,000 keys.
