//! AcoustID: knowing a song by its sound (optional, off by default).
//!
//! Ports `downtify/metadata/acoustid.py`. A Chromaprint *fingerprint* sums up
//! how a file sounds; AcoustID (<https://acoustid.org>) is the free, open
//! database that maps such fingerprints to MusicBrainz recordings. Downtify
//! uses it to confirm what a file is when its tags and ISRC can't say for sure,
//! and to find the ISRC of an older file whose tags Deezer can't place (the
//! library upgrade's `acoustid` category).
//!
//! Rules, the same as for ISRCs:
//!
//! * **Opt-in.** Nothing here runs until an admin turns on `acoustid_enabled`
//!   and enters their own free AcoustID application key. The key lives in
//!   `<data>/.acoustid_key` ([`KeyStore`]), never in `settings.json`, which
//!   `GET /api/settings` hands out; the API only ever shows its last four
//!   characters ([`mask`]).
//! * **Confident or nothing** ([`identify`]): a result counts only with a score
//!   of at least [`MIN_SCORE`], and a recording only when its artist and title
//!   are the file's own (as [`crate::songs`] compares them) and its length is
//!   within [`downtify_tagging::isrc::LENGTH_SECONDS`]. An ISRC is written only
//!   when the agreeing recordings name exactly one between them. A file AcoustID
//!   places as another song, or not at all, is left exactly as it is.
//! * **No MusicBrainz IDs are written into files.** Navidrome builds its track
//!   and album IDs from them, so writing them would give songs it already knows
//!   new IDs. Only the ISRC tag is ever added.
//! * **Polite.** AcoustID allows three requests a second (a shared request
//!   clock, process-wide); a busy answer is retried after a pause. ISRCs come
//!   from MusicBrainz through [`downtify_sources::musicbrainz`], which keeps
//!   its own one-a-second pace and retries its `503`.
//!
//! The fingerprint comes from `fpcalc` (Chromaprint's tool) when it is
//! installed, else from FFmpeg's `chromaprint` muxer when the FFmpeg build has
//! it (the Docker image's does). [`fingerprinter`] says which, or `""` when
//! neither is there; then the feature says so and does nothing.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{LazyLock, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use downtify_sources::http::HttpClient;
use downtify_sources::musicbrainz;
use downtify_tagging::isrc;

use crate::metadata::read_audio_metadata;
use crate::songs::song_identity;

/// The one AcoustID request address.
pub const LOOKUP_URL: &str = "https://api.acoustid.org/v2/lookup";

/// The lowest AcoustID score trusted. Scores run 0-1; the same recording from
/// another source scores 0.9 and above, a near miss well below.
pub const MIN_SCORE: f64 = 0.9;

/// Seconds of audio fingerprinted (fpcalc's own default).
pub const FINGERPRINT_SECONDS: i64 = 120;

/// Seconds between two AcoustID requests (it allows three a second).
const INTERVAL: f64 = 0.34;
/// Tries of a request AcoustID answers with "busy".
const RETRIES: usize = 3;
const TIMEOUT_SECONDS: u64 = 20;
/// Seconds a fingerprinting run may take.
const FINGERPRINT_TIMEOUT_SECONDS: u64 = 120;
/// Recordings asked about on MusicBrainz per file, at most.
const MAX_RECORDINGS: usize = 3;

/// AcoustID's error codes for a fingerprint it can't read and for a wrong
/// application key.
const INVALID_FINGERPRINT: i64 = 3;
const INVALID_KEY: i64 = 4;

// ── Errors ──────────────────────────────────────────────────────────────

/// AcoustID couldn't answer (unreachable, busy, refused), refused the key, or
/// no tool can make a fingerprint.
#[derive(Debug, thiserror::Error)]
pub enum AcoustIdError {
    /// AcoustID couldn't answer or refused the request. `code` is AcoustID's
    /// own error code, `0` when it sent none.
    #[error("{message}")]
    Failed {
        /// The human-readable detail.
        message: String,
        /// AcoustID's own error code (`0` when it sent none).
        code: i64,
    },

    /// AcoustID refused the application key.
    #[error("{0}")]
    InvalidKey(String),

    /// Neither `fpcalc` nor an FFmpeg with Chromaprint is installed.
    #[error("{0}")]
    NoFingerprinter(String),
}

impl AcoustIdError {
    /// A [`AcoustIdError::Failed`] with a message and no AcoustID code.
    fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
            code: 0,
        }
    }
}

/// Everything the module returns.
pub type Result<T> = std::result::Result<T, AcoustIdError>;

// ── The key ─────────────────────────────────────────────────────────────

/// The AcoustID application key, kept in a file of its own.
#[derive(Debug, Clone)]
pub struct KeyStore {
    path: PathBuf,
}

impl KeyStore {
    /// A store over *path* (the data directory's `.acoustid_key`).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        KeyStore { path: path.into() }
    }

    /// The saved key, `""` without one.
    pub fn get(&self) -> String {
        std::fs::read_to_string(&self.path)
            .map(|text| text.trim().to_string())
            .unwrap_or_default()
    }

    /// Save *key* (an empty one removes the file).
    pub fn set(&self, key: &str) -> std::io::Result<()> {
        let key = clean_key(key);
        if key.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            };
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(".acoustid_key");
        let tmp = self.path.with_file_name(format!("{name}.tmp"));
        std::fs::write(&tmp, &key)?;
        set_private_mode(&tmp);
        std::fs::rename(&tmp, &self.path)
    }

    /// The key's last four characters behind dots, `""` without one.
    pub fn hint(&self) -> String {
        mask(&self.get())
    }
}

