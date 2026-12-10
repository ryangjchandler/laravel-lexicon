use laravel::config::{Config, Env};
use laravel::container::{Inject, Registrar};
use laravel::foundation::ServiceProvider;

use crate::LexiconConfig;
use crate::engine::{Lexicon, LexiconEngine};

/// Registers Lexicon with a Laravel application as the `lexicon` search engine, which
/// `SEARCH_ENGINE=lexicon` chooses.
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
        let refresh_every = app.config().section::<LexiconConfig>().refresh_every;

        app.singleton(async |app| {
            Ok(Lexicon::new(
                app.config().section::<LexiconConfig>().clone(),
            ))
        });

        app.search()
            .extend("lexicon", |app, _definition| async move {
                Ok(LexiconEngine(app.resolve::<Lexicon>().await?))
            });

        // Read other processes' writes, such as queued syncs, in each server and queue worker.
        app.ticks()
            .every(refresh_every, refresh)
            .name("lexicon-refresh");
    }
}

async fn refresh(lexicon: Inject<Lexicon>) -> laravel::Result<()> {
    lexicon.refresh().await
}
