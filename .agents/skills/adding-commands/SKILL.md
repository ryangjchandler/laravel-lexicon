---
name: adding-commands
description: Adds console commands and scheduled tasks to this Laravel Rust package, with tests. Use when asked to add a CLI command, a `laravel <name>` command, or recurring background work to the package.
---

# Adding commands

Commands live in `src/console/`, one file per command. `app.discover(env!("CARGO_CRATE_NAME"))` in `src/provider.rs` already registers every `#[command]` function the crate compiles, so a command needs no registration of its own.

1. If `src/console/` doesn't exist, create `src/console/mod.rs` and add `mod console;` to `src/lib.rs`. Keep the module private; tests run commands by name.
2. Add the command file and declare it in `src/console/mod.rs` with `mod <file>;`:

```rust
// src/console/greet.rs
use laravel::config::Section;
use laravel::console::{Console, command};

use crate::SkeletonConfig;

/// Print the configured greeting.
#[command("skeleton:greet")]
pub async fn greet(
    /// Print it this many times.
    #[arg(long, default_value_t = 1)]
    times: u32,
    console: &mut Console,
    config: Section<SkeletonConfig>,
) {
    for _ in 0..times {
        console.line(&config.greeting);
    }
}
```

The doc comment is the command's help text, and parameters are parsed by clap: plain parameters are positional arguments, and `#[arg(long)]` makes an option. Name every command `skeleton:<action>`, because an application's command with the same name replaces the package's.

3. Test it in `tests/package.rs`. `console.line` writes to stdout; `console.info` and `console.success` write to stderr, so assert those with `assert_error_output_contains`:

```rust
#[laravel::test(app = create)]
async fn the_greet_command_prints_the_greeting(app: Application) {
    app.command("skeleton:greet --times=2")
        .await
        .assert_successful()
        .assert_output_contains("Hello");
}
```

## Scheduled tasks

To run a command on a schedule, register it in `register` in `src/provider.rs`. It runs whenever the application runs its scheduler:

```rust
app.schedule().command("skeleton:prune").daily_at("03:00");
```

Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
