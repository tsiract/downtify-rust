//! The download-queue store (DATA-01-3): the pending/failed jobs, the queue
//! switch and the download log.
//!
//! All four tables live in `downtify_library.db` (group [`StoreGroup::Library`]):
//!
//! * `pending_downloads` — the jobs that have not finished yet, in queue order;
//! * `failed_downloads` — the jobs that failed, with why, kept so the queue's
//!   Failed tab and **Retry failed** survive a restart (bounded to
//!   [`FAILED_LIMIT`]);
//! * `download_queue_state` — a key/value row holding the pause switch;
//! * `download_log` — one small row per attempt, for the usage page (DATA-01-3).
//!
//! This reproduces `downtify/downloads/queue.py` (`PendingDownloads`) and
//! `downtify/downloads/log.py` (`DownloadLog`).

use chrono::{Duration, Utc};

use crate::backend::Backend;
use crate::conn::{AnyRow, Value};
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// Failed jobs kept across restarts; the oldest go first past this.
pub const FAILED_LIMIT: i64 = 2000;
/// The queue-state key holding the pause switch.
pub const STATE_PAUSED: &str = "paused";
/// Longest stored failure message.
const MESSAGE_LIMIT: usize = 2000;
/// Longest stored log filename.
const FILENAME_LIMIT: usize = 1000;

/// A new file was downloaded and tagged.
pub const OUTCOME_COMPLETED: &str = "completed";
/// The song was already in the library; nothing was downloaded.
pub const OUTCOME_SKIPPED: &str = "skipped";
/// The download failed (no match, too long, a provider error …).
pub const OUTCOME_FAILED: &str = "failed";
/// The three recorded outcomes.
pub const OUTCOMES: [&str; 3] = [OUTCOME_COMPLETED, OUTCOME_SKIPPED, OUTCOME_FAILED];
/// Long enough for the longest period the usage page shows (a year).
pub const LOG_RETENTION_DAYS: i64 = 400;

/// SQLite schema for the queue tables (library group).
pub const SQLITE_QUEUE_DDL: &str = "
CREATE TABLE IF NOT EXISTS pending_downloads (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    song_id TEXT NOT NULL UNIQUE,
    song TEXT NOT NULL,
    options TEXT NOT NULL DEFAULT '{}',
    user_ids TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS failed_downloads (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    song_id TEXT NOT NULL UNIQUE,
    song TEXT NOT NULL,
    options TEXT NOT NULL DEFAULT '{}',
    user_ids TEXT NOT NULL DEFAULT '[]',
    message TEXT NOT NULL DEFAULT '',
    failed_at TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS download_queue_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// SQLite schema for the download log (library group).
pub const SQLITE_LOG_DDL: &str = "
CREATE TABLE IF NOT EXISTS download_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    outcome TEXT NOT NULL,
    provider TEXT NOT NULL DEFAULT '',
    bytes INTEGER NOT NULL DEFAULT 0,
    filename TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_download_log_at ON download_log (at);
";

/// One saved job: what the worker needs to run it again.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadJob {
    /// The stable song identity (unique in the queue).
    pub song_id: String,
    /// The resolved song metadata.
    pub song: serde_json::Value,
    /// `subdir`, `delay_seconds`, `playlist_name`, `spotify_playlist_id`,
    /// `track_order` …
    pub options: serde_json::Value,
    /// The accounts waiting on it.
    pub user_ids: Vec<i64>,
}

impl DownloadJob {
    /// A job with empty options and no waiting accounts.
    pub fn new(song_id: impl Into<String>, song: serde_json::Value) -> Self {
        DownloadJob {
            song_id: song_id.into(),
            song,
            options: serde_json::json!({}),
            user_ids: Vec::new(),
        }
    }
}

/// One saved failed job, and why it failed.
#[derive(Debug, Clone, PartialEq)]
pub struct FailedJob {
    /// The stable song identity (unique in the failed list).
    pub song_id: String,
    /// The resolved song metadata.
    pub song: serde_json::Value,
    /// The job options.
    pub options: serde_json::Value,
    /// The accounts that were waiting.
    pub user_ids: Vec<i64>,
    /// Why it failed.
    pub message: String,
    /// When it last failed (UTC ISO-8601), `""` when unknown.
    pub failed_at: String,
}

/// One row of the download log.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LogEntry {
    /// When the attempt happened (UTC ISO-8601).
    pub at: String,
    /// The outcome (`completed`/`skipped`/`failed`).
    pub outcome: String,
    /// The provider that fetched the audio.
    pub provider: String,
    /// The file size in bytes.
    pub bytes: i64,
}

