//! Deemix alternative source (`EXT-17`, `RES-09`).
//!
//! Ports `downtify/sources/deemix.py`: the optional Deemix server bridge behind
//! the "upgrade to a real catalog recording" path — settings normalization and
//! validation, the short-lived cookie session (credentials never leave it), the
//! exact (never fuzzy) recording match, the queue-driven download and the
//! read-only health check.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use reqwest::Method;
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::error::{Result, SourceError};
use crate::http::HttpClient;
use crate::matching::text_or_empty;

/// Per-request timeout for the Deemix API (`httpx.Client(timeout=15)`).
const REQUEST_TIMEOUT_SECS: u64 = 15;
/// The Deezer catalog adapter endpoint (`_get_json`), with its own timeout.
const DEEZER_API_TRACK_URL: &str = "https://api.deezer.com/track/";
const DEEZER_TIMEOUT_SECS: u64 = 10;
/// Extensions the shared folder treats as audio (`_AUDIO`).
const AUDIO_EXTENSIONS: [&str; 5] = [".mp3", ".flac", ".m4a", ".opus", ".ogg"];
/// The only settings keys `normalize_settings` keeps.
const SETTING_KEYS: [&str; 6] = [
    "enabled",
    "base_url",
    "remote_dir",
    "source_dir",
    "bitrate",
    "download_timeout_seconds",
];
const MIN_DOWNLOAD_TIMEOUT_SECS: i64 = 30;
const MAX_DOWNLOAD_TIMEOUT_SECS: i64 = 3600;
const DEFAULT_DOWNLOAD_TIMEOUT_SECS: i64 = 600;

/// `deezer-<id>`, the identity a catalog song id carries (`re.fullmatch`).
static DEEZER_IDENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^deezer-(\d+)$").expect("valid regex"));
/// A Deezer track URL, optionally with a locale segment (`re.search`).
static DEEZER_TRACK_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https://(?:www\.)?deezer\.com/(?:[a-z]{2}/)?track/(\d+)(?:$|[?/#])")
        .expect("valid regex")
});

/// `quote`-style encoding for a query key or value (spaces become `%20`).
const QUERY_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn encode_query(text: &str) -> String {
    utf8_percent_encode(text, QUERY_SET).to_string()
}

/// The documented defaults, as a fresh object (`DEFAULT_SETTINGS`).
pub fn default_settings() -> Value {
    json!({
        "enabled": false,
        "base_url": "",
        "remote_dir": "/downloads",
        "source_dir": "/deemix",
        "bitrate": "3",
        "download_timeout_seconds": 600,
    })
}

/// Normalize only known settings. Never accept a stored ARL.
pub fn normalize_settings(raw: &Value) -> Value {
    let mut cfg = default_settings();
    if let (Some(source), Some(target)) = (raw.as_object(), cfg.as_object_mut()) {
        for key in SETTING_KEYS {
            if let Some(value) = source.get(key) {
                target.insert(key.to_string(), value.clone());
            }
        }
    }
    let Some(cfg) = cfg.as_object_mut() else {
        return default_settings();
    };

    let enabled = cfg.get("enabled").is_some_and(truthy);
    cfg.insert("enabled".to_string(), Value::Bool(enabled));

    for key in ["base_url", "remote_dir", "source_dir"] {
        let value = trim_setting_path(&text_or_empty(cfg.get(key)));
        cfg.insert(key.to_string(), Value::String(value));
    }

    let mut bitrate = python_str(cfg.get("bitrate").unwrap_or(&Value::Null));
    if !matches!(bitrate.as_str(), "1" | "3" | "9") {
        bitrate = "3".to_string();
    }
    cfg.insert("bitrate".to_string(), Value::String(bitrate));

    let timeout = int_value(cfg.get("download_timeout_seconds"))
        .map(|value| value.clamp(MIN_DOWNLOAD_TIMEOUT_SECS, MAX_DOWNLOAD_TIMEOUT_SECS))
        .unwrap_or(DEFAULT_DOWNLOAD_TIMEOUT_SECS);
    cfg.insert("download_timeout_seconds".to_string(), json!(timeout));

    Value::Object(std::mem::take(cfg))
}

/// Reject embedded credentials and ambiguous path mappings.
pub fn validate_settings(cfg: &Value) -> Result<()> {
    let base_url = cfg.get("base_url").and_then(Value::as_str).unwrap_or("");
    if !is_plain_http_endpoint(base_url) {
        return Err(SourceError::Message("connection_bad_url".to_string()));
    }
    for key in ["remote_dir", "source_dir"] {
        let path = cfg.get(key).and_then(Value::as_str).unwrap_or("");
        if !Path::new(path).is_absolute() {
            return Err(SourceError::Message("folder_missing".to_string()));
        }
    }
    Ok(())
}

