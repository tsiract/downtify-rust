//! Signing in, pairing apps and the server's identity (`API-02`).
//!
//! Reproduces `downtify/web/routes/auth.py`. The rule table lives in
//! `downtify-core`'s [`scopes`](downtify_core::scopes); the auth middleware has
//! already enforced it before any handler here runs, and stashed the resolved
//! [`Principal`] on the request extensions. These handlers therefore only do the
//! work: mint a session, pair a device, rename the server, read the port.
//!
//! `GET /api/auth/status` is the one exception: it is `public` in the rule
//! table (the app checks it before it can sign in), so the middleware hands it
//! through without reading a credential — the handler resolves the principal
//! itself with [`crate::auth::identify`].

use crate::routes::api_path;
use axum::body::Body;
use axum::extract::{Extension, Path as UrlPath, Request, State};
use axum::http::HeaderValue;
use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use downtify_core::env::{
    MAX_PORT, MIN_PORT, can_restart, clean_port, in_docker, port_available, request_restart,
    resolve_port,
};
use downtify_core::scopes::SESSION_COOKIE;
use downtify_db::store::auth::{
    MIN_PASSWORD_LENGTH, ROLE_ADMIN, SESSION_TTL_SECONDS, clean_device_name,
};
use downtify_db::store::{ActivityRecord, Device, PublicUser};

use crate::activity_service;
use crate::auth::{self, Principal, PrincipalKind, local_login_enabled_from_env};
use crate::error::ApiError;
use crate::identity::server_info;
use crate::state::AppState;

/// The Subsonic API path apps are pointed at.
const SUBSONIC_PATH: &str = "/rest";
/// The setting that turns the Subsonic API on (`subsonic.py:ENABLED_SETTING`).
const SUBSONIC_ENABLED_SETTING: &str = "subsonic_enabled";
/// The setting that turns Subsonic online search on.
const SUBSONIC_ONLINE_SETTING: &str = "subsonic_online_search";

/// The auth and server-identity routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/server/info"), get(get_server_info))
        .route(&api_path("/server"), patch(update_server))
        .route(
            &api_path("/server/port"),
            get(get_server_port).put(set_server_port),
        )
        .route(&api_path("/auth/status"), get(auth_status))
        .route(&api_path("/auth/oidc"), get(oidc_unavailable))
        .route(&api_path("/auth/oidc/callback"), get(oidc_unavailable))
        .route(&api_path("/auth/login"), post(login))
        .route(&api_path("/auth/logout"), post(logout))
        .route(&api_path("/auth/devices"), get(list_devices))
        .route(
            &api_path("/auth/devices/{device_id}"),
            patch(rename_device).delete(revoke_device),
        )
        .route(&api_path("/auth/revoke-all"), post(revoke_all))
        .route(
            &api_path("/auth/subsonic"),
            get(subsonic_info).post(create_subsonic_password),
        )
        .route(&api_path("/auth/pairing"), post(start_pairing))
        .route(
            &api_path("/auth/pairing/{pairing_id}"),
            get(pairing_status).delete(cancel_pairing),
        )
        .route(&api_path("/auth/pair"), post(pair))
        .route(&api_path("/auth/token"), post(sign_in_device))
        .route(&api_path("/auth/ws-ticket"), post(ws_ticket))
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

/// The signed-in user behind a request (`_me`); `401` when there is none.
fn me(principal: &Principal) -> Result<&Principal, ApiError> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    Ok(principal)
}

/// `_own_device`: the device when the user may manage it (theirs, or anyone's
/// for an admin); `404` otherwise. A revoked device is not found.
async fn own_device(
    state: &AppState,
    principal: &Principal,
    device_id: &str,
) -> Result<Device, ApiError> {
    let me = me(principal)?;
    let device = state
        .stores
        .auth
        .get_device(device_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| ApiError::NotFound("Device not found".into()))?;
    let live = state
        .stores
        .auth
        .device_active(device_id)
        .await
        .unwrap_or(false);
    if !live || (!me.is_admin() && device.user_id != me.user_id) {
        return Err(ApiError::NotFound("Device not found".into()));
    }
    Ok(device)
}

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// Whether the request reached the server over HTTPS (`_is_https`).
fn is_https(state: &AppState, request: &Request<Body>) -> bool {
    if request.uri().scheme_str() == Some("https") {
        return true;
    }
    let peer = auth::peer_of(request);
    let forwarded = request
        .headers()
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    !state.trusted_proxies.is_empty()
        && forwarded.eq_ignore_ascii_case("https")
        && state
            .trusted_proxies
            .iter()
            .any(|network| network.contains(&peer))
}

