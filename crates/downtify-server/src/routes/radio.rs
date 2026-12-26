//! The optional SUB/WAVE radio connector (`downtify/radio_routes.py`): an
//! admin-only reverse proxy in front of a SUB/WAVE station, so the Downtify UI
//! can show what is playing, its artwork, the live stream and the crossfade
//! profile — without the station's admin credentials ever leaving the server.
//!
//! Ports the top-level `downtify/radio_routes.py` (prefix `/api/v1/radio`):
//!
//! * `GET  /settings` — the station endpoint, the on/off switch, the requested
//!   crossfade profile and whether it is still pending;
//! * `POST /settings` — change `enabled` and/or `transition` (needs the
//!   `X-Downtify-Radio: 1` header);
//! * `POST /settings/check` — probe the station with the admin credentials;
//! * `GET  ''` — the now-playing summary (`online`, `title`, `artist`, `theme`,
//!   `cover_id`/`track_id`, `track_started_at`, `transition_wait_ms`);
//! * `POST /wake` — apply a pending crossfade profile to the station;
//! * `GET  /cover/{track_id}` — the station artwork (`image/jpeg` … `avif`);
//! * `GET  /stream` — the raw `audio/mpeg` stream, relayed byte for byte.
//!
//! Every route answers admins only. Like `trash`, the auth rule table lets a
//! request through to the handler (an unmatched `/api/…` path defaults to the
//! `admin` scope), and each handler re-checks the principal the way Python's
//! `_require_admin` does: the principal must be a signed-in browser, a paired
//! app or an open (sign-in-off) admin — never a signed URL — and a write must
//! also carry `X-Downtify-Radio: 1`.
//!
//! The station is configured entirely by the environment: `DOWNTIFY_SUBWAVE_URL`
//! (an `http(s)` origin with no user/password/path/query/fragment) and
//! `DOWNTIFY_SUBWAVE_CREDENTIALS` (a `KEY=VALUE` file holding `ADMIN_USER` and
//! `ADMIN_PASS`). The on/off switch and the requested profile live in
//! `<data>/subwave-radio-settings.json`.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * the settings file is `<data>/subwave-radio-settings.json` directly:
//!   Python derives it from `state.settings_path` (`<data>/settings.json`),
//!   which has no Rust counterpart, and the Rust app never keeps a settings
//!   file anywhere else;
//! * `reqwest` has no `base_url`, so the station origin is prefixed onto each
//!   request path instead of being baked into the client;
//! * `httpx`'s `trust_env=False` becomes `no_proxy()` (the one environment knob
//!   `reqwest` would otherwise read), and `Timeout(8, connect=3)` becomes an
//!   8 s total / 3 s connect budget;
//! * the `BackgroundTask(client.aclose)` that closed the upstream stream has no
//!   counterpart: dropping the response body (which happens when the client
//!   disconnects) releases the pooled connection, so the stream is not held
//!   open past the request.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Extension, Path as UrlPath, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use crate::auth::{Principal, PrincipalKind};
use crate::error::{ApiError, ApiResult};
use crate::routes::api_path;
use crate::state::AppState;

/// The crossfade profiles: name → (duration seconds, equal-power crossfade).
const PROFILES: [(&str, i64, bool); 3] = [
    ("short", 4, false),
    ("steady", 10, true),
    ("long", 16, true),
];

/// The header every write must carry (Python's CSRF guard for the radio API).
const X_DOWNTIFY_RADIO: &str = "X-Downtify-Radio";
/// The response header that tells a reverse proxy not to buffer the stream.
const X_ACCEL_BUFFERING: HeaderName = HeaderName::from_static("x-accel-buffering");

/// The settings file name under `<data>` (`subwave-radio-settings.json`).
const SETTINGS_FILE: &str = "subwave-radio-settings.json";

/// One settings read-modify-write at a time (`radio_routes.py:settings_lock`).
static SETTINGS_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

/// The SUB/WAVE connector routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/v1/radio/settings"),
            get(radio_settings).post(save_radio_settings),
        )
        .route(
            &api_path("/v1/radio/settings/check"),
            post(check_connection),
        )
        .route(&api_path("/v1/radio"), get(radio_status))
        .route(&api_path("/v1/radio/wake"), post(prepare_radio))
        .route(&api_path("/v1/radio/cover/{track_id}"), get(radio_cover))
        .route(&api_path("/v1/radio/stream"), get(radio_stream))
}

