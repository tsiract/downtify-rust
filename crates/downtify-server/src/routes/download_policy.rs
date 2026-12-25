//! The administrative download-policy routes (`API-28`): the reversible
//! automatic-download exclusions and their cumulative budgets.
//!
//! Ports `downtify/web/routes/download_policy.py` (prefix
//! `/api/v1/download-policy`):
//!
//! * `GET /exclusions` — every blocked exclusion, newest first;
//! * `POST /exclusions` — exclude a track by hand for the calling admin;
//! * `DELETE /exclusions/{ident}` — turn one back on.
//!
//! The store itself lives in
//! [`downtify_monitor::DownloadPolicy`](downtify_monitor::DownloadPolicy); every
//! handler reaches it through [`AppState::monitor`](crate::state::AppState).
//!
//! Every route answers admins only. The auth scope table classifies the whole
//! `/api/v1/` tree as `Client`, so — unlike `settings` — the middleware does not
//! turn a non-admin away: the handler re-checks the role, mirroring Python's
//! `admin_user` (a signed-in browser, a paired app or anyone while sign-in is
//! off, never a signed URL, and the account must still be an admin). A refusal
//! is `403 {"detail": {"code": "admin_required"}}`.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * the `503 monitor_unavailable` path has no Rust equivalent: the monitor
//!   store always exists, so [`AppState::monitor`](crate::state::AppState) can
//!   never be absent;
//! * a body that fails the `Track` bounds answers `422 {"detail": "…"}`
//!   (a single message) rather than FastAPI's list-shaped `detail` — the coded
//!   refusals (`identity_uncertain`, `attempt_still_stopping`, `item_not_found`)
//!   keep their exact `{"detail": {"code": …}}` shape.

use axum::extract::{Extension, Path as UrlPath, Request, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use downtify_monitor::PolicyError;
use downtify_monitor::download_policy::PolicySong;

use crate::auth::{Principal, PrincipalKind, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::routes::api_path;
use crate::state::AppState;

/// The download-policy routes (`API-28`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/v1/download-policy/exclusions"),
            get(list_exclusions).post(suppress),
        )
        .route(
            &api_path("/v1/download-policy/exclusions/{ident}"),
            axum::routing::delete(resume),
        )
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// `403 {"detail": {"code": "admin_required"}}` (`admin_user`).
fn admin_required() -> ApiError {
    ApiError::Coded {
        status: StatusCode::FORBIDDEN,
        code: "admin_required",
    }
}

/// Revalidate administrator privileges for a sensitive mutation (`admin_user`).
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
        .map_err(internal)?;
    match user {
        Some(found) if found.role == ROLE_ADMIN => Ok(principal.user_id),
        _ => Err(admin_required()),
    }
}

/// The body of a request as a JSON value (`Null` for anything that isn't one).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return Value::Null,
    };
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// A bounded optional text field (`Track`, `max_length`).
fn song_text(body: &Value, key: &str, max: usize) -> ApiResult<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            if text.chars().count() > max {
                return Err(ApiError::Unprocessable(format!(
                    "{key} must be at most {max} characters"
                )));
            }
            Ok(Some(text.clone()))
        }
        Some(_) => Err(ApiError::Unprocessable(format!("{key} must be text"))),
    }
}

/// The required `name` (`Track`, `min_length=1 max_length=500`).
fn song_name(body: &Value) -> ApiResult<String> {
    match body.get("name") {
        Some(Value::String(text)) if !text.is_empty() => {
            if text.chars().count() > 500 {
                return Err(ApiError::Unprocessable(
                    "name must be at most 500 characters".to_string(),
                ));
            }
            Ok(text.clone())
        }
        Some(Value::String(_)) => Err(ApiError::Unprocessable("name must not be empty".into())),
        Some(_) => Err(ApiError::Unprocessable("name must be text".into())),
        None => Err(ApiError::Unprocessable("name is required".into())),
    }
}

/// The optional `artists` list (`Track`, `max_length=20`).
fn song_artists(body: &Value) -> ApiResult<Vec<String>> {
    match body.get("artists") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            if items.len() > 20 {
                return Err(ApiError::Unprocessable(
                    "artists must have at most 20 items".to_string(),
                ));
            }
            let mut artists = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(text) => artists.push(text.clone()),
                    _ => return Err(ApiError::Unprocessable("artists must be text".into())),
                }
            }
            Ok(artists)
        }
        Some(_) => Err(ApiError::Unprocessable("artists must be a list".into())),
    }
}

/// The optional `duration` (`Track`, a float in `0..=86400`).
fn song_duration(body: &Value) -> ApiResult<Option<f64>> {
    let value = match body.get("duration") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value,
    };
    let number = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .ok_or_else(|| ApiError::Unprocessable("duration must be a number".into()))?;
    if !(0.0..=86400.0).contains(&number) {
        return Err(ApiError::Unprocessable(
            "duration must be between 0 and 86400".into(),
        ));
    }
    Ok(Some(number))
}

/// The `Track` a request body carries, as the store reads it (`Track`).
fn parse_song(body: &Value) -> ApiResult<PolicySong> {
    Ok(PolicySong {
        song_id: song_text(body, "song_id", 100)?,
        name: Some(song_name(body)?),
        artist: song_text(body, "artist", 300)?,
        artists: song_artists(body)?,
        album_name: song_text(body, "album_name", 500)?,
        duration: song_duration(body)?,
        ..PolicySong::default()
    })
}

/// A coded `422` (`identity_uncertain`).
fn identity_uncertain() -> ApiError {
    ApiError::Coded {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        code: "identity_uncertain",
    }
}

// ── The routes ──────────────────────────────────────────────────────────