/// Give *path* the `0o600` mode (best effort; a no-op off Unix).
fn set_private_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// *value* as a key: trimmed, and only when it looks like one (letters,
/// digits, `-` and `_`, 4-64 characters); `""` otherwise.
pub fn clean_key(value: &str) -> String {
    let key = value.trim();
    let length = key.chars().count();
    if !(4..=64).contains(&length) {
        return String::new();
    }
    if !key
        .chars()
        .all(|ch| ch.is_ascii() && (ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
    {
        return String::new();
    }
    key.to_string()
}

/// The key's last four characters behind dots, `""` without one.
pub fn mask(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    let tail: String = {
        let mut chars: Vec<char> = key.chars().collect();
        chars
            .split_off(chars.len().saturating_sub(4))
            .into_iter()
            .collect()
    };
    format!("••••{tail}")
}

// ── Fingerprints ────────────────────────────────────────────────────────

/// Every request names Downtify (AcoustID's rules ask an identifying agent).
fn user_agent() -> String {
    format!("Downtify/{}", downtify_core::config::app::VERSION)
}

/// How fingerprints are made and how the tools are looked up — behind a trait
/// so the suite never needs `fpcalc` or a real FFmpeg.
pub trait Fingerprinter: Send + Sync {
    /// `fpcalc`'s path (`DOWNTIFY_FPCALC` first, then `PATH`), `""` without one.
    fn fpcalc(&self) -> String;

    /// `ffmpeg`'s path (`""` without one).
    fn ffmpeg(&self) -> String;

    /// Whether that FFmpeg build has the Chromaprint muxer.
    fn has_chromaprint(&self, ffmpeg: &str) -> bool;

    /// Run *program* with *args*, answering `(exit code 0?, stdout)`; `Err` when
    /// it couldn't be started at all.
    fn run(&self, program: &str, args: &[String]) -> std::result::Result<(bool, String), String>;
}

/// The `ffmpeg -muxers` answers already seen, keyed by the ffmpeg path.
static FFMPEG_CHECKED: LazyLock<StdMutex<HashMap<String, bool>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

/// The real tools: `DOWNTIFY_FPCALC`, `PATH`, `ffmpeg -muxers`.
pub struct System;

impl System {
    /// The real tools.
    pub fn new() -> Self {
        System
    }
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}

impl Fingerprinter for System {
    fn fpcalc(&self) -> String {
        let from_env = std::env::var("DOWNTIFY_FPCALC").unwrap_or_default();
        let trimmed = from_env.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        which("fpcalc").unwrap_or_default()
    }

    fn ffmpeg(&self) -> String {
        which("ffmpeg").unwrap_or_default()
    }

    fn has_chromaprint(&self, ffmpeg: &str) -> bool {
        if let Some(found) = FFMPEG_CHECKED.lock().unwrap().get(ffmpeg) {
            return *found;
        }
        let (ok, stdout) = self
            .run(ffmpeg, &["-hide_banner".into(), "-muxers".into()])
            .unwrap_or((false, String::new()));
        let found = ok
            && stdout
                .lines()
                .filter(|line| !line.trim().is_empty())
                .any(|line| line.split_whitespace().nth(1) == Some("chromaprint"));
        FFMPEG_CHECKED
            .lock()
            .unwrap()
            .insert(ffmpeg.to_string(), found);
        found
    }

    fn run(&self, program: &str, args: &[String]) -> std::result::Result<(bool, String), String> {
        let mut child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|err| err.to_string())?;
        // A stuck `fpcalc`/`ffmpeg` must not hang the caller (`_FINGERPRINT_TIMEOUT`).
        let deadline = std::time::Instant::now() + Duration::from_secs(FINGERPRINT_TIMEOUT_SECONDS);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(err) => return Err(err.to_string()),
            }
        }
        let output = child.wait_with_output().map_err(|err| err.to_string())?;
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).to_string(),
        ))
    }
}

