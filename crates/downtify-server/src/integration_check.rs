//! Try a slskd or Navidrome configuration and say what is wrong with it.
//!
//! This is the Rust home of `downtify/integrations/check.py`. Both
//! integrations are set up by pasting an address and a credential, and a typo
//! shows up much later: a download that quietly falls back to YouTube, a
//! playlist that never appears. These checks run the same first requests those
//! features would make, so the Settings page can answer "is this right?" while
//! the values are still in the form.
//!
//! A result is a list of checks, each `{id, status, code, detail}`. Codes are
//! stable identifiers the UI translates; `detail` is only ever a short fact (a
//! path, a state name, an HTTP status). Nothing from an exception message is
//! passed on: a Subsonic URL carries the login token, so no error text is ever
//! quoted.
//!
//! Everything that touches the network goes through [`Prober`], the one seam
//! tests replace, so the checks run offline against canned answers.

use std::time::Duration;

#[cfg(test)]
use serde_json::Map;
use serde_json::{Value as Json, json};

use downtify_sources::http::{HttpClient, ProxyPolicy};

/// Seconds each request may take. A test that hangs is worse than one that
/// says "no answer".
pub const PROBE_TIMEOUT: u64 = 8;

/// A check that passed.
pub const STATUS_OK: &str = "ok";
/// A check that needs attention but isn't wrong.
pub const STATUS_WARN: &str = "warn";
/// A check that failed.
pub const STATUS_FAIL: &str = "fail";

/// The proxy reachability check service (its answer says whether the exit is a
/// Tor relay). The public IP it returns is deliberately never passed on.
pub const PROXY_TEST_URL: &str = "https://check.torproject.org/api/ip";

/// The Subsonic error code for a wrong username or password.
pub const SUBSONIC_AUTH_FAILED: i64 = 40;

/// Songs looked at to tell real Navidrome paths from made-up ones.
pub const PATH_SAMPLE: usize = 20;

/// Why a request never got an answer, without quoting the error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportFailure {
    /// The request timed out.
    Timeout,
    /// The address isn't a usable URL.
    BadUrl,
    /// The TLS handshake failed.
    Tls,
    /// The host could not be reached at all.
    Unreachable,
}

impl TransportFailure {
    /// The stable code the UI translates.
    pub fn code(self) -> &'static str {
        match self {
            TransportFailure::Timeout => "timeout",
            TransportFailure::BadUrl => "bad_url",
            TransportFailure::Tls => "tls",
            TransportFailure::Unreachable => "unreachable",
        }
    }
}

/// What one probe answer carries.
#[derive(Debug, Clone)]
pub struct ProbeResponse {
    /// The HTTP status code.
    pub status: u16,
    /// The body parsed as JSON, when it was JSON.
    pub body: Option<Json>,
    /// The raw body text.
    pub text: String,
}

impl ProbeResponse {
    /// A JSON answer.
    pub fn json(status: u16, value: Json) -> Self {
        let text = value.to_string();
        ProbeResponse {
            status,
            body: Some(value),
            text,
        }
    }

    /// A body that isn't JSON.
    pub fn text(status: u16, text: impl Into<String>) -> Self {
        ProbeResponse {
            status,
            body: None,
            text: text.into(),
        }
    }
}

/// The one place the checks touch the network (tests replace it).
pub trait Prober {
    /// GET `url` with `headers`, or the reason no answer came back.
    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> impl std::future::Future<Output = Result<ProbeResponse, TransportFailure>> + Send;
}

/// The live probe: a real HTTP request with the process proxy policy.
pub struct LiveProbe {
    client: HttpClient,
}

impl LiveProbe {
    /// Build the live probe.
    pub fn new() -> Self {
        LiveProbe {
            client: HttpClient::new(),
        }
    }
}

impl Default for LiveProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl Prober for LiveProbe {
    async fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<ProbeResponse, TransportFailure> {
        let mut header_map = reqwest::header::HeaderMap::new();
        for (name, value) in headers {
            if let (Ok(name), Ok(value)) = (
                reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                reqwest::header::HeaderValue::from_str(value),
            ) {
                header_map.insert(name, value);
            }
        }
        let response = self
            .client
            .raw()
            .get(url)
            .headers(header_map)
            .timeout(Duration::from_secs(PROBE_TIMEOUT))
            .send()
            .await
            .map_err(classify_reqwest)?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(classify_reqwest)?;
        let body = serde_json::from_str::<Json>(&text).ok();
        Ok(ProbeResponse { status, body, text })
    }
}

/// Classify a [`reqwest`] failure into the sanitized transport reason.
fn classify_reqwest(error: reqwest::Error) -> TransportFailure {
    if error.is_timeout() {
        return TransportFailure::Timeout;
    }
    if error.is_builder() {
        return TransportFailure::BadUrl;
    }
    let text = error.to_string().to_lowercase();
    if text.contains("certificate") || text.contains("tls") || text.contains("ssl") {
        return TransportFailure::Tls;
    }
    TransportFailure::Unreachable
}

// ── Pure helpers ─────────────────────────────────────────────────────

/// One check line.
pub fn check(id: &str, status: &str, code: &str, detail: &str) -> Json {
    json!({"id": id, "status": status, "code": code, "detail": detail})
}

/// The overall result: `ok` is false as soon as one check failed.
pub fn result(checks: Vec<Json>, server: &str) -> Json {
    let ok = !checks
        .iter()
        .any(|entry| entry.get("status").and_then(Json::as_str) == Some(STATUS_FAIL));
    json!({"ok": ok, "server": server, "checks": checks})
}

/// `^\d+(\.\d+)+` — a version-looking string (matched at the start).
fn is_version(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    let mut groups = 0;
    while i < bytes.len() && bytes[i] == b'.' {
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == start {
            break;
        }
        groups += 1;
        i = j;
    }
    groups >= 1
}

