//! Notifications: the shared vocabulary of the task/event channels.
//!
//! Ports the top of `downtify/integrations/notifications.py` — the settings
//! (`effective`, `merge_update`, `public`, `configured`), the task and event
//! names, the [`Message`]/[`Task`] types, the text helpers
//! (`progress_bar`, `task_message`, `batch_message`, `plain_text`,
//! `discord_embed`) and the four channels. Off until an admin turns it on;
//! the settings live in `notifications.json` beside `settings.json`, never in
//! a backup, and never carry their secrets back to the page.
//!
//! Still to come: the Discord bot (`discord_bot.py`). The [`Dispatcher`] loop
//! is here; `routes/notifications.rs` loads the settings and runs it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// The settings file's name (`FILE_NAME`).
pub const FILE_NAME: &str = "notifications.json";

/// The long jobs a channel can follow (`TASKS`).
pub const TASKS: [&str; 9] = [
    "doctor",
    "upgrade",
    "ratings",
    "wanted",
    "backup",
    "loudness",
    "low_bitrate",
    "youtube_upgrade",
    "covers",
];

/// Tasks added after channels were first saved (`_ADDED_TASKS`). A saved
/// channel that never saw one follows it, like the tasks it was saved with.
pub const ADDED_TASKS: [&str; 4] = ["loudness", "low_bitrate", "youtube_upgrade", "covers"];

/// What a channel hears about a task (`PHASES`).
pub const PHASES: [&str; 4] = ["start", "progress", "finish", "fail"];

/// One-off events (`EVENTS`).
pub const EVENTS: [&str; 13] = [
    "download_failed",
    "download_done",
    "new_releases",
    "watch_done",
    "spotify_companion",
    "slskd_outage",
    "ytdlp",
    "youtube_cookies",
    "watch_failing",
    "disk_space",
    "spotify",
    "memory",
    "maintenance",
];

/// Events added after channels were first saved (`_ADDED_EVENTS`).
pub const ADDED_EVENTS: [&str; 8] = [
    "slskd_outage",
    "ytdlp",
    "youtube_cookies",
    "watch_failing",
    "disk_space",
    "spotify",
    "memory",
    "maintenance",
];

/// The channels a person can turn on (`CHANNELS`).
pub const CHANNELS: [&str; 4] = ["discord", "ntfy", "gotify", "webhook"];

/// Settings that are secrets: never sent back to the page (`SECRETS`).
pub fn secrets(name: &str) -> &'static [&'static str] {
    match name {
        "discord" => &["webhook_url", "bot_token"],
        "ntfy" => &["token"],
        "gotify" => &["token"],
        "webhook" => &["url"],
        _ => &[],
    }
}

/// The choices for `progress_seconds` (`PROGRESS_CHOICES`).
pub const PROGRESS_CHOICES: [i64; 4] = [30, 60, 300, 900];
pub const DEFAULT_PROGRESS_SECONDS: i64 = 60;
/// How long events of one kind are gathered into one message (`BATCH_SECONDS`).
pub const BATCH_SECONDS: f64 = 30.0;
/// Lines one grouped message lists (`BATCH_LINES`).
pub const BATCH_LINES: usize = 10;
/// Seconds between two readings of the task records (`POLL_SECONDS`).
pub const POLL_SECONDS: f64 = 3.0;
/// Seconds between two messages to one channel (`CHANNEL_GAP`).
pub const CHANNEL_GAP: f64 = 1.0;

const DEFAULT_EVENTS: [&str; 11] = [
    "download_failed",
    "new_releases",
    "spotify_companion",
    "slskd_outage",
    "ytdlp",
    "youtube_cookies",
    "watch_failing",
    "disk_space",
    "spotify",
    "memory",
    "maintenance",
];
const DEFAULT_PHASES: [&str; 3] = ["start", "finish", "fail"];

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// `_channel_defaults`: the settings a fresh channel of `name` has.
pub fn channel_defaults(name: &str) -> Value {
    let phases: Vec<&str> = PHASES
        .iter()
        .copied()
        .filter(|p| DEFAULT_PHASES.contains(p) || (*p == "progress" && name == "discord"))
        .collect();
    let mut base = Map::new();
    base.insert("enabled".into(), Value::Bool(false));
    base.insert("tasks".into(), json!(TASKS));
    base.insert("phases".into(), json!(phases));
    base.insert("events".into(), json!(DEFAULT_EVENTS));
    base.insert("known_events".into(), json!(EVENTS));
    base.insert("known_tasks".into(), json!(TASKS));
    match name {
        "discord" => {
            base.insert("mode".into(), json!("webhook"));
            base.insert("webhook_url".into(), json!(""));
            base.insert("bot_token".into(), json!(""));
            base.insert("channel_id".into(), json!(""));
            base.insert("commands".into(), Value::Bool(true));
            base.insert("allowed_users".into(), json!(""));
        }
        "ntfy" => {
            base.insert("server".into(), json!("https://ntfy.sh"));
            base.insert("topic".into(), json!(""));
            base.insert("token".into(), json!(""));
        }
        "gotify" => {
            base.insert("server".into(), json!(""));
            base.insert("token".into(), json!(""));
        }
        "webhook" => {
            base.insert("url".into(), json!(""));
        }
        _ => {}
    }
    Value::Object(base)
}

/// `_text`: `str(value or '').strip()[:limit]`.
fn text(value: &Value, limit: usize) -> String {
    let s = match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    s.trim().chars().take(limit).collect()
}

fn text_default(value: &Value) -> String {
    text(value, 2000)
}

/// `_text` for a `&str` (`str(value or '').strip()[:limit]`).
fn clip(value: &str, limit: usize) -> String {
    value.trim().chars().take(limit).collect()
}

/// `_digits`: the text when it is all digits, else empty.
fn digits(value: &Value) -> String {
    let s = text(value, 40);
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
        s
    } else {
        String::new()
    }
}

/// `_user_ids`: the digit runs of the value, joined by spaces.
fn user_ids(value: &Value) -> String {
    let raw = text(value, 2000).replace(',', " ");
    let joined: Vec<&str> = raw
        .split_whitespace()
        .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        .collect();
    joined.join(" ").chars().take(1000).collect()
}

/// `_pick`: `values` kept in `allowed` order; `default` when it is not a list.
fn pick(values: Option<&Value>, allowed: &[&str], default: &[&str]) -> Vec<String> {
    match values {
        Some(Value::Array(items)) => {
            let have: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            allowed
                .iter()
                .filter(|a| have.contains(*a))
                .map(|a| (*a).to_string())
                .collect()
        }
        _ => default.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn str_list(value: Option<&Value>) -> Option<Vec<String>> {
    match value {
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        ),
        _ => None,
    }
}

/// `_events`: a saved channel's events, plus the default-on events it never
/// saw.
fn events_of(given: &Value, default: &[&str]) -> Vec<String> {
    let events = pick(given.get("events"), &EVENTS, default);
    if !matches!(given.get("events"), Some(Value::Array(_))) {
        return events;
    }
    let known: Vec<String> = match str_list(given.get("known_events")) {
        Some(known) => known,
        None => EVENTS
            .iter()
            .filter(|e| !ADDED_EVENTS.contains(e))
            .map(|e| (*e).to_string())
            .collect(),
    };
    let unseen: BTreeSet<&str> = default
        .iter()
        .copied()
        .filter(|d| !known.iter().any(|k| k == d))
        .collect();
    EVENTS
        .iter()
        .filter(|e| events.iter().any(|x| x == *e) || unseen.contains(*e))
        .map(|e| (*e).to_string())
        .collect()
}

/// `_tasks`: a saved channel's tasks, plus the tasks added since it was saved.
fn tasks_of(given: &Value, default: &[&str]) -> Vec<String> {
    let tasks = pick(given.get("tasks"), &TASKS, default);
    if !matches!(given.get("tasks"), Some(Value::Array(_))) {
        return tasks;
    }
    let known: Vec<String> = match str_list(given.get("known_tasks")) {
        Some(known) => known,
        None => TASKS
            .iter()
            .filter(|t| !ADDED_TASKS.contains(t))
            .map(|t| (*t).to_string())
            .collect(),
    };
    let unseen: BTreeSet<&str> = default
        .iter()
        .copied()
        .filter(|d| !known.iter().any(|k| k == d))
        .collect();
    TASKS
        .iter()
        .filter(|t| tasks.iter().any(|x| x == *t) || unseen.contains(*t))
        .map(|t| (*t).to_string())
        .collect()
}

fn is_true(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true)))
}

