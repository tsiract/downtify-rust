//! Notice watches whose playlist or artist can't be read any more
//! (`RG-STEP-08`).
//!
//! A watch check starts by reading the playlist's songs (or the artist's
//! releases). When that failed — the playlist was deleted or made private, the
//! service changed, the network was down — the check only wrote the error to the
//! log and marked the watch as checked. Nothing on screen said so, and a watch
//! could get no songs for months.
//!
//! [`WatchReads`] counts the failed reads in a row per watch and keeps them in
//! `<data>/watch_reads.json` (beside the databases, so no schema change; it is
//! only a health note and can be lost safely):
//!
//! * after [`ALERT_AFTER`] failed checks in a row, the Monitor page shows the
//!   watch as "Can't read" with the reason, and the `watch_failing` notification
//!   says so — once;
//! * the first read that works clears it, with a "working again" message when
//!   the alert went out.
//!
//! This ports `downtify/monitor/watch_reads.py`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::watch::MonitoredPlaylist;

/// The note's file name (beside the databases).
pub const FILE_NAME: &str = "watch_reads.json";
/// Failed checks in a row before the watch shows as failing.
pub const ALERT_AFTER: i64 = 3;

static NOT_FOUND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b404\b|not found|does not exist|no longer available|unavailable|private|nonexistent|unable to find",
    )
    .expect("watch reads not-found pattern")
});
static NETWORK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)timed out|timeout|name resolution|connection (refused|reset)|network is unreachable|getaddrinfo|eai_again|\b50[234]\b",
    )
    .expect("watch reads network pattern")
});

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
}

/// What a read error most likely means, in words.
pub fn reason(error: &str, kind: &str) -> String {
    let thing = if kind == "artist" {
        "artist"
    } else {
        "playlist"
    };
    if error.contains("PersistedQueryNotFound") {
        return "Spotify changed its player and the playlist could not be read".to_string();
    }
    if NETWORK.is_match(error) {
        return format!("The service did not answer when reading the {thing}");
    }
    if NOT_FOUND.is_match(error) {
        return format!("The {thing} was not found: it may have been deleted or made private");
    }
    format!("The {thing} could not be read")
}

/// The error's first *limit* characters, its whitespace collapsed.
fn short(error: &str, limit: usize) -> String {
    let line = error.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= limit {
        line
    } else {
        let mut kept: String = line.chars().take(limit.saturating_sub(1)).collect();
        kept.push('…');
        kept
    }
}

/// A notification sink: `(event, title, body)`.
pub type Emit = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Failed reads in a row per watch id.
pub struct WatchReads {
    emit: Emit,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    path: Option<PathBuf>,
    rows: HashMap<String, Row>,
}

#[derive(Default, Clone)]
struct Row {
    failures: i64,
    since: Option<String>,
    last_at: Option<String>,
    reason: Option<String>,
    error: Option<String>,
    alerted: bool,
}

impl Row {
    fn to_value(&self) -> Value {
        json!({
            "failures": self.failures,
            "since": self.since,
            "last_at": self.last_at,
            "reason": self.reason,
            "error": self.error,
            "alerted": self.alerted,
        })
    }

