//! Managed storage for the YouTube `cookies.txt` yt-dlp signs in with
//! (`API-16`).
//!
//! Ports `downtify/sources/ytdlp/cookies.py`. Cookies are what get
//! age-restricted (explicit) tracks and bot-challenged downloads working, but
//! until this store existed the only way to supply them was the
//! `DOWNTIFY_COOKIES_FILE` environment variable plus a bind mount. This module
//! keeps an uploaded `cookies.txt` inside the data volume so it survives
//! container updates the way `settings.json` does. The environment variable
//! still wins when it is set: a deployment that mounts its own cookie file
//! stays in charge, and the web UI shows the upload controls as locked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::{Map, Value, json};

/// Environment variable that pins a cookie file, bypassing this store.
pub const ENV_VAR: &str = "DOWNTIFY_COOKIES_FILE";

/// Cookie jars are a few KB at most; anything larger isn't a cookies.txt.
pub const MAX_COOKIES_BYTES: usize = 2 * 1024 * 1024;

/// Netscape cookie lines have exactly these 7 tab-separated fields.
const NETSCAPE_FIELD_COUNT: usize = 7;

/// Domains that make a jar useful for YouTube's age wall.
const USEFUL_DOMAINS: [&str; 2] = ["youtube.com", "google.com"];

/// One cookie's identity in a jar: `(domain, path, name)`.
pub type CookieKey = (String, String, String);

/// Raised when an upload isn't a usable Netscape cookies.txt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidCookiesFile {
    message: String,
}

impl InvalidCookiesFile {
    fn new(message: impl Into<String>) -> Self {
        InvalidCookiesFile {
            message: message.into(),
        }
    }

    /// The human-readable reason, shown to the user by the settings UI.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for InvalidCookiesFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for InvalidCookiesFile {}

/// One record of a Netscape `cookies.txt`, with every field kept so a merge
/// rewrites the whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieRecord {
    pub domain: String,
    pub include_subdomains: String,
    pub path: String,
    pub secure: String,
    pub expires: i64,
    pub name: String,
    pub value: String,
    pub http_only: bool,
}

impl CookieRecord {
    /// The identity a cookie is diffed and merged by.
    pub fn key(&self) -> CookieKey {
        (self.domain.clone(), self.path.clone(), self.name.clone())
    }

    /// One Netscape line, `#HttpOnly_` re-added when the record carried it.
    fn to_line(&self) -> String {
        let prefix = if self.http_only { "#HttpOnly_" } else { "" };
        format!(
            "{prefix}{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.domain,
            self.include_subdomains,
            self.path,
            self.secure,
            self.expires,
            self.name,
            self.value
        )
    }
}

/// Split `text` into its Netscape cookie records (`_cookie_lines`).
///
/// Comments and blank lines are dropped. `#HttpOnly_` is a real prefix
/// browsers' export extensions write on otherwise normal records, so it is
/// unwrapped rather than treated as a comment.
fn cookie_lines(text: &str) -> Vec<CookieRecord> {
    let mut records = Vec::new();
    for raw_line in text.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut http_only = false;
        if let Some(rest) = line.strip_prefix("#HttpOnly_") {
            line = rest;
            http_only = true;
        } else if line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != NETSCAPE_FIELD_COUNT {
            continue;
        }
        records.push(CookieRecord {
            domain: fields[0].to_string(),
            include_subdomains: fields[1].to_string(),
            path: fields[2].to_string(),
            secure: fields[3].to_string(),
            expires: fields[4].trim().parse::<i64>().unwrap_or(0),
            name: fields[5].to_string(),
            value: fields[6].to_string(),
            http_only,
        });
    }
    records
}

