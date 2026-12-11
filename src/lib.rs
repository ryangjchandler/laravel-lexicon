//! Embedded full-text and semantic search for Laravel Rust, backed by object storage.
//!
//! Lexicon is a search engine for `laravel::search` that runs inside the application. It keeps
//! each index in memory, answers searches without a network request, and stores every write on
//! a storage disk, such as `local` or `s3`, so other processes and new deploys load it from there.

// This crate follows the layout of a Laravel Rust application:
//
// - `config.rs`: configuration sections, read from environment variables.
// - `provider.rs`: the service provider that registers everything below with the application.
// - `engine/`: the search engine, its in-memory index, and its storage format.
// - `http/`, `routes/`: the dashboard's handlers, middleware, and routes.
// - `services/`: the dashboard's gate.

mod config;
mod engine;
pub mod http;
mod provider;
mod routes;
mod services;

pub use config::LexiconConfig;
pub use engine::{IndexStats, Lexicon, SegmentStats};
pub use provider::LexiconServiceProvider;
pub use services::dashboard::{Dashboard, DashboardGate};