    fn from_value(value: &Value) -> Option<Row> {
        let map = value.as_object()?;
        let text = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Row {
            failures: map.get("failures").and_then(Value::as_i64).unwrap_or(0),
            since: text("since"),
            last_at: text("last_at"),
            reason: text("reason"),
            error: text("error"),
            alerted: map.get("alerted").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

impl Default for WatchReads {
    fn default() -> Self {
        WatchReads::new(Arc::new(|_, _, _| {}))
    }
}

impl WatchReads {
    /// A store that reports through *emit*.
    pub fn new(emit: Emit) -> Self {
        WatchReads {
            emit,
            state: Mutex::new(State::default()),
        }
    }

    /// Point the store at *path* and load whatever was left there. An
    /// unreadable file is treated as empty (best effort).
    pub fn configure(&self, path: Option<&Path>) {
        let target = path.map(Path::to_path_buf);
        let mut rows = HashMap::new();
        if let Some(target) = &target
            && let Ok(raw) = std::fs::read_to_string(target)
            && let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&raw)
            && let Some(Value::Object(watches)) = object.get("watches")
        {
            for (key, value) in watches {
                if let Some(row) = Row::from_value(value) {
                    rows.insert(key.clone(), row);
                }
            }
        }
        let mut state = self.state.lock().expect("watch reads lock");
        state.path = target;
        state.rows = rows;
    }

    fn save_locked(state: &State) {
        let Some(path) = state.path.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut watches = Map::new();
        for (key, row) in &state.rows {
            watches.insert(key.clone(), row.to_value());
        }
        let payload = json!({"watches": watches}).to_string();
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, payload).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// Count one failed read; `true` when this one makes the watch show as
    /// failing (the alert is sent then).
    pub fn failed(&self, watch_id: i64, name: &str, error: &str, kind: &str) -> bool {
        let why = reason(error, kind);
        let (newly, count) = {
            let mut state = self.state.lock().expect("watch reads lock");
            let row = state
                .rows
                .entry(watch_id.to_string())
                .or_insert_with(|| Row {
                    since: Some(now()),
                    ..Row::default()
                });
            row.failures += 1;
            row.last_at = Some(now());
            row.reason = Some(why.clone());
            row.error = Some(short(error, 200));
            let newly = row.failures >= ALERT_AFTER && !row.alerted;
            if newly {
                row.alerted = true;
            }
            let count = row.failures;
            Self::save_locked(&state);
            (newly, count)
        };
        if newly {
            tracing::warn!("Watch \"{name}\" could not be read {count} times in a row: {why}");
            (self.emit)(
                "watch_failing",
                &format!("{name} can't be read"),
                &format!(
                    "{why}. {count} checks in a row failed; the watch gets no new songs until it can be read. ({})",
                    short(error, 120)
                ),
            );
        }
        newly
    }

    /// A read worked; `true` when the watch was shown as failing.
    pub fn ok(&self, watch_id: i64, name: &str) -> bool {
        let row = {
            let mut state = self.state.lock().expect("watch reads lock");
            let Some(row) = state.rows.remove(&watch_id.to_string()) else {
                return false;
            };
            Self::save_locked(&state);
            row
        };
        if !row.alerted {
            return false;
        }
        tracing::info!("Watch \"{name}\" can be read again");
        (self.emit)(
            "watch_failing",
            &format!("{name} works again"),
            "It can be read again; new songs download as before.",
        );
        true
    }

    /// Drop a watch's failed reads (a watch was deleted, say).
    pub fn forget(&self, watch_id: i64) {
        let mut state = self.state.lock().expect("watch reads lock");
        if state.rows.remove(&watch_id.to_string()).is_some() {
            Self::save_locked(&state);
        }
    }

    /// `{failures, since, last_at, reason, error}` once the watch shows as
    /// failing, else `None`.
    pub fn status(&self, watch_id: i64) -> Option<Value> {
        let state = self.state.lock().expect("watch reads lock");
        let row = state.rows.get(&watch_id.to_string())?;
        if row.failures < ALERT_AFTER {
            return None;
        }
        Some(json!({
            "failures": row.failures,
            "since": row.since,
            "last_at": row.last_at,
            "reason": row.reason,
            "error": row.error,
        }))
    }
}

static READS: OnceLock<WatchReads> = OnceLock::new();

/// The one of this process (its notifications become real once the
/// notification system is wired in).
pub fn reads() -> &'static WatchReads {
    READS.get_or_init(WatchReads::default)
}

/// Count a failed read for *watch*, classifying *error* by its kind.
pub fn note_failure(watch: &MonitoredPlaylist, error: &str) {
    reads().failed(watch.id, &watch.name, error, &watch.kind);
}

/// Note that *watch*'s read worked again.
pub fn note_ok(watch: &MonitoredPlaylist) {
    reads().ok(watch.id, &watch.name);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(id: i64, name: &str) -> MonitoredPlaylist {
        MonitoredPlaylist {
            id,
            spotify_id: "k".to_string(),
            name: name.to_string(),
            url: String::new(),
            interval_minutes: 60,
            enabled: true,
            last_checked: None,
            last_track_count: 0,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            user_id: 1,
            kind: "playlist".to_string(),
            release_types: String::new(),
            new_only: false,
            baseline_pending: false,
            deezer_id: String::new(),
            musicbrainz_id: String::new(),
            musicbrainz_kinds: None,
        }
    }

    #[test]
    fn a_read_error_is_told_in_words() {
        assert_eq!(
            reason("PersistedQueryNotFound", "playlist"),
            "Spotify changed its player and the playlist could not be read"
        );
        assert_eq!(
            reason("connection reset by peer", "artist"),
            "The service did not answer when reading the artist"
        );
        assert_eq!(
            reason("HTTP 404: not found", "playlist"),
            "The playlist was not found: it may have been deleted or made private"
        );
        assert_eq!(
            reason("something else", "playlist"),
            "The playlist could not be read"
        );
    }

    #[test]
    fn a_long_error_is_shortened_on_word_breaks() {
        let error = "a\n  very   long\terror that goes on and on and on";
        assert_eq!(short(error, 10).chars().count(), 10);
        assert!(short(error, 10).ends_with('…'));
        assert_eq!(short("  hi   there ", 50), "hi there");
    }

    #[test]
    fn three_failures_in_a_row_raise_the_alert_once() {
        let reads = WatchReads::default();
        assert!(!reads.failed(1, "Watch", "404", "playlist"));
        assert!(!reads.failed(1, "Watch", "404", "playlist"));
        assert!(reads.failed(1, "Watch", "404", "playlist"));
        // The fourth failure does not alert again.
        assert!(!reads.failed(1, "Watch", "404", "playlist"));
    }

    #[test]
    fn a_watch_is_only_shown_as_failing_after_the_threshold() {
        let reads = WatchReads::default();
        reads.failed(1, "Watch", "boom", "playlist");
        assert!(reads.status(1).is_none());
        reads.failed(1, "Watch", "boom", "playlist");
        reads.failed(1, "Watch", "boom", "playlist");
        let status = reads.status(1).unwrap();
        assert_eq!(status["failures"], json!(3));
        assert_eq!(status["reason"], json!("The playlist could not be read"));
        assert_eq!(status["error"], json!("boom"));
    }

    #[test]
    fn the_events_reported_name_the_watch() {
        let events: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let reads = WatchReads::new(Arc::new(move |event, title, body| {
            sink.lock()
                .unwrap()
                .push((event.to_string(), title.to_string(), body.to_string()));
        }));
        reads.failed(1, "My Watch", "404", "playlist");
        reads.failed(1, "My Watch", "404", "playlist");
        reads.failed(1, "My Watch", "404", "playlist");
        assert!(reads.ok(1, "My Watch"));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0, "watch_failing");
        assert_eq!(events[0].1, "My Watch can't be read");
        assert_eq!(events[1].1, "My Watch works again");
    }

