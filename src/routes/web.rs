use laravel::routing::Router;

use crate::http::handlers::dashboard;
use crate::http::middleware::authorize_dashboard;

/// The dashboard's routes, under `path`, which `LEXICON_DASHBOARD_PATH` sets.
pub fn routes(route: &mut Router, path: &str) {
    route
        .prefix(&format!("/{}", path.trim_matches('/')))
        .middleware(authorize_dashboard)
        .group(|route| {
            route.get("/", dashboard::show);
            route.get("/api/stats", dashboard::stats);
        });
}
