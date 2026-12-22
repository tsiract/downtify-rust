//! The system endpoints: identity, liveness and the last release check.
//!
//! Reproduces `downtify/web/routes/system.py` operations `API-01-01` …
//! `API-01-03` (see `api-contracts/01-system-health-and-conventions.md`).
//! `/api/version` and `/api/health` are public; `/api/check_update` needs the
//! `client` scope, enforced by the auth middleware before these handlers run.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use downtify_core::config;

use crate::state::AppState;

/// The system routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(config::server::VERSION_PATH, get(version))
        .route(config::server::HEALTH_PATH, get(health))
        .route(config::server::CHECK_UPDATE_PATH, get(check_update))
}

/// `GET /api/version` — the running product version, as a bare JSON string.
async fn version(State(state): State<AppState>) -> Json<Value> {
    Json(Value::String(state.version.to_string()))
}

/// `GET /api/health` — a liveness probe.
///
/// `503 {status: "database_unavailable"}` is reported **only** when a configured
/// server database is unreachable (`health() == Some(false)`); on the file
/// backend the check is `None` and the answer stays `200`, exactly as the
/// contract requires (DATA-00-7).
async fn health(State(state): State<AppState>) -> Response {
    if state.db.health().await == Some(false) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "database_unavailable" })),
        )
            .into_response();
    }
    Json(json!({ "status": "ok", "version": state.version })).into_response()
}

/// `GET /api/check_update` — the last release-check result, or `null` before the
/// first run (this slice wires no checker, so it is always `null`).
async fn check_update() -> Json<Value> {
    Json(Value::Null)
}
