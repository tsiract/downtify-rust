//! HTTP routes for storage quotas (`API-18`).
//!
//! Ports `downtify/web/routes/storage_quota.py`; the rules and the store live in
//! [`downtify_db::store::storage_quota`] (the Rust home of
//! `downtify/auth/storage_quota.py`), and the request-side view is the
//! `storage_status` join below.
//!
//! * `GET /api/me/storage` — the signed-in account's usage and quota (a browser
//!   or a paired app); `401` when nobody is signed in.
//! * `GET /api/users/storage` — every account's usage and quota, and the default
//!   (admins). `default` is `null` when there is none.
//! * `PUT /api/users/storage/default` — `{quota_bytes}`: the default quota,
//!   `null` (or `-1`) for none (admins); `400` on a nonsense quota.
//! * `PUT /api/users/{user_id}/storage` — `{quota_bytes}`: an account's own
//!   quota, `-1` for unlimited, `null` to follow the default (admins); `404`
//!   when the account is unknown, `400` on a nonsense quota.
//! * `POST /api/users/{user_id}/storage/reset` — forget what an account
//!   downloaded so it counts nothing again; no file is deleted (admins); `404`
//!   when the account is unknown.
//!
//! The auth rule table classifies `GET /api/me/storage` as `Client` and the
//! `/api/users/storage*` family as `Admin`, so the handlers only check *whose*
//! data it is and never re-check the role, mirroring Python.
//!
//! The status join itself lives on [`crate::quota::QuotaContext`], shared with
//! the download-side enforcement that refuses an out-of-space account with a
//! `507` (`crate::quota`, `SEC-AUTH-11`).
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//! the `500` "Quotas are not ready" / "Sign-in is not ready" paths have no Rust
//! equivalent — the stores always exist.

use axum::extract::{Extension, Path as UrlPath, Request, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use downtify_db::store::PublicUser;
use downtify_db::store::storage_quota::{QuotaError, format_bytes};

use crate::activity_service;
use crate::auth::{self, Principal, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::quota::QuotaContext;
use crate::routes::api_path;
use crate::state::AppState;

/// The storage-quota routes (`API-18`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/me/storage"), get(my_storage))
        .route(&api_path("/users/storage"), get(everyone_storage))
        .route(&api_path("/users/storage/default"), put(set_default_quota))
        .route(&api_path("/users/{user_id}/storage"), put(set_user_quota))
        .route(
            &api_path("/users/{user_id}/storage/reset"),
            post(reset_user_usage),
        )
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// `_quotas`/`_users`'s "not ready" is impossible in Rust: the store always
/// exists. A quota the account sent that can't be stored is `400`; anything
/// else is `500`.
fn quota_error(err: QuotaError) -> ApiError {
    match err {
        QuotaError::Invalid(message) => ApiError::BadRequest(message),
        QuotaError::Db(err) => ApiError::Internal(err.to_string()),
    }
}

/// The signed-in account, or `401` (`my_storage`'s sign-in check).
fn require_user(principal: &Principal) -> ApiResult<i64> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    Ok(principal.user_id)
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

/// `_user_or_404`: the account with `user_id`, or `404`.
async fn user_or_404(state: &AppState, user_id: i64) -> ApiResult<PublicUser> {
    match state.stores.auth.get(user_id).await.map_err(internal)? {
        Some(user) => Ok(user),
        None => Err(ApiError::NotFound("User not found".into())),
    }
}

/// `_label`: how a stored quota reads in the activity log.
fn label(value: Option<i64>) -> String {
    match value {
        None => "default".to_string(),
        Some(value) if value < 0 => "unlimited".to_string(),
        Some(value) => format_bytes(value),
    }
}

/// `_everyone`: every account's status plus the default.
async fn everyone(state: &AppState) -> ApiResult<Value> {
    let ctx = QuotaContext::from_state(state);
    let sizes = ctx.library_live_sizes().await;
    let users = state.stores.auth.list().await.map_err(internal)?;
    let mut rows: Vec<Value> = Vec::new();
    for user in users {
        let status = ctx
            .storage_status(user.id, user.role == ROLE_ADMIN, Some(&sizes))
            .await?;
        rows.push(user_row(&user, status));
    }
    let default = state
        .stores
        .storage_quotas
        .default()
        .await
        .map_err(internal)?;
    Ok(json!({ "default": default, "users": rows }))
}

/// One `_everyone` row: the account plus its status (`{id, username, role,
/// **status}`).
fn user_row(user: &PublicUser, status: Value) -> Value {
    let mut row = Map::new();
    row.insert("id".into(), json!(user.id));
    row.insert("username".into(), json!(user.username));
    row.insert("role".into(), json!(user.role));
    if let Value::Object(status) = status {
        for (key, value) in status {
            row.insert(key, value);
        }
    }
    Value::Object(row)
}

/// `reset_usage`: forget which files *user_id* downloaded (deletes nothing) and
/// poke the apps' feed for each path; returns how many rows went.
async fn reset_usage(state: &AppState, user_id: i64) -> ApiResult<u64> {
    let owners = &state.stores.track_owners;
    let paths = owners.owned_paths(user_id).await.map_err(internal)?;
    let removed = owners.remove_user(user_id).await.map_err(internal)?;
    // Their own library (per_user_library) may have shrunk: the apps learn it
    // from the feed.
    let mut sorted: Vec<String> = paths.into_iter().collect();
    sorted.sort();
    for path in sorted {
        if let Err(err) = state.stores.library_sync.touch(&path).await {
            tracing::debug!("Could not touch {path}: {err}");
        }
    }
    Ok(removed)
}

// ── The routes ──────────────────────────────────────────────────────────

/// `GET /api/me/storage` — the signed-in account's own usage and quota.
async fn my_storage(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let user_id = require_user(&principal)?;
    let status = QuotaContext::from_state(&state)
        .storage_status(user_id, principal.is_admin(), None)
        .await?;
    Ok(Json(status))
}

/// `GET /api/users/storage` — every account's usage and quota, and the default.
async fn everyone_storage(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(everyone(&state).await?))
}

/// `PUT /api/users/storage/default` — the quota of every user without one of
/// their own; `null` (or `-1`) for none.
async fn set_default_quota(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;

    let quotas = &state.stores.storage_quotas;
    let before = quotas.default().await.map_err(internal)?;
    let given = payload.get("quota_bytes").cloned().unwrap_or(Value::Null);
    let after = quotas.set_default(&given).await.map_err(quota_error)?;
    if before != after {
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            "settings_changed",
            "Default storage quota",
            Some(json!({
                "storage_quota_default": { "from": label(before), "to": label(after) },
            })),
        )
        .await;
        tracing::info!("Default storage quota: {}", label(after));
    }
    Ok(Json(everyone(&state).await?))
}

