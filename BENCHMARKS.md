# Lexicon benchmarks

These results compare Lexicon with Meilisearch and Typesense on the same workloads, through `laravel::search`, on one machine. `bench/run.sh` produced them, and [bench/README.md](bench/README.md) describes what each row measures and how to run the suite. Compare results only within this file: another machine or commit gives other numbers.

## Overview

99,000 documents. The application runs on 1 CPU with 512 MiB, which Lexicon shares, and each external engine runs in its own container with 1 CPU and 512 MiB. Their memory below is the application's plus the engine's.

| | Lexicon | Meilisearch | Typesense |
| --- | ---: | ---: | ---: |
| Import, text (sync) | 25,988 rows/s | OOM at 512 MiB | 14,535 rows/s |
| Import, semantic (sync) | 9,426 rows/s | timed out at 36,500 rows after 20 min | OOM at 512 MiB |
| Import, semantic (queued) | 8,298 rows/s | timed out at 36,500 rows after 20 min | OOM at 512 MiB |
| Word search, p50 | 0.86 ms | OOM at 512 MiB | 0.66 ms |
| Filtered and sorted search, p50 | 0.34 ms | OOM at 512 MiB | 1.00 ms |
| Semantic search, p50 | 5.24 ms | timed out at 36,500 rows after 20 min | OOM at 512 MiB |
| Hybrid search, p50 | 17.8 ms | timed out at 36,500 rows after 20 min | OOM at 512 MiB |
| Semantic recall@10 | 99.7% | timed out at 36,500 rows after 20 min | OOM at 512 MiB |
| Memory after searches, text | 137 MiB | OOM at 512 MiB | 220 MiB |
| Memory after searches, semantic | 306 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB |
| Peak memory, semantic import (sync) | 471 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB |
| Cold start to first result | 0.43 s | OOM at 512 MiB | 5.44 s |

Lower is better except for import throughput and recall. Memory is resident memory (RSS). Cold start runs from starting the engine, or the application for Lexicon, to the first search result.

## How these were measured

