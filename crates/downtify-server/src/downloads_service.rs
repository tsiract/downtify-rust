//! The in-memory download-job registry (`state.download_jobs`).
//!
//! Reproduces the queue view of `downtify/services/downloads.py`: every job a
//! request has queued is kept here, keyed by its `song_id`, with the status the
//! web UI shows (`queued`, `downloading`, `done`, `error`), the progress, the
//! provider, the finished filename and the accounts waiting on it. The database
//! keeps what must survive a restart (the pending and failed jobs); this keeps
//! what the queue page reads while the process runs.
//!
//! * [`JobRegistry::register`] is `register_job`: two accounts asking for the
//!   same track share one row, a newcomer joins `user_ids`, an active job is
//!   never reset, a finished one restarts fresh.
//! * [`JobRegistry::apply`] folds a [`ProgressEvent`] into a row — the same
//!   updates `services/downloads.py`'s progress callback makes.
//! * [`JobRegistry::visible`] answers `GET /api/queue`: everyone's rows for an
//!   admin, the caller's own (plus shared rows) otherwise, `user_ids` sorted.
//!
//! Deferred with their own capabilities, and noted here so nothing looks
//! missing: the `saved_failed` marker (the failed list is read straight from
//! the queue store) and the per-job `sources` list (the downloader's
//! `source_attempts` is not ported yet).
//!
//! It also owns the pieces Focus mode needs from `services/downloads.py`: the
//! [`FailureLog`] that logs a repeated failure once, [`save_pause`] for the
//! queue's pause switch, and the pause-owner reads [`paused_by_feature`] /
//! [`admin_took_over`] (the disk guard's and the slskd outage guard's holds).
//! Python keeps a `_pause_owners` registry of callables; here the two fixed
//! owners are read directly, since nothing else registers one.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use downtify_db::store::QueueStore;
use downtify_download::progress::{ProgressEvent, STATUS_DOWNLOADING, STATUS_QUEUED};
use serde_json::{Value, json};

use crate::state::AppState;

/// The job finished (or was skipped).
pub const STATUS_DONE: &str = "done";
/// The job failed.
pub const STATUS_ERROR: &str = "error";

/// One row per waiting or finished download, in the order first queued.
struct Registry {
    order: Vec<String>,
    jobs: HashMap<String, Value>,
}

/// The queue rows every request on `GET /api/queue` reads.
pub struct JobRegistry {
    inner: Mutex<Registry>,
    counter: AtomicU64,
}

impl Default for JobRegistry {
    fn default() -> Self {
        JobRegistry::new()
    }
}

