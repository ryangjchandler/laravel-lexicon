use laravel::routing::Router;

use crate::http::handlers::bench;

/// `/api/bench` times a fixed set of searches; `/api/search` runs one, for a load generator.
pub fn routes(route: &mut Router) {
    route.get("/bench", bench::run);
    route.get("/search", bench::search);
}
