use laravel::routing::Router;

use crate::http::handlers::greetings;

/// Routes in the `web` middleware group, with sessions and CSRF protection.
pub fn routes(route: &mut Router) {
    route.get("/lexicon", greetings::show);
}
