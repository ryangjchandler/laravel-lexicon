//! :package_description

// This crate follows the layout of a Laravel Rust application, so each kind
// of code has one place to live:
//
// - `config.rs`: configuration sections, read from environment variables.
// - `provider.rs`: the service provider that registers everything below with
//   the application. Keep it to registration; put logic in the modules.
// - `routes/`: route files, one function per route group.
// - `http/handlers/`: route handlers, one module per resource. Keep them
//   `pub`: applications link to package routes by handler path, such as
//   `route!(laravel_skeleton::http::handlers::greetings::show)`.
//
// As the package grows, give each new kind of code its own module, as an
// application does: `http/middleware/`, `console/` for commands, `services/`
// for `#[singleton]` and `#[bind]` services, `models/`, `jobs/`, `events/`,
// and `listeners/`. Declare every module below: Rust skips a file that no
// `mod` line names, without a warning, so `discover` never sees what's in it.

mod config;
pub mod http;
mod provider;
mod routes;

pub use config::SkeletonConfig;
pub use provider::SkeletonServiceProvider;