/// Find `name` on `PATH` (`shutil.which`).
fn which(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// `fpcalc`, `ffmpeg` or `""`: what makes fingerprints here.
pub fn fingerprinter() -> String {
    fingerprinter_with(&System::new())
}

/// [`fingerprinter`] over injected *tools*.
pub fn fingerprinter_with(tools: &dyn Fingerprinter) -> String {
    if !tools.fpcalc().is_empty() {
        return "fpcalc".to_string();
    }
    let ffmpeg = tools.ffmpeg();
    if !ffmpeg.is_empty() && tools.has_chromaprint(&ffmpeg) {
        return "ffmpeg".to_string();
    }
    String::new()
}

/// `(duration in seconds, fingerprint)` of the audio at *path*.
///
/// Raises [`AcoustIdError::NoFingerprinter`] without a tool to make one and
/// [`AcoustIdError::Failed`] when the file can't be read.
pub fn fingerprint(path: &Path) -> Result<(i64, String)> {
    fingerprint_with(&System::new(), path)
}

/// [`fingerprint`] over injected *tools*.
pub fn fingerprint_with(tools: &dyn Fingerprinter, path: &Path) -> Result<(i64, String)> {
    let tool = fingerprinter_with(tools);
    if tool.is_empty() {
        return Err(AcoustIdError::NoFingerprinter(
            "Fingerprinting needs fpcalc (Chromaprint) or an FFmpeg built with Chromaprint"
                .to_string(),
        ));
    }
    let unreadable = || AcoustIdError::failed("Could not fingerprint the file");
    let path_text = path.to_string_lossy().into_owned();
    let (ok, duration, print_) = if tool == "fpcalc" {
        let args = vec![
            "-json".to_string(),
            "-length".to_string(),
            FINGERPRINT_SECONDS.to_string(),
            path_text,
        ];
        let (ok, stdout) = tools
            .run(&tools.fpcalc(), &args)
            .map_err(|_error| unreadable())?;
        let data: Value = serde_json::from_str(if stdout.trim().is_empty() {
            "{}"
        } else {
            &stdout
        })
        .unwrap_or(Value::Null);
        let duration = number(data.get("duration"));
        let print_ = text(data.get("fingerprint")).trim().to_string();
        (ok, duration, print_)
    } else {
        let args = vec![
            "-v".to_string(),
            "error".to_string(),
            "-nostdin".to_string(),
            "-i".to_string(),
            path_text,
            "-t".to_string(),
            FINGERPRINT_SECONDS.to_string(),
            "-f".to_string(),
            "chromaprint".to_string(),
            "-fp_format".to_string(),
            "base64".to_string(),
            "-".to_string(),
        ];
        let (ok, stdout) = tools
            .run(&tools.ffmpeg(), &args)
            .map_err(|_error| unreadable())?;
        (
            ok,
            read_audio_metadata(path).duration,
            stdout.trim().to_string(),
        )
    };
    if !ok || print_.is_empty() || duration <= 0.0 {
        return Err(unreadable());
    }
    Ok((duration.round() as i64, print_))
}

// ── AcoustID ────────────────────────────────────────────────────────────

/// One AcoustID POST's outcome: the status code and the body (null when it
/// wasn't JSON).
pub type LookupFuture<'a> = Pin<Box<dyn Future<Output = Result<(u16, Value)>> + Send + 'a>>;

/// The AcoustID web service, behind a trait so it can be exercised offline.
pub trait Transport: Send + Sync {
    /// POST *data* (a form body) to *url*, answering the status code and the
    /// JSON body.
    fn post(&self, url: &str, data: Vec<(String, String)>) -> LookupFuture<'_>;
}

/// The live AcoustID web service.
#[derive(Clone)]
pub struct HttpLookup {
    client: HttpClient,
}

impl HttpLookup {
    /// A client with the default outbound policy.
    pub fn new() -> Self {
        HttpLookup {
            client: HttpClient::new(),
        }
    }

    /// A client over an existing transport (tests, a shared policy).
    pub fn with_client(client: HttpClient) -> Self {
        HttpLookup { client }
    }
}

impl Default for HttpLookup {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for HttpLookup {
    fn post(&self, url: &str, data: Vec<(String, String)>) -> LookupFuture<'_> {
        let url = url.to_string();
        Box::pin(async move {
            let response = self
                .client
                .raw()
                .post(&url)
                .header("User-Agent", user_agent())
                .header("Content-Type", "application/x-www-form-urlencoded")
                .timeout(Duration::from_secs(TIMEOUT_SECONDS))
                .body(encode_form(&data))
                .send()
                .await
                .map_err(|source| {
                    AcoustIdError::failed(format!("Could not reach AcoustID: {source}"))
                })?;
            let status = response.status().as_u16();
            let body = response.json::<Value>().await.unwrap_or(Value::Null);
            Ok((status, body))
        })
    }
}

/// `application/x-www-form-urlencoded` for *data* (unreserved kept, space `+`).
fn encode_form(data: &[(String, String)]) -> String {
    data.iter()
        .map(|(key, value)| format!("{}={}", encode_component(key), encode_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// One URL component's percent-encoding.
fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The shared AcoustID request clock (three a second, process-wide).
static LAST_REQUEST: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

/// How long to wait before the next request, given how long ago the previous
/// one was sent.
fn pace_wait(age: Option<Duration>) -> Duration {
    match age {
        Some(age) => {
            let wait = INTERVAL - age.as_secs_f64();
            if wait > 0.0 {
                Duration::from_secs_f64(wait)
            } else {
                Duration::ZERO
            }
        }
        None => Duration::ZERO,
    }
}

/// How long to sleep after AcoustID asked to slow down, on *attempt* (the first
/// is 0).
fn slow_down_wait(attempt: usize) -> Duration {
    Duration::from_secs_f64(2.0 * (attempt as f64 + 1.0))
}

/// Wait until AcoustID's three-a-second rule allows another call.
async fn wait_for_turn() {
    let mut last = LAST_REQUEST.lock().await;
    let wait = pace_wait(last.map(|instant| instant.elapsed()));
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    *last = Some(Instant::now());
}

/// An AcoustID request as JSON, at most three a second process-wide.
async fn require_turn(web: &dyn Transport, data: Vec<(String, String)>) -> Result<Value> {
    for attempt in 0..RETRIES {
        wait_for_turn().await;
        let (status, body) = match web.post(LOOKUP_URL, data.clone()).await {
            Ok(pair) => pair,
            Err(error) => {
                if attempt + 1 < RETRIES {
                    tokio::time::sleep(slow_down_wait(attempt)).await;
                    continue;
                }
                return Err(error);
            }
        };
        let body = if body.is_object() { body } else { json!({}) };
        let error = body
            .get("error")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        if error.get("code").and_then(Value::as_i64) == Some(INVALID_KEY) {
            return Err(AcoustIdError::InvalidKey(
                "AcoustID refused the API key".to_string(),
            ));
        }
        let message = text(error.get("message"));
        let busy = matches!(status, 429 | 500 | 502 | 503 | 504)
            || message.to_lowercase().contains("rate");
        if busy {
            tracing::debug!("AcoustID asked to slow down");
            tokio::time::sleep(slow_down_wait(attempt)).await;
            continue;
        }
        let status_ok = body.get("status").and_then(Value::as_str) == Some("ok");
        if status >= 400 || !status_ok {
            let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
            let message = if message.is_empty() {
                format!("AcoustID refused the request ({status})")
            } else {
                message
            };
            return Err(AcoustIdError::Failed { message, code });
        }
        return Ok(body);
    }
    Err(AcoustIdError::failed("AcoustID is busy; try again later"))
}

/// AcoustID's results for one fingerprint, best first.
pub async fn lookup(
    web: &dyn Transport,
    key: &str,
    duration: i64,
    print_: &str,
) -> Result<Vec<Value>> {
    let body = require_turn(
        web,
        vec![
            ("client".to_string(), key.to_string()),
            ("format".to_string(), "json".to_string()),
            ("duration".to_string(), duration.to_string()),
            ("fingerprint".to_string(), print_.to_string()),
            ("meta".to_string(), "recordings".to_string()),
        ],
    )
    .await?;
    let mut rows: Vec<Value> = body
        .get("results")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter(|row| row.is_object()).cloned().collect())
        .unwrap_or_default();
    rows.sort_by(|a, b| {
        score_of(b)
            .partial_cmp(&score_of(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(rows)
}

/// Ask AcoustID whether *key* works (a lookup of a tiny made-up fingerprint:
/// past the key check, AcoustID may call the fingerprint itself unreadable,
/// which still means the key is fine). Raises [`AcoustIdError::InvalidKey`] or
/// [`AcoustIdError::Failed`].
pub async fn check_key(web: &dyn Transport, key: &str) -> Result<()> {
    match lookup(web, key, 30, "AQAAAA").await {
        Ok(_) => Ok(()),
        Err(AcoustIdError::InvalidKey(message)) => Err(AcoustIdError::InvalidKey(message)),
        Err(AcoustIdError::Failed { code, .. }) if code == INVALID_FINGERPRINT => Ok(()),
        Err(other) => Err(other),
    }
}

// ── Is it the song its tags say? ────────────────────────────────────────

/// What AcoustID made of one file (see [`judge`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    /// The verdict (see [`Verdict`]).
    pub verdict: Verdict,
    /// The agreeing (or nearest) result's score.
    pub score: f64,
    /// The recording's artists, joined.
    pub artist: String,
    /// The recording's title.
    pub title: String,
    /// MusicBrainz recordings that agree with the tags (looked up for ISRCs,
    /// never written into a file).
    pub recordings: Vec<String>,
    /// The one ISRC those recordings share, else `""`.
    pub isrc: String,
}

impl Default for Identity {
    fn default() -> Self {
        Identity {
            verdict: Verdict::Unknown,
            score: 0.0,
            artist: String::new(),
            title: String::new(),
            recordings: Vec::new(),
            isrc: String::new(),
        }
    }
}

/// What AcoustID made of a file's sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Verdict {
    /// No confident match.
    #[default]
    Unknown,
    /// The tags' own song, confidently.
    Confirmed,
    /// Another song, confidently.
    Different,
}

impl Verdict {
    /// The verdict as the Python spelling (`'confirmed'`, `'different'`,
    /// `'unknown'`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::Confirmed => "confirmed",
            Verdict::Different => "different",
            Verdict::Unknown => "unknown",
        }
    }
}

/// The tags of the file being identified (the Python `song` dict).
#[derive(Debug, Clone, Default)]
pub struct FileTags {
    /// The credited artists (as the tags list them, in order).
    pub artists: Vec<String>,
    /// The single artist field, used when `artists` is empty.
    pub artist: String,
    /// The title.
    pub name: String,
    /// The length in seconds (0 when unknown).
    pub duration: f64,
}

/// Every artist credited on *recording* (AcoustID's own list).
fn artists_of(recording: &Value) -> Vec<String> {
    recording
        .get("artists")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|artist| artist.is_object())
                .map(|artist| text(artist.get("name")))
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether *recording* is the song *tags* name.
fn agrees(recording: &Value, tags: &FileTags) -> bool {
    let credited = if tags.artists.is_empty() {
        vec![tags.artist.clone()]
    } else {
        tags.artists.clone()
    };
    let wanted = song_identity(&credited, &tags.name);
    if wanted.is_empty() {
        return false;
    }
    let title = text(recording.get("title"));
    if !artists_of(recording)
        .iter()
        .any(|name| song_identity(std::slice::from_ref(name), &title) == wanted)
    {
        return false;
    }
    let length = tags.duration.max(0.0);
    let other = number(recording.get("duration"));
    // A recording without a length in MusicBrainz still agrees: the fingerprint
    // and the names already do.
    !(length > 0.0 && other > 0.0) || (length - other).abs() <= isrc::LENGTH_SECONDS
}

/// The verdict on AcoustID's *results* for a file tagged as *tags*.
pub fn judge(results: &[Value], tags: &FileTags) -> Identity {
    let sure: Vec<&Value> = results
        .iter()
        .filter(|row| score_of(row) >= MIN_SCORE)
        .collect();
    if sure.is_empty() {
        return Identity::default();
    }
    let mut agreeing: Vec<String> = Vec::new();
    let mut first_agreeing: Option<(f64, &Value)> = None;
    let mut first_other: Option<(f64, &Value)> = None;
    for row in &sure {
        let score = score_of(row);
        for rec in row
            .get("recordings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            if !rec.is_object() || text(rec.get("title")).is_empty() {
                continue;
            }
            if !agrees(rec, tags) {
                if first_other.is_none() {
                    first_other = Some((score, rec));
                }
                continue;
            }
            if first_agreeing.is_none() {
                first_agreeing = Some((score, rec));
            }
            let rec_id = rec.get("id").and_then(Value::as_str).unwrap_or("");
            if !rec_id.is_empty() && !agreeing.iter().any(|known| known == rec_id) {
                agreeing.push(rec_id.to_string());
            }
        }
    }
    let Some((score, rec)) = first_agreeing.or(first_other) else {
        // Fingerprints AcoustID knows, linked to no recording yet.
        return Identity {
            score: score_of(sure[0]),
            ..Identity::default()
        };
    };
    let names = artists_of(rec);
    Identity {
        verdict: if agreeing.is_empty() {
            Verdict::Different
        } else {
            Verdict::Confirmed
        },
        score,
        artist: names.join(", "),
        title: text(rec.get("title")),
        recordings: agreeing,
        isrc: String::new(),
    }
}

// ── identify ────────────────────────────────────────────────────────────

/// The ISRCs MusicBrainz lists for recording *recording_id*, normalized.
async fn recording_isrcs(
    mb_web: &dyn musicbrainz::Transport,
    recording_id: &str,
) -> HashSet<String> {
    musicbrainz::recording_isrcs(mb_web, recording_id)
        .await
        .into_iter()
        .map(|code| isrc::normalize(&code))
        .filter(|code| !code.is_empty())
        .collect()
}

/// Fingerprint *path*, ask AcoustID, and judge the answer against *tags* (the
/// file's tags). A confirmed file also gets its ISRC, when the agreeing
/// recordings name exactly one.
///
/// Raises [`AcoustIdError`] (and its kinds) when it can't ask.
pub async fn identify(
    lookup_web: &dyn Transport,
    mb_web: &dyn musicbrainz::Transport,
    path: &Path,
    tags: &FileTags,
    key: &str,
) -> Result<Identity> {
    identify_with(&System::new(), lookup_web, mb_web, path, tags, key).await
}

/// [`identify`] over injected fingerprinting *tools*.
pub async fn identify_with(
    tools: &dyn Fingerprinter,
    lookup_web: &dyn Transport,
    mb_web: &dyn musicbrainz::Transport,
    path: &Path,
    tags: &FileTags,
    key: &str,
) -> Result<Identity> {
    if key.is_empty() {
        return Err(AcoustIdError::InvalidKey(
            "No AcoustID API key is set".to_string(),
        ));
    }
    let (duration, print_) = fingerprint_with(tools, path)?;
    let mut found = judge(&lookup(lookup_web, key, duration, &print_).await?, tags);
    if found.verdict != Verdict::Confirmed {
        return Ok(found);
    }
    let mut codes: HashSet<String> = HashSet::new();
    for recording_id in found.recordings.iter().take(MAX_RECORDINGS) {
        codes.extend(recording_isrcs(mb_web, recording_id).await);
        if codes.len() > 1 {
            break;
        }
    }
    found.isrc = if codes.len() == 1 {
        codes.into_iter().next().unwrap_or_default()
    } else {
        String::new()
    };
    Ok(found)
}

// ── Status ──────────────────────────────────────────────────────────────

/// What the settings page shows about the feature.
pub fn status(enabled: bool, store: &KeyStore) -> Value {
    status_with(enabled, store, &System::new())
}

/// [`status`] over injected fingerprinting *tools*.
pub fn status_with(enabled: bool, store: &KeyStore, tools: &dyn Fingerprinter) -> Value {
    let key = store.get();
    let tool = fingerprinter_with(tools);
    json!({
        "enabled": enabled,
        "key_set": !key.is_empty(),
        "key_hint": mask(&key),
        "fingerprinter": tool,
        "ready": enabled && !key.is_empty() && !tool.is_empty(),
    })
}

// ── Small readers ───────────────────────────────────────────────────────

/// `str(value or '')`: the text of a JSON value, `""` for anything falsy.
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(true)) => "True".to_string(),
        _ => String::new(),
    }
}

