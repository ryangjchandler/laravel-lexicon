use laravel::config::Section;

/// The package's configuration, read from environment variables.
///
/// Applications can override any field in their `with_config` callback:
/// `config.section_mut::<LexiconConfig>().greeting = "Hi!".into();`
#[derive(Debug, Clone, Section)]
pub struct LexiconConfig {
    /// The text returned by the `GET /lexicon` route.
    #[env("LEXICON_GREETING", default = "Hello from laravel-lexicon!")]
    pub greeting: String,
}