// ── Refusals ────────────────────────────────────────────────────────────

/// `404 Radio unavailable` (`_connection`).
fn radio_unavailable() -> ApiError {
    ApiError::NotFound("Radio unavailable".into())
}

/// `503 Radio settings unavailable` (`_read`).
fn settings_unavailable() -> ApiError {
    ApiError::ServiceUnavailable("Radio settings unavailable".into())
}

/// `503 SUB/WAVE API unavailable` (`_json`).
fn api_unavailable() -> ApiError {
    ApiError::ServiceUnavailable("SUB/WAVE API unavailable".into())
}

/// `503 Invalid SUB/WAVE response` (`_json`).
fn invalid_response() -> ApiError {
    ApiError::ServiceUnavailable("Invalid SUB/WAVE response".into())
}

/// `503 SUB/WAVE admin credentials unavailable` (`_credentials`).
fn credentials_unavailable() -> ApiError {
    ApiError::ServiceUnavailable("SUB/WAVE admin credentials unavailable".into())
}

/// `404 Cover unavailable` (`radio_cover`).
fn cover_unavailable() -> ApiError {
    ApiError::NotFound("Cover unavailable".into())
}

/// `503 Radio stream unavailable` (`radio_stream`).
fn stream_unavailable() -> ApiError {
    ApiError::ServiceUnavailable("Radio stream unavailable".into())
}

// ── The station and its settings file ───────────────────────────────────

/// Read `DOWNTIFY_SUBWAVE_URL` and validate it (`_station`).
fn station() -> String {
    station_from(&std::env::var("DOWNTIFY_SUBWAVE_URL").unwrap_or_default())
}

/// Validate a candidate station origin (`_station`).
///
/// Accepts only an `http(s)` origin: a host with no username, password, path,
/// query or fragment. Trailing slashes are trimmed first, exactly as Python's
/// `rstrip('/')`, so `http://box/` and `http://box` are both fine. Anything
/// else yields `''`.
fn station_from(raw: &str) -> String {
    let value = raw.trim_end_matches('/').to_string();
    match reqwest::Url::parse(&value) {
        Ok(url) => {
            let ok = matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none();
            if ok { value } else { String::new() }
        }
        Err(_) => String::new(),
    }
}

/// The radio settings file (`_settings_path`).
fn settings_path(state: &AppState) -> PathBuf {
    state.paths.database_dir.join(SETTINGS_FILE)
}

/// Read the settings file (`_read`): a missing file means `enabled: true`, an
/// unreadable or non-object one is the `503` Python raises.
fn read_settings(path: &Path) -> ApiResult<Map<String, Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut defaults = Map::new();
            defaults.insert("enabled".into(), Value::Bool(true));
            return Ok(defaults);
        }
        Err(_) => return Err(settings_unavailable()),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(settings_unavailable()),
    }
}

/// Write the settings file atomically (`_write`): stage a sibling temp file and
/// rename it over the target, so a reader never sees a half-written file.
fn write_settings(path: &Path, settings: &Map<String, Value>) -> ApiResult<()> {
    let text = serde_json::to_string(settings).map_err(|_| settings_unavailable())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| settings_unavailable())?;
    }
    let staging = path.with_extension("json.tmp");
    std::fs::write(&staging, text).map_err(|_| settings_unavailable())?;
    std::fs::rename(&staging, path).map_err(|_| settings_unavailable())?;
    Ok(())
}

/// Whether the on/off switch reads as on (`_read().get('enabled', True)`).
fn settings_enabled(state: &AppState) -> ApiResult<bool> {
    let settings = read_settings(&settings_path(state))?;
    Ok(truthy(
        settings.get("enabled").unwrap_or(&Value::Bool(true)),
    ))
}

/// The `GET /settings` body from a settings map and a resolved station origin
/// (`_settings_view`).
fn settings_view_of(settings: &Map<String, Value>, endpoint: &str) -> Value {
    let transition = settings.get("transition").cloned().unwrap_or(Value::Null);
    let applied = settings.get("applied").cloned().unwrap_or(Value::Null);
    json!({
        "endpoint": if endpoint.is_empty() { Value::Null } else { Value::String(endpoint.to_string()) },
        "enabled": !endpoint.is_empty()
            && truthy(settings.get("enabled").unwrap_or(&Value::Bool(true))),
        "transition": transition,
        "pending": transition != applied,
    })
}

