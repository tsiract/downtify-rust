//! Export diagnostics (Settings > About): one plain-text file for a bug report,
//! admins only.
//!
//! Ports `downtify/web/routes/diagnostics.py` (prefix `/api/diagnostics`):
//!
//! * `GET /api/diagnostics/export` — download the file.
//!
//! The report itself is built by [`downtify_core::diagnostics`] off the async
//! runtime (it reads the log and runs `ffmpeg`/`statvfs`). The route only
//! gathers the two pieces the core cannot know: the secrets Downtify keeps
//! outside `settings.json` (the AcoustID key and the Deemix ARL file) and the
//! two features only the running process can see.
//!
//! The auth scope table already classifies `/api/diagnostics(/|$)` as `Admin`,
//! so the middleware turns a non-admin away before the handler runs; the
//! handler re-checks the role anyway, mirroring Python's router-level
//! `Depends(admin_user)`. A refusal is `403 {"detail": {"code":
//! "admin_required"}}`.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * `songs` (the last counted library size) is `None`: the maintenance
//!   counter has no Rust port yet, so the report says `unknown`, exactly as
//!   Python does before its first count;
//! * the notifications map is `{}`: the notification dispatcher that owned it
//!   is not ported, so the report's `## Notifications` section is empty.

use axum::Router;
use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use downtify_library::acoustid::KeyStore;

