---
name: adding-configuration
description: Adds configuration options to this Laravel Rust package, read from environment variables and overridable by applications. Use when asked to add a setting, option, API key, toggle, or environment variable to the package.
---

# Adding configuration

Settings are fields on `LexiconConfig` in `src/config.rs`. `config.discover` in `src/provider.rs` loads every `#[derive(Section)]` struct the crate compiles, so a new field or a new section struct in a declared module needs no registration.

1. Add a field with an `#[env(..)]` attribute and a doc comment. Name the variable `LEXICON_<SETTING>`:

```rust
/// The API key for the invoicing service.
#[env("LEXICON_API_KEY", required)]
pub api_key: String,

/// Send invoices by email as well.
#[env("LEXICON_EMAIL", default = false)]
pub email: bool,

/// Extra recipients, separated by commas.
#[env("LEXICON_CC", separator = ",")]
pub cc: Vec<String>,
```

Use `default = ..` for settings with a sensible default, `Option<T>` for optional ones, and `required` only for values the package can't work without. The framework's `configuration.md` lists the other options, such as `seconds` for an `ExactDuration`.

2. Read settings with `Section<LexiconConfig>` in a handler, `app.config().section::<LexiconConfig>()` in the provider's `register` or `boot`, or `laravel::config().section::<LexiconConfig>()` elsewhere.
3. If a setting decides what the package registers, such as whether to add a middleware, check it in `register`: configuration is final by then. To reject an invalid value at startup, return an error from `boot`, and test that `configure().with_envs([..]).create().boot().await` fails.
4. Add a row to the configuration table in `README.md` with the variable, its default, and what it does.
5. Test the default and an override in `tests/package.rs`, setting variables with `configure().with_envs([("LEXICON_EMAIL", "true")]).create()`. A `required` setting must be set in `configure()` with `.with_envs(..)`, or every test fails to boot.

Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
