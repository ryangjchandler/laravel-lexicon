use laravel::config::Section;

/// The benchmark's settings.
#[derive(Debug, Clone, Section)]
pub struct Bench {
    /// The bearer token the benchmark's routes need, so a deployed app doesn't run them for
    /// anyone who finds it. Without one, they answer 403.
    #[env("BENCH_TOKEN")]
    pub token: Option<String>,
}