/// `GET /api/v1/download-policy/exclusions` — every blocked exclusion, newest
/// first.
async fn list_exclusions(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let items = state
        .monitor
        .download_policy()
        .exclusions()
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "items": items })))
}

/// `POST /api/v1/download-policy/exclusions` — exclude a track by hand for the
/// calling admin. The store picks the identity, so an unnamed song answers
/// `422 identity_uncertain`.
async fn suppress(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user = require_admin(&state, &principal).await?;
    let body = read_json(request).await;
    let song = parse_song(&body)?;
    match state.monitor.download_policy().suppress(&song, user).await {
        Ok(suppression) => Ok(Json(
            serde_json::to_value(suppression).unwrap_or(Value::Null),
        )),
        Err(PolicyError::IdentityUncertain) => Err(identity_uncertain()),
        Err(err) => Err(internal(err)),
    }
}

/// `DELETE /api/v1/download-policy/exclusions/{ident}` — turn *ident* back on.
/// Answers `409 attempt_still_stopping` while a download attempt has not
/// stopped yet, `404 item_not_found` when there is no such row.
async fn resume(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(ident): UrlPath<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    match state.monitor.download_policy().resume(&ident).await {
        Ok(()) => Ok(Json(json!({ "ok": true }))),
        Err(PolicyError::StillStopping) => Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "attempt_still_stopping",
        }),
        Err(PolicyError::NotFound) => Err(ApiError::Coded {
            status: StatusCode::NOT_FOUND,
            code: "item_not_found",
        }),
        Err(err) => Err(internal(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-download-policy-route-{tag}-{}-{:?}",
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
        state.monitor.ensure_schema().await.unwrap();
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

    async fn exclude(state: &AppState, payload: Value) -> ApiResult<Value> {
        let song = parse_song(&payload)?;
        match state.monitor.download_policy().suppress(&song, 1).await {
            Ok(suppression) => Ok(serde_json::to_value(suppression).unwrap_or(Value::Null)),
            Err(PolicyError::IdentityUncertain) => Err(identity_uncertain()),
            Err(err) => Err(internal(err)),
        }
    }

    #[test]
    fn a_track_body_maps_onto_the_store_song() {
        let song = parse_song(&json!({
            "song_id": "track-123",
            "name": "Song",
            "artist": "Artist",
            "album_name": "Album",
            "duration": 120,
        }))
        .unwrap();
        assert_eq!(song.song_id.as_deref(), Some("track-123"));
        assert_eq!(song.name.as_deref(), Some("Song"));
        assert_eq!(song.artist.as_deref(), Some("Artist"));
        assert_eq!(song.album_name.as_deref(), Some("Album"));
        assert_eq!(song.duration, Some(120.0));
    }

    #[test]
    fn the_body_bounds_follow_the_track_model() {
        // `name` is required and non-empty.
        assert!(parse_song(&json!({})).is_err());
        assert!(parse_song(&json!({ "name": "" })).is_err());
        assert!(parse_song(&json!({ "name": "ok" })).is_ok());
        // Strings are bounded by their `max_length`.
        assert!(parse_song(&json!({ "name": "x".repeat(501) })).is_err());
        assert!(parse_song(&json!({ "name": "ok", "song_id": "x".repeat(101) })).is_err());
        // `duration` is a float in `0..=86400`.
        assert!(parse_song(&json!({ "name": "ok", "duration": -1 })).is_err());
        assert!(parse_song(&json!({ "name": "ok", "duration": 86401 })).is_err());
        assert!(parse_song(&json!({ "name": "ok", "duration": "nope" })).is_err());
        // `artists` is a bounded list of strings.
        assert!(parse_song(&json!({ "name": "ok", "artists": [1, 2] })).is_err());
        let many: Vec<Value> = (0..21).map(|_| json!("a")).collect();
        assert!(parse_song(&json!({ "name": "ok", "artists": many })).is_err());
    }

    #[tokio::test]
    async fn an_exclusion_round_trips_through_the_routes() {
        let (state, dir) = state("round").await;
        let song = json!({
            "song_id": "TrackABC",
            "name": "Home (Jedi Knights Remix)",
            "artist": "Depeche Mode",
            "album_name": "Ultra",
            "duration": 424,
        });

        // Empty at first.
        let listed = state.monitor.download_policy().exclusions().await.unwrap();
        assert!(listed.is_empty());

        // Exclude it.
        let suppression = exclude(&state, song.clone()).await.unwrap();
        let ident = suppression
            .get("id")
            .and_then(Value::as_str)
            .unwrap()
            .to_string();
        assert_eq!(suppression.get("reason"), Some(&json!("manual")));

        // It is listed, and `blocked` reads true.
        let listed = state.monitor.download_policy().exclusions().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, ident);
        assert!(
            state
                .monitor
                .download_policy()
                .blocked(&parse_song(&song).unwrap())
                .await
                .unwrap()
        );

        // Resume clears it.
        state
            .monitor
            .download_policy()
            .resume(&ident)
            .await
            .unwrap();
        let listed = state.monitor.download_policy().exclusions().await.unwrap();
        assert!(listed.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_unnamed_song_is_identity_uncertain() {
        let (state, dir) = state("uncertain").await;
        let error = exclude(&state, json!({ "name": "Song" }))
            .await
            .unwrap_err();
        match error {
            ApiError::Coded { code, .. } => assert_eq!(code, "identity_uncertain"),
            other => panic!("expected a coded refusal, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn resuming_a_missing_row_is_item_not_found() {
        let (state, dir) = state("missing").await;
        let error = state
            .monitor
            .download_policy()
            .resume("no-such-id")
            .await
            .unwrap_err();
        assert!(matches!(error, PolicyError::NotFound));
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
