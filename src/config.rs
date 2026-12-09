use laravel::config::Section;

/// The package's configuration, read from environment variables.
///
/// Applications can override any field in their `with_config` callback:
/// `config.section_mut::<SkeletonConfig>().greeting = "Hi!".into();`
#[derive(Debug, Clone, Section)]
pub struct SkeletonConfig {
    /// The text returned by the `GET /skeleton` route.
    #[env("SKELETON_GREETING", default = "Hello from laravel-skeleton!")]
    pub greeting: String,
}