/// The `Set-Cookie` for a new web session (`_set_session`). `secure` comes from
/// [`is_https`], computed while the request is still whole.
fn session_cookie(secure: bool, token: &str) -> String {
    let mut cookie = format!(
        "{SESSION_COOKIE}={token}; Max-Age={SESSION_TTL_SECONDS}; Path=/; HttpOnly; SameSite=lax"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

/// A JSON body with the given `Set-Cookie` headers attached.
fn json_with_cookies(body: Value, cookies: &[String]) -> Response {
    let mut response = Json(body).into_response();
    for cookie in cookies {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            response.headers_mut().append(SET_COOKIE, value);
        }
    }
    response
}

// ── Server identity ─────────────────────────────────────────────────────

/// `GET /api/server/info` — who this server is (public).
fn server_info_value(state: &AppState) -> Value {
    let require_sign_in = !state.auth_disabled;
    let password_sign_in = !state.auth_disabled && local_login_enabled_from_env();
    let mut value = server_info(
        state.identity.as_ref(),
        state.version,
        require_sign_in,
        Some(password_sign_in),
        state
            .transcoder
            .as_ref()
            .map(|transcoder| transcoder.capability()),
    );
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "library_only".into(),
            Value::Bool(state.settings.is_true("library_only")),
        );
        if let Some(capabilities) = object
            .get_mut("capabilities")
            .and_then(Value::as_object_mut)
        {
            capabilities.insert("playlist_editing".into(), Value::Bool(true));
            capabilities.insert("playlist_delete".into(), Value::Bool(true));
        }
    }
    value
}

/// `GET /api/server/info`.
async fn get_server_info(State(state): State<AppState>) -> Json<Value> {
    Json(server_info_value(&state))
}

/// `PATCH /api/server` — rename the server.
async fn update_server(
    State(state): State<AppState>,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    let payload = read_json(request).await;
    match state.identity.set_name(&text_field(&payload, "name")) {
        Ok(_) => Ok(Json(server_info_value(&state))),
        Err(message) => Err(ApiError::BadRequest(message)),
    }
}

/// `_port_status`: the port now and the one the next start would use.
fn port_status(state: &AppState) -> Value {
    let saved = state.identity.port();
    let current = state.listen_port;
    let cli = (state.listen_source == "--port").then_some(current);
    let (next, next_source) = resolve_port(cli, saved);
    json!({
        "port": current,
        "saved": saved,
        "next": next,
        "locked_by": next_source.locked_by(),
        "in_docker": in_docker(),
        "can_restart": can_restart(),
        "min": MIN_PORT,
        "max": MAX_PORT,
    })
}

/// `GET /api/server/port`.
async fn get_server_port(State(state): State<AppState>) -> Json<Value> {
    Json(port_status(&state))
}

/// `PUT /api/server/port` — choose the port; `restart: true` restarts at once.
async fn set_server_port(
    State(state): State<AppState>,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    let status = port_status(&state);
    if let Some(locked) = status.get("locked_by").and_then(Value::as_str)
        && !locked.is_empty()
    {
        return Err(ApiError::Conflict {
            detail: format!("The port is set by {locked}"),
            code: None,
        });
    }

    // Read the address and the headers before the body, which consumes the
    // request (a `&Request` may not be held across an `await`: its `Body` is
    // not `Sync`, so the handler's future would not be `Send`).
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let payload = read_json(request).await;
    let port_value = match payload.get("port") {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let port = clean_port(port_value).map_err(|err| ApiError::BadRequest(err.to_string()))?;

    let current = state.listen_port;
    if port != current && !port_available(&state.listen_host, port) {
        return Err(ApiError::Conflict {
            detail: format!("Port {port} is already in use"),
            code: None,
        });
    }
    state.identity.set_port(port);

    activity_service::log_activity(
        &state.stores,
        &headers,
        None,
        &ip,
        "settings_changed",
        "port",
        Some(json!({ "keys": ["port"] })),
    )
    .await;

    let restart = truthy(&payload["restart"]) && port != current;
    if restart && can_restart() {
        tracing::warn!("Port changed to {port}: restarting");
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            request_restart();
        });
    } else if restart {
        tracing::info!("Port {port} saved for the next start");
    }

    let mut body = port_status(&state);
    if let Some(object) = body.as_object_mut() {
        object.insert("restarting".into(), Value::Bool(restart && can_restart()));
    }
    Ok(Json(body))
}