/// Whether *base_url* is a plain `http`/`https` endpoint with a host and no
/// credentials, query string or fragment (`urlsplit` in the original).
fn is_plain_http_endpoint(base_url: &str) -> bool {
    if base_url.contains('?') || base_url.contains('#') {
        return false;
    }
    let Some((scheme, rest)) = base_url.split_once(':') else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    let Some(after) = rest.strip_prefix("//") else {
        return false;
    };
    let authority = after.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, host)) => (Some(userinfo), host),
        None => (None, authority),
    };
    let (username, password) = match userinfo {
        Some(info) => info
            .split_once(':')
            .map_or((info, ""), |(user, pass)| (user, pass)),
        None => ("", ""),
    };
    if !username.is_empty() || !password.is_empty() {
        return false;
    }
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        match rest.split_once(']') {
            Some((host, _)) => host,
            None => return false,
        }
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '%'))
}

/// One short-lived cookie session; no global queue mutation.
pub struct DeemixClient {
    http: HttpClient,
    cfg: Value,
    base_url: String,
}

impl DeemixClient {
    /// Validate *cfg* and open a session against its base URL.
    pub fn new(cfg: &Value) -> Result<Self> {
        validate_settings(cfg)?;
        let base_url = cfg
            .get("base_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok(Self {
            http: HttpClient::new(),
            cfg: cfg.clone(),
            base_url,
        })
    }

    /// Perform one `api/<route>` request, mapping any transport or body error
    /// to the stable `connection_unreachable` reason (`request`).
    async fn request(
        &self,
        method: Method,
        route: &str,
        query: Option<&[(&str, String)]>,
        body: Option<&Value>,
    ) -> Result<Value> {
        let mut url = format!("{}/api/{route}", self.base_url);
        if let Some(params) = query {
            let encoded: Vec<String> = params
                .iter()
                .map(|(key, value)| format!("{}={}", encode_query(key), encode_query(value)))
                .collect();
            url.push('?');
            url.push_str(&encoded.join("&"));
        }
        let mut builder = self
            .http
            .raw()
            .request(method, &url)
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS));
        if let Some(body) = body {
            builder = builder.json(body);
        }
        let response = builder
            .send()
            .await
            .map_err(|_| deemix_error("connection_unreachable"))?;
        let response = response
            .error_for_status()
            .map_err(|_| deemix_error("connection_unreachable"))?;
        response
            .json::<Value>()
            .await
            .map_err(|_| deemix_error("connection_unreachable"))
    }

    /// Probe the server, log in with the out-of-band ARL when needed and check
    /// the bitrate is streamable (`connect`).
    pub async fn connect(&self) -> Result<Value> {
        let mut info = self.request(Method::GET, "connect", None, None).await?;
        let looks_like_deemix = info
            .as_object()
            .is_some_and(|map| map.contains_key("autologin"));
        if !looks_like_deemix {
            return Err(deemix_error("connection_not_deemix"));
        }
        if info.get("autologin").is_some_and(truthy) {
            let filename = std::env::var("DOWNTIFY_DEEMIX_ARL_FILE").unwrap_or_default();
            let arl = if filename.is_empty() {
                String::new()
            } else {
                match std::fs::read_to_string(&filename) {
                    Ok(text) => text.trim().to_string(),
                    Err(_) => return Err(deemix_error("auth_bad_credentials")),
                }
            };
            if arl.is_empty() {
                return Err(deemix_error("auth_bad_credentials"));
            }
            // Only read the private credential when opening a session. Never
            // expose it through settings, queue data or error messages.
            let body = json!({ "arl": arl });
            self.request(Method::POST, "loginArl", None, Some(&body))
                .await?;
            info = self.request(Method::GET, "connect", None, None).await?;
        }
        if info.get("autologin").is_some_and(truthy) {
            return Err(deemix_error("auth_bad_credentials"));
        }
        let needed = match self.cfg.get("bitrate").and_then(Value::as_str) {
            Some("3") => Some("can_stream_hq"),
            Some("9") => Some("can_stream_lossless"),
            _ => None,
        };
        if let Some(needed) = needed {
            let granted = info
                .get("currentUser")
                .and_then(Value::as_object)
                .and_then(|user| user.get(needed))
                .is_some_and(truthy);
            if !granted {
                return Err(deemix_error("quality_unavailable"));
            }
        }
        Ok(info)
    }

    /// Confine a queue path to the explicitly mapped shared folder
    /// (`local_file`).
    pub fn local_file(&self, remote: &str) -> Option<PathBuf> {
        let remote_dir = self
            .cfg
            .get("remote_dir")
            .and_then(Value::as_str)
            .unwrap_or("");
        let source_dir = self
            .cfg
            .get("source_dir")
            .and_then(Value::as_str)
            .unwrap_or("");
        let rel = Path::new(remote).strip_prefix(Path::new(remote_dir)).ok()?;
        let root = std::fs::canonicalize(source_dir).ok()?;
        let path = std::fs::canonicalize(root.join(rel)).ok()?;
        if !path.starts_with(&root) || !path.is_file() {
            return None;
        }
        let suffix = path
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy().to_ascii_lowercase()))
            .unwrap_or_default();
        AUDIO_EXTENSIONS.contains(&suffix.as_str()).then_some(path)
    }
}