/// The database copy of the queue: the pending jobs, the failed jobs and the
/// queue switch (DATA-01-3).
#[derive(Clone)]
pub struct QueueStore {
    db: Db,
}

impl QueueStore {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        QueueStore { db }
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_QUEUE_DDL).await?;
        }
        Ok(())
    }

    /// Save `jobs` at the end of the queue.
    ///
    /// A job already saved keeps its place (and its options); only the accounts
    /// waiting on it are merged in.
    pub async fn add(&self, jobs: &[DownloadJob]) -> Result<()> {
        if jobs.is_empty() {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        for job in jobs {
            let users = normalize_users(&job.user_ids);
            let inserted = conn
                .execute(
                    "INSERT INTO pending_downloads (song_id, song, options, user_ids) \
                     VALUES (?, ?, ?, ?) ON CONFLICT (song_id) DO NOTHING",
                    &[
                        Value::text(&job.song_id),
                        Value::text(encode(&job.song)),
                        Value::text(encode(&job.options)),
                        Value::text(encode_users(&users)),
                    ],
                )
                .await?;
            if inserted > 0 {
                continue;
            }
            let row = conn
                .fetch_optional(
                    "SELECT user_ids FROM pending_downloads WHERE song_id = ?",
                    &[Value::text(&job.song_id)],
                )
                .await?;
            let Some(row) = row else { continue };
            let mut merged = decode_users(&row.text("user_ids")?);
            merged.extend(users);
            let merged = normalize_users(&merged);
            conn.execute(
                "UPDATE pending_downloads SET user_ids = ? WHERE song_id = ?",
                &[
                    Value::text(encode_users(&merged)),
                    Value::text(&job.song_id),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// Drop the jobs with these ids from the pending queue.
    pub async fn forget(&self, song_ids: &[String]) -> Result<()> {
        let ids = dedupe(song_ids);
        if ids.is_empty() {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        for chunk in ids.chunks(500) {
            let marks = placeholders(chunk.len());
            let args: Vec<Value> = chunk.iter().map(Value::text).collect();
            conn.execute(
                &format!("DELETE FROM pending_downloads WHERE song_id IN ({marks})"),
                &args,
            )
            .await?;
        }
        Ok(())
    }

    /// Empty the pending queue.
    pub async fn clear(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute("DELETE FROM pending_downloads", &[]).await?;
        Ok(())
    }

    /// Every saved job, first queued first (unreadable rows skipped).
    pub async fn rows(&self) -> Result<Vec<DownloadJob>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let found = conn
            .fetch_all(
                "SELECT song_id, song, options, user_ids FROM pending_downloads ORDER BY seq",
                &[],
            )
            .await?;
        Ok(decode_jobs(&found))
    }

    /// How many jobs are pending.
    pub async fn len(&self) -> Result<i64> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional("SELECT COUNT(*) AS n FROM pending_downloads", &[])
            .await?;
        Ok(row.map(|r| r.i64("n")).transpose()?.unwrap_or(0))
    }

    /// Whether the pending queue is empty.
    pub async fn is_empty(&self) -> Result<bool> {
        Ok(self.len().await? == 0)
    }

    /// Keep `job` as failed with `message`, at the end of the list (a job
    /// failing again moves there); the accounts on it merge.
    pub async fn save_failed(&self, job: &DownloadJob, message: &str) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let mut users = normalize_users(&job.user_ids);
        if let Some(row) = conn
            .fetch_optional(
                "SELECT user_ids FROM failed_downloads WHERE song_id = ?",
                &[Value::text(&job.song_id)],
            )
            .await?
        {
            users.extend(decode_users(&row.text("user_ids")?));
            users = normalize_users(&users);
            conn.execute(
                "DELETE FROM failed_downloads WHERE song_id = ?",
                &[Value::text(&job.song_id)],
            )
            .await?;
        }
        conn.execute(
            "INSERT INTO failed_downloads (song_id, song, options, user_ids, message, failed_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
            &[
                Value::text(&job.song_id),
                Value::text(encode(&job.song)),
                Value::text(encode(&job.options)),
                Value::text(encode_users(&users)),
                Value::text(clip(message, MESSAGE_LIMIT)),
                Value::text(time::now_iso()),
            ],
        )
        .await?;
        conn.execute(
            "DELETE FROM failed_downloads WHERE seq NOT IN \
             (SELECT seq FROM failed_downloads ORDER BY seq DESC LIMIT ?)",
            &[Value::int(FAILED_LIMIT)],
        )
        .await?;
        Ok(())
    }

    /// Drop the jobs with these ids from the failed list.
    pub async fn forget_failed(&self, song_ids: &[String]) -> Result<()> {
        let ids = dedupe(song_ids);
        if ids.is_empty() {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        for chunk in ids.chunks(500) {
            let marks = placeholders(chunk.len());
            let args: Vec<Value> = chunk.iter().map(Value::text).collect();
            conn.execute(
                &format!("DELETE FROM failed_downloads WHERE song_id IN ({marks})"),
                &args,
            )
            .await?;
        }
        Ok(())
    }

    /// Empty the failed list.
    pub async fn clear_failed(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute("DELETE FROM failed_downloads", &[]).await?;
        Ok(())
    }

    /// Every saved failed job, oldest failure first.
    pub async fn failed_rows(&self) -> Result<Vec<FailedJob>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let found = conn
            .fetch_all(
                "SELECT song_id, song, options, user_ids, message, failed_at \
                 FROM failed_downloads ORDER BY seq",
                &[],
            )
            .await?;
        Ok(failed_from_rows(&found))
    }

    /// Put every saved failed job back in the queue (as if each was retried),
    /// oldest failure first; how many were moved.
    pub async fn requeue_failed(&self) -> Result<u64> {
        let failed = self.failed_rows().await?;
        if failed.is_empty() {
            return Ok(0);
        }
        let jobs: Vec<DownloadJob> = failed
            .iter()
            .map(|row| DownloadJob {
                song_id: row.song_id.clone(),
                song: row.song.clone(),
                options: row.options.clone(),
                user_ids: row.user_ids.clone(),
            })
            .collect();
        self.add(&jobs).await?;
        let ids: Vec<String> = failed.into_iter().map(|row| row.song_id).collect();
        self.forget_failed(&ids).await?;
        Ok(ids.len() as u64)
    }

    /// A saved queue setting (`download_queue_state`), or `None`.
    pub async fn state_value(&self, key: &str) -> Result<Option<String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                "SELECT value FROM download_queue_state WHERE key = ?",
                &[Value::text(key)],
            )
            .await?;
        row.map(|r| r.text("value")).transpose()
    }

    /// Save a queue setting.
    pub async fn set_state_value(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "INSERT INTO download_queue_state (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[Value::text(key), Value::text(value)],
        )
        .await?;
        Ok(())
    }

    /// The persisted pause switch.
    pub async fn paused(&self) -> Result<bool> {
        Ok(self
            .state_value(STATE_PAUSED)
            .await?
            .map(|value| value == "1")
            .unwrap_or(false))
    }

    /// Persist the pause switch.
    pub async fn set_paused(&self, value: bool) -> Result<()> {
        self.set_state_value(STATE_PAUSED, if value { "1" } else { "0" })
            .await
    }
}

