use laravel::config::app::Environment;
use laravel::config::filesystems::{DiskConfig, Filesystems};
use laravel::config::search::Search;
use laravel::config::{Config, Env};
use laravel::container::{Container, Inject, Registrar};
use laravel::foundation::ServiceProvider;

use lexicon_engine::{Lexicon, Options};

use crate::engine::{DiskStorage, LaravelHost, LexiconEngine};
use crate::remote::RemoteEngine;
use crate::{Dashboard, LexiconConfig, routes};

/// Registers Lexicon with a Laravel application as the `lexicon` search engine, which
/// `SEARCH_ENGINE=lexicon` chooses.
///
/// ```ignore
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(laravel_lexicon::LexiconServiceProvider);
///     })
/// ```
pub struct LexiconServiceProvider;

impl ServiceProvider for LexiconServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        // Load every `#[derive(Section)]` struct in this crate.
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config().section::<LexiconConfig>();
        let refresh_every = config.refresh_every;
        let dashboard_path = config.dashboard_path.clone();
        let remote = config.url.is_some();

        app.singleton(async |app| {
            let config = app.config().section::<LexiconConfig>();
            Ok(Lexicon::new(
                Options {
                    path: config.path.clone(),
                    compact_after: config.compact_after,
                    compact: true,
                },
                DiskStorage(config.disk.clone()),
                LaravelHost,
            ))
        });

        // With a server, the server holds the indexes, so this process has nothing to refresh...
        if remote {
            app.search()
                .extend("lexicon", |app, _definition| async move {
                    let config = app.config().section::<LexiconConfig>();
                    let url = config.url.as_deref().unwrap_or_default();
                    Ok(RemoteEngine::new(url, config.key.as_deref()))
                });
        } else {
            app.search()
                .extend("lexicon", |app, _definition| async move {
                    Ok(LexiconEngine(app.resolve::<Lexicon>().await?))
                });

            // ...otherwise it reads other processes' writes, such as queued syncs, in each server
            // and queue worker.
            app.ticks()
                .every(refresh_every, refresh)
                .name("lexicon-refresh");
        }

        // Open only in `local` until the application registers its own gate...
        app.instance(Dashboard::default());
        app.routing()
            .web(move |route| routes::web::routes(route, &dashboard_path));
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let config = app.config();
        let lexicon = config.section::<LexiconConfig>();
        let env = &config.app.env;
        let filesystems = config.section::<Filesystems>();
        let disk = lexicon.disk.as_deref().unwrap_or(&filesystems.default);
        if !config
            .section::<Search>()
            .engine
            .driver()
            .eq_ignore_ascii_case("lexicon")
            || matches!(env, Environment::Local | Environment::Testing)
            || lexicon.allow_local_disk
            || lexicon.url.is_some()
            || !is_local(filesystems, disk)
        {
            return Ok(());
        }

        Err(laravel::Error::msg(format!(
            "Lexicon keeps its indexes on the `{disk}` disk, which stores files on this server, so a deploy \
             to a fresh container, such as on Laravel Cloud, loses every index. Set `LEXICON_DISK` to an \
             object storage disk such as `s3`, or set `LEXICON_ALLOW_LOCAL_DISK=true` if this `{env}` \
             environment runs on one long-lived server",
            env = env.as_str(),
        )))
    }
}

/// Whether the disk `name` writes to a directory on the server.
fn is_local(filesystems: &Filesystems, name: &str) -> bool {
    match filesystems.disks.get(name) {
        Some(DiskConfig::Local(_)) => true,
        Some(DiskConfig::ReadThrough(disk)) => is_local(filesystems, &disk.primary),
        _ => false,
    }
}

async fn refresh(lexicon: Inject<Lexicon>) -> laravel::Result<()> {
    Ok(lexicon.refresh().await?)
}