/// `float(value or 0)`: a JSON number (or numeric string) as a float, else 0.
fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// One result row's score (`float(r.get('score') or 0)`).
fn score_of(row: &Value) -> f64 {
    number(row.get("score"))
}

#[cfg(test)]
mod tests {
    //! Ports `tests/test_acoustid.py`'s store, judge, lookup and key cases.
    //! Every AcoustID and MusicBrainz answer is a recorded-shape fake: no test
    //! reaches the network or needs `fpcalc`. The library-upgrade cases stay
    //! with the upgrade runner (`DEV-23`).

    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    use downtify_sources::musicbrainz::{AttemptFuture, HeadFuture};

    use super::*;

    const KEY: &str = "TestKey123";
    const CODE: &str = "INT101500123";

    /// `SONG`, the file the fixtures fingerprint.
    fn song() -> FileTags {
        FileTags {
            artists: vec!["Artist".to_string()],
            artist: String::new(),
            name: "Track".to_string(),
            duration: 200.0,
        }
    }

    /// `_result(score, *recordings)`.
    fn result(score: f64, recordings: Vec<Value>) -> Value {
        json!({ "id": "acoustid-1", "score": score, "recordings": recordings })
    }

    /// `_recording(...)`.
    fn recording(rec_id: &str, title: &str, artist: &str, duration: Option<f64>) -> Value {
        let mut row = json!({
            "id": rec_id,
            "title": title,
            "artists": [{ "id": "artist-1", "name": artist }],
        });
        if let Some(duration) = duration {
            row["duration"] = json!(duration);
        }
        row
    }

