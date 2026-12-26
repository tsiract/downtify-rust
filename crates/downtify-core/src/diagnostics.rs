//! Export diagnostics: one plain-text file for a bug report.
//!
//! Ports `downtify/core/diagnostics.py`. It holds a short system summary, which
//! features are on, the settings and notification settings, the environment
//! variables Downtify reads and the most recent log lines - with every secret
//! taken out, because the file is meant to be pasted into an AI chat or
//! attached to a public GitHub issue.
//!
//! Kept on purpose (they help, and the user chose to share them): server
//! addresses, user names, folder paths, song, artist and playlist names.
//! Removed: passwords, API keys, tokens, webhook links, bot tokens, cookies,
//! signed-link signatures and email addresses.
//!
//! Secrets are taken out three times over, so one gap is not a leak:
//!
//! 1. [`scrub_mapping`] blanks settings fields whose *name* says they hold a
//!    secret.
//! 2. [`scrub_text`] blanks secret-looking *values* anywhere in the text
//!    (email addresses, webhook links, `user:password@` in links,
//!    `api_key=...`).
//! 3. The secret values actually set ([`live_secrets`]) are removed wherever
//!    they still appear, log lines included.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::{Captures, Regex};
use serde_json::{Map, Value};

use crate::config;
use crate::env;
use crate::log;
use crate::naming;
use crate::telemetry::redact_url_secrets;

/// What a filled-in secret becomes. An empty one stays empty, so the reader
/// can still tell whether it was set (`REMOVED`).
pub const REMOVED: &str = "<removed>";

/// How much of the log goes in: about what an AI chat can take in
/// (`LOG_TAIL_BYTES`).
pub const LOG_TAIL_BYTES: usize = 1_000_000;

/// A setting is a secret when its name contains one of these (`_SECRET_WORDS`).
const SECRET_WORDS: [&str; 10] = [
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "authorization",
    "cookie",
    "webhook",
    "private_key",
];
/// ...or is exactly one of these (`_SECRET_NAMES`).
const SECRET_NAMES: [&str; 5] = ["key", "arl", "pass", "sig", "auth"];
/// Fields that are secrets only inside one section: a generic webhook's link
/// carries its own key, and on ntfy.sh the topic is the only lock
/// (`_SECRET_CHILDREN`).
const SECRET_CHILDREN: [(&str, &str); 2] = [("webhook", "url"), ("ntfy", "topic")];

/// Live secret values shorter than this are not searched for in the text: a
/// three-letter password would blank every word that contains it
/// (`_MIN_LIVE_SECRET`).
const MIN_LIVE_SECRET: usize = 6;

/// The authorization schemes a token is quoted with (`_AUTH_SCHEMES`).
const AUTH_SCHEMES: [&str; 4] = ["Bearer", "Basic", "Bot", "Token"];
/// [`AUTH_SCHEMES`], case-folded (`_SCHEMES_CASEFOLD`).
fn schemes_casefold() -> &'static HashSet<String> {
    static SET: LazyLock<HashSet<String>> =
        LazyLock::new(|| AUTH_SCHEMES.iter().map(|s| naming::casefold(s)).collect());
    &SET
}

/// Not right after `://`: `http://alice@nas.lan` is a user and a host
/// (`_EMAIL`). The Python original guards the match with a look-behind
/// `(?<![\w.+/-])`, which Rust's `regex` cannot express; the boundary is
/// checked by hand in [`email_match_ok`] instead.
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)*\.[A-Za-z]{2,}\b").expect("valid regex")
});
/// A Discord webhook link carries its own key (`_DISCORD_WEBHOOK`).
static DISCORD_WEBHOOK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:[\w-]+\.)?discord(?:app)?\.com/api/webhooks/\S+")
        .expect("valid regex")
});
/// `scheme://user:password@host` -> `scheme://user:<removed>@host`
/// (`_URL_PASSWORD`).
static URL_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\b[a-z][a-z0-9+.-]*://[^\s:/@]*):[^\s@/]+@").expect("valid regex")
});
/// `Authorization: Bearer <token>` (`_BEARER`).
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(Bearer|Basic|Bot|Token)\s+[A-Za-z0-9._~+/=-]+").expect("valid regex")
});
/// A credential in a query string (`_QUERY_SECRET`).
static QUERY_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)([?&](?:sig|ticket|code|token|access_token|password|key|api_key|apikey|auth)=)[^&\s"'<>]+"#,
    )
    .expect("valid regex")
});
/// `api_key=abc` / `"token": "abc"` / `password: abc` (`_NAMED_VALUE`).
static NAMED_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(\b(?:[a-z_]*api[_-]?key|[a-z_]*token|[a-z_]*password|passwd|secret|authorization)["']?\s*[=:]\s*["']?)([^\s"',&<>]+)"#,
    )
    .expect("valid regex")
});

/// Environment variables worth showing: the ones Downtify reads (`_ENV_NAMES`).
const ENV_NAMES: [&str; 14] = [
    "DATABASE_DIR",
    "DATABASE_URL",
    "DOWNLOAD_DIR",
    "YTDLP_DIR",
    "WEB_GUI_LOCATION",
    "HOST",
    "PORT",
    "TZ",
    "PUID",
    "PGID",
    "UMASK",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
];
/// Environment-variable name prefixes that are always shown (`_ENV_PREFIXES`).
const ENV_PREFIXES: [&str; 2] = ["DOWNTIFY_", "POSTGRES_"];

