# Converts Qdrant's DBpedia text-embedding-3-small parquet shards into the two files the
# benchmark reads, in row order:
#
# - documents.jsonl: one {"title": ..., "text": ...} object per line.
# - vectors.f32: every row's 1,536-dimension embedding as little-endian float32, back to back.
#
# Usage: python -I prepare.py OUT_DIR SHARD.parquet...

import json
import os
import sys

import numpy as np
import pyarrow.parquet as pq

EMBEDDING = "text-embedding-3-small-1536-embedding"

out, shards = sys.argv[1], sys.argv[2:]
rows = 0
with open(os.path.join(out, "documents.jsonl"), "w") as documents, open(
    os.path.join(out, "vectors.f32"), "wb"
) as vectors:
    for shard in shards:
        table = pq.read_table(shard, columns=["title", "text", EMBEDDING])
        for title, text in zip(table.column("title").to_pylist(), table.column("text").to_pylist()):
            documents.write(json.dumps({"title": title or "", "text": text or ""}) + "\n")
        embeddings = table.column(EMBEDDING).combine_chunks()
        flat = np.asarray(embeddings.flatten().to_numpy(zero_copy_only=False), dtype="<f4")
        if flat.size != len(embeddings) * 1536:
            sys.exit(f"{shard}: expected 1,536 dimensions per row")
        vectors.write(flat.tobytes())
        rows += len(embeddings)

print(f"wrote {rows} rows to {out}")
