#!/usr/bin/env bash
#
# Runs the benchmark workloads against each engine on equal terms and prints the results as
# Markdown tables.
#
#   bench/run.sh                         # every engine
#   bench/run.sh lexicon meilisearch     # some engines
#   ROWS=10000 WORKLOADS=text bench/run.sh lexicon
#
#   # Add Lexicon with 1 GiB to an earlier run's results:
#   BENCH_WORK=bench/data/runs/... APP_MEMORY=1G LABEL=1G WORKLOADS=semantic bench/run.sh lexicon
#
# The application process gets APP_CPU and APP_MEMORY, like one Laravel Cloud instance, and an
# external engine runs in a Docker container with ENGINE_CPU and ENGINE_MEMORY, like a search
# instance beside it. Lexicon runs inside the application, so it gets only the application's
# limits. Needs Docker, systemd-run, and sudo.
#
# Settings, with their defaults:
#
#   ROWS=99000             documents to index, at most 99,000
#   QUERIES=100            queries per workload, from held-out rows
#   WORKLOADS="text semantic"
#   IMPORTS="queued sync"  import modes; the search phase runs after the last one
#   APP_CPU= APP_MEMORY=512M          the CPU next to last
#   ENGINE_CPU= ENGINE_MEMORY=512M    the last CPU
#   DROP_CACHES=1          drop the page cache before each cold start
#   LABEL=                 added to each engine's column, such as `lexicon (1G)`
#   BENCH_WORK=            an earlier run's directory, to add to its results
#   BENCHMARKS=            a file to copy the report to, such as BENCHMARKS.md
#   BENCH_TIMEOUT=1200     seconds an import may take before it counts as timed out
#   BENCH_MACHINE=         a name for the machine in the results, such as `GitHub Actions`
#   MEILISEARCH_IMAGE=getmeili/meilisearch:v1.60.1
#   TYPESENSE_IMAGE=typesense/typesense:30.1

set -uo pipefail

bench="$(cd "$(dirname "$0")" && pwd)"
repo="$(dirname "$bench")"

ROWS="${ROWS:-99000}"
QUERIES="${QUERIES:-100}"
WORKLOADS="${WORKLOADS:-text semantic}"
IMPORTS="${IMPORTS:-queued sync}"
# The last two CPUs, so the application and the engine each have one to themselves...
cpus="$(nproc)"
APP_CPU="${APP_CPU:-$((cpus - 2))}"
APP_MEMORY="${APP_MEMORY:-512M}"
ENGINE_CPU="${ENGINE_CPU:-$((cpus - 1))}"
ENGINE_MEMORY="${ENGINE_MEMORY:-512M}"
DROP_CACHES="${DROP_CACHES:-1}"
MEILISEARCH_IMAGE="${MEILISEARCH_IMAGE:-getmeili/meilisearch:v1.60.1}"
TYPESENSE_IMAGE="${TYPESENSE_IMAGE:-typesense/typesense:30.1}"
[ $# -gt 0 ] || set -- lexicon meilisearch typesense
engines=("$@")

# Every result names the Lexicon commit it measured: HEAD, with `-dirty` when Lexicon's files
# differ from it. A run's directory holds one commit's results, so the report never mixes two.
cd "$repo" || exit 1
commit="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
[ -z "$(git status --porcelain -- . ':!bench' ':!BENCHMARKS.md' 2>/dev/null)" ] || commit="$commit-dirty"
export BENCH_COMMIT="$commit"

export BENCH_DATA="$bench/data/dbpedia"
export BENCH_WORK="${BENCH_WORK:-$bench/data/runs/$(date +%Y%m%d-%H%M%S)-$ROWS}"
export BENCH_ROWS="$ROWS" BENCH_QUERIES="$QUERIES"
export MEILISEARCH_HOST="http://172.30.0.10:7700"
export TYPESENSE_HOST=172.30.0.11 TYPESENSE_PORT=8108 TYPESENSE_PROTOCOL=http TYPESENSE_API_KEY=bench
binary="$repo/target/release/lexicon-bench"

step() { printf '\n==> %s\n' "$*" >&2; }

# Records a failure in the results, so the report shows it beside the measurements.
failed() {
    jq -cn --arg commit "$BENCH_COMMIT" --arg engine "$BENCH_LABEL" --arg workload "$BENCH_WORKLOAD" \
        --argjson rows "$ROWS" --arg metric "$1" --argjson value "$2" \
        '{commit: $commit, engine: $engine, workload: $workload, rows: $rows, metric: $metric,
          value: $value, unit: ""}' >>"$BENCH_WORK/results.jsonl"
    printf '    %s\n' "$1" >&2
}