// ── Scrubbing ───────────────────────────────────────────────────────────

/// Whether a setting called `name` (inside `parent`) holds a secret
/// (`is_secret_name`).
pub fn is_secret_name(name: &str, parent: Option<&str>) -> bool {
    let lower = naming::casefold(name);
    if SECRET_NAMES.contains(&lower.as_str()) {
        return true;
    }
    if SECRET_WORDS.iter().any(|word| lower.contains(word)) {
        return true;
    }
    let parent_lower = naming::casefold(parent.unwrap_or(""));
    SECRET_CHILDREN
        .iter()
        .any(|(p, c)| *p == parent_lower && *c == lower)
}

/// What a filled-in secret becomes: the value stays for `None`, a `bool`, or
/// an empty string/list/object; everything else becomes [`REMOVED`] (`_blank`).
fn blank(value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) => value.clone(),
        Value::String(text) if text.is_empty() => value.clone(),
        Value::Array(items) if items.is_empty() => value.clone(),
        Value::Object(map) if map.is_empty() => value.clone(),
        _ => Value::String(REMOVED.to_string()),
    }
}

/// A copy of `obj` with every secret field's value replaced by [`REMOVED`]
/// (pass 1: by field name) (`scrub_mapping`).
pub fn scrub_mapping(obj: &Value, parent: Option<&str>) -> Value {
    match obj {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                let secret = is_secret_name(key, parent);
                let nested = value.is_object() || value.is_array();
                let cleaned = if secret && !nested {
                    blank(value)
                } else {
                    scrub_mapping(value, Some(key))
                };
                out.insert(key.clone(), cleaned);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| scrub_mapping(item, parent))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `text` with secret-looking values (pass 2) and the given live secret values
/// (pass 3) removed (`scrub_text`).
pub fn scrub_text(text: &str, secrets: &[String]) -> String {
    // The live values first, longest first: a pattern below could rewrite part
    // of one and leave the rest behind. Duplicates are dropped, like the
    // Python `set(secrets)`.
    let mut ordered: Vec<&String> = {
        let mut seen: HashSet<&str> = HashSet::new();
        secrets
            .iter()
            .filter(|secret| seen.insert(secret.as_str()))
            .collect()
    };
    ordered.sort_by_key(|secret| std::cmp::Reverse(secret.chars().count()));

    let mut text = text.to_string();
    for secret in ordered {
        if secret.chars().count() >= MIN_LIVE_SECRET {
            text = remove_live(&text, secret);
        }
    }
    text = redact_url_secrets(&text).replace("<redacted>", REMOVED);
    text = DISCORD_WEBHOOK.replace_all(&text, REMOVED).into_owned();
    text = URL_PASSWORD
        .replace_all(&text, format!("${{1}}:{REMOVED}@"))
        .into_owned();
    text = BEARER
        .replace_all(&text, format!("${{1}} {REMOVED}"))
        .into_owned();
    text = QUERY_SECRET
        .replace_all(&text, format!("${{1}}{REMOVED}"))
        .into_owned();
    text = NAMED_VALUE
        .replace_all(&text, |caps: &Captures| named_value(caps))
        .into_owned();
    remove_emails(&text)
}

/// `text` without `secret` (`_remove_live`). A password made only of letters
/// may also be an ordinary word (`downtify`), so it is removed only where it
/// stands on its own, not inside a name, a path or a module. Rust's `regex`
/// has no look-around, so the `(?<![\w./-])…(?![\w/-]|\.\w)` boundary is
/// scanned by hand.
fn remove_live(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_string();
    }
    if !secret.chars().all(char::is_alphabetic) {
        return text.replace(secret, REMOVED);
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut search = 0usize;
    while let Some(rel) = text[search..].find(secret) {
        let start = search + rel;
        let end = start + secret.len();
        // Try the next start position if this occurrence is inside a word.
        search = match text[start..].chars().next() {
            Some(ch) => start + ch.len_utf8(),
            None => break,
        };
        if !live_start_ok(text, start) || !live_end_ok(text, end) {
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push_str(REMOVED);
        cursor = end;
        search = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// `\w` in Python (`[a-zA-Z0-9_]` plus Unicode word characters).
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// `(?<![\w./-])`: not preceded by a word character, `.`, `/` or `-`.
fn live_start_ok(text: &str, start: usize) -> bool {
    match text[..start].chars().next_back() {
        None => true,
        Some(ch) => !(is_word_char(ch) || matches!(ch, '.' | '/' | '-')),
    }
}

/// `(?![\w/-]|\.\w)`: not followed by a word character, `/`, `-`, or a `.`
/// followed by a word character.
fn live_end_ok(text: &str, end: usize) -> bool {
    let mut chars = text[end..].chars();
    match chars.next() {
        None => true,
        Some(ch) if is_word_char(ch) || matches!(ch, '/' | '-') => false,
        Some('.') => !chars.next().map(is_word_char).unwrap_or(false),
        Some(_) => true,
    }
}

/// The replacement for a `_NAMED_VALUE` match: keep `Authorization: Bearer
/// <removed>` whole, blank the value otherwise (`_named_value`).
fn named_value(caps: &Captures) -> String {
    let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
    if value == REMOVED || schemes_casefold().contains(&naming::casefold(value)) {
        return caps
            .get(0)
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
    }
    let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    format!("{prefix}{REMOVED}")
}

/// `text` with email addresses replaced, honouring the Python `_EMAIL`
/// look-behind by hand: a match whose leading character is a word character,
/// `.`, `+`, `/` or `-` is a `user@host` inside a link and is kept.
fn remove_emails(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for found in EMAIL.find_iter(text) {
        let start = found.start();
        let ok = match text[..start].chars().next_back() {
            None => true,
            Some(ch) => !(is_word_char(ch) || matches!(ch, '.' | '+' | '/' | '-')),
        };
        if !ok {
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push_str("<email removed>");
        cursor = found.end();
    }
    out.push_str(&text[cursor..]);
    out
}

/// The secret string values a mapping actually holds (`_secret_values`).
fn secret_values(obj: &Value, parent: Option<&str>, out: &mut HashSet<String>) {
    match obj {
        Value::Object(map) => secret_values_map(map, parent, out),
        Value::Array(items) => {
            for item in items {
                secret_values(item, parent, out);
            }
        }
        _ => {}
    }
}

/// [`secret_values`] over an object (the mapping form).
fn secret_values_map(map: &Map<String, Value>, parent: Option<&str>, out: &mut HashSet<String>) {
    for (key, value) in map {
        if is_secret_name(key, parent) && value.is_string() {
            out.insert(value.as_str().unwrap_or_default().to_string());
        } else {
            secret_values(value, Some(key), out);
        }
    }
}

/// The secret values actually set, long enough to search for safely
/// (`live_secrets`).
pub fn live_secrets(
    settings: &Map<String, Value>,
    notifications: &Map<String, Value>,
    env: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut found: HashSet<String> = HashSet::new();
    secret_values_map(settings, None, &mut found);
    secret_values_map(notifications, None, &mut found);
    for (name, value) in env {
        if is_secret_name(name, None) {
            found.insert(value.clone());
        }
        for caps in URL_PASSWORD.captures_iter(value) {
            let whole = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let prefix = caps.get(1).map(|m| m.as_str().len()).unwrap_or(0);
            // `scheme://user:password@` -> the password between the `:` and `@`.
            if whole.len() >= prefix + 2 {
                found.insert(whole[prefix + 1..whole.len() - 1].to_string());
            }
        }
    }
    found
        .into_iter()
        .map(|secret| secret.trim().to_string())
        .filter(|secret| secret.chars().count() >= MIN_LIVE_SECRET)
        .collect()
}

/// The environment variables Downtify reads, cleaned, by name (`relevant_env`).
pub fn relevant_env(env: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (name, value) in env {
        if !ENV_NAMES.contains(&name.as_str())
            && !ENV_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        let cleaned = if is_secret_name(name, None) {
            if value.is_empty() {
                String::new()
            } else {
                REMOVED.to_string()
            }
        } else {
            scrub_text(value, &[])
        };
        out.push((name.clone(), cleaned));
    }
    out
}

// ── The log ─────────────────────────────────────────────────────────────

/// The log files, oldest first (the current one last) (`_log_files`).
fn log_files(data_dir: &Path) -> Vec<PathBuf> {
    let current = log::log_file_path(data_dir);
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(parent) = current.parent()
        && let Ok(entries) = std::fs::read_dir(parent)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("downtify") && name.ends_with(".log") && path != current {
                files.push(path);
            }
        }
    }
    files.sort();
    files.push(current);
    files
}

/// The last `limit` bytes of the log, from whole lines, across the current file
/// and the rotated one before it. `None` with no log file (`read_log_tail`).
pub fn read_log_tail(data_dir: &Path, limit: usize) -> Option<String> {
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut wanted = limit as i64;
    let mut found = false;
    for path in log_files(data_dir).iter().rev() {
        if wanted <= 0 {
            break;
        }
        let Some(data) = read_last(path, wanted as usize) else {
            continue;
        };
        found = true;
        wanted -= data.len() as i64;
        chunks.insert(0, data);
    }
    if !found {
        return None;
    }
    let mut data: Vec<u8> = chunks.concat();
    if wanted <= 0
        && let Some(pos) = data.iter().position(|&byte| byte == b'\n')
    {
        // Cut short: start at the first whole line.
        data = data[pos + 1..].to_vec();
    }
    Some(String::from_utf8_lossy(&data).into_owned())
}

/// The last `wanted` bytes of `path`, or `None` when it cannot be read.
fn read_last(path: &Path, wanted: usize) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(wanted as u64)))
        .ok()?;
    let mut buffer = Vec::new();
    (&mut file)
        .take(wanted as u64)
        .read_to_end(&mut buffer)
        .ok()?;
    Some(buffer)
}

