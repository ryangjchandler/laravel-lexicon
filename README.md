# laravel-lexicon

Embedded semantic search for Laravel Rust, backed by object storage.

## Installation

Add the crate to your Laravel Rust application:

```shell
cargo add laravel-lexicon
```

Then register the service provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_lexicon::LexiconServiceProvider);
    })
```

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `LEXICON_GREETING` | `Hello from laravel-lexicon!` | The text returned by `GET /lexicon`. |

You can also override the configuration in `src/app.rs`:

```rust
Application::configure()
    .with_config(|config, _| {
        config.section_mut::<laravel_lexicon::LexiconConfig>().greeting = "Hi!".into();
    })
```

## Testing

```shell
cargo test
```

## License

The MIT License (MIT). See [LICENSE.md](LICENSE.md) for more information.