/// A stable, credential-free reason a Deemix step cannot proceed (the Python
/// `DeemixError`), rendered as the message the caller surfaces.
fn deemix_error(code: &'static str) -> SourceError {
    SourceError::Message(code.to_string())
}

/// `str(value or '')` then `.strip().rstrip('/')`.
fn trim_setting_path(text: &str) -> String {
    text.trim().trim_end_matches('/').to_string()
}

/// Whether *value* is truthy the way Python's `bool(...)` reads it.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str(value)`.
fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

/// Python `str(value)` where a missing value is `None`.
fn str_of(value: Option<&Value>) -> String {
    value.map_or_else(|| "None".to_string(), python_str)
}

/// Python `float(value)`, `0.0` for anything that is not a number.
fn to_f64(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        _ => 0.0,
    }
}

/// Python `int(value)`; `None` where Python would raise `TypeError`/`ValueError`.
fn int_value(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `_key`: casefolded, accent-folded, all non-word characters dropped.
fn key(value: Option<&Value>) -> String {
    key_str(&text_or_empty(value))
}

/// The text form of [`key`].
fn key_str(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for character in text.chars() {
        if is_combining_mark(character) {
            continue;
        }
        match fold_latin(character) {
            Some(replacement) => folded.push_str(replacement),
            None => folded.push(character),
        }
    }
    folded
        .to_lowercase()
        .chars()
        .filter(|character| character.is_alphanumeric() || *character == '_')
        .collect()
}

/// Whether *c* is a combining mark (Unicode `Mn`) the accent fold drops.
fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

/// Fold a precomposed Latin letter to its unaccented base, for the NFKD +
/// strip-combining-marks step.
fn fold_latin(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{00C0}'..='\u{00C5}'
        | '\u{00E0}'..='\u{00E5}'
        | '\u{0100}'..='\u{0105}'
        | '\u{00AA}' => "a",
        '\u{00C7}' | '\u{00E7}' | '\u{0106}'..='\u{010D}' => "c",
        '\u{00C8}'..='\u{00CB}' | '\u{00E8}'..='\u{00EB}' | '\u{0112}'..='\u{011B}' => "e",
        '\u{00CC}'..='\u{00CF}' | '\u{00EC}'..='\u{00EF}' | '\u{0128}'..='\u{0130}' => "i",
        '\u{010E}'..='\u{010F}' => "d",
        '\u{011C}'..='\u{0123}' => "g",
        '\u{0124}'..='\u{0125}' => "h",
        '\u{0132}'..='\u{0133}' => "ij",
        '\u{0134}'..='\u{0135}' => "j",
        '\u{0136}'..='\u{0137}' => "k",
        '\u{0139}'..='\u{0140}' => "l",
        '\u{00D1}' | '\u{00F1}' | '\u{0143}'..='\u{0149}' => "n",
        '\u{00D2}'..='\u{00D6}'
        | '\u{00F2}'..='\u{00F6}'
        | '\u{014C}'..='\u{0151}'
        | '\u{00BA}' => "o",
        '\u{0154}'..='\u{0159}' => "r",
        '\u{015A}'..='\u{0161}' | '\u{017F}' => "s",
        '\u{00DF}' => "ss",
        '\u{0162}'..='\u{0165}' => "t",
        '\u{00D9}'..='\u{00DC}' | '\u{00F9}'..='\u{00FC}' | '\u{0168}'..='\u{0173}' => "u",
        '\u{0174}'..='\u{0175}' => "w",
        '\u{00DD}' | '\u{00FD}' | '\u{00FF}' | '\u{0176}'..='\u{0178}' => "y",
        '\u{0179}'..='\u{017E}' => "z",
        _ => return None,
    })
}

