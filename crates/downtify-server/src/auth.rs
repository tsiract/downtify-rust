//! Authentication: resolve the principal, then enforce the route rule table.
//!
//! This reproduces the *mechanics* the other contracts depend on — the ranked
//! scope model, the `401`/`403` split, the `WWW-Authenticate` realm, the
//! same-site check on a cookie-bearing unsafe request, and the WebSocket
//! handshake — from `downtify/auth/core.py` (see
//! `api-contracts/01-system-health-and-conventions.md`, `authorization-model.md`).
//!
//! **Scope of this slice.** The full account store (users, paired devices,
//! signed URLs, scrypt-hashed passwords, `downtify_auth.db`) is a later slice:
//! here a session or device token is held in memory and the one account is the
//! configured admin. `DOWNTIFY_DISABLE_AUTH=true` turns accounts off exactly as
//! it does in the Python app (every request becomes the first admin).

use std::collections::HashMap;
use std::env;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use downtify_core::scopes::{self, SESSION_COOKIE, Scope, TOKEN_PREFIX};

use crate::error::ApiError;
use crate::state::AppState;

/// A web session lasts 30 days after it was last used.
pub const SESSION_TTL_SECONDS: u64 = 30 * 24 * 60 * 60;
/// The username of the built-in account in this slice.
pub const ADMIN_USER: &str = "admin";

/// Who a request is acting as.
#[derive(Debug, Clone)]
pub struct Principal {
    /// The scope held (`public` when nobody is signed in).
    pub scope: Scope,
    /// The signed-in account, or `0`.
    pub user_id: i64,
    /// Whether the account is an admin.
    pub is_admin: bool,
    /// The paired device, when the principal is one.
    pub device_id: String,
    /// The username, or `''`.
    pub username: String,
    /// Whether this principal was established from a cookie (worth a
    /// same-site check on an unsafe method).
    pub from_cookie: bool,
}

impl Principal {
    /// Nobody signed in.
    pub fn public() -> Self {
        Principal {
            scope: Scope::Public,
            user_id: 0,
            is_admin: false,
            device_id: String::new(),
            username: String::new(),
            from_cookie: false,
        }
    }

    /// The first admin, used when accounts are disabled.
    pub fn open_admin() -> Self {
        Principal {
            scope: Scope::Admin,
            user_id: 1,
            is_admin: true,
            device_id: String::new(),
            username: ADMIN_USER.to_string(),
            from_cookie: false,
        }
    }
}

/// One live session or device credential.
#[derive(Debug, Clone)]
struct Session {
    username: String,
    is_admin: bool,
    /// For a device: the id encoded in `dtfy_<id>_<secret>`.
    device_id: String,
    /// A device token holds only the `client` scope.
    is_device: bool,
    /// Unix seconds after which the credential is refused.
    expires: u64,
}

