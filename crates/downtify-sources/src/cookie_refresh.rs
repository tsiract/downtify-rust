//! Keep the YouTube `cookies.txt` signed in without the user's help
//! (`API-16`).
//!
//! Ports `downtify/sources/ytdlp/cookie_refresh.py`. Google rotates its session
//! cookies (`__Secure-*PSIDTS`, `SIDCC`) as they are used, so a jar that never
//! learns the new values is eventually refused and yt-dlp reports "The provided
//! YouTube account cookies are no longer valid". Every
//! `DOWNTIFY_COOKIES_REFRESH_MINUTES` (default 15, `0` turns it off) this module
//! asks Google to rotate the session cookies, loads `https://www.youtube.com/`
//! with the jar to learn whether it is still signed in, and merges every cookie
//! that changed back into the stored file.
//!
//! The result is kept as the store's `health` (`GET /api/cookies`) so the
//! settings page can say "signed in, checked 3 min ago" instead of downloads
//! failing silently. yt-dlp's own warnings feed the same state
//! ([`note_message`]).
//!
//! The network is behind [`CookieSession`] so the tests run offline; the
//! notifications are behind [`Notifier`] (the real sink is the app's
//! notification store, ported with `API-35`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value};

use crate::cookies::{
    CookieKey, CookieRecord, CookiesStore, changed_cookies, load_jar, merge_into, register_store,
};

/// Minutes between two keep-alive runs; `0` disables the loop.
pub const ENV_INTERVAL: &str = "DOWNTIFY_COOKIES_REFRESH_MINUTES";
pub const DEFAULT_INTERVAL_MINUTES: i64 = 15;
/// Delay before the first run after start, so boot isn't slowed down.
pub const STARTUP_DELAY_SECONDS: u64 = 30;

const TIMEOUT_SECONDS: u64 = 20;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// Google's own rotation request: a fixed body, the answer is Set-Cookie.
const ROTATE_BODY: &str = r#"[000,"-0000000000000000000"]"#;
/// Cookie names that mean "this jar belongs to a signed-in account".
const ACCOUNT_COOKIES: [&str; 5] = [
    "SID",
    "__Secure-1PSID",
    "__Secure-3PSID",
    "SAPISID",
    "LOGIN_INFO",
];
/// Fragments of yt-dlp messages that mean the session itself is dead.
const SIGNED_OUT_FRAGMENTS: [&str; 2] = [
    "cookies are no longer valid",
    "have likely been rotated in the browser",
];
/// Fragments of yt-dlp messages that mean YouTube wants a signed-in client.
const BOT_CHECK_FRAGMENTS: [&str; 2] = ["confirm you're not a bot", "confirm you’re not a bot"];

/// Where the notification sends the user for new cookies.
const UPLOAD_HINT: &str =
    "Upload a fresh cookies.txt in Settings > Audio sources > YouTube cookies.";

/// Sink for the keep-alive's notifications (the app's notification store).
pub trait Notifier {
    fn emit(&self, event: &str, title: &str, text: &str);
}

/// A notifier that drops everything; used until `API-35` wires the real one.
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn emit(&self, _event: &str, _title: &str, _text: &str) {}
}

/// The HTTP half of one keep-alive pass, behind a seam the tests replace.
pub trait CookieSession {
    /// Add `cookie` to the session's jar.
    fn set_cookie(&mut self, cookie: &CookieRecord);
    /// `POST`s Google's cookie-rotation request at `url`.
    fn rotate(&mut self, url: &str) -> impl Future<Output = Result<(), TransportError>> + Send;
    /// `GET`s `url`, returning the page.
    fn get(
        &mut self,
        url: &str,
    ) -> impl Future<Output = Result<PageResponse, TransportError>> + Send;
    /// Every cookie the session holds now.
    fn cookies(&self) -> Vec<CookieRecord>;
}

/// A page answer: its text and status code.
#[derive(Debug, Clone)]
pub struct PageResponse {
    pub text: String,
    pub status_code: u16,
}