    /// A `200 {"status": "ok", "results": [result]}` AcoustID answer.
    fn ok(result: Value) -> Answer {
        Answer::Resp(200, json!({ "status": "ok", "results": [result] }))
    }

    // ── Fake AcoustID ───────────────────────────────────────────────────

    /// A scripted AcoustID answer: a response, or a transport failure.
    enum Answer {
        Resp(u16, Value),
        Fail(String),
    }

    /// An AcoustID web service answering from a script, recording what was
    /// sent (`_answers`).
    #[derive(Default)]
    struct FakeLookup {
        queue: StdMutex<Vec<Answer>>,
        sent: StdMutex<Vec<Vec<(String, String)>>>,
    }

    impl FakeLookup {
        fn script(&self, answers: Vec<Answer>) {
            *self.queue.lock().unwrap() = answers;
        }

        fn sent(&self) -> Vec<Vec<(String, String)>> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl Transport for FakeLookup {
        fn post(&self, _url: &str, data: Vec<(String, String)>) -> LookupFuture<'_> {
            self.sent.lock().unwrap().push(data);
            let mut queue = self.queue.lock().unwrap();
            let answer = if queue.is_empty() {
                Answer::Fail("no scripted answer".to_string())
            } else {
                queue.remove(0)
            };
            drop(queue);
            Box::pin(async move {
                match answer {
                    Answer::Resp(status, body) => Ok((status, body)),
                    Answer::Fail(message) => Err(AcoustIdError::failed(message)),
                }
            })
        }
    }

