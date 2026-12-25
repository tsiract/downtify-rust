//! Accounts: your own, everyone's (admins), and the activity log (`API-03`).
//!
//! Reproduces the store-backed half of `downtify/web/routes/accounts.py`: the
//! `/api/me` family (who you are, your username, password, preferences and
//! signing out everywhere), the admin `/api/users` family, and the read side of
//! `/api/activity`. The rule table (`downtify-core`'s
//! [`scopes`](downtify_core::scopes)) has already decided *who may call* these
//! routes; the handlers only check *whose* data it is.
//!
//! It also carries the playback half of the same module (RG-STEP-07):
//! `GET /api/activity/now` and `POST /api/activity/playback` (what every player
//! reports to [`NowPlaying`](crate::now_playing)), and the `/api/playback`
//! family — a user's own players (`sessions`, `transfer`, `command`) and
//! playing in sync (`sync`, delegated to [`SyncGroups`](crate::sync) and pushed
//! to the sockets by [`PlaybackSync`](crate::playback_sync)).
//!
//! Deferred (they need services a later slice introduces): `GET /api/users/stats`
//! (`_build_user_stats`: track ownership, likes, playlists, quota). The
//! `_forget_user_library` fan-out is ported only as far as the stores already
//! present (traffic) and documented inline.

use crate::routes::api_path;
use std::collections::HashMap;

use axum::extract::{Extension, Path as UrlPath, Query, Request, State};
use axum::http::HeaderValue;
use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use downtify_core::scopes::SESSION_COOKIE;
use downtify_db::store::AuthError;
use downtify_db::store::auth::ROLE_USER;

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::now_playing::Report;
use crate::state::AppState;
use crate::sync::SyncError;

/// The setting that lets users share playlists (`access.sharing_enabled`).
const ALLOW_PLAYLIST_SHARING: &str = "allow_playlist_sharing";

/// The actions `POST /api/playback/command` accepts.
const COMMANDS: [&str; 7] = [
    "play", "pause", "next", "previous", "seek", "load", "volume",
];

/// The account, users, activity and playback routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/me"), get(get_me).patch(update_me))
        .route(&api_path("/me/password"), put(change_my_password))
        .route(
            &api_path("/me/preferences"),
            get(get_my_preferences).put(set_my_preferences),
        )
        .route(
            &api_path("/me/sign-out-everywhere"),
            post(sign_out_everywhere),
        )
        .route(&api_path("/users"), get(list_users).post(create_user))
        .route(
            &api_path("/users/{user_id}"),
            patch(update_user).delete(delete_user),
        )
        .route(&api_path("/activity"), get(get_activity))
        .route(&api_path("/activity/now"), get(get_now_playing))
        .route(&api_path("/activity/playback"), post(report_playback))
        .route(&api_path("/playback/sessions"), get(playback_sessions))
        .route(&api_path("/playback/transfer"), post(transfer_playback))
        .route(&api_path("/playback/command"), post(command_playback))
        .route(
            &api_path("/playback/sync"),
            get(get_playback_sync)
                .post(start_playback_sync)
                .delete(stop_playback_sync),
        )
        .route(&api_path("/playback/sync/leave"), post(leave_playback_sync))
        .route(&api_path("/playback/sync/lead"), post(lead_playback_sync))
        .route(
            &api_path("/playback/sync/output"),
            post(output_playback_sync),
        )
}

// ── Small shared helpers ────────────────────────────────────────────────

/// Python truthiness for a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `str(payload.get(key) or '')` the way Python renders it.
fn text_field(payload: &Value, key: &str) -> String {
    match payload.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(value) if !truthy(value) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => if *flag { "True" } else { "False" }.into(),
        Some(other) => other.to_string(),
    }
}

/// `payload.get(key)` for the fields a change may leave untouched: `None` when
/// the key is absent or null (Python's `None`), else its text.
fn optional_text(payload: &Value, key: &str) -> Option<String> {
    match payload.get(key) {
        None | Some(Value::Null) => None,
        Some(_) => Some(text_field(payload, key)),
    }
}

