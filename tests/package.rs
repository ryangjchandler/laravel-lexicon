use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_lexicon::LexiconServiceProvider;

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(LexiconServiceProvider);
        })
}

fn create() -> Application {
    configure().create()
}

#[laravel::test(app = create)]
async fn the_package_route_returns_the_default_greeting(app: Application) {
    app.get("/lexicon")
        .await
        .assert_ok()
        .assert_see("Hello from laravel-lexicon!");
}

#[laravel::test]
async fn the_greeting_can_be_configured_with_an_environment_variable() {
    configure()
        .with_envs([("LEXICON_GREETING", "Howdy")])
        .create()
        .get("/lexicon")
        .await
        .assert_ok()
        .assert_see("Howdy");
}