    // ── Fake fingerprinting tools ───────────────────────────────────────

    /// Scripted fingerprinting tools (`_fingerprint`).
    #[derive(Default)]
    struct FakeTools {
        fpcalc: String,
        ffmpeg: String,
        chromaprint: bool,
        stdout: String,
        ok: bool,
    }

    impl FakeTools {
        /// `fpcalc` present and answering a fixed fingerprint.
        fn fpcalc(stdout: &str) -> Self {
            FakeTools {
                fpcalc: "fpcalc".to_string(),
                stdout: stdout.to_string(),
                ok: true,
                ..Default::default()
            }
        }
    }

    impl Fingerprinter for FakeTools {
        fn fpcalc(&self) -> String {
            self.fpcalc.clone()
        }

        fn ffmpeg(&self) -> String {
            self.ffmpeg.clone()
        }

        fn has_chromaprint(&self, _ffmpeg: &str) -> bool {
            self.chromaprint
        }

        fn run(
            &self,
            _program: &str,
            _args: &[String],
        ) -> std::result::Result<(bool, String), String> {
            Ok((self.ok, self.stdout.clone()))
        }
    }

    // ── Fake MusicBrainz ────────────────────────────────────────────────

    /// A MusicBrainz web service answering each recording's ISRCs (`_isrcs`).
    #[derive(Default)]
    struct FakeMb {
        by_recording: StdMutex<HashMap<String, Vec<String>>>,
        asked: StdMutex<Vec<String>>,
    }

    impl FakeMb {
        fn with(self, rec_id: &str, isrcs: Vec<&str>) -> Self {
            self.by_recording.lock().unwrap().insert(
                rec_id.to_string(),
                isrcs.into_iter().map(str::to_string).collect(),
            );
            self
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl musicbrainz::Transport for FakeMb {
        fn get(&self, path: &str, params: Vec<(String, String)>) -> AttemptFuture<'_> {
            let rec_id = path.rsplit('/').next().unwrap_or("").to_string();
            self.asked.lock().unwrap().push(rec_id.clone());
            let found = self.by_recording.lock().unwrap().get(&rec_id).cloned();
            let asks_isrcs = params
                .iter()
                .any(|(key, value)| key == "inc" && value == "isrcs");
            Box::pin(async move {
                if !asks_isrcs {
                    return Ok((400, Value::Null));
                }
                let codes = found.unwrap_or_default();
                Ok((200, json!({ "id": rec_id, "isrcs": codes })))
            })
        }

        fn head(&self, _url: &str) -> HeadFuture<'_> {
            Box::pin(async { Ok(String::new()) })
        }
    }

