# Lexicon benchmarks

These results compare Lexicon with Meilisearch and Typesense on the same workloads, through `laravel::search`, on one machine. `bench/run.sh` produced them, and [bench/README.md](bench/README.md) describes what each row measures and how to run the suite. Compare results only within this file: another machine or commit gives other numbers.

- **Lexicon:** 0.2.1 at commit [`c593761`](https://github.com/ryangjchandler/laravel-lexicon/commit/c59376120e754aa33a187dde18fb037daaa4f510)
- **Run:** 2026-12-10 21:32 UTC
- **Machine:** e2b.local; Intel(R) Xeon(R) Processor @ 2.60GHz, 8 CPUs, 16007 MiB of memory; Debian GNU/Linux 13 (trixie), kernel 6.1.190+
- **Tools:** rustc 1.100.1 (20ddd0171 2026-11-25); Docker 29.10.1
- **Data:** 99,000 documents and 100 queries from Qdrant's DBpedia dataset with OpenAI `text-embedding-3-small` embeddings

| Column | Engine | Application | Engine server | Imports | Import timeout |
| --- | --- | --- | --- | --- | --- |
| lexicon | lexicon 0.2.1 | 1 CPU, 512M | inside the application | queued sync | 1200 s |
| meilisearch | meilisearch 1.60.1 (`getmeili/meilisearch:v1.60.1`) | 1 CPU, 512M | 1 CPU, 512M | sync | 1200 s |
| typesense | typesense 30.1 (`typesense/typesense:30.1`) | 1 CPU, 512M | 1 CPU, 512M | sync | 1200 s |

## Semantic workload, 99,000 rows

| Metric | lexicon | meilisearch | typesense |
| --- | ---: | ---: | ---: |
| app RSS before import | 15.07 MiB | 14.92 MiB | 14.65 MiB |
| app peak RSS before import | 15.07 MiB | 14.92 MiB | 14.65 MiB |
| app heap before import | 0.27 MiB | 0.27 MiB | 0.27 MiB |
| app peak heap before import | 0.53 MiB | 0.53 MiB | 0.53 MiB |
| import (queued): dispatch | 0.25 s | – | – |
| import (queued): until searchable | 12.71 s | – | – |
| import (queued): throughput | 7790.01 rows/s | – | – |
| import (queued) failed with exit code | 137.00 | – | – |
| import (sync): until searchable | 13.08 s | – | – |
| import (sync): throughput | 7566.36 rows/s | – | – |
| import (sync): final compaction | 0.00 s | – | – |
| app RSS after import (sync) | 495.18 MiB | 147.00 MiB | – |
| app peak RSS after import (sync) | 501.16 MiB | 158.88 MiB | – |
| app heap after import (sync) | 229.60 MiB | 0.43 MiB | – |
| app peak heap after import (sync) | 367.48 MiB | 139.51 MiB | – |
| cold: first search | 896.04 ms | – | – |
| cold: process start to first result | 907.82 ms | – | – |
| cold: engine start to first result | 970.75 ms | – | – |
| app RSS after first search | 275.75 MiB | – | – |
| app peak RSS after first search | 275.75 MiB | – | – |
| app heap after first search | 309.23 MiB | – | – |
| app peak heap after first search | 330.30 MiB | – | – |
| semantic: p50 | 4.15 ms | – | – |
| semantic: p95 | 4.30 ms | – | – |
| semantic: mean | 4.17 ms | – | – |
| semantic: hits per query | 10.00 | – | – |
| semantic: recall@10 | 99.70 % | – | – |
| semantic + filter: p50 | 4.70 ms | – | – |
| semantic + filter: p95 | 5.56 ms | – | – |
| semantic + filter: mean | 5.18 ms | – | – |
| semantic + filter: hits per query | 10.00 | – | – |
| semantic + filter: recall@10 | 99.80 % | – | – |
| semantic + min_similarity 0.4: p50 | 18.29 ms | – | – |
| semantic + min_similarity 0.4: p95 | 19.25 ms | – | – |
| semantic + min_similarity 0.4: mean | 18.39 ms | – | – |
| semantic + min_similarity 0.4: hits per query | 9.42 | – | – |
| hybrid: p50 | 20.83 ms | – | – |
| hybrid: p95 | 26.02 ms | – | – |
| hybrid: mean | 21.40 ms | – | – |
| hybrid: hits per query | 10.00 | – | – |
| text on the embedded index: p50 | 0.77 ms | – | – |
| text on the embedded index: p95 | 1.51 ms | – | – |
| text on the embedded index: mean | 0.80 ms | – | – |
| text on the embedded index: hits per query | 8.03 | – | – |
| app RSS after searches | 278.12 MiB | – | – |
| app peak RSS after searches | 278.12 MiB | – | – |
| app heap after searches | 309.23 MiB | – | – |
| app peak heap after searches | 330.30 MiB | – | – |
| engine RSS before import | – | 22.63 MiB | 65.24 MiB |
| engine peak RSS before import | – | 22.63 MiB | 65.24 MiB |
| import (sync): timed out after | – | 1200.00 s | – |
| import (sync): rows indexed by the timeout | – | 36500.00 | – |
| engine RSS after import (sync) | – | 425.11 MiB | – |
| engine peak RSS after import (sync) | – | 497.51 MiB | – |
| import (sync) failed with exit code | – | 1.00 | 1.00 |
| engine OOM-killed during import (sync) | – | – | 1.00 |

## Text workload, 99,000 rows

| Metric | lexicon | meilisearch | typesense |
| --- | ---: | ---: | ---: |
| app RSS before import | 15.20 MiB | 14.96 MiB | 14.94 MiB |
| app peak RSS before import | 15.20 MiB | 14.96 MiB | 14.94 MiB |
| app heap before import | 0.27 MiB | 0.27 MiB | 0.27 MiB |
| app peak heap before import | 0.53 MiB | 0.53 MiB | 0.53 MiB |
| import (queued): dispatch | 0.13 s | – | – |
| import (queued): until searchable | 4.05 s | – | – |
| import (queued): throughput | 24449.25 rows/s | – | – |
| import (queued): final compaction | 0.00 s | – | – |
| app RSS after import (queued) | 261.79 MiB | – | – |
| app peak RSS after import (queued) | 261.79 MiB | – | – |
| app heap after import (queued) | 85.02 MiB | – | – |
| app peak heap after import (queued) | 133.46 MiB | – | – |
| import (sync): until searchable | 3.58 s | – | 7.90 s |
| import (sync): throughput | 27679.76 rows/s | – | 12535.06 rows/s |
| import (sync): final compaction | 0.00 s | – | – |
| app RSS after import (sync) | 275.88 MiB | 24.83 MiB | 24.71 MiB |
| app peak RSS after import (sync) | 283.64 MiB | 25.15 MiB | 24.71 MiB |
| app heap after import (sync) | 84.64 MiB | 0.37 MiB | 0.44 MiB |
| app peak heap after import (sync) | 136.69 MiB | 2.85 MiB | 2.46 MiB |
| cold: first search | 310.46 ms | – | 58.65 ms |
| cold: process start to first result | 332.51 ms | – | 76.74 ms |
| cold: engine start to first result | 502.33 ms | – | 5568.50 ms |
| app RSS after first search | 128.24 MiB | – | 17.73 MiB |
| app peak RSS after first search | 128.24 MiB | – | 17.73 MiB |
| app heap after first search | 88.47 MiB | – | 0.41 MiB |
| app peak heap after first search | 89.18 MiB | – | 0.63 MiB |
| word: p50 | 0.99 ms | – | 0.68 ms |
| word: p95 | 1.83 ms | – | 3.36 ms |
| word: mean | 1.01 ms | – | 1.27 ms |
| word: hits per query | 8.03 | – | 7.70 |
| two words: p50 | 1.68 ms | – | 1.92 ms |
| two words: p95 | 3.04 ms | – | 7.71 ms |
| two words: mean | 2.06 ms | – | 2.87 ms |
| two words: hits per query | 3.61 | – | 5.56 |
| prefix (3 letters): p50 | 0.27 ms | – | 0.77 ms |
| prefix (3 letters): p95 | 0.80 ms | – | 3.00 ms |
| prefix (3 letters): mean | 0.35 ms | – | 1.32 ms |
| prefix (3 letters): hits per query | 9.93 | – | 9.82 |
| word + 2 filters: p50 | 1.02 ms | – | 2.41 ms |
| word + 2 filters: p95 | 1.90 ms | – | 4.92 ms |
| word + 2 filters: mean | 1.04 ms | – | 2.94 ms |
| word + 2 filters: hits per query | 7.29 | – | 7.08 |
| word + sort: p50 | 0.96 ms | – | 0.66 ms |
| word + sort: p95 | 1.90 ms | – | 2.99 ms |
| word + sort: mean | 1.00 ms | – | 1.10 ms |
| word + sort: hits per query | 8.03 | – | 7.74 |
| prefix + filter + sort: p50 | 0.35 ms | – | 1.09 ms |
| prefix + filter + sort: p95 | 1.29 ms | – | 2.54 ms |
| prefix + filter + sort: mean | 0.49 ms | – | 1.52 ms |
| prefix + filter + sort: hits per query | 9.92 | – | 9.88 |
| blank + filter + sort: p50 | 2.32 ms | – | 2.44 ms |
| blank + filter + sort: p95 | 2.48 ms | – | 3.76 ms |
| blank + filter + sort: mean | 2.33 ms | – | 2.88 ms |
| blank + filter + sort: hits per query | 10.00 | – | 10.00 |
| app RSS after searches | 128.75 MiB | – | 17.73 MiB |
| app peak RSS after searches | 128.75 MiB | – | 17.73 MiB |
| app heap after searches | 88.47 MiB | – | 0.42 MiB |
| app peak heap after searches | 89.32 MiB | – | 0.63 MiB |
| engine RSS before import | – | 23.26 MiB | 67.65 MiB |
| engine peak RSS before import | – | 23.26 MiB | 67.65 MiB |
| import (sync) failed with exit code | – | 1.00 | – |
| engine OOM-killed during import (sync) | – | 1.00 | – |
| engine RSS after import (sync) | – | – | 172.89 MiB |
| engine peak RSS after import (sync) | – | – | 172.89 MiB |
| engine RSS after first search | – | – | 165.23 MiB |
| engine peak RSS after first search | – | – | 165.26 MiB |
| engine RSS after searches | – | – | 201.16 MiB |
| engine peak RSS after searches | – | – | 201.16 MiB |