    #[test]
    fn a_recovered_watch_that_never_alerted_says_nothing() {
        let reads = WatchReads::default();
        reads.failed(1, "Watch", "boom", "playlist");
        assert!(!reads.ok(1, "Watch"));
        assert!(reads.status(1).is_none());
    }

    #[test]
    fn the_free_helpers_note_a_watch_by_its_own_kind() {
        let watch = watch(999_001, "Global Watch");
        note_failure(&watch, "404");
        assert!(reads().status(999_001).is_none());
        note_ok(&watch);
        assert!(reads().status(999_001).is_none());
    }

    #[test]
    fn the_rows_survive_a_reload() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-watch-reads-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);

        let reads = WatchReads::default();
        reads.configure(Some(&path));
        reads.failed(1, "Watch", "404", "playlist");
        reads.failed(1, "Watch", "404", "playlist");
        reads.failed(1, "Watch", "404", "playlist");
        assert!(reads.status(1).is_some());

        let reloaded = WatchReads::default();
        reloaded.configure(Some(&path));
        let status = reloaded.status(1).unwrap();
        assert_eq!(status["failures"], json!(3));
        assert_eq!(status["error"], json!("404"));

        // Forgetting it clears the file too.
        reloaded.forget(1);
        assert!(WatchReads::default().status(1).is_none());
        let after = WatchReads::default();
        after.configure(Some(&path));
        assert!(after.status(1).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
