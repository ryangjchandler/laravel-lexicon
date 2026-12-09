use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

use crate::routes;

/// Registers the package with a Laravel application.
///
/// ```ignore
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(laravel_lexicon::LexiconServiceProvider);
///     })
/// ```
pub struct LexiconServiceProvider;

impl ServiceProvider for LexiconServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        // Load every `#[derive(Section)]` struct in this crate.
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        // Register every `#[singleton]`, `#[bind]`, `#[command]`, listener,
        // and scheduled task in this crate.
        app.discover(env!("CARGO_CRATE_NAME"));

        app.routing().web(routes::web::routes);
    }

    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        // Validate configuration or run startup checks...

        Ok(())
    }
}