/// The body of a request as an object (`{}` for anything else).
async fn read_json(request: Request) -> Value {
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// `_accounts_on`: `409` when `DOWNTIFY_DISABLE_AUTH` turned accounts off.
fn accounts_on(state: &AppState) -> Result<(), ApiError> {
    if state.auth_disabled {
        return Err(ApiError::Conflict {
            detail: "Accounts are turned off (DOWNTIFY_DISABLE_AUTH)".into(),
            code: None,
        });
    }
    Ok(())
}

/// `_me`: the signed-in account behind the request, or `401`.
fn me(principal: &Principal) -> Result<&Principal, ApiError> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    Ok(principal)
}

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// `_bad`: an [`AuthError`] a request caused becomes `400`; a persistence
/// failure becomes `500`.
fn bad(err: AuthError) -> ApiError {
    match err {
        AuthError::Invalid(message) => ApiError::BadRequest(message),
        AuthError::Db(err) => ApiError::Internal(err.to_string()),
    }
}

/// `DELETE /api/users/{id}` treats "not found" as `404`, anything else as `400`.
fn delete_error(err: AuthError) -> ApiError {
    match err {
        AuthError::Invalid(message) if message.contains("not found") => ApiError::NotFound(message),
        other => bad(other),
    }
}

/// `_sign_out_user`: unpair a user's devices and end their sessions but
/// `keep_session`, closing their sockets.
async fn sign_out_user(state: &AppState, user_id: i64, keep_session: &str) -> Result<(), ApiError> {
    let devices = state
        .stores
        .auth
        .revoke_user(user_id, keep_session)
        .await
        .map_err(internal)?;
    for device_id in devices {
        state.hub.close_device(&device_id);
    }
    if keep_session.is_empty() {
        state.hub.close_user(user_id);
    }
    Ok(())
}

/// `_forget_user_library`: release a deleted account's data.
///
/// Only the traffic counters are ported here; the rest of the Python fan-out
/// (track ownership, likes, manual playlists, saved links, podcasts, listens,
/// play history, Subsonic stars and queue, monitor watches) belongs to the
/// slices that introduce those stores (RG-STEP-05..09).
async fn forget_user_library(state: &AppState, user_id: i64) {
    if let Err(err) = state.stores.traffic.remove_user(user_id).await {
        tracing::warn!("Could not release the traffic of deleted user {user_id}: {err}");
    }
}

// ── Playback helpers ────────────────────────────────────────────────────

/// `_player_key`: how [`NowPlaying`](crate::now_playing) knows a player — its
/// device and its (at most 64 character) id.
fn player_key(device_id: &str, player: &str) -> String {
    format!(
        "{}:{}",
        device_id,
        player.chars().take(64).collect::<String>()
    )
}

/// A string field of a JSON object (`''` when it isn't one).
fn value_text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `_seconds`: *value* as a number of seconds (`>= 0`), or `None`.
fn seconds_of(value: &Value) -> Option<f64> {
    let number = value.as_f64()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    Some(number)
}

/// `_level`: *value* as a volume from 0 to 1, or `None`.
fn level_of(value: &Value) -> Option<f64> {
    let number = value.as_f64()?;
    if !number.is_finite() || !(0.0..=1.0).contains(&number) {
        return None;
    }
    Some(number)
}