/// `_artists`: the first credited artist's name as a plain string.
fn artists(song: &Value) -> String {
    // `song.get('artists') or []`: a falsy value (empty string, empty list,
    // zero) falls through to the single `artist` field.
    match song.get("artists").filter(|value| truthy(value)) {
        Some(Value::String(text)) => text.split(',').next().unwrap_or("").to_string(),
        Some(Value::Array(items)) => match items.first() {
            Some(Value::Object(map)) => map.get("name").map(python_str).unwrap_or_default(),
            Some(other) => python_str(other),
            None => text_or_empty(song.get("artist")),
        },
        _ => text_or_empty(song.get("artist")),
    }
}

/// `(row[outer] or {}).get(inner)`.
fn nested<'a>(row: &'a Value, outer: &str, inner: &str) -> Option<&'a Value> {
    row.get(outer)
        .and_then(Value::as_object)
        .and_then(|map| map.get(inner))
}

/// Exact recording metadata only; never a fuzzy title-only match
/// (`candidate_matches`).
pub fn candidate_matches(song: &Value, row: &Value) -> bool {
    let name = key(song.get("name"));
    let credited = key_str(&artists(song));
    if name.is_empty() || credited.is_empty() {
        return false;
    }
    if name != key(row.get("title")) || credited != key(nested(row, "artist", "name")) {
        return false;
    }
    if song.get("album_name").is_some_and(truthy)
        && key(song.get("album_name")) != key(nested(row, "album", "title"))
    {
        return false;
    }
    if let Some(Value::Bool(explicit)) = song.get("explicit") {
        let row_explicit = row.get("explicit_lyrics").is_some_and(truthy);
        if *explicit != row_explicit {
            return false;
        }
    }
    // For catalog downloads duration is the requested recording's length.
    let Some(duration) = song.get("duration").filter(|value| truthy(value)) else {
        return true;
    };
    (to_f64(Some(duration)) - to_f64(row.get("duration"))).abs() <= 3.0
}

/// `deezer-<id>` ident or Deezer track URL → the numeric track id.
fn catalog_id(ident: &str, url: &str) -> Option<String> {
    if let Some(captures) = DEEZER_IDENT_RE.captures(ident) {
        return captures.get(1).map(|group| group.as_str().to_string());
    }
    DEEZER_TRACK_URL_RE
        .captures(url)
        .and_then(|captures| captures.get(1).map(|group| group.as_str().to_string()))
}

/// The Deezer catalog track for a song, or `None` when nothing matches
/// unambiguously (`_catalog_track`).
async fn catalog_track(client: &DeemixClient, song: &Value) -> Result<Option<Value>> {
    let ident = text_or_empty(song.get("song_id"));
    let url = text_or_empty(song.get("url"));
    if let Some(track_id) = catalog_id(&ident, &url) {
        // Existing catalog adapter avoids putting a Deemix session cookie on a
        // request to a different origin.
        let row = deezer_track_json(&track_id).await?;
        let has_id = row
            .as_object()
            .is_some_and(|map| map.get("id").is_some_and(truthy));
        return Ok(if has_id { Some(row) } else { None });
    }
    // `f'{_artists(song)} {song.get("name", "")}'`: the default only applies
    // when the key is absent, so a present `null` renders as `None`.
    let name = song.get("name").map_or_else(String::new, python_str);
    let term = format!("{} {}", artists(song), name);
    let query = [
        ("term", term),
        ("type", "track".to_string()),
        ("start", "0".to_string()),
        ("nb", "25".to_string()),
    ];
    let result = client
        .request(Method::GET, "search", Some(&query), None)
        .await?;
    let rows = result
        .as_object()
        .and_then(|map| map.get("data"))
        .map(collect_rows)
        .unwrap_or_default();
    let matches: Vec<&Value> = rows
        .iter()
        .filter(|row| row.is_object() && candidate_matches(song, row))
        .collect();
    let ids: HashSet<String> = matches
        .iter()
        .filter_map(|row| row.get("id").filter(|value| truthy(value)).map(python_str))
        .collect();
    if ids.len() == 1 {
        Ok(matches.first().map(|row| (*row).clone()))
    } else {
        Ok(None)
    }
}

