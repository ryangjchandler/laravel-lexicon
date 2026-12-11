# laravel-lexicon

A Laravel Rust package: a library crate that an application installs with `cargo add laravel-lexicon` and activates by adding `laravel_lexicon::LexiconServiceProvider` in its `src/app.rs`. The package guide is https://laravel.com/rust/docs/packages. The framework's docs for the exact version this crate uses are in Cargo's registry at `~/.cargo/registry/src/*/laravel-rust-<version>/docs/`; read those instead of answering from memory, because the framework is young and changes between minor versions.

## Layout

The repository is a Cargo workspace. `engine/` is `lexicon-engine`, the search engine itself: its in-memory indexes, segment format, and refresh and compaction, behind its own `Storage` and `Host` traits and query types, with no dependency on `laravel-rust`, so adapters for other frameworks can reuse it. Put search behavior there, with its tests in `engine/tests/`. The root crate is `laravel-lexicon`, the Laravel Rust adapter: it maps `laravel::search` onto the engine and holds everything that needs the framework. `server/` is `lexicon-server`, an unpublished HTTP server around the engine that stores indexes on object storage, for applications in other languages; its API tests are in `server/tests/`. `bench/` is the unpublished benchmark suite.

`src/` follows the layout of a Laravel Rust application, so put each kind of code where an application would:

- `src/lib.rs`: only `mod` declarations and the public exports. Declare every new module here; Rust silently skips a file no `mod` line names, so `discover` never sees its commands, services, or config sections.
- `src/provider.rs`: `LexiconServiceProvider`. It only registers the package's parts with the application; logic goes in the modules below.
- `src/config.rs`: `#[derive(Section)]` configuration structs, read from `LEXICON_*` environment variables.
- `src/routes/web.rs`: route files, one `pub fn routes(route: &mut Router)` per route group, registered in the provider.
- `src/http/handlers/`: route handlers, one module per resource, such as `handlers::invoices::{index, show, store}`.
- New kinds of code get their own module, named as in an application: `src/http/middleware/`, `src/console/` for commands, `src/services/` for `#[singleton]` and `#[bind]` services, `src/models/`, `src/jobs/`, `src/events/`, and `src/listeners/`.

## Rules

- Keep `laravel-rust` at `default-features = false` in `[dependencies]` and enable only the features the package's own code uses. Cargo unifies features across an application's dependency graph, so every feature here is forced on every application that installs the package. Features only tests need go in `[dev-dependencies]`.
- Make route handlers and anything an application may name `pub`. Applications link to package routes by handler path, as in `route!(laravel_lexicon::http::handlers::greetings::show)`, and resolve package services by type.
- Prefix everything the package puts in an application's shared namespaces with `lexicon`: environment variables (`LEXICON_`), URLs (`/lexicon/...`), command names (`lexicon:...`), table names (`lexicon_...`), and view and asset namespaces. An application can install many packages, and these names collide across them.
- An application's own configuration, routes, middleware, and commands run after every provider and override the package's. Design package defaults to be overridden, not enforced.
- Every file a compiled application needs at build time must be listed in `include` in `Cargo.toml`, because `embed!` and `migrations!` read them when the application compiles the published crate.

## Tests

Integration tests live in `tests/package.rs`. Its `configure()` builds a minimal test application with `for_testing` and registers the provider, and `create()` builds one for `#[laravel::test(app = create)]`. Test through HTTP requests (`app.get(..)`), console commands (`app.command(..)`), and resolved services, the way an application uses the package. For one test that needs different settings, build the application from `configure().with_envs([..])` inside the test.

Before you finish a change, run these and fix what they report:

```shell
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```