/// The `GET /settings` body (`_settings_view`).
fn settings_view(state: &AppState) -> ApiResult<Value> {
    let settings = read_settings(&settings_path(state))?;
    Ok(settings_view_of(&settings, &station()))
}

// ── Admin and credentials ───────────────────────────────────────────────

/// `403` unless the principal is an admin of an accepted kind, and — for a
/// write — carries the `X-Downtify-Radio: 1` header (`_require_admin`).
fn require_admin(principal: &Principal, headers: &HeaderMap, write: bool) -> ApiResult<()> {
    let allowed = matches!(
        principal.kind,
        PrincipalKind::Session | PrincipalKind::Device | PrincipalKind::Open
    );
    if !allowed || !principal.is_admin() {
        return Err(ApiError::Forbidden(
            "Radio requires an administrator".into(),
        ));
    }
    if write
        && headers
            .get(X_DOWNTIFY_RADIO)
            .and_then(|value| value.to_str().ok())
            != Some("1")
    {
        return Err(ApiError::Forbidden("Radio request rejected".into()));
    }
    Ok(())
}

/// Parse a `KEY=VALUE` credentials file into `(ADMIN_USER, ADMIN_PASS)`
/// (`_credentials`).
fn credentials_from(text: &str) -> Option<(String, String)> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.to_string(), value.to_string());
        }
    }
    let user = map.get("ADMIN_USER")?.clone();
    let pass = map.get("ADMIN_PASS")?.clone();
    Some((user, pass))
}

/// The station admin credentials from `DOWNTIFY_SUBWAVE_CREDENTIALS`
/// (`_credentials`).
fn credentials() -> ApiResult<(String, String)> {
    let path =
        std::env::var("DOWNTIFY_SUBWAVE_CREDENTIALS").map_err(|_| credentials_unavailable())?;
    let text = std::fs::read_to_string(path).map_err(|_| credentials_unavailable())?;
    credentials_from(&text).ok_or_else(credentials_unavailable)
}

// ── The upstream connection ─────────────────────────────────────────────

/// A prepared connection to the station (`httpx.AsyncClient` with a base URL).
struct Connection {
    /// The pooled HTTP client.
    client: reqwest::Client,
    /// The station origin every request path hangs off.
    base: String,
}

impl Connection {
    /// The absolute URL for a station-relative `path`.
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}