/// A transport failure, carrying the error's kind (`type(exc).__name__`).
#[derive(Debug, Clone)]
pub struct TransportError {
    pub kind: String,
}

impl TransportError {
    pub fn new(kind: impl Into<String>) -> Self {
        TransportError { kind: kind.into() }
    }
}

/// The store [`note_ytdlp_message`] reports into (one per process).
static BOUND: OnceLock<Mutex<Option<CookiesStore>>> = OnceLock::new();

fn bound() -> &'static Mutex<Option<CookiesStore>> {
    BOUND.get_or_init(|| Mutex::new(None))
}

/// Make `store` the one [`note_ytdlp_message`] reports into, and the one
/// YouTube Music lookups read their cookies from (`bind_store`).
pub fn bind_store(store: Option<CookiesStore>) {
    register_store(store.clone());
    if let Ok(mut current) = bound().lock() {
        *current = store;
    }
}

/// `DOWNTIFY_COOKIES_REFRESH_MINUTES`, clamped to 0 or 5..1440
/// (`interval_minutes`).
pub fn interval_minutes() -> i64 {
    interval_minutes_from(&std::env::var(ENV_INTERVAL).unwrap_or_default())
}

/// [`interval_minutes`] against an explicit raw value (`''` = unset), so a test
/// never touches the process environment.
pub fn interval_minutes_from(raw: &str) -> i64 {
    let raw = raw.trim();
    if raw.is_empty() {
        return DEFAULT_INTERVAL_MINUTES;
    }
    let Ok(value) = raw.parse::<i64>() else {
        return DEFAULT_INTERVAL_MINUTES;
    };
    if value <= 0 {
        return 0;
    }
    value.clamp(5, 1440)
}

/// The current time as an ISO-8601 UTC string (`_now`).
fn now() -> Value {
    Value::String(chrono::Utc::now().to_rfc3339())
}

/// Merge `changes` into the store health, logging/notifying when the session is
/// signed out and when it comes back (`_set_health`).
fn set_health(store: &CookiesStore, changes: &Map<String, Value>, notifier: &impl Notifier) {
    let previous = state_of(&store.health());
    let health = store.update_health(changes);
    let state = state_of(&health);
    if state.as_deref() == Some("signed_out") && previous.as_deref() != Some("signed_out") {
        let reason = health
            .get("message")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .unwrap_or("session refused");
        notifier.emit(
            "youtube_cookies",
            "Signed out",
            &format!("{reason}. {UPLOAD_HINT}"),
        );
    } else if state.as_deref() == Some("valid") && previous.as_deref() == Some("signed_out") {
        notifier.emit(
            "youtube_cookies",
            "Signed in again",
            "YouTube accepts the cookies again.",
        );
    }
}

