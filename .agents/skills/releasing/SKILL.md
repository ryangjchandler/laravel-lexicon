---
name: releasing
description: Prepares and publishes a new version of this Laravel Rust package to crates.io. Use when asked to release, publish, tag, or bump the version of the package.
---

# Releasing

1. Choose the version with Cargo's semver rules for 0.x crates: while the version is `0.y.z`, a breaking change to the public API (a removed or renamed public item, a changed handler path, a new `required` setting, a renamed environment variable, or a changed migration) bumps `y`; anything else bumps `z`. Set it in `Cargo.toml`.
2. Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
3. Run `cargo package --list` and check that it lists every file applications compile. A file missing from the list compiles in this repository but breaks every application that installs the release, so add missing paths to `include` in `Cargo.toml`. The list must contain:
   - `Cargo.toml`, `README.md`, `LICENSE.md`, and every file in `src/`.
<!-- <migrations> -->
   - `build.rs` and every file in `database/migrations/`.
<!-- </migrations> -->
<!-- <views> -->
   - Every view in `resources/views/`.
<!-- </views> -->
<!-- <assets> -->
   - Every file in `public/`.
<!-- </assets> -->
4. Run `cargo publish --dry-run`, which builds the packaged crate the way an application would.
5. Commit the version bump, then ask the user before running `cargo publish` and pushing a `v<version>` tag. A published version can't be replaced, only yanked.
