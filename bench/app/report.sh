#!/bin/sh
# Prints /api/bench as a Markdown table: ./report.sh https://app.example.com TOKEN [RUNS] [DISTINCT]
set -e
curl -sf -H "Authorization: Bearer $2" "$1/api/bench?runs=${3:-200}&distinct=${4:-false}" | jq -r '
  "**\(.mode)**\(if .server then " via \(.server)" else "" end), \(.documents) documents, \(.runs) runs\(if .distinct then ", distinct terms" else "" end)",
  (if .health_round_trip then "Round trip to /health: p50 \(.health_round_trip.p50_ms) ms, p99 \(.health_round_trip.p99_ms) ms" else empty end),
  "App memory: \((.app_resident_bytes // 0) / 1048576 | floor) MiB",
  "",
  "| Search | p50 ms | p99 ms | Hits |",
  "| --- | ---: | ---: | ---: |",
  (.searches[] | "| \(.name) | \(.p50_ms) | \(.p99_ms) | \(.hits) |")'
