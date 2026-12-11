use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use laravel::http::Request;

/// Decides who may open the Lexicon dashboard. Without one, only the `local` environment opens
/// it. Implement it for your own type, then register it in `src/app.rs`:
///
/// ```ignore
/// use laravel::http::Request;
/// use laravel_lexicon::{Dashboard, DashboardGate};
///
/// struct Admins;
///
/// impl DashboardGate for Admins {
///     async fn allows(&self, request: &Request) -> laravel::Result<bool> {
///         Ok(request.user::<User>().await?.is_some_and(|user| user.is_admin))
///     }
/// }
///
/// Application::configure().with_services(|app| {
///     app.instance(Dashboard::gate(Admins));
/// })
/// ```
pub trait DashboardGate: Send + Sync + 'static {
    /// Whether the request may open the dashboard.
    fn allows(&self, request: &Request) -> impl Future<Output = laravel::Result<bool>> + Send;
}

/// The dashboard's gate, which the application holds and replaces with
/// [`Dashboard::gate`].
#[derive(Clone)]
pub struct Dashboard(Arc<dyn Allows>);

impl Dashboard {
    /// A dashboard that `gate` decides who may open.
    #[must_use]
    pub fn gate(gate: impl DashboardGate) -> Self {
        Self(Arc::new(gate))
    }

    /// Whether the request may open the dashboard.
    ///
    /// # Errors
    ///
    /// Fails when the gate does, such as when it can't load the logged-in user.
    pub async fn allows(&self, request: &Request) -> laravel::Result<bool> {
        self.0.allows(request).await
    }
}

impl Default for Dashboard {
    /// Open only in the `local` environment, as before any gate is registered.
    fn default() -> Self {
        Self::gate(LocalOnly)
    }
}

struct LocalOnly;

impl DashboardGate for LocalOnly {
    async fn allows(&self, _request: &Request) -> laravel::Result<bool> {
        Ok(laravel::config().app.env.is_local())
    }
}

type Allowed<'a> = Pin<Box<dyn Future<Output = laravel::Result<bool>> + Send + 'a>>;

/// [`DashboardGate`], which isn't object safe, with its future boxed.
trait Allows: Send + Sync {
    fn allows<'a>(&'a self, request: &'a Request) -> Allowed<'a>;
}

impl<G: DashboardGate> Allows for G {
    fn allows<'a>(&'a self, request: &'a Request) -> Allowed<'a> {
        Box::pin(DashboardGate::allows(self, request))
    }
}
