use laravel::container::Inject;
use laravel::http::{Next, Request, Response, middleware};

use crate::Dashboard;

/// Answers `403` unless the application's [`Dashboard`] gate allows the request.
#[middleware]
pub async fn authorize_dashboard(
    dashboard: Inject<Dashboard>,
    request: Request,
    next: Next,
) -> laravel::Result<Response> {
    if !dashboard.allows(&request).await? {
        laravel::abort!(403);
    }

    Ok(next.run(request).await)
}