/// `float(payload.get('position') or 0)` — `0.0` for anything that isn't one.
fn position_of(value: Option<&Value>) -> f64 {
    match value {
        None | Some(Value::Null) => 0.0,
        Some(value) if !truthy(value) => 0.0,
        Some(Value::Bool(flag)) => {
            if *flag {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse::<f64>().unwrap_or(0.0),
        Some(_) => 0.0,
    }
}

/// The `detail` and status a [`SyncError`] answers with.
fn sync_error(err: SyncError) -> ApiError {
    let message = err.message().to_string();
    match err.status() {
        404 => ApiError::NotFound(message),
        409 => ApiError::Conflict {
            detail: message,
            code: None,
        },
        _ => ApiError::BadRequest(message),
    }
}

/// `_broadcast_playback_state`: tell the user's sockets how the player known as
/// *key* stands — its session without `queue`, or `stopped`.
async fn broadcast_playback_state(state: &AppState, user_id: i64, key: &str) {
    let message = match state.now_playing.session(user_id, key) {
        None => json!({ "type": "playback_state", "id": key, "stopped": true }),
        Some(mut session) => {
            if let Some(object) = session.as_object_mut() {
                object.remove("queue");
            }
            json!({ "type": "playback_state", "session": session })
        }
    };
    state.hub.send_user(user_id, &message);
}

// ── You ─────────────────────────────────────────────────────────────────

/// `GET /api/me` — `{user, preferences, playlist_sharing}`.
async fn get_me(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?;
    let user = state.stores.auth.get(me.user_id).await.map_err(internal)?;
    let Some(user) = user else {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    };
    let preferences = state
        .stores
        .auth
        .preferences(me.user_id)
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "user": serde_json::to_value(user).unwrap_or(Value::Null),
        "preferences": Value::Object(preferences),
        "playlist_sharing": state.settings.flag(ALLOW_PLAYLIST_SHARING, true),
    })))
}

/// `PATCH /api/me` — change your own username.
async fn update_me(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    accounts_on(&state)?;
    let me = me(&principal)?.clone();
    // Read the address and the headers before the body consumes the request (a
    // `&Request` may not be held across an `await`).
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;

    let username = optional_text(&payload, "username");
    let user = state
        .stores
        .auth
        .update(me.user_id, username.as_deref(), None)
        .await
        .map_err(bad)?;
    if user.username != me.username {
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            "user_updated",
            &user.username,
            Some(json!({ "from": me.username, "to": user.username })),
        )
        .await;
    }
    Ok(Json(json!({
        "user": serde_json::to_value(user).unwrap_or(Value::Null),
    })))
}

/// `PUT /api/me/password` — change your own password.
async fn change_my_password(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    accounts_on(&state)?;
    let me = me(&principal)?.clone();
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let wait = state.login_limiter.retry_after(&ip);
    if wait > 0 {
        return Err(ApiError::too_many(wait));
    }

    let payload = read_json(request).await;
    let current = text_field(&payload, "current_password");
    let ok = state
        .stores
        .auth
        .check_password(me.user_id, &current)
        .await
        .map_err(internal)?;
    if !ok {
        state.login_limiter.fail(&ip);
        return Err(ApiError::Forbidden("The current password is wrong".into()));
    }

    state
        .stores
        .auth
        .set_password(me.user_id, &text_field(&payload, "new_password"))
        .await
        .map_err(bad)?;
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "password_changed",
        &me.username,
        None,
    )
    .await;

    let user = state.stores.auth.get(me.user_id).await.map_err(internal)?;
    Ok(Json(json!({
        "user": user.map(|u| serde_json::to_value(u).unwrap_or(Value::Null)).unwrap_or(Value::Null),
    })))
}

/// `GET /api/me/preferences` — your stored preferences.
async fn get_my_preferences(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?;
    let preferences = state
        .stores
        .auth
        .preferences(me.user_id)
        .await
        .map_err(internal)?;
    Ok(Json(Value::Object(preferences)))
}

/// `PUT /api/me/preferences` — merge keys into your preferences.
async fn set_my_preferences(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?;
    let payload = read_json(request).await;
    let merged = state
        .stores
        .auth
        .set_preferences(me.user_id, &payload)
        .await
        .map_err(internal)?;
    Ok(Json(Value::Object(merged)))
}