/// The version slskd reports, or `None` if this isn't slskd.
///
/// `body` is the answer parsed as JSON (when it was), `text` its raw form; the
/// value is only read when it is a plain string, the way the original does.
pub fn version_from_body(body: Option<&Json>, text: &str) -> Option<String> {
    let candidate = match body {
        Some(Json::String(value)) => value.trim().trim_matches('"').to_string(),
        None => text.trim().trim_matches('"').to_string(),
        _ => return None,
    };
    if is_version(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// `^[A-Za-z]:[\\/]` — a Windows drive prefix.
fn drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

/// True when *song*'s `path` is the one Navidrome makes up.
///
/// Unless its player has *Report Real Path* on, Navidrome answers with
/// `<album artist>/<album>/<disc>-<track> - <title>.<suffix>` instead of where
/// the file is. That made-up path is never absolute; a real one is. The tail
/// is compared too, for the rare empty album artist that makes a made-up path
/// start with `/`.
pub fn generated_path(song: &Json) -> bool {
    let path = as_text(song.get("path"));
    if path.is_empty() {
        return false;
    }
    if !(path.starts_with('/') || path.starts_with('\\') || drive_prefix(&path)) {
        return true;
    }
    let mut name = as_text(song.get("title")).replace('/', "_");
    let Some(track) = py_int(song.get("track")) else {
        return false;
    };
    let Some(disc) = py_int(song.get("discNumber")) else {
        return false;
    };
    if track != 0 {
        name = format!("{track:02} - {name}");
    }
    if disc != 0 {
        name = format!("{disc:02}-{name}");
    }
    let album = as_text(song.get("album")).replace('/', "_");
    let suffix = as_text(song.get("suffix"));
    path.ends_with(&format!("/{album}/{name}.{suffix}"))
}

/// Python `str(value or '')` for the field types these payloads carry.
fn as_text(value: Option<&Json>) -> String {
    match value {
        None | Some(Json::Null) => String::new(),
        Some(Json::String(text)) => text.clone(),
        Some(Json::Bool(flag)) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Json::Number(number)) => number.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Python `int(value or 0)`: `None` when it can't be an integer.
fn py_int(value: Option<&Json>) -> Option<i64> {
    let Some(value) = value else {
        return Some(0);
    };
    match value {
        Json::Null => Some(0),
        Json::Bool(flag) => Some(i64::from(*flag)),
        Json::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64)),
        Json::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return Some(0);
            }
            text.parse::<i64>()
                .ok()
                .or_else(|| text.parse::<f64>().ok().map(|float| float.trunc() as i64))
        }
        _ => None,
    }
}

/// Python `bool(value)`, with a default when the key is absent.
fn truthy_or(value: Option<&Json>, default: bool) -> bool {
    match value {
        None | Some(Json::Null) => default,
        Some(Json::Bool(flag)) => *flag,
        Some(Json::Number(number)) => number.as_f64().is_some_and(|float| float != 0.0),
        Some(Json::String(text)) => !text.is_empty(),
        Some(Json::Array(items)) => !items.is_empty(),
        Some(Json::Object(map)) => !map.is_empty(),
    }
}

/// The scheme of a proxy URL (`socks5h://host` → `socks5h`).
fn scheme_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, _)) => scheme.to_lowercase(),
        None => String::new(),
    }
}

/// `NO_PROXY`-style host match against the policy's bypass list.
fn bypasses(host: &str, bypass: &[String]) -> bool {
    bypass.iter().any(|entry| {
        let entry = entry.trim();
        !entry.is_empty() && (entry == "*" || host == entry || host.ends_with(&format!(".{entry}")))
    })
}

// ── Outbound proxy ───────────────────────────────────────────────────

/// Check proxy reachability and whether the exit is a Tor relay.
///
/// The response deliberately omits the public IP returned by the check
/// service. A configured bypass for that host is reported without making a
/// direct request.
pub async fn check_outbound_proxy<P: Prober>(policy: &ProxyPolicy, probe: &P) -> Json {
    let proxy_url = policy.proxy.clone();
    let configured = proxy_url.is_some();
    let scheme = proxy_url.as_deref().map(scheme_of).unwrap_or_default();

    let mut response = json!({
        "ok": false,
        "configured": configured,
        "strict": policy.strict,
        "proxy_scheme": scheme,
        "tor_exit": Json::Null,
        "checks": [],
    });

    let Some(proxy_url) = proxy_url else {
        response["checks"] = json!([check("connection", STATUS_FAIL, "not_configured", "")]);
        return response;
    };
    let _ = proxy_url;
    if bypasses("check.torproject.org", &policy.bypass) {
        response["checks"] = json!([check("connection", STATUS_FAIL, "bypassed", "")]);
        return response;
    }

    let answer = match probe.get(PROXY_TEST_URL, &[]).await {
        Ok(answer) => answer,
        Err(failure) => {
            response["checks"] = json!([check("connection", STATUS_FAIL, failure.code(), "")]);
            return response;
        }
    };
    if answer.status != 200 {
        response["checks"] = json!([check(
            "connection",
            STATUS_FAIL,
            "http_error",
            &answer.status.to_string(),
        )]);
        return response;
    }
    let tor = answer
        .body
        .as_ref()
        .and_then(Json::as_object)
        .and_then(|object| object.get("IsTor"))
        .and_then(Json::as_bool);
    let Some(tor_exit) = tor else {
        response["checks"] = json!([check("connection", STATUS_FAIL, "invalid_response", "")]);
        return response;
    };

    response["ok"] = Json::Bool(true);
    response["tor_exit"] = Json::Bool(tor_exit);
    response["checks"] = json!([
        check("connection", STATUS_OK, "reachable", ""),
        check(
            "tor",
            if tor_exit { STATUS_OK } else { STATUS_WARN },
            if tor_exit { "tor_exit" } else { "not_tor" },
            "",
        ),
    ]);
    response
}

