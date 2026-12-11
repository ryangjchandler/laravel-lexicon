use laravel::config::Section;
use laravel::time::ExactDuration;

/// The package's configuration, read from environment variables.
///
/// Applications can override any field in their `with_config` callback:
/// `config.section_mut::<LexiconConfig>().disk = Some("s3".into());`
#[derive(Debug, Clone, Section)]
pub struct LexiconConfig {
    /// The URL of a Lexicon server, or of an agent beside the application, such as
    /// `http://127.0.0.1:7700`. When it's set, the `lexicon` engine sends every write and search
    /// there instead of running the engine in this process, so the disk, refresh, and compaction
    /// settings below don't apply.
    #[env("LEXICON_URL")]
    pub url: Option<String>,

    /// The key the server's `create-key` command printed for this application, sent with every
    /// request to `LEXICON_URL`.
    #[env("LEXICON_KEY")]
    pub key: Option<String>,

    /// The storage disk that holds every index, such as `s3`, or `None` for the application's
    /// default disk, which `FILESYSTEM_DISK` or Laravel Cloud's default bucket chooses.
    #[env("LEXICON_DISK")]
    pub disk: Option<String>,

    /// The directory on the disk that holds the indexes, one directory each.
    #[env("LEXICON_PATH", default = "lexicon")]
    pub path: String,

    /// How often each server and queue worker reads other processes' writes from the disk.
    #[env("LEXICON_REFRESH_EVERY", seconds, default = 1)]
    pub refresh_every: ExactDuration,

    /// How many log files an index collects before Lexicon compacts them into a segment.
    #[env("LEXICON_COMPACT_AFTER", default = 100)]
    pub compact_after: usize,

    /// Whether Lexicon may keep its indexes on a local disk outside the `local` and `testing`
    /// environments. A local disk suits one long-lived server, but a container's disk, such as
    /// on Laravel Cloud, is reset on every deploy, so Lexicon refuses to boot on one unless this
    /// is set.
    #[env("LEXICON_ALLOW_LOCAL_DISK", default = false)]
    pub allow_local_disk: bool,

    /// The URI of the dashboard, which shows each index's documents, segments, size, and
    /// searches. The `local` environment opens it to everyone; elsewhere, a
    /// [`DashboardGate`](crate::DashboardGate) decides who sees it.
    #[env("LEXICON_DASHBOARD_PATH", default = "lexicon")]
    pub dashboard_path: String,
}
