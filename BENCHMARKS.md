# Lexicon benchmarks

These results compare Lexicon with Meilisearch and Typesense on the same workloads, through `laravel::search`, on one machine. `bench/run.sh` produced them, and [bench/README.md](bench/README.md) describes what each row measures and how to run the suite. Compare results only within this file: another machine or commit gives other numbers.

## Overview

99,000 documents. The application runs on 1 CPU with 512 MiB, which Lexicon shares, and each external engine runs in its own container with 1 CPU and 512 MiB. Their memory below is the application's plus the engine's.
Some columns use other limits, which the table under "How these were measured" lists.

| | Lexicon | Meilisearch | Typesense | Lexicon (1G) |
| --- | ---: | ---: | ---: | ---: |
| Import, text (sync) | 23,564 rows/s | timed out at 500 rows after 20 min | 13,524 rows/s | not run |
| Import, semantic (sync) | OOM at 512 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB | 8,942 rows/s |
| Import, semantic (queued) | OOM at 512 MiB | not run | not run | 8,197 rows/s |
| Word search, p50 | 1.18 ms | timed out at 500 rows after 20 min | 0.72 ms | not run |
| Filtered and sorted search, p50 | 0.40 ms | timed out at 500 rows after 20 min | 1.06 ms | not run |
| Semantic search, p50 | OOM at 512 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB | 5.06 ms |
| Hybrid search, p50 | OOM at 512 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB | 17.4 ms |
| Semantic recall@10 | OOM at 512 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB | 99.7% |
| Memory after searches, text | 143 MiB | timed out at 500 rows after 20 min | 216 MiB | not run |
| Memory after searches, semantic | OOM at 512 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB | 273 MiB |
| Peak memory, semantic import (sync) | OOM at 512 MiB | timed out at 36,500 rows after 20 min | OOM at 512 MiB | 592 MiB |
| Cold start to first result | 0.52 s | timed out at 500 rows after 20 min | 5.39 s | not run |

Lower is better except for import throughput and recall. Memory is resident memory (RSS). Cold start runs from starting the engine, or the application for Lexicon, to the first search result.

## How these were measured