# Runs the benchmark binary with the application's CPU and memory limits. When an external
# engine's container stops, such as when it runs out of memory, it stops the binary too, rather
# than leave queued jobs retrying against it, and it stops a phase that runs over BENCH_TIMEOUT.
limited() {
    # Some sudo configurations ignore --preserve-env, so the settings pass through `env`...
    local settings
    mapfile -t settings < <(env | grep -E '^(BENCH_|MEILISEARCH_|TYPESENSE_|MALLOC_|PATH=|HOME=)')
    sudo env "${settings[@]}" systemd-run --scope --quiet --uid="$(id -u)" --gid="$(id -g)" \
        -p MemoryMax="$APP_MEMORY" -p MemorySwapMax=0 -p AllowedCPUs="$APP_CPU" \
        -- "$binary" "$@" &
    local driver=$! deadline=$((SECONDS + ${BENCH_TIMEOUT:-1200} + 60))
    while kill -0 "$driver" 2>/dev/null; do
        if [ "$SECONDS" -gt "$deadline" ]; then
            failed "$1 timed out after" "${BENCH_TIMEOUT:-1200}"
            deadline=$((SECONDS + 3600))
            pkill -x lexicon-bench
        elif [ "$BENCH_ENGINE" != lexicon ] &&
            [ "$(docker inspect -f '{{.State.Running}}' "$(container "$BENCH_ENGINE")" 2>/dev/null)" != true ]; then
            pkill -x lexicon-bench
        fi
        sleep 1
    done
    wait "$driver"
}

drop_caches() {
    [ "$DROP_CACHES" = 1 ] && { sync; echo 3 | sudo tee /proc/sys/vm/drop_caches >/dev/null 2>&1; }
    true
}

container() { echo "lexicon-bench-$1"; }

health_url() {
    case "$1" in
    meilisearch) echo "$MEILISEARCH_HOST/health" ;;
    typesense) echo "http://$TYPESENSE_HOST:$TYPESENSE_PORT/health" ;;
    esac
}

wait_healthy() {
    for _ in $(seq 1 600); do
        curl -fsS -m 1 "$(health_url "$1")" >/dev/null 2>&1 && return 0
        sleep 0.05
    done
    return 1
}

# The engine's server process, for its memory: the container's main process, or its child under
# an init such as tini.
server_pid() {
    local pid child
    pid="$(docker inspect -f '{{.State.Pid}}' "$(container "$1")")"
    child="$(pgrep -P "$pid" | head -1)"
    echo "${child:-$pid}"
}

start_engine() {
    local name
    name="$(container "$1")"
    docker rm -f "$name" >/dev/null 2>&1
    docker volume rm "$name" >/dev/null 2>&1
    local limits=(--network lexicon-bench --cpuset-cpus "$ENGINE_CPU" --memory "$ENGINE_MEMORY"
        --memory-swap "$ENGINE_MEMORY" -v "$name:/data")
    case "$1" in
    meilisearch)
        # Meilisearch sizes its indexing memory from the host's memory rather than the
        # container's limit, so it thrashes unless told to stay within half the limit...
        docker run -d --name "$name" --ip 172.30.0.10 "${limits[@]}" -e MEILI_NO_ANALYTICS=true \
            -e MEILI_MAX_INDEXING_MEMORY="$(($(numfmt --from=iec "$ENGINE_MEMORY") / 2))" \
            -e MEILI_DB_PATH=/data/data.ms -e MEILI_DUMP_DIR=/data/dumps -e MEILI_SNAPSHOT_DIR=/data/snapshots \
            "$MEILISEARCH_IMAGE" >/dev/null
        ;;
    typesense)
        docker run -d --name "$name" --ip 172.30.0.11 "${limits[@]}" "$TYPESENSE_IMAGE" \
            --data-dir /data --api-key "$TYPESENSE_API_KEY" >/dev/null
        ;;
    esac
    wait_healthy "$1"
}