// ── System facts ────────────────────────────────────────────────────────

/// A byte count as text: `'unknown'` for no value, `x.x GB` from a gigabyte
/// up, otherwise a whole number of megabytes (`_size`).
fn size(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "unknown".to_string();
    };
    let gb = value as f64 / 1024_f64.powi(3);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", value as f64 / 1024_f64.powi(2))
    }
}

/// How a fact renders in the report: a string as-is, a bool as Python's
/// `True`/`False`, `null` as `None`, a number as its digits (the f-string
/// `{value}` the Python `_facts` uses).
fn display(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Python truthiness (`bool(value)`).
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// A `shutil.which`-style search of `PATH` for an executable.
fn which(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(program);
        let executable = candidate
            .metadata()
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if executable {
            return Some(candidate);
        }
    }
    None
}

/// The first line of `ffmpeg -version`, `'not found'` without ffmpeg on `PATH`
/// (`_ffmpeg_version`).
fn ffmpeg_version() -> String {
    let Some(program) = which("ffmpeg") else {
        return "not found".to_string();
    };
    match std::process::Command::new(program).arg("-version").output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("unknown")
            .to_string(),
        Err(_) => "unknown".to_string(),
    }
}

/// `(total, used, free)` bytes of the filesystem holding `path`, or `None`
/// when it cannot be read (`_disk`'s `shutil.disk_usage`).
fn disk_usage(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_os_str().as_bytes();
    let cpath = std::ffi::CString::new(bytes).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stats) };
    if rc != 0 {
        return None;
    }
    let frsize = stats.f_frsize as u64;
    let total = stats.f_blocks as u64 * frsize;
    let free = stats.f_bavail as u64 * frsize;
    let used = (stats.f_blocks as u64 - stats.f_bfree as u64) * frsize;
    Some((total, used, free))
}