/// `POST /api/me/sign-out-everywhere` — unpair every app and sign out every
/// browser of yours, this one included.
async fn sign_out_everywhere(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Response> {
    accounts_on(&state)?;
    let me = me(&principal)?;
    sign_out_user(&state, me.user_id, "").await?;
    state.now_playing.forget_user(me.user_id);
    tracing::info!("User {} signed out everywhere", me.username);

    let mut response = Json(json!({ "revoked": true })).into_response();
    if let Ok(value) = HeaderValue::from_str(&format!("{SESSION_COOKIE}=; Path=/; Max-Age=0")) {
        response.headers_mut().append(SET_COOKIE, value);
    }
    Ok(response)
}

// ── Everyone (admins) ───────────────────────────────────────────────────

/// `_with_devices`: each account plus how many apps it paired.
///
/// `user_folder_service.folders()` (the per-user download folder, issue #695)
/// is a later slice, so no `folder` key is added yet.
async fn with_devices(
    state: &AppState,
    users: Vec<downtify_db::store::PublicUser>,
) -> ApiResult<Json<Value>> {
    let devices = state
        .stores
        .auth
        .list_devices(None)
        .await
        .map_err(internal)?;
    let mut counts: HashMap<i64, u64> = HashMap::new();
    for device in &devices {
        *counts.entry(device.user_id).or_insert(0) += 1;
    }
    let rows: Vec<Value> = users
        .iter()
        .map(|user| {
            let mut row = serde_json::to_value(user).unwrap_or(Value::Null);
            if let Some(object) = row.as_object_mut() {
                object.insert(
                    "devices".into(),
                    Value::Number(counts.get(&user.id).copied().unwrap_or(0).into()),
                );
            }
            row
        })
        .collect();
    Ok(Json(Value::Array(rows)))
}

/// `GET /api/users` — every account, with how many apps each paired.
async fn list_users(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    accounts_on(&state)?;
    let users = state.stores.auth.list().await.map_err(internal)?;
    with_devices(&state, users).await
}

/// `POST /api/users` — add an account.
async fn create_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    accounts_on(&state)?;
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;

    let chosen = text_field(&payload, "role");
    let role = if chosen.is_empty() {
        ROLE_USER.to_string()
    } else {
        chosen
    };
    let user = state
        .stores
        .auth
        .create(
            &text_field(&payload, "username"),
            &text_field(&payload, "password"),
            &role,
        )
        .await
        .map_err(bad)?;
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "user_created",
        &user.username,
        Some(json!({ "role": user.role })),
    )
    .await;
    tracing::info!("Created user {} ({})", user.username, user.role);
    Ok(Json(serde_json::to_value(user).unwrap_or(Value::Null)))
}

/// `PATCH /api/users/{user_id}` — change an account.
async fn update_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(user_id): UrlPath<i64>,
    request: Request,
) -> ApiResult<Json<Value>> {
    accounts_on(&state)?;
    let me = me(&principal)?.clone();
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let cookie = auth::cookie_value(&request, SESSION_COOKIE).unwrap_or_default();
    let payload = read_json(request).await;

    let before = state.stores.auth.get(user_id).await.map_err(internal)?;
    let Some(before) = before else {
        return Err(ApiError::NotFound("User not found".into()));
    };

    let username = optional_text(&payload, "username");
    let role = optional_text(&payload, "role");
    let user = state
        .stores
        .auth
        .update(user_id, username.as_deref(), role.as_deref())
        .await
        .map_err(bad)?;

    if truthy(&payload["password"]) {
        state
            .stores
            .auth
            .set_password(user_id, &text_field(&payload, "password"))
            .await
            .map_err(bad)?;
        // A new password signs that user out of every browser but this one,
        // when it is the caller's own.
        let keep = if user_id == me.user_id {
            cookie.as_str()
        } else {
            ""
        };
        state
            .stores
            .auth
            .end_user_sessions(user_id, keep)
            .await
            .map_err(internal)?;
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            "password_changed",
            &user.username,
            None,
        )
        .await;
    }

    let mut changes = Map::new();
    if before.username != user.username {
        changes.insert(
            "username".into(),
            json!({ "from": before.username.clone(), "to": user.username.clone() }),
        );
    }
    if before.role != user.role {
        changes.insert(
            "role".into(),
            json!({ "from": before.role.clone(), "to": user.role.clone() }),
        );
    }
    if !changes.is_empty() {
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            "user_updated",
            &user.username,
            Some(Value::Object(changes)),
        )
        .await;
    }

    let found = state.stores.auth.get(user_id).await.map_err(internal)?;
    let result = found.unwrap_or(user);
    Ok(Json(serde_json::to_value(result).unwrap_or(Value::Null)))
}

