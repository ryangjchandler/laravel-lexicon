use laravel::config::Section;

use crate::LexiconConfig;

/// `GET /lexicon`: the configured greeting.
pub async fn show(config: Section<LexiconConfig>) -> String {
    config.greeting.clone()
}