impl JobRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        JobRegistry {
            inner: Mutex::new(Registry {
                order: Vec::new(),
                jobs: HashMap::new(),
            }),
            counter: AtomicU64::new(0),
        }
    }

    /// Register a job (`register_job`): join the running one when there is one,
    /// restart a finished one, and record `user_id` as a waiter.
    pub fn register(&self, song: &Value, status: &str, user_id: i64) -> String {
        let key = song_key(song)
            .unwrap_or_else(|| format!("song-{}", self.counter.fetch_add(1, Ordering::Relaxed)));
        let mut inner = self.inner.lock().expect("job registry lock");
        if !inner.jobs.contains_key(&key) {
            inner.order.push(key.clone());
            let users = if user_id != 0 {
                vec![user_id]
            } else {
                Vec::new()
            };
            inner
                .jobs
                .insert(key.clone(), blank_row(song, status, &users));
        } else {
            let finished = inner
                .jobs
                .get(&key)
                .and_then(|row| row.get("status"))
                .and_then(Value::as_str)
                .is_none_or(|current| current != STATUS_QUEUED && current != STATUS_DOWNLOADING);
            let row = inner.jobs.get_mut(&key).expect("row exists");
            if finished {
                *row = blank_row(song, status, &[]);
            }
            if user_id != 0 {
                let mut users = row_users(row);
                users.insert(user_id);
                insert_users(row, users);
            }
        }
        key
    }

    /// Fold a progress report into the row it names, creating it when the job
    /// was queued by something this process did not register (a restored job).
    pub fn apply(&self, event: &ProgressEvent) {
        let mut inner = self.inner.lock().expect("job registry lock");
        if !inner.jobs.contains_key(&event.song_id) {
            inner.order.push(event.song_id.clone());
            inner.jobs.insert(
                event.song_id.clone(),
                blank_row(&event.song, STATUS_QUEUED, &[]),
            );
        }
        let row = inner.jobs.get_mut(&event.song_id).expect("row exists");
        let Some(map) = row.as_object_mut() else {
            return;
        };
        if event.song.is_object() {
            map.insert("song".into(), event.song.clone());
        }
        map.insert("status".into(), Value::String(event.status.clone()));
        map.insert("progress".into(), json!(event.progress));
        map.insert("message".into(), Value::String(event.message.clone()));
        if !event.provider.is_empty() {
            map.insert("provider".into(), Value::String(event.provider.clone()));
        }
        // A finished row keeps its filename; a later report never clears it.
        if !event.filename.is_empty() {
            map.insert("filename".into(), Value::String(event.filename.clone()));
        }
        if !event.user_ids.is_empty() {
            let mut users = row_users(row);
            users.extend(event.user_ids.iter().copied().filter(|id| *id != 0));
            insert_users(row, users);
        }
    }

    /// Whether this registry already holds `song_id`.
    pub fn contains(&self, song_id: &str) -> bool {
        self.inner
            .lock()
            .expect("job registry lock")
            .jobs
            .contains_key(song_id)
    }

    /// The ids among `song_ids` whose row is still `queued` or `downloading`
    /// (the `running` set of the "Still missing" list).
    pub fn running_among(&self, song_ids: &[String]) -> HashSet<String> {
        let inner = self.inner.lock().expect("job registry lock");
        song_ids
            .iter()
            .filter(|song_id| {
                inner
                    .jobs
                    .get(*song_id)
                    .and_then(|row| row.get("status"))
                    .and_then(Value::as_str)
                    .is_some_and(|status| status == STATUS_QUEUED || status == STATUS_DOWNLOADING)
            })
            .cloned()
            .collect()
    }

    /// Whether any row is still `queued` or `downloading` — the Python
    /// `any(j.get('status') in {'queued', 'downloading'} …)` check
    /// `_set_library_only` runs before turning library-only mode on.
    pub fn any_running(&self) -> bool {
        let inner = self.inner.lock().expect("job registry lock");
        inner.jobs.values().any(|row| {
            row.get("status")
                .and_then(Value::as_str)
                .is_some_and(|status| status == STATUS_QUEUED || status == STATUS_DOWNLOADING)
        })
    }

    /// The rows a request may see, in the order first queued, each with its
    /// `user_ids` list sorted (the caller adds `position`).
    pub fn visible(&self, admin: bool, user_id: i64) -> Vec<Value> {
        let inner = self.inner.lock().expect("job registry lock");
        let mut rows = Vec::new();
        for key in &inner.order {
            let Some(row) = inner.jobs.get(key) else {
                continue;
            };
            if !visible_to(row, admin, user_id) {
                continue;
            }
            let mut row = row.clone();
            let mut users: Vec<i64> = row_users(&row).into_iter().collect();
            users.sort_unstable();
            if let Some(map) = row.as_object_mut() {
                map.insert("user_ids".into(), json!(users));
            }
            rows.push(row);
        }
        rows
    }

    /// Drop every row.
    pub fn clear_all(&self) {
        let mut inner = self.inner.lock().expect("job registry lock");
        inner.order.clear();
        inner.jobs.clear();
    }

    /// Drop the rows a request may see; the ids dropped.
    pub fn take_visible(&self, admin: bool, user_id: i64) -> Vec<String> {
        let mut inner = self.inner.lock().expect("job registry lock");
        let keys: Vec<String> = inner
            .order
            .iter()
            .filter(|key| {
                inner
                    .jobs
                    .get(*key)
                    .is_some_and(|row| visible_to(row, admin, user_id))
            })
            .cloned()
            .collect();
        for key in &keys {
            inner.jobs.remove(key);
        }
        let Registry { order, jobs } = &mut *inner;
        order.retain(|key| jobs.contains_key(key));
        keys
    }

    /// Drop the finished (`done`) rows a request may see; how many.
    pub fn take_completed(&self, admin: bool, user_id: i64) -> usize {
        let mut inner = self.inner.lock().expect("job registry lock");
        let keys: Vec<String> = inner
            .order
            .iter()
            .filter(|key| {
                inner.jobs.get(*key).is_some_and(|row| {
                    row.get("status").and_then(Value::as_str) == Some(STATUS_DONE)
                        && visible_to(row, admin, user_id)
                })
            })
            .cloned()
            .collect();
        let count = keys.len();
        for key in &keys {
            inner.jobs.remove(key);
        }
        let Registry { order, jobs } = &mut *inner;
        order.retain(|key| jobs.contains_key(key));
        count
    }

    /// Drop one visible row; whether it was there and visible.
    pub fn remove(&self, song_id: &str, admin: bool, user_id: i64) -> bool {
        let mut inner = self.inner.lock().expect("job registry lock");
        let Some(row) = inner.jobs.get(song_id) else {
            return false;
        };
        if !visible_to(row, admin, user_id) {
            return false;
        }
        inner.jobs.remove(song_id);
        inner.order.retain(|key| key != song_id);
        true
    }
}

