//! Storage for library upgrade runs, their queue and what was checked.
//!
//! The Rust home of `downtify/upgrade/store.py`. A library upgrade can take
//! hours, so the queue lives in `downtify_library.db` rather than in memory:
//! stopping the container mid-run and starting it again resumes where it left
//! off. The same database remembers when each track was last looked at, so a
//! second run doesn't ask iTunes and Spotify about tracks that were already
//! checked.
//!
//! Three tables (library group):
//!
//! * `library_upgrade_runs` — one row per run (its state, categories, options,
//!   totals and the summary the scan computed once);
//! * `library_upgrade_jobs` — the queued tracks of a run, one row per track
//!   (`run_id`, `stored_path`), with the per-track status, stage and what was
//!   changed;
//! * `library_upgrade_checks` — one row per track **and category**: repairing
//!   artwork says nothing about whether the track's lyrics were ever looked
//!   for, so a later run for another category must not treat the track as
//!   already handled.
//!
//! On PostgreSQL migration `0006` created the same tables; on SQLite
//! [`LibraryUpgradeStore::ensure_schema`] creates them.

use std::collections::HashMap;

use chrono::{Duration, NaiveDateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value as Json, json};

use crate::backend::Backend;
use crate::conn::{AnyRow, Conn, Value};
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

// ── Run states ────────────────────────────────────────────────────────
/// A run is enumerating the library.
pub const STATE_SCANNING: &str = "scanning";
/// The scan finished; the run is ready to start.
pub const STATE_READY: &str = "ready";
/// The run is working through its queue.
pub const STATE_RUNNING: &str = "running";
/// The run was paused and keeps its queue.
pub const STATE_PAUSED: &str = "paused";
/// The run finished.
pub const STATE_DONE: &str = "done";
/// The run was cancelled or a scan was cut short.
pub const STATE_CANCELLED: &str = "cancelled";

/// States a run can still be resumed from after a restart.
pub const LIVE_STATES: [&str; 4] = [STATE_SCANNING, STATE_READY, STATE_RUNNING, STATE_PAUSED];

// ── Job states ────────────────────────────────────────────────────────
/// Waiting to be claimed.
pub const JOB_QUEUED: &str = "queued";
/// Claimed and being worked on.
pub const JOB_RUNNING: &str = "running";
/// Finished with a change.
pub const JOB_DONE: &str = "done";
/// Nothing to do (or skipped).
pub const JOB_SKIPPED: &str = "skipped";
/// The job failed.
pub const JOB_FAILED: &str = "failed";

/// SQLite schema for the three library-upgrade tables (library group).
pub const SQLITE_LIBRARY_UPGRADE_DDL: &str = "
CREATE TABLE IF NOT EXISTS library_upgrade_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    state TEXT NOT NULL,
    categories TEXT NOT NULL DEFAULT '[]',
    options TEXT NOT NULL DEFAULT '{}',
    total_tracks INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER NOT NULL DEFAULT 0,
    summary TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    finished_at TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS library_upgrade_jobs (
    run_id INTEGER NOT NULL,
    stored_path TEXT NOT NULL,
    status TEXT NOT NULL,
    stage TEXT NOT NULL DEFAULT '',
    categories TEXT NOT NULL DEFAULT '[]',
    size_bytes INTEGER NOT NULL DEFAULT 0,
    title TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT '',
    changed TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (run_id, stored_path)
);
CREATE INDEX IF NOT EXISTS idx_upgrade_jobs_status
    ON library_upgrade_jobs (run_id, status);
CREATE TABLE IF NOT EXISTS library_upgrade_checks (
    stored_path TEXT NOT NULL,
    category TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    app_version TEXT NOT NULL DEFAULT '',
    artwork_px INTEGER NOT NULL DEFAULT 0,
    artwork_source TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (stored_path, category)
);
";

/// One upgrade run (`library_upgrade_runs`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpgradeRun {
    pub id: i64,
    pub state: String,
    pub categories: Vec<String>,
    pub options: Json,
    pub total_tracks: i64,
    pub total_bytes: i64,
    pub summary: Json,
    pub created_at: String,
    pub finished_at: String,
}