fn state_of(health: &Map<String, Value>) -> Option<String> {
    health
        .get("state")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Record what a yt-dlp warning/error says about the cookies
/// (`note_ytdlp_message`), reporting into the bound store.
pub fn note_ytdlp_message(message: &str, notifier: &impl Notifier) {
    let store = bound().lock().ok().and_then(|guard| guard.clone());
    note_message(store.as_ref(), message, notifier);
}

/// [`note_ytdlp_message`] against an explicit store (the pure half the tests
/// drive).
pub fn note_message(store: Option<&CookiesStore>, message: &str, notifier: &impl Notifier) {
    let Some(store) = store else {
        return;
    };
    if message.is_empty() {
        return;
    }
    let lowered = message.to_lowercase();
    if SIGNED_OUT_FRAGMENTS
        .iter()
        .any(|fragment| lowered.contains(fragment))
    {
        let mut changes = Map::new();
        changes.insert("state".into(), Value::String("signed_out".into()));
        changes.insert("checked_at".into(), now());
        changes.insert(
            "message".into(),
            Value::String("yt-dlp: YouTube no longer accepts these cookies".into()),
        );
        set_health(store, &changes, notifier);
    } else if BOT_CHECK_FRAGMENTS
        .iter()
        .any(|fragment| lowered.contains(fragment))
    {
        let mut changes = Map::new();
        changes.insert("bot_check_at".into(), now());
        store.update_health(&changes);
    }
}

/// Run one keep-alive pass on the active jar and return its health
/// (`refresh_cookies`). Never fails: a network failure becomes `state="error"`.
pub async fn refresh_cookies<S: CookieSession>(
    store: &CookiesStore,
    session: &mut S,
    notifier: &impl Notifier,
) -> Map<String, Value> {
    let Some(path) = active_cookies_file_of(store) else {
        store.reset_health();
        return store.health();
    };
    if !path.is_file() {
        store.reset_health();
        return store.health();
    }

    let before = load_jar(&path);
    if !has_account_cookie(&before, "youtube.com") && !has_account_cookie(&before, "google.com") {
        let mut changes = Map::new();
        changes.insert("state".into(), Value::String("no_account".into()));
        changes.insert("checked_at".into(), now());
        changes.insert(
            "message".into(),
            Value::String("No signed-in Google session in this cookies.txt".into()),
        );
        set_health(store, &changes, notifier);
        return store.health();
    }

    for cookie in before.values() {
        session.set_cookie(cookie);
    }
    if has_account_cookie(&before, "google.com") {
        let _ = session
            .rotate("https://accounts.google.com/RotateCookies")
            .await;
    }
    if has_account_cookie(&before, "youtube.com") {
        let _ = session
            .rotate("https://accounts.youtube.com/RotateCookies")
            .await;
    }

    let page = match session.get("https://www.youtube.com/").await {
        Ok(page) => page,
        Err(error) => {
            let mut changes = Map::new();
            changes.insert("state".into(), Value::String("error".into()));
            changes.insert("checked_at".into(), now());
            changes.insert(
                "message".into(),
                Value::String(format!("YouTube could not be reached: {}", error.kind)),
            );
            set_health(store, &changes, notifier);
            return store.health();
        }
    };

    let after: HashMap<CookieKey, CookieRecord> = session
        .cookies()
        .into_iter()
        .map(|cookie| (cookie.key(), cookie))
        .collect();
    let saved = merge_into(&path, &changed_cookies(&before, &after));

    let mut changes = Map::new();
    let checked_at = now();
    changes.insert("checked_at".into(), checked_at.clone());
    if saved > 0 {
        changes.insert("refreshed_at".into(), checked_at);
    }
    match logged_in_re().captures(&page.text) {
        None => {
            changes.insert("state".into(), Value::String("error".into()));
            changes.insert(
                "message".into(),
                Value::String(format!(
                    "YouTube answered HTTP {} without its usual page",
                    page.status_code
                )),
            );
        }
        Some(captures) if &captures[1] == "true" => {
            changes.insert("state".into(), Value::String("valid".into()));
            changes.insert("message".into(), Value::Null);
        }
        Some(_) => {
            changes.insert("state".into(), Value::String("signed_out".into()));
            changes.insert(
                "message".into(),
                Value::String("YouTube signed this session out".into()),
            );
        }
    }
    set_health(store, &changes, notifier);
    store.health()
}

/// The `active_path` the pass should use: the env var first, then the uploaded
/// file (never touching the process environment twice).
fn active_cookies_file_of(store: &CookiesStore) -> Option<std::path::PathBuf> {
    store.active_path()
}

/// Whether `jar` holds a cookie that means "signed in" for `domain`
/// (`_has_account_cookie`).
fn has_account_cookie(jar: &HashMap<CookieKey, CookieRecord>, domain: &str) -> bool {
    jar.keys().any(|(cookie_domain, _path, name)| {
        ACCOUNT_COOKIES.contains(&name.as_str())
            && cookie_domain.trim_start_matches('.').ends_with(domain)
    })
}

/// `"LOGGED_IN"\s*:\s*(true|false)` in the home page's config (`_LOGGED_IN_RE`).
fn logged_in_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r#""LOGGED_IN"\s*:\s*(true|false)"#).expect("valid regex"))
}