/// One row per download attempt, oldest dropped after a while (DATA-01-3).
#[derive(Clone)]
pub struct DownloadLog {
    db: Db,
}

impl DownloadLog {
    /// Build the log over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        DownloadLog { db }
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_LOG_DDL).await?;
        }
        Ok(())
    }

    /// Note how one download ended; an unknown `outcome` is ignored.
    pub async fn record(
        &self,
        outcome: &str,
        provider: &str,
        size: i64,
        filename: &str,
    ) -> Result<()> {
        if !OUTCOMES.contains(&outcome) {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "INSERT INTO download_log (at, outcome, provider, bytes, filename) \
             VALUES (?, ?, ?, ?, ?)",
            &[
                Value::text(time::now_iso()),
                Value::text(outcome),
                Value::text(clip(provider, 32)),
                Value::int(size.max(0)),
                Value::text(clip(filename, FILENAME_LIMIT)),
            ],
        )
        .await?;
        Ok(())
    }

    /// Every row from `moment` on, oldest first.
    pub async fn since(&self, moment: &str) -> Result<Vec<LogEntry>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT at, outcome, provider, bytes FROM download_log \
                 WHERE at >= ? ORDER BY at",
                &[Value::text(moment)],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(LogEntry {
                    at: row.text("at")?,
                    outcome: row.text("outcome")?,
                    provider: row.text("provider")?,
                    bytes: row.i64("bytes")?,
                })
            })
            .collect()
    }

    /// When the oldest row still kept was written, if any.
    pub async fn first_at(&self) -> Result<Option<String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional("SELECT MIN(at) AS at FROM download_log", &[])
            .await?;
        Ok(row.map(|r| r.opt_text("at")).transpose()?.flatten())
    }

    /// Drop rows older than `days`; how many were removed.
    pub async fn prune(&self, days: i64) -> Result<u64> {
        let cutoff = time::format_iso(Utc::now() - Duration::days(days));
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "DELETE FROM download_log WHERE at < ?",
            &[Value::text(cutoff)],
        )
        .await
    }
}