/// Build a client against the configured station (`_connection`).
///
/// `require_enabled = false` is the `check` route's way past the on/off switch.
fn connection(state: &AppState, require_enabled: bool) -> ApiResult<Connection> {
    let base = station();
    if base.is_empty() {
        return Err(radio_unavailable());
    }
    if require_enabled && !settings_enabled(state)? {
        return Err(radio_unavailable());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .connect_timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .map_err(|_| radio_unavailable())?;
    Ok(Connection { client, base })
}

/// One station API call, decoded to a JSON object (`_json`).
///
/// `payload = None` is a `GET`; otherwise a `POST` with the JSON body. Any
/// transport or status failure, or a non-object reply, is the `503` Python
/// raises.
async fn upstream_json(
    conn: &Connection,
    path: &str,
    auth: Option<&(String, String)>,
    payload: Option<&Value>,
) -> ApiResult<Value> {
    let mut request = if payload.is_some() {
        conn.client.post(conn.url(path))
    } else {
        conn.client.get(conn.url(path))
    };
    if let Some((user, pass)) = auth {
        request = request.basic_auth(user, Some(pass));
    }
    if let Some(body) = payload {
        request = request.json(body);
    }
    let response = request.send().await.map_err(|_| api_unavailable())?;
    let response = response.error_for_status().map_err(|_| api_unavailable())?;
    let data = response
        .json::<Value>()
        .await
        .map_err(|_| api_unavailable())?;
    if !data.is_object() {
        return Err(invalid_response());
    }
    Ok(data)
}

// ── The crossfade profiles ──────────────────────────────────────────────

/// Whether `name` names a known crossfade profile.
fn is_profile(name: &str) -> bool {
    PROFILES.iter().any(|(candidate, _, _)| *candidate == name)
}

/// The `(duration seconds, equal-power)` pair for a profile name.
fn profile_params(name: &str) -> Option<(i64, bool)> {
    PROFILES
        .iter()
        .find(|(candidate, _, _)| *candidate == name)
        .map(|(_, duration, equal)| (*duration, *equal))
}

/// Apply the requested profile to the station (`_apply_pending`).
///
/// Runs under the settings lock. It bails out — leaving the profile pending —
/// unless the station answers every step as expected: no listeners connected,
/// the settings saved exactly as asked, and the mixer restarted. Any refusal
/// keeps the profile pending rather than failing the request, exactly as
/// Python swallows the `HTTPException`.
async fn apply_pending(state: &AppState) {
    let _guard = SETTINGS_LOCK.lock().await;
    let path = settings_path(state);
    let Ok(mut settings) = read_settings(&path) else {
        return;
    };
    let Some(profile) = settings.get("transition").and_then(Value::as_str) else {
        return;
    };
    if settings.get("applied").and_then(Value::as_str) == Some(profile) {
        return;
    }
    let Some((duration, equal_power)) = profile_params(profile) else {
        return;
    };
    if !push_profile(state, duration, equal_power).await {
        return;
    }
    settings.insert("applied".into(), Value::String(profile.to_string()));
    let _ = write_settings(&path, &settings);
}

/// Drive the station through one profile change; `false` on any refusal.
async fn push_profile(state: &AppState, duration: i64, equal_power: bool) -> bool {
    let Ok(conn) = connection(state, true) else {
        return false;
    };
    let Ok(auth) = credentials() else {
        return false;
    };
    let Ok(listeners) = upstream_json(&conn, "/api/listeners/connections", Some(&auth), None).await
    else {
        return false;
    };
    // Python insists the count is exactly an int (a float or bool is refused).
    if !matches!(listeners.get("count"), Some(Value::Number(n)) if n.as_i64() == Some(0)) {
        return false;
    }
    let Ok(result) = upstream_json(
        &conn,
        "/api/settings",
        Some(&auth),
        Some(&json!({
            "crossfadeDuration": duration,
            "transitions": { "equalPowerCrossfade": equal_power },
        })),
    )
    .await
    else {
        return false;
    };
    let saved = result.get("saved");
    if !saved
        .and_then(|value| value.get("transitions"))
        .map(Value::is_object)
        .unwrap_or(false)
    {
        return false;
    }
    if saved
        .and_then(|value| value.get("crossfadeDuration"))
        .and_then(Value::as_f64)
        != Some(duration as f64)
    {
        return false;
    }
    if saved
        .and_then(|value| value.get("transitions"))
        .and_then(|value| value.get("equalPowerCrossfade"))
        != Some(&Value::Bool(equal_power))
    {
        return false;
    }
    let Ok(outcome) =
        upstream_json(&conn, "/api/restart-mixer", Some(&auth), Some(&json!({}))).await
    else {
        return false;
    };
    outcome.get("ok") == Some(&Value::Bool(true))
}

// ── Now-playing helpers ─────────────────────────────────────────────────

/// The milliseconds until the crossfade buffer fills (`transition_wait_ms`).
///
/// `None` when the station has not reported a usable `bufferSeconds` (0…60 s)
/// or a plausible `timestamp` (0…24 h old).
fn transition_wait_ms(data: &Value, now: f64) -> Option<i64> {
    let buffer = data
        .get("stream")
        .and_then(|stream| stream.get("bufferSeconds"))
        .and_then(Value::as_f64)?;
    if !(0.0..=60.0).contains(&buffer) {
        return None;
    }
    let started = data
        .get("nowPlaying")
        .and_then(|song| song.get("timestamp"))
        .and_then(Value::as_f64)?;
    let elapsed = now - started;
    if !(0.0..=86_400.0).contains(&elapsed) {
        return None;
    }
    Some(round_half_even((buffer - elapsed) * 1000.0).max(0.0) as i64)
}

/// Round to the nearest integer, ties to even — Python's `round` (`round` in
/// Rust rounds halves away from zero, which would differ on exact `.5`).
fn round_half_even(value: f64) -> f64 {
    let floor = value.floor();
    let diff = value - floor;
    if diff > 0.5 || (diff == 0.5 && (floor as i64) % 2 != 0) {
        floor + 1.0
    } else {
        floor
    }
}

/// The now-playing summary the UI reads (`radio_status`).
fn status_view(data: &Value, now: f64) -> Value {
    let song = data.get("nowPlaying").filter(|value| value.is_object());
    let key = song
        .and_then(|value| value.get("subsonic_id"))
        .map(track_key)
        .unwrap_or_default();
    let cover = if valid_track_id(&key) {
        Value::String(key)
    } else {
        Value::Null
    };
    let show = data.get("activeShow");
    json!({
        "online": data.get("streamOnline").map(truthy).unwrap_or(false),
        "title": song.and_then(|value| value.get("title")).cloned().unwrap_or(Value::Null),
        "artist": song.and_then(|value| value.get("artist")).cloned().unwrap_or(Value::Null),
        "theme": show.and_then(|value| value.get("name")).cloned().unwrap_or(Value::Null),
        "cover_id": cover.clone(),
        "track_id": cover,
        "track_started_at": song
            .and_then(|value| value.get("timestamp"))
            .filter(|value| is_integer(value))
            .cloned()
            .unwrap_or(Value::Null),
        "transition_wait_ms": transition_wait_ms(data, now)
            .map(|value| json!(value))
            .unwrap_or(Value::Null),
    })
}

/// The `subsonic_id` as the string Python's `str(x or '')` would build.
fn track_key(value: &Value) -> String {
    match value {
        Value::String(text) if !text.is_empty() => text.clone(),
        Value::Number(number) if number.as_f64() != Some(0.0) => number.to_string(),
        _ => String::new(),
    }
}

/// Whether `value` fully matches Python's `[A-Za-z0-9_-]{1,100}` track id.
fn valid_track_id(value: &str) -> bool {
    let mut count = 0usize;
    for ch in value.chars() {
        count += 1;
        if count > 100 || !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
            return false;
        }
    }
    count >= 1
}