// ── The queue pause switch, its savers and the pause owners ──────────────

/// The saved queue rows Focus reads and writes (`state.pending_downloads`).
///
/// Boxed futures keep it object-safe without an `async-trait` crate; the tests
/// inject a double whose writes can be made to fail, exactly as the Python
/// tests swap `state.pending_downloads` for a `Store`.
pub trait FocusStore: Send + Sync {
    fn state_value<'a>(
        &'a self,
        key: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>>;

    fn set_state_value<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

    fn paused(&self) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>>;

    fn set_paused(
        &self,
        value: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
}

impl FocusStore for QueueStore {
    fn state_value<'a>(
        &'a self,
        key: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + 'a>> {
        Box::pin(async move {
            QueueStore::state_value(self, key)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn set_state_value<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            QueueStore::set_state_value(self, key, value)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn paused(&self) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>> {
        Box::pin(async move {
            QueueStore::paused(self)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn set_paused(
        &self,
        value: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            QueueStore::set_paused(self, value)
                .await
                .map_err(|err| err.to_string())
        })
    }
}

/// Logs a repeated failure once, then quietly (`FailureLog`).
pub struct FailureLog {
    message: String,
    failing: bool,
}

impl FailureLog {
    /// Build with the message to log (`FailureLog.__init__`).
    pub fn new(message: &str) -> Self {
        FailureLog {
            message: message.to_string(),
            failing: false,
        }
    }

    /// Note a failure: the first at ERROR, the repeats at DEBUG (`failed`).
    pub fn failed(&mut self, detail: &str) {
        if self.failing {
            tracing::debug!("{}, still: {}", self.message, detail);
        } else {
            tracing::error!("{}: {}", self.message, detail);
            self.failing = true;
        }
    }

    /// Note that it worked: the next failure logs at ERROR again (`worked`).
    pub fn worked(&mut self) {
        self.failing = false;
    }
}

/// The log for the queue-pause save (`_pause_save_log`).
static PAUSE_SAVE_LOG: LazyLock<Mutex<FailureLog>> =
    LazyLock::new(|| Mutex::new(FailureLog::new("Could not save the queue pause")));

/// Save the queue's pause switch (`save_pause`); whether it saved.
///
/// Python guards the write with a thread lock and runs it off the loop; the
/// store is a serialized handle here, so neither is needed.
pub async fn save_pause(state: &AppState, store: &dyn FocusStore) -> bool {
    match store.set_paused(state.queue_pause.paused()).await {
        Ok(()) => {
            PAUSE_SAVE_LOG.lock().expect("pause save log").worked();
            true
        }
        Err(err) => {
            PAUSE_SAVE_LOG.lock().expect("pause save log").failed(&err);
            false
        }
    }
}

/// Whether a feature (the disk guard or the slskd outage guard) is holding the
/// queue, so a pause is not the user's (`paused_by_feature`).
pub fn paused_by_feature(state: &AppState) -> bool {
    state.disk.guard().holding() || state.slskd_outage.paused_by_outage()
}

/// Let go of every feature's hold, because an admin is deciding by hand
/// (`admin_took_over`).
pub fn admin_took_over(state: &AppState) {
    state.disk.guard().admin_took_over();
    state.slskd_outage.admin_took_over();
}

/// A fresh row in the shape the queue page reads (`register_job`).
fn blank_row(song: &Value, status: &str, users: &[i64]) -> Value {
    json!({
        "song": song,
        "status": status,
        "progress": 0,
        "message": "",
        "provider": "",
        "filename": Value::Null,
        "user_ids": users,
    })
}

/// The accounts waiting on a row, however it stores them (`job_users`).
fn row_users(row: &Value) -> HashSet<i64> {
    let mut users = HashSet::new();
    if let Some(items) = row.get("user_ids").and_then(Value::as_array) {
        for item in items {
            if let Some(id) = item.as_i64()
                && id != 0
            {
                users.insert(id);
            }
        }
    } else if let Some(id) = row.get("user_id").and_then(Value::as_i64)
        && id != 0
    {
        users.insert(id);
    }
    users
}

/// Replace a row's waiter list with `users`, sorted ascending.
fn insert_users(row: &mut Value, users: HashSet<i64>) {
    let mut list: Vec<i64> = users.into_iter().collect();
    list.sort_unstable();
    if let Some(map) = row.as_object_mut() {
        map.insert("user_ids".into(), json!(list));
    }
}

/// Whether a request may see a row (`_queue_job_visible`): everyone for an
/// admin, a waiter otherwise (an ownerless row is admin-only).
fn visible_to(row: &Value, admin: bool, user_id: i64) -> bool {
    admin || row_users(row).contains(&user_id)
}

/// The queue key of a song: its `song_id`, else its `url`.
fn song_key(song: &Value) -> Option<String> {
    ["song_id", "url"].iter().find_map(|field| {
        song.get(*field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_download::progress::STATUS_DONE as EV_DONE;

    fn song(id: &str) -> Value {
        json!({ "song_id": id, "name": "Song" })
    }

    #[test]
    fn a_newcomer_joins_the_running_job() {
        let registry = JobRegistry::new();
        let key = registry.register(&song("a"), STATUS_QUEUED, 1);
        assert_eq!(key, "a");
        registry.register(&song("a"), STATUS_QUEUED, 2);
        let rows = registry.visible(true, 0);
        assert_eq!(rows.len(), 1, "one row per song id");
        assert_eq!(rows[0]["user_ids"], json!([1, 2]));
        assert_eq!(rows[0]["status"], STATUS_QUEUED);
    }

    #[test]
    fn a_finished_job_restarts_fresh() {
        let registry = JobRegistry::new();
        registry.register(&song("a"), STATUS_QUEUED, 1);
        registry.apply(
            &ProgressEvent::new("a", song("a"), EV_DONE)
                .with_progress(100.0)
                .with_filename("Songs/a.mp3"),
        );
        // A new ask on the finished job starts it over.
        registry.register(&song("a"), STATUS_QUEUED, 3);
        let rows = registry.visible(true, 0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], STATUS_QUEUED);
        assert_eq!(rows[0]["progress"], 0);
        assert_eq!(rows[0]["filename"], Value::Null);
        assert_eq!(rows[0]["user_ids"], json!([3]));
    }

    #[test]
    fn a_progress_report_updates_without_clearing_the_waiters() {
        let registry = JobRegistry::new();
        registry.register(&song("a"), STATUS_QUEUED, 7);
        // The downloader's percent reports carry no waiters; they must not
        // wipe the ones the job was registered with.
        registry.apply(
            &ProgressEvent::new("a", song("a"), STATUS_DOWNLOADING)
                .with_progress(42.0)
                .with_message("youtube"),
        );
        let rows = registry.visible(true, 0);
        assert_eq!(rows[0]["progress"], 42.0);
        assert_eq!(rows[0]["message"], "youtube");
        assert_eq!(rows[0]["user_ids"], json!([7]));
    }

    #[test]
    fn a_user_sees_their_own_and_shared_jobs_only() {
        let registry = JobRegistry::new();
        registry.register(&song("a"), STATUS_QUEUED, 1);
        registry.register(&song("b"), STATUS_QUEUED, 2);
        registry.register(&song("c"), STATUS_QUEUED, 3);
        registry.register(&song("c"), STATUS_QUEUED, 2); // shared with 2

        let mine = registry.visible(false, 2);
        assert_eq!(
            mine.iter()
                .map(|row| row["song"]["song_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["b", "c"]
        );
        // An admin sees everyone's.
        assert_eq!(registry.visible(true, 0).len(), 3);
        // An ownerless job is admin-only.
        let registry = JobRegistry::new();
        registry.register(&song("d"), STATUS_QUEUED, 0);
        assert!(registry.visible(false, 5).is_empty());
        assert_eq!(registry.visible(true, 0).len(), 1);
    }

    #[test]
    fn completed_removal_keeps_unfinished_rows() {
        let registry = JobRegistry::new();
        registry.register(&song("a"), STATUS_QUEUED, 1);
        registry.register(&song("b"), STATUS_QUEUED, 1);
        registry.apply(&ProgressEvent::new("a", song("a"), EV_DONE).with_progress(100.0));
        assert_eq!(registry.take_completed(true, 0), 1);
        let rows = registry.visible(true, 0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["song"]["song_id"], "b");
    }

    #[test]
    fn visibility_gates_removal() {
        let registry = JobRegistry::new();
        registry.register(&song("a"), STATUS_QUEUED, 1);
        registry.register(&song("b"), STATUS_QUEUED, 2);
        assert!(!registry.remove("a", false, 2));
        assert!(registry.remove("a", false, 1));
        assert!(registry.remove("b", true, 0));
        assert!(registry.visible(true, 0).is_empty());

        // A non-admin clear drops only their own rows.
        registry.register(&song("c"), STATUS_QUEUED, 1);
        registry.register(&song("d"), STATUS_QUEUED, 2);
        let dropped = registry.take_visible(false, 1);
        assert_eq!(dropped, vec!["c".to_string()]);
        assert_eq!(registry.visible(true, 0).len(), 1);
    }
}