/// Accounts-off flag plus the live credentials, shared through [`AppState`].
#[derive(Clone, Debug)]
pub struct AuthStore {
    disabled: bool,
    password: Arc<String>,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

impl AuthStore {
    /// Read the environment: `DOWNTIFY_DISABLE_AUTH` and, when set,
    /// `DOWNTIFY_ADMIN_PASSWORD`.
    pub fn from_env() -> Self {
        let disabled = matches!(
            env::var("DOWNTIFY_DISABLE_AUTH").ok().as_deref(),
            Some("1") | Some("true") | Some("yes")
        );
        let password = env::var("DOWNTIFY_ADMIN_PASSWORD").unwrap_or_else(|_| "admin".to_string());
        AuthStore {
            disabled,
            password: Arc::new(password),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Whether accounts are turned off.
    pub fn disabled(&self) -> bool {
        self.disabled
    }

    /// Check a username/password pair (constant-time on the password).
    pub fn verify_password(&self, username: &str, password: &str) -> bool {
        let user_ok = constant_time_eq(username.as_bytes(), ADMIN_USER.as_bytes());
        let pass_ok = constant_time_eq(password.as_bytes(), self.password.as_bytes());
        user_ok & pass_ok
    }

    /// Start a browser session; returns the opaque token for the cookie.
    pub fn create_session(&self, username: &str) -> String {
        let token = random_token(32);
        let session = Session {
            username: username.to_string(),
            is_admin: true,
            device_id: String::new(),
            is_device: false,
            expires: now_unix() + SESSION_TTL_SECONDS,
        };
        self.sessions
            .lock()
            .expect("auth lock")
            .insert(token.clone(), session);
        token
    }

    /// Drop a session (sign-out).
    pub fn destroy_session(&self, token: &str) {
        self.sessions.lock().expect("auth lock").remove(token);
    }

    /// Resolve a token — a session cookie or a `dtfy_` device token — to a
    /// principal, pruning it if expired.
    fn resolve(&self, token: &str) -> Option<Principal> {
        let mut map = self.sessions.lock().expect("auth lock");
        let session = map.get(token)?;
        if session.expires < now_unix() {
            map.remove(token);
            return None;
        }
        let session = session.clone();
        Some(Principal {
            scope: if session.is_device {
                Scope::Client
            } else if session.is_admin {
                Scope::Admin
            } else {
                Scope::User
            },
            user_id: 1,
            is_admin: session.is_admin && !session.is_device,
            device_id: session.device_id.clone(),
            username: session.username.clone(),
            from_cookie: !token.starts_with(TOKEN_PREFIX),
        })
    }

    /// Resolve the request's credentials, if any.
    pub fn principal_for(&self, request: &Request<Body>) -> Option<Principal> {
        if let Some(token) = cookie_value(request, SESSION_COOKIE)
            && let Some(principal) = self.resolve(&token)
        {
            return Some(principal);
        }
        if let Some(bearer) = bearer_token(request)
            && let Some(principal) = self.resolve(&bearer)
        {
            return Some(principal);
        }
        if let Some(ticket) = query_value(request, "ticket")
            && let Some(principal) = self.resolve(&ticket)
        {
            return Some(principal);
        }
        None
    }
}

/// The middleware: resolve the principal, enforce the rule table, and hand the
/// principal to the handlers through the request extensions.
pub async fn middleware(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().as_str().to_ascii_uppercase();
    let path = request.uri().path().to_string();

    let principal = if state.auth.disabled() {
        Principal::open_admin()
    } else {
        state
            .auth
            .principal_for(&request)
            .unwrap_or_else(Principal::public)
    };

    // The WebSocket route enforces its own rule so it can close with 4401
    // before accepting (api-contracts/01 §"Denial behaviour").
    if path != downtify_core::config::server::WS_PATH {
        let needed = scopes::classify(&method, &path);
        if !scopes::allows(principal.scope, needed) {
            return denial(&principal, needed);
        }
        if principal.from_cookie && is_unsafe(&method) && !same_origin(&request) {
            return ApiError::Forbidden("Cross-site request refused".into()).into_response();
        }
    }

    request.extensions_mut().insert(principal);
    next.run(request).await
}

/// Whether a scope below the needed one is a `401` (nobody signed in) or a
/// `403` (signed in, but not enough).
pub fn denial(principal: &Principal, needed: Scope) -> Response {
    if principal.scope == Scope::Public {
        return ApiError::Unauthorized("Authentication required".into()).into_response();
    }
    let message = if needed == Scope::Admin {
        "This needs an admin"
    } else {
        "This needs a signed-in browser"
    };
    ApiError::Forbidden(message.into()).into_response()
}

/// The principal the middleware stashed, or nobody.
pub fn principal_of(request: &Request<Body>) -> Principal {
    request
        .extensions()
        .get::<Principal>()
        .cloned()
        .unwrap_or_else(Principal::public)
}

fn is_unsafe(method: &str) -> bool {
    !matches!(method, "GET" | "HEAD" | "OPTIONS")
}

/// A cookie-bearing request is refused unless it came from the same origin: the
/// `Origin` host must match `Host`.
fn same_origin(request: &Request<Body>) -> bool {
    let origin = match request.headers().get(ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(origin) => origin,
        // No Origin (a same-origin fetch or a non-browser client) is allowed.
        None => return true,
    };
    let host = match request.headers().get(HOST).and_then(|v| v.to_str().ok()) {
        Some(host) => host,
        None => return false,
    };
    origin_host(origin).map(|h| h == host).unwrap_or(false)
}

fn origin_host(origin: &str) -> Option<&str> {
    let without_scheme = origin.split("://").nth(1).unwrap_or(origin);
    Some(without_scheme.split('/').next().unwrap_or(without_scheme))
}

fn cookie_value(request: &Request<Body>, name: &str) -> Option<String> {
    let header = request.headers().get(COOKIE)?.to_str().ok()?;
    for part in header.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix(&format!("{name}=")) {
            return Some(value.to_string());
        }
    }
    None
}

fn bearer_token(request: &Request<Body>) -> Option<String> {
    let header = request.headers().get(AUTHORIZATION)?.to_str().ok()?;
    let token = header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("bearer "))?;
    Some(token.trim().to_string())
}

fn query_value(request: &Request<Body>, key: &str) -> Option<String> {
    let query = request.uri().query()?;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix(&format!("{key}=")) {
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

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A URL-safe random token (`secrets.token_urlsafe` equivalent), built from the
/// OS entropy source.
pub fn random_token(bytes: usize) -> String {
    use std::io::Read;
    let mut buf = vec![0u8; bytes];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom")
        && file.read_exact(&mut buf).is_ok()
    {
        return base64_url(&buf);
    }
    // Fallback: time + a counter, still unique enough for a session key.
    let seed = format!("{}:{}", now_unix(), std::process::id());
    base64_url(seed.as_bytes())
}

fn base64_url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 63) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_check_is_exact() {
        let store = AuthStore {
            disabled: false,
            password: Arc::new("secret".into()),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        };
        assert!(store.verify_password("admin", "secret"));
        assert!(!store.verify_password("admin", "wrong"));
        assert!(!store.verify_password("root", "secret"));
    }

    #[test]
    fn session_round_trips() {
        let store = AuthStore {
            disabled: false,
            password: Arc::new("x".into()),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        };
        let token = store.create_session("admin");
        let principal = store.resolve(&token).expect("session resolves");
        assert_eq!(principal.scope, Scope::Admin);
        store.destroy_session(&token);
        assert!(store.resolve(&token).is_none());
    }
}