/// `effective`: a fresh, complete settings dict; unknown or bad values fall
/// back to their defaults.
pub fn effective(raw: &Value) -> Value {
    let empty = Map::new();
    let data = raw.as_object().unwrap_or(&empty);
    let seconds = data.get("progress_seconds").and_then(Value::as_i64);
    let mut out = Map::new();
    out.insert("enabled".into(), Value::Bool(is_true(data.get("enabled"))));
    out.insert(
        "progress_seconds".into(),
        json!(if seconds.is_some_and(|s| PROGRESS_CHOICES.contains(&s)) {
            seconds.unwrap()
        } else {
            DEFAULT_PROGRESS_SECONDS
        }),
    );
    let mut channels_out = Map::new();
    let channels = data.get("channels").and_then(Value::as_object);
    for name in CHANNELS {
        let given = channels
            .and_then(|c| c.get(name))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let given = Value::Object(given);
        let base = channel_defaults(name);
        let base_tasks: Vec<&str> = base["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let base_phases: Vec<&str> = base["phases"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let base_events: Vec<&str> = base["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let mut ch = Map::new();
        ch.insert("enabled".into(), Value::Bool(is_true(given.get("enabled"))));
        ch.insert("tasks".into(), json!(tasks_of(&given, &base_tasks)));
        ch.insert(
            "phases".into(),
            json!(pick(given.get("phases"), &PHASES, &base_phases)),
        );
        ch.insert("events".into(), json!(events_of(&given, &base_events)));
        ch.insert("known_events".into(), json!(EVENTS));
        ch.insert("known_tasks".into(), json!(TASKS));
        match name {
            "discord" => {
                let mode = given.get("mode").and_then(Value::as_str);
                ch.insert(
                    "mode".into(),
                    json!(match mode {
                        Some("bot") => "bot",
                        _ => "webhook",
                    }),
                );
                ch.insert(
                    "webhook_url".into(),
                    json!(text(given.get("webhook_url").unwrap_or(&Value::Null), 500)),
                );
                ch.insert(
                    "bot_token".into(),
                    json!(text(given.get("bot_token").unwrap_or(&Value::Null), 200)),
                );
                ch.insert(
                    "channel_id".into(),
                    json!(digits(given.get("channel_id").unwrap_or(&Value::Null))),
                );
                ch.insert(
                    "commands".into(),
                    Value::Bool(!matches!(given.get("commands"), Some(Value::Bool(false)))),
                );
                ch.insert(
                    "allowed_users".into(),
                    json!(user_ids(given.get("allowed_users").unwrap_or(&Value::Null))),
                );
            }
            "ntfy" => {
                let server = text(given.get("server").unwrap_or(&Value::Null), 500);
                let server = server.trim_end_matches('/').to_string();
                let server = if server.is_empty() {
                    "https://ntfy.sh".to_string()
                } else {
                    server
                };
                ch.insert("server".into(), json!(server));
                ch.insert(
                    "topic".into(),
                    json!(text(given.get("topic").unwrap_or(&Value::Null), 64)),
                );
                ch.insert(
                    "token".into(),
                    json!(text(given.get("token").unwrap_or(&Value::Null), 200)),
                );
            }
            "gotify" => {
                let server = text(given.get("server").unwrap_or(&Value::Null), 500);
                ch.insert("server".into(), json!(server.trim_end_matches('/')));
                ch.insert(
                    "token".into(),
                    json!(text(given.get("token").unwrap_or(&Value::Null), 200)),
                );
            }
            _ => {
                ch.insert(
                    "url".into(),
                    json!(text(given.get("url").unwrap_or(&Value::Null), 1000)),
                );
            }
        }
        channels_out.insert(name.to_string(), Value::Object(ch));
    }
    out.insert("channels".into(), Value::Object(channels_out));
    Value::Object(out)
}

/// `merge_update`: `current` with the page's `payload` applied. A secret left
/// empty keeps the saved one; `clear` lists `channel.field` secrets to remove.
pub fn merge_update(current: &Value, payload: &Value, clear: &[&str]) -> Value {
    let empty = Map::new();
    let data = payload.as_object().unwrap_or(&empty);
    let mut merged = current.clone();
    // The shapes are known: `current` came from `effective`.
    let root = merged.as_object_mut().expect("effective settings object");
    if let Some(enabled) = data.get("enabled") {
        root.insert("enabled".into(), enabled.clone());
    }
    if let Some(seconds) = data.get("progress_seconds") {
        root.insert("progress_seconds".into(), seconds.clone());
    }
    let given = data.get("channels").and_then(Value::as_object);
    if let Some(channels) = root.get_mut("channels").and_then(Value::as_object_mut) {
        for name in CHANNELS {
            let Some(ch) = given.and_then(|c| c.get(name)).and_then(Value::as_object) else {
                continue;
            };
            if let Some(target) = channels.get_mut(name).and_then(Value::as_object_mut) {
                for (key, value) in ch {
                    if secrets(name).contains(&key.as_str()) && text_default(value).is_empty() {
                        continue;
                    }
                    target.insert(key.clone(), value.clone());
                }
            }
        }
        for item in clear {
            let (name, _, key) = split_once_dot(item);
            if secrets(name).contains(&key)
                && let Some(target) = channels.get_mut(name).and_then(Value::as_object_mut)
            {
                target.insert(key.to_string(), json!(""));
            }
        }
    }
    effective(&merged)
}

/// `str.partition('.')` for the `clear` entries.
fn split_once_dot(item: &str) -> (&str, &str, &str) {
    match item.split_once('.') {
        Some((name, key)) => (name, ".", key),
        None => (item, "", ""),
    }
}

/// `public`: `cfg` as the page sees it; each secret replaced by `<key>_set`.
pub fn public(cfg: &Value) -> Value {
    let mut out = cfg.clone();
    if let Some(channels) = out.get_mut("channels").and_then(Value::as_object_mut) {
        for name in CHANNELS {
            if let Some(ch) = channels.get_mut(name).and_then(Value::as_object_mut) {
                for key in secrets(name) {
                    let set = ch.remove(*key).map(|v| truthy(&v)).unwrap_or(false);
                    ch.insert(format!("{key}_set"), Value::Bool(set));
                }
            }
        }
    }
    out
}

/// Python truthiness for the secret values (`bool(value)`).
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `configured`: whether channel `name` has what it needs to send.
pub fn configured(name: &str, ch: &Value) -> bool {
    match name {
        "discord" => {
            if ch.get("mode").and_then(Value::as_str) == Some("bot") {
                return truthy(ch.get("bot_token").unwrap_or(&Value::Null))
                    && truthy(ch.get("channel_id").unwrap_or(&Value::Null));
            }
            ch.get("webhook_url")
                .and_then(Value::as_str)
                .is_some_and(|u| u.starts_with("https://"))
        }
        "ntfy" => truthy(ch.get("topic").unwrap_or(&Value::Null)),
        "gotify" => {
            truthy(ch.get("server").unwrap_or(&Value::Null))
                && truthy(ch.get("token").unwrap_or(&Value::Null))
        }
        _ => ch
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://")),
    }
}

/// `wants_task`.
pub fn wants_task(ch: &Value, kind: &str, phase: &str) -> bool {
    let has = |field: &str, needle: &str| {
        ch.get(field)
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(needle)))
    };
    has("tasks", kind) && has("phases", phase)
}

/// `wants_event`.
pub fn wants_event(ch: &Value, event: &str) -> bool {
    ch.get("events")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(event)))
}

/// The channels that are on and can send (`Dispatcher.channels`); none while
/// off.
pub fn channels(cfg: &Value) -> Vec<(String, Value)> {
    if !is_true(cfg.get("enabled")) {
        return Vec::new();
    }
    let Some(map) = cfg.get("channels").and_then(Value::as_object) else {
        return Vec::new();
    };
    CHANNELS
        .iter()
        .filter_map(|name| {
            let ch = map.get(*name)?;
            if is_true(ch.get("enabled")) && configured(name, ch) {
                Some(((*name).to_string(), ch.clone()))
            } else {
                None
            }
        })
        .collect()
}

/// `load`: the settings file, made complete; unreadable means off.
pub fn load(path: &Path) -> Value {
    let raw = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    effective(&raw)
}

/// `save`: write `cfg` atomically, readable by the owner only.
pub fn save(path: &Path, cfg: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| FILE_NAME.to_string());
    let tmp = path.with_file_name(format!("{name}.tmp"));
    let text = serde_json::to_string_pretty(cfg).unwrap_or_else(|_| "{}".to_string());
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// `LEVELS`.
pub const LEVELS: [&str; 4] = ["info", "success", "warning", "error"];

/// One message; each channel renders it its own way (`Message`).
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub title: String,
    pub text: String,
    pub level: String,
    pub fields: Vec<(String, String)>,
    /// `(done, total)` for a progress bar.
    pub progress: Option<(i64, i64)>,
    /// The event or task kind, for the webhook's JSON.
    pub event: String,
}

impl Message {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            text: String::new(),
            level: "info".into(),
            fields: Vec::new(),
            progress: None,
            event: String::new(),
        }
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    pub fn with_level(mut self, level: impl Into<String>) -> Self {
        self.level = level.into();
        self
    }

    pub fn with_fields(mut self, fields: Vec<(String, String)>) -> Self {
        self.fields = fields;
        self
    }

    pub fn with_progress(mut self, progress: (i64, i64)) -> Self {
        self.progress = Some(progress);
        self
    }

    pub fn with_event(mut self, event: impl Into<String>) -> Self {
        self.event = event.into();
        self
    }
}

/// The thousands separators Python's `{n:,}` adds.
fn commas(n: i64) -> String {
    let negative = n < 0;
    let digits = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if negative { format!("-{out}") } else { out }
}