fn decode_jobs(rows: &[AnyRow]) -> Vec<DownloadJob> {
    let mut jobs = Vec::new();
    for row in rows {
        let Ok(song_id) = row.text("song_id") else {
            continue;
        };
        let Ok(song_text) = row.text("song") else {
            continue;
        };
        let Ok(song) = serde_json::from_str::<serde_json::Value>(&song_text) else {
            tracing::warn!(song_id, "skipping unreadable saved download");
            continue;
        };
        if !song.is_object() {
            continue;
        }
        let options = row
            .text("options")
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .filter(|value| value.is_object())
            .unwrap_or_else(|| serde_json::json!({}));
        let user_ids = row
            .text("user_ids")
            .map(|text| decode_users(&text))
            .unwrap_or_default();
        jobs.push(DownloadJob {
            song_id,
            song,
            options,
            user_ids,
        });
    }
    jobs
}

fn failed_from_rows(rows: &[AnyRow]) -> Vec<FailedJob> {
    let mut jobs = Vec::new();
    for row in rows {
        let Ok(song_id) = row.text("song_id") else {
            continue;
        };
        let Ok(song_text) = row.text("song") else {
            continue;
        };
        let Ok(song) = serde_json::from_str::<serde_json::Value>(&song_text) else {
            tracing::warn!(song_id, "skipping unreadable failed download");
            continue;
        };
        if !song.is_object() {
            continue;
        }
        let options = row
            .text("options")
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .filter(|value| value.is_object())
            .unwrap_or_else(|| serde_json::json!({}));
        let user_ids = row
            .text("user_ids")
            .map(|text| decode_users(&text))
            .unwrap_or_default();
        jobs.push(FailedJob {
            song_id,
            song,
            options,
            user_ids,
            message: row.text("message").unwrap_or_default(),
            failed_at: row.text("failed_at").unwrap_or_default(),
        });
    }
    jobs
}

fn encode(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string())
}

fn encode_users(users: &[i64]) -> String {
    serde_json::to_string(users).unwrap_or_else(|_| "[]".to_string())
}

fn decode_users(raw: &str) -> Vec<i64> {
    let Ok(values) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let Some(items) = values.as_array() else {
        return Vec::new();
    };
    let mut found: Vec<i64> = items.iter().filter_map(|value| value.as_i64()).collect();
    found.retain(|uid| *uid != 0);
    found
}

/// Drop zeroes and duplicates, keeping ascending order.
fn normalize_users(users: &[i64]) -> Vec<i64> {
    let mut found: Vec<i64> = users.iter().copied().filter(|uid| *uid != 0).collect();
    found.sort_unstable();
    found.dedup();
    found
}