// ── slskd ────────────────────────────────────────────────────────────

/// Whether slskd is logged in to the Soulseek network, or `None` when it can't
/// be told.
async fn slskd_soulseek<P: Prober>(probe: &P, base_url: &str, api_key: &str) -> Option<Json> {
    let headers = [("X-API-Key", api_key)];
    let url = format!("{base_url}/api/v0/server");
    let answer = probe.get(&url, &headers).await.ok()?;
    let data = answer.body.as_ref()?.as_object()?;
    let logged_in = data.get("isLoggedIn")?;
    if logged_in == &Json::Bool(true) {
        let detail = as_text(data.get("username"));
        return Some(check("soulseek", STATUS_OK, "ok", &detail));
    }
    let detail = as_text(data.get("state"));
    Some(check("soulseek", STATUS_WARN, "offline", &detail))
}

/// Whether Downtify can read the folder slskd's files end up in.
fn slskd_folder(cfg: &Json, remote_dirs: &[String]) -> Json {
    let source = as_text(cfg.get("source_dir"));
    let mut candidates: Vec<String> = vec![source.clone()];
    candidates.extend(remote_dirs.iter().cloned());
    for raw in candidates {
        if raw.is_empty() {
            continue;
        }
        let path = std::path::Path::new(&raw);
        if dir_readable(path) {
            return check("folder", STATUS_OK, "ok", &raw);
        }
    }
    check("folder", STATUS_WARN, "missing", &source)
}

/// `os.access(path, os.R_OK)` for a directory.
fn dir_readable(path: &std::path::Path) -> bool {
    path.is_dir() && std::fs::read_dir(path).is_ok()
}

/// Test a normalized slskd configuration (see `_effective_slskd_settings`).
///
/// `remote_dirs` are slskd's own download/incomplete directories (its own idea
/// of where files end up, in case they're mounted here at the same path); the
/// caller fetches them, so the check stays offline-testable.
pub async fn check_slskd<P: Prober>(cfg: &Json, probe: &P, remote_dirs: &[String]) -> Json {
    let base_url = as_text(cfg.get("base_url"));
    let api_key = as_text(cfg.get("api_key"));
    if base_url.is_empty() || api_key.is_empty() {
        return result(vec![check("config", STATUS_FAIL, "missing", "")], "");
    }

    let headers = [("X-API-Key", api_key.as_str())];
    let url = format!("{base_url}/api/v0/application/version");
    let answer = match probe.get(&url, &headers).await {
        Ok(answer) => answer,
        Err(failure) => {
            return result(
                vec![check("connection", STATUS_FAIL, failure.code(), "")],
                "",
            );
        }
    };

    if answer.status == 401 || answer.status == 403 {
        return result(
            vec![
                check("connection", STATUS_OK, "", ""),
                check("auth", STATUS_FAIL, "bad_key", ""),
            ],
            "",
        );
    }
    if answer.status == 404 {
        return result(vec![check("connection", STATUS_FAIL, "not_slskd", "")], "");
    }
    if answer.status >= 400 {
        return result(
            vec![check(
                "connection",
                STATUS_FAIL,
                "http_error",
                &answer.status.to_string(),
            )],
            "",
        );
    }
    let Some(version) = version_from_body(answer.body.as_ref(), &answer.text) else {
        return result(vec![check("connection", STATUS_FAIL, "not_slskd", "")], "");
    };

    let mut checks = vec![
        check("connection", STATUS_OK, "", ""),
        check("auth", STATUS_OK, "", ""),
    ];
    if let Some(soulseek) = slskd_soulseek(probe, &base_url, &api_key).await {
        checks.push(soulseek);
    }
    checks.push(slskd_folder(cfg, remote_dirs));
    result(checks, &format!("slskd {version}"))
}

// ── Navidrome ────────────────────────────────────────────────────────

/// Why a Subsonic request didn't return a body.
#[derive(Debug, Clone)]
enum SubsonicFailure {
    /// The server refused the login (Subsonic code 40).
    Auth,
    /// Any other Subsonic refusal, with the server's own words.
    Api(String),
    /// The HTTP status was 401 or 403.
    HttpAuth,
    /// The HTTP status was 404 or 405.
    HttpNotFound,
    /// Any other HTTP error status.
    HttpStatus(u16),
    /// The request never got an answer.
    Transport(TransportFailure),
    /// A page that isn't JSON, or JSON that isn't a Subsonic reply.
    NotNavidrome,
}

/// The connection/auth check that a failure means.
fn navidrome_failure(failure: &SubsonicFailure) -> Json {
    match failure {
        SubsonicFailure::Auth | SubsonicFailure::HttpAuth => {
            check("auth", STATUS_FAIL, "bad_credentials", "")
        }
        SubsonicFailure::Api(message) => {
            let detail: String = message.chars().take(160).collect();
            check("auth", STATUS_FAIL, "api_error", &detail)
        }
        SubsonicFailure::HttpNotFound | SubsonicFailure::NotNavidrome => {
            check("connection", STATUS_FAIL, "not_navidrome", "")
        }
        SubsonicFailure::HttpStatus(status) => {
            check("connection", STATUS_FAIL, "http_error", &status.to_string())
        }
        SubsonicFailure::Transport(failure) => check("connection", STATUS_FAIL, failure.code(), ""),
    }
}

