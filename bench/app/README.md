# Lexicon benchmark app

A small Laravel Rust app that times Lexicon's searches from inside the app. Deploy it three times, changing only environment variables, to compare Lexicon embedded in the app, through a Lexicon server over the network, and through an agent beside the app. Timing inside the app leaves out the round trip from your machine to the app, which would hide differences of a millisecond or less.

## The three setups

| Setup | Environment | What it shows |
| --- | --- | --- |
| Embedded | `LEXICON_DISK` naming an object storage disk, such as `s3` | No network, but each process holds the index |
| Server | `LEXICON_URL=http://<server>:7700` and `LEXICON_KEY` | What the network hop to a shared server costs |
| Server and agent | `LEXICON_UPSTREAM=http://<server>:7700` and `LEXICON_KEY`, started with `start.sh` | How much the agent's cache and local copies win back |

Run the server as a separate service on the same private network, in the same region, from a [release binary](https://github.com/ryangjchandler/laravel-lexicon/releases) or `server/Dockerfile`, with `LEXICON_STORAGE=s3://bucket/prefix`. Create the app's key with `lexicon-server create-key bench`. Give every setup the same instance size.

## Deploying

Build with `cargo build --release`, and run `./lexicon-bench-app migrate --force` on each deploy. The app needs:

```ini
APP_ENV=production
APP_KEY=base64:...            # ./lexicon-bench-app key:generate --show
DATABASE_URL=postgres://...    # SQLite also works for one process
CACHE_STORE=database
SEARCH_ENGINE=lexicon
SERVER_HOST=0.0.0.0
BENCH_TOKEN=a-long-random-token
```

For the agent setup, put `lexicon-server` in `bin/` during the build (`start.sh` shows the command) and start the app with `./start.sh`. It starts the agent on `127.0.0.1:7700` and points the app at it.

## Running it

Seed 100,000 documents, which also times the import into Lexicon:

```shell
./lexicon-bench-app bench:seed --rows 100000
```

Then time the searches. `report.sh` prints the results as a Markdown table:

```shell
./report.sh https://bench.example.com "$BENCH_TOKEN" 200 false
./report.sh https://bench.example.com "$BENCH_TOKEN" 200 true
```

| Parameter | Default | Meaning |
| --- | --- | --- |
| `runs` | `200` | How many times each search runs, after one warm-up run |
| `distinct` | `false` | Give each run different words. Through an agent, `false` measures its result cache and `true` measures its local copies, or the server while the copy loads |

`GET /api/bench` returns, for each search, p50, p99, and mean milliseconds and how many keys it found. With `LEXICON_URL` set, it also times the round trip to the server's `/health`, so you can separate the network's cost from the engine's. It reports the app's resident memory too, which holds the indexes in embedded mode.

For behavior under load, point a load generator at `GET /api/search?q=rust42`, at a few concurrency levels:

```shell
oha -z 30s -c 32 -H "Authorization: Bearer $BENCH_TOKEN" "https://bench.example.com/api/search?q=rust42"
```

Both routes answer 403 without `BENCH_TOKEN` as a bearer token.

## Making the numbers fair

- Run each setup a few times, and seed once per index rather than per run.
- With several replicas, embedded mode holds the index once per replica, while the server holds it once. Compare memory across every replica.
- To measure a cold start, restart the server and time the first `/api/bench` call with `runs=1`.

## Locally

```shell
cp .env.example .env
cargo build --release
./target/release/lexicon-bench-app key:generate --show   # paste into APP_KEY
./target/release/lexicon-bench-app migrate --force
./target/release/lexicon-bench-app bench:seed --rows 20000
SERVER_PORT=8010 ./target/release/lexicon-bench-app
./report.sh http://127.0.0.1:8010 change-me
```