// ── Status, sign in and out ─────────────────────────────────────────────

/// `GET /api/auth/status` — who this request is signed in as.
async fn auth_status(State(state): State<AppState>, request: Request) -> Json<Value> {
    let (mut principal, bad) = auth::identify(&state, request).await;
    if principal.is_none() && !bad {
        principal = auth::open_principal(&state).await;
    }

    let mut user = Value::Null;
    let mut device = Value::Null;
    if let Some(principal) = &principal {
        if principal.user_id != 0
            && let Ok(Some(found)) = state.stores.auth.get(principal.user_id).await
        {
            user = serde_json::to_value(found).unwrap_or(Value::Null);
        }
        if principal.kind == PrincipalKind::Device {
            let found = state
                .stores
                .auth
                .get_device(&principal.device_id)
                .await
                .ok()
                .flatten();
            device = json!({
                "id": principal.device_id.clone(),
                "name": found.map(|device| device.name),
            });
        }
    }

    let notice = if principal.is_none() && !state.auth_disabled {
        match state.stores.auth.notice().await {
            Ok(Some((username, password))) => json!({ "username": username, "password": password }),
            _ => Value::Null,
        }
    } else {
        Value::Null
    };

    Json(json!({
        "require_sign_in": !state.auth_disabled,
        "auth_disabled": state.auth_disabled,
        "local_login_enabled": local_login_enabled_from_env() && !state.auth_disabled,
        // OIDC is a later slice; the app hides the button while it is off.
        "oidc_enabled": false,
        "min_password_length": MIN_PASSWORD_LENGTH,
        "signed_in": principal.is_some(),
        "via": principal.as_ref().map(|principal| principal.kind.as_str()),
        "user": user,
        "device": device,
        "notice": notice,
    }))
}

/// `GET /api/auth/oidc` and `/api/auth/oidc/callback` — not configured yet.
async fn oidc_unavailable() -> ApiError {
    ApiError::NotFound("OIDC is not enabled".into())
}

/// `POST /api/auth/login` — sign a browser in and set the session cookie.
async fn login(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    if state.auth_disabled {
        return Err(ApiError::Conflict {
            detail: "Sign-in is turned off (DOWNTIFY_DISABLE_AUTH)".into(),
            code: None,
        });
    }
    if !local_login_enabled_from_env() {
        return Err(ApiError::Conflict {
            detail: "Password sign-in is turned off (DOWNTIFY_DISABLE_LOCAL_LOGIN)".into(),
            code: None,
        });
    }

    let ip = auth::request_ip(&state, &request);
    // The body consumes the request below, so settle the `Secure` flag and the
    // headers now (a `&Request` may not be held across an `await`).
    let secure = is_https(&state, &request);
    let headers = request.headers().clone();
    let wait = state.login_limiter.retry_after(&ip);
    if wait > 0 {
        return Err(ApiError::too_many(wait));
    }

    let payload = read_json(request).await;
    let username: String = text_field(&payload, "username")
        .trim()
        .chars()
        .take(64)
        .collect();
    let password = text_field(&payload, "password");

    let user = state
        .stores
        .auth
        .authenticate(&username, &password)
        .await
        .map_err(internal)?;

    let Some(user) = user else {
        state.login_limiter.fail(&ip);
        tracing::warn!("Sign-in: wrong username or password from {ip}");
        activity_service::log_activity(
            &state.stores,
            &headers,
            None,
            &ip,
            "login_failed",
            &username,
            None,
        )
        .await;
        return Err(ApiError::Unauthorized("Wrong username or password".into()));
    };

    state.login_limiter.reset(&ip);
    let token = state
        .stores
        .auth
        .create_session(user.id, &ip, "")
        .await
        .map_err(internal)?;
    let _ = state.stores.auth.record_login(user.id, &ip).await;
    if user.role == ROLE_ADMIN {
        let _ = state.stores.auth.clear_notice().await;
    }
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&auth::session_principal(user.clone())),
        &ip,
        "login",
        "",
        None,
    )
    .await;

    Ok(json_with_cookies(
        json!({ "signed_in": true, "user": user }),
        &[session_cookie(secure, &token)],
    ))
}

