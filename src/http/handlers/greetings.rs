use laravel::config::Section;
// <views>
use laravel::view::{View, data, view};
// </views>

use crate::SkeletonConfig;

/// `GET /skeleton`: the configured greeting.
pub async fn show(config: Section<SkeletonConfig>) -> String {
    config.greeting.clone()
}
// <views>

/// `GET /skeleton/welcome`: the greeting rendered in a page.
pub async fn welcome(config: Section<SkeletonConfig>) -> View {
    view(
        "skeleton::welcome",
        data! { greeting => config.greeting.clone() },
    )
}
// </views>