/// One queued track of a run (`library_upgrade_jobs`). `file` is the stored
/// path the legacy build calls `stored_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpgradeJob {
    pub file: String,
    pub status: String,
    pub stage: String,
    pub categories: Vec<String>,
    pub size: i64,
    pub title: String,
    pub artist: String,
    pub detail: String,
    pub changed: Vec<String>,
    pub updated_at: String,
}

/// A track to queue; only `file` is required (the legacy build reads a dict and
/// defaults the rest).
#[derive(Debug, Clone, Default)]
pub struct JobInput {
    pub file: String,
    pub categories: Vec<String>,
    pub size: i64,
    pub title: String,
    pub artist: String,
}

/// What `counts` reports for a run (legacy keys).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpgradeCounts {
    pub total: i64,
    pub queued: i64,
    pub running: i64,
    pub completed: i64,
    pub skipped: i64,
    pub failed: i64,
    pub finished: i64,
    pub processed_bytes: i64,
}

/// What was last recorded for a track and one category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpgradeCheck {
    pub checked_at: String,
    pub app_version: String,
    pub artwork_px: i64,
    pub artwork_source: String,
}

/// Of a run's tracks queued for lyrics: how many got them (`added`), came back
/// without (`not_found`), failed, or are still to go (`pending`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LyricsOutcome {
    pub added: i64,
    pub not_found: i64,
    pub failed: i64,
    pub pending: i64,
}

/// Runs, their queued tracks, and per-track check history.
#[derive(Clone)]
pub struct LibraryUpgradeStore {
    db: Db,
}

