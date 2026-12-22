//! Authentication: resolve the principal, then enforce the route rule table.
//!
//! Reproduces `downtify/auth/core.py`: the ranked scope model, the way a
//! credential (a session cookie, a device token, a signed URL, a WebSocket
//! ticket) becomes a [`Principal`], the `401`/`403` split, the
//! `WWW-Authenticate` realm, and the same-origin check on a cookie-bearing
//! unsafe request (see `authorization-model.md`,
//! `api-contracts/01-system-health-and-conventions.md`).
//!
//! The check order is the Python one and matters: a `public` route is handed
//! through **before** any credential is read, so a revoked device token on a
//! public route is not turned away; a bearer token suppresses the cookie; and
//! only after both fail are a signed URL and a WebSocket ticket considered.

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::HeaderName;
use axum::http::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN, REFERER};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::net::SocketAddr;

use downtify_core::config;
use downtify_core::scopes::{self, SESSION_COOKIE, Scope};

use crate::error::ApiError;
use crate::net;
use crate::state::AppState;

/// The `X-Forwarded-For` header (not in `axum::http::header`).
const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
/// The `X-Forwarded-Host` header (not in `axum::http::header`).
const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

/// Re-exported so the routes talk about tokens the same way the core does.
pub use downtify_db::crypto::random_token;

/// The role string an account has when it may do anything.
pub const ROLE_ADMIN: &str = "admin";

/// How a principal was established; the same-origin rule and the `403` detail
/// both depend on it (`auth/core.py`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrincipalKind {
    /// A signed-in browser (a session cookie).
    Session,
    /// A paired app (a `dtfy_` device token).
    Device,
    /// A signed URL (only knows the device).
    Signed,
    /// A request without credentials while sign-in is off.
    Open,
}

impl PrincipalKind {
    /// The `via` string `GET /api/auth/status` returns.
    pub fn as_str(&self) -> &'static str {
        match self {
            PrincipalKind::Session => "session",
            PrincipalKind::Device => "device",
            PrincipalKind::Signed => "signed",
            PrincipalKind::Open => "open",
        }
    }
}

/// Who a request is acting as.
#[derive(Debug, Clone)]
pub struct Principal {
    /// How the credential was established.
    pub kind: PrincipalKind,
    /// The scope held.
    pub scope: Scope,
    /// The paired device, when the principal is one (`''` otherwise).
    pub device_id: String,
    /// The signed-in account, or `0`.
    pub user_id: i64,
    /// The username, or `''`.
    pub username: String,
    /// The role (`admin` or `user`), or `''`.
    pub role: String,
}

impl Principal {
    /// Whether the account is an admin.
    pub fn is_admin(&self) -> bool {
        self.role == ROLE_ADMIN
    }

    /// Nobody signed in — the value a handler sees when the middleware did not
    /// establish one.
    pub fn public() -> Self {
        Principal {
            kind: PrincipalKind::Session,
            scope: Scope::Public,
            device_id: String::new(),
            user_id: 0,
            username: String::new(),
            role: String::new(),
        }
    }
}

/// The first admin, for a request without credentials while sign-in is off
/// (`open_principal`); `None` when accounts are on or no admin exists.
pub async fn open_principal(state: &AppState) -> Option<Principal> {
    if !state.auth_disabled {
        return None;
    }
    let admin = state.stores.auth.first_admin().await.ok().flatten()?;
    Some(Principal {
        kind: PrincipalKind::Open,
        scope: Scope::Admin,
        device_id: String::new(),
        user_id: admin.id,
        username: admin.username,
        role: admin.role,
    })
}

/// Whether `DOWNTIFY_DISABLE_AUTH` turns accounts and sign-in off.
pub fn auth_disabled_from_env() -> bool {
    flag_from_env("DOWNTIFY_DISABLE_AUTH", false)
}

/// Whether password sign-in is allowed (`DOWNTIFY_DISABLE_LOCAL_LOGIN`).
pub fn local_login_enabled_from_env() -> bool {
    !flag_from_env("DOWNTIFY_DISABLE_LOCAL_LOGIN", false)
}

