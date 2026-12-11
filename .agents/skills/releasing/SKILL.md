---
name: releasing
description: Prepares and publishes a new version of this Laravel Rust package and its engine crate to crates.io. Use when asked to release, publish, tag, or bump the version of the package.
---

# Releasing

1. Choose the version with Cargo's semver rules for 0.x crates: while the version is `0.y.z`, a breaking change to the public API (a removed or renamed public item, a changed handler path, a new `required` setting, a renamed environment variable, or a changed migration) bumps `y`; anything else bumps `z`. `laravel-lexicon`, `lexicon-engine`, and `lexicon-server` share a version: set it in `Cargo.toml`, `engine/Cargo.toml`, and `server/Cargo.toml`, and in the `lexicon-engine` dependency of the root and of `server/Cargo.toml`. The server isn't published to crates.io, but its release binaries report this version.
2. Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
3. Run `cargo package --list -p laravel-lexicon` and `cargo package --list -p lexicon-engine` and check that it lists every file applications compile. A file missing from the list compiles in this repository but breaks every application that installs the release, so add missing paths to `include` in `Cargo.toml`. The list must contain:
   - `Cargo.toml`, `README.md`, `LICENSE.md`, and every file in `src/` (and `resources/` for `laravel-lexicon`).
4. Run `cargo publish --workspace --exclude lexicon-bench --dry-run --features laravel-rust/database-sqlite`, which packages `lexicon-engine` and then builds `laravel-lexicon` against the packaged engine, the way an application would. The framework's `search` feature needs a database driver, which applications choose, so the build names one. Drop `--dry-run` to publish both, engine first.
5. Commit the version bump, then ask the user before publishing and pushing a `v<version>` tag. A workspace publish uploads `lexicon-engine` first, because `laravel-lexicon` depends on that version. A published version can't be replaced, only yanked.
6. Publish the GitHub release, titled `v<version>`, rather than leaving it as a draft. Publishing it starts `.github/workflows/release.yml`, which builds `lexicon-server` for Linux and macOS and attaches the archives and their checksums to the release in about ten minutes. Check that four archives appear, and that `lexicon-server --version` in one prints the new version. If the workflow failed, fix it and attach them with `gh workflow run release.yml -f tag=v<version>`.
