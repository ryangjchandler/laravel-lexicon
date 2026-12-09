<!--delete-->
# Maintaining this template

This repository is a template that people turn into their own package by running `./configure.sh`. The rest of this file and the skills in `.agents/skills/` are written for those packages, so read them as describing the generated output. When you change the template itself, these rules apply:

- `configure.sh` replaces these placeholders everywhere outside `.git/` and `target/`: `laravel-skeleton`, `laravel_skeleton`, `skeleton_greetings`, `Skeleton`, `SKELETON`, `skeleton`, `:author_name`, `:author_email`, `:vendor_slug`, `:package_description`, and `:year`. Write `skeleton` only where the package's name belongs; in any other sense it would become the package's name too.
- Code for an optional part sits between marker lines such as `// <views>` and `// </views>`, using `#`, `//`, `{#`, or `<!--` comments to suit the file. Each marker must be on a line of its own, because `configure.sh` removes whole marker lines when the part is kept, and everything from the opening to the closing marker when it isn't. A part's whole files and directories are deleted in `configure.sh` instead (`database/` and `.agents/skills/adding-migrations/` for migrations, `resources/` for views, `public/` for assets).
- Edit skills in `.agents/skills/`. `.claude/skills` is a symlink to it so Claude Code finds the same skills.
- Text between `<!--delete-->` and `<!--/delete-->`, like this section, exists only in the template. `configure.sh` removes the first such block in each file.
- The template itself keeps every optional part, so `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` must pass here, as CI checks.

Every generated package must compile and pass its tests on the first try, so after changing anything `configure.sh` touches, configure a copy with all parts and with none, and run the checks in each:

```shell
for parts in "y y y" "n n n"; do
    dir=$(mktemp -d)/laravel-example && mkdir -p "$dir"
    git ls-files -z | tar --null -T - -cf - | tar -xf - -C "$dir"
    set -- $parts
    (cd "$dir" && printf 'Jane Doe\njane@example.com\njane-doe\n\nAn example package.\n\n\n%s\n%s\n%s\ny\n' "$1" "$2" "$3" | ./configure.sh &&
        ! grep -rnE 'skeleton|Skeleton|SKELETON|:author_|:vendor_|:package_|:year|<(/?)(migrations|views|assets)>|delete-->' . &&
        cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
done
```

Also try the combination your change affects, such as views without assets. New files must be committed (or `git add`ed) before this copy includes them.
<!--/delete-->
# laravel-skeleton

A Laravel Rust package: a library crate that an application installs with `cargo add laravel-skeleton` and activates by adding `laravel_skeleton::SkeletonServiceProvider` in its `src/app.rs`. The package guide is https://laravel.com/rust/docs/packages. The framework's docs for the exact version this crate uses are in Cargo's registry at `~/.cargo/registry/src/*/laravel-rust-<version>/docs/`; read those instead of answering from memory, because the framework is young and changes between minor versions.

## Layout

`src/` follows the layout of a Laravel Rust application, so put each kind of code where an application would:

- `src/lib.rs`: only `mod` declarations and the public exports. Declare every new module here; Rust silently skips a file no `mod` line names, so `discover` never sees its commands, services, or config sections.
- `src/provider.rs`: `SkeletonServiceProvider`. It only registers the package's parts with the application; logic goes in the modules below.
- `src/config.rs`: `#[derive(Section)]` configuration structs, read from `SKELETON_*` environment variables.
- `src/routes/web.rs`: route files, one `pub fn routes(route: &mut Router)` per route group, registered in the provider.
- `src/http/handlers/`: route handlers, one module per resource, such as `handlers::invoices::{index, show, store}`.
- New kinds of code get their own module, named as in an application: `src/http/middleware/`, `src/console/` for commands, `src/services/` for `#[singleton]` and `#[bind]` services, `src/models/`, `src/jobs/`, `src/events/`, and `src/listeners/`.
<!-- <migrations> -->
- `database/migrations/`: migrations, embedded by `laravel::db::migrations!` in `src/provider.rs`.
<!-- </migrations> -->
<!-- <views> -->
- `resources/views/`: MiniJinja views, registered under the `skeleton` namespace and rendered with `view("skeleton::name", ..)`.
<!-- </views> -->
<!-- <assets> -->
- `public/`: static assets, served at `/vendor/skeleton/<path>` and linked with `vendor_asset("skeleton", "<path>")`.
<!-- </assets> -->

## Rules

- Keep `laravel-rust` at `default-features = false` in `[dependencies]` and enable only the features the package's own code uses. Cargo unifies features across an application's dependency graph, so every feature here is forced on every application that installs the package. Features only tests need go in `[dev-dependencies]`.
- Make route handlers and anything an application may name `pub`. Applications link to package routes by handler path, as in `route!(laravel_skeleton::http::handlers::greetings::show)`, and resolve package services by type.
- Prefix everything the package puts in an application's shared namespaces with `skeleton`: environment variables (`SKELETON_`), URLs (`/skeleton/...`), command names (`skeleton:...`), table names (`skeleton_...`), and view and asset namespaces. An application can install many packages, and these names collide across them.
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
