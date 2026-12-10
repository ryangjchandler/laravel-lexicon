# Lexicon benchmarks

This suite runs the same workloads against Lexicon, Meilisearch, and Typesense through `laravel::search`, the way an application uses them, and prints one table per workload with a column per engine. The latest published results are in [BENCHMARKS.md](../BENCHMARKS.md).

```shell
bench/run.sh                                  # every engine, 99,000 rows
bench/run.sh lexicon meilisearch              # some engines
ROWS=10000 QUERIES=20 WORKLOADS=text bench/run.sh lexicon
```

You need Docker, `systemd-run`, sudo, `uv`, and about 3 GB of disk. The first run downloads Qdrant's [DBpedia dataset](https://huggingface.co/datasets/Qdrant/dbpedia-entities-openai3-text-embedding-3-small-1536-100K) of 100,000 Wikipedia abstracts with OpenAI `text-embedding-3-small` embeddings (1.6 GB), and `prepare.sh` converts it into `data/dbpedia`. Each run writes its database, Lexicon's index, `run.json`, `results.jsonl`, and `results.md` to `data/runs/`, which Git ignores. Set `BENCHMARKS=BENCHMARKS.md` to copy the report there too.

## The report

The report opens with an overview table of the numbers that matter most for each engine: import throughput, p50 latency for word, filtered and sorted, semantic, and hybrid searches, recall@10, memory, and cold start. A number the run couldn't produce shows why, such as `OOM at 512 MiB` or the rows an import reached before its timeout. The full tables follow it.

## Every result names its commit

`run.json` records the Lexicon commit, the machine, and each engine's version, image, and limits, and the report opens with them. The commit is `HEAD`, marked as having uncommitted changes when any file outside `bench/` and `BENCHMARKS.md` differs from it. Each result line carries the commit too: adding to an earlier run's directory from another commit fails, and so does a report whose results name two commits. To compare commits, run each into its own directory.

## Running it on GitHub Actions

The Benchmarks workflow runs the suite on a GitHub-hosted runner and commits the report to `BENCHMARKS.md` on `main`. It only starts by hand, from the Actions tab or with:

```shell
gh workflow run benchmarks.yml -f rows=10000
gh workflow run benchmarks.yml -f rows=99000 -f timeout=2400
gh workflow run benchmarks.yml -f rows=2000 -f publish=false   # a quick check, kept as an artifact only
```

Its inputs are `rows` (10,000 by default), `queries`, `engines`, `workloads`, `timeout`, and `publish`. It caches the converted dataset, so only the first run downloads it. At 99,000 rows, the external engines' semantic imports run out of memory or into the timeout at 512 MiB, so a full run takes over an hour and records those failures rather than results. Every run uploads `run.json`, `results.jsonl`, and `results.md` as an artifact, whether or not it publishes.

The suite is a separate crate in the workspace, so nothing it uses reaches the published package or the `[dependencies]` of applications that install Lexicon.

## Equal terms

Each engine gets the same budget as a small Laravel Cloud deployment:

- **The application** runs under `systemd-run` with one CPU, the machine's next-to-last, and 512 MiB (`APP_CPU`, `APP_MEMORY`). Lexicon runs inside it, so it shares those limits with the application.
- **An external engine** runs in its own Docker container with the last CPU and 512 MiB (`ENGINE_CPU`, `ENGINE_MEMORY`), like a search instance beside the application.

Meilisearch sizes its indexing memory from the host rather than its container, so the suite sets `MEILI_MAX_INDEXING_MEMORY` to half of `ENGINE_MEMORY`, as Meilisearch advises for small machines. Without it, Meilisearch thrashes at 512 MiB.

To see how an engine does with more memory, add a labelled pass to an earlier run's results from the same commit. Its column shows as `lexicon (1G)`:

```shell
BENCH_WORK=bench/data/runs/<run> APP_MEMORY=1G ENGINE_MEMORY=1G LABEL=1G \
    IMPORTS=sync bench/run.sh lexicon meilisearch typesense
```

Every engine indexes the same rows and answers the same queries from the same code. Latency is measured in the application, so it includes the HTTP round trip that an external engine needs. Lexicon reads its index from a local disk here; on object storage, its cold start also includes the download.

## Data

The first 99,000 rows are the documents. The queries come from the last 1,000 rows, which no index holds: the title is the semantic and hybrid query, and its first word, first two words, and first three letters are the text queries. Every row also gets a synthetic `category`, `views`, and `published` field to filter and sort on. A query's embedding is the held-out row's real OpenAI embedding, so recall compares each engine with the exact 10 nearest rows by cosine similarity, which `lexicon-bench truth` computes.

The `text` workload indexes the rows without embeddings, and the `semantic` workload indexes them with their 1,536-dimension embeddings into a second index.

## What it measures

| Measurement | How |
| --- | --- |
| Import throughput | `search:import` of every row, synchronously and with `SEARCH_QUEUE=true` and a `queue:work --stop-when-empty` worker, until the engine can search every row. For Meilisearch, that includes waiting for its indexing tasks. |
| Search latency | p50, p95, and mean over every query, after 5 warm-up queries, for full-text, filtered, sorted, semantic, and hybrid searches. |
| Recall@10 | For semantic searches, with and without a filter, against the exact nearest neighbors. |
| Memory | Resident memory now and at its peak (`VmRSS`, `VmHWM`) of the application process and the engine's server process, before and after the import and after the searches. The application's heap comes from a counting allocator, which counts reserved capacity that the process may never touch, so it can exceed resident memory. |
| Cold start | The time from starting the engine (restarting its container, or starting the application process for Lexicon) to the first search result, with the page cache dropped first. |
| Failures | An import or search that fails, an engine that runs out of memory, and an import that takes longer than `BENCH_TIMEOUT` (20 minutes by default) each show up as a row in the table. When an engine's container dies, the suite stops that phase rather than leave queued jobs retrying against it. |

Results only compare within one run on one machine. The engines also answer some searches differently, which the "hits per query" rows show. All three tolerate typos, but by default Meilisearch and Typesense drop words from a query that matches too little, while Lexicon requires every word to match. On Meilisearch, `min_similarity` is a ranking score threshold, not a cosine similarity.
