//! Downtify server: the axum/`tokio` HTTP + WebSocket application.
//!
//! It reproduces the load-bearing shape of `downtify/web/app.py`: one process
//! that creates the two volumes, resolves its port, builds the layered router
//! (traffic → auth → CORS → JSON-ETag → gzip), serves the system endpoints,
//! the library file routes and the compiled SPA, and runs a live channel at
//! `/api/ws`. Background loops for downloads / monitor / integrations are not
//! part of this slice; the pieces here are the ones every other capability
//! builds on.

// The settings defaults are one large `serde_json::json!` object; expanding it
// needs more macro recursion than the default `recursion_limit` allows.
#![recursion_limit = "512"]

pub mod access;
pub mod activity_service;
pub mod auth;
pub mod clock;
pub mod config;
pub mod downloader;
pub mod downloads_service;
pub mod error;
pub mod etag;
pub mod identity;
pub mod integration_check;
pub mod library;
pub mod library_only;
pub mod logging;
pub mod maintenance;
pub mod media;
pub mod monitor_engine;
pub mod music_video_save;
pub mod navidrome;
pub mod navidrome_ratings;
pub mod net;
pub mod notifications;
pub mod now_playing;
pub mod pairing;
pub mod playback_sync;
pub mod presence;
pub mod quota;
pub mod routes;
pub mod settings_service;
pub mod signing;
pub mod state;
pub mod static_files;
pub mod stream;
pub mod subsonic;
pub mod sync;
pub mod traffic;
pub mod transcode;
pub mod ws;

pub use config::ServerConfig;
pub use state::AppState;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use downtify_download::Staging;
use downtify_download::disk_guard::{CHECK_SECONDS, Decision, human};
use downtify_monitor::{
    Emit, MONITOR_LOOP_INTERVAL, RECONCILE_LOOP_INTERVAL, ReconcileRoots, monitor_loop,
    reconcile_loop,
};
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::SizeAbove;
use tower_http::cors::{Any, CorsLayer};

use crate::monitor_engine::MonitorEngine;