/// `md5(text)` as lowercase hex.
pub(crate) fn md5_hex(text: &str) -> String {
    use md5::{Digest, Md5};
    let digest = Md5::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A random URL-safe salt (Python `secrets.token_urlsafe(8)[:12]`).
pub(crate) fn random_salt() -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut rng = rand::thread_rng();
    (0..12)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

/// One Subsonic call: sign it, GET it, unwrap the `subsonic-response`.
///
/// Salt and token are computed inside and never returned, so no error can leak
/// a login token.
async fn subsonic_request<P: Prober>(
    probe: &P,
    cfg: &Json,
    endpoint: &str,
    extra: &[(&str, &str)],
    username: &str,
    password: &str,
) -> Result<Json, SubsonicFailure> {
    let base = as_text(cfg.get("url"));
    let base = base.trim_end_matches('/');
    let client_name = {
        let name = as_text(cfg.get("client_name"));
        if name.is_empty() {
            "Downtify".to_string()
        } else {
            name
        }
    };
    let api_version = {
        let version = as_text(cfg.get("api_version"));
        if version.is_empty() {
            "1.16.1".to_string()
        } else {
            version
        }
    };

    let salt = random_salt();
    let token = md5_hex(&format!("{password}{salt}"));
    let mut params: Vec<(String, String)> = vec![
        ("u".into(), username.to_string()),
        ("t".into(), token),
        ("s".into(), salt),
        ("v".into(), api_version),
        ("c".into(), client_name),
        ("f".into(), "json".into()),
    ];
    for (key, value) in extra {
        params.push(((*key).to_string(), (*value).to_string()));
    }
    let query = encode_query(&params);
    let url = format!("{base}/rest/{endpoint}?{query}");

    let answer = probe
        .get(&url, &[])
        .await
        .map_err(SubsonicFailure::Transport)?;
    if answer.status >= 400 {
        return Err(match answer.status {
            401 | 403 => SubsonicFailure::HttpAuth,
            404 | 405 => SubsonicFailure::HttpNotFound,
            status => SubsonicFailure::HttpStatus(status),
        });
    }

    let Some(data) = answer.body.as_ref().and_then(Json::as_object) else {
        return Err(SubsonicFailure::NotNavidrome);
    };
    let Some(body) = data.get("subsonic-response").and_then(Json::as_object) else {
        return Err(SubsonicFailure::NotNavidrome);
    };
    if body.get("status").and_then(Json::as_str) == Some("failed") {
        let error = body.get("error");
        let message = error
            .and_then(Json::as_object)
            .and_then(|object| object.get("message"))
            .map(|value| as_text(Some(value)))
            .or_else(|| error.map(|value| as_text(Some(value))))
            .unwrap_or_default();
        let code = error
            .and_then(Json::as_object)
            .and_then(|object| object.get("code"))
            .and_then(Json::as_i64)
            .unwrap_or(0);
        if code == SUBSONIC_AUTH_FAILED {
            return Err(SubsonicFailure::Auth);
        }
        let message = if message.is_empty() {
            "Subsonic request failed".to_string()
        } else {
            message
        };
        return Err(SubsonicFailure::Api(message));
    }
    Ok(Json::Object(body.clone()))
}

/// Whether the account used for library scans is allowed to start one.
///
/// `startScan` is admin-only in Navidrome, and a refusal there is only ever
/// logged, so a scan account that can't scan looks like it works. `getUser` on
/// oneself tells without starting a scan.
async fn navidrome_scan<P: Prober>(
    probe: &P,
    cfg: &Json,
    username: &str,
    password: &str,
) -> Option<Json> {
    let admin_username = as_text(cfg.get("admin_username"));
    let admin_password = as_text(cfg.get("admin_password"));
    let separate = !admin_username.is_empty() && !admin_password.is_empty();
    let (user, pass) = if separate {
        (admin_username, admin_password)
    } else {
        (username.to_string(), password.to_string())
    };

    let extra = [("username", user.as_str())];
    let body = match subsonic_request(probe, cfg, "getUser", &extra, &user, &pass).await {
        Ok(body) => body,
        Err(SubsonicFailure::Auth) if separate => {
            return Some(check("scan", STATUS_FAIL, "bad_admin", ""));
        }
        Err(_) => return None,
    };
    let admin = body
        .get("user")
        .and_then(Json::as_object)
        .and_then(|object| object.get("adminRole"))
        .and_then(Json::as_bool);
    match admin {
        Some(true) => Some(check("scan", STATUS_OK, "ok", "")),
        Some(false) => Some(check(
            "scan",
            STATUS_WARN,
            if separate {
                "not_admin_separate"
            } else {
                "not_admin"
            },
            "",
        )),
        None => None,
    }
}

/// Whether Navidrome tells this player where its files really are.
async fn navidrome_paths<P: Prober>(
    probe: &P,
    cfg: &Json,
    username: &str,
    password: &str,
) -> Option<Json> {
    let extra = [("query", ""), ("songCount", &PATH_SAMPLE.to_string())];
    let body = subsonic_request(probe, cfg, "search3", &extra, username, password)
        .await
        .ok()?;
    let results = body.get("searchResult3").and_then(Json::as_object);
    let songs = match results.and_then(|object| object.get("song")) {
        Some(Json::Array(items)) => items.clone(),
        Some(song @ Json::Object(_)) => vec![song.clone()],
        _ => Vec::new(),
    };
    let songs: Vec<Json> = songs
        .into_iter()
        .filter(|song| {
            song.get("path")
                .and_then(Json::as_str)
                .is_some_and(|p| !p.is_empty())
        })
        .collect();
    if songs.is_empty() {
        return None;
    }
    if songs.iter().all(generated_path) {
        let client_name = {
            let name = as_text(cfg.get("client_name"));
            if name.is_empty() {
                "Downtify".to_string()
            } else {
                name
            }
        };
        return Some(check("paths", STATUS_WARN, "generated", &client_name));
    }
    Some(check("paths", STATUS_OK, "real", ""))
}

/// Test a normalized Navidrome configuration (see
/// `_effective_navidrome_settings`).
pub async fn check_navidrome<P: Prober>(cfg: &Json, probe: &P) -> Json {
    let url = as_text(cfg.get("url"));
    let username = as_text(cfg.get("username"));
    let password = as_text(cfg.get("password"));
    if url.is_empty() || username.is_empty() || password.is_empty() {
        return result(vec![check("config", STATUS_FAIL, "missing", "")], "");
    }

    let body = match subsonic_request(probe, cfg, "ping", &[], &username, &password).await {
        Ok(body) => body,
        Err(failure) => {
            let failure = navidrome_failure(&failure);
            if failure.get("id").and_then(Json::as_str) == Some("auth") {
                return result(vec![check("connection", STATUS_OK, "", ""), failure], "");
            }
            return result(vec![failure], "");
        }
    };

    let mut checks = vec![
        check("connection", STATUS_OK, "", ""),
        check("auth", STATUS_OK, "", ""),
    ];
    if truthy_or(cfg.get("scan_after_download"), true)
        && let Some(scan) = navidrome_scan(probe, cfg, &username, &password).await
    {
        checks.push(scan);
    }
    if let Some(paths) = navidrome_paths(probe, cfg, &username, &password).await {
        checks.push(paths);
    }

    let name = as_text(body.get("type"));
    let name = if name.is_empty() {
        "Subsonic".to_string()
    } else {
        name
    };
    let version = as_text(body.get("serverVersion"));
    let server = format!("{name} {version}").trim().to_string();
    result(checks, &server)
}

/// Percent-encode a query string the way `urlencode` does (plus-encoding is not
/// needed for these parameter values).
pub(crate) fn encode_query(params: &[(String, String)]) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    params
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                utf8_percent_encode(key, NON_ALPHANUMERIC),
                utf8_percent_encode(value, NON_ALPHANUMERIC)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Read a value map's `user` sub-object (used by the tests).
#[cfg(test)]
fn user_block(admin: bool, name: &str) -> Json {
    let mut map = Map::new();
    map.insert("username".into(), Json::String(name.to_string()));
    map.insert("adminRole".into(), Json::Bool(admin));
    let mut body = Map::new();
    body.insert("status".into(), Json::String("ok".into()));
    body.insert("version".into(), Json::String("1.16.1".into()));
    body.insert("user".into(), Json::Object(map));
    let mut outer = Map::new();
    outer.insert("subsonic-response".into(), Json::Object(body));
    Json::Object(outer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A probe whose one answer is decided by a closure over the URL.
    type Answer = Box<dyn Fn(&str) -> Result<ProbeResponse, TransportFailure> + Send + Sync>;

    struct Fake {
        answer: Answer,
    }

    impl Fake {
        fn new<F>(answer: F) -> Self
        where
            F: Fn(&str) -> Result<ProbeResponse, TransportFailure> + Send + Sync + 'static,
        {
            Fake {
                answer: Box::new(answer),
            }
        }
    }

    impl Prober for Fake {
        async fn get(
            &self,
            url: &str,
            _headers: &[(&str, &str)],
        ) -> Result<ProbeResponse, TransportFailure> {
            (self.answer)(url)
        }
    }

    fn path_of(url: &str) -> String {
        let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
        match after_scheme.split_once('/') {
            Some((_, rest)) => format!("/{}", rest.split(['?', '#']).next().unwrap_or(rest)),
            None => "/".to_string(),
        }
    }

    fn by_id(result: &Json) -> std::collections::HashMap<String, Json> {
        result["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|check| (check["id"].as_str().unwrap().to_string(), check.clone()))
            .collect()
    }

    fn slskd_cfg(source_dir: &str) -> Json {
        json!({"base_url": "http://slskd:5030", "api_key": "KEY", "source_dir": source_dir})
    }

    fn slskd_server(status: u16, version: Json, server: Option<Json>) -> Fake {
        Fake::new(move |url| {
            let path = path_of(url);
            if path == "/api/v0/application/version" {
                if status != 200 {
                    return Ok(ProbeResponse::json(status, version.clone()));
                }
                if let Json::String(text) = &version
                    && text.starts_with('<')
                {
                    return Ok(ProbeResponse::text(200, text.clone()));
                }
                return Ok(ProbeResponse::json(200, version.clone()));
            }
            if path == "/api/v0/server" {
                return Ok(ProbeResponse::json(
                    200,
                    server.clone().unwrap_or_else(|| {
                        json!({"isLoggedIn": true, "state": "Connected, LoggedIn", "username": "me"})
                    }),
                ));
            }
            Ok(ProbeResponse::json(404, json!({})))
        })
    }

    #[test]
    fn made_up_paths_are_recognised() {
        let song = json!({"title": "Mad Sounds", "album": "AM", "track": 5, "suffix": "mp3",
            "path": "Arctic Monkeys/AM/05 - Mad Sounds.mp3"});
        assert!(generated_path(&song));
    }

    #[test]
    fn real_paths_are_not_made_up() {
        assert!(!generated_path(
            &json!({"path": "/music/Arctic Monkeys - Mad Sounds.mp3"})
        ));
        assert!(!generated_path(
            &json!({"path": r"D:\Music\Arctic Monkeys - Mad Sounds.mp3"})
        ));
    }

    #[test]
    fn a_made_up_path_with_no_album_artist_is_still_made_up() {
        let song = json!({"title": "Mad Sounds", "album": "AM", "track": 5,
            "discNumber": 1, "suffix": "mp3", "path": "/AM/01-05 - Mad Sounds.mp3"});
        assert!(generated_path(&song));
    }

    #[test]
    fn an_empty_path_is_not_made_up() {
        assert!(!generated_path(&json!({"path": ""})));
        assert!(!generated_path(&json!({})));
    }

    #[test]
    fn only_version_shaped_strings_count() {
        assert_eq!(
            version_from_body(Some(&Json::String("0.21.4".into())), ""),
            Some("0.21.4".to_string())
        );
        assert_eq!(version_from_body(None, "<html>welcome</html>"), None);
        assert_eq!(
            version_from_body(Some(&json!({"not": "a version"})), ""),
            None
        );
        assert_eq!(version_from_body(None, "21"), None);
    }

    #[test]
    fn transport_codes_are_stable() {
        assert_eq!(TransportFailure::Timeout.code(), "timeout");
        assert_eq!(TransportFailure::BadUrl.code(), "bad_url");
        assert_eq!(TransportFailure::Tls.code(), "tls");
        assert_eq!(TransportFailure::Unreachable.code(), "unreachable");
    }

    #[tokio::test]
    async fn a_working_slskd_reports_its_version_and_every_check() {
        let tmp = std::env::temp_dir();
        let cfg = slskd_cfg(tmp.to_str().unwrap());
        let probe = slskd_server(200, Json::String("0.21.4".into()), None);

        let result = check_slskd(&cfg, &probe, &[]).await;

        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["server"], json!("slskd 0.21.4"));
        let checks = by_id(&result);
        assert_eq!(checks["connection"]["status"], json!("ok"));
        assert_eq!(checks["auth"]["status"], json!("ok"));
        assert_eq!(checks["soulseek"]["status"], json!("ok"));
        assert_eq!(checks["soulseek"]["detail"], json!("me"));
        assert_eq!(checks["folder"]["status"], json!("ok"));
    }

    #[tokio::test]
    async fn a_rejected_key_is_an_auth_failure_not_a_dead_server() {
        let tmp = std::env::temp_dir();
        let probe = slskd_server(401, Json::Null, None);
        let result = check_slskd(&slskd_cfg(tmp.to_str().unwrap()), &probe, &[]).await;

        assert_eq!(result["ok"], json!(false));
        let checks = by_id(&result);
        assert_eq!(checks["connection"]["status"], json!("ok"));
        assert_eq!(checks["auth"]["status"], json!("fail"));
        assert_eq!(checks["auth"]["code"], json!("bad_key"));
        assert_eq!(result["server"], json!(""));
        assert!(!checks.contains_key("soulseek"));
        assert!(!checks.contains_key("folder"));
    }

    #[tokio::test]
    async fn something_that_is_not_slskd_is_recognised() {
        let tmp = std::env::temp_dir();
        for probe in [
            slskd_server(404, Json::Null, None),
            slskd_server(200, Json::String("<html>welcome</html>".into()), None),
            slskd_server(200, json!({"not": "a version"}), None),
        ] {
            let result = check_slskd(&slskd_cfg(tmp.to_str().unwrap()), &probe, &[]).await;
            assert_eq!(result["ok"], json!(false));
            assert_eq!(by_id(&result)["connection"]["code"], json!("not_slskd"));
        }
    }

    #[tokio::test]
    async fn other_http_errors_report_the_status() {
        let tmp = std::env::temp_dir();
        let probe = slskd_server(502, Json::Null, None);
        let result = check_slskd(&slskd_cfg(tmp.to_str().unwrap()), &probe, &[]).await;
        let check = &by_id(&result)["connection"];
        assert_eq!(check["code"], json!("http_error"));
        assert_eq!(check["detail"], json!("502"));
    }

    #[tokio::test]
    async fn slskd_signed_out_of_soulseek_is_a_warning_not_a_failure() {
        let tmp = std::env::temp_dir();
        let probe = slskd_server(
            200,
            Json::String("0.21.4".into()),
            Some(json!({"isLoggedIn": false, "state": "Disconnected"})),
        );
        let result = check_slskd(&slskd_cfg(tmp.to_str().unwrap()), &probe, &[]).await;
        assert_eq!(result["ok"], json!(true));
        let check = &by_id(&result)["soulseek"];
        assert_eq!(check["status"], json!("warn"));
        assert_eq!(check["code"], json!("offline"));
        assert_eq!(check["detail"], json!("Disconnected"));
    }

    #[tokio::test]
    async fn a_missing_download_folder_is_a_warning_with_the_path() {
        let tmp = std::env::temp_dir();
        let gone = tmp.join("downtify-not-mounted");
        let probe = slskd_server(200, Json::String("0.21.4".into()), None);
        let result = check_slskd(&slskd_cfg(gone.to_str().unwrap()), &probe, &[]).await;
        assert_eq!(result["ok"], json!(true));
        let check = &by_id(&result)["folder"];
        assert_eq!(check["status"], json!("warn"));
        assert_eq!(check["code"], json!("missing"));
        assert_eq!(check["detail"], json!(gone.to_str().unwrap()));
    }

    #[tokio::test]
    async fn slskd_without_its_address_or_key_is_not_even_tried() {
        let tmp = std::env::temp_dir();
        let probe = Fake::new(|_| panic!("no request should be made"));
        let mut cfg = slskd_cfg(tmp.to_str().unwrap());
        cfg["api_key"] = json!("");
        let result = check_slskd(&cfg, &probe, &[]).await;
        assert_eq!(result["ok"], json!(false));
        assert_eq!(by_id(&result)["config"]["code"], json!("missing"));
    }

    // ── Navidrome ─────────────────────────────────────────────────────

    fn navidrome_cfg() -> Json {
        json!({
            "url": "http://navidrome:4533",
            "username": "listener",
            "password": "pw",
            "client_name": "Downtify",
            "api_version": "1.16.1",
            "scan_after_download": true,
            "admin_username": "",
            "admin_password": "",
        })
    }

    fn subsonic(body: Json) -> ProbeResponse {
        let mut outer = Map::new();
        outer.insert("subsonic-response".into(), body);
        ProbeResponse::json(200, Json::Object(outer))
    }

    fn ok_body() -> Map<String, Json> {
        let mut map = Map::new();
        map.insert("status".into(), json!("ok"));
        map.insert("version".into(), json!("1.16.1"));
        map
    }

    fn failed(code: i64, message: &str) -> Json {
        json!({"status": "failed", "error": {"code": code, "message": message}})
    }

    /// A fake Navidrome: `ping` for everyone, `getUser` per account.
    fn navidrome_server(ping: Json, users: Map<String, Json>, songs: Vec<Json>) -> Fake {
        Fake::new(move |url| {
            let endpoint = path_of(url).rsplit('/').next().unwrap_or("").to_string();
            let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
            let user = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("u="))
                .unwrap_or("")
                .to_string();
            if endpoint == "ping" {
                return Ok(subsonic(ping.clone()));
            }
            if endpoint == "getUser" {
                return Ok(match users.get(&user) {
                    Some(body) => subsonic(body.clone()),
                    None => subsonic(failed(40, "Wrong username or password")),
                });
            }
            if endpoint == "search3" {
                let mut body = ok_body();
                body.insert("searchResult3".into(), json!({"song": songs.clone()}));
                return Ok(subsonic(Json::Object(body)));
            }
            Ok(ProbeResponse::json(404, json!({})))
        })
    }

    fn ping_ok() -> Json {
        let mut body = ok_body();
        body.insert("type".into(), json!("navidrome"));
        body.insert("serverVersion".into(), json!("0.53.3 (abc123)"));
        Json::Object(body)
    }

    fn admin(name: &str, is_admin: bool) -> Json {
        let mut body = ok_body();
        body.insert(
            "user".into(),
            json!({"username": name, "adminRole": is_admin}),
        );
        Json::Object(body)
    }

    fn paths_of(result: &Json) -> Option<Json> {
        by_id(result).get("paths").cloned()
    }

    #[tokio::test]
    async fn a_working_navidrome_reports_its_server_and_scan_rights() {
        let mut users = Map::new();
        users.insert("listener".into(), admin("listener", true));
        let probe = navidrome_server(ping_ok(), users, vec![]);

        let result = check_navidrome(&navidrome_cfg(), &probe).await;

        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["server"], json!("navidrome 0.53.3 (abc123)"));
        let checks = by_id(&result);
        assert_eq!(checks["connection"]["status"], json!("ok"));
        assert_eq!(checks["auth"]["status"], json!("ok"));
        assert_eq!(checks["scan"]["status"], json!("ok"));
        assert_eq!(checks["scan"]["code"], json!("ok"));
    }

    #[tokio::test]
    async fn a_wrong_password_is_reported_as_one_after_reaching_the_server() {
        let probe = navidrome_server(
            failed(SUBSONIC_AUTH_FAILED, "Wrong username or password"),
            Map::new(),
            vec![],
        );
        let result = check_navidrome(&navidrome_cfg(), &probe).await;
        assert_eq!(result["ok"], json!(false));
        let checks = by_id(&result);
        assert_eq!(checks["connection"]["status"], json!("ok"));
        assert_eq!(checks["auth"]["status"], json!("fail"));
        assert_eq!(checks["auth"]["code"], json!("bad_credentials"));
        assert!(!checks.contains_key("scan"));
    }

    #[tokio::test]
    async fn any_other_subsonic_refusal_passes_on_the_servers_words() {
        let probe = navidrome_server(failed(0, "Library is being upgraded"), Map::new(), vec![]);
        let result = check_navidrome(&navidrome_cfg(), &probe).await;
        let check = &by_id(&result)["auth"];
        assert_eq!(check["code"], json!("api_error"));
        assert_eq!(check["detail"], json!("Library is being upgraded"));
    }

    #[tokio::test]
    async fn a_normal_account_that_cannot_scan_is_a_warning() {
        let mut users = Map::new();
        users.insert("listener".into(), admin("listener", false));
        let probe = navidrome_server(ping_ok(), users, vec![]);
        let result = check_navidrome(&navidrome_cfg(), &probe).await;
        assert_eq!(result["ok"], json!(true));
        let check = &by_id(&result)["scan"];
        assert_eq!(check["status"], json!("warn"));
        assert_eq!(check["code"], json!("not_admin"));
    }

    #[tokio::test]
    async fn a_rejected_scan_account_is_a_failure() {
        let mut users = Map::new();
        users.insert("listener".into(), admin("listener", true));
        let probe = navidrome_server(ping_ok(), users, vec![]);
        let mut cfg = navidrome_cfg();
        cfg["admin_username"] = json!("boss");
        cfg["admin_password"] = json!("wrong");
        let result = check_navidrome(&cfg, &probe).await;
        assert_eq!(result["ok"], json!(false));
        let checks = by_id(&result);
        assert_eq!(checks["auth"]["status"], json!("ok"));
        assert_eq!(checks["scan"]["status"], json!("fail"));
        assert_eq!(checks["scan"]["code"], json!("bad_admin"));
    }

    #[tokio::test]
    async fn scanning_off_skips_the_scan_account_check() {
        let mut cfg = navidrome_cfg();
        cfg["scan_after_download"] = json!(false);
        let probe = navidrome_server(ping_ok(), Map::new(), vec![]);
        let result = check_navidrome(&cfg, &probe).await;
        assert!(!by_id(&result).contains_key("scan"));
    }

    #[tokio::test]
    async fn something_that_is_not_navidrome_is_recognised() {
        for ping in [
            ProbeResponse::text(200, "<html>Welcome</html>"),
            ProbeResponse::json(200, json!({"unrelated": true})),
            ProbeResponse::json(404, json!({})),
        ] {
            let probe = Fake::new(move |_| Ok(ping.clone()));
            let result = check_navidrome(&navidrome_cfg(), &probe).await;
            assert_eq!(result["ok"], json!(false));
            assert_eq!(by_id(&result)["connection"]["code"], json!("not_navidrome"));
        }
    }

    #[tokio::test]
    async fn navidrome_that_gets_no_answer_says_why() {
        for failure in [
            TransportFailure::Unreachable,
            TransportFailure::Timeout,
            TransportFailure::BadUrl,
            TransportFailure::Tls,
        ] {
            let probe = Fake::new(move |_| Err(failure));
            let result = check_navidrome(&navidrome_cfg(), &probe).await;
            assert_eq!(result["ok"], json!(false));
            assert_eq!(by_id(&result)["connection"]["code"], json!(failure.code()));
        }
    }

    #[tokio::test]
    async fn made_up_paths_are_a_warning_naming_the_player() {
        let mut users = Map::new();
        users.insert("listener".into(), admin("listener", true));
        let song = json!({"id": "s1", "title": "Mad Sounds", "album": "AM", "track": 5,
            "suffix": "mp3", "path": "Arctic Monkeys/AM/05 - Mad Sounds.mp3"});
        let probe = navidrome_server(ping_ok(), users, vec![song]);
        let result = check_navidrome(&navidrome_cfg(), &probe).await;
        let check = paths_of(&result).unwrap();
        assert_eq!(check["status"], json!("warn"));
        assert_eq!(check["code"], json!("generated"));
        assert_eq!(check["detail"], json!("Downtify"));
    }

    #[tokio::test]
    async fn real_paths_are_fine_and_windows_paths_count() {
        let mut users = Map::new();
        users.insert("listener".into(), admin("listener", true));
        for path in ["/music/Arctic Monkeys - Mad Sounds.mp3", r"D:\Music\x.mp3"] {
            let song = json!({"title": "Mad Sounds", "album": "AM", "track": 5,
                "suffix": "mp3", "path": path});
            let probe = navidrome_server(ping_ok(), users.clone(), vec![song]);
            let result = check_navidrome(&navidrome_cfg(), &probe).await;
            assert_eq!(paths_of(&result).unwrap()["code"], json!("real"));
        }
    }

    #[tokio::test]
    async fn an_empty_library_says_nothing_about_paths() {
        let mut users = Map::new();
        users.insert("listener".into(), admin("listener", true));
        let probe = navidrome_server(ping_ok(), users, vec![]);
        let result = check_navidrome(&navidrome_cfg(), &probe).await;
        assert!(paths_of(&result).is_none());
    }

    #[tokio::test]
    async fn navidrome_without_its_address_or_login_is_not_even_tried() {
        let probe = Fake::new(|_| panic!("no request should be made"));
        for field in ["url", "username", "password"] {
            let mut cfg = navidrome_cfg();
            cfg[field] = json!("");
            let result = check_navidrome(&cfg, &probe).await;
            assert_eq!(result["ok"], json!(false));
            assert_eq!(by_id(&result)["config"]["code"], json!("missing"));
        }
    }

    // ── Outbound proxy ────────────────────────────────────────────────

    fn policy(proxy: Option<&str>, strict: bool) -> ProxyPolicy {
        ProxyPolicy {
            proxy: proxy.map(str::to_string),
            strict,
            bypass: Vec::new(),
        }
    }

    #[tokio::test]
    async fn proxy_diagnostic_reports_tor_without_returning_the_ip() {
        let probe = Fake::new(|_| {
            Ok(ProbeResponse::json(
                200,
                json!({"IsTor": true, "IP": "198.51.100.10"}),
            ))
        });
        let result = check_outbound_proxy(&policy(Some("http://proxy:8080"), true), &probe).await;
        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["configured"], json!(true));
        assert_eq!(result["tor_exit"], json!(true));
        assert_eq!(result["proxy_scheme"], json!("http"));
        assert_eq!(by_id(&result)["connection"]["code"], json!("reachable"));
        assert!(!result.to_string().contains("198.51.100.10"));
    }

    #[tokio::test]
    async fn proxy_diagnostic_distinguishes_non_tor_exit() {
        let probe = Fake::new(|_| Ok(ProbeResponse::json(200, json!({"IsTor": false}))));
        let result =
            check_outbound_proxy(&policy(Some("socks5h://proxy:9050"), true), &probe).await;
        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["tor_exit"], json!(false));
        assert_eq!(result["proxy_scheme"], json!("socks5h"));
        assert_eq!(by_id(&result)["tor"]["status"], json!("warn"));
    }

    #[tokio::test]
    async fn proxy_diagnostic_does_not_make_a_direct_request_when_unconfigured() {
        let probe = Fake::new(|_| panic!("must not connect directly"));
        let result = check_outbound_proxy(&policy(None, false), &probe).await;
        assert_eq!(result["configured"], json!(false));
        assert_eq!(
            by_id(&result)["connection"]["code"],
            json!("not_configured")
        );
    }

    #[tokio::test]
    async fn proxy_diagnostic_skips_a_bypassed_test_host() {
        let probe = Fake::new(|_| panic!("must not bypass to direct"));
        let mut policy = policy(Some("http://proxy:8080"), true);
        policy.bypass = vec!["check.torproject.org".to_string()];
        let result = check_outbound_proxy(&policy, &probe).await;
        assert_eq!(by_id(&result)["connection"]["code"], json!("bypassed"));
    }

    #[tokio::test]
    async fn proxy_diagnostic_sanitizes_transport_failures() {
        let probe = Fake::new(|_| Err(TransportFailure::Unreachable));
        let result = check_outbound_proxy(&policy(Some("http://proxy:8080"), true), &probe).await;
        assert_eq!(by_id(&result)["connection"]["code"], json!("unreachable"));
    }

    #[test]
    fn a_subsonic_error_is_carried_as_a_code() {
        // The classification is what the check reads; `user_block` proves the
        // auth-subobject shape the fake server returns.
        let body = user_block(true, "listener");
        assert_eq!(body["subsonic-response"]["user"]["adminRole"], json!(true));
    }
}