impl LibraryUpgradeStore {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        LibraryUpgradeStore { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend (PostgreSQL gets it from the
    /// migration runner).
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_LIBRARY_UPGRADE_DDL).await?;
        }
        Ok(())
    }

    // ── Runs ──────────────────────────────────────────────────────────

    /// Start a new run in [`STATE_SCANNING`]; returns its id.
    pub async fn create_run(&self, categories: &[String], options: &Json) -> Result<i64> {
        self.conn()
            .await?
            .insert_returning_id(
                "INSERT INTO library_upgrade_runs \
                 (state, categories, options, created_at) VALUES (?, ?, ?, ?)",
                &[
                    Value::text(STATE_SCANNING),
                    Value::text(json!(categories).to_string()),
                    Value::text(options.to_string()),
                    Value::text(time::now_iso()),
                ],
            )
            .await
    }

    /// The most recent run, if any.
    pub async fn latest_run(&self) -> Result<Option<UpgradeRun>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT * FROM library_upgrade_runs ORDER BY id DESC LIMIT 1",
                &[],
            )
            .await?;
        row.as_ref().map(run_from_row).transpose()
    }

    /// One run by id.
    pub async fn get_run(&self, run_id: i64) -> Result<Option<UpgradeRun>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT * FROM library_upgrade_runs WHERE id = ?",
                &[Value::int(run_id)],
            )
            .await?;
        row.as_ref().map(run_from_row).transpose()
    }

    /// Move a run to `state`; a done/cancelled run gets its `finished_at` set.
    pub async fn set_state(&self, run_id: i64, state: &str) -> Result<()> {
        let finished = if state == STATE_DONE || state == STATE_CANCELLED {
            time::now_iso()
        } else {
            String::new()
        };
        self.conn()
            .await?
            .execute(
                "UPDATE library_upgrade_runs SET state = ?, finished_at = ? WHERE id = ?",
                &[
                    Value::text(state),
                    Value::text(finished),
                    Value::int(run_id),
                ],
            )
            .await?;
        Ok(())
    }

    /// Replace a run's categories.
    pub async fn set_categories(&self, run_id: i64, categories: &[String]) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE library_upgrade_runs SET categories = ? WHERE id = ?",
                &[
                    Value::text(json!(categories).to_string()),
                    Value::int(run_id),
                ],
            )
            .await?;
        Ok(())
    }

    /// Store what the scan found. It can't change after the scan, and every
    /// progress message carries it, so it is computed once here rather than
    /// aggregated out of tens of thousands of job rows on each broadcast.
    pub async fn set_summary(&self, run_id: i64, summary: &Json) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE library_upgrade_runs SET summary = ? WHERE id = ?",
                &[Value::text(summary.to_string()), Value::int(run_id)],
            )
            .await?;
        Ok(())
    }

    /// Set a run's totals.
    pub async fn set_totals(&self, run_id: i64, tracks: i64, size_bytes: i64) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE library_upgrade_runs SET total_tracks = ?, total_bytes = ? WHERE id = ?",
                &[
                    Value::int(tracks),
                    Value::int(size_bytes),
                    Value::int(run_id),
                ],
            )
            .await?;
        Ok(())
    }

    // ── Queue ─────────────────────────────────────────────────────────

    /// Queue `jobs`, skipping any track already queued for this run. Returns
    /// the number of rows offered (matching the legacy build, which returns the
    /// list length even when a conflict leaves the row in place).
    pub async fn add_jobs(&self, run_id: i64, jobs: &[JobInput]) -> Result<usize> {
        if jobs.is_empty() {
            return Ok(0);
        }
        let conn = self.conn().await?;
        let now = time::now_iso();
        for job in jobs {
            conn.execute(
                "INSERT INTO library_upgrade_jobs \
                 (run_id, stored_path, status, categories, size_bytes, title, artist, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (run_id, stored_path) DO NOTHING",
                &[
                    Value::int(run_id),
                    Value::text(&job.file),
                    Value::text(JOB_QUEUED),
                    Value::text(json!(job.categories).to_string()),
                    Value::int(job.size),
                    Value::text(&job.title),
                    Value::text(&job.artist),
                    Value::text(&now),
                ],
            )
            .await?;
        }
        Ok(jobs.len())
    }

    /// Claim the next queued track, marking it running.
    ///
    /// The read and the update are separate statements; the update is guarded on
    /// `status = queued` so two claimers never take the same track — the loser
    /// sees zero affected rows and tries the next one. (The legacy build takes a
    /// row lock inside a transaction; a self-hosted install runs one worker, so
    /// the guarded update gives the same "claimed once" contract.)
    pub async fn take_next(&self, run_id: i64) -> Result<Option<UpgradeJob>> {
        let conn = self.conn().await?;
        loop {
            let row = conn
                .fetch_optional(
                    "SELECT * FROM library_upgrade_jobs \
                     WHERE run_id = ? AND status = ? ORDER BY stored_path LIMIT 1",
                    &[Value::int(run_id), Value::text(JOB_QUEUED)],
                )
                .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let mut job = job_from_row(&row)?;
            let updated = conn
                .execute(
                    "UPDATE library_upgrade_jobs SET status = ?, updated_at = ? \
                     WHERE run_id = ? AND stored_path = ? AND status = ?",
                    &[
                        Value::text(JOB_RUNNING),
                        Value::text(time::now_iso()),
                        Value::int(run_id),
                        Value::text(&job.file),
                        Value::text(JOB_QUEUED),
                    ],
                )
                .await?;
            if updated == 1 {
                job.status = JOB_RUNNING.to_string();
                return Ok(Some(job));
            }
            // Another worker claimed this track between the read and the update.
        }
    }

    /// Record the stage a job is at.
    pub async fn set_stage(&self, run_id: i64, stored_path: &str, stage: &str) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE library_upgrade_jobs SET stage = ?, updated_at = ? \
                 WHERE run_id = ? AND stored_path = ?",
                &[
                    Value::text(stage),
                    Value::text(time::now_iso()),
                    Value::int(run_id),
                    Value::text(stored_path),
                ],
            )
            .await?;
        Ok(())
    }

    /// Finish a job: its status, the detail (capped at 500 characters, as the
    /// legacy build does) and what changed.
    pub async fn finish_job(
        &self,
        run_id: i64,
        stored_path: &str,
        status: &str,
        detail: &str,
        changed: &[String],
    ) -> Result<()> {
        let detail: String = detail.chars().take(500).collect();
        self.conn()
            .await?
            .execute(
                "UPDATE library_upgrade_jobs \
                 SET status = ?, stage = '', detail = ?, changed = ?, updated_at = ? \
                 WHERE run_id = ? AND stored_path = ?",
                &[
                    Value::text(status),
                    Value::text(detail),
                    Value::text(json!(changed).to_string()),
                    Value::text(time::now_iso()),
                    Value::int(run_id),
                    Value::text(stored_path),
                ],
            )
            .await?;
        Ok(())
    }

    /// Put jobs interrupted by a restart back in the queue; returns how many.
    pub async fn requeue_running(&self, run_id: i64) -> Result<u64> {
        self.conn()
            .await?
            .execute(
                "UPDATE library_upgrade_jobs SET status = ?, stage = '', updated_at = ? \
                 WHERE run_id = ? AND status = ?",
                &[
                    Value::text(JOB_QUEUED),
                    Value::text(time::now_iso()),
                    Value::int(run_id),
                    Value::text(JOB_RUNNING),
                ],
            )
            .await
    }

    /// The per-status counts of a run, and the bytes of its finished tracks.
    pub async fn counts(&self, run_id: i64) -> Result<UpgradeCounts> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT status, COUNT(*) AS n, COALESCE(SUM(size_bytes), 0) AS bytes \
                 FROM library_upgrade_jobs WHERE run_id = ? GROUP BY status",
                &[Value::int(run_id)],
            )
            .await?;
        let mut by_status: HashMap<String, i64> = HashMap::new();
        let mut done_bytes = 0i64;
        for row in &rows {
            let status = row.text("status")?;
            let n = row.i64("n")?;
            by_status.insert(status.clone(), n);
            if status == JOB_DONE || status == JOB_SKIPPED || status == JOB_FAILED {
                done_bytes += row.i64("bytes")?;
            }
        }
        let get = |key: &str| -> i64 { by_status.get(key).copied().unwrap_or(0) };
        let completed = get(JOB_DONE);
        let skipped = get(JOB_SKIPPED);
        let failed = get(JOB_FAILED);
        Ok(UpgradeCounts {
            total: by_status.values().sum(),
            queued: get(JOB_QUEUED),
            running: get(JOB_RUNNING),
            completed,
            skipped,
            failed,
            finished: completed + skipped + failed,
            processed_bytes: done_bytes,
        })
    }

    /// A run's jobs, most recently updated first, optionally filtered by status.
    pub async fn jobs(
        &self,
        run_id: i64,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Vec<UpgradeJob>> {
        let conn = self.conn().await?;
        let rows = match status {
            Some(status) => {
                conn.fetch_all(
                    "SELECT * FROM library_upgrade_jobs WHERE run_id = ? AND status = ? \
                     ORDER BY updated_at DESC, stored_path LIMIT ?",
                    &[Value::int(run_id), Value::text(status), Value::int(limit)],
                )
                .await?
            }
            None => {
                conn.fetch_all(
                    "SELECT * FROM library_upgrade_jobs WHERE run_id = ? \
                     ORDER BY updated_at DESC, stored_path LIMIT ?",
                    &[Value::int(run_id), Value::int(limit)],
                )
                .await?
            }
        };
        rows.iter().map(job_from_row).collect()
    }

    /// Drop a run's queued tracks.
    pub async fn delete_run_jobs(&self, run_id: i64) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM library_upgrade_jobs WHERE run_id = ?",
                &[Value::int(run_id)],
            )
            .await?;
        Ok(())
    }

    // ── Per-track check history ───────────────────────────────────────

    /// Remember that these categories were just looked at for a track. A bigger
    /// `artwork_px` is kept; a smaller one never lowers a recorded size.
    pub async fn record_check(
        &self,
        stored_path: &str,
        categories: &[String],
        app_version: &str,
        artwork_px: i64,
        artwork_source: &str,
    ) -> Result<()> {
        if categories.is_empty() {
            return Ok(());
        }
        let conn = self.conn().await?;
        let now = time::now_iso();
        for category in categories {
            conn.execute(
                "INSERT INTO library_upgrade_checks \
                 (stored_path, category, checked_at, app_version, artwork_px, artwork_source) \
                 VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (stored_path, category) DO UPDATE SET \
                 checked_at = excluded.checked_at, \
                 app_version = excluded.app_version, \
                 artwork_px = CASE \
                     WHEN excluded.artwork_px > library_upgrade_checks.artwork_px \
                     THEN excluded.artwork_px \
                     ELSE library_upgrade_checks.artwork_px \
                 END, \
                 artwork_source = excluded.artwork_source",
                &[
                    Value::text(stored_path),
                    Value::text(category),
                    Value::text(&now),
                    Value::text(app_version),
                    Value::int(artwork_px),
                    Value::text(artwork_source),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// Record many tracks' checks at once. The scan uses this for the categories
    /// it examined and found nothing to do for; returns the number of rows
    /// written.
    pub async fn record_checks(
        &self,
        entries: &[(String, Vec<String>)],
        app_version: &str,
    ) -> Result<usize> {
        let conn = self.conn().await?;
        let now = time::now_iso();
        let mut written = 0usize;
        for (path, categories) in entries {
            for category in categories {
                conn.execute(
                    "INSERT INTO library_upgrade_checks \
                     (stored_path, category, checked_at, app_version) VALUES (?, ?, ?, ?) \
                     ON CONFLICT (stored_path, category) DO UPDATE SET \
                     checked_at = excluded.checked_at, app_version = excluded.app_version",
                    &[
                        Value::text(path),
                        Value::text(category),
                        Value::text(&now),
                        Value::text(app_version),
                    ],
                )
                .await?;
                written += 1;
            }
        }
        Ok(written)
    }

    /// `{stored_path: {category: check}}` for the paths given.
    pub async fn checks_for(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, HashMap<String, UpgradeCheck>>> {
        let mut found: HashMap<String, HashMap<String, UpgradeCheck>> = HashMap::new();
        if paths.is_empty() {
            return Ok(found);
        }
        let conn = self.conn().await?;
        for chunk in paths.chunks(400) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let args: Vec<Value> = chunk.iter().map(Value::text).collect();
            let rows = conn
                .fetch_all(
                    &format!("SELECT * FROM library_upgrade_checks WHERE stored_path IN ({marks})"),
                    &args,
                )
                .await?;
            for row in &rows {
                let path = row.text("stored_path")?;
                let category = row.text("category")?;
                found.entry(path).or_default().insert(
                    category,
                    UpgradeCheck {
                        checked_at: row.opt_text("checked_at")?.unwrap_or_default(),
                        app_version: row.opt_text("app_version")?.unwrap_or_default(),
                        artwork_px: row.i64("artwork_px")?,
                        artwork_source: row.opt_text("artwork_source")?.unwrap_or_default(),
                    },
                );
            }
        }
        Ok(found)
    }

    /// Forget every check; returns how many rows were removed.
    pub async fn forget_checks(&self) -> Result<u64> {
        self.conn()
            .await?
            .execute("DELETE FROM library_upgrade_checks", &[])
            .await
    }
}

/// Turn a run row into an [`UpgradeRun`].
fn run_from_row(row: &AnyRow) -> Result<UpgradeRun> {
    Ok(UpgradeRun {
        id: row.i64("id")?,
        state: row.text("state")?,
        categories: json_list(&row.text("categories")?),
        options: json_dict(&row.text("options")?),
        total_tracks: row.i64("total_tracks")?,
        total_bytes: row.i64("total_bytes")?,
        summary: json_dict(&row.text("summary")?),
        created_at: row.opt_text("created_at")?.unwrap_or_default(),
        finished_at: row.opt_text("finished_at")?.unwrap_or_default(),
    })
}

/// Turn a job row into an [`UpgradeJob`].
fn job_from_row(row: &AnyRow) -> Result<UpgradeJob> {
    Ok(UpgradeJob {
        file: row.text("stored_path")?,
        status: row.text("status")?,
        stage: row.opt_text("stage")?.unwrap_or_default(),
        categories: json_list(&row.text("categories")?),
        size: row.i64("size_bytes")?,
        title: row.opt_text("title")?.unwrap_or_default(),
        artist: row.opt_text("artist")?.unwrap_or_default(),
        detail: row.opt_text("detail")?.unwrap_or_default(),
        changed: json_list(&row.text("changed")?),
        updated_at: row.opt_text("updated_at")?.unwrap_or_default(),
    })
}

/// Parse a JSON text column as a list of strings (Python's `_json_list`: a
/// malformed value or a non-list is `[]`).
fn json_list(raw: &str) -> Vec<String> {
    match serde_json::from_str::<Json>(raw) {
        Ok(Json::Array(items)) => items.iter().map(json_scalar).collect(),
        _ => Vec::new(),
    }
}

/// Parse a JSON text column as an object (Python's `_json_dict`: a malformed
/// value or a non-object is `{}`).
fn json_dict(raw: &str) -> Json {
    match serde_json::from_str::<Json>(raw) {
        Ok(value @ Json::Object(_)) => value,
        _ => Json::Object(Map::new()),
    }
}

/// `str(item)` for a JSON array element: a string as-is, anything else as its
/// JSON text.
fn json_scalar(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// True when this track was checked recently by this Downtify version.
///
/// A newer Downtify may match or tag better than the one that ran before, so a
/// check made by another version is never treated as fresh — that is what lets
/// an upgraded install re-examine a library that an older one already went
/// through.
pub fn check_is_fresh(check: Option<&UpgradeCheck>, app_version: &str, max_age_days: i64) -> bool {
    let Some(check) = check else {
        return false;
    };
    if max_age_days <= 0 {
        return false;
    }
    if check.app_version != app_version {
        return false;
    }
    let Some(checked) = parse_checked_at(&check.checked_at) else {
        return false;
    };
    Utc::now() - checked < Duration::days(max_age_days)
}

/// Parse a check's `checked_at`, accepting both the `…Z` and `…+00:00` shapes
/// and a naive timestamp (assumed UTC), as Python's `datetime.fromisoformat`
/// plus the legacy code's own UTC default does.
fn parse_checked_at(text: &str) -> Option<chrono::DateTime<Utc>> {
    if let Some(parsed) = time::parse_iso(text) {
        return Some(parsed);
    }
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc())
}

/// Of a run's tracks queued for lyrics, how many got them, came back without,
/// failed, or are still to go.
///
/// Counted by the database: reading every row of a big run into memory (70,000
/// on a big library) is what the legacy build goes out of its way to avoid.
pub async fn lyrics_outcome(store: &LibraryUpgradeStore, run_id: i64) -> Result<LyricsOutcome> {
    let rows = store
        .conn()
        .await?
        .fetch_all(
            "SELECT status AS status, \
                    CASE WHEN changed LIKE ? THEN 1 ELSE 0 END AS added, \
                    COUNT(*) AS n \
             FROM library_upgrade_jobs \
             WHERE run_id = ? AND categories LIKE ? \
             GROUP BY status, added",
            &[
                Value::text("%\"lyrics\"%"),
                Value::int(run_id),
                Value::text("%\"lyrics\"%"),
            ],
        )
        .await?;
    let mut found = LyricsOutcome::default();
    for row in &rows {
        let status = row.text("status")?;
        let added = row.i64("added")?;
        let count = row.i64("n")?;
        if status == JOB_FAILED {
            found.failed += count;
        } else if status == JOB_DONE || status == JOB_SKIPPED {
            if added != 0 {
                found.added += count;
            } else {
                found.not_found += count;
            }
        } else {
            found.pending += count;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    const ARTWORK: &str = "artwork";
    const LYRICS: &str = "lyrics";

    async fn store(tag: &str) -> (LibraryUpgradeStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-upgrade-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = LibraryUpgradeStore::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    fn job(file: &str, categories: &[&str]) -> JobInput {
        JobInput {
            file: file.to_string(),
            categories: categories.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        }
    }

    // ── The queue ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn jobs_are_claimed_once_and_counted() {
        let (db, dir) = store("claim").await;
        let run_id = db
            .create_run(&[ARTWORK.to_string()], &json!({}))
            .await
            .unwrap();
        db.add_jobs(
            run_id,
            &[
                JobInput {
                    file: "a.mp3".into(),
                    categories: vec![ARTWORK.into()],
                    size: 10,
                    ..Default::default()
                },
                JobInput {
                    file: "b.mp3".into(),
                    categories: vec![LYRICS.into()],
                    size: 20,
                    ..Default::default()
                },
            ],
        )
        .await
        .unwrap();

        let first = db.take_next(run_id).await.unwrap().unwrap();
        assert_eq!(first.file, "a.mp3");
        assert_eq!(first.status, JOB_RUNNING);
        assert_eq!(db.counts(run_id).await.unwrap().running, 1);

        db.finish_job(run_id, "a.mp3", JOB_DONE, "artwork 1200px", &[])
            .await
            .unwrap();
        let second = db.take_next(run_id).await.unwrap().unwrap();
        assert_eq!(second.file, "b.mp3");
        assert!(db.take_next(run_id).await.unwrap().is_none());

        db.finish_job(run_id, "b.mp3", JOB_SKIPPED, "", &[])
            .await
            .unwrap();
        let counts = db.counts(run_id).await.unwrap();
        assert_eq!(counts.completed, 1);
        assert_eq!(counts.skipped, 1);
        assert_eq!(counts.finished, 2);
        assert_eq!(counts.processed_bytes, 30);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn adding_the_same_track_twice_does_not_duplicate_it() {
        let (db, dir) = store("dup").await;
        let run_id = db
            .create_run(&[ARTWORK.to_string()], &json!({}))
            .await
            .unwrap();
        let one = JobInput {
            file: "a.mp3".into(),
            categories: vec![ARTWORK.into()],
            size: 1,
            ..Default::default()
        };
        db.add_jobs(run_id, std::slice::from_ref(&one))
            .await
            .unwrap();
        db.add_jobs(run_id, &[one]).await.unwrap();

        assert_eq!(db.counts(run_id).await.unwrap().total, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_job_interrupted_by_a_restart_goes_back_in_the_queue() {
        let (db, dir) = store("restart").await;
        let run_id = db
            .create_run(&[ARTWORK.to_string()], &json!({}))
            .await
            .unwrap();
        db.add_jobs(run_id, &[job("a.mp3", &[ARTWORK])])
            .await
            .unwrap();
        db.take_next(run_id).await.unwrap();

        assert_eq!(db.requeue_running(run_id).await.unwrap(), 1);
        assert_eq!(db.counts(run_id).await.unwrap().queued, 1);
        let queued = db.jobs(run_id, Some(JOB_QUEUED), 200).await.unwrap();
        assert_eq!(queued[0].file, "a.mp3");
        let _ = std::fs::remove_dir_all(dir);
    }

    // ── Per-track check history ────────────────────────────────────────

    #[tokio::test]
    async fn a_check_is_only_fresh_for_the_version_that_made_it() {
        let (db, dir) = store("fresh").await;
        db.record_check("a.mp3", &[ARTWORK.to_string()], "3.0.0", 1200, "")
            .await
            .unwrap();
        let check = db
            .checks_for(&["a.mp3".to_string()])
            .await
            .unwrap()
            .remove("a.mp3")
            .unwrap()
            .remove(ARTWORK)
            .unwrap();

        assert_eq!(check.artwork_px, 1200);
        assert!(check_is_fresh(Some(&check), "3.0.0", 30));
        // A newer Downtify may do better, so its checks start over.
        assert!(!check_is_fresh(Some(&check), "3.1.0", 30));
        assert!(!check_is_fresh(Some(&check), "3.0.0", 0));
        assert!(!check_is_fresh(None, "3.0.0", 30));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn checks_are_kept_per_category() {
        let (db, dir) = store("category").await;
        db.record_check("a.mp3", &[ARTWORK.to_string()], "3.0.0", 0, "")
            .await
            .unwrap();

        let checks = db
            .checks_for(&["a.mp3".to_string()])
            .await
            .unwrap()
            .remove("a.mp3")
            .unwrap();
        // Looking at a track's artwork says nothing about its lyrics.
        assert_eq!(checks.len(), 1);
        assert!(checks.contains_key(ARTWORK));
        assert!(check_is_fresh(checks.get(ARTWORK), "3.0.0", 30));
        assert!(!check_is_fresh(checks.get(LYRICS), "3.0.0", 30));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_check_expires() {
        let (db, dir) = store("expire").await;
        db.record_check("a.mp3", &[LYRICS.to_string()], "3.0.0", 0, "")
            .await
            .unwrap();
        let mut check = db
            .checks_for(&["a.mp3".to_string()])
            .await
            .unwrap()
            .remove("a.mp3")
            .unwrap()
            .remove(LYRICS)
            .unwrap();
        check.checked_at = "2020-01-01T00:00:00+00:00".into();

        assert!(!check_is_fresh(Some(&check), "3.0.0", 30));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_recorded_artwork_size_is_never_lowered() {
        let (db, dir) = store("artwork").await;
        db.record_check("a.mp3", &[ARTWORK.to_string()], "3.0.0", 1200, "")
            .await
            .unwrap();
        db.record_check("a.mp3", &[ARTWORK.to_string()], "3.0.0", 0, "")
            .await
            .unwrap();

        let checks = db
            .checks_for(&["a.mp3".to_string()])
            .await
            .unwrap()
            .remove("a.mp3")
            .unwrap();
        assert_eq!(checks[ARTWORK].artwork_px, 1200);
        let _ = std::fs::remove_dir_all(dir);
    }

    // ── Runs and the lyrics tally ──────────────────────────────────────

    #[tokio::test]
    async fn a_run_carries_its_state_categories_and_totals() {
        let (db, dir) = store("run").await;
        let run_id = db
            .create_run(
                &[ARTWORK.to_string(), LYRICS.to_string()],
                &json!({"artwork_min_px": 600}),
            )
            .await
            .unwrap();

        let run = db.get_run(run_id).await.unwrap().unwrap();
        assert_eq!(run.state, STATE_SCANNING);
        assert_eq!(run.categories, vec![ARTWORK, LYRICS]);
        assert_eq!(run.options["artwork_min_px"], json!(600));
        assert_eq!(db.latest_run().await.unwrap().unwrap().id, run_id);

        db.set_summary(run_id, &json!({"tracks": 3})).await.unwrap();
        db.set_totals(run_id, 3, 2048).await.unwrap();
        db.set_state(run_id, STATE_DONE).await.unwrap();

        let run = db.get_run(run_id).await.unwrap().unwrap();
        assert_eq!(run.state, STATE_DONE);
        assert_eq!(run.total_tracks, 3);
        assert_eq!(run.total_bytes, 2048);
        assert_eq!(run.summary["tracks"], json!(3));
        // A done run stamps its finish time.
        assert!(!run.finished_at.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_lyrics_tally_counts_what_each_track_got() {
        let (db, dir) = store("lyrics").await;
        let run_id = db
            .create_run(&[LYRICS.to_string()], &json!({}))
            .await
            .unwrap();
        db.add_jobs(
            run_id,
            &[
                job("a.mp3", &[LYRICS]),
                job("b.mp3", &[LYRICS]),
                job("c.mp3", &[LYRICS]),
            ],
        )
        .await
        .unwrap();

        db.take_next(run_id).await.unwrap();
        db.finish_job(run_id, "a.mp3", JOB_DONE, "", &[LYRICS.to_string()])
            .await
            .unwrap();
        db.finish_job(run_id, "b.mp3", JOB_SKIPPED, "", &[])
            .await
            .unwrap();
        db.finish_job(run_id, "c.mp3", JOB_FAILED, "", &[])
            .await
            .unwrap();

        let tally = lyrics_outcome(&db, run_id).await.unwrap();
        assert_eq!(tally.added, 1);
        assert_eq!(tally.not_found, 1);
        assert_eq!(tally.failed, 1);
        assert_eq!(tally.pending, 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