- **Lexicon:** 0.2.1 at commit [`966f85a`](https://github.com/ryangjchandler/laravel-lexicon/commit/966f85a5f41db34ff298bd910aad744d72124b66)
- **Run:** 2026-12-10 22:18 UTC
- **Machine:** e2b.local; Intel(R) Xeon(R) Processor @ 2.60GHz, 8 CPUs, 16007 MiB of memory; Debian GNU/Linux 13 (trixie), kernel 6.1.190+
- **Tools:** rustc 1.100.1 (20ddd0171 2026-11-25); Docker 29.10.1
- **Data:** 99,000 documents and 100 queries from Qdrant's DBpedia dataset with OpenAI `text-embedding-3-small` embeddings

| Column | Engine | Application | Engine server | Imports | Import timeout |
| --- | --- | --- | --- | --- | --- |
| lexicon | lexicon 0.2.1 | 1 CPU, 512M | inside the application | queued sync | 1200 s |
| meilisearch | meilisearch 1.60.1 (`getmeili/meilisearch:v1.60.1`) | 1 CPU, 512M | 1 CPU, 512M | sync | 1200 s |
| typesense | typesense 30.1 (`typesense/typesense:30.1`) | 1 CPU, 512M | 1 CPU, 512M | sync | 1200 s |
| lexicon (1G) | lexicon 0.2.1 | 1 CPU, 1G | inside the application | queued sync | 1200 s |

## Full results

### Semantic workload, 99,000 rows

| Metric | lexicon | meilisearch | typesense | lexicon (1G) |
| --- | ---: | ---: | ---: | ---: |
| app RSS before import | 14.94 MiB | 14.58 MiB | 14.89 MiB | 15.24 MiB |
| app peak RSS before import | 14.94 MiB | 14.58 MiB | 14.89 MiB | 15.24 MiB |
| app heap before import | 0.27 MiB | 0.27 MiB | 0.27 MiB | 0.27 MiB |
| app peak heap before import | 0.53 MiB | 0.53 MiB | 0.53 MiB | 0.53 MiB |
| import (queued): dispatch | 0.20 s | – | – | 0.15 s |
| import (queued) failed with exit code | 137.00 | – | – | – |
| import (sync) failed with exit code | 137.00 | 1.00 | 1.00 | – |
| engine RSS before import | – | 22.31 MiB | 65.42 MiB | – |
| engine peak RSS before import | – | 22.31 MiB | 65.42 MiB | – |
| import (sync): timed out after | – | 1200.00 s | – | – |
| import (sync): rows indexed by the timeout | – | 36500.00 | – | – |
| app RSS after import (sync) | – | 146.64 MiB | – | 591.97 MiB |
| app peak RSS after import (sync) | – | 158.45 MiB | – | 591.97 MiB |
| app heap after import (sync) | – | 0.40 MiB | – | 229.09 MiB |
| app peak heap after import (sync) | – | 139.49 MiB | – | 417.36 MiB |
| engine RSS after import (sync) | – | 431.00 MiB | – | – |
| engine peak RSS after import (sync) | – | 496.88 MiB | – | – |
| engine OOM-killed during import (sync) | – | – | 1.00 | – |
| import (queued): until searchable | – | – | – | 12.08 s |
| import (queued): throughput | – | – | – | 8197.41 rows/s |
| import (queued): final compaction | – | – | – | 0.02 s |
| app RSS after import (queued) | – | – | – | 563.23 MiB |
| app peak RSS after import (queued) | – | – | – | 563.23 MiB |
| app heap after import (queued) | – | – | – | 239.05 MiB |
| app peak heap after import (queued) | – | – | – | 384.12 MiB |
| import (sync): until searchable | – | – | – | 11.07 s |
| import (sync): throughput | – | – | – | 8942.43 rows/s |
| import (sync): final compaction | – | – | – | 0.51 s |
| cold: first search | – | – | – | 931.07 ms |
| cold: process start to first result | – | – | – | 950.37 ms |
| cold: engine start to first result | – | – | – | 1149.43 ms |
| app RSS after first search | – | – | – | 270.27 MiB |
| app peak RSS after first search | – | – | – | 294.98 MiB |
| app heap after first search | – | – | – | 304.09 MiB |
| app peak heap after first search | – | – | – | 343.89 MiB |
| semantic: p50 | – | – | – | 5.06 ms |
| semantic: p95 | – | – | – | 5.35 ms |
| semantic: mean | – | – | – | 5.08 ms |
| semantic: hits per query | – | – | – | 10.00 |
| semantic: recall@10 | – | – | – | 99.70 % |
| semantic + filter: p50 | – | – | – | 5.14 ms |
| semantic + filter: p95 | – | – | – | 5.49 ms |
| semantic + filter: mean | – | – | – | 5.38 ms |
| semantic + filter: hits per query | – | – | – | 10.00 |
| semantic + filter: recall@10 | – | – | – | 99.80 % |
| semantic + min_similarity 0.4: p50 | – | – | – | 12.96 ms |
| semantic + min_similarity 0.4: p95 | – | – | – | 17.27 ms |
| semantic + min_similarity 0.4: mean | – | – | – | 13.45 ms |
| semantic + min_similarity 0.4: hits per query | – | – | – | 9.42 |
| hybrid: p50 | – | – | – | 17.42 ms |
| hybrid: p95 | – | – | – | 21.57 ms |
| hybrid: mean | – | – | – | 17.86 ms |
| hybrid: hits per query | – | – | – | 10.00 |
| text on the embedded index: p50 | – | – | – | 0.67 ms |
| text on the embedded index: p95 | – | – | – | 1.31 ms |
| text on the embedded index: mean | – | – | – | 0.69 ms |
| text on the embedded index: hits per query | – | – | – | 8.03 |
| app RSS after searches | – | – | – | 272.96 MiB |
| app peak RSS after searches | – | – | – | 294.98 MiB |
| app heap after searches | – | – | – | 304.09 MiB |
| app peak heap after searches | – | – | – | 343.89 MiB |

### Text workload, 99,000 rows

| Metric | lexicon | meilisearch | typesense |
| --- | ---: | ---: | ---: |
| app RSS before import | 15.10 MiB | 14.88 MiB | 14.92 MiB |
| app peak RSS before import | 15.10 MiB | 14.88 MiB | 14.92 MiB |
| app heap before import | 0.27 MiB | 0.27 MiB | 0.27 MiB |
| app peak heap before import | 0.53 MiB | 0.53 MiB | 0.53 MiB |
| import (queued): dispatch | 0.13 s | – | – |
| import (queued): until searchable | 4.56 s | – | – |
| import (queued): throughput | 21711.55 rows/s | – | – |
| import (queued): final compaction | 0.15 s | – | – |
| app RSS after import (queued) | 340.50 MiB | – | – |
| app peak RSS after import (queued) | 340.50 MiB | – | – |
| app heap after import (queued) | 96.11 MiB | – | – |
| app peak heap after import (queued) | 160.44 MiB | – | – |
| import (sync): until searchable | 4.20 s | – | 7.32 s |
| import (sync): throughput | 23563.80 rows/s | – | 13524.09 rows/s |
| import (sync): final compaction | 0.14 s | – | – |
| app RSS after import (sync) | 355.87 MiB | 25.15 MiB | 24.20 MiB |
| app peak RSS after import (sync) | 355.87 MiB | 25.15 MiB | 24.20 MiB |
| app heap after import (sync) | 96.32 MiB | 0.40 MiB | 0.44 MiB |
| app peak heap after import (sync) | 160.23 MiB | 2.82 MiB | 2.46 MiB |
| cold: first search | 360.29 ms | – | 44.16 ms |
| cold: process start to first result | 371.55 ms | – | 60.56 ms |
| cold: engine start to first result | 524.64 ms | – | 5392.29 ms |
| app RSS after first search | 142.09 MiB | – | 17.88 MiB |
| app peak RSS after first search | 142.09 MiB | – | 17.88 MiB |
| app heap after first search | 103.45 MiB | – | 0.41 MiB |
| app peak heap after first search | 104.15 MiB | – | 0.63 MiB |
| word: p50 | 1.18 ms | – | 0.72 ms |
| word: p95 | 2.18 ms | – | 3.20 ms |
| word: mean | 1.20 ms | – | 1.28 ms |
| word: hits per query | 8.03 | – | 7.68 |
| two words: p50 | 1.82 ms | – | 2.07 ms |
| two words: p95 | 3.27 ms | – | 7.34 ms |
| two words: mean | 1.76 ms | – | 2.94 ms |
| two words: hits per query | 3.61 | – | 5.57 |
| prefix (3 letters): p50 | 0.31 ms | – | 0.76 ms |
| prefix (3 letters): p95 | 0.87 ms | – | 2.19 ms |
| prefix (3 letters): mean | 0.38 ms | – | 1.17 ms |
| prefix (3 letters): hits per query | 9.93 | – | 9.86 |
| word + 2 filters: p50 | 1.10 ms | – | 2.54 ms |
| word + 2 filters: p95 | 2.03 ms | – | 5.10 ms |
| word + 2 filters: mean | 1.13 ms | – | 3.37 ms |
| word + 2 filters: hits per query | 7.29 | – | 7.06 |
| word + sort: p50 | 1.05 ms | – | 0.72 ms |
| word + sort: p95 | 1.87 ms | – | 3.19 ms |
| word + sort: mean | 1.09 ms | – | 1.19 ms |
| word + sort: hits per query | 8.03 | – | 7.73 |
| prefix + filter + sort: p50 | 0.40 ms | – | 1.06 ms |
| prefix + filter + sort: p95 | 1.36 ms | – | 3.04 ms |
| prefix + filter + sort: mean | 0.55 ms | – | 1.59 ms |
| prefix + filter + sort: hits per query | 9.92 | – | 9.89 |
| blank + filter + sort: p50 | 2.85 ms | – | 2.43 ms |
| blank + filter + sort: p95 | 3.12 ms | – | 3.51 ms |
| blank + filter + sort: mean | 2.77 ms | – | 2.93 ms |
| blank + filter + sort: hits per query | 10.00 | – | 10.00 |
| app RSS after searches | 142.66 MiB | – | 17.88 MiB |
| app peak RSS after searches | 142.66 MiB | – | 17.88 MiB |
| app heap after searches | 103.45 MiB | – | 0.42 MiB |
| app peak heap after searches | 104.29 MiB | – | 0.63 MiB |
| engine RSS before import | – | 23.70 MiB | 67.73 MiB |
| engine peak RSS before import | – | 23.70 MiB | 67.73 MiB |
| import (sync): timed out after | – | 1200.00 s | – |
| import (sync): rows indexed by the timeout | – | 500.00 | – |
| engine RSS after import (sync) | – | 507.79 MiB | 172.90 MiB |
| engine peak RSS after import (sync) | – | 507.79 MiB | 172.90 MiB |
| import (sync) failed with exit code | – | 1.00 | – |
| engine RSS after first search | – | – | 163.33 MiB |
| engine peak RSS after first search | – | – | 163.36 MiB |
| engine RSS after searches | – | – | 198.38 MiB |
| engine peak RSS after searches | – | – | 198.38 MiB |