/// The production session: real HTTP through `reqwest`, keeping a cookie jar so
/// the `Set-Cookie` headers Google answers with are fed back (`_new_session`,
/// plus the cookie persistence libcurl/the browser would do).
pub struct LiveSession {
    client: reqwest::Client,
    jar: HashMap<CookieKey, CookieRecord>,
}

impl LiveSession {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(std::time::Duration::from_secs(TIMEOUT_SECONDS))
            .build()
            .unwrap_or_default();
        LiveSession {
            client,
            jar: HashMap::new(),
        }
    }

    /// The `Cookie` request header from the current jar.
    fn cookie_header(&self) -> String {
        let mut pairs: Vec<String> = self
            .jar
            .values()
            .filter(|cookie| !cookie.value.is_empty())
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect();
        pairs.sort();
        pairs.join("; ")
    }

    /// Fold a response's `Set-Cookie` headers into the jar.
    fn absorb(&mut self, response: &reqwest::Response) {
        for raw in response.headers().get_all(reqwest::header::SET_COOKIE) {
            if let Ok(text) = raw.to_str()
                && let Some(cookie) = parse_set_cookie(text)
            {
                self.jar.insert(cookie.key(), cookie);
            }
        }
    }
}

impl Default for LiveSession {
    fn default() -> Self {
        Self::new()
    }
}

impl CookieSession for LiveSession {
    fn set_cookie(&mut self, cookie: &CookieRecord) {
        self.jar.insert(cookie.key(), cookie.clone());
    }

    async fn rotate(&mut self, url: &str) -> Result<(), TransportError> {
        let mut request = self
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept-Language", "en-US,en;q=0.9")
            .body(ROTATE_BODY.to_string());
        let header = self.cookie_header();
        if !header.is_empty() {
            request = request.header("Cookie", header);
        }
        let response = request
            .send()
            .await
            .map_err(|error| TransportError::new(kind_of(&error)))?;
        self.absorb(&response);
        Ok(())
    }

    async fn get(&mut self, url: &str) -> Result<PageResponse, TransportError> {
        let mut request = self
            .client
            .get(url)
            .header("Accept-Language", "en-US,en;q=0.9");
        let header = self.cookie_header();
        if !header.is_empty() {
            request = request.header("Cookie", header);
        }
        let response = request
            .send()
            .await
            .map_err(|error| TransportError::new(kind_of(&error)))?;
        let status = response.status().as_u16();
        self.absorb(&response);
        let text = response.text().await.unwrap_or_default();
        Ok(PageResponse {
            text,
            status_code: status,
        })
    }

    fn cookies(&self) -> Vec<CookieRecord> {
        self.jar.values().cloned().collect()
    }
}

/// A `reqwest` error's kind, so the health message reads like Python's
/// `type(exc).__name__`.
fn kind_of(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "Timeout".to_string()
    } else if error.is_connect() {
        "ConnectionError".to_string()
    } else {
        "RequestException".to_string()
    }
}

/// One `Set-Cookie` header → a record (`name=value; Domain=…; Path=…`).
fn parse_set_cookie(header: &str) -> Option<CookieRecord> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.trim().split_once('=')?;
    let mut domain = String::new();
    let mut path = "/".to_string();
    let mut expires = 0i64;
    let mut secure = "FALSE".to_string();
    let mut http_only = false;
    for attribute in parts {
        let attribute = attribute.trim();
        if let Some((key, attr_value)) = attribute.split_once('=') {
            match key.trim().to_ascii_lowercase().as_str() {
                "domain" => domain = attr_value.trim().to_string(),
                "path" => path = attr_value.trim().to_string(),
                "expires" => expires = parse_cookie_date(attr_value.trim()).unwrap_or(0),
                "max-age" => expires = 0,
                _ => {}
            }
        } else if attribute.eq_ignore_ascii_case("secure") {
            secure = "TRUE".to_string();
        } else if attribute.eq_ignore_ascii_case("httponly") {
            http_only = true;
        }
    }
    if domain.is_empty() {
        return None;
    }
    Some(CookieRecord {
        domain,
        include_subdomains: "TRUE".to_string(),
        path,
        secure,
        expires,
        name: name.trim().to_string(),
        value: value.trim().to_string(),
        http_only,
    })
}