/// `POST /api/auth/logout` — end this browser's session.
async fn logout(State(state): State<AppState>, request: Request) -> Response {
    let token = auth::cookie_value(&request, SESSION_COOKIE);
    if let Some(token) = token {
        let user = state.stores.auth.session_user(&token).await.ok().flatten();
        let _ = state.stores.auth.end_session(&token).await;
        if let Some(user) = user {
            let ip = auth::request_ip(&state, &request);
            activity_service::log_activity(
                &state.stores,
                request.headers(),
                Some(&auth::session_principal(user)),
                &ip,
                "logout",
                "",
                None,
            )
            .await;
        }
    }
    json_with_cookies(
        json!({ "signed_in": false }),
        &[
            format!("{SESSION_COOKIE}=; Path=/; Max-Age=0"),
            "downtify_oidc_state=; Path=/api/auth/oidc; Max-Age=0".to_string(),
        ],
    )
}

// ── Paired devices ──────────────────────────────────────────────────────

/// `GET /api/auth/devices` — the user's devices (everyone's for an admin).
async fn list_devices(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<Device>>, ApiError> {
    let me = me(&principal)?;
    let devices = state
        .stores
        .auth
        .list_devices(if me.is_admin() {
            None
        } else {
            Some(me.user_id)
        })
        .await
        .map_err(internal)?;
    Ok(Json(devices))
}

/// `PATCH /api/auth/devices/{id}` — rename a paired device.
async fn rename_device(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(device_id): UrlPath<String>,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    own_device(&state, &principal, &device_id).await?;
    let payload = read_json(request).await;
    let renamed = state
        .stores
        .auth
        .rename_device(&device_id, &text_field(&payload, "name"))
        .await
        .map_err(internal)?;
    if !renamed {
        return Err(ApiError::NotFound("Device not found".into()));
    }
    let found = state
        .stores
        .auth
        .get_device(&device_id)
        .await
        .map_err(internal)?
        .unwrap_or_else(|| Device {
            id: device_id.clone(),
            name: String::new(),
            platform: String::new(),
            created_at: String::new(),
            last_seen_at: None,
            last_ip: String::new(),
            user_id: 0,
            username: String::new(),
        });
    Ok(Json(serde_json::to_value(found).unwrap_or(Value::Null)))
}

/// `DELETE /api/auth/devices/{id}` — unpair a device.
async fn revoke_device(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(device_id): UrlPath<String>,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    let device = own_device(&state, &principal, &device_id).await?;
    let revoked = state
        .stores
        .auth
        .revoke_device(&device_id)
        .await
        .map_err(internal)?;
    if !revoked {
        return Err(ApiError::NotFound("Device not found".into()));
    }
    state.hub.close_device(&device_id);
    let ip = auth::request_ip(&state, &request);
    let summary = if device.name.is_empty() {
        device_id.clone()
    } else {
        device.name.clone()
    };
    activity_service::log_activity(
        &state.stores,
        request.headers(),
        Some(&principal),
        &ip,
        "device_unpaired",
        &summary,
        Some(json!({ "device_id": device_id, "owner": device.username })),
    )
    .await;
    tracing::info!("Unpaired device {device_id}");
    Ok(Json(json!({ "id": device_id, "revoked": true })))
}

/// `POST /api/auth/revoke-all` — sign out every device and browser.
async fn revoke_all(State(state): State<AppState>) -> Response {
    let _ = state.stores.auth.revoke_everything().await;
    state.hub.close_device("");
    if let Ok(users) = state.stores.auth.list().await {
        for user in users {
            state.hub.close_user(user.id);
        }
    }
    tracing::warn!("Signed out every device and browser");
    json_with_cookies(
        json!({ "revoked": true }),
        &[format!("{SESSION_COOKIE}=; Path=/; Max-Age=0")],
    )
}

// ── Subsonic apps ───────────────────────────────────────────────────────

/// Whether the Subsonic API is on (`subsonic.enabled()`).
fn subsonic_enabled(state: &AppState) -> bool {
    state.settings.flag(SUBSONIC_ENABLED_SETTING, true)
}

/// `GET /api/auth/subsonic` — what a Subsonic app needs besides a password.
async fn subsonic_info(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Value>, ApiError> {
    let me = me(&principal)?;
    Ok(Json(json!({
        "enabled": subsonic_enabled(&state),
        "online_search": state.settings.flag(SUBSONIC_ONLINE_SETTING, true),
        "username": me.username,
        "path": SUBSONIC_PATH,
    })))
}

/// `POST /api/auth/subsonic` — mint a new Subsonic app password.
async fn create_subsonic_password(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    let ip = auth::request_ip(&state, &request);
    let headers = request.headers().clone();
    let (user_id, username) = {
        let me = me(&principal)?;
        (me.user_id, me.username.clone())
    };
    if !subsonic_enabled(&state) {
        return Err(ApiError::Forbidden("The Subsonic API is turned off".into()));
    }
    let payload = read_json(request).await;
    let name = clean_device_name(&text_field(&payload, "name"));
    let (device, password) = state
        .stores
        .subsonic
        .create(user_id, &name, &ip)
        .await
        .map_err(internal)?;
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "device_paired",
        &name,
        Some(json!({ "device_id": device.id, "platform": "Subsonic" })),
    )
    .await;
    tracing::info!("Made a Subsonic app password for user {username}");
    Ok(Json(json!({
        "device": serde_json::to_value(&device).unwrap_or(Value::Null),
        "username": username,
        "password": password,
    })))
}

// ── Pairing ─────────────────────────────────────────────────────────────

/// `_own_pairing`: refuse a pairing that is not the caller's (`404`).
fn own_pairing(state: &AppState, principal: &Principal, pairing_id: &str) -> Result<(), ApiError> {
    let me = me(principal)?;
    if let Some(owner) = state.pairing.owner(pairing_id)
        && owner != me.user_id
        && !me.is_admin()
    {
        return Err(ApiError::NotFound("Pairing not found".into()));
    }
    Ok(())
}

/// `POST /api/auth/pairing` — start pairing an app to the account.
async fn start_pairing(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Value>, ApiError> {
    let me = me(&principal)?;
    Ok(Json(state.pairing.create(me.user_id)))
}

/// `GET /api/auth/pairing/{id}` — follow a pairing.
async fn pairing_status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(pairing_id): UrlPath<String>,
) -> Result<Json<Value>, ApiError> {
    own_pairing(&state, &principal, &pairing_id)?;
    Ok(Json(state.pairing.status(&pairing_id)))
}

/// `DELETE /api/auth/pairing/{id}` — cancel a pairing.
async fn cancel_pairing(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(pairing_id): UrlPath<String>,
) -> Result<Json<Value>, ApiError> {
    own_pairing(&state, &principal, &pairing_id)?;
    state.pairing.cancel(&pairing_id);
    Ok(Json(json!({ "cancelled": true })))
}

/// `POST /api/auth/pair` — trade a pairing code for a device token.
async fn pair(State(state): State<AppState>, request: Request) -> Result<Json<Value>, ApiError> {
    let ip = auth::request_ip(&state, &request);
    let wait = state.pair_limiter.retry_after(&ip);
    if wait > 0 {
        return Err(ApiError::too_many(wait));
    }
    let payload = read_json(request).await;
    let claimed = state.pairing.claim(&text_field(&payload, "code"));
    let owner = claimed
        .as_deref()
        .and_then(|pairing_id| state.pairing.owner(pairing_id));
    let user = match owner {
        Some(user_id) => state.stores.auth.get(user_id).await.ok().flatten(),
        None => None,
    };
    match (claimed, user) {
        (Some(pairing_id), Some(user)) => {
            new_device(&state, &payload, user, &ip, Some(pairing_id)).await
        }
        _ => {
            state.pair_limiter.fail(&ip);
            tracing::warn!("Pairing: wrong or expired code from {ip}");
            Err(ApiError::Unauthorized(
                "Wrong or expired pairing code".into(),
            ))
        }
    }
}

/// `POST /api/auth/token` — an app signs in with a username and password.
async fn sign_in_device(
    State(state): State<AppState>,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    if state.auth_disabled {
        return Err(ApiError::Conflict {
            detail: "Sign-in is turned off (DOWNTIFY_DISABLE_AUTH)".into(),
            code: None,
        });
    }
    if !local_login_enabled_from_env() {
        return Err(ApiError::Conflict {
            detail: "Password sign-in is turned off (DOWNTIFY_DISABLE_LOCAL_LOGIN)".into(),
            code: None,
        });
    }

    let ip = auth::request_ip(&state, &request);
    let wait = state.login_limiter.retry_after(&ip);
    if wait > 0 {
        return Err(ApiError::too_many(wait));
    }

    let payload = read_json(request).await;
    let username: String = text_field(&payload, "username")
        .trim()
        .chars()
        .take(64)
        .collect();
    let password = text_field(&payload, "password");
    let client = clean_device_name(&text_field(&payload, "device_name"));

    let user = state
        .stores
        .auth
        .authenticate(&username, &password)
        .await
        .map_err(internal)?;
    let Some(user) = user else {
        state.login_limiter.fail(&ip);
        tracing::warn!("App sign-in: wrong username or password from {ip}");
        let record = ActivityRecord {
            kind: "login_failed".into(),
            user_id: 0,
            username: username.clone(),
            summary: username.clone(),
            detail: None,
            client,
            ip: ip.clone(),
        };
        let _ = state.stores.activity.record(record).await;
        return Err(ApiError::Unauthorized("Wrong username or password".into()));
    };

    state.login_limiter.reset(&ip);
    let _ = state.stores.auth.record_login(user.id, &ip).await;
    let record = ActivityRecord {
        kind: "login".into(),
        user_id: user.id,
        username: user.username.clone(),
        summary: String::new(),
        detail: None,
        client: client.clone(),
        ip: ip.clone(),
    };
    let _ = state.stores.activity.record(record).await;

    new_device(&state, &payload, user, &ip, None).await
}

/// `_new_device`: make the device an app asked for, tell their pages and the
/// log, and answer with its token (shown once, never stored).
async fn new_device(
    state: &AppState,
    payload: &Value,
    user: PublicUser,
    ip: &str,
    pairing_id: Option<String>,
) -> Result<Json<Value>, ApiError> {
    let (device, token) = state
        .stores
        .auth
        .create_device(
            &text_field(payload, "device_name"),
            &text_field(payload, "platform"),
            ip,
            user.id,
        )
        .await
        .map_err(internal)?;
    let device_value = serde_json::to_value(&device).unwrap_or(Value::Null);
    if let Some(pairing_id) = &pairing_id {
        state.pairing.complete(pairing_id, device_value.clone());
    }
    state.hub.send_user(
        user.id,
        &json!({
            "type": "device_paired",
            "pairing_id": pairing_id,
            "device": device_value,
        }),
    );
    let record = ActivityRecord {
        kind: "device_paired".into(),
        user_id: user.id,
        username: user.username.clone(),
        summary: device.name.clone(),
        detail: Some(json!({ "device_id": device.id })),
        client: device.name.clone(),
        ip: ip.to_string(),
    };
    let _ = state.stores.activity.record(record).await;
    tracing::info!("Paired device {} ({})", device.name, device.id);

    Ok(Json(json!({
        "token": token,
        "device": { "id": device.id, "name": device.name },
        "server": {
            "server_id": state.identity.server_id(),
            "name": state.identity.name(),
        },
        "user": { "username": user.username, "role": user.role },
    })))
}

/// `POST /api/auth/ws-ticket` — a single-use ticket for the WebSocket.
async fn ws_ticket(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Json<Value> {
    Json(json!({ "ticket": state.tickets.create(principal) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    fn text_fields_read_like_python() {
        let payload = json!({ "name": "  Sam  ", "empty": "", "zero": 0, "n": 5 });
        assert_eq!(text_field(&payload, "name"), "  Sam  ");
        assert_eq!(text_field(&payload, "empty"), "");
        assert_eq!(text_field(&payload, "zero"), "");
        assert_eq!(text_field(&payload, "n"), "5");
        assert_eq!(text_field(&payload, "missing"), "");
    }

    #[test]
    fn restart_flag_reads_truthily() {
        assert!(truthy(&json!(true)));
        assert!(truthy(&json!(1)));
        assert!(!truthy(&json!(false)));
        assert!(!truthy(&json!(0)));
        assert!(!truthy(&Value::Null));
    }

    #[test]
    fn subsonic_path_is_rest() {
        assert_eq!(SUBSONIC_PATH, "/rest");
        assert_eq!(SESSION_COOKIE, "downtify_session");
        assert_eq!(StatusCode::TOO_MANY_REQUESTS.as_u16(), 429);
    }
}