/// `round`: Python rounds half to even.
fn round_half_even(x: f64) -> i64 {
    let floor = x.floor();
    let frac = x - floor;
    if frac == 0.5 {
        let f = floor as i64;
        if f % 2 == 0 { f } else { f + 1 }
    } else {
        x.round() as i64
    }
}

/// `progress_bar`: `▓▓▓░░░ 25% (1/4)`; just the count while the total is
/// unknown.
pub fn progress_bar(done: i64, total: i64, width: usize) -> String {
    let done = done.max(0);
    let total = total.max(0);
    if total <= 0 {
        return if done > 0 {
            done.to_string()
        } else {
            "…".to_string()
        };
    }
    let share = (done as f64 / total as f64).min(1.0);
    let filled = round_half_even(share * width as f64) as usize;
    let bar: String = "▓".repeat(filled) + &"░".repeat(width.saturating_sub(filled));
    format!(
        "{bar} {}% ({}/{})",
        round_half_even(share * 100.0),
        commas(done),
        commas(total)
    )
}

const STATE_TEXT: [(&str, &str, &str); 4] = [
    ("running", "Running", "info"),
    ("done", "Finished", "success"),
    ("stopped", "Stopped", "warning"),
    ("failed", "Failed", "error"),
];

/// One reading of a long job (`Task`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Task {
    /// Unique per run (a new run is a new task).
    pub key: String,
    pub kind: String,
    pub title: String,
    /// `running`, `done`, `stopped` or `failed`.
    pub state: String,
    pub done: i64,
    pub total: i64,
    pub step: String,
    pub summary: Vec<(String, String)>,
    pub error: String,
    /// The job's own key for `step`.
    pub step_key: String,
}

impl Task {
    /// The task as a page's reading has it: the dataclass' fields, in the
    /// order Python's `dataclasses.asdict` writes them.
    pub fn to_value(&self) -> Value {
        json!({
            "key": self.key,
            "kind": self.kind,
            "title": self.title,
            "state": self.state,
            "done": self.done,
            "total": self.total,
            "step": self.step,
            "summary": self.summary,
            "error": self.error,
            "step_key": self.step_key,
        })
    }
}

/// A reading of the task sources: the tasks, and the task kinds whose source
/// failed to answer (`TaskList`).
#[derive(Debug, Clone, Default)]
pub struct TaskList {
    pub tasks: Vec<Task>,
    pub failed_kinds: BTreeSet<String>,
}

/// `failed_kinds`: the task kinds a reading could not see.
pub fn failed_kinds(tasks: &TaskList) -> BTreeSet<String> {
    tasks.failed_kinds.clone()
}

/// `task_message`: the message for `task` at `phase`.
pub fn task_message(task: &Task, phase: &str) -> Message {
    let (mut word, level) = STATE_TEXT
        .iter()
        .find(|(state, _, _)| *state == task.state)
        .map(|(_, word, level)| (*word, *level))
        .unwrap_or(("Running", "info"));
    if phase == "start" {
        word = "Started";
    }
    let level = if phase == "start" { "info" } else { level };
    let mut lines: Vec<String> = Vec::new();
    if task.state == "running" || phase == "progress" {
        lines.push(progress_bar(task.done, task.total, 12));
        if !task.step.is_empty() {
            lines.push(task.step.clone());
        }
    }
    if !task.error.is_empty() {
        lines.push(task.error.clone());
    }
    Message {
        title: format!("{}: {}", task.title, word.to_lowercase()),
        text: lines.join("\n"),
        level: level.to_string(),
        fields: if phase == "start" {
            Vec::new()
        } else {
            task.summary.clone()
        },
        progress: if task.state == "running" {
            Some((task.done, task.total))
        } else {
            None
        },
        event: task.kind.clone(),
    }
}

const EVENT_TEXT: [(&str, &str, &str, &str); 12] = [
    (
        "download_failed",
        "Download failed",
        "{n} downloads failed",
        "error",
    ),
    (
        "download_done",
        "Downloaded",
        "{n} songs downloaded",
        "success",
    ),
    (
        "new_releases",
        "New releases",
        "New releases from {n} watches",
        "info",
    ),
    (
        "watch_done",
        "Watch downloads",
        "{n} watches downloaded songs",
        "info",
    ),
    (
        "spotify_companion",
        "Spotify companion",
        "Spotify companion: {n} changes",
        "warning",
    ),
    ("slskd_outage", "slskd", "slskd: {n} changes", "warning"),
    ("ytdlp", "yt-dlp", "yt-dlp: {n} changes", "warning"),
    (
        "youtube_cookies",
        "YouTube cookies",
        "YouTube cookies: {n} changes",
        "warning",
    ),
    ("watch_failing", "Watch", "Watches: {n} changes", "warning"),
    (
        "disk_space",
        "Disk space",
        "Disk space: {n} changes",
        "warning",
    ),
    ("spotify", "Spotify", "Spotify: {n} changes", "warning"),
    ("memory", "Memory", "Memory: {n} changes", "warning"),
];

/// `batch_message`: one message for `items` of the same `event`.
pub fn batch_message(event: &str, items: &[(String, String)]) -> Message {
    let (one, many, level) = EVENT_TEXT
        .iter()
        .find(|(name, _, _, _)| *name == event)
        .map(|(_, one, many, level)| (*one, *many, *level))
        .unwrap_or((event, "{n} events", "info"));
    if items.len() == 1 {
        let (title, text) = &items[0];
        return Message::new(format!("{one}: {title}"))
            .with_text(text.clone())
            .with_level(level)
            .with_event(event);
    }
    let mut lines: Vec<String> = items
        .iter()
        .take(BATCH_LINES)
        .map(|(title, text)| {
            if text.is_empty() {
                format!("• {title}")
            } else {
                format!("• {title} - {text}")
            }
        })
        .collect();
    if items.len() > BATCH_LINES {
        lines.push(format!("… and {} more", items.len() - BATCH_LINES));
    }
    Message::new(many.replace("{n}", &items.len().to_string()))
        .with_text(lines.join("\n"))
        .with_level(level)
        .with_event(event)
}

/// `plain_text`.
pub fn plain_text(msg: &Message) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !msg.text.is_empty() {
        lines.push(msg.text.clone());
    }
    lines.extend(msg.fields.iter().map(|(k, v)| format!("{k}: {v}")));
    let joined = lines.join("\n");
    if joined.is_empty() {
        msg.title.clone()
    } else {
        joined
    }
}

const DISCORD_COLOURS: [(&str, i64); 4] = [
    ("info", 0x5865F2),
    ("success", 0x1DB954),
    ("warning", 0xF0B232),
    ("error", 0xED4245),
];

/// `discord_embed`.
pub fn discord_embed(msg: &Message) -> Value {
    let color = DISCORD_COLOURS
        .iter()
        .find(|(level, _)| *level == msg.level)
        .map(|(_, c)| *c)
        .unwrap_or(0x5865F2);
    let mut embed = Map::new();
    embed.insert("title".into(), json!(truncate(&msg.title, 256)));
    embed.insert("color".into(), json!(color));
    embed.insert("footer".into(), json!({ "text": "Downtify" }));
    embed.insert("timestamp".into(), json!(chrono::Utc::now().to_rfc3339()));
    if !msg.text.is_empty() {
        embed.insert("description".into(), json!(truncate(&msg.text, 4000)));
    }
    if !msg.fields.is_empty() {
        let fields: Vec<Value> = msg
            .fields
            .iter()
            .take(24)
            .map(|(k, v)| {
                let value = truncate(v, 1024);
                let value = if value.is_empty() {
                    "-".to_string()
                } else {
                    value
                };
                json!({ "name": truncate(k, 256), "value": value, "inline": true })
            })
            .collect();
        embed.insert("fields".into(), Value::Array(fields));
    }
    Value::Object(embed)
}

/// Python's `s[:limit]` (chars).
fn truncate(s: &str, limit: usize) -> String {
    s.chars().take(limit).collect()
}

// ---------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------

pub const DISCORD_API: &str = "https://discord.com/api/v10";
const NTFY_TAGS: [(&str, &str); 4] = [
    ("info", "information_source"),
    ("success", "white_check_mark"),
    ("warning", "warning"),
    ("error", "x"),
];
const PRIORITY: [(&str, i64); 4] = [("info", 3), ("success", 3), ("warning", 4), ("error", 4)];

/// A channel refused a message (`SendError`). The text never holds a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendError(pub String);

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SendError {}

/// One HTTP answer: its status and parsed JSON body (`RawResponse`). The
/// seam the channels talk to, so tests can record instead of dial out
/// (Python injects an `httpx.MockTransport` through `client_factory`).
pub struct RawResponse {
    pub status: u16,
    pub value: Value,
}

/// The boxed future every [`Http`] call returns.
pub type HttpFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<RawResponse, SendError>> + Send + 'static>,
>;

/// The HTTP bit the channels use. Production is [`ReqwestHttp`]; tests swap in
/// a recorder.
pub trait Http: Send + Sync {
    fn call(
        &self,
        method: reqwest::Method,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Value>,
    ) -> HttpFuture;
}