/// `PUT /api/users/{user_id}/storage` — *user_id*'s own quota in bytes, `-1` for
/// unlimited, `null` to follow the default. Returns their status.
async fn set_user_quota(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(user_id): UrlPath<i64>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user = user_or_404(&state, user_id).await?;
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;

    let quotas = &state.stores.storage_quotas;
    let before = quotas.get(user_id).await.map_err(internal)?;
    let given = payload.get("quota_bytes").cloned().unwrap_or(Value::Null);
    let after = quotas.set(user_id, &given).await.map_err(quota_error)?;
    if before != after {
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            "user_updated",
            &user.username,
            Some(json!({
                "storage_quota": { "from": label(before), "to": label(after) },
            })),
        )
        .await;
    }
    let status = QuotaContext::from_state(&state)
        .storage_status(user_id, user.role == ROLE_ADMIN, None)
        .await?;
    Ok(Json(status))
}

/// `POST /api/users/{user_id}/storage/reset` — forget which files *user_id*
/// downloaded, so their usage starts from zero. The files stay in the library.
async fn reset_user_usage(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(user_id): UrlPath<i64>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user = user_or_404(&state, user_id).await?;
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();

    let removed = reset_usage(&state, user_id).await?;
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "user_updated",
        &user.username,
        Some(json!({
            "storage_usage_reset": { "from": removed, "to": 0 },
        })),
    )
    .await;
    tracing::info!(
        "Storage usage of {} reset ({removed} file(s) forgotten)",
        user.username
    );
    let status = QuotaContext::from_state(&state)
        .storage_status(user_id, user.role == ROLE_ADMIN, None)
        .await?;
    Ok(Json(status))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashMap;

    use axum::body::Body;
    use axum::http::{Method, Request as HttpRequest};
    use downtify_core::env::Paths;
    use downtify_core::scopes::{Scope, classify};
    use downtify_db::store::library_sync::SyncInput;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    const GB: i64 = 1024 * 1024 * 1024;
    const MB: i64 = 1024 * 1024;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> AppState {
        let dir = std::env::temp_dir().join(format!(
            "downtify-storage-{tag}-{}-{:?}",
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
        state
    }

    /// A signed-in account with the given role.
    fn principal(id: i64, role: &str) -> Principal {
        Principal {
            kind: PrincipalKind::Session,
            scope: if role == ROLE_ADMIN {
                Scope::Admin
            } else {
                Scope::User
            },
            device_id: String::new(),
            user_id: id,
            username: "ana".into(),
            role: role.into(),
        }
    }

    fn user(id: i64) -> Principal {
        principal(id, "user")
    }

    fn admin(id: i64) -> Principal {
        principal(id, ROLE_ADMIN)
    }

    /// Add an account and return its id.
    async fn add_user(state: &AppState, name: &str, role: &str) -> i64 {
        state
            .stores
            .auth
            .create(name, "secret-pass", role)
            .await
            .unwrap()
            .id
    }

    /// A JSON request carrying `body`.
    fn json_request(method: Method, body: Value) -> Request {
        HttpRequest::builder()
            .method(method)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// A `PUT` request carrying `body`.
    fn put_json(body: Value) -> Request {
        json_request(Method::PUT, body)
    }

    /// A `POST` request carrying `body`.
    fn post_json(body: Value) -> Request {
        json_request(Method::POST, body)
    }

    /// Set the default quota through the handler.
    async fn set_default(state: &AppState, body: Value) -> ApiResult<Json<Value>> {
        set_default_quota(State(state.clone()), Extension(admin(1)), put_json(body)).await
    }

    /// Set *user_id*'s own quota through the handler.
    async fn set_quota(state: &AppState, user_id: i64, body: Value) -> ApiResult<Json<Value>> {
        set_user_quota(
            State(state.clone()),
            Extension(admin(1)),
            UrlPath(user_id),
            put_json(body),
        )
        .await
    }

    /// Reset *user_id*'s usage through the handler.
    async fn reset(state: &AppState, user_id: i64) -> ApiResult<Json<Value>> {
        reset_user_usage(
            State(state.clone()),
            Extension(admin(1)),
            UrlPath(user_id),
            post_json(json!({})),
        )
        .await
    }

    // ── The status join ────────────────────────────────────────────────

    #[tokio::test]
    async fn usage_is_what_the_account_downloaded() {
        let state = state("usage").await;
        let uid = add_user(&state, "ana", "user").await;
        state
            .stores
            .track_owners
            .add("key-a", uid, "A.mp3")
            .await
            .unwrap();
        state
            .stores
            .track_owners
            .add("key-b", uid, "B.mp3")
            .await
            .unwrap();
        // `key-gone` is owned but no longer in the library: it counts nothing.
        state
            .stores
            .track_owners
            .add("key-gone", uid, "Gone.mp3")
            .await
            .unwrap();

        let sizes: HashMap<String, i64> = [
            ("key-a".to_string(), 400 * MB),
            ("key-b".to_string(), 200 * MB),
            ("key-c".to_string(), MB),
        ]
        .into_iter()
        .collect();
        let status = QuotaContext::from_state(&state)
            .storage_status(uid, false, Some(&sizes))
            .await
            .unwrap();
        assert_eq!(status["used"], json!(600 * MB));
        assert_eq!(status["unlimited"], json!(true));
    }

    #[tokio::test]
    async fn a_default_quota_limits_a_user_but_never_an_admin() {
        let state = state("default").await;
        let uid = add_user(&state, "ana", "user").await;
        state
            .stores
            .track_owners
            .add("key-a", uid, "A.mp3")
            .await
            .unwrap();

        let sizes: HashMap<String, i64> = [("key-a".to_string(), 600 * MB)].into_iter().collect();
        state
            .stores
            .storage_quotas
            .set_default(&json!(500 * MB))
            .await
            .unwrap();

        // Out of space: the user is over the default.
        let status = QuotaContext::from_state(&state)
            .storage_status(uid, false, Some(&sizes))
            .await
            .unwrap();
        assert_eq!(status["limit"], json!(500 * MB));
        assert_eq!(status["source"], json!("default"));
        assert_eq!(status["exceeded"], json!(true));
        assert_eq!(status["remaining"], json!(0));

        // An admin is never limited.
        let admin_status = QuotaContext::from_state(&state)
            .storage_status(uid, true, Some(&sizes))
            .await
            .unwrap();
        assert_eq!(admin_status["unlimited"], json!(true));
        assert_eq!(admin_status["source"], json!("admin"));
    }

    #[tokio::test]
    async fn an_own_quota_beats_the_default() {
        let state = state("own").await;
        let uid = add_user(&state, "ana", "user").await;
        state
            .stores
            .storage_quotas
            .set_default(&json!(500 * MB))
            .await
            .unwrap();
        state
            .stores
            .storage_quotas
            .set(uid, &json!(GB))
            .await
            .unwrap();

        let sizes: HashMap<String, i64> = [("key-a".to_string(), 600 * MB)].into_iter().collect();
        let status = QuotaContext::from_state(&state)
            .storage_status(uid, false, Some(&sizes))
            .await
            .unwrap();
        assert_eq!(status["limit"], json!(GB));
        assert_eq!(status["source"], json!("user"));
        assert_eq!(status["own"], json!(GB));
        assert_eq!(status["exceeded"], json!(false));
    }

    // ── Through the handlers ───────────────────────────────────────────

    #[tokio::test]
    async fn my_storage_needs_an_account() {
        let state = state("myself").await;
        assert!(matches!(
            my_storage(State(state.clone()), Extension(Principal::public()))
                .await
                .unwrap_err(),
            ApiError::Unauthorized(_)
        ));

        let uid = add_user(&state, "ana", "user").await;
        let answer = my_storage(State(state.clone()), Extension(user(uid)))
            .await
            .unwrap()
            .0;
        assert_eq!(answer["used"], json!(0));
        assert_eq!(answer["unlimited"], json!(true));
        assert_eq!(answer["source"], json!("default"));
    }

    #[tokio::test]
    async fn the_admin_routes_set_and_reset() {
        let state = state("admin").await;
        let uid = add_user(&state, "ana", "user").await;
        state
            .stores
            .track_owners
            .add("key-a", uid, "A.mp3")
            .await
            .unwrap();

        // The default quota.
        let view = set_default(&state, json!({ "quota_bytes": 2 * GB }))
            .await
            .unwrap()
            .0;
        assert_eq!(view["default"], json!(2 * GB));
        assert_eq!(view["users"].as_array().unwrap().len(), 1);
        assert_eq!(view["users"][0]["id"], json!(uid));
        assert_eq!(view["users"][0]["source"], json!("default"));

        // The account's own quota.
        let status = set_quota(&state, uid, json!({ "quota_bytes": GB }))
            .await
            .unwrap()
            .0;
        assert_eq!(status["own"], json!(GB));
        assert_eq!(status["source"], json!("user"));

        // An unknown account is `404`.
        assert!(matches!(
            set_quota(&state, 999, json!({ "quota_bytes": GB }))
                .await
                .unwrap_err(),
            ApiError::NotFound(_)
        ));
        assert!(matches!(
            reset(&state, 999).await.unwrap_err(),
            ApiError::NotFound(_)
        ));

        // A nonsense quota is `400`.
        assert!(matches!(
            set_quota(&state, uid, json!({ "quota_bytes": 0 }))
                .await
                .unwrap_err(),
            ApiError::BadRequest(_)
        ));
        assert!(matches!(
            set_default(&state, json!({ "quota_bytes": "abc" }))
                .await
                .unwrap_err(),
            ApiError::BadRequest(_)
        ));
    }

    #[tokio::test]
    async fn reset_forgets_the_downloader_and_pokes_the_feed() {
        let state = state("reset").await;
        let uid = add_user(&state, "ana", "user").await;
        state
            .stores
            .track_owners
            .add("key-a", uid, "A.mp3")
            .await
            .unwrap();
        state
            .stores
            .track_owners
            .add("key-b", uid, "B.mp3")
            .await
            .unwrap();
        // The feed knows both files (so a touch has something to stamp).
        let input = |file: &str| {
            let row = json!({ "file": file, "title": file, "size": 1 });
            let row_json = serde_json::to_string(&row).unwrap();
            SyncInput {
                file: file.to_string(),
                content_key: format!("key-{}", file.to_lowercase()),
                tag_key: file.to_string(),
                row_hash: downtify_db::crypto::sha256_hex(&row_json),
                row_json,
            }
        };
        let before = state
            .stores
            .library_sync
            .refresh(&[input("A.mp3"), input("B.mp3")])
            .await
            .unwrap();

        let answer = reset(&state, uid).await.unwrap().0;
        assert_eq!(answer["used"], json!(0));
        assert!(
            state
                .stores
                .track_owners
                .owned_keys(uid)
                .await
                .unwrap()
                .is_empty()
        );
        let after = state.stores.library_sync.cursor().await.unwrap();
        assert!(after > before, "the feed should carry the changed rows");
    }

    #[test]
    fn who_may_call_what() {
        assert_eq!(classify("GET", "/api/me/storage"), Scope::Client);
        assert_eq!(classify("GET", "/api/users/storage"), Scope::Admin);
        assert_eq!(classify("PUT", "/api/users/storage/default"), Scope::Admin);
        assert_eq!(classify("PUT", "/api/users/4/storage"), Scope::Admin);
        assert_eq!(classify("POST", "/api/users/4/storage/reset"), Scope::Admin);
    }
}