/// Validate an uploaded cookie jar, returning non-fatal warnings
/// (`validate_cookies`).
///
/// Fails when the upload can't work at all — that's far kinder than accepting
/// it and letting every download fail later with an opaque yt-dlp error.
pub fn validate_cookies(content: &[u8]) -> Result<Vec<String>, InvalidCookiesFile> {
    if content.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Err(InvalidCookiesFile::new("The file is empty."));
    }
    if content.len() > MAX_COOKIES_BYTES {
        return Err(InvalidCookiesFile::new(format!(
            "The file is larger than {} MB, so it is not a cookies.txt.",
            MAX_COOKIES_BYTES / (1024 * 1024)
        )));
    }
    let text = std::str::from_utf8(content).map_err(|_| {
        InvalidCookiesFile::new(
            "The file is not UTF-8 text. Export it as a Netscape cookies.txt, \
             not as a binary or spreadsheet file.",
        )
    })?;

    let records = cookie_lines(text);
    if records.is_empty() {
        return Err(InvalidCookiesFile::new(
            "No cookies found. The file must be in Netscape format — one \
             cookie per line, fields separated by tabs. Use a browser \
             extension such as \"Get cookies.txt LOCALLY\" to export it.",
        ));
    }

    let mut warnings = Vec::new();
    let useful = records.iter().any(|record| {
        let domain = record.domain.trim_start_matches('.').to_ascii_lowercase();
        USEFUL_DOMAINS.iter().any(|host| domain.ends_with(host))
    });
    if !useful {
        warnings.push(
            "No youtube.com or google.com cookies found in this file. Export \
             it from a tab logged into YouTube, otherwise it won't help with \
             age-restricted tracks."
                .to_string(),
        );
    }
    Ok(warnings)
}

/// Every cookie in the Netscape file at `path`, keyed by identity
/// (`load_jar`).
///
/// An unreadable or malformed file reads as empty: callers use this to diff
/// and merge, never to decide whether cookies are configured.
pub fn load_jar(path: &Path) -> HashMap<CookieKey, CookieRecord> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    cookie_lines(&text)
        .into_iter()
        .map(|record| (record.key(), record))
        .collect()
}

/// Cookies of `after` that are new or carry a new value or expiry
/// (`changed_cookies`).
///
/// Cookies missing from `after` are deliberately not reported: a merge only
/// ever adds or refreshes, so a client that dropped a cookie can't take it
/// away from the shared file.
pub fn changed_cookies(
    before: &HashMap<CookieKey, CookieRecord>,
    after: &HashMap<CookieKey, CookieRecord>,
) -> Vec<CookieRecord> {
    after
        .iter()
        .filter(|(key, cookie)| {
            before
                .get(*key)
                .is_none_or(|old| old.value != cookie.value || old.expires != cookie.expires)
        })
        .map(|(_, cookie)| cookie.clone())
        .collect()
}

/// Write `cookies` into the shared jar at `path`, keeping the rest
/// (`merge_into`).
///
/// Only the changed cookies are applied, on top of the file as it is *now*, so
/// a slow download can't roll back a newer value another one already saved.
/// Returns how many cookies were written; 0 when the file is gone or can't be
/// written (a read-only bind mount stays exactly as it was).
pub fn merge_into(path: &Path, cookies: &[CookieRecord]) -> usize {
    if cookies.is_empty() || !path.is_file() {
        return 0;
    }
    let mut jar = load_jar(path);
    for cookie in cookies {
        jar.insert(cookie.key(), cookie.clone());
    }
    if !save_jar(path, &jar) {
        return 0;
    }
    cookies.len()
}

/// Write `jar` over `path`: atomically when the folder allows it, in place
/// when `path` is a single-file bind mount (renaming over a mount point fails
/// with `EBUSY`).
fn save_jar(path: &Path, jar: &HashMap<CookieKey, CookieRecord>) -> bool {
    let body = serialize_jar(jar);
    let tmp_path = path.with_file_name(format!(
        "{}.merge.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("cookies.txt")
    ));
    if std::fs::write(&tmp_path, body.as_bytes()).is_ok() {
        set_private(&tmp_path);
        if std::fs::rename(&tmp_path, path).is_ok() {
            return true;
        }
    }
    let _ = std::fs::remove_file(&tmp_path);
    std::fs::write(path, body.as_bytes()).is_ok()
}

/// The Netscape text of a whole jar, most-recently-touched cookie last.
fn serialize_jar(jar: &HashMap<CookieKey, CookieRecord>) -> String {
    let mut records: Vec<&CookieRecord> = jar.values().collect();
    records.sort_by_key(|left| left.key());
    let mut out = String::from("# Netscape HTTP Cookie File\n\n");
    for record in records {
        out.push_str(&record.to_line());
        out.push('\n');
    }
    out
}