// ── Small shared helpers ────────────────────────────────────────────────

/// Python truthiness for a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Whether a JSON number is an integer (`type(x) is int`).
fn is_integer(value: &Value) -> bool {
    matches!(value, Value::Number(number) if number.is_i64() || number.is_u64())
}

/// The `Content-Type` with its parameters stripped (`headers.get(...).split(';')[0]`).
fn header_media_type(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    Some(raw.split(';').next().unwrap_or("").to_string())
}

/// Add the no-cache headers every radio response carries (`NO_CACHE`).
fn insert_no_cache(headers: &mut HeaderMap) {
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(X_ACCEL_BUFFERING, HeaderValue::from_static("no"));
}

/// Set a header from a string, ignoring the (impossible here) invalid case.
fn insert_header(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

/// The request body as a JSON value (`Null` for anything that isn't one).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return Value::Null,
    };
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The current wall-clock time in seconds (`time.time()`).
fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

/// Parse the `RadioChange` body into the keys to write (`RadioChange` with
/// `extra='forbid'` and `exclude_none=True`).
fn parse_change(body: &Value) -> ApiResult<Vec<(String, Value)>> {
    let Some(map) = body.as_object() else {
        return Err(ApiError::Unprocessable("body must be an object".into()));
    };
    let mut out = Vec::new();
    for (key, value) in map {
        match key.as_str() {
            "enabled" => match value {
                Value::Null => {}
                Value::Bool(_) => out.push((key.clone(), value.clone())),
                _ => {
                    return Err(ApiError::Unprocessable("enabled must be a boolean".into()));
                }
            },
            "transition" => match value {
                Value::Null => {}
                Value::String(name) if is_profile(name) => {
                    out.push((key.clone(), value.clone()));
                }
                _ => {
                    return Err(ApiError::Unprocessable(
                        "transition must be one of short, steady, long".into(),
                    ));
                }
            },
            _ => {
                return Err(ApiError::Unprocessable(format!("unexpected field {key}")));
            }
        }
    }
    Ok(out)
}

// ── The routes ──────────────────────────────────────────────────────────

/// `GET /api/v1/radio/settings` — the connector's settings view.
async fn radio_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_admin(&principal, &headers, false)?;
    Ok(Json(settings_view(&state)?))
}

/// `POST /api/v1/radio/settings` — change `enabled` and/or `transition`.
async fn save_radio_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    request: Request,
) -> ApiResult<Json<Value>> {
    require_admin(&principal, &headers, true)?;
    if station().is_empty() {
        return Err(ApiError::Conflict {
            detail: "Set DOWNTIFY_SUBWAVE_URL first".into(),
            code: None,
        });
    }
    let change = parse_change(&read_json(request).await)?;
    let _guard = SETTINGS_LOCK.lock().await;
    let path = settings_path(&state);
    let mut settings = read_settings(&path)?;
    for (key, value) in change {
        settings.insert(key, value);
    }
    write_settings(&path, &settings)?;
    Ok(Json(settings_view(&state)?))
}

