use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;
use laravel_lexicon::LexiconServiceProvider;

use crate::documents::embed;
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

/// The application: Lexicon as the search engine, the documents' embedder, and the benchmark's
/// routes.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_providers(|providers| {
            providers.add(LexiconServiceProvider);
        })
        .with_services(|app| {
            app.search().embed_with(|texts: Vec<String>| async move {
                Ok(texts.iter().map(|text| embed(text)).collect())
            });
        })
        .with_routing(|routing, _| {
            routing.api(routes::api::routes).health("/up");
        })
}
