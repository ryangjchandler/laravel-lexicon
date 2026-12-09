use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_skeleton::SkeletonServiceProvider;

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(SkeletonServiceProvider);
        })
        // <migrations>
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .refresh_database()
    // </migrations>
}

fn create() -> Application {
    configure().create()
}

#[laravel::test(app = create)]
async fn the_package_route_returns_the_default_greeting(app: Application) {
    app.get("/skeleton")
        .await
        .assert_ok()
        .assert_see("Hello from laravel-skeleton!");
}

#[laravel::test]
async fn the_greeting_can_be_configured_with_an_environment_variable() {
    configure()
        .with_envs([("SKELETON_GREETING", "Howdy")])
        .create()
        .get("/skeleton")
        .await
        .assert_ok()
        .assert_see("Howdy");
}
// <views>

#[laravel::test(app = create)]
async fn the_welcome_page_renders_the_package_view(app: Application) {
    app.get("/skeleton/welcome")
        .await
        .assert_ok()
        // <assets>
        .assert_see("/vendor/skeleton/app.css")
        // </assets>
        .assert_see("Hello from laravel-skeleton!");
}
// </views>
// <assets>

#[laravel::test(app = create)]
async fn the_package_assets_are_served(app: Application) {
    app.get("/vendor/skeleton/app.css")
        .await
        .assert_ok()
        .assert_header("content-type", "text/css");
}
// </assets>
// <migrations>

#[laravel::test(app = create)]
async fn the_package_migrations_run(app: Application) {
    app.assert_database_empty("skeleton_greetings").await;
}
// </migrations>