/// The real transport: a shared `reqwest` client.
pub struct ReqwestHttp {
    pub client: reqwest::Client,
}

impl ReqwestHttp {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
        }
    }
}

impl Default for ReqwestHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl Http for ReqwestHttp {
    fn call(
        &self,
        method: reqwest::Method,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Value>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RawResponse, SendError>> + Send + 'static>,
    > {
        let client = self.client.clone();
        Box::pin(async move {
            let mut req = client.request(method, &url);
            for (key, value) in headers {
                req = req.header(key, value);
            }
            if let Some(body) = body {
                req = req.json(&body);
            }
            let response = req.send().await.map_err(|e| {
                if e.is_timeout() {
                    SendError("the request timed out".to_string())
                } else {
                    SendError("Could not reach the channel".to_string())
                }
            })?;
            let status = response.status().as_u16();
            let value = response.json::<Value>().await.unwrap_or(Value::Null);
            Ok(RawResponse { status, value })
        })
    }
}

/// One HTTP call; a Discord 429 waits once for `retry_after` (`_request`).
async fn request(
    http: &dyn Http,
    channel: &str,
    method: reqwest::Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<Value>,
) -> Result<Value, SendError> {
    for attempt in 0..2 {
        let response = http
            .call(
                method.clone(),
                url.to_string(),
                headers.to_vec(),
                body.clone(),
            )
            .await
            .map_err(|e| SendError(e.0.replace("the channel", channel)))?;
        if response.status == 429 && attempt == 0 {
            let wait = response
                .value
                .get("retry_after")
                .and_then(Value::as_f64)
                .unwrap_or(1.0);
            tokio::time::sleep(Duration::from_secs_f64(wait.min(10.0))).await;
            continue;
        }
        if response.status >= 400 {
            return Err(SendError(format!(
                "{channel} answered HTTP {}",
                response.status
            )));
        }
        return Ok(response.value);
    }
    Err(SendError(format!("{channel} is rate limiting")))
}

/// A channel: sends a [`Message`]; editable ones can update it later
/// (`Channel`, as an enum so it is not a trait object).
#[derive(Debug, Clone)]
pub enum Channel {
    DiscordWebhook {
        webhook_url: String,
    },
    DiscordBot {
        bot_token: String,
        channel_id: String,
    },
    Ntfy {
        server: String,
        topic: String,
        token: String,
    },
    Gotify {
        server: String,
        token: String,
    },
    Webhook {
        url: String,
    },
}

fn get_str(ch: &Value, key: &str) -> String {
    ch.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `make_channel`.
pub fn make_channel(name: &str, ch: &Value) -> Channel {
    match name {
        "discord" => {
            if ch.get("mode").and_then(Value::as_str) == Some("bot") {
                Channel::DiscordBot {
                    bot_token: get_str(ch, "bot_token"),
                    channel_id: get_str(ch, "channel_id"),
                }
            } else {
                Channel::DiscordWebhook {
                    webhook_url: get_str(ch, "webhook_url"),
                }
            }
        }
        "ntfy" => Channel::Ntfy {
            server: get_str(ch, "server"),
            topic: get_str(ch, "topic"),
            token: get_str(ch, "token"),
        },
        "gotify" => Channel::Gotify {
            server: get_str(ch, "server"),
            token: get_str(ch, "token"),
        },
        _ => Channel::Webhook {
            url: get_str(ch, "url"),
        },
    }
}

impl Channel {
    /// `Channel.name`.
    pub fn name(&self) -> &'static str {
        match self {
            Channel::DiscordWebhook { .. } | Channel::DiscordBot { .. } => "discord",
            Channel::Ntfy { .. } => "ntfy",
            Channel::Gotify { .. } => "gotify",
            Channel::Webhook { .. } => "webhook",
        }
    }

    /// `Channel.editable`.
    pub fn editable(&self) -> bool {
        matches!(
            self,
            Channel::DiscordWebhook { .. } | Channel::DiscordBot { .. }
        )
    }

    fn ntfy_body(topic: &str, msg: &Message) -> Value {
        let tag = NTFY_TAGS
            .iter()
            .find(|(level, _)| *level == msg.level)
            .map(|(_, tag)| *tag)
            .unwrap_or("information_source");
        let priority = PRIORITY
            .iter()
            .find(|(level, _)| *level == msg.level)
            .map(|(_, p)| *p)
            .unwrap_or(3);
        json!({
            "topic": topic,
            "title": msg.title,
            "message": plain_text(msg),
            "tags": [tag],
            "priority": priority,
        })
    }

    /// `Channel.send`; the returned handle where the channel has one.
    pub async fn send(
        &self,
        client: &dyn Http,
        msg: &Message,
    ) -> Result<Option<String>, SendError> {
        match self {
            Channel::DiscordWebhook { webhook_url } => {
                let sent = request(
                    client,
                    "Discord",
                    reqwest::Method::POST,
                    webhook_url,
                    &[],
                    Some(json!({
                        "username": "Downtify",
                        "embeds": [discord_embed(msg)],
                    })),
                )
                .await?;
                Ok(sent
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string))
            }
            Channel::DiscordBot {
                bot_token,
                channel_id,
            } => {
                let sent = request(
                    client,
                    "Discord",
                    reqwest::Method::POST,
                    &format!("{DISCORD_API}/channels/{channel_id}/messages"),
                    &[("Authorization".into(), format!("Bot {bot_token}"))],
                    Some(json!({ "embeds": [discord_embed(msg)] })),
                )
                .await?;
                Ok(sent
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string))
            }
            Channel::Ntfy {
                server,
                topic,
                token,
            } => {
                let headers = if token.is_empty() {
                    Vec::new()
                } else {
                    vec![("Authorization".into(), format!("Bearer {token}"))]
                };
                request(
                    client,
                    "ntfy",
                    reqwest::Method::POST,
                    server,
                    &headers,
                    Some(Self::ntfy_body(topic, msg)),
                )
                .await?;
                Ok(None)
            }
            Channel::Gotify { server, token } => {
                request(
                    client,
                    "Gotify",
                    reqwest::Method::POST,
                    &format!("{server}/message"),
                    &[("X-Gotify-Key".into(), token.clone())],
                    Some(json!({
                        "title": msg.title,
                        "message": plain_text(msg),
                        "priority": if msg.level == "error" { 7 } else { 5 },
                    })),
                )
                .await?;
                Ok(None)
            }
            Channel::Webhook { url } => {
                let fields: Map<String, Value> = msg
                    .fields
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                request(
                    client,
                    "the webhook",
                    reqwest::Method::POST,
                    url,
                    &[],
                    Some(json!({
                        "source": "downtify",
                        "event": msg.event,
                        "level": msg.level,
                        "type": if msg.level == "error" { "failure" } else { msg.level.as_str() },
                        "title": msg.title,
                        "body": plain_text(msg),
                        "text": msg.text,
                        "fields": Value::Object(fields),
                        "progress": msg.progress.map(|(a, b)| json!([a, b])),
                    })),
                )
                .await?;
                Ok(None)
            }
        }
    }

    /// `Channel.edit`.
    pub async fn edit(
        &self,
        client: &dyn Http,
        handle: &str,
        msg: &Message,
    ) -> Result<(), SendError> {
        match self {
            Channel::DiscordWebhook { webhook_url } => request(
                client,
                "Discord",
                reqwest::Method::PATCH,
                &format!("{webhook_url}/messages/{handle}"),
                &[],
                Some(json!({ "embeds": [discord_embed(msg)] })),
            )
            .await
            .map(|_| ()),
            Channel::DiscordBot {
                bot_token,
                channel_id,
            } => request(
                client,
                "Discord",
                reqwest::Method::PATCH,
                &format!("{DISCORD_API}/channels/{channel_id}/messages/{handle}"),
                &[("Authorization".into(), format!("Bot {bot_token}"))],
                Some(json!({ "embeds": [discord_embed(msg)] })),
            )
            .await
            .map(|_| ()),
            _ => Err(SendError(format!("{} is not editable", self.name()))),
        }
    }

    /// `Channel.delete`.
    pub async fn delete(&self, client: &dyn Http, handle: &str) -> Result<(), SendError> {
        match self {
            Channel::DiscordWebhook { webhook_url } => request(
                client,
                "Discord",
                reqwest::Method::DELETE,
                &format!("{webhook_url}/messages/{handle}"),
                &[],
                None,
            )
            .await
            .map(|_| ()),
            Channel::DiscordBot {
                bot_token,
                channel_id,
            } => request(
                client,
                "Discord",
                reqwest::Method::DELETE,
                &format!("{DISCORD_API}/channels/{channel_id}/messages/{handle}"),
                &[("Authorization".into(), format!("Bot {bot_token}"))],
                None,
            )
            .await
            .map(|_| ()),
            _ => Err(SendError(format!("{} cannot delete", self.name()))),
        }
    }
}

// ---------------------------------------------------------------------------
// The dispatcher
// ---------------------------------------------------------------------------

/// A task source: a cheap reading of the jobs of one kind (`Source`).
pub type Source = Arc<dyn Fn() -> Vec<Task> + Send + Sync>;

/// A callback run when the settings change (`on_config` hook).
pub type ConfigHook = Arc<dyn Fn(&Value) + Send + Sync>;