/// `result['data']`, unwrapping a nested `{'data': [...]}` shape.
fn collect_rows(data: &Value) -> Vec<Value> {
    match data {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The catalog adapter: GET a Deezer URL as JSON (`downtify.metadata.deezer._get_json`).
async fn deezer_track_json(track_id: &str) -> Result<Value> {
    let url = format!("{DEEZER_API_TRACK_URL}{track_id}");
    let client = HttpClient::new();
    let response = client
        .raw()
        .get(&url)
        .timeout(Duration::from_secs(DEEZER_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|source| SourceError::http(&url, source))?;
    let response = response
        .error_for_status()
        .map_err(|source| SourceError::http(&url, source))?;
    response
        .json::<Value>()
        .await
        .map_err(|source| SourceError::http(&url, source))
}

/// The first value of an easy-tag list (`(tags.get(name) or [''])[0]`).
fn first_tag(tags: &Value, name: &str) -> String {
    match tags.get(name) {
        Some(Value::Array(items)) => items.first().map(python_str).unwrap_or_default(),
        _ => String::new(),
    }
}

/// A queue completion alone does not prove a readable full recording
/// (`verified_audio`).
///
/// The tag/duration/bitrate tail needs an audio tag reader — `mutagen` in the
/// original. This crate has no such dependency yet, so only the file-level
/// checks run here and a completion cannot be verified until the tagging step
/// (`RG-STEP-*`) lands. The decision itself is ported, and separately testable,
/// in [`verified_audio_decision`].
pub fn verified_audio(path: &Path, row: &Value, bitrate: &str) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return false;
    }
    // The remaining `verified_audio_decision` steps need decoded tags and
    // length, which the deferred tag reader would supply.
    let _ = (row, bitrate);
    debug!(path = %path.display(), "audio tag probe deferred; verified_audio reports false");
    false
}

/// The tag/duration/bitrate decision `verified_audio` applies once a probe is
/// available.
///
/// *tags* is the easy-tag map (`{'title': [...], 'artist': [...], 'album':
/// [...]}`), *length* the decoded track length in seconds, *mime* its container
/// mime types and *file_bitrate* the reported bitrate in bit/s.
pub fn verified_audio_decision(
    row: &Value,
    bitrate: &str,
    tags: Option<&Value>,
    length: f64,
    mime: &[String],
    file_bitrate: u64,
) -> bool {
    let tags = tags.unwrap_or(&Value::Null);
    if key_str(&first_tag(tags, "title")) != key(row.get("title"))
        || key_str(&first_tag(tags, "artist")) != key(nested(row, "artist", "name"))
    {
        return false;
    }
    let album = key(nested(row, "album", "title"));
    if !album.is_empty() && key_str(&first_tag(tags, "album")) != album {
        return false;
    }
    let expected = to_f64(row.get("duration"));
    if expected <= 0.0 || (length - expected).abs() > 3.0 {
        return false;
    }
    let lossless = mime.iter().any(|kind| kind == "audio/flac");
    if bitrate == "9" {
        return lossless;
    }
    if lossless {
        return true;
    }
    let minimum: u64 = if bitrate == "3" { 300_000 } else { 115_000 };
    file_bitrate >= minimum
}

/// `_completed_file`: the first queue file that verifies as the recording.
fn completed_file(
    client: &DeemixClient,
    job: &Value,
    row: &Value,
    bitrate: &str,
) -> Result<PathBuf> {
    if let Some(files) = job.get("files").and_then(Value::as_array) {
        for entry in files {
            let remote = text_or_empty(entry.get("path"));
            let mut path = client.local_file(&remote);
            let filename = text_or_empty(entry.get("filename"));
            if path.is_none() && !remote.is_empty() && !filename.is_empty() {
                let joined = Path::new(&remote).join(&filename);
                path = client.local_file(&joined.to_string_lossy());
            }
            if let Some(path) = path
                && verified_audio(&path, row, bitrate)
            {
                return Ok(path);
            }
        }
    }
    Err(deemix_error("download_file_unverified"))
}

/// Reports `(progress_percent, stage, source)` while a download runs.
pub type ProgressCallback<'a> = &'a (dyn Fn(f64, &str, &str) + Send + Sync);
/// Returns `true` when the caller wants the download abandoned.
pub type CancellationCheck<'a> = &'a (dyn Fn() -> bool + Send + Sync);

/// Download one matched recording; keep all Deemix files in place
/// (`download_from_deemix`).
pub async fn download_from_deemix(
    song: &Value,
    cfg: &Value,
    progress: Option<ProgressCallback<'_>>,
    cancel: Option<CancellationCheck<'_>>,
) -> Result<Option<PathBuf>> {
    if cancel.is_some_and(|check| check()) {
        return Ok(None);
    }
    let client = match DeemixClient::new(cfg) {
        Ok(client) => client,
        Err(SourceError::Message(code)) => {
            warn!("Deemix source unavailable: {}", code);
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    match run_download(&client, song, cfg, progress, cancel).await {
        Ok(target) => Ok(target),
        Err(SourceError::Message(code)) => {
            warn!("Deemix source unavailable: {}", code);
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// The queue-driving body of [`download_from_deemix`]; every failure is the
/// stable `DeemixError` reason, which the caller turns into `None`.
async fn run_download(
    client: &DeemixClient,
    song: &Value,
    cfg: &Value,
    progress: Option<ProgressCallback<'_>>,
    cancel: Option<CancellationCheck<'_>>,
) -> Result<Option<PathBuf>> {
    client.connect().await?;
    let row = catalog_track(client, song).await?;
    if cancel.is_some_and(|check| check()) {
        return Ok(None);
    }
    let Some(row) = row else {
        return Ok(None);
    };
    let ident = str_of(row.get("id"));
    let bitrate = python_str(cfg.get("bitrate").unwrap_or(&Value::Null));
    let mut uuid = format!("track_{ident}_{bitrate}");
    let body = json!({
        "url": format!("https://www.deezer.com/track/{ident}"),
        "bitrate": bitrate,
    });
    let result = client
        .request(Method::POST, "addToQueue", None, Some(&body))
        .await?;
    let selected = result
        .get("data")
        .and_then(Value::as_object)
        .and_then(|data| data.get("obj"));
    let selected = match selected {
        Some(Value::Array(items)) => {
            if items.len() == 1 {
                Some(&items[0])
            } else {
                None
            }
        }
        other => other,
    };
    if let Some(Value::Object(_)) = selected
        && let Some(found) = selected
            .and_then(|object| object.get("uuid"))
            .filter(|value| truthy(value))
    {
        uuid = python_str(found);
    }
    let timeout = to_f64(cfg.get("download_timeout_seconds")).max(0.0);
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(timeout);
    loop {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        if cancel.is_some_and(|check| check()) {
            return Ok(None);
        }
        let queue = client.request(Method::GET, "getQueue", None, None).await?;
        let job = queue
            .get("queue")
            .and_then(Value::as_object)
            .and_then(|queue| queue.get(uuid.as_str()));
        if let Some(job) = job {
            if str_of(job.get("id")) != ident {
                return Err(deemix_error("download_identity_mismatch"));
            }
            let status = job.get("status").and_then(Value::as_str).unwrap_or("");
            if matches!(status, "completed" | "withErrors") {
                return Ok(Some(completed_file(client, job, &row, &bitrate)?));
            }
            if matches!(status, "failed" | "cancelled") {
                return Err(deemix_error("download_failed"));
            }
            if let Some(progress) = progress {
                let value = to_f64(job.get("progress")).min(99.0);
                progress(value, "Downloading", "deemix");
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Err(deemix_error("download_timeout"))
}

/// Test a session and read-only shared folder, without queue changes
/// (`check_deemix`).
pub async fn check_deemix(cfg: &Value) -> Result<Value> {
    let client = match DeemixClient::new(cfg) {
        Ok(client) => client,
        Err(SourceError::Message(code)) => return Ok(check_failure(&code)),
        Err(error) => return Err(error),
    };
    match run_health_check(&client, cfg).await {
        Ok(report) => Ok(report),
        Err(SourceError::Message(code)) => Ok(check_failure(&code)),
        Err(error) => Err(error),
    }
}

/// The successful health-check body.
async fn run_health_check(client: &DeemixClient, cfg: &Value) -> Result<Value> {
    client.connect().await?;
    let source_dir = cfg.get("source_dir").and_then(Value::as_str).unwrap_or("");
    if !Path::new(source_dir).is_dir() {
        return Err(deemix_error("folder_missing"));
    }
    Ok(json!({
        "ok": true,
        "server": "Deemix",
        "checks": [
            {"id": "connection", "status": "ok", "code": "ok", "detail": ""},
            {"id": "folder", "status": "ok", "code": "ok", "detail": source_dir},
        ],
    }))
}

/// A failed health check: `str(exc).partition('_')` names the check and code.
fn check_failure(message: &str) -> Value {
    let (ident, code) = message.split_once('_').unwrap_or((message, ""));
    json!({
        "ok": false,
        "server": "",
        "checks": [
            {"id": ident, "status": "fail", "code": code, "detail": ""},
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_are_the_documented_defaults() {
        let defaults = default_settings();
        assert_eq!(defaults["enabled"], json!(false));
        assert_eq!(defaults["base_url"], json!(""));
        assert_eq!(defaults["remote_dir"], json!("/downloads"));
        assert_eq!(defaults["source_dir"], json!("/deemix"));
        assert_eq!(defaults["bitrate"], json!("3"));
        assert_eq!(defaults["download_timeout_seconds"], json!(600));
    }

    #[test]
    fn normalize_keeps_only_known_keys() {
        let normalized = normalize_settings(&json!({"bitrate": "9", "secret": "arl"}));
        assert_eq!(normalized["bitrate"], json!("9"));
        assert!(normalized.get("secret").is_none());
    }

    #[test]
    fn normalize_coerces_and_clamps() {
        let normalized = normalize_settings(&json!({
            "enabled": 1,
            "base_url": "  http://deemix.local:6595/  ",
            "bitrate": 42,
            "download_timeout_seconds": 5,
        }));
        assert_eq!(normalized["enabled"], json!(true));
        assert_eq!(normalized["base_url"], json!("http://deemix.local:6595"));
        assert_eq!(normalized["bitrate"], json!("3"));
        assert_eq!(normalized["download_timeout_seconds"], json!(30));

        let high = normalize_settings(&json!({"download_timeout_seconds": 99999}));
        assert_eq!(high["download_timeout_seconds"], json!(3600));

        let broken = normalize_settings(&json!({"download_timeout_seconds": "soon"}));
        assert_eq!(broken["download_timeout_seconds"], json!(600));
    }

    #[test]
    fn normalize_defaults_on_non_object_input() {
        assert_eq!(normalize_settings(&json!(null)), default_settings());
        assert_eq!(normalize_settings(&json!("nonsense")), default_settings());
    }

    fn valid_cfg() -> Value {
        normalize_settings(&json!({
            "base_url": "http://deemix.local:6595",
            "remote_dir": "/downloads",
            "source_dir": "/deemix",
        }))
    }

    #[test]
    fn validate_accepts_a_plain_endpoint() {
        assert!(validate_settings(&valid_cfg()).is_ok());
    }

    #[test]
    fn validate_rejects_credentials_scheme_query_and_fragment() {
        for base_url in [
            "http://user:pass@deemix.local",
            "http://token@deemix.local",
            "ftp://deemix.local",
            "http://deemix.local?x=1",
            "http://deemix.local#frag",
            "deemix.local:6595",
            "",
        ] {
            let cfg = normalize_settings(&json!({
                "base_url": base_url,
                "remote_dir": "/downloads",
                "source_dir": "/deemix",
            }));
            assert!(
                matches!(validate_settings(&cfg), Err(SourceError::Message(code)) if code == "connection_bad_url"),
                "expected connection_bad_url for {base_url:?}"
            );
        }
    }

    #[test]
    fn validate_rejects_relative_folders() {
        let cfg = normalize_settings(&json!({
            "base_url": "http://deemix.local",
            "remote_dir": "downloads",
            "source_dir": "/deemix",
        }));
        assert!(
            matches!(validate_settings(&cfg), Err(SourceError::Message(code)) if code == "folder_missing")
        );
    }

    #[test]
    fn key_folds_case_accents_and_punctuation() {
        assert_eq!(key_str("Björk"), "bjork");
        assert_eq!(key_str("AC/DC"), "acdc");
        assert_eq!(key_str("M.I.A."), "mia");
        assert_eq!(key_str("The Göte!"), "thegote");
        assert_eq!(key(Some(&json!("Sigur Rós"))), "sigurros");
        assert_eq!(key(Some(&json!(null))), "");
        assert_eq!(key(None), "");
    }

    #[test]
    fn artists_takes_the_first_credit() {
        assert_eq!(artists(&json!({"artists": ["A", "B"]})), "A");
        assert_eq!(
            artists(&json!({"artists": [{"name": "First"}, {"name": "Second"}]})),
            "First"
        );
        assert_eq!(artists(&json!({"artists": "A, B"})), "A");
        assert_eq!(artists(&json!({"artist": "Solo"})), "Solo");
        assert_eq!(artists(&json!({})), "");
    }

    #[test]
    fn candidate_matches_requires_the_exact_recording() {
        let song = json!({
            "name": "Sunrise",
            "artists": [{"name": "Artist"}],
            "duration": 200,
        });
        let row = json!({
            "title": "Sunrise",
            "artist": {"name": "Artist"},
            "duration": 201,
        });
        assert!(candidate_matches(&song, &row));

        // No duration on the source still matches.
        assert!(candidate_matches(
            &json!({"name": "Sunrise", "artists": ["Artist"]}),
            &row
        ));
    }

    #[test]
    fn candidate_matches_rejects_mismatches() {
        let song = json!({"name": "Sunrise", "artists": [{"name": "Artist"}]});
        // Empty source name or artists.
        assert!(!candidate_matches(
            &json!({"name": "", "artists": ["Artist"]}),
            &json!({"title": "", "artist": {"name": "Artist"}})
        ));
        assert!(!candidate_matches(
            &json!({"name": "Sunrise", "artists": []}),
            &json!({"title": "Sunrise", "artist": {"name": "Artist"}})
        ));
        // Title, artist, album, explicit and duration mismatches.
        assert!(!candidate_matches(
            &song,
            &json!({"title": "Sunset", "artist": {"name": "Artist"}})
        ));
        assert!(!candidate_matches(
            &song,
            &json!({"title": "Sunrise", "artist": {"name": "Other"}})
        ));
        assert!(!candidate_matches(
            &json!({"name": "Sunrise", "artists": ["Artist"], "album_name": "Day"}),
            &json!({"title": "Sunrise", "artist": {"name": "Artist"}, "album": {"title": "Night"}})
        ));
        assert!(!candidate_matches(
            &json!({"name": "Sunrise", "artists": ["Artist"], "explicit": true}),
            &json!({"title": "Sunrise", "artist": {"name": "Artist"}})
        ));
        assert!(!candidate_matches(
            &json!({"name": "Sunrise", "artists": ["Artist"], "duration": 200}),
            &json!({"title": "Sunrise", "artist": {"name": "Artist"}, "duration": 205})
        ));
    }

    #[test]
    fn catalog_id_reads_the_ident_or_the_url() {
        assert_eq!(catalog_id("deezer-123", ""), Some("123".to_string()));
        assert_eq!(
            catalog_id("", "https://www.deezer.com/track/456"),
            Some("456".to_string())
        );
        assert_eq!(
            catalog_id("", "https://deezer.com/en/track/789?utm=1"),
            Some("789".to_string())
        );
        assert_eq!(catalog_id("spotify-1", "https://example.com"), None);
        assert_eq!(catalog_id("deezer-12a", ""), None);
    }

    #[test]
    fn verified_audio_decision_applies_the_tag_rules() {
        let row = json!({
            "title": "Sunrise",
            "artist": {"name": "Artist"},
            "duration": 200,
        });
        let tags = json!({"title": ["Sunrise"], "artist": ["Artist"]});
        let mpeg = vec!["audio/mpeg".to_string()];
        let flac = vec!["audio/flac".to_string()];

        assert!(verified_audio_decision(
            &row,
            "3",
            Some(&tags),
            200.0,
            &mpeg,
            320_000
        ));
        // Lossless-only bitrate needs a FLAC container.
        assert!(!verified_audio_decision(
            &row,
            "9",
            Some(&tags),
            200.0,
            &mpeg,
            320_000
        ));
        assert!(verified_audio_decision(
            &row,
            "9",
            Some(&tags),
            200.0,
            &flac,
            900_000
        ));
        // Below the HQ floor.
        assert!(!verified_audio_decision(
            &row,
            "3",
            Some(&tags),
            200.0,
            &mpeg,
            200_000
        ));
        // Duration and title must match.
        assert!(!verified_audio_decision(
            &row,
            "3",
            Some(&tags),
            210.0,
            &mpeg,
            320_000
        ));
        assert!(!verified_audio_decision(
            &row,
            "3",
            Some(&json!({"title": ["Sunset"], "artist": ["Artist"]})),
            200.0,
            &mpeg,
            320_000
        ));
    }

    #[test]
    fn check_failure_splits_the_reason() {
        let report = check_failure("connection_bad_url");
        assert_eq!(report["ok"], json!(false));
        assert_eq!(report["checks"][0]["id"], json!("connection"));
        assert_eq!(report["checks"][0]["code"], json!("bad_url"));
    }

    #[test]
    fn audio_extensions_cover_the_common_containers() {
        for extension in [".mp3", ".flac", ".m4a", ".opus", ".ogg"] {
            assert!(AUDIO_EXTENSIONS.contains(&extension));
        }
        assert!(!AUDIO_EXTENSIONS.contains(&".wav"));
    }
}
