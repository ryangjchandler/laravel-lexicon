//! A Laravel Rust app that times Lexicon's searches from inside the app, so the same code
//! measures the engine embedded, through a server, and through an agent. See the README.

pub mod app;
mod config;
mod console;
pub mod documents;
mod http;
pub mod models;
mod routes;

pub use app::configure;