- **Lexicon:** 0.2.1 at commit [`f12ef04`](https://github.com/ryangjchandler/laravel-lexicon/commit/f12ef04b738229daf79f70d04298a1dfbe9531db)
- **Run:** 2026-12-11 09:07 UTC
- **Machine:** Amp orb (E2B), 8 vCPU; Intel(R) Xeon(R) Processor @ 2.60GHz, 8 CPUs, 16007 MiB of memory; Debian GNU/Linux 13 (trixie), kernel 6.1.190+
- **Tools:** rustc 1.100.1 (20ddd0171 2026-11-25); Docker 29.10.1
- **Data:** 99,000 documents and 100 queries from Qdrant's DBpedia dataset with OpenAI `text-embedding-3-small` embeddings

| Column | Engine | Application | Engine server | Imports | Import timeout |
| --- | --- | --- | --- | --- | --- |
| lexicon | lexicon 0.2.1 | 1 CPU, 512M | inside the application | queued sync | 1200 s |
| meilisearch | meilisearch 1.60.1 (`getmeili/meilisearch:v1.60.1`) | 1 CPU, 512M | 1 CPU, 512M | queued sync | 1200 s |
| typesense | typesense 30.1 (`typesense/typesense:30.1`) | 1 CPU, 512M | 1 CPU, 512M | queued sync | 1200 s |

## Full results

### Semantic workload, 99,000 rows

| Metric | lexicon | meilisearch | typesense |
| --- | ---: | ---: | ---: |
| app RSS before import | 15.34 MiB | 15.23 MiB | 15.23 MiB |
| app peak RSS before import | 15.34 MiB | 15.23 MiB | 15.23 MiB |
| app heap before import | 0.27 MiB | 0.27 MiB | 0.27 MiB |
| app peak heap before import | 0.53 MiB | 0.53 MiB | 0.53 MiB |
| import (queued): dispatch | 0.17 s | 0.14 s | 0.18 s |
| import (queued): until searchable | 11.93 s | – | – |
| import (queued): throughput | 8298.20 rows/s | – | – |
| import (queued): final compaction | 0.30 s | – | – |
| app RSS after import (queued) | 345.74 MiB | 165.52 MiB | – |
| app peak RSS after import (queued) | 493.80 MiB | 180.29 MiB | – |
| app heap after import (queued) | 243.00 MiB | 0.51 MiB | – |
| app peak heap after import (queued) | 398.79 MiB | 139.73 MiB | – |
| import (sync): until searchable | 10.50 s | – | – |
| import (sync): throughput | 9425.87 rows/s | – | – |
| import (sync): final compaction | 0.33 s | – | – |
| app RSS after import (sync) | 343.81 MiB | 147.57 MiB | – |
| app peak RSS after import (sync) | 471.13 MiB | 159.45 MiB | – |
| app heap after import (sync) | 246.84 MiB | 0.43 MiB | – |
| app peak heap after import (sync) | 349.59 MiB | 139.51 MiB | – |
| cold: first search | 972.24 ms | – | – |
| cold: process start to first result | 982.59 ms | – | – |
| cold: engine start to first result | 1067.87 ms | – | – |
| app RSS after first search | 303.41 MiB | – | – |
| app peak RSS after first search | 373.01 MiB | – | – |
| app heap after first search | 305.32 MiB | – | – |
| app peak heap after first search | 327.99 MiB | – | – |
| semantic: p50 | 5.24 ms | – | – |
| semantic: p95 | 5.41 ms | – | – |
| semantic: mean | 5.25 ms | – | – |
| semantic: hits per query | 10.00 | – | – |
| semantic: recall@10 | 99.70 % | – | – |
| semantic + filter: p50 | 5.29 ms | – | – |
| semantic + filter: p95 | 5.45 ms | – | – |
| semantic + filter: mean | 5.30 ms | – | – |
| semantic + filter: hits per query | 10.00 | – | – |
| semantic + filter: recall@10 | 99.80 % | – | – |
| semantic + min_similarity 0.4: p50 | 8.90 ms | – | – |
| semantic + min_similarity 0.4: p95 | 9.27 ms | – | – |
| semantic + min_similarity 0.4: mean | 8.94 ms | – | – |
| semantic + min_similarity 0.4: hits per query | 9.42 | – | – |
| hybrid: p50 | 17.85 ms | – | – |
| hybrid: p95 | 22.55 ms | – | – |
| hybrid: mean | 18.36 ms | – | – |
| hybrid: hits per query | 10.00 | – | – |
| text on the embedded index: p50 | 0.80 ms | – | – |
| text on the embedded index: p95 | 1.44 ms | – | – |
| text on the embedded index: mean | 0.82 ms | – | – |
| text on the embedded index: hits per query | 8.03 | – | – |
| app RSS after searches | 305.78 MiB | – | – |
| app peak RSS after searches | 373.01 MiB | – | – |
| app heap after searches | 305.32 MiB | – | – |
| app peak heap after searches | 327.99 MiB | – | – |
| engine RSS before import | – | 21.94 MiB | 65.57 MiB |
| engine peak RSS before import | – | 21.94 MiB | 65.58 MiB |
| import (queued): timed out after | – | 1200.00 s | – |
| import (queued): rows indexed by the timeout | – | 36500.00 | – |
| engine RSS after import (queued) | – | 428.93 MiB | – |
| engine peak RSS after import (queued) | – | 499.10 MiB | – |
| import (queued) failed with exit code | – | 1.00 | 143.00 |
| import (sync): timed out after | – | 1200.00 s | – |
| import (sync): rows indexed by the timeout | – | 36500.00 | – |
| engine RSS after import (sync) | – | 440.98 MiB | – |
| engine peak RSS after import (sync) | – | 503.96 MiB | – |
| import (sync) failed with exit code | – | 1.00 | 1.00 |
| engine OOM-killed during import (queued) | – | – | 1.00 |
| engine OOM-killed during import (sync) | – | – | 1.00 |

### Text workload, 99,000 rows

| Metric | lexicon | meilisearch | typesense |
| --- | ---: | ---: | ---: |
| app RSS before import | 15.10 MiB | 15.03 MiB | 15.01 MiB |
| app peak RSS before import | 15.10 MiB | 15.03 MiB | 15.01 MiB |
| app heap before import | 0.27 MiB | 0.27 MiB | 0.27 MiB |
| app peak heap before import | 0.53 MiB | 0.53 MiB | 0.53 MiB |
| import (queued): dispatch | 0.13 s | 0.16 s | 0.13 s |
| import (queued): until searchable | 4.28 s | – | 7.13 s |
| import (queued): throughput | 23106.92 rows/s | – | 13884.96 rows/s |
| import (queued): final compaction | 0.13 s | – | – |
| app RSS after import (queued) | 200.10 MiB | 26.99 MiB | 26.73 MiB |
| app peak RSS after import (queued) | 246.59 MiB | 26.99 MiB | 26.82 MiB |
| app heap after import (queued) | 96.11 MiB | 0.51 MiB | 0.84 MiB |
| app peak heap after import (queued) | 157.36 MiB | 3.08 MiB | 2.70 MiB |
| import (sync): until searchable | 3.81 s | – | 6.81 s |
| import (sync): throughput | 25988.26 rows/s | – | 14535.34 rows/s |
| import (sync): final compaction | 0.11 s | – | – |
| app RSS after import (sync) | 263.99 MiB | 25.21 MiB | 24.69 MiB |
| app peak RSS after import (sync) | 278.86 MiB | 25.21 MiB | 24.69 MiB |
| app heap after import (sync) | 97.34 MiB | 0.37 MiB | 0.44 MiB |
| app peak heap after import (sync) | 164.70 MiB | 2.85 MiB | 2.46 MiB |
| cold: first search | 341.98 ms | – | 45.18 ms |
| cold: process start to first result | 354.02 ms | – | 62.58 ms |
| cold: engine start to first result | 433.54 ms | – | 5436.64 ms |
| app RSS after first search | 136.02 MiB | – | 17.61 MiB |
| app peak RSS after first search | 136.02 MiB | – | 17.61 MiB |
| app heap after first search | 104.96 MiB | – | 0.41 MiB |
| app peak heap after first search | 105.66 MiB | – | 0.63 MiB |
| word: p50 | 0.86 ms | – | 0.66 ms |
| word: p95 | 1.61 ms | – | 3.34 ms |
| word: mean | 0.87 ms | – | 1.23 ms |
| word: hits per query | 8.03 | – | 7.66 |
| two words: p50 | 1.32 ms | – | 1.92 ms |
| two words: p95 | 2.41 ms | – | 7.13 ms |
| two words: mean | 1.32 ms | – | 2.84 ms |
| two words: hits per query | 3.61 | – | 5.58 |
| prefix (3 letters): p50 | 0.26 ms | – | 0.69 ms |
| prefix (3 letters): p95 | 0.76 ms | – | 1.80 ms |
| prefix (3 letters): mean | 0.33 ms | – | 1.21 ms |
| prefix (3 letters): hits per query | 9.93 | – | 9.87 |
| word + 2 filters: p50 | 0.83 ms | – | 2.34 ms |
| word + 2 filters: p95 | 1.69 ms | – | 4.66 ms |
| word + 2 filters: mean | 0.88 ms | – | 2.87 ms |
| word + 2 filters: hits per query | 7.29 | – | 7.05 |
| word + sort: p50 | 0.82 ms | – | 0.78 ms |
| word + sort: p95 | 1.67 ms | – | 3.08 ms |
| word + sort: mean | 0.87 ms | – | 1.27 ms |
| word + sort: hits per query | 8.03 | – | 7.75 |
| prefix + filter + sort: p50 | 0.34 ms | – | 1.00 ms |
| prefix + filter + sort: p95 | 1.11 ms | – | 2.14 ms |
| prefix + filter + sort: mean | 0.45 ms | – | 1.18 ms |
| prefix + filter + sort: hits per query | 9.92 | – | 9.89 |
| blank + filter + sort: p50 | 2.51 ms | – | 2.25 ms |
| blank + filter + sort: p95 | 2.79 ms | – | 2.45 ms |
| blank + filter + sort: mean | 2.49 ms | – | 2.46 ms |
| blank + filter + sort: hits per query | 10.00 | – | 10.00 |
| app RSS after searches | 136.82 MiB | – | 17.61 MiB |
| app peak RSS after searches | 136.82 MiB | – | 17.61 MiB |
| app heap after searches | 104.96 MiB | – | 0.42 MiB |
| app peak heap after searches | 105.81 MiB | – | 0.63 MiB |
| engine RSS before import | – | 22.64 MiB | 67.46 MiB |
| engine peak RSS before import | – | 22.64 MiB | 67.47 MiB |
| import (queued): timed out after | – | 1200.00 s | – |
| import (queued): rows indexed by the timeout | – | 500.00 | – |
| engine RSS after import (queued) | – | 506.61 MiB | 172.42 MiB |
| engine peak RSS after import (queued) | – | 506.61 MiB | 172.42 MiB |
| import (queued) failed with exit code | – | 1.00 | – |
| import (sync) failed with exit code | – | 1.00 | – |
| engine OOM-killed during import (sync) | – | 1.00 | – |
| engine RSS after import (sync) | – | – | 173.91 MiB |
| engine peak RSS after import (sync) | – | – | 173.91 MiB |
| engine RSS after first search | – | – | 166.79 MiB |
| engine peak RSS after first search | – | – | 166.82 MiB |
| engine RSS after searches | – | – | 202.06 MiB |
| engine peak RSS after searches | – | – | 202.06 MiB |