fn flag_from_env(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

/// The middleware: resolve the principal, enforce the rule table, and hand the
/// principal to the handlers through the request extensions.
pub async fn middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let method = request.method().as_str().to_ascii_uppercase();
    let path = request.uri().path().to_string();
    let is_ws = path == config::server::WS_PATH;

    let needed = if is_ws {
        scopes::classify("GET", &path)
    } else {
        scopes::classify(&method, &path)
    };

    // A route anyone may use is handed through before any credential is read
    // (`auth/core.py` short-circuits `needed == PUBLIC`).
    if needed == Scope::Public {
        request.extensions_mut().insert(Principal::public());
        return next.run(request).await;
    }

    let ip = request_ip(&state, &request);
    let credentials = Credentials::read(&request);
    let (mut principal, bad_token) = authenticate(&state, &credentials, &ip, is_ws).await;
    if principal.is_none() && !bad_token {
        principal = open_principal(&state).await;
    }

    let stored = principal.clone().unwrap_or_else(Principal::public);
    request.extensions_mut().insert(stored);

    if is_ws {
        // The live channel refuses by closing with code 4401 (see
        // `routes::ws`); here only the cookie same-origin rule is applied.
        if let Some(principal) = &principal
            && matches!(principal.kind, PrincipalKind::Session | PrincipalKind::Open)
            && !same_origin(&state, &request)
        {
            return ApiError::Forbidden("Cross-site request refused".into()).into_response();
        }
        return next.run(request).await;
    }

    if bad_token {
        return ApiError::Unauthorized("Invalid or revoked token".into()).into_response();
    }
    let Some(principal) = principal else {
        return ApiError::Unauthorized("Sign in required".into()).into_response();
    };
    if !scopes::allows(principal.scope, needed) {
        let detail = if principal.kind == PrincipalKind::Session {
            "This needs an admin"
        } else {
            "This needs a signed-in browser"
        };
        return ApiError::Forbidden(detail.into()).into_response();
    }
    // A cookie is sent by the browser on its own, to any site that asks: only
    // this site's own pages may use it to change things.
    if matches!(principal.kind, PrincipalKind::Session | PrincipalKind::Open)
        && is_unsafe(&method)
        && !same_origin(&state, &request)
    {
        return ApiError::Forbidden("Cross-site request refused".into()).into_response();
    }

    next.run(request).await
}

/// The credentials a request carries, read into owned values **before** any
/// await. `Request<Body>` is not `Sync` (its `Body` is a boxed trait object), so
/// a `&Request` held across an `.await` would make the middleware's future
/// non-`Send`; copying the handful of strings first keeps it `Send`.
struct Credentials {
    bearer: Option<String>,
    cookie: Option<String>,
    query: String,
    path: String,
    method: String,
}

impl Credentials {
    fn read(request: &Request) -> Credentials {
        Credentials {
            bearer: bearer_token(request),
            cookie: cookie_value(request, SESSION_COOKIE),
            query: request.uri().query().unwrap_or("").to_string(),
            path: request.uri().path().to_string(),
            method: request.method().as_str().to_ascii_uppercase(),
        }
    }
}

/// Resolve the request's credentials (see `_authenticate` in `auth/core.py`).
///
/// Returns `(principal, bad_token)`: a `dtfy_` token that is wrong or revoked
/// yields `(None, true)` so the caller can answer `401`; no credential yields
/// `(None, false)`.
async fn authenticate(
    state: &AppState,
    credentials: &Credentials,
    ip: &str,
    is_ws: bool,
) -> (Option<Principal>, bool) {
    // A bearer header is a device token, and it suppresses the cookie.
    if let Some(token) = &credentials.bearer {
        let device = state
            .stores
            .auth
            .verify_device_token(token, ip)
            .await
            .ok()
            .flatten();
        return match device {
            Some(device) => (
                Some(Principal {
                    kind: PrincipalKind::Device,
                    scope: Scope::Client,
                    device_id: device.id,
                    user_id: device.user_id,
                    username: device.username,
                    role: device.role,
                }),
                false,
            ),
            None => (None, true),
        };
    }

    if let Some(token) = &credentials.cookie
        && let Ok(Some(user)) = state.stores.auth.session_user(token).await
    {
        return (Some(session_principal(user)), false);
    }

    // A signed URL: only reads, and only when the query carries `sig=`.
    if credentials.query.contains("sig=")
        && matches!(credentials.method.as_str(), "GET" | "HEAD")
        && let Some(device_id) =
            state
                .signer
                .verify_signed(&credentials.method, &credentials.path, &credentials.query)
    {
        return (
            Some(Principal {
                kind: PrincipalKind::Signed,
                scope: Scope::Client,
                device_id,
                user_id: 0,
                username: String::new(),
                role: String::new(),
            }),
            false,
        );
    }

    // A WebSocket ticket: single-use, and its device must still be paired.
    if is_ws
        && credentials.query.contains("ticket=")
        && let Some(ticket) = query_value(&credentials.query, "ticket")
        && let Some(principal) = state.tickets.claim(&ticket)
    {
        let active = principal.device_id.is_empty()
            || state
                .stores
                .auth
                .device_active(&principal.device_id)
                .await
                .unwrap_or(false);
        if active {
            return (Some(principal), false);
        }
    }

    (None, false)
}

/// Resolve a request's credentials the way the middleware does, without
/// enforcing the rule table (`identify`). Routes that are `public` but still
/// need to know *who* is asking — `GET /api/auth/status` — call this, because
/// the middleware hands a public route through before reading any credential.
///
/// The request is taken by value: a `&Request<Body>` cannot be held across an
/// `.await` (its `Body` is not `Sync`, so the caller's future would not be
/// `Send`). The handful of owned values are copied first and the request is
/// dropped before the first await.
pub async fn identify(state: &AppState, request: Request<Body>) -> (Option<Principal>, bool) {
    let ip = request_ip(state, &request);
    let credentials = Credentials::read(&request);
    let is_ws = request.uri().path() == config::server::WS_PATH;
    drop(request);
    authenticate(state, &credentials, &ip, is_ws).await
}

