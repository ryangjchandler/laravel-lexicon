use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

use crate::routes;

// <migrations>
// Embeds every migration in `database/migrations`. `build.rs` makes Cargo
// rebuild when a migration is added or renamed.
laravel::db::migrations!(fn migrations = "database/migrations");

// </migrations>
/// Registers the package with a Laravel application.
///
/// ```ignore
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(laravel_skeleton::SkeletonServiceProvider);
///     })
/// ```
pub struct SkeletonServiceProvider;

impl ServiceProvider for SkeletonServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        // Load every `#[derive(Section)]` struct in this crate.
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        // Register every `#[singleton]`, `#[bind]`, `#[command]`, listener,
        // and scheduled task in this crate.
        app.discover(env!("CARGO_CRATE_NAME"));

        app.routing().web(routes::web::routes);
        // <views>

        // Render with `view("skeleton::welcome", ..)`. Applications can
        // override a view at `resources/views/vendor/skeleton/welcome.html`.
        app.views()
            .namespace("skeleton", laravel::embed!("resources/views"));
        // </views>
        // <assets>

        // Served at `/vendor/skeleton/<path>`; link them with
        // `vendor_asset("skeleton", "app.css")`.
        app.routing().assets("skeleton", laravel::embed!("public"));
        // </assets>
        // <migrations>

        // Runs alongside the application's migrations in filename order.
        app.migrations().add(migrations());
        // </migrations>
    }

    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        // Validate configuration or run startup checks...

        Ok(())
    }
}