/// `'<free> free of <total> (<path>)'`, or `'unknown'` when the folder cannot
/// be read (`_disk`).
fn disk(path: &Path) -> String {
    match disk_usage(path) {
        Some((total, _used, free)) => format!(
            "{} free of {} ({})",
            size(Some(free)),
            size(Some(total)),
            path.display()
        ),
        None => "unknown".to_string(),
    }
}

/// How long this process has been up, `Xd Yh Zm` (`_uptime`).
fn uptime() -> String {
    let seconds = log::started_at().elapsed().as_secs();
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    let hours = rest / 3_600;
    let minutes = (rest % 3_600) / 60;
    format!("{days}d {hours}h {minutes}m")
}

/// Versions, machine, memory and disk, for the report's first part
/// (`collect_system`).
///
/// The Rust rebuild cannot read every Python fact; where it cannot the Python
/// value is stood in for and noted here:
/// * `yt-dlp` and `Memory` are `'unknown'` — the pinned yt-dlp version and the
///   cgroup memory reader are not ported yet;
/// * `Python` is `'unknown'` — there is no Python runtime;
/// * `System` and `Architecture` report the OS and CPU the binary was built
///   for ([`std::env::consts::OS`] / [`std::env::consts::ARCH`]) instead of
///   `platform.platform()` / `platform.machine()`.
pub fn collect_system(
    data_dir: &Path,
    download_dir: &Path,
    songs: Option<i64>,
) -> Vec<(String, Value)> {
    let text = |value: String| Value::String(value);
    vec![
        (
            "Downtify".to_string(),
            text(config::app::VERSION.to_string()),
        ),
        ("yt-dlp".to_string(), text("unknown".to_string())),
        ("Python".to_string(), text("unknown".to_string())),
        ("ffmpeg".to_string(), text(ffmpeg_version())),
        ("System".to_string(), text(std::env::consts::OS.to_string())),
        (
            "Architecture".to_string(),
            text(std::env::consts::ARCH.to_string()),
        ),
        ("In Docker".to_string(), Value::Bool(env::in_docker())),
        ("Memory".to_string(), text("unknown".to_string())),
        ("Download folder".to_string(), text(disk(download_dir))),
        ("Data folder".to_string(), text(disk(data_dir))),
        ("Running for".to_string(), text(uptime())),
        (
            "Songs in library".to_string(),
            match songs {
                Some(count) => Value::from(count),
                None => text("unknown".to_string()),
            },
        ),
    ]
}

/// Which integrations and big switches are on (`features`).
pub fn features(
    settings: &Map<String, Value>,
    notifications: &Map<String, Value>,
) -> Vec<(String, Value)> {
    let on = |section: &str| -> bool {
        match settings.get(section) {
            Some(Value::Object(map)) => map.get("enabled").map(truthy).unwrap_or(false),
            _ => false,
        }
    };
    let flag = |key: &str| -> bool { settings.get(key).map(truthy).unwrap_or(false) };
    let channels: Map<String, Value> = match notifications.get("channels") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let channel_names: Vec<String> = channels
        .iter()
        .filter(|(_, channel)| match channel {
            Value::Object(map) => map.get("enabled").map(truthy).unwrap_or(false),
            _ => false,
        })
        .map(|(name, _)| name.clone())
        .collect();
    let channels_on = if channel_names.is_empty() {
        "none".to_string()
    } else {
        channel_names.join(", ")
    };
    let providers = match settings.get("audio_providers") {
        Some(Value::Array(items)) => items.iter().map(display).collect::<Vec<_>>().join(", "),
        _ => String::new(),
    };
    vec![
        ("slskd".to_string(), Value::Bool(on("slskd"))),
        ("Navidrome".to_string(), Value::Bool(on("navidrome"))),
        ("Deemix".to_string(), Value::Bool(on("deemix"))),
        (
            "AcoustID".to_string(),
            Value::Bool(flag("acoustid_enabled")),
        ),
        ("Aurral".to_string(), Value::Bool(flag("aurral_enabled"))),
        (
            "Subsonic API".to_string(),
            Value::Bool(flag("subsonic_enabled")),
        ),
        (
            "Library-only mode".to_string(),
            Value::Bool(flag("library_only")),
        ),
        ("Audio providers".to_string(), Value::String(providers)),
        (
            "Notifications".to_string(),
            Value::Bool(notifications.get("enabled").map(truthy).unwrap_or(false)),
        ),
        (
            "Notification channels on".to_string(),
            Value::String(channels_on),
        ),
    ]
}