/// Best-effort `0600` on a cookie file; a filesystem without POSIX
/// permissions (a Windows bind mount) must not fail the write.
fn set_private(path: &Path) {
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

/// `unknown` health, before any check ran (or after the jar was removed).
fn unknown_health() -> Map<String, Value> {
    json!({
        "state": "unknown",
        "checked_at": Value::Null,
        "message": Value::Null,
        "refreshed_at": Value::Null,
        "bot_check_at": Value::Null,
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

/// The uploaded `cookies.txt`, plus the env var that overrides it
/// (`CookiesStore`).
///
/// Cloneable and shared: the health map is behind an `Arc<RwLock>`, so the
/// keep-alive loop and the settings page read the same state.
#[derive(Clone)]
pub struct CookiesStore {
    path: Arc<PathBuf>,
    health: Arc<RwLock<Map<String, Value>>>,
}

impl CookiesStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        CookiesStore {
            path: Arc::new(path.into()),
            health: Arc::new(RwLock::new(unknown_health())),
        }
    }

    /// The uploaded file's path (whether or not it exists yet).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `DOWNTIFY_COOKIES_FILE`, or `''` when unset (`env_override`).
    pub fn env_override() -> String {
        std::env::var(ENV_VAR)
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    /// Whether the env var owns cookie configuration (UI read-only).
    pub fn is_locked(&self) -> bool {
        Self::is_locked_with(&Self::env_override())
    }

    /// [`is_locked`](Self::is_locked) against an explicit env value, so a test
    /// never has to touch the process environment.
    pub fn is_locked_with(env_path: &str) -> bool {
        !env_path.is_empty()
    }

    /// The cookie file yt-dlp should use, if any (`active_path`).
    ///
    /// The environment variable wins so an existing deployment's bind mount
    /// keeps working exactly as before.
    pub fn active_path(&self) -> Option<PathBuf> {
        self.active_path_with(&Self::env_override())
    }

    /// [`active_path`](Self::active_path) against an explicit env value, so a
    /// test never has to touch the process environment.
    pub fn active_path_with(&self, env_path: &str) -> Option<PathBuf> {
        if !env_path.is_empty() {
            return Some(PathBuf::from(env_path));
        }
        self.path.is_file().then(|| (*self.path).clone())
    }

    /// Shape consumed by `GET /api/cookies` and the settings UI (`status`).
    pub fn status(&self) -> Value {
        self.status_with(&Self::env_override())
    }

    /// [`status`](Self::status) against an explicit env value.
    pub fn status_with(&self, env_path: &str) -> Value {
        let mut object = self
            .file_status_with(env_path)
            .as_object()
            .cloned()
            .unwrap_or_default();
        object.insert(
            "health".to_string(),
            Value::Object(self.health.read().map(|h| h.clone()).unwrap_or_default()),
        );
        Value::Object(object)
    }

    /// The file half of [`status`](Self::status) (`_file_status`).
    fn file_status_with(&self, env_path: &str) -> Value {
        if !env_path.is_empty() {
            return json!({
                "configured": Path::new(env_path).is_file(),
                "source": "env",
                "locked": true,
                "path": env_path,
                "size": Value::Null,
                "updated_at": Value::Null,
            });
        }
        if self.path.is_file() {
            let size = std::fs::metadata(&*self.path).ok().map(|m| m.len());
            let updated = std::fs::metadata(&*self.path)
                .ok()
                .and_then(|m| m.modified().ok())
                .map(mtime_iso);
            return json!({
                "configured": true,
                "source": "upload",
                "locked": false,
                "path": self.path.to_string_lossy(),
                "size": size,
                "updated_at": updated,
            });
        }
        json!({
            "configured": false,
            "source": Value::Null,
            "locked": false,
            "path": Value::Null,
            "size": Value::Null,
            "updated_at": Value::Null,
        })
    }

    /// Validate and persist `content`, replacing any previous file (`save`).
    ///
    /// Returns the non-fatal warnings from [`validate_cookies`].
    pub fn save(&self, content: &[u8]) -> Result<Vec<String>, InvalidCookiesFile> {
        let warnings = validate_cookies(content)?;
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Write-then-replace so a failed write can't leave a truncated jar
        // behind that would break every subsequent download.
        let tmp_path = self.path.with_file_name(format!(
            "{}.tmp",
            self.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("cookies.txt")
        ));
        std::fs::write(&tmp_path, content).map_err(io_error)?;
        set_private(&tmp_path);
        std::fs::rename(&tmp_path, &*self.path).map_err(io_error)?;
        self.reset_health();
        Ok(warnings)
    }

    /// Remove the uploaded file. `false` when there was none (`delete`).
    pub fn delete(&self) -> bool {
        if !self.path.is_file() {
            return false;
        }
        if std::fs::remove_file(&*self.path).is_err() {
            return false;
        }
        self.reset_health();
        true
    }

    /// The last keep-alive result, as reported by `health`.
    pub fn health(&self) -> Map<String, Value> {
        self.health.read().map(|h| h.clone()).unwrap_or_default()
    }

    /// Overwrite the health map (used by the keep-alive loop).
    pub fn set_health(&self, health: Map<String, Value>) {
        if let Ok(mut current) = self.health.write() {
            *current = health;
        }
    }

    /// Merge `changes` into the health map and return the new state
    /// (`_set_health`'s assignment half).
    pub fn update_health(&self, changes: &Map<String, Value>) -> Map<String, Value> {
        let mut current = self.health.write().unwrap_or_else(|e| e.into_inner());
        for (key, value) in changes {
            current.insert(key.clone(), value.clone());
        }
        current.clone()
    }

    /// Reset the health to `unknown` (an upload or a delete).
    pub(crate) fn reset_health(&self) {
        if let Ok(mut current) = self.health.write() {
            *current = unknown_health();
        }
    }
}

/// A file-system failure as an [`InvalidCookiesFile`] (the route maps it to a
/// 500, mirroring Python's `OSError` branch).
fn io_error(error: std::io::Error) -> InvalidCookiesFile {
    InvalidCookiesFile::new(format!("__io__:{error}"))
}

/// The store the running app uses (`register_store`), so code that isn't handed
/// one — the YouTube Music lookups — reads the same file the downloads do.
static REGISTERED: OnceLock<RwLock<Option<CookiesStore>>> = OnceLock::new();

fn registry() -> &'static RwLock<Option<CookiesStore>> {
    REGISTERED.get_or_init(|| RwLock::new(None))
}

/// Make `store` the one [`active_cookies_file`] answers from.
pub fn register_store(store: Option<CookiesStore>) {
    if let Ok(mut current) = registry().write() {
        *current = store;
    }
}

/// The cookies.txt a download should sign in with, or `None`
/// (`Downloader._resolve_cookies_file`, `player.stream.resolve_cookies_file`).
///
/// With a store: the store's answer (`DOWNTIFY_COOKIES_FILE` first, then the
/// uploaded file). Without one: the environment variable alone. `None` means
/// "no cookies configured" — the download then signs in anonymously.
pub fn resolve_cookies_file(store: Option<&CookiesStore>, env_path: &str) -> Option<PathBuf> {
    match store {
        Some(store) => store.active_path_with(env_path),
        None => (!env_path.is_empty()).then(|| PathBuf::from(env_path)),
    }
}

/// The cookies.txt YouTube should be read with, or `None` (`active_cookies_file`).
///
/// The registered store's answer (`DOWNTIFY_COOKIES_FILE` first, then the
/// uploaded file); without a store, the environment variable alone.
pub fn active_cookies_file() -> Option<PathBuf> {
    let store = registry().read().ok().and_then(|current| current.clone());
    resolve_cookies_file(store.as_ref(), &CookiesStore::env_override())
}

/// The file's mtime as an ISO-8601 UTC string, matching Python's
/// `datetime.fromtimestamp(mtime, tz=utc).isoformat()`.
fn mtime_iso(time: std::time::SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Utc> = time.into();
    datetime.to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOKIE_LINE: &str = ".youtube.com\tTRUE\t/\tTRUE\t1800000000\tSID\tsome-session-value";

    fn valid_cookies() -> Vec<u8> {
        format!("# Netscape HTTP Cookie File\n{COOKIE_LINE}\n").into_bytes()
    }

    /// A fresh store in a unique temp folder.
    fn store(tag: &str) -> (CookiesStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-cookies-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (CookiesStore::new(dir.join("cookies.txt")), dir)
    }

    // ── validate_cookies ────────────────────────────────────────────────────

    #[test]
    fn validate_accepts_netscape_file() {
        assert_eq!(
            validate_cookies(&valid_cookies()).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn validate_accepts_httponly_prefixed_lines() {
        let content = format!("# Netscape HTTP Cookie File\n#HttpOnly_{COOKIE_LINE}\n");
        assert_eq!(
            validate_cookies(content.as_bytes()).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn validate_rejects_empty_file() {
        assert!(validate_cookies(b"   \n").is_err());
    }

    #[test]
    fn validate_rejects_non_netscape_text() {
        assert!(validate_cookies(b"SID=abc; HSID=def\n").is_err());
    }

    #[test]
    fn validate_rejects_binary_content() {
        assert!(validate_cookies(b"\x00\x01\x02\xff").is_err());
    }

    #[test]
    fn validate_rejects_oversized_file() {
        let content = b"#\n".repeat(MAX_COOKIES_BYTES);
        assert!(validate_cookies(&content).is_err());
    }

    #[test]
    fn validate_warns_when_no_youtube_cookies() {
        let content = ".example.com\tTRUE\t/\tTRUE\t1800000000\tSID\tvalue\n";
        let warnings = validate_cookies(content.as_bytes()).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("youtube.com"));
    }

    // ── CookiesStore ────────────────────────────────────────────────────────

    #[test]
    fn status_reports_nothing_configured() {
        let (store, _dir) = store("nothing");
        let status = store.status_with("");
        assert_eq!(status["configured"], json!(false));
        assert_eq!(status["source"], Value::Null);
        assert_eq!(status["locked"], json!(false));
    }

    #[test]
    fn save_then_status_reports_upload() {
        let (store, _dir) = store("upload");
        assert_eq!(store.save(&valid_cookies()).unwrap(), Vec::<String>::new());
        let status = store.status_with("");
        assert_eq!(status["configured"], json!(true));
        assert_eq!(status["source"], json!("upload"));
        assert_eq!(status["locked"], json!(false));
        assert_eq!(status["size"], json!(valid_cookies().len()));
        assert_eq!(std::fs::read(store.path()).unwrap(), valid_cookies());
    }

    #[test]
    fn save_replaces_previous_file() {
        let (store, _dir) = store("replace");
        store.save(&valid_cookies()).unwrap();
        let replacement = String::from_utf8(valid_cookies())
            .unwrap()
            .replace("some-session-value", "newer-value")
            .into_bytes();
        store.save(&replacement).unwrap();
        assert_eq!(std::fs::read(store.path()).unwrap(), replacement);
    }

    #[test]
    fn invalid_upload_leaves_previous_file_intact() {
        let (store, _dir) = store("invalid-keeps");
        store.save(&valid_cookies()).unwrap();
        assert!(store.save(b"not a cookie jar").is_err());
        assert_eq!(std::fs::read(store.path()).unwrap(), valid_cookies());
    }

    #[test]
    fn delete_removes_file() {
        let (store, _dir) = store("delete");
        store.save(&valid_cookies()).unwrap();
        assert!(store.delete());
        assert!(!store.path().exists());
        assert!(!store.delete());
    }

    #[test]
    fn env_var_wins_over_uploaded_file() {
        let (store, dir) = store("env-wins");
        let env_file = dir.join("mounted.txt");
        std::fs::write(&env_file, valid_cookies()).unwrap();
        store.save(&valid_cookies()).unwrap(); // an upload from before the env var

        let status = store.status_with(env_file.to_str().unwrap());
        assert_eq!(status["locked"], json!(true));
        assert_eq!(status["source"], json!("env"));
        assert_eq!(status["path"], json!(env_file.to_string_lossy()));
        assert_eq!(
            store.active_path_with(env_file.to_str().unwrap()),
            Some(env_file)
        );
    }

    #[test]
    fn env_var_pointing_at_missing_file_is_reported() {
        let (store, dir) = store("env-missing");
        let missing = dir.join("nope.txt");
        let status = store.status_with(missing.to_str().unwrap());
        // Still locked (the operator owns the config) but flagged as broken.
        assert_eq!(status["locked"], json!(true));
        assert_eq!(status["configured"], json!(false));
    }

    // ── Downloader wiring (`Downloader._resolve_cookies_file`) ──────────────

    #[test]
    fn downloader_uses_uploaded_cookies_file() {
        // Mirrors `test_downloader_uses_uploaded_cookies_file`: with a store and
        // no env var, the uploaded file is the jar yt-dlp signs in with.
        let (store, _dir) = store("wiring-upload");
        store.save(&valid_cookies()).unwrap();
        assert_eq!(
            resolve_cookies_file(Some(&store), ""),
            Some(store.path().to_path_buf())
        );
    }

    #[test]
    fn downloader_prefers_env_var() {
        // Mirrors `test_downloader_prefers_env_var`: the environment variable
        // wins over an uploaded file.
        let (store, dir) = store("wiring-env");
        let env_file = dir.join("mounted.txt");
        std::fs::write(&env_file, valid_cookies()).unwrap();
        store.save(&valid_cookies()).unwrap();
        assert_eq!(
            resolve_cookies_file(Some(&store), env_file.to_str().unwrap()),
            Some(env_file)
        );
    }

    #[test]
    fn downloader_without_store_falls_back_to_env() {
        // Mirrors `test_downloader_without_store_falls_back_to_env`.
        assert_eq!(
            resolve_cookies_file(None, "/mounted/cookies.txt"),
            Some(PathBuf::from("/mounted/cookies.txt"))
        );
    }

    #[test]
    fn downloader_reports_no_cookies_when_none_configured() {
        // Mirrors `test_downloader_reports_no_cookies_when_none_configured`: a
        // store with no upload and no env var resolves to nothing (as does a
        // missing store with no env var).
        let (store, _dir) = store("wiring-none");
        assert_eq!(resolve_cookies_file(Some(&store), ""), None);
        assert_eq!(resolve_cookies_file(None, ""), None);
    }

    #[test]
    fn env_var_makes_the_store_read_only() {
        // The decision `POST`/`DELETE /api/cookies` branch on (`is_locked`),
        // mirroring `test_endpoint_upload_blocked_while_env_var_set` and
        // `test_endpoint_delete_blocked_while_env_var_set`.
        assert!(CookiesStore::is_locked_with("/mounted/cookies.txt"));
        assert!(!CookiesStore::is_locked_with(""));
    }

    // ── load_jar / changed_cookies / merge_into ─────────────────────────────

    #[test]
    fn changed_cookies_reports_new_values_and_expiries() {
        let before = load_jar(&write(&[
            ".youtube.com\tTRUE\t/\tTRUE\t100\tSID\told",
            ".youtube.com\tTRUE\t/\tTRUE\t100\tSTABLE\tkeep",
        ]));
        let after = load_jar(&write(&[
            ".youtube.com\tTRUE\t/\tTRUE\t200\tSID\tnew", // new value + expiry
            ".youtube.com\tTRUE\t/\tTRUE\t100\tSTABLE\tkeep", // unchanged
            ".youtube.com\tTRUE\t/\tTRUE\t100\tADDED\tvalue", // brand new
        ]));
        let mut names: Vec<String> = changed_cookies(&before, &after)
            .into_iter()
            .map(|cookie| cookie.name)
            .collect();
        names.sort();
        assert_eq!(names, vec!["ADDED".to_string(), "SID".to_string()]);
    }

    #[test]
    fn a_cookie_dropped_by_the_client_is_never_removed() {
        let before = load_jar(&write(&[".youtube.com\tTRUE\t/\tTRUE\t100\tSID\tkeep"]));
        let after = HashMap::new();
        assert!(changed_cookies(&before, &after).is_empty());
    }

    #[test]
    fn merge_keeps_the_rest_of_the_jar_and_writes_changes() {
        let (jar, _dir) = store("merge");
        std::fs::write(jar.path(), valid_cookies()).unwrap();
        let cookie = CookieRecord {
            domain: ".youtube.com".into(),
            include_subdomains: "TRUE".into(),
            path: "/".into(),
            secure: "TRUE".into(),
            expires: 1900000000,
            name: "SID".into(),
            value: "rotated".into(),
            http_only: false,
        };
        assert_eq!(merge_into(jar.path(), &[cookie]), 1);
        let reloaded = load_jar(jar.path());
        let key = (
            ".youtube.com".to_string(),
            "/".to_string(),
            "SID".to_string(),
        );
        assert_eq!(reloaded[&key].value, "rotated");
        assert_eq!(reloaded[&key].expires, 1900000000);
    }

    #[test]
    fn merge_without_a_file_writes_nothing() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-cookies-merge-missing-{}",
            std::process::id()
        ));
        let cookie = CookieRecord {
            domain: ".youtube.com".into(),
            include_subdomains: "TRUE".into(),
            path: "/".into(),
            secure: "TRUE".into(),
            expires: 0,
            name: "SID".into(),
            value: "v".into(),
            http_only: false,
        };
        assert_eq!(merge_into(&dir.join("absent.txt"), &[cookie]), 0);
    }

    /// Write `lines` to a fresh temp file and return its path.
    fn write(lines: &[&str]) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "downtify-cookies-jar-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, lines.join("\n")).unwrap();
        path
    }
}