/// Boot the server: resolve the configuration from the CLI overrides and the
/// environment, create the two volumes, publish the port, build the layered
/// router and serve until interrupted.
pub async fn serve(cli_port: Option<u16>, cli_host: Option<String>) -> anyhow::Result<()> {
    let config = ServerConfig::resolve(cli_port, cli_host);
    logging::init(&config.log_level, &config.paths.database_dir);
    config.paths.ensure_created()?;
    config.publish_port();

    // Resolve the persistence backend (embedded SQLite by default, PostgreSQL
    // behind the presence-based switch), then run the server migrations once.
    let db = downtify_db::Db::from_env().unwrap_or_else(|err| {
        tracing::warn!(error = %err, "invalid database configuration; using embedded sqlite");
        downtify_db::Db::new(downtify_db::DatabaseSettings::sqlite_default(
            config.paths.database_dir.clone(),
        ))
    });
    run_startup_migrations(&db).await;

    let mut state = AppState::new(config.paths.clone(), db);
    state.listen_host = config.host.clone();
    state.listen_port = config.port;
    state.listen_source = config.port_source.label().to_string();
    if let Err(err) = state.stores.ensure_schemas().await {
        tracing::warn!(error = %err, "could not create the file-backend schemas");
    }
    if let Err(err) = state.monitor.ensure_schema().await {
        tracing::warn!(error = %err, "could not create the monitor schema");
    }
    if let Err(err) = state.catalogue.ensure_schema().await {
        tracing::warn!(error = %err, "could not create the artist catalogue schema");
    }
    if let Err(err) = state.visibility.ensure_schema().await {
        tracing::warn!(error = %err, "could not create the library visibility schema");
    }
    if let Err(err) = state.track_index.ensure_schema().await {
        tracing::warn!(error = %err, "could not create the track index schema");
    }
    if let Err(err) = state.metadata_cache.ensure_schema().await {
        tracing::warn!(error = %err, "could not create the metadata cache schema");
    }
    if let Some(trash) = &state.library_trash
        && let Err(err) = trash.ensure_schema().await
    {
        tracing::warn!(error = %err, "could not create the library trash schema");
    }

    // Bring the download queue back up before serving: clear what unfinished
    // downloads left behind, move finished staging songs into the library, then
    // re-queue what a restart interrupted (`FAIL-102`, `FAIL-113`).
    recover_staging(&state);
    match state.queue.restore().await {
        Ok(report) if report.restored > 0 || report.paused => {
            tracing::info!(
                restored = report.restored,
                paused = report.paused,
                "restored the download queue"
            );
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(error = %err, "could not restore the download queue"),
    }
    if let Err(err) = state.queue.prune_log_default().await {
        tracing::warn!(error = %err, "could not prune the download log");
    }

    // The cover check records where it saved a picture before the maintenance
    // line comes up (`web/app.py:977 cover_upgrade.configure(...)`) and its
    // kind is registered so the coordinator can give it a turn after a restart
    // (`jobs.register(...)` at module import in Python).
    downtify_tagging::cover_upgrade::configure(&state.paths.database_dir);
    routes::covers::configure(&state);

    // The star-rating run registers its `ratings` job kind so the coordinator
    // can give it a turn after a restart, and its hourly schedule loop comes up
    // with the other watchers below (`web/app.py` task
    // `navidrome-ratings-schedule`).
    routes::navidrome_ratings::configure(&state);

    // The library upgrade runner comes up and its two kinds are registered
    // before the maintenance line loads what it saved
    // (`jobs.register(...)` at module import in Python).
    routes::library_tools::configure(&mut state).await;

    // Bring the maintenance line and the Focus switch back up before anything
    // can download: a Focus left on holds downloads again, and the coordinator
    // re-queues what a restart interrupted (`web/app.py:412`, `:784`).
    routes::maintenance::configure(&state);
    maintenance::focus::focus()
        .restore(&state, &state.stores.queue)
        .await;

    // A library upgrade can run for hours, so a restart in the middle of one
    // picks it back up — unless library-only mode is on (`web/app.py:847`).
    if !library_only::enabled(&state.settings)
        && let Some(runner) = &state.upgrade_runner
        && let Err(err) = runner.resume_after_restart().await
    {
        tracing::warn!(error = %err, "could not resume the library upgrade");
    }

    let backend = state.db.backend().as_str();
    spawn_disk_watch(state.clone());
    spawn_monitor_watch(&state);
    spawn_reconcile_watch(state.clone());
    spawn_trash_watch(state.clone());
    routes::maintenance::spawn_loop(state.clone());
    routes::navidrome_ratings::spawn_schedule_loop(state.clone());
    routes::backups::spawn_schedule_loop(state.clone());
    routes::notifications::spawn_loop(state.clone());
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(config.bind_addr()).await?;
    tracing::info!(
        "Downtify {} listening on http://{} (port {}, storage {})",
        downtify_core::config::app::VERSION,
        config.bind_addr(),
        config.port_source.label(),
        backend,
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Resolve when the process is interrupted (`Ctrl-C`).
async fn shutdown_signal() {
    if tokio::signal::ctrl_c().await.is_ok() {
        tracing::info!("shutdown signal received");
        // Give an in-flight star-rating run the best-effort cancellation the
        // Python route gets from `asyncio.CancelledError`: flip its cancel flag
        // so the worker records the run as `interrupted` instead of `done`.
        routes::navidrome_ratings::cancel_on_shutdown();
        // Stop the notifications dispatcher loop (`run`'s `finally`).
        routes::notifications::cancel_on_shutdown();
    }
}

/// Bring the server backend up to date once at startup (DATA-00-5).
///
/// The file backend is a no-op — each store owns its own schema and creates it
/// on first use. A failure here is reported, never fatal: the health endpoint
/// surfaces an unreachable server backend as `503`.
async fn run_startup_migrations(db: &downtify_db::Db) {
    if db.backend() != downtify_db::Backend::Postgres {
        return;
    }
    match db.postgres_pool().await {
        Ok(pool) => {
            match downtify_db::migrate::run_postgres(&pool, downtify_db::migrate::MIGRATIONS).await
            {
                Ok(applied) if !applied.is_empty() => {
                    tracing::info!(versions = ?applied, "applied server migrations");
                }
                Ok(_) => {}
                Err(err) => tracing::error!(error = %err, "server migrations failed"),
            }
        }
        Err(err) => tracing::warn!(error = %err, "postgres unreachable at startup"),
    }
}

/// At start-up: clear what unfinished downloads left in `in-progress/` and move
/// what `completed/` holds into the library, so no half-done or untagged file
/// survives a restart (`FAIL-113`). A failure is reported, never fatal.
fn recover_staging(state: &AppState) {
    let staging = Staging::new(state.paths.ytdlp_dir.clone());
    if let Err(err) = staging.ensure() {
        tracing::warn!(error = %err, "could not create the download staging folders");
        return;
    }
    match staging.recover(&state.paths.download_dir) {
        Ok((0, 0)) => {}
        Ok((removed, moved)) => {
            tracing::info!(removed, moved, "recovered the download staging folders");
        }
        Err(err) => {
            tracing::warn!(error = %err, "could not recover the download staging folders");
        }
    }
}

/// Watch the disks the download folder and the data folder sit on every
/// [`CHECK_SECONDS`] and pause the queue before the disk is full, resuming it
/// once there is room again (`FAIL-104`, `OPS-06`). The guard only ever decides;
/// the queue is paused or resumed here, and a pause or resume is announced.
fn spawn_disk_watch(state: AppState) {
    tokio::spawn(async move {
        // The first tick fires at once, which is the reading at startup.
        let mut ticker = tokio::time::interval(Duration::from_secs(CHECK_SECONDS));
        loop {
            ticker.tick().await;
            let (decision, worst) = state.disk.check(state.queue.paused());
            let free = worst
                .as_ref()
                .map(|low| human(low.free))
                .unwrap_or_else(|| "?".to_string());
            let folder = worst
                .as_ref()
                .map(|low| low.path.clone())
                .unwrap_or_else(|| "?".to_string());
            match decision {
                Decision::Nothing => {}
                Decision::Pause | Decision::Repause => {
                    if let Err(err) = state.queue.pause().await {
                        tracing::warn!(error = %err, "could not pause the download queue");
                    }
                    if decision == Decision::Pause {
                        tracing::warn!("only {free} free in {folder}; download queue paused");
                    }
                    announce_queue_state(&state);
                }
                Decision::Resume => {
                    if let Err(err) = state.queue.resume().await {
                        tracing::warn!(error = %err, "could not resume the download queue");
                    }
                    tracing::info!("{free} free in {folder}; download queue resumed");
                    announce_queue_state(&state);
                }
                Decision::Warn => {
                    tracing::warn!("only {free} free in {folder}; the queue stays paused");
                }
            }
        }
    });
}

/// The 60 s sweep that checks every watched playlist, artist or podcast that is
/// due and downloads what it misses (`RG-STEP-08`, `RULE-24`, `OPS-08`).
///
/// Each due watch is handed to the live [`MonitorEngine`], which reads the
/// playlist off its public service and downloads through the queue; the sweep
/// itself only owns the scheduling (`monitor_loop`). The failed-read notes
/// (`watch_reads`) are pointed at `<data>/watch_reads.json` first, so a watch
/// that can't be read keeps showing as such across a restart
/// (`downtify/monitor/watch_reads.py`).
fn spawn_monitor_watch(state: &AppState) {
    let store = state.monitor.clone();
    let catalogue = state.catalogue.clone();
    let pause = state.queue_pause.clone();
    downtify_monitor::watch_reads::reads().configure(Some(
        &state
            .paths
            .database_dir
            .join(downtify_monitor::watch_reads::FILE_NAME),
    ));
    let engine = MonitorEngine::new(state);
    // The `watch_done` / `watch_failing` events go to the notification channels
    // (`notifications.emit`), which do nothing while every channel is off.
    let emit: Emit = Arc::new(crate::notifications::emit);
    tokio::spawn(async move {
        monitor_loop(
            &store,
            &catalogue,
            &pause,
            &engine,
            &emit,
            MONITOR_LOOP_INTERVAL,
        )
        .await;
    });
}

/// Hourly sweep: forget a watch's downloaded-track record once its file is
/// gone from every registered library folder, so the next check re-downloads it
/// (`FAIL-209`, `FAIL-210`, `OPS-09`). A folder that looks away rather than
/// deleted holds the sweep back for an admin (the Monitor page's *reconcile*
/// buttons). The roots are re-read from the settings on every sweep, so a
/// folder added later is covered without a restart.
fn spawn_reconcile_watch(state: AppState) {
    let store = state.monitor.clone();
    let pause = state.queue_pause.clone();
    let log = state.reconcile_log.clone();
    let settings = state.settings.clone();
    let download_dir = state.paths.download_dir.clone();
    tokio::spawn(async move {
        reconcile_loop(
            &store,
            &pause,
            &log,
            move || {
                Some(ReconcileRoots::from_settings(
                    &settings.all(),
                    download_dir.clone(),
                ))
            },
            RECONCILE_LOOP_INTERVAL,
        )
        .await;
    });
}

/// Watch the recoverable music trash: publish the journal's changes and, with
/// the embedded worker, carry out the queued moves, restores and expiries
/// (`API-21`; `trash.py:watch_trash`). The loop does nothing while no trash is
/// configured.
fn spawn_trash_watch(state: AppState) {
    tokio::spawn(async move {
        routes::trash::watch_trash(state).await;
    });
}

/// Tell every open page the queue's state (`_broadcast_queue_state`).
fn announce_queue_state(state: &AppState) {
    state
        .hub
        .send_all(&ws::queue_state_frame(&state.queue.status()));
}

/// Build the fully layered application router.
///
/// Layer order (outermost first) matches `api-contracts.md` §"middleware
/// stack": gzip → JSON-ETag → CORS → auth → traffic → handler. In `tower`, the
/// layer registered **last** is the outermost, so they are chained in the
/// reverse of that order below.
pub fn build_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        // Credentials are never allowed cross-origin (SEC-10); paired apps use
        // a token header, not a cookie.
        .allow_credentials(false)
        .allow_methods(Any)
        .allow_headers(Any)
        .expose_headers([
            axum::http::header::ACCEPT_RANGES,
            axum::http::header::CONTENT_LENGTH,
            axum::http::header::CONTENT_RANGE,
            axum::http::header::ETAG,
            axum::http::HeaderName::from_static("x-downtify-transcoded"),
        ]);

    // Responses below the configured minimum are not compressed.
    let gzip = CompressionLayer::new()
        .gzip(true)
        .compress_when(SizeAbove::new(
            downtify_core::config::server::GZIP_MIN_SIZE as u16,
        ));

    Router::new()
        .merge(routes::system::router())
        .merge(routes::auth::router())
        .merge(routes::accounts::router())
        // A remote monitor route (a `POST`/`PATCH`) answers `409` while
        // library-only mode is on; its reads stay open (`library_only`).
        .merge(
            routes::monitor::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // `/api/download/…` is a library-only remote set too: a `POST` answers
        // `409` while that mode is on (its reads stay open).
        .merge(
            routes::downloads::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // `/api/music-video…` saves a song's video, so it is a library-only
        // remote set like the download routes: a `POST` answers `409` while
        // that mode is on (its reads stay open).
        .merge(
            routes::music_video::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The catalogue routes carry the Python router's `library_only_guard`
        // too: every route here has a local answer, so the guard only
        // future-proofs `albums/complete`, which reaches out.
        .merge(
            routes::library::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The library tools (`API-08`: `replace/*`, `lyrics/offset`, `upgrade/*`)
        // carry the Python router's `library_only_guard` too: the scan, start
        // and resume reach out, so they answer `409` while that mode is on;
        // every other route below has a local answer and stays open.
        .merge(
            routes::library_tools::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The playlist writes (`API-09`) and the mobile follow/unfollow pair
        // (`API-20`) are a library-only remote set like the catalogue: a
        // `POST`/`PUT`/`DELETE` answers `409` while that mode is on.
        .merge(
            routes::playlists::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The liked-songs API carries the Python router's `library_only_guard`
        // too, like the catalogue: every route answers from the library.
        .merge(
            routes::likes::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The saved playlist/album links (`API-09-10`…`12`) are a library-only
        // remote set like the other playlist writes: a `PUT`/`DELETE` answers
        // `409` while that mode is on (its reads stay open).
        .merge(
            routes::saved_links::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The search, URL-resolution and preview routes (`API-04`) carry the
        // Python router's `library_only_guard` too: the four local carve-outs
        // answer from the library, while `/api/finder/*`, `/api/preview`,
        // `/api/url` and `/api/song/url` are refused while the mode is on.
        .merge(
            routes::search::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The settings and integration routes (`API-16`) carry the Python
        // router's `library_only_guard`: the integration probes
        // (`/api/{deemix,slskd,navidrome,proxy}/test`) and `/api/slskd/misses`
        // reach out, so they answer `409` while the mode is on.
        .merge(
            routes::settings::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                library_only::guard,
            )),
        )
        // The Stats page routes (`API-19`) reach no external service, so they
        // carry no `library_only` guard.
        .merge(routes::stats::router())
        // The administrative download-policy exclusions (`API-28`) answer from
        // the monitor database only, so they carry no `library_only` guard
        // either; every route re-checks the admin role itself.
        .merge(routes::download_policy::router())
        // The AcoustID settings routes (`API-27`) read the key file and may
        // probe for a fingerprinter only; they reach AcoustID over the network
        // on `/test`, so they carry no `library_only` guard. Every route
        // re-checks the admin role itself.
        .merge(routes::acoustid::router())
        // Export diagnostics reads the settings, the log file and disk usage
        // only, so it carries no `library_only` guard; the rule table already
        // classifies `/api/diagnostics` as admin-only, and the handler
        // re-checks the role itself.
        .merge(routes::diagnostics::router())
        // The storage-quota routes (`API-18`) answer from the quotas store and
        // the library listing only, so they carry no `library_only` guard; the
        // rule table already classifies `/api/users/storage*` as admin-only
        // and `/api/me/storage` as any signed-in principal.
        .merge(routes::storage_quota::router())
        // The recoverable music trash (`API-21`) answers from the journal and
        // the configured roots only, so it carries no `library_only` guard;
        // every route re-checks the admin role itself.
        .merge(routes::trash::router())
        // The cover check (`API-33`) answers from the library listing and the
        // monitor store only, so it carries no `library_only` guard; every
        // route re-checks the admin role itself.
        .merge(routes::covers::router())
        // The star-rating run (`API-36`) answers from the Navidrome and Deezer
        // clients and the job state only, so it carries no `library_only` guard
        // (the run re-checks the switch itself); every route re-checks the
        // admin role itself.
        .merge(routes::navidrome_ratings::router())
        // The Maintenance page (`API-08`) answers from the coordinator, the
        // memory guard and the library listing only, so it carries no
        // `library_only` guard; the rule table already classifies
        // `/api/maintenance*` as admin-only and every handler re-checks the
        // role itself.
        .merge(routes::maintenance::router())
        // The backup routes (`API-29`) answer from the settings, the monitor
        // store and the library listing only, so they carry no `library_only`
        // guard; the rule table already classifies `/api/backups(/.*)?` as
        // admin-only, so the handlers never re-check the role.
        .merge(routes::backups::router())
        // The notifications settings (`API-12`) answer from the settings file
        // and the live dispatcher only, so they carry no `library_only` guard;
        // the rule table already classifies `/api/notifications(/.*)?` as
        // admin-only, so the handlers never re-check the role.
        .merge(routes::notifications::router())
        .merge(routes::files::router())
        .merge(routes::stream::router())
        // The Subsonic bridge answers at `/rest/<method>`, the one prefix the
        // auth rule table lets through; the route does its own sign-in.
        .merge(routes::subsonic::router())
        // The queue is not part of the library-only remote set: its reads are
        // open and its two controls are admin-scoped by the rule table.
        .merge(routes::queue::router())
        // The optional SUB/WAVE radio connector reaches out to a station, so an
        // unmatched `/api/v1/radio…` path defaults to the admin scope and every
        // handler re-checks the role itself (`radio_routes.py`).
        .merge(routes::radio::router())
        .merge(routes::ws::router())
        .fallback(static_files::serve_spa)
        .with_state(state.clone())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            traffic::middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::middleware,
        ))
        .layer(cors)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            etag::middleware,
        ))
        .layer(gzip)
}
