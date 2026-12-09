<!--delete-->
# Laravel Rust Package Skeleton

A minimal starting point for a [Laravel Rust](https://laravel.com/rust) package, following the [package development guide](https://laravel.com/rust/docs/packages).

1. Click **Use this template** on GitHub (or clone this repository) to create your package's repository.
2. Run `./configure.sh` and answer the prompts. It fills in your crate name, service provider name, environment variable prefix, author details, and description, asks whether the package ships migrations, views, or assets, removes what you don't need, then removes itself.
3. Run `cargo test`.

The skeleton contains a service provider, a configuration section read from environment variables, one route, and integration tests in `tests/package.rs`. Its `src` directory follows the [layout of a Laravel Rust application](https://laravel.com/rust/docs/structure), so each kind of code has one place to live:

| Path | What it holds |
| --- | --- |
| `src/lib.rs` | Module declarations and the package's public exports. |
| `src/provider.rs` | The service provider, which only registers the package's parts with the application. |
| `src/config.rs` | Configuration sections, read from environment variables. |
| `src/routes/` | Route files, one function per route group. |
| `src/http/handlers/` | Route handlers, one module per resource. |

Add a module for each new kind of code as an application would, such as `src/http/middleware/`, `src/console/`, `src/services/`, or `src/models/`, and declare it in `src/lib.rs`.

Optionally, it also contains:

- **Migrations:** `database/migrations`, `build.rs`, and the `database` feature, tested against in-memory SQLite.
- **Views:** `resources/views` registered under the package's namespace, with a page route.
- **Assets:** `public` served at `/vendor/<namespace>/`.

It also comes ready for coding agents. `AGENTS.md` (imported by `CLAUDE.md`) describes the layout, the package's naming and feature rules, and the checks to run. Skills in `.agents/skills/` (linked from `.claude/skills/` for Claude Code) walk through adding routes, commands, configuration, and migrations, and releasing to crates.io. The configure script fills in your names in these too. In [Amp](https://ampcode.com) orbs, `.agents/setup` installs Rust and compiles the dependencies, so agents can run the checks straight away.

The optional parts are wrapped in `<migrations>`, `<views>`, and `<assets>` marker comments, which the configure script removes.
<!--/delete-->
# laravel-skeleton

:package_description

## Installation

Add the crate to your Laravel Rust application:

```shell
cargo add laravel-skeleton
```

Then register the service provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_skeleton::SkeletonServiceProvider);
    })
```
<!-- <migrations> -->

Then run the package's migrations along with your application's:

```shell
laravel migrate
```
<!-- </migrations> -->

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `SKELETON_GREETING` | `Hello from laravel-skeleton!` | The text returned by `GET /skeleton`. |

You can also override the configuration in `src/app.rs`:

```rust
Application::configure()
    .with_config(|config, _| {
        config.section_mut::<laravel_skeleton::SkeletonConfig>().greeting = "Hi!".into();
    })
```
<!-- <views> -->

## Views

The package's views are registered under the `skeleton` namespace. To customise one, copy it to `resources/views/vendor/skeleton/` in your application, such as `resources/views/vendor/skeleton/welcome.html`.
<!-- </views> -->
<!-- <assets> -->

## Assets

The package's assets are served from `/vendor/skeleton/`. To replace one, put your own file in your application's `public/vendor/skeleton/` directory.
<!-- </assets> -->

## Testing

```shell
cargo test
```

## License

The MIT License (MIT). See [LICENSE.md](LICENSE.md) for more information.