/// A task's message on one channel (`_Live`).
#[derive(Debug, Clone, Default)]
struct Live {
    handle: Option<String>,
    sent_at: f64,
    quarter: i64,
}

/// What one channel should do for a task change.
enum Action {
    Progress(Option<String>),
    Start,
    End {
        announce: bool,
        handle: Option<String>,
    },
}

/// `_end_phase`.
fn end_phase(task: &Task) -> &'static str {
    if task.state == "failed" {
        "fail"
    } else {
        "finish"
    }
}

struct Inner {
    start: Instant,
    cfg: Value,
    sources: Vec<(String, Source)>,
    seen: HashMap<String, Task>,
    primed: bool,
    live: HashMap<(String, String), Live>,
    pending: HashMap<String, Vec<(String, String)>>,
    first_at: HashMap<String, f64>,
    last_send: HashMap<String, f64>,
    errors: HashMap<String, String>,
    extra_tasks: Vec<Task>,
}

/// Watches the task sources, gathers events and sends both (`Dispatcher`).
pub struct Dispatcher {
    inner: Mutex<Inner>,
    http: Arc<dyn Http>,
    on_config: Mutex<Vec<ConfigHook>>,
}

impl Dispatcher {
    pub fn new(http: Arc<dyn Http>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                start: Instant::now(),
                cfg: effective(&Value::Null),
                sources: Vec::new(),
                seen: HashMap::new(),
                primed: false,
                live: HashMap::new(),
                pending: HashMap::new(),
                first_at: HashMap::new(),
                last_send: HashMap::new(),
                errors: HashMap::new(),
                extra_tasks: Vec::new(),
            }),
            http,
            on_config: Mutex::new(Vec::new()),
        }
    }

    // -- setup --------------------------------------------------------

    /// `configure`.
    pub fn configure(&self, cfg: &Value) {
        let effective = effective(cfg);
        self.inner.lock().unwrap().cfg = effective.clone();
        let hooks = self.on_config.lock().unwrap().clone();
        for hook in hooks {
            hook(&effective);
        }
    }

    /// Called after the settings change (the Discord bot hooks in).
    pub fn on_config(&self, hook: ConfigHook) {
        self.on_config.lock().unwrap().push(hook);
    }

    /// `register_source`.
    pub fn register_source(&self, name: &str, source: Source) {
        let mut inner = self.inner.lock().unwrap();
        inner.sources.retain(|(n, _)| n != name);
        inner.sources.push((name.to_string(), source));
    }

    /// `Dispatcher.channels`: the channels that are on and can send.
    pub fn channels(&self) -> Vec<(String, Value)> {
        channels(&self.inner.lock().unwrap().cfg)
    }

    /// `Dispatcher.errors`.
    pub fn errors(&self) -> HashMap<String, String> {
        self.inner.lock().unwrap().errors.clone()
    }

    /// `Dispatcher.cfg`: the effective settings in force (what `configure`
    /// installed).
    pub fn cfg(&self) -> Value {
        self.inner.lock().unwrap().cfg.clone()
    }

    fn now(&self) -> f64 {
        self.inner.lock().unwrap().start.elapsed().as_secs_f64()
    }

    fn last_send(&self, name: &str) -> f64 {
        self.inner
            .lock()
            .unwrap()
            .last_send
            .get(name)
            .copied()
            .unwrap_or(0.0)
    }

    // -- events -------------------------------------------------------

    /// `emit`: queue a one-off event; cheap and silent while nobody listens.
    pub fn emit(&self, event: &str, title: &str, text: &str) {
        let wanted = self.channels().iter().any(|(_, ch)| wants_event(ch, event));
        if !wanted {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        let now = inner.start.elapsed().as_secs_f64();
        inner
            .pending
            .entry(event.to_string())
            .or_default()
            .push((clip(title, 200), clip(text, 300)));
        inner.first_at.entry(event.to_string()).or_insert(now);
    }

    fn due_batches(&self, now: f64, flush: bool) -> Vec<(String, Vec<(String, String)>)> {
        let mut inner = self.inner.lock().unwrap();
        let due: Vec<String> = inner
            .first_at
            .iter()
            .filter(|(_, at)| flush || now - **at >= BATCH_SECONDS)
            .map(|(event, _)| event.clone())
            .collect();
        let mut batches = Vec::new();
        for event in due {
            let items = inner.pending.remove(&event).unwrap_or_default();
            inner.first_at.remove(&event);
            if !items.is_empty() {
                batches.push((event, items));
            }
        }
        batches
    }

    // -- tasks --------------------------------------------------------

    /// `read_tasks`.
    fn read_tasks(&self) -> Vec<Task> {
        let sources: Vec<Source> = self
            .inner
            .lock()
            .unwrap()
            .sources
            .iter()
            .map(|(_, source)| source.clone())
            .collect();
        let mut tasks = Vec::new();
        for source in sources {
            tasks.extend(source());
        }
        tasks
    }

    /// `maintenance_tasks`: every source's tasks, for the maintenance
    /// coordinator (`web/routes/notifications.py:maintenance_tasks`).
    ///
    /// Python folds a source that raises into `failed_kinds`
    /// (`_SOURCE_KINDS = {'low_bitrate_replace': 'low_bitrate'}`); a Rust source
    /// returns its tasks and cannot raise, so that set is always empty here.
    pub fn maintenance_tasks(&self) -> TaskList {
        TaskList {
            tasks: self.read_tasks(),
            failed_kinds: BTreeSet::new(),
        }
    }

    /// `task_changes`: `(task, phase)` for what changed since last reading.
    fn task_changes(&self, tasks: Vec<Task>) -> Vec<(Task, &'static str)> {
        let mut inner = self.inner.lock().unwrap();
        let keys: HashSet<String> = tasks.iter().map(|t| t.key.clone()).collect();
        let mut changes = Vec::new();
        for task in tasks {
            let before = inner.seen.get(&task.key).cloned();
            inner.seen.insert(task.key.clone(), task.clone());
            match before {
                None => {
                    if task.state == "running" {
                        changes.push((task, "start"));
                    } else if inner.primed {
                        // Started and ended between two readings.
                        let phase = end_phase(&task);
                        changes.push((task.clone(), "start"));
                        changes.push((task, phase));
                    }
                }
                Some(before) => {
                    if before.state == "running" && task.state != "running" {
                        let phase = end_phase(&task);
                        changes.push((task, phase));
                    } else if task.state == "running"
                        && (task.done, task.total, &task.step)
                            != (before.done, before.total, &before.step)
                    {
                        changes.push((task, "progress"));
                    }
                }
            }
        }
        inner.primed = true;
        // Forget old runs, keeping the newest of each source.
        if inner.seen.len() > 200 {
            inner.seen.retain(|k, _| keys.contains(k));
        }
        changes
    }

    /// `task_finished`: report a short task that has no live record.
    pub fn task_finished(
        &self,
        kind: &str,
        title: &str,
        failed: bool,
        summary: Vec<(String, String)>,
        error: &str,
    ) {
        let wanted = self.channels().iter().any(|(_, ch)| {
            ch.get("tasks")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|t| t.as_str() == Some(kind)))
        });
        if !wanted {
            return;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let task = Task {
            key: format!("{kind}:{nanos}"),
            kind: kind.to_string(),
            title: title.to_string(),
            state: if failed { "failed" } else { "done" }.to_string(),
            summary,
            error: error.to_string(),
            ..Default::default()
        };
        self.inner.lock().unwrap().extra_tasks.push(task);
    }

    // -- sending ------------------------------------------------------

    async fn send(
        &self,
        name: &str,
        ch: &Value,
        msg: &Message,
        handle: Option<String>,
    ) -> Option<String> {
        let gap = CHANNEL_GAP - (self.now() - self.last_send(name));
        if gap > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(gap)).await;
        }
        let channel = make_channel(name, ch);
        let result: Result<Option<String>, SendError> = match (handle, channel.editable()) {
            (Some(handle), true) => channel
                .edit(&*self.http, &handle, msg)
                .await
                .map(|()| Some(handle)),
            (_, _) => channel.send(&*self.http, msg).await,
        };
        let stamp = self.now();
        self.inner
            .lock()
            .unwrap()
            .last_send
            .insert(name.to_string(), stamp);
        match result {
            Ok(handle) => {
                self.inner.lock().unwrap().errors.remove(name);
                handle
            }
            Err(exc) => {
                self.inner
                    .lock()
                    .unwrap()
                    .errors
                    .insert(name.to_string(), exc.0);
                None
            }
        }
    }

    async fn remove(&self, name: &str, ch: &Value, handle: &str) -> bool {
        let gap = CHANNEL_GAP - (self.now() - self.last_send(name));
        if gap > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(gap)).await;
        }
        let result = make_channel(name, ch).delete(&*self.http, handle).await;
        let stamp = self.now();
        self.inner
            .lock()
            .unwrap()
            .last_send
            .insert(name.to_string(), stamp);
        if let Err(exc) = &result {
            tracing::info!("notifications: {name} delete failed: {}", exc.0);
        }
        result.is_ok()
    }

    async fn task_update(&self, task: &Task, phase: &str, now: f64) {
        let progress_seconds = self.progress_seconds();
        for (name, ch) in self.channels() {
            let editable = make_channel(&name, &ch).editable();
            let action = {
                let mut inner = self.inner.lock().unwrap();
                let live = inner
                    .live
                    .entry((name.clone(), task.key.clone()))
                    .or_default();
                match phase {
                    "progress" => {
                        if !wants_task(&ch, &task.kind, "progress") {
                            continue;
                        }
                        if now - live.sent_at < progress_seconds {
                            continue;
                        }
                        if !editable {
                            let quarter = if task.total != 0 {
                                4 * task.done / task.total
                            } else {
                                0
                            };
                            if quarter <= live.quarter || quarter >= 4 {
                                continue;
                            }
                            live.quarter = quarter;
                        }
                        live.sent_at = now;
                        Action::Progress(if editable { live.handle.clone() } else { None })
                    }
                    "start" => {
                        if !wants_task(&ch, &task.kind, "start") {
                            continue;
                        }
                        live.sent_at = now;
                        Action::Start
                    }
                    _ => {
                        let announce = wants_task(&ch, &task.kind, phase);
                        let handle = if live.handle.is_some() && editable {
                            live.handle.clone()
                        } else {
                            None
                        };
                        Action::End { announce, handle }
                    }
                }
            };
            match action {
                Action::Progress(handle) => {
                    let msg = task_message(task, "progress");
                    let sent = self.send(&name, &ch, &msg, handle).await;
                    if let Some(live) = self
                        .inner
                        .lock()
                        .unwrap()
                        .live
                        .get_mut(&(name.clone(), task.key.clone()))
                    {
                        live.handle = sent;
                    }
                }
                Action::Start => {
                    let msg = task_message(task, "start");
                    let sent = self.send(&name, &ch, &msg, None).await;
                    if let Some(live) = self
                        .inner
                        .lock()
                        .unwrap()
                        .live
                        .get_mut(&(name.clone(), task.key.clone()))
                    {
                        live.handle = sent;
                    }
                }
                Action::End { announce, handle } => {
                    let msg = task_message(task, phase);
                    if let Some(handle) = handle
                        && !(announce && self.remove(&name, &ch, &handle).await)
                    {
                        self.send(&name, &ch, &msg, Some(handle)).await;
                    }
                    if announce {
                        self.send(&name, &ch, &msg, None).await;
                    }
                    self.inner
                        .lock()
                        .unwrap()
                        .live
                        .remove(&(name.clone(), task.key.clone()));
                }
            }
        }
    }

    fn progress_seconds(&self) -> f64 {
        self.inner.lock().unwrap().cfg["progress_seconds"]
            .as_f64()
            .unwrap_or(DEFAULT_PROGRESS_SECONDS as f64)
    }

    // -- the loop -----------------------------------------------------

    /// `tick`: one round. Does nothing (not even reading) while off.
    pub async fn tick(&self, flush: bool) {
        if self.channels().is_empty() {
            let mut inner = self.inner.lock().unwrap();
            inner.primed = false;
            inner.seen.clear();
            inner.pending.clear();
            inner.first_at.clear();
            inner.extra_tasks.clear();
            return;
        }
        let now = self.now();
        let tasks = self.read_tasks();
        let mut changes = self.task_changes(tasks);
        let extra: Vec<Task> = std::mem::take(&mut self.inner.lock().unwrap().extra_tasks);
        changes.extend(extra.iter().map(|t| (t.clone(), end_phase(t))));
        for (task, phase) in changes {
            self.task_update(&task, phase, now).await;
        }
        for (event, items) in self.due_batches(now, flush) {
            let msg = batch_message(&event, &items);
            for (name, ch) in self.channels() {
                if wants_event(&ch, &event) {
                    self.send(&name, &ch, &msg, None).await;
                }
            }
        }
    }

    /// `run`: the poll loop, until `cancel` fires.
    pub async fn run(&self, interval: Duration, cancel: tokio_util::sync::CancellationToken) {
        loop {
            self.tick(false).await;
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = cancel.cancelled() => break,
            }
        }
    }

    /// `test`: send a test message on `name` now.
    pub async fn test(&self, name: &str, ch: &Value) -> Result<(), SendError> {
        if !configured(name, ch) {
            return Err(SendError("Fill in the channel first".to_string()));
        }
        let msg = Message::new("Downtify test notification")
            .with_text("If you can read this, the channel works.")
            .with_level("success")
            .with_event("test");
        make_channel(name, ch)
            .send(&*self.http, &msg)
            .await
            .map(|_| ())
    }

    #[cfg(test)]
    fn live_back(&self, name: &str, key: &str, delta: f64) {
        if let Some(live) = self
            .inner
            .lock()
            .unwrap()
            .live
            .get_mut(&(name.to_string(), key.to_string()))
        {
            live.sent_at -= delta;
        }
    }

    #[cfg(test)]
    fn pending_len(&self) -> usize {
        self.inner.lock().unwrap().pending.len()
    }
}

