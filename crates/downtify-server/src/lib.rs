//! Downtify server: the axum/`tokio` HTTP + WebSocket application.
//!
//! It reproduces the load-bearing shape of `downtify/web/app.py`: one process
//! that creates the two volumes, resolves its port, builds the layered router
//! (traffic → auth → CORS → JSON-ETag → gzip), serves the system endpoints,
//! the library file routes and the compiled SPA, and runs a live channel at
//! `/api/ws`. Background loops for downloads / monitor / integrations are not
//! part of this slice; the pieces here are the ones every other capability
//! builds on.

pub mod activity_service;
pub mod auth;
pub mod clock;
pub mod config;
pub mod error;
pub mod etag;
pub mod identity;
pub mod library;
pub mod library_only;
pub mod logging;
pub mod media;
pub mod net;
pub mod now_playing;
pub mod pairing;
pub mod playback_sync;
pub mod presence;
pub mod routes;
pub mod signing;
pub mod state;
pub mod static_files;
pub mod stream;
pub mod sync;
pub mod traffic;
pub mod transcode;
pub mod ws;

pub use config::ServerConfig;
pub use state::AppState;

use axum::Router;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::SizeAbove;
use tower_http::cors::{Any, CorsLayer};

/// Boot the server: resolve the configuration from the CLI overrides and the
/// environment, create the two volumes, publish the port, build the layered
/// router and serve until interrupted.
pub async fn serve(cli_port: Option<u16>, cli_host: Option<String>) -> anyhow::Result<()> {
    let config = ServerConfig::resolve(cli_port, cli_host);
    logging::init(&config.log_level);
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
    let backend = state.db.backend().as_str();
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
        .merge(routes::files::router())
        .merge(routes::stream::router())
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