/// `POST /api/v1/radio/settings/check` — probe the station's admin API.
async fn check_connection(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_admin(&principal, &headers, true)?;
    let conn = connection(&state, false)?;
    let auth = credentials()?;
    let value = upstream_json(&conn, "/api/settings", Some(&auth), None).await?;
    if !value.get("values").map(Value::is_object).unwrap_or(false) {
        return Err(ApiError::ServiceUnavailable(
            "Unsupported SUB/WAVE settings".into(),
        ));
    }
    Ok(Json(json!({ "state": "connected" })))
}

/// `GET /api/v1/radio` — the now-playing summary.
async fn radio_status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_admin(&principal, &headers, false)?;
    let conn = connection(&state, true)?;
    let data = upstream_json(&conn, "/api/now-playing", None, None).await?;
    Ok(Json(status_view(&data, now_seconds())))
}

/// `POST /api/v1/radio/wake` — apply a pending crossfade profile.
async fn prepare_radio(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_admin(&principal, &headers, true)?;
    if station().is_empty() || !settings_enabled(&state)? {
        return Err(radio_unavailable());
    }
    apply_pending(&state).await;
    Ok(Json(json!({ "state": "on" })))
}

/// `GET /api/v1/radio/cover/{track_id}` — the station artwork.
async fn radio_cover(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    UrlPath(track_id): UrlPath<String>,
) -> ApiResult<Response> {
    require_admin(&principal, &headers, false)?;
    if !valid_track_id(&track_id) {
        return Err(cover_unavailable());
    }
    let conn = connection(&state, true)?;
    let response = conn
        .client
        .get(conn.url(&format!("/api/cover/{track_id}")))
        .send()
        .await
        .map_err(|_| cover_unavailable())?;
    let response = response
        .error_for_status()
        .map_err(|_| cover_unavailable())?;
    let Some(media_type) = header_media_type(response.headers()) else {
        return Err(cover_unavailable());
    };
    if !matches!(
        media_type.as_str(),
        "image/jpeg" | "image/png" | "image/webp" | "image/avif"
    ) {
        return Err(cover_unavailable());
    }
    let bytes = response.bytes().await.map_err(|_| cover_unavailable())?;
    let mut out = Response::new(Body::from(bytes));
    let out_headers = out.headers_mut();
    insert_header(out_headers, CONTENT_TYPE, &media_type);
    insert_no_cache(out_headers);
    Ok(out)
}