/// The one dispatcher of this process (`dispatcher`).
static DISPATCHER: OnceLock<Arc<Dispatcher>> = OnceLock::new();

/// The process's dispatcher, created on first use with the real transport.
pub fn dispatcher() -> &'static Arc<Dispatcher> {
    DISPATCHER.get_or_init(|| Arc::new(Dispatcher::new(Arc::new(ReqwestHttp::new()))))
}

/// Install the process's dispatcher (the app wiring calls this once).
pub fn set_dispatcher(value: Arc<Dispatcher>) -> bool {
    DISPATCHER.set(value).is_ok()
}

/// `emit` (see [`Dispatcher::emit`]).
pub fn emit(event: &str, title: &str, text: &str) {
    dispatcher().emit(event, title, text);
}

/// `maintenance_tasks` (see [`Dispatcher::maintenance_tasks`]); the coordinator's
/// task source.
pub fn maintenance_tasks() -> TaskList {
    dispatcher().maintenance_tasks()
}

/// `task_finished` (see [`Dispatcher::task_finished`]).
pub fn task_finished(
    kind: &str,
    title: &str,
    failed: bool,
    summary: Vec<(String, String)>,
    error: &str,
) {
    dispatcher().task_finished(kind, title, failed, summary, error);
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEBHOOK: &str = "https://discord.com/api/webhooks/1/secret-token";

    /// The `_cfg(**discord)` helper.
    fn cfg(discord: Value) -> Value {
        let mut ch = Map::new();
        ch.insert("enabled".into(), Value::Bool(true));
        ch.insert("webhook_url".into(), json!(WEBHOOK));
        if let Some(extra) = discord.as_object() {
            for (key, value) in extra {
                ch.insert(key.clone(), value.clone());
            }
        }
        effective(&json!({
            "enabled": true,
            "progress_seconds": 30,
            "channels": { "discord": Value::Object(ch) },
        }))
    }

    #[test]
    fn off_by_default_and_nothing_configured() {
        let empty = effective(&json!({}));
        assert_eq!(empty["enabled"], Value::Bool(false));
        assert!(
            empty["channels"]
                .as_object()
                .unwrap()
                .values()
                .all(|ch| ch["enabled"] == Value::Bool(false))
        );
        assert!(channels(&empty).is_empty());
    }

    #[test]
    fn bad_values_fall_back() {
        let out = effective(&json!({
            "enabled": "yes",
            "progress_seconds": 7,
            "channels": {
                "discord": {
                    "mode": "telepathy",
                    "channel_id": "12ab",
                    "tasks": ["doctor", "nope"],
                    "allowed_users": "1, 2 x 3",
                }
            }
        }));
        assert_eq!(out["enabled"], Value::Bool(false));
        assert_eq!(out["progress_seconds"], json!(DEFAULT_PROGRESS_SECONDS));
        let discord = &out["channels"]["discord"];
        assert_eq!(discord["mode"], json!("webhook"));
        assert!(discord["channel_id"].as_str().unwrap().is_empty());
        let tasks: Vec<String> = discord["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let mut expected = vec!["doctor".to_string()];
        expected.extend(ADDED_TASKS.iter().map(|t| (*t).to_string()));
        assert_eq!(tasks, expected);
        assert_eq!(discord["allowed_users"], json!("1 2 3"));
    }

    #[test]
    fn new_tasks_reach_old_channels_once_then_stay_as_saved() {
        let old = effective(&json!({
            "channels": { "ntfy": { "tasks": ["doctor", "upgrade"] } }
        }));
        let tasks: Vec<String> = old["channels"]["ntfy"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            tasks,
            [
                "doctor",
                "upgrade",
                "loudness",
                "low_bitrate",
                "youtube_upgrade",
                "covers"
            ]
        );
        let known: Vec<String> = old["channels"]["ntfy"]["known_tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            known,
            TASKS.iter().map(|t| (*t).to_string()).collect::<Vec<_>>()
        );
        let known_without_covers: Vec<&str> =
            TASKS.iter().copied().filter(|t| *t != "covers").collect();
        let later = effective(&json!({
            "channels": { "ntfy": { "tasks": ["doctor"], "known_tasks": known_without_covers } }
        }));
        let later_tasks: Vec<String> = later["channels"]["ntfy"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(later_tasks, ["doctor", "covers"]);
        let saved = effective(&json!({
            "channels": { "ntfy": { "tasks": ["doctor"], "known_tasks": TASKS } }
        }));
        let saved_tasks: Vec<String> = saved["channels"]["ntfy"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(saved_tasks, ["doctor"]);
    }

    #[test]
    fn the_maintenance_event_is_on_by_default_also_for_old_channels() {
        assert!(
            channel_defaults("discord")["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str() == Some("maintenance"))
        );
        let old = effective(&json!({
            "channels": {
                "discord": {
                    "events": ["download_failed"],
                    "known_events": ["download_failed", "memory"],
                }
            }
        }));
        assert!(
            old["channels"]["discord"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str() == Some("maintenance"))
        );
    }

    #[test]
    fn public_hides_secrets_and_blank_keeps_them() {
        let base = cfg(json!({ "bot_token": "bot-secret" }));
        let shown = public(&base);
        let text = serde_json::to_string(&shown).unwrap();
        assert!(!text.contains("secret-token"));
        assert!(!text.contains("bot-secret"));
        assert_eq!(
            shown["channels"]["discord"]["webhook_url_set"],
            Value::Bool(true)
        );
        assert_eq!(
            shown["channels"]["discord"]["bot_token_set"],
            Value::Bool(true)
        );

        let kept = merge_update(
            &base,
            &json!({ "channels": { "discord": { "webhook_url": "", "mode": "bot" } } }),
            &[],
        );
        assert_eq!(kept["channels"]["discord"]["webhook_url"], json!(WEBHOOK));
        assert_eq!(kept["channels"]["discord"]["mode"], json!("bot"));

        let cleared = merge_update(&base, &json!({}), &["discord.bot_token", "discord.mode"]);
        assert!(
            cleared["channels"]["discord"]["bot_token"]
                .as_str()
                .unwrap()
                .is_empty()
        );
        assert_eq!(cleared["channels"]["discord"]["mode"], json!("webhook"));
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-notifications-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        let config = cfg(json!({}));
        save(&path, &config).unwrap();
        assert_eq!(load(&path), config);
        assert_eq!(
            load(&dir.join("missing.json"))["enabled"],
            Value::Bool(false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_bar_text() {
        assert_eq!(progress_bar(0, 0, 12), "…");
        assert_eq!(progress_bar(5, 0, 12), "5");
        assert_eq!(progress_bar(1, 4, 4), "▓░░░ 25% (1/4)");
        assert!(progress_bar(9, 4, 4).starts_with("▓▓▓▓ 100%"));
    }

    #[test]
    fn batch_message_groups_and_caps() {
        let one = batch_message("download_failed", &[("A".to_string(), "why".to_string())]);
        assert_eq!(one.title, "Download failed: A");
        assert_eq!(one.level, "error");
        let items: Vec<(String, String)> = (0..13)
            .map(|i| (format!("Song {i}"), String::new()))
            .collect();
        let many = batch_message("download_failed", &items);
        assert_eq!(many.title, "13 downloads failed");
        assert_eq!(many.text.matches('•').count(), BATCH_LINES);
        assert!(many.text.contains("… and 3 more"));
    }

    #[test]
    fn youtube_cookies_event_is_on_by_default() {
        assert!(EVENTS.contains(&"youtube_cookies"));
        let ntfy = &effective(&json!({}))["channels"]["ntfy"];
        assert!(wants_event(ntfy, "youtube_cookies"));
        let msg = batch_message(
            "youtube_cookies",
            &[(
                "Signed out".to_string(),
                "Upload a fresh cookies.txt".to_string(),
            )],
        );
        assert_eq!(msg.title, "YouTube cookies: Signed out");
        assert_eq!(msg.level, "warning");
    }

    // ── the dispatcher ──────────────────────────────────────────────────

    /// One recorded request (the Python `Recorder`).
    #[derive(Clone)]
    struct Request {
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Value>,
    }

    struct RecorderInner {
        requests: Mutex<Vec<Request>>,
        status: u16,
        delete_status: Option<u16>,
        next: Mutex<i64>,
    }

    /// An [`Http`] that records every call (the Python `Recorder`).
    #[derive(Clone)]
    struct Recorder {
        inner: Arc<RecorderInner>,
    }

    fn recorder(status: u16, delete_status: Option<u16>) -> Recorder {
        Recorder {
            inner: Arc::new(RecorderInner {
                requests: Mutex::new(Vec::new()),
                status,
                delete_status,
                next: Mutex::new(100),
            }),
        }
    }

    impl Recorder {
        fn methods(&self) -> Vec<String> {
            self.inner
                .requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.method.clone())
                .collect()
        }
        fn request(&self, index: usize) -> Request {
            self.inner.requests.lock().unwrap()[index].clone()
        }
        fn len(&self) -> usize {
            self.inner.requests.lock().unwrap().len()
        }
        /// The bodies of every request, `{}` where it carried none (a
        /// `DELETE`), matching the Python `Recorder.bodies`.
        fn bodies(&self) -> Vec<Value> {
            self.inner
                .requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.body.clone().unwrap_or_else(|| json!({})))
                .collect()
        }
    }

    impl Http for Recorder {
        fn call(
            &self,
            method: reqwest::Method,
            url: String,
            headers: Vec<(String, String)>,
            body: Option<Value>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<RawResponse, SendError>> + Send + 'static>,
        > {
            let inner = self.inner.clone();
            Box::pin(async move {
                let id = {
                    let mut next = inner.next.lock().unwrap();
                    *next += 1;
                    *next
                };
                let status = if method == reqwest::Method::DELETE {
                    inner.delete_status.unwrap_or(inner.status)
                } else {
                    inner.status
                };
                inner.requests.lock().unwrap().push(Request {
                    method: method.as_str().to_string(),
                    url,
                    headers,
                    body,
                });
                Ok(RawResponse {
                    status,
                    value: json!({ "id": id.to_string() }),
                })
            })
        }
    }

    fn header(request: &Request, name: &str) -> Option<String> {
        request
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    }

    /// The `_dispatcher(cfg, tasks)` helper: a dispatcher over a live task list.
    fn dispatcher(cfg: &Value, tasks: Arc<Mutex<Vec<Task>>>, rec: &Recorder) -> Dispatcher {
        let d = Dispatcher::new(Arc::new(rec.clone()));
        d.configure(cfg);
        d.register_source("fake", Arc::new(move || tasks.lock().unwrap().clone()));
        d
    }

    fn task(key: &str, kind: &str, title: &str, state: &str) -> Task {
        Task {
            key: key.to_string(),
            kind: kind.to_string(),
            title: title.to_string(),
            state: state.to_string(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn dispatcher_task_lifecycle_edits_one_message() {
        let rec = recorder(200, None);
        let tasks = Arc::new(Mutex::new(vec![task(
            "doctor:1",
            "doctor",
            "Doctor health check",
            "running",
        )]));
        let d = dispatcher(&cfg(json!({})), tasks.clone(), &rec);

        d.tick(false).await; // started
        tasks.lock().unwrap()[0] = Task {
            done: 5,
            total: 10,
            ..task("doctor:1", "doctor", "Doctor health check", "running")
        };
        d.live_back("discord", "doctor:1", 60.0);
        d.tick(false).await; // progress: an edit
        tasks.lock().unwrap()[0] = Task {
            done: 10,
            total: 10,
            summary: vec![("Problems".to_string(), "3".to_string())],
            ..task("doctor:1", "doctor", "Doctor health check", "done")
        };
        d.tick(false).await; // finished: settle + announce

        assert_eq!(rec.methods(), vec!["POST", "PATCH", "DELETE", "POST"]);
        assert!(rec.request(1).url.ends_with("/messages/101"));
        assert!(rec.request(2).url.ends_with("/messages/101"));
        let bodies = rec.bodies();
        let embeds: Vec<&Value> = bodies
            .iter()
            .filter(|b| b.as_object().is_some_and(|o| !o.is_empty()))
            .map(|b| &b["embeds"][0])
            .collect();
        assert_eq!(embeds[0]["title"], json!("Doctor health check: started"));
        assert!(embeds[1]["description"].as_str().unwrap().contains("50%"));
        assert_eq!(embeds[2]["title"], json!("Doctor health check: finished"));
        assert_eq!(
            embeds[2]["fields"][0],
            json!({ "name": "Problems", "value": "3", "inline": true })
        );
    }

    async fn start_then_fail(cfg: &Value, rec: &Recorder) -> Dispatcher {
        let tasks = Arc::new(Mutex::new(vec![task(
            "r:1",
            "ratings",
            "Star ratings",
            "running",
        )]));
        let d = dispatcher(cfg, tasks.clone(), rec);
        d.tick(false).await; // started
        tasks.lock().unwrap()[0] = Task {
            error: "Deezer is not answering".to_string(),
            ..task("r:1", "ratings", "Star ratings", "failed")
        };
        d.tick(false).await; // failed
        d
    }

    #[tokio::test]
    async fn dispatcher_a_failed_task_leaves_one_message() {
        let rec = recorder(200, None);
        start_then_fail(&cfg(json!({})), &rec).await;
        assert_eq!(rec.methods(), vec!["POST", "DELETE", "POST"]);
        assert_eq!(
            rec.bodies()[2]["embeds"][0]["title"],
            json!("Star ratings: failed")
        );
    }

    #[tokio::test]
    async fn dispatcher_without_the_end_message_the_running_one_is_settled() {
        let rec = recorder(200, None);
        start_then_fail(&cfg(json!({ "phases": ["start"] })), &rec).await;
        assert_eq!(rec.methods(), vec!["POST", "PATCH"]);
        assert_eq!(
            rec.bodies()[1]["embeds"][0]["title"],
            json!("Star ratings: failed")
        );
    }

    #[tokio::test]
    async fn dispatcher_when_the_running_message_cant_be_removed_it_is_settled() {
        let rec = recorder(200, Some(403));
        let d = start_then_fail(&cfg(json!({})), &rec).await;
        assert_eq!(rec.methods(), vec!["POST", "DELETE", "PATCH", "POST"]);
        assert!(d.errors().is_empty());
    }

    #[tokio::test]
    async fn dispatcher_bot_channel_deletes_through_the_channel_messages_route() {
        let rec = recorder(200, None);
        start_then_fail(
            &cfg(json!({ "mode": "bot", "bot_token": "bot-secret", "channel_id": "42" })),
            &rec,
        )
        .await;
        let delete = rec.request(1);
        assert_eq!(delete.method, "DELETE");
        assert!(delete.url.ends_with("/api/v10/channels/42/messages/101"));
        assert_eq!(
            header(&delete, "Authorization").as_deref(),
            Some("Bot bot-secret")
        );
    }

    #[tokio::test]
    async fn dispatcher_progress_is_rate_limited() {
        let rec = recorder(200, None);
        let tasks = Arc::new(Mutex::new(vec![Task {
            done: 1,
            total: 100,
            ..task("t:1", "doctor", "Doctor", "running")
        }]));
        let d = dispatcher(&cfg(json!({})), tasks.clone(), &rec);
        d.tick(false).await;
        for done in 2..20 {
            tasks.lock().unwrap()[0] = Task {
                done,
                total: 100,
                ..task("t:1", "doctor", "Doctor", "running")
            };
            d.tick(false).await;
        }
        // Only the start: every later change came within progress_seconds.
        assert_eq!(rec.methods(), vec!["POST"]);
    }

    #[tokio::test]
    async fn dispatcher_jobs_finished_before_start_are_not_announced() {
        let rec = recorder(200, None);
        let tasks = Arc::new(Mutex::new(vec![task("t:old", "doctor", "Doctor", "done")]));
        let d = dispatcher(&cfg(json!({})), tasks, &rec);
        d.tick(false).await;
        d.tick(false).await;
        assert_eq!(rec.len(), 0);
    }

    #[tokio::test]
    async fn dispatcher_filters_per_channel() {
        let rec = recorder(200, None);
        let tasks = Arc::new(Mutex::new(vec![task("d:1", "doctor", "Doctor", "running")]));
        let d = dispatcher(
            &cfg(json!({ "tasks": ["ratings"], "phases": ["finish"] })),
            tasks.clone(),
            &rec,
        );
        d.tick(false).await;
        tasks.lock().unwrap()[0] = Task {
            error: "x".to_string(),
            ..task("d:1", "doctor", "Doctor", "failed")
        };
        d.tick(false).await;
        assert_eq!(rec.len(), 0);
    }

    #[tokio::test]
    async fn dispatcher_events_are_grouped_then_sent() {
        let rec = recorder(200, None);
        let d = dispatcher(&cfg(json!({})), Arc::new(Mutex::new(Vec::new())), &rec);
        for i in 0..3 {
            d.emit("download_failed", &format!("Song {i}"), "No match");
        }
        d.emit("download_done", "Not wanted", ""); // not in the default events

        d.tick(false).await; // still gathering
        assert_eq!(rec.len(), 0);
        d.tick(true).await;
        assert_eq!(rec.len(), 1);
        assert_eq!(
            rec.bodies()[0]["embeds"][0]["title"],
            json!("3 downloads failed")
        );
    }

    #[test]
    fn dispatcher_emit_while_off_queues_nothing() {
        let d = Dispatcher::new(Arc::new(recorder(200, None)));
        d.emit("download_failed", "Song", "");
        assert_eq!(d.pending_len(), 0);
    }

    #[tokio::test]
    async fn dispatcher_short_task_report() {
        let rec = recorder(200, None);
        let d = dispatcher(&cfg(json!({})), Arc::new(Mutex::new(Vec::new())), &rec);
        d.task_finished(
            "backup",
            "Backup",
            false,
            vec![("Songs".to_string(), "12".to_string())],
            "",
        );
        d.tick(false).await;
        assert_eq!(
            rec.bodies()[0]["embeds"][0]["title"],
            json!("Backup: finished")
        );
    }

    #[tokio::test]
    async fn dispatcher_send_failure_is_recorded_without_the_url() {
        let rec = recorder(404, None);
        let d = dispatcher(&cfg(json!({})), Arc::new(Mutex::new(Vec::new())), &rec);
        d.emit("download_failed", "Song", "");
        d.tick(true).await;
        let errors = d.errors();
        assert_eq!(
            errors.get("discord").map(String::as_str),
            Some("Discord answered HTTP 404")
        );
        assert!(!format!("{errors:?}").contains("secret"));
    }

    #[tokio::test]
    async fn dispatcher_non_editable_channel_gets_quarters() {
        let cfg = effective(&json!({
            "enabled": true,
            "progress_seconds": 30,
            "channels": {
                "ntfy": { "enabled": true, "topic": "downtify-test", "phases": ["progress"] }
            }
        }));
        let rec = recorder(200, None);
        let tasks = Arc::new(Mutex::new(vec![Task {
            done: 0,
            total: 100,
            ..task("u:1", "upgrade", "Library upgrade", "running")
        }]));
        let d = dispatcher(&cfg, tasks.clone(), &rec);

        d.tick(false).await;
        for done in [10, 30, 35, 60, 99] {
            tasks.lock().unwrap()[0] = Task {
                done,
                total: 100,
                ..task("u:1", "upgrade", "Library upgrade", "running")
            };
            d.live_back("ntfy", "u:1", 60.0);
            d.tick(false).await;
        }
        // 30 -> first quarter, 60 -> second, 99 -> third.
        assert_eq!(rec.len(), 3);
        assert_eq!(rec.bodies()[0]["topic"], json!("downtify-test"));
        assert_eq!(rec.request(0).url, "https://ntfy.sh");
    }

    #[tokio::test]
    async fn dispatcher_bot_channel_posts_to_the_channel() {
        let rec = recorder(200, None);
        let d = dispatcher(
            &cfg(json!({ "mode": "bot", "bot_token": "bot-secret", "channel_id": "42" })),
            Arc::new(Mutex::new(Vec::new())),
            &rec,
        );
        d.emit("new_releases", "Artist", "Album");
        d.tick(true).await;
        let request = rec.request(0);
        assert!(request.url.ends_with("/api/v10/channels/42/messages"));
        assert_eq!(
            header(&request, "authorization").as_deref(),
            Some("Bot bot-secret")
        );
    }

    #[tokio::test]
    async fn dispatcher_other_channels() {
        let msg = Message::new("T")
            .with_text("x")
            .with_level("error")
            .with_event("download_failed");

        // gotify
        let gotify =
            effective(&json!({ "channels": { "gotify": { "server": "https://gotify.example", "token": "tok" } } }))
                ["channels"]["gotify"]
                .clone();
        let rec = recorder(200, None);
        make_channel("gotify", &gotify)
            .send(&rec as &dyn Http, &msg)
            .await
            .unwrap();
        let request = rec.request(0);
        assert_eq!(request.url, "https://gotify.example/message");
        assert_eq!(header(&request, "x-gotify-key").as_deref(), Some("tok"));

        // webhook
        let webhook = effective(
            &json!({ "channels": { "webhook": { "url": "https://apprise.example/notify/k" } } }),
        )["channels"]["webhook"]
            .clone();
        let rec = recorder(200, None);
        make_channel("webhook", &webhook)
            .send(&rec as &dyn Http, &msg)
            .await
            .unwrap();
        assert_eq!(rec.request(0).url, "https://apprise.example/notify/k");
        let body = &rec.bodies()[0];
        assert_eq!(body["title"], json!("T"));
        assert_eq!(body["type"], json!("failure"));
        assert_eq!(body["body"], json!("x"));

        // ntfy
        let ntfy = effective(
            &json!({ "channels": { "ntfy": { "topic": "t", "token": "tk", "server": "https://n.example/" } } }),
        )["channels"]["ntfy"]
            .clone();
        let rec = recorder(200, None);
        make_channel("ntfy", &ntfy)
            .send(&rec as &dyn Http, &msg)
            .await
            .unwrap();
        let request = rec.request(0);
        assert_eq!(request.url, "https://n.example");
        assert_eq!(
            header(&request, "authorization").as_deref(),
            Some("Bearer tk")
        );
    }
}