    // ── The key ─────────────────────────────────────────────────────────

    #[test]
    fn keys_are_checked_masked_and_kept_in_their_own_file() {
        assert_eq!(clean_key("  abcDEF-12_3 "), "abcDEF-12_3");
        assert!(clean_key("has space").is_empty());
        assert!(clean_key(&"x".repeat(65)).is_empty());
        assert!(clean_key("ab").is_empty());

        let dir = std::env::temp_dir().join(format!(
            "downtify-acoustid-key-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".acoustid_key");
        let store = KeyStore::new(&path);
        assert!(store.get().is_empty());
        assert!(store.hint().is_empty());
        store.set(KEY).unwrap();
        assert_eq!(store.get(), KEY);
        assert_eq!(store.hint(), "••••y123");
        store.set("").unwrap();
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Judging AcoustID's answer ───────────────────────────────────────

    #[test]
    fn a_sure_match_with_the_tags_own_song_is_confirmed() {
        let found = judge(
            &[result(
                0.97,
                vec![recording("mbid-1", "Track", "Artist", Some(200.0))],
            )],
            &song(),
        );
        assert_eq!(found.verdict.as_str(), "confirmed");
        assert_eq!(found.recordings, vec!["mbid-1".to_string()]);
        assert_eq!(found.artist, "Artist");
        assert_eq!(found.title, "Track");
    }

    #[test]
    fn names_compare_like_the_library_and_any_credited_artist() {
        let mut rec = recording("mbid-1", "Track (feat. Guest)", "Guest", Some(200.0));
        rec["artists"] = json!([
            { "id": "artist-1", "name": "Guest" },
            { "id": "artist-1", "name": "ARTIST" },
        ]);
        let found = judge(&[result(0.93, vec![rec])], &song());
        assert_eq!(found.verdict.as_str(), "confirmed");
    }

    #[test]
    fn a_low_score_is_never_trusted() {
        let found = judge(
            &[result(
                0.89,
                vec![recording("mbid-1", "Track", "Artist", Some(200.0))],
            )],
            &song(),
        );
        assert_eq!(found.verdict.as_str(), "unknown");
        assert_eq!(judge(&[], &song()).verdict.as_str(), "unknown");
    }

    #[test]
    fn a_sure_match_with_another_song_is_reported_not_trusted() {
        let other = recording("mbid-1", "Tum Hi Ho", "Arijit Singh", Some(200.0));
        let found = judge(&[result(0.95, vec![other])], &song());
        assert_eq!(found.verdict.as_str(), "different");
        assert!(found.recordings.is_empty());
        assert_eq!(found.artist, "Arijit Singh");
        assert_eq!(found.title, "Tum Hi Ho");
    }

    #[test]
    fn a_length_far_from_the_files_is_not_the_same_recording() {
        let far = recording("mbid-1", "Track", "Artist", Some(230.0));
        assert_eq!(
            judge(&[result(0.95, vec![far])], &song()).verdict.as_str(),
            "different"
        );
        // MusicBrainz without a length: the fingerprint and names decide.
        let bare = recording("mbid-1", "Track", "Artist", None);
        assert_eq!(
            judge(&[result(0.95, vec![bare])], &song()).verdict.as_str(),
            "confirmed"
        );
    }

    #[test]
    fn a_file_without_artist_or_title_is_never_confirmed() {
        let blank = FileTags {
            artists: Vec::new(),
            artist: String::new(),
            name: String::new(),
            duration: 200.0,
        };
        let found = judge(
            &[result(
                0.99,
                vec![recording("mbid-1", "Track", "Artist", Some(200.0))],
            )],
            &blank,
        );
        assert_eq!(found.verdict.as_str(), "different");
    }

    #[test]
    fn fingerprints_without_recordings_are_unknown() {
        let found = judge(&[result(0.99, Vec::new())], &song());
        assert_eq!(found.verdict.as_str(), "unknown");
    }

    // ── identify(): AcoustID, then MusicBrainz for the ISRC ─────────────

    #[tokio::test(start_paused = true)]
    async fn identify_sends_the_fingerprint_and_takes_the_one_isrc() {
        let tools = FakeTools::fpcalc(r#"{"duration":200,"fingerprint":"AQADtF"}"#);
        let web = FakeLookup::default();
        web.script(vec![ok(result(
            0.96,
            vec![recording("mbid-1", "Track", "Artist", Some(200.0))],
        ))]);
        let mb = FakeMb::default().with("mbid-1", vec![CODE]);
        let path = std::path::Path::new("/tmp/x.mp3");

        let found = identify_with(&tools, &web, &mb, path, &song(), KEY)
            .await
            .unwrap();
        assert_eq!(found.isrc, CODE);
        assert_eq!(
            web.sent(),
            vec![vec![
                ("client".to_string(), KEY.to_string()),
                ("format".to_string(), "json".to_string()),
                ("duration".to_string(), "200".to_string()),
                ("fingerprint".to_string(), "AQADtF".to_string()),
                ("meta".to_string(), "recordings".to_string()),
            ]]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn recordings_that_disagree_on_the_isrc_give_none() {
        let tools = FakeTools::fpcalc(r#"{"duration":200,"fingerprint":"AQADtF"}"#);
        let web = FakeLookup::default();
        web.script(vec![ok(result(
            0.96,
            vec![
                recording("a", "Track", "Artist", Some(200.0)),
                recording("b", "Track", "Artist", Some(200.0)),
            ],
        ))]);
        let mb = FakeMb::default()
            .with("a", vec![CODE])
            .with("b", vec!["GBUM71029604"]);
        let path = std::path::Path::new("/tmp/x.mp3");

        let found = identify_with(&tools, &web, &mb, path, &song(), KEY)
            .await
            .unwrap();
        assert_eq!(found.verdict.as_str(), "confirmed");
        assert!(found.isrc.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn another_song_is_never_looked_up_on_musicbrainz() {
        let tools = FakeTools::fpcalc(r#"{"duration":200,"fingerprint":"AQADtF"}"#);
        let web = FakeLookup::default();
        web.script(vec![ok(result(
            0.96,
            vec![recording("mbid-1", "Something else", "Artist", Some(200.0))],
        ))]);
        let mb = FakeMb::default();
        let path = std::path::Path::new("/tmp/x.mp3");

        let found = identify_with(&tools, &web, &mb, path, &song(), KEY)
            .await
            .unwrap();
        assert_eq!(found.verdict.as_str(), "different");
        assert!(mb.asked().is_empty());
    }

    // ── The AcoustID conversation ───────────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_says_so() {
        let web = FakeLookup::default();
        web.script(vec![Answer::Resp(
            400,
            json!({ "status": "error", "error": { "code": 4, "message": "invalid API key" } }),
        )]);
        let error = lookup(&web, "bad-key", 200, "AQAD").await.unwrap_err();
        assert!(matches!(error, AcoustIdError::InvalidKey(_)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_acoustid_is_asked_again_after_a_pause() {
        let web = FakeLookup::default();
        web.script(vec![
            Answer::Resp(503, json!({})),
            Answer::Fail("down".to_string()),
            ok(result(
                0.95,
                vec![recording("mbid-1", "Track", "Artist", Some(200.0))],
            )),
        ]);
        let rows = lookup(&web, KEY, 200, "AQAD").await.unwrap();
        assert_eq!(rows[0].get("score"), Some(&json!(0.95)));
        // Paused after each failure.
        assert_eq!(web.sent().len(), 3);
    }

    #[test]
    fn requests_keep_to_three_a_second() {
        // Too soon: sleeps out the rest of the interval (`[1/3]`).
        assert!(pace_wait(Some(Duration::from_millis(50))) >= Duration::from_millis(200));
        // Long enough ago: no wait at all.
        assert!(pace_wait(Some(Duration::from_secs(5))).is_zero());
        // The very first call never waits (`_LAST` starts empty).
        assert!(pace_wait(None).is_zero());
    }

    #[tokio::test(start_paused = true)]
    async fn giving_up_after_the_retries() {
        let web = FakeLookup::default();
        web.script((0..RETRIES).map(|_| Answer::Resp(503, json!({}))).collect());
        let error = lookup(&web, KEY, 200, "AQAD").await.unwrap_err();
        assert!(error.to_string().to_lowercase().contains("busy"));
    }

    #[tokio::test(start_paused = true)]
    async fn checking_a_key_accepts_an_unreadable_test_fingerprint() {
        let web = FakeLookup::default();
        web.script(vec![
            Answer::Resp(
                400,
                json!({ "status": "error", "error": { "code": 3, "message": "invalid fingerprint" } }),
            ),
            Answer::Resp(
                400,
                json!({ "status": "error", "error": { "code": 4, "message": "invalid API key" } }),
            ),
        ]);
        check_key(&web, KEY).await.unwrap();
        let error = check_key(&web, "bad-key").await.unwrap_err();
        assert!(matches!(error, AcoustIdError::InvalidKey(_)));
    }

    // ── Fingerprinting tools ────────────────────────────────────────────

    #[test]
    fn no_tool_means_no_fingerprint() {
        let tools = FakeTools::default();
        assert!(fingerprinter_with(&tools).is_empty());
        let error = fingerprint_with(&tools, std::path::Path::new("/tmp/x.mp3")).unwrap_err();
        assert!(matches!(error, AcoustIdError::NoFingerprinter(_)));
        let store = KeyStore::new("/tmp/downtify-acoustid-none/.acoustid_key");
        let status = status_with(true, &store, &tools);
        assert_eq!(status.get("ready"), Some(&json!(false)));
        assert_eq!(status.get("fingerprinter"), Some(&json!("")));
    }

    #[test]
    fn ffmpeg_with_chromaprint_is_used_without_fpcalc() {
        let tools = FakeTools {
            fpcalc: String::new(),
            ffmpeg: "/usr/bin/ffmpeg".to_string(),
            chromaprint: true,
            ..Default::default()
        };
        assert_eq!(fingerprinter_with(&tools), "ffmpeg");
        let tools = FakeTools {
            fpcalc: String::new(),
            ffmpeg: "/usr/bin/ffmpeg".to_string(),
            chromaprint: false,
            ..Default::default()
        };
        assert!(fingerprinter_with(&tools).is_empty());
    }
}