use crate::auth::{Principal, PrincipalKind, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::routes::api_path;
use crate::state::AppState;

/// The AcoustID key file's name inside the data directory (`KEY_FILE`).
const KEY_FILE: &str = ".acoustid_key";
/// Environment variable naming the file the Deemix ARL is kept in
/// (`DOWNTIFY_DEEMIX_ARL_FILE`).
const ARL_FILE_VAR: &str = "DOWNTIFY_DEEMIX_ARL_FILE";

/// The diagnostics routes.
pub fn router() -> Router<AppState> {
    Router::new().route(&api_path("/diagnostics/export"), get(export))
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// `403 {"detail": {"code": "admin_required"}}` (`admin_user`).
fn admin_required() -> ApiError {
    ApiError::Coded {
        status: StatusCode::FORBIDDEN,
        code: "admin_required",
    }
}

/// Revalidate administrator privileges (`admin_user`).
///
/// A signed-in browser, a paired app or anyone while sign-in is off, and the
/// account must still be an admin in the user store.
async fn require_admin(state: &AppState, principal: &Principal) -> ApiResult<i64> {
    let allowed = matches!(
        principal.kind,
        PrincipalKind::Session | PrincipalKind::Device | PrincipalKind::Open
    );
    if !allowed || !principal.is_admin() || principal.user_id == 0 {
        return Err(admin_required());
    }
    let user = state
        .stores
        .auth
        .get(principal.user_id)
        .await
        .map_err(|err| ApiError::Internal(err.to_string()))?;
    match user {
        Some(found) if found.role == ROLE_ADMIN => Ok(principal.user_id),
        _ => Err(admin_required()),
    }
}

/// Secrets Downtify keeps outside the settings, removed from the file wherever
/// they show up (`_other_secrets`).
fn other_secrets(state: &AppState) -> Vec<String> {
    let mut found = Vec::new();
    // The AcoustID key lives in its own file (`acoustid.current_key()`).
    found.push(KeyStore::new(state.paths.database_dir.join(KEY_FILE)).get());
    // The Deemix ARL is read from the file the environment names.
    let name = std::env::var(ARL_FILE_VAR).unwrap_or_default();
    if !name.is_empty() {
        found.push(std::fs::read_to_string(name).unwrap_or_default());
    }
    found
}

/// Features only the running process can see (`_other_features`).
fn other_features(state: &AppState) -> Vec<(String, Value)> {
    // `bool(store is not None and store.status().get('configured'))`.
    let cookies_loaded = state
        .cookies_store
        .as_ref()
        .and_then(|store| store.status().get("configured").and_then(Value::as_bool))
        .unwrap_or(false);
    vec![
        (
            "YouTube cookies loaded".to_string(),
            Value::Bool(cookies_loaded),
        ),
        // The Spotify companion store is not ported yet, so it says so, exactly
        // as Python does when the lookup throws.
        (
            "Spotify companion".to_string(),
            Value::String("unknown".to_string()),
        ),
    ]
}

/// Build the whole file off the async runtime (`_report` via
/// `asyncio.to_thread`).
async fn render(state: &AppState, now: DateTime<Utc>) -> ApiResult<String> {
    let settings = state.settings.all();
    // The notification dispatcher has no Rust port; the section is empty.
    let notifications = Map::new();
    let env = downtify_core::diagnostics::current_env();
    let data_dir = state.paths.database_dir.clone();
    let download_dir = state.paths.download_dir.clone();
    // The maintenance counter is not ported; `None` is what Python reports
    // before its first count.
    let system = downtify_core::diagnostics::collect_system(&data_dir, &download_dir, None);
    let extra_secrets = other_secrets(state);
    let extra_features = other_features(state);

    tokio::task::spawn_blocking(move || {
        downtify_core::diagnostics::build_report(
            &settings,
            &notifications,
            &env,
            &data_dir,
            &download_dir,
            &system,
            &extra_secrets,
            &extra_features,
            now,
        )
    })
    .await
    .map_err(|err| ApiError::Internal(err.to_string()))
}

// ── The route ───────────────────────────────────────────────────────────

/// `GET /api/diagnostics/export` — download the file.
async fn export(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Response> {
    require_admin(&state, &principal).await?;
    let now = Utc::now();
    let name = downtify_core::diagnostics::filename(now);
    let text = render(&state, now).await?;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        // Settings and logs: never kept by a browser or a proxy.
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(text))
        .map_err(|err| ApiError::Internal(err.to_string()))?;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-diagnostics-route-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let download_dir = dir.join("downloads");
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let paths = Paths {
            download_dir,
            database_dir: data_dir.clone(),
            ytdlp_dir: data_dir.join("ytdlp"),
            web_gui_location: data_dir.join("dist"),
        };
        let db = Db::new(DatabaseSettings::sqlite_default(data_dir));
        let state = AppState::new(paths, db);
        state.stores.ensure_schemas().await.unwrap();
        (state, dir)
    }

    /// A principal of *kind* with the given role.
    fn principal(kind: PrincipalKind, role: &str) -> Principal {
        Principal {
            kind,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 1,
            username: "u".into(),
            role: role.into(),
        }
    }

    fn admin() -> Principal {
        principal(PrincipalKind::Session, ROLE_ADMIN)
    }

    #[test]
    fn the_report_filename_is_stamped() {
        let now = DateTime::from_timestamp(1_796_634_303, 0).unwrap();
        assert_eq!(
            downtify_core::diagnostics::filename(now),
            "downtify-diagnostics-20261207-090503.txt"
        );
    }

    #[tokio::test]
    async fn the_cookies_feature_reports_the_store_state() {
        let (state, dir) = state("features").await;
        let features = other_features(&state);
        assert_eq!(features[0].0, "YouTube cookies loaded");
        // Nothing uploaded yet: off, not `unknown`.
        assert_eq!(features[0].1, Value::Bool(false));
        assert_eq!(features[1].0, "Spotify companion");
        assert_eq!(features[1].1, Value::String("unknown".to_string()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_report_is_rendered_and_carries_no_secrets() {
        let (state, dir) = state("render").await;
        // Seed a secret through the settings map and a log line that repeats it.
        state
            .settings
            .set("navidrome", serde_json::json!({ "password": "NDPASS999" }));
        let logs = state.paths.database_dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("downtify.log"),
            "navidrome login NDPASS999 failed for alice\n",
        )
        .unwrap();

        let now = DateTime::from_timestamp(1_774_000_000, 0).unwrap();
        let text = render(&state, now).await.unwrap();
        assert!(!text.contains("NDPASS999"), "the secret leaked");
        assert!(text.contains("## System"));
        assert!(text.contains("## Features"));
        assert!(text.contains("## Recent log lines"));
        assert!(text.contains("navidrome login"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_admin_gate_rejects_a_non_admin() {
        let (state, dir) = state("gate").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();

        // A signed URL is never an administrator.
        let signed = principal(PrincipalKind::Signed, ROLE_ADMIN);
        assert!(matches!(
            require_admin(&state, &signed).await,
            Err(ApiError::Coded {
                code: "admin_required",
                ..
            })
        ));

        // A signed-in user whose role is not admin is refused too.
        let user = principal(PrincipalKind::Session, "user");
        assert!(require_admin(&state, &user).await.is_err());

        // An administrator passes.
        assert_eq!(require_admin(&state, &admin()).await.unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
