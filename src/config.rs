use laravel::config::Section;
use laravel::time::ExactDuration;

/// The package's configuration, read from environment variables.
///
/// Applications can override any field in their `with_config` callback:
/// `config.section_mut::<LexiconConfig>().disk = "s3".into();`
#[derive(Debug, Clone, Section)]
pub struct LexiconConfig {
    /// The storage disk that holds every index, such as `local` or `s3`.
    #[env("LEXICON_DISK", default = "local")]
    pub disk: String,

    /// The directory on the disk that holds the indexes, one directory each.
    #[env("LEXICON_PATH", default = "lexicon")]
    pub path: String,

    /// How often each server and queue worker reads other processes' writes from the disk.
    #[env("LEXICON_REFRESH_EVERY", seconds, default = 1)]
    pub refresh_every: ExactDuration,

    /// How many write files an index collects before Lexicon compacts them into a snapshot.
    #[env("LEXICON_COMPACT_AFTER", default = 100)]
    pub compact_after: usize,
}