/// `DELETE /api/users/{user_id}` — delete an account.
async fn delete_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(user_id): UrlPath<i64>,
    request: Request,
) -> ApiResult<Json<Value>> {
    accounts_on(&state)?;
    let me = me(&principal)?.clone();
    if user_id == me.user_id {
        return Err(ApiError::BadRequest(
            "You cannot delete your own account".into(),
        ));
    }
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();

    let user = state
        .stores
        .auth
        .delete(user_id)
        .await
        .map_err(delete_error)?;
    sign_out_user(&state, user_id, "").await?;
    state.now_playing.forget_user(user_id);
    forget_user_library(&state, user_id).await;
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "user_deleted",
        &user.username,
        None,
    )
    .await;
    tracing::info!("Deleted user {}", user.username);
    Ok(Json(json!({ "id": user_id, "deleted": true })))
}

// ── Activity ────────────────────────────────────────────────────────────

/// The `GET /api/activity` query.
#[derive(Debug, serde::Deserialize)]
struct ActivityQuery {
    limit: Option<i64>,
    before: Option<i64>,
    user_id: Option<i64>,
    kind: Option<String>,
}

/// `GET /api/activity` — the activity log, newest first: `{entries, next}`.
///
/// The Python handler answers `503 "Starting up"` while the log is missing; the
/// Rust store always exists, so there is nothing to wait for.
async fn get_activity(
    State(state): State<AppState>,
    Query(query): Query<ActivityQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(100);
    let before = query.before.unwrap_or(0).max(0);
    let user_id = query.user_id.unwrap_or(0).max(0);
    let kinds: Vec<String> = query
        .kind
        .as_deref()
        .filter(|kind| !kind.is_empty())
        .map(|kind| {
            kind.split(',')
                .filter(|part| activity_service::KINDS.contains(part))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let page = state
        .stores
        .activity
        .entries(limit, before, user_id, &kinds)
        .await
        .map_err(internal)?;
    Ok(Json(serde_json::to_value(page).unwrap_or(Value::Null)))
}

/// `GET /api/activity/now` — what every player is playing now.
async fn get_now_playing(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(Value::Array(state.now_playing.active())))
}

/// `POST /api/activity/playback` — a player says what it's playing.
async fn report_playback(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;

    let state_name = {
        let given = text_field(&payload, "state");
        if given.is_empty() {
            "playing".to_string()
        } else {
            given
        }
    };
    if !matches!(state_name.as_str(), "playing" | "paused" | "stopped") {
        return Err(ApiError::BadRequest("Unknown state".into()));
    }
    let raw_track = payload.get("track").cloned().unwrap_or(Value::Null);
    let track = Value::Object(activity_service::clean_track(&raw_track));
    if state_name != "stopped" && !(track.get("file").is_some() || track.get("track_id").is_some())
    {
        return Err(ApiError::BadRequest("track is required".into()));
    }
    let position = position_of(payload.get("position"));
    let client = activity_service::label_for(
        &state.stores,
        &headers,
        Some(&principal),
        payload
            .get("device_name")
            .and_then(Value::as_str)
            .unwrap_or(""),
        &ip,
    )
    .await;
    let given = text_field(&payload, "player");
    let player = if !given.is_empty() {
        given
    } else if !me.device_id.is_empty() {
        me.device_id.clone()
    } else {
        "web".to_string()
    };
    let key = player_key(&me.device_id, &player);
    let started = state.now_playing.report(Report {
        user_id: me.user_id,
        username: me.username.clone(),
        player: key.clone(),
        client,
        state: state_name.clone(),
        track: track.clone(),
        position,
        ip: ip.clone(),
        queue: activity_service::clean_queue(payload.get("queue").unwrap_or(&Value::Null)),
        volume: activity_service::clean_volume(payload.get("volume").unwrap_or(&Value::Null)),
    });
    if started {
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            "playback",
            &activity_service::track_label(&track),
            Some(json!({ "track": track })),
        )
        .await;
    }
    broadcast_playback_state(&state, me.user_id, &key).await;
    state
        .playback_sync
        .after_report(me.user_id, &key, &state_name)
        .await;
    Ok(Json(json!({ "ok": true })))
}

