//! What the hourly sweep of downloaded songs forgot, and when it held back
//! (`FAIL-209`, `FAIL-210`, `OPS-09`).
//!
//! The reconcile sweep forgets a watch's downloaded song once its file is gone
//! from every library folder, so the watch downloads it again. That only ever
//! showed as a log line, and a library folder that is briefly missing — a
//! network share that didn't mount, a drive that is asleep — looked like every
//! song gone at once: all of them forgotten, and every watch downloading its
//! whole playlist again.
//!
//! [`ReconcileLog`] keeps, in `<data>/monitor_reconcile.json` (a note beside the
//! databases: no schema change, safe to lose):
//!
//! - the last sweep: when, how many songs it looked at, how many it forgot;
//! - the songs forgotten lately (newest first, [`KEEP`] of them) with their
//!   watch, so the Monitor page can list them;
//! - a *held* sweep: one that would forget at least [`HOLD_MIN`] songs and
//!   [`HOLD_SHARE`] of all of them. Nothing is forgotten then; the Monitor page
//!   asks an admin first. The hold clears by itself once a sweep finds fewer
//!   missing (the folder came back).
//!
//! The result is persisted **before** the sweep moves on, so a restart mid-sweep
//! loses nothing. This ports `downtify/monitor/reconcile_log.py`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use serde_json::{Map, Value};

/// The note's file name (beside the databases).
pub const FILE_NAME: &str = "monitor_reconcile.json";
/// Forgotten songs kept for the list.
pub const KEEP: usize = 500;
/// Songs shown for a held sweep.
pub const SAMPLE: usize = 50;
/// A sweep forgetting at least this many songs, and at least [`HOLD_SHARE`] of
/// them all, waits for an admin.
pub const HOLD_MIN: usize = 50;
/// The share of songs a sweep must forget to be held.
pub const HOLD_SHARE: f64 = 0.10;

/// Whether forgetting *missing* of *total* songs looks like a folder that is
/// away rather than files that were deleted.
pub fn should_hold(missing: usize, total: usize) -> bool {
    missing >= HOLD_MIN && (missing as f64) >= HOLD_SHARE * (total.max(1) as f64)
}

/// The sweeps' results, kept across restarts.
#[derive(Debug, Default)]
pub struct ReconcileLog {
    path: RwLock<Option<PathBuf>>,
    data: Mutex<Map<String, Value>>,
}

/// The three parts of the monitor page's reconcile view.
#[derive(Debug, Clone, PartialEq)]
pub struct ReconcileStatus {
    /// The last sweep's summary (`None` until one ran).
    pub last: Option<Value>,
    /// The held sweep (`None` when the last sweep forgot as usual).
    pub held: Option<Value>,
    /// The songs forgotten lately, newest first.
    pub removed: Vec<Value>,
}

impl ReconcileStatus {
    /// The status as the route's JSON body carries it.
    pub fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("last".into(), self.last.clone().unwrap_or(Value::Null));
        object.insert("held".into(), self.held.clone().unwrap_or(Value::Null));
        object.insert("removed".into(), Value::Array(self.removed.clone()));
        Value::Object(object)
    }
}

impl ReconcileLog {
    /// A fresh log with no file (nothing is persisted).
    pub fn new() -> Self {
        ReconcileLog {
            path: RwLock::new(None),
            data: Mutex::new(Map::new()),
        }
    }