/// A signed-in browser.
pub fn session_principal(user: downtify_db::store::PublicUser) -> Principal {
    let scope = if user.role == ROLE_ADMIN {
        Scope::Admin
    } else {
        Scope::User
    };
    Principal {
        kind: PrincipalKind::Session,
        scope,
        device_id: String::new(),
        user_id: user.id,
        username: user.username,
        role: user.role,
    }
}

/// The principal the middleware stashed, or nobody.
pub fn principal_of(request: &Request<Body>) -> Principal {
    request
        .extensions()
        .get::<Principal>()
        .cloned()
        .unwrap_or_else(Principal::public)
}

/// The client's address: the TCP peer, or — only behind a trusted proxy — the
/// last `X-Forwarded-For` hop that isn't one of them.
pub fn request_ip(state: &AppState, request: &Request<Body>) -> String {
    let peer = peer_of(request);
    let forwarded = request
        .headers()
        .get(X_FORWARDED_FOR)
        .and_then(|value| value.to_str().ok());
    net::client_ip(&peer, forwarded, &state.trusted_proxies)
}

/// The TCP peer's address, or `''` when the service was built without connect
/// info (the unit tests).
pub fn peer_of(request: &Request<Body>) -> String {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip().to_string())
        .unwrap_or_default()
}

/// Whether the request's `Origin` (or `Referer`) is this host.
pub fn same_origin(state: &AppState, request: &Request<Body>) -> bool {
    let origin = request
        .headers()
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            request
                .headers()
                .get(REFERER)
                .and_then(|value| value.to_str().ok())
        });
    let host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok());
    let forwarded_host = request
        .headers()
        .get(X_FORWARDED_HOST)
        .and_then(|value| value.to_str().ok());
    net::same_origin(
        origin,
        host,
        forwarded_host,
        &peer_of(request),
        &state.trusted_proxies,
    )
}

/// The methods the same-origin rule guards (`_UNSAFE` in `auth/core.py`).
pub fn is_unsafe(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "PATCH" | "DELETE")
}

/// The web session cookie a request carries, or `''`.
pub fn cookie_value(request: &Request<Body>, name: &str) -> Option<String> {
    let header = request.headers().get(COOKIE)?.to_str().ok()?;
    for part in header.split(';') {
        let (key, sep, value) = partition(part.trim(), '=');
        if sep && key.trim() == name {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            return Some(value.to_string());
        }
    }
    None
}

/// The `Bearer` token a request carries, or `None`.
pub fn bearer_token(request: &Request<Body>) -> Option<String> {
    let header = request.headers().get(AUTHORIZATION)?.to_str().ok()?;
    if header.len() < 7 || !header[..7].eq_ignore_ascii_case("bearer ") {
        return None;
    }
    Some(header[7..].trim().to_string())
}

fn partition(text: &str, separator: char) -> (&str, bool, &str) {
    match text.find(separator) {
        Some(index) => (&text[..index], true, &text[index + separator.len_utf8()..]),
        None => (text, false, ""),
    }
}

/// The percent-decoded value of `key` in a raw query string.
fn query_value(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let (name, sep, value) = partition(pair, '=');
        if sep && name == key {
            return Some(percent_decode(value));
        }
    }
    None
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;

    #[allow(dead_code)]
    fn assert_futures_are_send(state: &AppState, request: &Request, ip: &str) {
        fn assert_send<T: Send>(_: T) {}
        let credentials = Credentials::read(request);
        assert_send(authenticate(state, &credentials, ip, false));
        assert_send(open_principal(state));
    }

    #[test]
    fn bearer_header_is_read_case_insensitively() {
        let request = HttpRequest::builder()
            .header(AUTHORIZATION, "bearer dtfy_abcdefghijk2_secret")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            bearer_token(&request).as_deref(),
            Some("dtfy_abcdefghijk2_secret")
        );
    }

    #[test]
    fn cookies_are_read_and_unquoted() {
        let request = HttpRequest::builder()
            .header(COOKIE, "a=1; downtify_session=\"tok\"; b=2")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            cookie_value(&request, SESSION_COOKIE).as_deref(),
            Some("tok")
        );
        assert!(cookie_value(&request, "missing").is_none());
    }

    #[test]
    fn unsafe_is_the_pythons_short_list() {
        assert!(is_unsafe("POST"));
        assert!(is_unsafe("DELETE"));
        assert!(!is_unsafe("GET"));
        assert!(!is_unsafe("HEAD"));
        assert!(!is_unsafe("OPTIONS"));
    }
}