/// The `GET /api/playback/sessions` query.
#[derive(Debug, serde::Deserialize)]
struct SessionsQuery {
    player: Option<String>,
}

/// `GET /api/playback/sessions?player=` — the user's own players.
async fn playback_sessions(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<SessionsQuery>,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let own = match query.player.as_deref() {
        Some(player) if !player.is_empty() => player_key(&me.device_id, player),
        _ => String::new(),
    };
    let mut sessions = state.now_playing.sessions(me.user_id);
    for session in &mut sessions {
        let current = session.get("id").and_then(Value::as_str) == Some(own.as_str());
        if let Some(object) = session.as_object_mut() {
            object.insert("current".into(), Value::Bool(current));
        }
    }
    Ok(Json(Value::Array(sessions)))
}

/// `POST /api/playback/transfer` — this device took over that player's song.
async fn transfer_playback(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;
    let session_id = text_field(&payload, "id");
    let source = state
        .now_playing
        .sessions(me.user_id)
        .into_iter()
        .find(|session| session.get("id").and_then(Value::as_str) == Some(session_id.as_str()));
    let Some(source) = source else {
        return Err(ApiError::NotFound("No such player".into()));
    };
    let client = activity_service::label_for(
        &state.stores,
        &headers,
        Some(&principal),
        payload
            .get("device_name")
            .and_then(Value::as_str)
            .unwrap_or(""),
        &ip,
    )
    .await;
    state.hub.send_user(
        me.user_id,
        &json!({
            "type": "playback_transferred",
            "id": source.get("id").cloned().unwrap_or(Value::Null),
            "player": source.get("player").cloned().unwrap_or(Value::Null),
            "to": client,
        }),
    );
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/playback/command` — drive one of the user's own players.
async fn command_playback(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;

    let action = text_field(&payload, "action");
    if !COMMANDS.contains(&action.as_str()) {
        return Err(ApiError::BadRequest("Unknown action".into()));
    }
    let position = seconds_of(payload.get("position").unwrap_or(&Value::Null));
    if action == "seek" && position.is_none() {
        return Err(ApiError::BadRequest(
            "position is required (seconds)".into(),
        ));
    }
    if action == "load"
        && payload
            .get("position")
            .is_some_and(|value| !value.is_null())
        && position.is_none()
    {
        return Err(ApiError::BadRequest("Bad position".into()));
    }
    let queue = if action == "load" {
        activity_service::clean_queue(payload.get("queue").unwrap_or(&Value::Null))
    } else {
        None
    };
    if action == "load" && !queue.as_ref().is_some_and(|queue| truthy(&queue["items"])) {
        return Err(ApiError::BadRequest("queue is required".into()));
    }
    let level = level_of(payload.get("level").unwrap_or(&Value::Null));
    if action == "volume" && level.is_none() {
        return Err(ApiError::BadRequest("level is required (0 to 1)".into()));
    }

    let session_id = text_field(&payload, "id");
    let mut chosen = state
        .now_playing
        .sessions(me.user_id)
        .into_iter()
        .find(|session| session.get("id").and_then(Value::as_str) == Some(session_id.as_str()))
        .map(|session| (value_text(&session, "id"), value_text(&session, "player")));
    if chosen.is_none()
        && action == "volume"
        && let Some(entry) = state.sync_groups.presence.get(me.user_id, &session_id)
    {
        chosen = Some((entry.id, entry.player));
    }
    let Some((id, player)) = chosen else {
        return Err(ApiError::NotFound("No such player".into()));
    };

    let from = activity_service::label_for(
        &state.stores,
        &headers,
        Some(&principal),
        payload
            .get("device_name")
            .and_then(Value::as_str)
            .unwrap_or(""),
        &ip,
    )
    .await;
    let mut message = Map::new();
    message.insert("type".into(), json!("playback_command"));
    message.insert("id".into(), json!(id));
    message.insert("player".into(), json!(player));
    message.insert("action".into(), json!(action));
    message.insert("from".into(), json!(from));
    if action == "seek" {
        message.insert("position".into(), json!(position));
    }
    if action == "volume" {
        message.insert("level".into(), json!(level));
    }
    if let Some(queue) = queue {
        message.insert("position".into(), json!(position.unwrap_or(0.0)));
        message.insert("queue".into(), queue);
    }
    state.hub.send_user(me.user_id, &Value::Object(message));
    Ok(Json(json!({ "ok": true })))
}

// ── Playing in sync ─────────────────────────────────────────────────────

/// `GET /api/playback/sync` — the user's sync group, or `null`.
async fn get_playback_sync(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let outcome = state.sync_groups.check(me.user_id);
    state
        .playback_sync
        .publish(me.user_id, outcome.clone())
        .await;
    Ok(Json(outcome.group.unwrap_or(Value::Null)))
}

/// `POST /api/playback/sync` — the user's players play in sync. Replaces any
/// group.
async fn start_playback_sync(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let payload = read_json(request).await;
    let members: Vec<String> = payload
        .get("members")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let group = state
        .sync_groups
        .create(me.user_id, &text_field(&payload, "leader"), &members)
        .map_err(sync_error)?;
    state
        .playback_sync
        .send_group(me.user_id, Some(&group), None);
    state.playback_sync.refresh_queue(me.user_id, &group).await;
    Ok(Json(group))
}

/// `POST /api/playback/sync/leave` — that member leaves the group.
async fn leave_playback_sync(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let payload = read_json(request).await;
    let outcome = state
        .sync_groups
        .leave(me.user_id, &text_field(&payload, "id"));
    state.playback_sync.send_group(
        me.user_id,
        outcome.group.as_ref(),
        outcome.handover.as_ref(),
    );
    Ok(Json(outcome.group.unwrap_or(Value::Null)))
}

/// `POST /api/playback/sync/lead` — a member asks to become the leader.
async fn lead_playback_sync(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let payload = read_json(request).await;
    let claim = payload.get("claim") == Some(&Value::Bool(true));
    let take = payload.get("take") == Some(&Value::Bool(true));
    let id = text_field(&payload, "id");
    if claim || take {
        state.playback_sync.refresh_leader(me.user_id).await;
    }
    let outcome = if claim {
        state.sync_groups.claim(me.user_id, &id)
    } else if take {
        state.sync_groups.take(me.user_id, &id)
    } else {
        state.sync_groups.lead(me.user_id, &id)
    }
    .map_err(sync_error)?;
    state
        .playback_sync
        .publish(me.user_id, outcome.clone())
        .await;
    Ok(Json(outcome.group.unwrap_or(Value::Null)))
}

/// `POST /api/playback/sync/output` — only those members sound.
async fn output_playback_sync(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    let payload = read_json(request).await;
    let raw = payload.get("ids").cloned().unwrap_or(Value::Null);
    let ids = if raw == Value::String("all".to_string()) {
        raw
    } else {
        Value::Array(
            raw.as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| item.is_string())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
        )
    };
    state.playback_sync.refresh_leader(me.user_id).await;
    let outcome = state
        .sync_groups
        .set_output(me.user_id, &ids)
        .map_err(sync_error)?;
    state
        .playback_sync
        .publish(me.user_id, outcome.clone())
        .await;
    Ok(Json(outcome.group.unwrap_or(Value::Null)))
}

/// `DELETE /api/playback/sync` — ends the user's group.
async fn stop_playback_sync(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let me = me(&principal)?.clone();
    state.sync_groups.end(me.user_id);
    state.playback_sync.send_group(me.user_id, None, None);
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_text_skips_absent_and_null() {
        let payload = json!({ "username": "sam", "role": null, "password": "" });
        assert_eq!(optional_text(&payload, "username"), Some("sam".to_string()));
        assert_eq!(optional_text(&payload, "role"), None);
        assert_eq!(optional_text(&payload, "password"), Some(String::new()));
        assert_eq!(optional_text(&payload, "missing"), None);
    }

    #[test]
    fn invalid_becomes_bad_request_but_not_found_is_404() {
        assert!(matches!(
            bad(AuthError::Invalid("Unknown role".into())),
            ApiError::BadRequest(_)
        ));
        assert!(matches!(
            delete_error(AuthError::Invalid("User not found".into())),
            ApiError::NotFound(_)
        ));
        assert!(matches!(
            delete_error(AuthError::Invalid(
                "The last admin cannot be deleted".into()
            )),
            ApiError::BadRequest(_)
        ));
    }

    #[test]
    fn a_player_is_known_by_its_device_and_at_most_64_characters() {
        assert_eq!(player_key("d9", "web"), "d9:web");
        assert_eq!(player_key("", "web"), ":web");
        let long = "x".repeat(80);
        assert_eq!(player_key("d9", &long), format!("d9:{}", "x".repeat(64)));
    }

    #[test]
    fn seconds_and_levels_reject_what_is_not_a_number_in_range() {
        assert_eq!(seconds_of(&json!(12.5)), Some(12.5));
        assert_eq!(seconds_of(&json!(0)), Some(0.0));
        assert_eq!(seconds_of(&json!(-1)), None);
        assert_eq!(seconds_of(&json!(true)), None);
        assert_eq!(seconds_of(&json!("3")), None);

        assert_eq!(level_of(&json!(0.5)), Some(0.5));
        assert_eq!(level_of(&json!(1)), Some(1.0));
        assert_eq!(level_of(&json!(1.5)), None);
        assert_eq!(level_of(&json!(-0.1)), None);
        assert_eq!(level_of(&json!(false)), None);
    }

    #[test]
    fn a_position_is_a_number_the_way_python_reads_it() {
        assert_eq!(position_of(None), 0.0);
        assert_eq!(position_of(Some(&Value::Null)), 0.0);
        assert_eq!(position_of(Some(&json!(0))), 0.0);
        assert_eq!(position_of(Some(&json!(4.2))), 4.2);
        assert_eq!(position_of(Some(&json!(true))), 1.0);
        assert_eq!(position_of(Some(&json!("7"))), 7.0);
        assert_eq!(position_of(Some(&json!("nope"))), 0.0);
        assert_eq!(position_of(Some(&json!({}))), 0.0);
    }

    #[test]
    fn a_sync_error_keeps_the_status_the_api_documents() {
        assert!(matches!(
            sync_error(SyncError::UnknownPlayer("No such player".into())),
            ApiError::NotFound(_)
        ));
        assert!(matches!(
            sync_error(SyncError::LeaderStillThere("busy".into())),
            ApiError::Conflict { .. }
        ));
        assert!(matches!(
            sync_error(SyncError::TooFewPlayers("one".into())),
            ApiError::BadRequest(_)
        ));
        assert!(matches!(
            sync_error(SyncError::NoOutput("none".into())),
            ApiError::BadRequest(_)
        ));
    }
}