/// `GET /api/v1/radio/stream` — relay the station's `audio/mpeg` stream.
async fn radio_stream(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    require_admin(&principal, &headers, false)?;
    let conn = connection(&state, true)?;
    let response = conn
        .client
        .get(conn.url("/stream.mp3"))
        .send()
        .await
        .map_err(|_| stream_unavailable())?;
    let response = response
        .error_for_status()
        .map_err(|_| stream_unavailable())?;
    if header_media_type(response.headers()).as_deref() != Some("audio/mpeg") {
        return Err(stream_unavailable());
    }
    let mut out = Response::new(Body::from_stream(response.bytes_stream()));
    let out_headers = out.headers_mut();
    insert_header(out_headers, CONTENT_TYPE, "audio/mpeg");
    insert_no_cache(out_headers);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh temp directory for one test.
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("downtify-radio-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn station_accepts_only_bare_http_origins() {
        assert_eq!(station_from("http://box:8080"), "http://box:8080");
        assert_eq!(station_from("https://box"), "https://box");
        // Trailing slashes are trimmed, so both spell the same origin.
        assert_eq!(station_from("http://box/"), "http://box");
        assert_eq!(station_from("http://box:8080////"), "http://box:8080");
    }

    #[test]
    fn station_rejects_everything_else() {
        for raw in [
            "",
            "not a url",
            "ftp://box",
            "http://user@box",
            "http://user:pass@box",
            "http://box/radio",
            "http://box?x=1",
            "http://box#frag",
            "http://",
        ] {
            assert_eq!(station_from(raw), "", "expected {raw:?} to be refused");
        }
    }

    #[test]
    fn track_ids_match_the_pattern() {
        assert!(valid_track_id("abc"));
        assert!(valid_track_id("a_b-c123"));
        assert!(valid_track_id(&"a".repeat(100)));
        assert!(!valid_track_id(""));
        assert!(!valid_track_id(&"a".repeat(101)));
        assert!(!valid_track_id("a/b"));
        assert!(!valid_track_id("a b"));
        assert!(!valid_track_id("é"));
    }

    #[test]
    fn round_is_half_to_even() {
        assert_eq!(round_half_even(0.5), 0.0);
        assert_eq!(round_half_even(1.5), 2.0);
        assert_eq!(round_half_even(2.5), 2.0);
        assert_eq!(round_half_even(-0.5), 0.0);
        assert_eq!(round_half_even(-1.5), -2.0);
        assert_eq!(round_half_even(2.4), 2.0);
        assert_eq!(round_half_even(2.6), 3.0);
    }

    #[test]
    fn wait_ms_counts_down_the_buffer() {
        let data = json!({
            "stream": { "bufferSeconds": 5.0 },
            "nowPlaying": { "timestamp": 1000 }
        });
        assert_eq!(transition_wait_ms(&data, 1002.0), Some(3000));
        // A negative result is clamped to zero, never reported as negative.
        let full = json!({
            "stream": { "bufferSeconds": 0.0 },
            "nowPlaying": { "timestamp": 1000 }
        });
        assert_eq!(transition_wait_ms(&full, 1002.0), Some(0));
    }

    #[test]
    fn wait_ms_refuses_implausible_inputs() {
        let too_long =
            json!({ "stream": { "bufferSeconds": 61.0 }, "nowPlaying": { "timestamp": 0 } });
        assert_eq!(transition_wait_ms(&too_long, 1.0), None);
        let negative =
            json!({ "stream": { "bufferSeconds": -1.0 }, "nowPlaying": { "timestamp": 0 } });
        assert_eq!(transition_wait_ms(&negative, 1.0), None);
        // The song started in the future (or more than a day ago).
        let data = json!({ "stream": { "bufferSeconds": 5.0 }, "nowPlaying": { "timestamp": 0 } });
        assert_eq!(transition_wait_ms(&data, -1.0), None);
        assert_eq!(transition_wait_ms(&data, 86_401.0), None);
        // A boolean is not a number.
        let boolean =
            json!({ "stream": { "bufferSeconds": true }, "nowPlaying": { "timestamp": 0 } });
        assert_eq!(transition_wait_ms(&boolean, 1.0), None);
        // A missing stream block is not a number either.
        assert_eq!(transition_wait_ms(&json!({}), 1.0), None);
    }

    #[test]
    fn status_view_projects_the_now_playing_payload() {
        let data = json!({
            "streamOnline": true,
            "nowPlaying": { "subsonic_id": "abc-123", "title": "T", "artist": "A", "timestamp": 1000 },
            "activeShow": { "name": "Morning" },
            "stream": { "bufferSeconds": 5.0 }
        });
        let view = status_view(&data, 1002.0);
        assert_eq!(view["online"], json!(true));
        assert_eq!(view["title"], json!("T"));
        assert_eq!(view["artist"], json!("A"));
        assert_eq!(view["theme"], json!("Morning"));
        assert_eq!(view["cover_id"], json!("abc-123"));
        assert_eq!(view["track_id"], json!("abc-123"));
        assert_eq!(view["track_started_at"], json!(1000));
        assert_eq!(view["transition_wait_ms"], json!(3000));
    }

    #[test]
    fn status_view_blanks_an_invalid_or_missing_song() {
        let bad = json!({ "nowPlaying": { "subsonic_id": "bad/id" } });
        let view = status_view(&bad, 0.0);
        assert_eq!(view["cover_id"], Value::Null);
        assert_eq!(view["track_id"], Value::Null);
        assert_eq!(view["title"], Value::Null);
        assert_eq!(view["theme"], Value::Null);
        assert_eq!(view["transition_wait_ms"], Value::Null);
        assert_eq!(view["online"], json!(false));
        // A float timestamp is not an int, so it is dropped.
        let float = json!({ "nowPlaying": { "timestamp": 1.5 } });
        assert_eq!(status_view(&float, 0.0)["track_started_at"], Value::Null);
    }

    #[test]
    fn settings_view_reports_pendency() {
        let mut settings = Map::new();
        settings.insert("enabled".into(), Value::Bool(true));
        settings.insert("transition".into(), Value::String("short".into()));
        settings.insert("applied".into(), Value::String("short".into()));
        let view = settings_view_of(&settings, "http://box");
        assert_eq!(view["endpoint"], json!("http://box"));
        assert_eq!(view["enabled"], json!(true));
        assert_eq!(view["transition"], json!("short"));
        assert_eq!(view["pending"], json!(false));

        // A requested profile that is not the applied one is pending, and an
        // unset endpoint disables the connector.
        settings.insert("transition".into(), Value::String("long".into()));
        let view = settings_view_of(&settings, "");
        assert_eq!(view["endpoint"], Value::Null);
        assert_eq!(view["enabled"], json!(false));
        assert_eq!(view["pending"], json!(true));

        // No transition and no applied: both null, so not pending.
        let view = settings_view_of(&Map::new(), "http://box");
        assert_eq!(view["transition"], Value::Null);
        assert_eq!(view["pending"], json!(false));
    }

    #[test]
    fn settings_round_trip_through_disk() {
        let dir = temp_dir("settings");
        let path = dir.join(SETTINGS_FILE);
        // A missing file means the connector is on by default.
        let defaults = read_settings(&path).unwrap();
        assert_eq!(defaults.get("enabled"), Some(&Value::Bool(true)));

        let mut settings = Map::new();
        settings.insert("enabled".into(), Value::Bool(false));
        settings.insert("transition".into(), Value::String("steady".into()));
        write_settings(&path, &settings).unwrap();
        let read = read_settings(&path).unwrap();
        assert_eq!(read.get("enabled"), Some(&Value::Bool(false)));
        assert_eq!(
            read.get("transition"),
            Some(&Value::String("steady".into()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_read_refuses_garbage() {
        let dir = temp_dir("garbage");
        let path = dir.join(SETTINGS_FILE);
        std::fs::write(&path, "not json").unwrap();
        assert!(matches!(
            read_settings(&path),
            Err(ApiError::ServiceUnavailable(_))
        ));
        std::fs::write(&path, "[1, 2]").unwrap();
        assert!(matches!(
            read_settings(&path),
            Err(ApiError::ServiceUnavailable(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn credentials_require_both_keys() {
        let parsed = credentials_from("ADMIN_USER=admin\nADMIN_PASS=secret\n");
        assert_eq!(parsed, Some(("admin".into(), "secret".into())));
        // A password may itself contain '=' — only the first one splits.
        let parsed = credentials_from("ADMIN_USER=admin\nADMIN_PASS=a=b=c");
        assert_eq!(parsed, Some(("admin".into(), "a=b=c".into())));
        assert_eq!(credentials_from("ADMIN_USER=admin"), None);
        assert_eq!(credentials_from(""), None);
    }

    #[test]
    fn change_parsing_keeps_only_known_keys() {
        let change = parse_change(&json!({ "enabled": false, "transition": "long" })).unwrap();
        assert!(change.contains(&("enabled".into(), Value::Bool(false))));
        assert!(change.contains(&("transition".into(), Value::String("long".into()))));
        // A null is accepted and dropped (`exclude_none`).
        assert!(
            parse_change(&json!({ "enabled": null }))
                .unwrap()
                .is_empty()
        );
        assert!(parse_change(&json!({})).unwrap().is_empty());
        // An unknown field, a wrong type or a bad profile is a 422.
        for body in [
            json!({ "unknown": 1 }),
            json!({ "enabled": "yes" }),
            json!({ "transition": "medium" }),
            json!("not an object"),
        ] {
            assert!(matches!(
                parse_change(&body),
                Err(ApiError::Unprocessable(_))
            ));
        }
    }

    #[test]
    fn truthiness_matches_python() {
        for value in [
            json!("x"),
            json!(1),
            json!([1]),
            json!({ "a": 1 }),
            json!(true),
        ] {
            assert!(truthy(&value), "expected {value} to be truthy");
        }
        for value in [
            json!(""),
            json!(0),
            json!([]),
            json!({}),
            Value::Null,
            json!(false),
        ] {
            assert!(!truthy(&value), "expected {value} to be falsy");
        }
    }

    #[test]
    fn router_builds() {
        // The paths must all compile into the router without panicking.
        let _ = router();
    }
}