// ── The report ──────────────────────────────────────────────────────────

/// The report's heading (`_HEADER`), verbatim.
const HEADER: &str = "\
# Downtify diagnostics

Made {made}.

Attach this file to a GitHub issue, or give it to an AI chat, to help
find what went wrong.

Passwords, API keys, tokens, webhook links, cookies and email addresses
were removed. Server addresses, user names, folder paths and song names
were kept. Please check it before posting it anywhere public.
";

/// `- name: value` lines, one per fact (`_facts`).
fn facts(facts: &[(String, Value)]) -> String {
    facts
        .iter()
        .map(|(name, value)| format!("- {name}: {}", display(value)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A pretty, key-sorted JSON block (`_json`).
fn json_block(data: &Value) -> String {
    let text = serde_json::to_string_pretty(data).unwrap_or_else(|_| "null".to_string());
    format!("````json\n{text}\n````")
}

/// The whole diagnostics file, secrets removed (`build_report`).
#[allow(clippy::too_many_arguments)]
pub fn build_report(
    settings: &Map<String, Value>,
    notifications: &Map<String, Value>,
    env: &BTreeMap<String, String>,
    data_dir: &Path,
    download_dir: &Path,
    system: &[(String, Value)],
    extra_secrets: &[String],
    extra_features: &[(String, Value)],
    now: DateTime<Utc>,
) -> String {
    let made = now.format("%Y-%m-%d %H:%M UTC").to_string();
    let tail = read_log_tail(data_dir, LOG_TAIL_BYTES);
    let logs = match tail {
        Some(tail) => format!("````text\n{}\n````", tail.trim_end_matches('\n')),
        None => format!(
            "No log file yet. Logs are kept from this version on, in {}.",
            log::log_file_path(data_dir)
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        ),
    };
    // `download_dir` is in *system* already; the parameter is kept for symmetry
    // with it, exactly like the Python `del download_dir`.
    let _ = download_dir;

    // Merge the extra features over the base ones the way the Python
    // `{**features, **extra_features}` does: an existing key keeps its place.
    let mut merged = features(settings, notifications);
    for (name, value) in extra_features {
        match merged.iter_mut().find(|(key, _)| key == name) {
            Some(slot) => slot.1 = value.clone(),
            None => merged.push((name.clone(), value.clone())),
        }
    }

    let env_facts: Vec<(String, Value)> = relevant_env(env)
        .into_iter()
        .map(|(name, value)| (name, Value::String(value)))
        .collect();
    let env_text = if env_facts.is_empty() {
        "- (none set)".to_string()
    } else {
        facts(&env_facts)
    };

    let parts = [
        HEADER.replace("{made}", &made),
        format!("## System\n\n{}", facts(system)),
        format!("## Features\n\n{}", facts(&merged)),
        format!(
            "## Settings\n\n{}",
            json_block(&scrub_mapping(&Value::Object(settings.clone()), None))
        ),
        format!(
            "## Notifications\n\n{}",
            json_block(&scrub_mapping(&Value::Object(notifications.clone()), None))
        ),
        format!("## Environment\n\n{env_text}"),
        format!("## Recent log lines (newest at the bottom)\n\n{logs}"),
    ];
    let text = format!("{}\n", parts.join("\n\n"));

    // Last: every pattern and every live secret over the whole file.
    let mut secrets = live_secrets(settings, notifications, env);
    secrets.extend(
        extra_secrets
            .iter()
            .map(|secret| secret.trim().to_string())
            .filter(|secret| !secret.is_empty() && secret.chars().count() >= MIN_LIVE_SECRET),
    );
    scrub_text(&text, &secrets)
}

/// The download file's name for `now` (`filename`).
pub fn filename(now: DateTime<Utc>) -> String {
    now.format("downtify-diagnostics-%Y%m%d-%H%M%S.txt")
        .to_string()
}

/// The whole process environment (`current_env`).
pub fn current_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings_with_secrets() -> Map<String, Value> {
        let value = json!({
            "slskd": {
                "enabled": true,
                "base_url": "http://192.168.0.5:5030",
                "api_key": "SLSKDKEY123"
            },
            "navidrome": {
                "url": "http://192.168.0.5:4533",
                "username": "alice",
                "password": "NDPASS999",
                "admin_password": "ADMINPW77",
                "admin_username": ""
            }
        });
        value.as_object().cloned().unwrap()
    }

    fn empty_secrets() -> Map<String, Value> {
        let value = json!({
            "slskd": { "enabled": true, "base_url": "http://host:5030", "api_key": "" },
            "navidrome": { "url": "http://host:4533", "password": "" }
        });
        value.as_object().cloned().unwrap()
    }

    fn notifications_fixture() -> Map<String, Value> {
        let value = json!({
            "enabled": false,
            "channels": {
                "discord": {
                    "enabled": true,
                    "webhook_url": "https://discord.com/api/webhooks/1234/HOOKSECRET",
                    "bot_token": "BOTTOKEN0001",
                    "events": ["download"]
                },
                "ntfy": { "token": "NTFYTOKEN01", "topic": "", "server": "https://ntfy.sh" },
                "gotify": { "token": "GOTIFYTOKEN1" },
                "webhook": { "url": "https://hooks.example/abc?k=PRIVATEHOOK" }
            }
        });
        value.as_object().cloned().unwrap()
    }

    fn get(value: &Value, path: &[&str]) -> Value {
        let mut node = value;
        for key in path {
            node = &node[key];
        }
        node.clone()
    }

    #[test]
    fn settings_secrets_are_removed_but_hosts_kept() {
        let out = scrub_mapping(&Value::Object(settings_with_secrets()), None);
        assert_eq!(get(&out, &["slskd", "api_key"]), json!(REMOVED));
        assert_eq!(get(&out, &["navidrome", "password"]), json!(REMOVED));
        assert_eq!(get(&out, &["navidrome", "admin_password"]), json!(REMOVED));
        assert_eq!(get(&out, &["navidrome", "username"]), json!("alice"));
        assert_eq!(
            get(&out, &["navidrome", "url"]),
            json!("http://192.168.0.5:4533")
        );
        assert_eq!(
            get(&out, &["slskd", "base_url"]),
            json!("http://192.168.0.5:5030")
        );
        assert_eq!(get(&out, &["navidrome", "admin_username"]), json!(""));
    }

    #[test]
    fn an_empty_secret_stays_empty() {
        let out = scrub_mapping(&Value::Object(empty_secrets()), None);
        assert_eq!(get(&out, &["slskd", "api_key"]), json!(""));
        assert_eq!(get(&out, &["navidrome", "password"]), json!(""));
    }

    #[test]
    fn notification_secrets_are_removed() {
        let out = scrub_mapping(&Value::Object(notifications_fixture()), None);
        assert_eq!(
            get(&out, &["channels", "discord", "webhook_url"]),
            json!(REMOVED)
        );
        assert_eq!(
            get(&out, &["channels", "discord", "bot_token"]),
            json!(REMOVED)
        );
        assert_eq!(get(&out, &["channels", "ntfy", "token"]), json!(REMOVED));
        assert_eq!(get(&out, &["channels", "gotify", "token"]), json!(REMOVED));
        assert_eq!(get(&out, &["channels", "webhook", "url"]), json!(REMOVED));
        assert_eq!(get(&out, &["channels", "discord", "enabled"]), json!(true));
        assert_eq!(
            get(&out, &["channels", "discord", "events"]),
            json!(["download"])
        );
    }

    #[test]
    fn an_ntfy_topic_is_a_secret_but_its_server_is_not() {
        let mut cfg = notifications_fixture();
        assert_eq!(
            get(&Value::Object(cfg.clone()), &["channels", "ntfy", "topic"]),
            json!("")
        );
        cfg.get_mut("channels")
            .and_then(Value::as_object_mut)
            .and_then(|c| c.get_mut("ntfy"))
            .and_then(Value::as_object_mut)
            .unwrap()
            .insert("topic".to_string(), json!("my-private-topic"));
        let out = scrub_mapping(&Value::Object(cfg), None);
        assert_eq!(get(&out, &["channels", "ntfy", "topic"]), json!(REMOVED));
        assert_eq!(
            get(&out, &["channels", "ntfy", "server"]),
            json!("https://ntfy.sh")
        );
    }

    #[test]
    fn an_email_is_removed() {
        let text = scrub_text("signed in as someone@example.com today", &[]);
        assert!(!text.contains("someone@example.com"));
        assert!(text.contains("signed in as"));
    }

    #[test]
    fn a_discord_webhook_link_is_removed() {
        let text = scrub_text(
            "POST https://discord.com/api/webhooks/987/SECRETPART failed",
            &[],
        );
        assert!(!text.contains("SECRETPART"));
        assert!(!text.contains("987"));
        assert!(text.contains("failed"));
    }

    #[test]
    fn a_bearer_token_is_removed() {
        let text = scrub_text("Authorization: Bearer eyJabc.def.ghi", &[]);
        assert!(!text.contains("eyJabc"));
    }

    #[test]
    fn url_credentials_are_removed_but_hosts_kept() {
        let text = scrub_text(
            "proxy http://user:pw1234@proxy.lan:8080 \
             db postgresql://dt:dbpass99@db:5432/downtify",
            &[],
        );
        assert!(!text.contains("pw1234"));
        assert!(!text.contains("dbpass99"));
        assert!(text.contains("proxy.lan:8080"));
        assert!(text.contains("db:5432/downtify"));
    }

    #[test]
    fn key_value_pairs_are_removed() {
        let text = scrub_text(
            "slskd answered api_key=abcdef123 and token: zzz999yyy, path=/music/Artist",
            &[],
        );
        assert!(!text.contains("abcdef123"));
        assert!(!text.contains("zzz999yyy"));
        assert!(text.contains("api_key="));
        assert!(text.contains("path=/music/Artist"));
    }

    #[test]
    fn query_secrets_are_removed() {
        let text = scrub_text("GET /a?apikey=SECRETQ&name=Song", &[]);
        assert!(!text.contains("SECRETQ"));
        assert!(text.contains("name=Song"));
    }

    #[test]
    fn a_live_secret_in_a_log_line_is_removed() {
        let secrets = live_secrets(&settings_with_secrets(), &Map::new(), &BTreeMap::new());
        let text = scrub_text(
            "slskd said: invalid key SLSKDKEY123 for user alice",
            &secrets,
        );
        assert!(!text.contains("SLSKDKEY123"));
        assert!(text.contains("alice"));
    }

    #[test]
    fn a_short_secret_is_not_replaced_everywhere() {
        let mut settings = settings_with_secrets();
        settings
            .get_mut("navidrome")
            .and_then(Value::as_object_mut)
            .unwrap()
            .insert("password".to_string(), json!("abc"));
        let secrets = live_secrets(&settings, &Map::new(), &BTreeMap::new());
        assert!(!secrets.iter().any(|s| s == "abc"));
        assert!(scrub_text("track abc.mp3", &secrets).contains("abc"));
    }

    #[test]
    fn live_secrets_include_the_environment() {
        let env: BTreeMap<String, String> = [
            ("POSTGRES_PASSWORD".to_string(), "PGPASS1234".to_string()),
            ("HOST".to_string(), "0.0.0.0".to_string()),
        ]
        .into_iter()
        .collect();
        let secrets = live_secrets(&Map::new(), &Map::new(), &env);
        assert!(secrets.iter().any(|s| s == "PGPASS1234"));
        assert!(!secrets.iter().any(|s| s == "0.0.0.0"));
    }

    #[test]
    fn only_relevant_environment_names_are_shown() {
        let env: BTreeMap<String, String> = [
            ("HOME".to_string(), "/root".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
            (
                "DOWNTIFY_PROXY".to_string(),
                "http://u:proxypw@proxy:3128".to_string(),
            ),
            ("DATABASE_DIR".to_string(), "/data".to_string()),
            ("TZ".to_string(), "America/New_York".to_string()),
            ("POSTGRES_PASSWORD".to_string(), "PGPASS1234".to_string()),
            ("POSTGRES_HOST".to_string(), "db".to_string()),
            (
                "DATABASE_URL".to_string(),
                "postgresql://dt:dbpass99@db/downtify".to_string(),
            ),
            (
                "DOWNTIFY_YT_PO_TOKEN".to_string(),
                "POTOKEN12345".to_string(),
            ),
        ]
        .into_iter()
        .collect();
        let out: BTreeMap<String, String> = relevant_env(&env).into_iter().collect();
        assert!(!out.contains_key("HOME"));
        assert!(!out.contains_key("PATH"));
        assert_eq!(out["DATABASE_DIR"], "/data");
        assert_eq!(out["TZ"], "America/New_York");
        assert_eq!(out["POSTGRES_HOST"], "db");
        assert_eq!(out["POSTGRES_PASSWORD"], REMOVED);
        assert_eq!(out["DOWNTIFY_YT_PO_TOKEN"], REMOVED);
        assert!(!out["DATABASE_URL"].contains("dbpass99"));
        assert!(out["DATABASE_URL"].contains("db/downtify"));
        assert!(!out["DOWNTIFY_PROXY"].contains("proxypw"));
    }

    fn report(data_dir: &Path) -> String {
        build_report(
            &settings_with_secrets(),
            &notifications_fixture(),
            &BTreeMap::new(),
            data_dir,
            data_dir,
            &[("Downtify".to_string(), json!("3.15.0"))],
            &[],
            &[],
            DateTime::from_timestamp(1_774_000_000, 0).unwrap(),
        )
    }

    #[test]
    fn a_report_without_a_log_file_says_so() {
        let dir = temp_dir("no-log");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(report(&dir).contains("No log file yet"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_report_has_no_seeded_secrets() {
        let dir = temp_dir("secrets");
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("downtify.log"),
            "ERROR slskd 401 with key SLSKDKEY123\nnavidrome login NDPASS999 failed for alice\n",
        )
        .unwrap();

        let env: BTreeMap<String, String> =
            [("POSTGRES_PASSWORD".to_string(), "PGPASS1234".to_string())]
                .into_iter()
                .collect();
        let text = build_report(
            &settings_with_secrets(),
            &notifications_fixture(),
            &env,
            &dir,
            &dir,
            &[],
            &[],
            &[],
            DateTime::from_timestamp(1_774_000_000, 0).unwrap(),
        );
        for secret in [
            "SLSKDKEY123",
            "NDPASS999",
            "ADMINPW77",
            "HOOKSECRET",
            "BOTTOKEN0001",
            "NTFYTOKEN01",
            "GOTIFYTOKEN1",
            "PRIVATEHOOK",
            "PGPASS1234",
        ] {
            assert!(!text.contains(secret), "leaked {secret}");
        }
        assert!(text.contains("navidrome login"));
        assert!(text.contains("alice"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_report_sections_are_in_order() {
        let dir = temp_dir("sections");
        std::fs::create_dir_all(&dir).unwrap();
        let text = report(&dir);
        let headings = [
            "## System",
            "## Features",
            "## Settings",
            "## Notifications",
            "## Environment",
            "## Recent log lines",
        ];
        let positions: Vec<usize> = headings
            .iter()
            .map(|h| text.find(h).expect("heading present"))
            .collect();
        let mut sorted = positions.clone();
        sorted.sort_unstable();
        assert_eq!(positions, sorted);
        let head = text[..positions[0]].to_lowercase();
        assert!(head.contains("check"));
        assert!(head.contains("removed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extra_secrets_and_features_reach_the_report() {
        let dir = temp_dir("extra");
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("downtify.log"),
            "acoustid said ACOUSTIDKEY42 bad\n",
        )
        .unwrap();

        let text = build_report(
            &settings_with_secrets(),
            &notifications_fixture(),
            &BTreeMap::new(),
            &dir,
            &dir,
            &[],
            &["ACOUSTIDKEY42".to_string()],
            &[("YouTube cookies loaded".to_string(), json!(true))],
            DateTime::from_timestamp(1_774_000_000, 0).unwrap(),
        );
        assert!(!text.contains("ACOUSTIDKEY42"));
        assert!(text.contains("- YouTube cookies loaded: True"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tail_spans_the_rotated_file() {
        let dir = temp_dir("rotate");
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let older: String = (0..50).map(|i| format!("old line {i}\n")).collect();
        std::fs::write(logs.join("downtify.2026-12-06_10-00-00_000000.log"), older).unwrap();
        let newer: String = (0..5).map(|i| format!("new line {i}\n")).collect();
        std::fs::write(logs.join("downtify.log"), newer).unwrap();

        let tail = read_log_tail(&dir, 200).expect("a tail");
        assert!(tail.ends_with("new line 4\n"));
        assert!(tail.contains("old line 49"));
        assert!(!tail.contains("old line 0\n"));
        assert!(tail.starts_with("old line"));
        assert!(tail.len() <= 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_filename_is_stamped() {
        // The same instant the Python suite uses (`datetime(2026, 12, 7, 9, 5, 3)`).
        let now = DateTime::from_timestamp(1_796_634_303, 0).unwrap();
        assert_eq!(filename(now), "downtify-diagnostics-20261207-090503.txt");
    }

    #[test]
    fn subsonic_url_credentials_are_removed() {
        let text = scrub_text(
            "ping failed http://nas:4533/rest/ping.view?u=alice&t=5f4dcc3b5aa7\
             &s=abc123&v=1.16.1&c=Downtify err=timeout\n\
             GET /rest/getSong?u=alice&p=enc:73656372657432&v=1.16.1&id=7\n\
             search ?s=queen&q=x",
            &[],
        );
        assert!(!text.contains("5f4dcc3b5aa7"));
        assert!(!text.contains("abc123"));
        assert!(!text.contains("73656372657432"));
        assert!(text.contains("u=alice"));
        assert!(text.contains("id=7"));
        assert!(text.contains("?s=queen"));
    }

    #[test]
    fn a_live_secret_is_removed_before_the_patterns_change_it() {
        let secret = "pw&token=abc12345".to_string();
        let text = scrub_text(&format!("login with {secret} failed"), &[secret]);
        assert!(!text.contains("pw&"));
        assert!(!text.contains("abc12345"));
    }

    #[test]
    fn authorization_schemes_are_removed() {
        for scheme in ["Bot", "Token", "Bearer", "Basic"] {
            let text = scrub_text(
                &format!("Authorization: {scheme} MTAxNzE2.abc-DEF_123"),
                &[],
            );
            assert!(!text.contains("MTAxNzE2"), "{scheme}");
            assert!(text.contains(scheme), "{scheme}");
        }
    }

    #[test]
    fn a_common_word_password_keeps_the_word_elsewhere() {
        let secrets = vec!["downtify".to_string()];
        let text = scrub_text(
            "INFO | downtify.web.app - started in /data/downtify/logs\n\
             navidrome login with password downtify failed\n\
             GET /rest/ping?u=bob&x=downtify&v=1\n\
             the password was downtify.",
            &secrets,
        );
        assert!(text.contains("downtify.web.app"));
        assert!(text.contains("/data/downtify/logs"));
        assert!(!text.contains("password downtify failed"));
        assert!(!text.contains("x=downtify&"));
        assert!(!text.contains("was downtify."));
    }

    #[test]
    fn a_password_with_digits_is_removed_everywhere() {
        let text = scrub_text("path /music/Hunter2pass/x", &["Hunter2pass".to_string()]);
        assert!(!text.contains("Hunter2pass"));
    }

    #[test]
    fn a_user_at_host_without_a_password_keeps_the_host() {
        let text = scrub_text(
            "proxy http://alice@nas.example.com:3128 mail bob@example.com",
            &[],
        );
        assert!(text.contains("http://alice@nas.example.com:3128"));
        assert!(!text.contains("bob@example.com"));
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "downtify-diagnostics-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
    }
}