# Records whether the engine's container ran out of memory during `phase`.
check_engine() {
    local name
    name="$(container "$1")"
    if [ "$(docker inspect -f '{{.State.OOMKilled}}' "$name" 2>/dev/null)" = true ]; then
        failed "engine OOM-killed during $2" 1
    fi
}

stop_engine() {
    docker rm -f "$(container "$1")" >/dev/null 2>&1
    docker volume rm "$(container "$1")" >/dev/null 2>&1
}

[ -s "$BENCH_DATA/vectors.f32" ] || "$bench/prepare.sh" || exit 1
step "Building"
cargo build --release --quiet -p lexicon-bench --manifest-path "$repo/Cargo.toml" || exit 1
mkdir -p "$BENCH_WORK"
BENCH_WORK="$(cd "$BENCH_WORK" && pwd)"
docker network inspect lexicon-bench >/dev/null 2>&1 ||
    docker network create --subnet 172.30.0.0/24 lexicon-bench >/dev/null

# What the run measures, for the report: the commit, the machine, and each engine's version.
if [ -s "$BENCH_WORK/run.json" ]; then
    previous="$(jq -r .lexicon.commit "$BENCH_WORK/run.json")"
    if [ "$previous" != "$BENCH_COMMIT" ]; then
        echo "$BENCH_WORK measured Lexicon $previous, not $BENCH_COMMIT; start a new run" >&2
        exit 1
    fi
else
    repository="${GITHUB_REPOSITORY:-$(git remote get-url origin 2>/dev/null | sed -E 's#^.*github\.com[:/]##; s#\.git$##')}"
    jq -n \
        --arg repository "$repository" \
        --arg commit "$BENCH_COMMIT" \
        --arg version "$(sed -nE 's/^version = "(.*)"/\1/p' "$repo/Cargo.toml" | head -1)" \
        --arg started "$(date -u '+%Y-%m-%d %H:%M UTC')" \
        --argjson rows "$ROWS" --argjson queries "$QUERIES" \
        --arg host "${BENCH_MACHINE:-$(hostname)}" \
        --arg cpu "$(sed -nE 's/^model name\s*: //p' /proc/cpuinfo | head -1)" \
        --argjson cpus "$(nproc)" \
        --argjson memory "$(($(sed -nE 's/^MemTotal: *([0-9]+) kB/\1/p' /proc/meminfo) / 1024))" \
        --arg os "$(. /etc/os-release && echo "$PRETTY_NAME")" \
        --arg kernel "$(uname -r)" \
        --arg rustc "$(rustc --version)" \
        --arg docker "$(docker version -f '{{.Server.Version}}' 2>/dev/null || echo unknown)" \
        '{repository: (if $repository == "" then null else $repository end),
          lexicon: {commit: $commit, version: $version}, started: $started, rows: $rows,
          queries: $queries, engines: {},
          machine: {host: $host, cpu: $cpu, cpus: $cpus, memory_mib: $memory, os: $os,
                    kernel: $kernel, rustc: $rustc, docker: $docker}}' >"$BENCH_WORK/run.json"
fi