fn dedupe(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        if !id.is_empty() && !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

fn clip(value: &str, length: usize) -> String {
    value.chars().take(length).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    fn db() -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-queue-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        (db, dir)
    }

    async fn queue() -> (QueueStore, DownloadLog, std::path::PathBuf) {
        let (db, dir) = db();
        let queue = QueueStore::new(db.clone());
        let log = DownloadLog::new(db);
        queue.ensure_schema().await.unwrap();
        log.ensure_schema().await.unwrap();
        (queue, log, dir)
    }

    fn job(song_id: &str, users: &[i64]) -> DownloadJob {
        DownloadJob {
            song_id: song_id.to_string(),
            song: serde_json::json!({ "id": song_id, "name": "Song" }),
            options: serde_json::json!({ "subdir": "Album" }),
            user_ids: users.to_vec(),
        }
    }

    #[tokio::test]
    async fn pending_jobs_round_trip_in_queue_order() {
        let (queue, _log, dir) = queue().await;
        queue.add(&[job("a", &[1]), job("b", &[2])]).await.unwrap();
        let rows = queue.rows().await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].song_id, "a");
        assert_eq!(rows[1].song_id, "b");
        assert_eq!(rows[0].options["subdir"], "Album");
        assert_eq!(queue.len().await.unwrap(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn re_adding_keeps_place_and_merges_accounts() {
        let (queue, _log, dir) = queue().await;
        queue.add(&[job("a", &[1])]).await.unwrap();
        queue.add(&[job("a", &[2, 1, 0])]).await.unwrap();
        let rows = queue.rows().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user_ids, vec![1, 2]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn forget_and_clear_drop_pending_jobs() {
        let (queue, _log, dir) = queue().await;
        queue
            .add(&[job("a", &[]), job("b", &[]), job("c", &[])])
            .await
            .unwrap();
        queue.forget(&["b".to_string()]).await.unwrap();
        let rows = queue.rows().await.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.song_id.as_str()).collect::<Vec<_>>(),
            vec!["a", "c"]
        );
        queue.clear().await.unwrap();
        assert!(queue.is_empty().await.unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_jobs_record_and_requeue() {
        let (queue, _log, dir) = queue().await;
        queue
            .save_failed(&job("a", &[1]), "No match")
            .await
            .unwrap();
        queue.save_failed(&job("b", &[2]), "Timeout").await.unwrap();
        let failed = queue.failed_rows().await.unwrap();
        assert_eq!(failed.len(), 2);
        assert_eq!(failed[0].message, "No match");
        assert!(!failed[0].failed_at.is_empty());
        // Failing again merges accounts and moves to the end.
        queue
            .save_failed(&job("a", &[3]), "Still no match")
            .await
            .unwrap();
        let failed = queue.failed_rows().await.unwrap();
        assert_eq!(failed.len(), 2);
        assert_eq!(failed[1].song_id, "a");
        assert_eq!(failed[1].user_ids, vec![1, 3]);

        assert_eq!(queue.requeue_failed().await.unwrap(), 2);
        assert!(queue.failed_rows().await.unwrap().is_empty());
        let rows = queue.rows().await.unwrap();
        assert_eq!(rows.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_list_is_bounded() {
        let (queue, _log, dir) = queue().await;
        // Over the cap, the oldest fail out.
        for i in 0..(FAILED_LIMIT + 3) {
            queue
                .save_failed(&job(&format!("s{i}"), &[]), "x")
                .await
                .unwrap();
        }
        let failed = queue.failed_rows().await.unwrap();
        assert_eq!(failed.len() as i64, FAILED_LIMIT);
        // The three oldest are gone; the newest is kept.
        assert_eq!(failed[0].song_id, "s3");
        assert_eq!(
            failed.last().unwrap().song_id,
            format!("s{}", FAILED_LIMIT + 2)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pause_switch_round_trips() {
        let (queue, _log, dir) = queue().await;
        assert!(!queue.paused().await.unwrap());
        queue.set_paused(true).await.unwrap();
        assert!(queue.paused().await.unwrap());
        assert_eq!(
            queue.state_value(STATE_PAUSED).await.unwrap().as_deref(),
            Some("1")
        );
        queue.set_paused(false).await.unwrap();
        assert!(!queue.paused().await.unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn download_log_records_and_prunes() {
        let (queue, log, dir) = queue().await;
        let _ = &queue;
        log.record(OUTCOME_COMPLETED, "youtube", 1024, "song.mp3")
            .await
            .unwrap();
        log.record(OUTCOME_FAILED, "slskd", 0, "other.mp3")
            .await
            .unwrap();
        // Unknown outcomes are ignored.
        log.record("bogus", "x", 5, "x.mp3").await.unwrap();

        let rows = log.since("0000").await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].outcome, OUTCOME_COMPLETED);
        assert_eq!(rows[0].bytes, 1024);
        assert!(log.first_at().await.unwrap().is_some());

        assert_eq!(log.prune(LOG_RETENTION_DAYS).await.unwrap(), 0);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        assert_eq!(log.prune(0).await.unwrap(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unreadable_rows_are_skipped() {
        let (queue, _log, dir) = queue().await;
        queue.add(&[job("a", &[])]).await.unwrap();
        // A row whose song is not JSON is dropped on read, not fatal.
        let conn = queue.db.conn(StoreGroup::Library).await.unwrap();
        conn.execute(
            "INSERT INTO pending_downloads (song_id, song) VALUES ('broken', 'not json')",
            &[],
        )
        .await
        .unwrap();
        let rows = queue.rows().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].song_id, "a");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