    /// Point the log at *path* and load whatever was left there. An unreadable
    /// file is treated as empty (best effort).
    pub fn configure(&self, path: Option<&Path>) {
        let target = path.map(Path::to_path_buf);
        let mut data = Map::new();
        if let Some(target) = &target
            && let Ok(raw) = std::fs::read_to_string(target)
            && let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&raw)
        {
            data = object;
        }
        *self.path.write().expect("reconcile log path lock") = target;
        *self.data.lock().expect("reconcile log lock") = data;
    }

    fn save_locked(&self, data: &Map<String, Value>) {
        let guard = self.path.read().expect("reconcile log path lock");
        let Some(path) = guard.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, Value::Object(data.clone()).to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    fn now_iso() -> String {
        downtify_db::time::now_iso()
    }

    /// A sweep ran and forgot *removed* (rows as [`Self::status`] lists them);
    /// any hold is over.
    pub fn swept(&self, checked: usize, removed: &[Value]) {
        let at = Self::now_iso();
        let mut data = self.data.lock().expect("reconcile log lock");
        let mut last = Map::new();
        last.insert("at".into(), Value::String(at.clone()));
        last.insert("checked".into(), Value::from(checked as i64));
        last.insert("removed".into(), Value::from(removed.len() as i64));
        data.insert("last".into(), Value::Object(last));
        data.remove("held");
        if !removed.is_empty() {
            let mut rows: Vec<Value> = removed
                .iter()
                .map(|row| {
                    let mut row = row.clone();
                    if let Some(object) = row.as_object_mut() {
                        object.insert("at".into(), Value::String(at.clone()));
                    }
                    row
                })
                .collect();
            let mut old = match data.get("removed") {
                Some(Value::Array(old)) => old.clone(),
                _ => Vec::new(),
            };
            rows.append(&mut old);
            rows.truncate(KEEP);
            data.insert("removed".into(), Value::Array(rows));
        }
        self.save_locked(&data);
    }

    /// A sweep found *missing* songs but forgot none of them.
    pub fn held(&self, checked: usize, missing: &[Value]) {
        let at = Self::now_iso();
        let mut data = self.data.lock().expect("reconcile log lock");
        let mut last = Map::new();
        last.insert("at".into(), Value::String(at.clone()));
        last.insert("checked".into(), Value::from(checked as i64));
        last.insert("removed".into(), Value::from(0));
        last.insert("held".into(), Value::from(missing.len() as i64));
        data.insert("last".into(), Value::Object(last));
        let mut held = Map::new();
        held.insert("at".into(), Value::String(at));
        held.insert("count".into(), Value::from(missing.len() as i64));
        held.insert("checked".into(), Value::from(checked as i64));
        held.insert(
            "songs".into(),
            Value::Array(missing.iter().take(SAMPLE).cloned().collect()),
        );
        data.insert("held".into(), Value::Object(held));
        self.save_locked(&data);
    }

    /// `{last, held, removed}` for the Monitor page.
    pub fn status(&self) -> ReconcileStatus {
        let data = self.data.lock().expect("reconcile log lock");
        ReconcileStatus {
            last: data.get("last").cloned(),
            held: data.get("held").cloned(),
            removed: match data.get("removed") {
                Some(Value::Array(rows)) => rows.clone(),
                _ => Vec::new(),
            },
        }
    }

    /// Forget the list of forgotten songs (the hold stays).
    pub fn clear(&self) {
        let mut data = self.data.lock().expect("reconcile log lock");
        if data.remove("removed").is_some() {
            self.save_locked(&data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-reconcile-log-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_small_sweep_is_never_held() {
        assert!(!should_hold(0, 0));
        assert!(!should_hold(49, 100));
        assert!(!should_hold(50, 600));
        assert!(should_hold(50, 100));
        assert!(should_hold(60, 100));
    }

    #[test]
    fn a_sweep_records_what_it_forgot_and_survives_a_reload() {
        let temp = TempDir::new("swept");
        let path = temp.0.join(FILE_NAME);
        let log = ReconcileLog::new();
        log.configure(Some(&path));

        log.swept(
            10,
            &[
                json!({"playlist_id": 1, "track_id": "a", "filename": "A.mp3"}),
                json!({"playlist_id": 1, "track_id": "b", "filename": "B.mp3"}),
            ],
        );
        let status = log.status();
        assert_eq!(status.removed.len(), 2);
        assert!(status.held.is_none());
        assert_eq!(status.last.as_ref().unwrap()["checked"], json!(10));
        assert_eq!(status.last.as_ref().unwrap()["removed"], json!(2));
        assert!(status.removed[0].get("at").is_some());

        // A fresh log pointed at the same file reads the same result back.
        let reloaded = ReconcileLog::new();
        reloaded.configure(Some(&path));
        let again = reloaded.status();
        assert_eq!(again.removed.len(), 2);
        assert_eq!(again.removed[0]["track_id"], json!("a"));
    }

    #[test]
    fn a_held_sweep_forgets_nothing_and_is_cleared_by_the_next_one() {
        let log = ReconcileLog::new();
        log.held(120, &[json!({"track_id": "a"}), json!({"track_id": "b"})]);
        let status = log.status();
        assert!(status.removed.is_empty());
        let held = status.held.unwrap();
        assert_eq!(held["count"], json!(2));
        assert_eq!(held["songs"].as_array().unwrap().len(), 2);
        assert_eq!(status.last.as_ref().unwrap()["held"], json!(2));

        // The next sweep that forgets normally clears the hold.
        log.swept(1, &[json!({"track_id": "c"})]);
        let status = log.status();
        assert!(status.held.is_none());
        assert_eq!(status.removed.len(), 1);
    }

    #[test]
    fn clear_drops_the_forgotten_list_but_keeps_the_hold() {
        let log = ReconcileLog::new();
        log.held(100, &[json!({"track_id": "a"})]);
        log.clear();
        let status = log.status();
        assert!(status.removed.is_empty());
        assert!(status.held.is_some());
    }

    #[test]
    fn the_removed_list_is_bounded() {
        let log = ReconcileLog::new();
        for i in 0..(KEEP + 20) {
            log.swept(0, &[json!({"track_id": i})]);
        }
        assert_eq!(log.status().removed.len(), KEEP);
    }
}