/// A `Set-Cookie` `Expires` date as Unix seconds.
fn parse_cookie_date(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc2822(text)
        .ok()
        .map(|datetime| datetime.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookies::CookiesStore;
    use std::path::PathBuf;
    use std::sync::Mutex;

    const HEADER: &str = "# Netscape HTTP Cookie File\n";
    const EXPIRES: i64 = 1_900_000_000;

    fn line(name: &str, value: &str) -> String {
        format!(".youtube.com\tTRUE\t/\tTRUE\t{EXPIRES}\t{name}\t{value}\n")
    }

    fn write(path: &std::path::Path, lines: &[String]) -> PathBuf {
        std::fs::write(path, format!("{HEADER}{}", lines.concat())).unwrap();
        path.to_path_buf()
    }

    /// A store whose cookies.txt already exists in a unique folder.
    fn store(tag: &str) -> (CookiesStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-cookie-refresh-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (CookiesStore::new(dir.join("cookies.txt")), dir)
    }

    /// Answers like YouTube: rotation sets a new PSIDTS, the home page says
    /// whether the session is signed in (`_FakeSession`).
    struct FakeSession {
        logged_in: &'static str,
        fail: bool,
        jar: HashMap<CookieKey, CookieRecord>,
        posts: Vec<String>,
    }

    impl FakeSession {
        fn new(logged_in: &'static str, fail: bool) -> Self {
            FakeSession {
                logged_in,
                fail,
                jar: HashMap::new(),
                posts: Vec::new(),
            }
        }
    }

    impl CookieSession for FakeSession {
        fn set_cookie(&mut self, cookie: &CookieRecord) {
            self.jar.insert(cookie.key(), cookie.clone());
        }

        fn rotate(&mut self, url: &str) -> impl Future<Output = Result<(), TransportError>> + Send {
            self.posts.push(url.to_string());
            let rotated = CookieRecord {
                domain: ".youtube.com".into(),
                include_subdomains: "TRUE".into(),
                path: "/".into(),
                secure: "TRUE".into(),
                expires: EXPIRES,
                name: "__Secure-1PSIDTS".into(),
                value: "rotated".into(),
                http_only: false,
            };
            self.jar.insert(rotated.key(), rotated);
            std::future::ready(Ok(()))
        }

        fn get(
            &mut self,
            _url: &str,
        ) -> impl Future<Output = Result<PageResponse, TransportError>> + Send {
            if self.fail {
                return std::future::ready(Err(TransportError::new("ConnectionError")));
            }
            let page = format!("ytcfg.set({{\"LOGGED_IN\":{}}})", self.logged_in);
            std::future::ready(Ok(PageResponse {
                text: page,
                status_code: 200,
            }))
        }

        fn cookies(&self) -> Vec<CookieRecord> {
            self.jar.values().cloned().collect()
        }
    }

    /// Records the notifications the keep-alive emits.
    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<(String, String, String)>>,
    }

    impl Recorder {
        fn calls(&self) -> Vec<(String, String, String)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Notifier for Recorder {
        fn emit(&self, event: &str, title: &str, text: &str) {
            self.calls.lock().unwrap().push((
                event.to_string(),
                title.to_string(),
                text.to_string(),
            ));
        }
    }

    fn values(path: &std::path::Path) -> HashMap<String, String> {
        load_jar(path)
            .into_values()
            .map(|cookie| (cookie.name, cookie.value))
            .collect()
    }

    // ── keep-alive pass ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn refresh_saves_rotated_cookies_and_reports_signed_in() {
        let (store, dir) = store("valid");
        write(
            store.path(),
            &[line("SID", "sid"), line("__Secure-1PSIDTS", "old")],
        );
        let mut session = FakeSession::new("true", false);
        let recorder = Recorder::default();
        let health = refresh_cookies(&store, &mut session, &recorder).await;
        assert_eq!(health["state"], Value::String("valid".into()));
        assert_eq!(health["refreshed_at"], health["checked_at"]);
        assert_eq!(
            session.posts,
            vec!["https://accounts.youtube.com/RotateCookies".to_string()]
        );
        assert_eq!(values(store.path())["__Secure-1PSIDTS"], "rotated");
        assert_eq!(
            store.status()["health"]["state"],
            Value::String("valid".into())
        );
        let _ = dir;
    }

    #[tokio::test]
    async fn refresh_reports_a_signed_out_session() {
        let (store, _dir) = store("signed-out");
        write(
            store.path(),
            &[line("SID", "sid"), line("__Secure-1PSIDTS", "old")],
        );
        let mut session = FakeSession::new("false", false);
        let recorder = Recorder::default();
        let health = refresh_cookies(&store, &mut session, &recorder).await;
        assert_eq!(health["state"], Value::String("signed_out".into()));
    }

    #[tokio::test]
    async fn refresh_reports_network_errors_without_raising() {
        let (store, _dir) = store("network-error");
        write(
            store.path(),
            &[line("SID", "sid"), line("__Secure-1PSIDTS", "old")],
        );
        let mut session = FakeSession::new("true", true);
        let recorder = Recorder::default();
        let health = refresh_cookies(&store, &mut session, &recorder).await;
        assert_eq!(health["state"], Value::String("error".into()));
        let message = health["message"].as_str().unwrap();
        assert!(message.contains("ConnectionError"), "{message}");
    }

    #[tokio::test]
    async fn refresh_skips_jars_without_an_account() {
        let (store, _dir) = store("no-account");
        write(store.path(), &[line("VISITOR_INFO1_LIVE", "v")]);
        let mut session = FakeSession::new("true", false);
        let recorder = Recorder::default();
        assert_eq!(
            refresh_cookies(&store, &mut session, &recorder).await["state"],
            Value::String("no_account".into())
        );
        assert!(session.posts.is_empty());
    }

    #[tokio::test]
    async fn refresh_without_cookies_is_unknown() {
        let (store, _dir) = store("absent");
        let mut session = FakeSession::new("true", false);
        let recorder = Recorder::default();
        assert_eq!(
            refresh_cookies(&store, &mut session, &recorder).await["state"],
            Value::String("unknown".into())
        );
    }

    #[test]
    fn ytdlp_warnings_feed_the_health() {
        let (store, _dir) = store("note");
        let recorder = Recorder::default();
        note_message(
            Some(&store),
            "Sign in to confirm you're not a bot. Use --cookies",
            &recorder,
        );
        assert!(store.health()["bot_check_at"].as_str().is_some());
        assert_eq!(store.health()["state"], Value::String("unknown".into()));
        note_message(
            Some(&store),
            "The provided YouTube account cookies are no longer valid. \
             They have likely been rotated in the browser",
            &recorder,
        );
        assert_eq!(store.health()["state"], Value::String("signed_out".into()));
    }

    // ── notification ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn signing_out_is_notified_once() {
        let (store, _dir) = store("notify-out");
        write(
            store.path(),
            &[line("SID", "sid"), line("__Secure-1PSIDTS", "old")],
        );
        let recorder = Recorder::default();
        refresh_cookies(&store, &mut FakeSession::new("false", false), &recorder).await;
        refresh_cookies(&store, &mut FakeSession::new("false", false), &recorder).await;
        let calls = recorder.calls();
        assert_eq!(calls.len(), 1);
        let (event, title, text) = &calls[0];
        assert_eq!(event, "youtube_cookies");
        assert_eq!(title, "Signed out");
        assert!(text.contains("YouTube signed this session out"));
        assert!(text.contains("Upload a fresh cookies.txt"));
    }

    #[tokio::test]
    async fn signed_in_cookies_notify_nothing() {
        let (store, _dir) = store("notify-valid");
        write(
            store.path(),
            &[line("SID", "sid"), line("__Secure-1PSIDTS", "old")],
        );
        let recorder = Recorder::default();
        refresh_cookies(&store, &mut FakeSession::new("true", false), &recorder).await;
        refresh_cookies(&store, &mut FakeSession::new("true", true), &recorder).await;
        assert!(recorder.calls().is_empty());
    }

    #[tokio::test]
    async fn a_session_that_comes_back_is_notified() {
        let (store, _dir) = store("notify-back");
        write(
            store.path(),
            &[line("SID", "sid"), line("__Secure-1PSIDTS", "old")],
        );
        let recorder = Recorder::default();
        refresh_cookies(&store, &mut FakeSession::new("false", false), &recorder).await;
        refresh_cookies(&store, &mut FakeSession::new("true", false), &recorder).await;
        refresh_cookies(&store, &mut FakeSession::new("true", false), &recorder).await;
        let summary: Vec<(String, String)> = recorder
            .calls()
            .into_iter()
            .map(|(event, title, _text)| (event, title))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("youtube_cookies".to_string(), "Signed out".to_string()),
                ("youtube_cookies".to_string(), "Signed in again".to_string()),
            ]
        );
    }

    #[test]
    fn a_dead_session_seen_by_ytdlp_is_notified() {
        let (store, _dir) = store("notify-dead");
        let recorder = Recorder::default();
        for _ in 0..2 {
            note_message(
                Some(&store),
                "The provided YouTube account cookies are no longer valid.",
                &recorder,
            );
        }
        let calls = recorder.calls();
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0]
                .2
                .contains("yt-dlp: YouTube no longer accepts these cookies")
        );
    }

    #[tokio::test]
    async fn a_new_upload_is_not_a_comeback() {
        let (store, _dir) = store("notify-upload");
        write(
            store.path(),
            &[line("SID", "sid"), line("__Secure-1PSIDTS", "old")],
        );
        let recorder = Recorder::default();
        refresh_cookies(&store, &mut FakeSession::new("false", false), &recorder).await;
        store.save(&std::fs::read(store.path()).unwrap()).unwrap();
        refresh_cookies(&store, &mut FakeSession::new("true", false), &recorder).await;
        let titles: Vec<String> = recorder
            .calls()
            .into_iter()
            .map(|(_e, title, _x)| title)
            .collect();
        assert_eq!(titles, vec!["Signed out".to_string()]);
    }

    #[test]
    fn a_new_upload_resets_the_health() {
        let (store, _dir) = store("reset");
        write(store.path(), &[line("SID", "sid")]);
        let mut changes = Map::new();
        changes.insert("state".into(), Value::String("signed_out".into()));
        store.update_health(&changes);
        store.save(&std::fs::read(store.path()).unwrap()).unwrap();
        assert_eq!(store.health()["state"], Value::String("unknown".into()));
    }

    #[test]
    fn interval_minutes_clamps() {
        for (raw, expected) in [
            ("", 15),
            ("0", 0),
            ("-3", 0),
            ("2", 5),
            ("60", 60),
            ("x", 15),
        ] {
            assert_eq!(interval_minutes_from(raw), expected, "raw={raw:?}");
        }
    }

    #[test]
    fn has_account_cookie_matches_the_signed_in_names() {
        let jar = load_jar(&write(
            &std::env::temp_dir().join(format!("downtify-account-{}.txt", std::process::id())),
            &[line("SID", "s")],
        ));
        assert!(has_account_cookie(&jar, "youtube.com"));
        assert!(!has_account_cookie(&jar, "google.com"));
    }
}