# Records an engine column's version and limits in run.json.
describe() {
    local version image="" server=null
    case "$BENCH_ENGINE" in
    lexicon) version="$(jq -r .lexicon.version "$BENCH_WORK/run.json")" ;;
    meilisearch)
        version="$(curl -fsS -m 5 "$MEILISEARCH_HOST/version" | jq -r .pkgVersion)"
        image="$MEILISEARCH_IMAGE"
        ;;
    typesense)
        version="$(curl -fsS -m 5 -H "X-TYPESENSE-API-KEY: $TYPESENSE_API_KEY" \
            "http://$TYPESENSE_HOST:$TYPESENSE_PORT/debug" | jq -r .version)"
        image="$TYPESENSE_IMAGE"
        ;;
    esac
    [ "$BENCH_ENGINE" = lexicon ] || server="\"1 CPU, $ENGINE_MEMORY\""
    jq --arg label "$BENCH_LABEL" --arg engine "$BENCH_ENGINE" --arg version "${version:-unknown}" \
        --arg image "$image" --arg app "1 CPU, $APP_MEMORY" --argjson server "$server" \
        --arg imports "$IMPORTS" --argjson timeout "${BENCH_TIMEOUT:-1200}" \
        '.engines[$label] = {engine: $engine, version: $version,
          image: (if $image == "" then null else $image end), app: $app, server: $server,
          imports: $imports, timeout: $timeout}' \
        "$BENCH_WORK/run.json" >"$BENCH_WORK/run.json.new" && mv "$BENCH_WORK/run.json.new" "$BENCH_WORK/run.json"
}

if [ ! -s "$BENCH_WORK/database.sqlite" ]; then
    step "Seeding $ROWS rows into $BENCH_WORK"
    "$binary" seed || exit 1
fi
if [[ " $WORKLOADS " == *" semantic "* && ! -s "$BENCH_WORK/truth-$ROWS.json" ]]; then
    step "Computing exact nearest neighbors"
    "$binary" truth || exit 1
fi

for engine in "${engines[@]}"; do
    export BENCH_ENGINE="$engine" BENCH_LABEL="$engine${LABEL:+ ($LABEL)}"
    described=false
    for workload in $WORKLOADS; do
        export BENCH_WORKLOAD="$workload"
        for mode in $IMPORTS; do
            step "$engine, $workload: $mode import"
            export BENCH_QUEUED=$([ "$mode" = queued ] && echo true || echo false)
            unset BENCH_SERVER_PID
            if [ "$engine" = lexicon ]; then
                rm -rf "$BENCH_WORK/lexicon"
            else
                start_engine "$engine" || { failed "engine didn't start" 1; continue; }
                export BENCH_SERVER_PID="$(server_pid "$engine")"
            fi
            [ "$described" = true ] || { describe; described=true; }
            limited import
            code=$?
            [ "$code" = 0 ] || failed "import ($mode) failed with exit code" "$code"
            [ "$engine" = lexicon ] || check_engine "$engine" "import ($mode)"
        done
        [ "${code:-1}" = 0 ] || { [ "$engine" = lexicon ] || stop_engine "$engine"; continue; }

        step "$engine, $workload: search"
        unset BENCH_SERVER_PID
        drop_caches
        export BENCH_COLD_SINCE="$(date +%s%3N)"
        if [ "$engine" != lexicon ]; then
            docker restart "$(container "$engine")" >/dev/null && wait_healthy "$engine" ||
                failed "engine didn't restart" 1
            export BENCH_SERVER_PID="$(server_pid "$engine")"
        fi
        limited search
        code=$?
        [ "$code" = 0 ] || failed "search failed with exit code" "$code"
        unset BENCH_COLD_SINCE
        [ "$engine" = lexicon ] || { check_engine "$engine" search; stop_engine "$engine"; }
    done
done

step "Results in $BENCH_WORK"
"$binary" report | tee "$BENCH_WORK/results.md"
# A run where no engine finished an import measured nothing, so it fails rather than publish...
if ! grep -q 'until searchable' "$BENCH_WORK/results.jsonl"; then
    echo "No engine finished an import; see the failures above" >&2
    exit 1
fi
[ -z "${BENCHMARKS:-}" ] || cp "$BENCH_WORK/results.md" "$BENCHMARKS"
