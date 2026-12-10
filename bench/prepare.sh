#!/usr/bin/env bash
#
# Downloads Qdrant's DBpedia dataset with 100,000 OpenAI text-embedding-3-small embeddings
# (about 1.6 GB) and converts it into bench/data/dbpedia. Needs curl and uv.

set -euo pipefail

bench="$(cd "$(dirname "$0")" && pwd)"
data="$bench/data/dbpedia"
url="https://huggingface.co/datasets/Qdrant/dbpedia-entities-openai3-text-embedding-3-small-1536-100K/resolve/main/data"

mkdir -p "$data/parquet"
for i in 0 1 2 3; do
    shard="$data/parquet/train-0000$i-of-00004.parquet"
    [ -s "$shard" ] || curl -fsSL -o "$shard" "$url/train-0000$i-of-00004.parquet" &
done
wait

uv run --quiet --no-project --with pyarrow --with numpy \
    python -I "$bench/prepare.py" "$data" "$data"/parquet/*.parquet
