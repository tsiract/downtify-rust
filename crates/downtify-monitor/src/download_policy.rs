//! Reversible download exclusions and cumulative attempt budgets (`CAP-11`,
//! `API-28`).
//!
//! This is the Rust home of `downtify/downloads/policy.py`: a song that keeps
//! failing is put on a cumulative *attempt-time* budget (only the time actually
//! spent trying counts — never the wait between two checks), and an admin can
//! exclude a song by hand, reversibly. Both live in the
//! [`StoreGroup::Monitor`] database (`download_policy` table), so a fresh Rust
//! database gets the final shape the Python `CREATE TABLE` leaves behind — the
//! dialect migrations are the server's (PostgreSQL) job.
//!
//! ## Deviations from the Python original
//!
//! * **No row locks.** Python opens one connection and takes an exclusive write
//!   section around a find-or-create (`BEGIN IMMEDIATE` on SQLite, an advisory
//!   lock and `SELECT … FOR UPDATE` on PostgreSQL). The Rust store runs each
//!   statement on a pooled connection, so it serialises the same find-or-create
//!   with an in-process async mutex instead, and keeps the in-flight set in
//!   memory (as Python does). A *second process* writing the same database
//!   concurrently is not covered — a self-hosted install runs one server.
//! * **Case-fold, not casefold.** Python `str.casefold()` and Rust
//!   `str::to_lowercase()` agree on every input these keys carry; the store
//!   uses the latter (the same choice `downtify-library`'s `fold_text` makes).
//! * **`monitor_unavailable`.** The monitor store always exists in Rust, so the
//!   route never answers `503 monitor_unavailable` (the `None` Python allows).

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use unicode_normalization::UnicodeNormalization;

use downtify_db::{AnyRow, Backend, Conn, Db, DbError, Result as DbResult, StoreGroup, Value};

/// The schema a fresh monitor database gets ([`DownloadPolicy::ensure_schema`]).
pub const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS download_policy (
    id TEXT PRIMARY KEY, track_id TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL, artist TEXT NOT NULL, album TEXT NOT NULL,
    duration INTEGER NOT NULL, title_key TEXT NOT NULL,
    artist_key TEXT NOT NULL, album_key TEXT NOT NULL,
    fallback_key TEXT NOT NULL, elapsed REAL NOT NULL DEFAULT 0,
    blocked INTEGER NOT NULL DEFAULT 0, reason TEXT NOT NULL DEFAULT '',
    requested_by INTEGER NOT NULL DEFAULT 0, updated REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_policy_track ON download_policy(track_id);
CREATE INDEX IF NOT EXISTS idx_policy_match ON download_policy(title_key,artist_key);
";

/// A trailing `(feat. …)` / `[ft …]` collaborator suffix: it never selects a
/// different version, so it is stripped before a key is compared. Every other
/// qualifier (live, remix, radio edit, …) is kept.
static FEAT_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\s*[\[(]\s*(?:feat\.?|ft\.?|featuring)\s+[^\])]+[\])]\s*$")
        .expect("the feat-suffix pattern is valid")
});

/// A run of non-word characters, collapsed to one space when a key is folded.
static NON_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\w]+").expect("the non-word pattern is valid"));

/// A persisted track identity: never a URL, a query string or a token.
static TRACK_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[A-Za-z0-9_:-]{1,100}\z").expect("the track-id pattern is valid")
});

/// Fold one value to the key the policy compares on (Python `_normalize`):
/// NFKC, lower-cased, the collaborator suffix dropped, then non-word runs
/// collapsed to single spaces.
pub fn normalize(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    let folded = nfkc.to_lowercase();
    let stripped = FEAT_TAIL.replace(&folded, "");
    NON_WORD
        .replace_all(&stripped, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The song fields the policy reads, mirroring the Python `song` dict and its
/// aliases (`song_id`/`spotify_id`, `name`/`title`, `artists`/`artist`,
/// `album_name`/`album`). An absent or empty alias falls through to the next,
/// exactly as Python's `or` does.
#[derive(Debug, Clone, Default)]
pub struct PolicySong {
    /// The Spotify track id (or the raw id the caller has).
    pub song_id: Option<String>,
    /// An alias of [`PolicySong::song_id`].
    pub spotify_id: Option<String>,
    /// The song title.
    pub name: Option<String>,
    /// An alias of [`PolicySong::name`].
    pub title: Option<String>,
    /// A `;`-joined artist string, used when [`PolicySong::artists`] is empty.
    pub artist: Option<String>,
    /// The artists, the first of which is the recording artist.
    pub artists: Vec<String>,
    /// The album name.
    pub album_name: Option<String>,
    /// An alias of [`PolicySong::album_name`].
    pub album: Option<String>,
    /// The duration in seconds.
    pub duration: Option<f64>,
}

/// The resolved recording the policy matches on (Python `recording`).
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    /// The stored track id (`''` when the raw id was not identity-shaped).
    pub track_id: String,
    /// The title, at most 500 characters.
    pub title: String,
    /// The recording artist, at most 300 characters.
    pub artist: String,
    /// The album, at most 500 characters.
    pub album: String,
    /// The duration in seconds, clamped to `0..=86400`.
    pub duration: i64,
}

/// Resolve a [`PolicySong`] to the [`Recording`] the policy persists
/// (Python `recording`).
pub fn recording(song: &PolicySong) -> Recording {
    let raw_id = song
        .song_id
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| song.spotify_id.clone().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let raw_id = raw_id.trim().to_string();
    let track_id = if TRACK_ID.is_match(&raw_id) {
        raw_id
    } else {
        String::new()
    };
    let artist = match song.artists.first() {
        Some(first) => first.clone(),
        None => song
            .artist
            .clone()
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .to_string(),
    };
    let duration = match song.duration {
        Some(value) if value.is_finite() => value.trunc(),
        _ => 0.0,
    };
    let duration = duration.clamp(0.0, 86400.0) as i64;
    Recording {
        track_id,
        title: truncate(
            &song
                .name
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| song.title.clone().filter(|s| !s.is_empty()))
                .unwrap_or_default(),
            500,
        ),
        artist: truncate(&artist, 300),
        album: truncate(
            &song
                .album_name
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| song.album.clone().filter(|s| !s.is_empty()))
                .unwrap_or_default(),
            500,
        ),
        duration,
    }
}

/// Truncate to at most *max* characters (Python `[:max]` is character-wise).
fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// A fallback identity for a song with no usable track id (Python
/// `_fallback_key`): a hash of the folded title, artist, album and duration.
///
/// Empty when any of those is missing, which is what makes the policy answer
/// `identity_uncertain` rather than guess.
fn fallback_key(row: &Recording) -> String {
    let title = normalize(&row.title);
    let artist = normalize(&row.artist);
    let album = normalize(&row.album);
    if title.is_empty() || artist.is_empty() || album.is_empty() || row.duration == 0 {
        return String::new();
    }
    let data = serde_json::json!([title, artist, album, row.duration]).to_string();
    let digest = Sha256::digest(data.as_bytes());
    format!("metadata:{}", hex(&digest))
}

/// Lower-case hex of a byte slice.
fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A fresh, URL-safe-ish 32-hex-character identity (Python
/// `secrets.token_hex(16)`).
fn random_id() -> String {
    let bytes: [u8; 16] = rand::random();
    hex(&bytes)
}

/// A monotonic clock, the default the store times attempts with.
fn monotonic_clock() -> Arc<dyn Fn() -> f64 + Send + Sync> {
    let start = std::time::Instant::now();
    Arc::new(move || start.elapsed().as_secs_f64())
}

/// The failure a policy operation reports.
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    /// The song could not be identified: no track id and no usable fallback.
    #[error("identity_uncertain")]
    IdentityUncertain,
    /// The exclusion is still stopping a running attempt.
    #[error("attempt_still_stopping")]
    StillStopping,
    /// No exclusion has that id.
    #[error("item_not_found")]
    NotFound,
    /// The song is excluded (manual or budget), so no attempt may start.
    #[error("download_excluded")]
    DownloadExcluded,
    /// An attempt for the same song is already active.
    #[error("download_already_active")]
    DownloadAlreadyActive,
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The answer of a manual exclusion (`suppress`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Suppression {
    /// The row it created or reused.
    pub id: String,
    /// Always `manual`.
    pub reason: &'static str,
}

/// One blocked row, as `GET /exclusions` lists it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Exclusion {
    /// The row id.
    pub id: String,
    /// The title.
    pub title: String,
    /// The recording artist.
    pub artist: String,
    /// The album.
    pub album: String,
    /// The duration in seconds.
    pub duration: i64,
    /// The cumulative attempt time already spent, in seconds.
    pub elapsed: f64,
    /// Why it is blocked (`manual`, `timeout`, …).
    pub reason: String,
    /// When it was last changed (Unix seconds).
    pub updated: f64,
}

/// One policy row as the matcher needs it.
struct PolicyRow {
    id: String,
    blocked: bool,
    elapsed: f64,
}

impl PolicyRow {
    fn from_row(row: &AnyRow) -> DbResult<Self> {
        Ok(PolicyRow {
            id: row.text("id")?,
            blocked: row.i64("blocked")? != 0,
            elapsed: row.f64("elapsed")?,
        })
    }
}

/// The download policy, over the [`StoreGroup::Monitor`] database.
///
/// Cheaply cloneable; every clone shares the in-flight attempt set and the
/// serialising gate, so a caller can hand a clone to a detached task.
#[derive(Clone)]
pub struct DownloadPolicy {
    db: Db,
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    gate: Arc<Mutex<()>>,
    active: Arc<Mutex<HashSet<String>>>,
}

impl DownloadPolicy {
    /// A policy over *db* with a monotonic clock.
    pub fn new(db: Db) -> Self {
        Self::with_clock(db, monotonic_clock())
    }

    /// A policy over *db* with an injected clock (the tests).
    pub fn with_clock(db: Db, clock: Arc<dyn Fn() -> f64 + Send + Sync>) -> Self {
        DownloadPolicy {
            db,
            clock,
            gate: Arc::new(Mutex::new(())),
            active: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// The `monitor` group connection.
    pub async fn conn(&self) -> DbResult<Conn> {
        self.db.conn(StoreGroup::Monitor).await
    }

    /// Create the table when it is missing (SQLite only; the server backend
    /// gets it from the migrations).
    pub async fn ensure_schema(&self) -> DbResult<()> {
        if self.db.backend() == Backend::Sqlite {
            self.conn().await?.execute_script(SQLITE_SCHEMA).await?;
        }
        Ok(())
    }

    /// Whether *song* is blocked right now (manual or budget).
    pub async fn blocked(&self, song: &PolicySong) -> DbResult<bool> {
        let conn = self.conn().await?;
        let row = self.find(&conn, &recording(song)).await?;
        Ok(row.is_some_and(|row| row.blocked))
    }

    /// The row *item* matches, if exactly one does (Python `_find`).
    async fn find(&self, conn: &Conn, item: &Recording) -> DbResult<Option<PolicyRow>> {
        if !item.track_id.is_empty()
            && let Some(row) = conn
                .fetch_optional(
                    "SELECT id, blocked, elapsed FROM download_policy \
                     WHERE track_id = ?",
                    &[Value::text(&item.track_id)],
                )
                .await?
        {
            return Ok(Some(PolicyRow::from_row(&row)?));
        }
        if item.duration == 0 {
            return Ok(None);
        }
        let title = normalize(&item.title);
        let artist = normalize(&item.artist);
        let album = normalize(&item.album);
        if title.is_empty() || artist.is_empty() {
            return Ok(None);
        }
        let rows = conn
            .fetch_all(
                "SELECT id, blocked, elapsed, reason, album_key FROM download_policy \
                 WHERE title_key = ? AND artist_key = ? AND duration > 0 \
                 AND abs(duration - ?) <= 3",
                &[
                    Value::text(&title),
                    Value::text(&artist),
                    Value::int(item.duration),
                ],
            )
            .await?;
        // A manual exclusion may span releases; automatic budget accounting
        // also needs the same album to avoid merging ambiguous recordings.
        // Never guess between multiple matches.
        let mut hits: Vec<PolicyRow> = Vec::new();
        for row in &rows {
            let reason = row.text("reason")?;
            let album_key = row.text("album_key")?;
            if reason == "manual" || (!album.is_empty() && album_key == album) {
                hits.push(PolicyRow::from_row(row)?);
            }
        }
        if hits.len() == 1 {
            Ok(hits.pop())
        } else {
            Ok(None)
        }
    }

    /// The row for *item*, creating it when none matches (Python
    /// `_get_or_create`). Fails `identity_uncertain` when it cannot be named.
    async fn get_or_create(&self, conn: &Conn, item: &Recording) -> Result<PolicyRow, PolicyError> {
        if let Some(row) = self.find(conn, item).await? {
            return Ok(row);
        }
        let fallback = fallback_key(item);
        if item.track_id.is_empty() && fallback.is_empty() {
            return Err(PolicyError::IdentityUncertain);
        }
        let ident = random_id();
        conn.execute(
            "INSERT INTO download_policy \
               (id, track_id, title, artist, album, duration, title_key, \
                artist_key, album_key, fallback_key, updated) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::text(&ident),
                Value::text(&item.track_id),
                Value::text(&item.title),
                Value::text(&item.artist),
                Value::text(&item.album),
                Value::int(item.duration),
                Value::text(normalize(&item.title)),
                Value::text(normalize(&item.artist)),
                Value::text(normalize(&item.album)),
                Value::text(&fallback),
                Value::float(downtify_db::time::now_unix() as f64),
            ],
        )
        .await?;
        let row = conn
            .fetch_optional(
                "SELECT id, blocked, elapsed FROM download_policy WHERE id = ?",
                &[Value::text(&ident)],
            )
            .await?
            .ok_or_else(|| DbError::message("the policy row vanished after insert"))?;
        Ok(PolicyRow::from_row(&row)?)
    }

    /// Exclude *song* by hand (Python `suppress`).
    pub async fn suppress(
        &self,
        song: &PolicySong,
        user_id: i64,
    ) -> Result<Suppression, PolicyError> {
        let item = recording(song);
        let _gate = self.gate.lock().await;
        let conn = self.conn().await?;
        let row = self.get_or_create(&conn, &item).await?;
        conn.execute(
            "UPDATE download_policy SET blocked = 1, reason = 'manual', \
             requested_by = ?, updated = ? WHERE id = ?",
            &[
                Value::int(user_id),
                Value::float(downtify_db::time::now_unix() as f64),
                Value::text(&row.id),
            ],
        )
        .await?;
        Ok(Suppression {
            id: row.id,
            reason: "manual",
        })
    }

    /// Turn *ident* back on (Python `resume`). Fails `attempt_still_stopping`
    /// while an attempt for it is still running, `item_not_found` when there is
    /// no such row.
    pub async fn resume(&self, ident: &str) -> Result<(), PolicyError> {
        let _gate = self.gate.lock().await;
        if self.active.lock().await.contains(ident) {
            return Err(PolicyError::StillStopping);
        }
        let conn = self.conn().await?;
        let changed = conn
            .execute(
                "UPDATE download_policy SET blocked = 0, reason = '', \
                 elapsed = 0, updated = ? WHERE id = ?",
                &[
                    Value::float(downtify_db::time::now_unix() as f64),
                    Value::text(ident),
                ],
            )
            .await?;
        if changed == 0 {
            return Err(PolicyError::NotFound);
        }
        Ok(())
    }

    /// Every blocked exclusion, newest first (Python `exclusions`).
    pub async fn exclusions(&self) -> DbResult<Vec<Exclusion>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT id, title, artist, album, duration, elapsed, reason, updated \
                 FROM download_policy WHERE blocked = 1 ORDER BY updated DESC LIMIT 1000",
                &[],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(Exclusion {
                    id: row.text("id")?,
                    title: row.text("title")?,
                    artist: row.text("artist")?,
                    album: row.text("album")?,
                    duration: row.i64("duration")?,
                    elapsed: row.f64("elapsed")?,
                    reason: row.text("reason")?,
                    updated: row.f64("updated")?,
                })
            })
            .collect()
    }

    /// Start an attempt for *song* (Python `begin`). Fails `download_excluded`
    /// when it is blocked, `download_already_active` when one is running.
    pub async fn begin(
        &self,
        song: &PolicySong,
        limit_seconds: i64,
    ) -> Result<Attempt, PolicyError> {
        let item = recording(song);
        let _gate = self.gate.lock().await;
        let conn = self.conn().await?;
        let row = self.get_or_create(&conn, &item).await?;
        if row.blocked {
            return Err(PolicyError::DownloadExcluded);
        }
        let ident = row.id.clone();
        {
            let mut active = self.active.lock().await;
            if active.contains(&ident) {
                return Err(PolicyError::DownloadAlreadyActive);
            }
            active.insert(ident.clone());
        }
        Ok(Attempt::new(
            self.clone(),
            ident,
            row.elapsed,
            limit_seconds.max(0),
        ))
    }

    /// Write one checkpoint of *elapsed* for *ident*, returning whether it is
    /// blocked now (Python `_checkpoint`). A missing row reads as blocked.
    async fn checkpoint(&self, ident: &str, elapsed: f64, limit: i64) -> DbResult<bool> {
        let _gate = self.gate.lock().await;
        let conn = self.conn().await?;
        let row = conn
            .fetch_optional(
                "SELECT blocked, reason, elapsed FROM download_policy WHERE id = ?",
                &[Value::text(ident)],
            )
            .await?;
        let Some(row) = row else {
            return Ok(true);
        };
        let stored_elapsed = row.f64("elapsed")?;
        let stored_blocked = row.i64("blocked")? != 0;
        let stored_reason = row.text("reason")?;
        let total = stored_elapsed.max(elapsed);
        let blocked = stored_blocked || (limit != 0 && total >= limit as f64);
        let reason = if stored_reason.is_empty() {
            if blocked {
                "timeout".to_string()
            } else {
                String::new()
            }
        } else {
            stored_reason
        };
        conn.execute(
            "UPDATE download_policy SET elapsed = ?, blocked = ?, reason = ?, \
             updated = ? WHERE id = ?",
            &[
                Value::float(total),
                Value::int(if blocked { 1 } else { 0 }),
                Value::text(&reason),
                Value::float(downtify_db::time::now_unix() as f64),
                Value::text(ident),
            ],
        )
        .await?;
        Ok(blocked)
    }

    /// Clear the budget of *song* after a success (Python `succeeded`).
    pub async fn succeeded(&self, song: &PolicySong) -> DbResult<()> {
        let _gate = self.gate.lock().await;
        let conn = self.conn().await?;
        if let Some(row) = self.find(&conn, &recording(song)).await?
            && !row.blocked
        {
            conn.execute(
                "UPDATE download_policy SET elapsed = 0, updated = ? WHERE id = ?",
                &[
                    Value::float(downtify_db::time::now_unix() as f64),
                    Value::text(&row.id),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// Finish *attempt*: checkpoint once more and clear the budget on success
    /// (Python `_finish`), then drop it from the in-flight set whatever
    /// happened.
    async fn finish(&self, attempt: &Attempt, successful: bool) -> DbResult<()> {
        let result = self.finish_inner(attempt, successful).await;
        self.active.lock().await.remove(&attempt.ident);
        result
    }

    async fn finish_inner(&self, attempt: &Attempt, successful: bool) -> DbResult<()> {
        let blocked = self
            .checkpoint(&attempt.ident, attempt.elapsed(), attempt.limit)
            .await?;
        if successful && !blocked {
            let _gate = self.gate.lock().await;
            let conn = self.conn().await?;
            conn.execute(
                "UPDATE download_policy SET elapsed = 0, updated = ? WHERE id = ?",
                &[
                    Value::float(downtify_db::time::now_unix() as f64),
                    Value::text(&attempt.ident),
                ],
            )
            .await?;
        }
        Ok(())
    }
}

/// One running download attempt, its elapsed time measured against the
/// policy's clock (Python `Attempt`).
pub struct Attempt {
    policy: DownloadPolicy,
    ident: String,
    base: f64,
    limit: i64,
    start: f64,
    last_checkpoint: f64,
}

impl std::fmt::Debug for Attempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attempt")
            .field("ident", &self.ident)
            .field("base", &self.base)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl Attempt {
    fn new(policy: DownloadPolicy, ident: String, base: f64, limit: i64) -> Self {
        let start = (policy.clock)();
        Attempt {
            policy,
            ident,
            base,
            limit,
            start,
            last_checkpoint: start - 10.0,
        }
    }

    /// The policy row this attempt is for.
    pub fn ident(&self) -> &str {
        &self.ident
    }

    /// The budget already spent before this attempt started, in seconds.
    pub fn base(&self) -> f64 {
        self.base
    }

    /// The cumulative budget, in seconds (`0` = no budget).
    pub fn limit(&self) -> i64 {
        self.limit
    }

    /// The cumulative attempt time at this moment, in seconds.
    pub fn elapsed(&self) -> f64 {
        self.base + ((self.policy.clock)() - self.start).max(0.0)
    }

    /// Record a checkpoint, failing `download_excluded` when the song has been
    /// excluded or has run over budget since (`check`, throttled to once every
    /// two seconds unless `force`d).
    pub async fn check(&mut self, force: bool) -> Result<(), PolicyError> {
        let now = (self.policy.clock)();
        if !force && now - self.last_checkpoint < 2.0 {
            return Ok(());
        }
        self.last_checkpoint = now;
        if self
            .policy
            .checkpoint(&self.ident, self.elapsed(), self.limit)
            .await?
        {
            return Err(PolicyError::DownloadExcluded);
        }
        Ok(())
    }

    /// Finish the attempt, clearing the budget on success (`finish`).
    pub async fn finish(&self, successful: bool) -> Result<(), PolicyError> {
        self.policy
            .finish(self, successful)
            .await
            .map_err(PolicyError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    use downtify_db::DatabaseSettings;

    /// A policy over a temp database with a controllable clock.
    struct Harness {
        dir: std::path::PathBuf,
        policy: DownloadPolicy,
        now: Arc<AtomicU64>,
    }

    impl Harness {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-download-policy-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
            let now = Arc::new(AtomicU64::new(0));
            let tick = Arc::clone(&now);
            let clock = Arc::new(move || tick.load(Ordering::Relaxed) as f64 / 1000.0);
            let policy = DownloadPolicy::with_clock(db, clock);
            policy.ensure_schema().await.unwrap();
            Harness { dir, policy, now }
        }

        /// Advance the clock by *seconds* (millisecond granularity).
        fn advance(&self, seconds: f64) {
            let millis = self.now.load(Ordering::Relaxed) + (seconds * 1000.0) as u64;
            self.now.store(millis, Ordering::Relaxed);
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The song the Python unit test starts from, field for field
    /// (`test_download_policy_unittest.py::PolicyTests.setUp`).
    fn base_song() -> PolicySong {
        PolicySong {
            song_id: Some("TrackABC".to_string()),
            name: Some("Home (Jedi Knights Remix)".to_string()),
            artist: Some("Depeche Mode".to_string()),
            album_name: Some("Ultra".to_string()),
            duration: Some(424.0),
            ..PolicySong::default()
        }
    }

    #[test]
    fn normalize_folds_case_feat_suffix_and_compatibility() {
        // Python `_normalize`: NFKC, case-folded, the `feat.` suffix dropped,
        // non-word runs collapsed to one space.
        assert_eq!(
            normalize("Home (Jedi Knights Remix)"),
            "home jedi knights remix"
        );
        assert_eq!(normalize("Home (feat. Jedi Knights)"), "home");
        assert_eq!(normalize("Song [ft Someone]"), "song");
        assert_eq!(normalize("  Café  "), "café");
        assert_eq!(normalize("A/B"), "a b");
        // NFKC folds the compatibility character.
        assert_eq!(normalize("①"), "1");
    }

    #[tokio::test]
    async fn cumulative_budget_excludes_time_between_attempts() {
        // Mirror of `test_download_policy_unittest.py::test_cumulative_budget_
        // excludes_time_between_attempts`: only attempt time counts, never the
        // waiting between two attempts.
        let harness = Harness::new("budget").await;
        let track = base_song();

        // Attempt one: 1200 s of work, then it finishes, not a success.
        let attempt = harness.policy.begin(&track, 3600).await.unwrap();
        harness.advance(1200.0);
        attempt.finish(false).await.unwrap();

        // Jump far forward in wall time; none of that gap is attempt time.
        harness.advance(100000.0 - 1200.0);
        let mut attempt = harness.policy.begin(&track, 3600).await.unwrap();
        // 2399 s more keeps it just inside the 3600 s budget.
        harness.advance(2399.0);
        attempt.check(true).await.unwrap();
        // One more second crosses it.
        harness.advance(1.0);
        let err = attempt.check(true).await.unwrap_err();
        assert!(matches!(err, PolicyError::DownloadExcluded));
        attempt.finish(false).await.unwrap();

        assert!(harness.policy.blocked(&track).await.unwrap());
        let listed = harness.policy.exclusions().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].reason, "timeout");
        // A blocked song never starts again.
        assert!(matches!(
            harness.policy.begin(&track, 3600).await.unwrap_err(),
            PolicyError::DownloadExcluded
        ));
    }

    #[tokio::test]
    async fn manual_exclusion_respects_recording_version() {
        // Mirror of `test_manual_exclusion_respects_recording_version`: a
        // manual exclusion spans releases and ignores a `feat.` suffix, but a
        // genuinely different version is left alone.
        let harness = Harness::new("version").await;
        let track = base_song();
        let ident = harness.policy.suppress(&track, 1).await.unwrap().id;

        // Another track id, another album, a `feat.` suffix — same recording.
        let variant = PolicySong {
            song_id: Some("another".to_string()),
            album_name: Some("Other".to_string()),
            name: Some("Home (Jedi Knights Remix) (feat. Jedi Knights)".to_string()),
            ..track.clone()
        };
        assert!(harness.policy.blocked(&variant).await.unwrap());

        // A different version is a different recording.
        let live = PolicySong {
            name: Some("Home (Live)".to_string()),
            ..variant.clone()
        };
        assert!(!harness.policy.blocked(&live).await.unwrap());

        // Turning it back on clears the exclusion.
        harness.policy.resume(&ident).await.unwrap();
        assert!(!harness.policy.blocked(&variant).await.unwrap());
    }

    #[tokio::test]
    async fn success_resets_budget_and_concurrent_attempts_rejected() {
        // Mirror of `test_success_resets_budget_and_concurrent_attempts_
        // rejected`.
        let harness = Harness::new("success").await;
        let track = base_song();

        let attempt = harness.policy.begin(&track, 3600).await.unwrap();
        // A second attempt for the same song while one runs is refused.
        assert!(matches!(
            harness.policy.begin(&track, 3600).await.unwrap_err(),
            PolicyError::DownloadAlreadyActive
        ));
        harness.advance(500.0);
        attempt.finish(true).await.unwrap();

        // The success reset the budget: a fresh attempt starts from zero.
        let next = harness.policy.begin(&track, 3600).await.unwrap();
        assert_eq!(next.base(), 0.0);
        next.finish(false).await.unwrap();
    }

    #[tokio::test]
    async fn resume_waits_until_previous_attempt_has_stopped() {
        // Mirror of `test_resume_waits_until_previous_attempt_has_stopped`.
        let harness = Harness::new("resume").await;
        let track = base_song();

        let attempt = harness.policy.begin(&track, 3600).await.unwrap();
        let ident = harness.policy.suppress(&track, 1).await.unwrap().id;

        // The running attempt is still stopping, so resuming is refused.
        assert!(matches!(
            harness.policy.resume(&ident).await.unwrap_err(),
            PolicyError::StillStopping
        ));
        attempt.finish(false).await.unwrap();

        // Now it may be turned back on.
        harness.policy.resume(&ident).await.unwrap();
        assert!(!harness.policy.blocked(&track).await.unwrap());

        // Even an unknown id reports `item_not_found`.
        assert!(matches!(
            harness.policy.resume("nope").await.unwrap_err(),
            PolicyError::NotFound
        ));
    }

    #[tokio::test]
    async fn track_ids_are_case_sensitive_and_url_not_stored() {
        // Mirror of `test_track_ids_are_case_sensitive_and_url_not_stored`.
        let harness = Harness::new("ids").await;
        let track = base_song();
        harness.policy.suppress(&track, 1).await.unwrap();

        // Track ids are case-sensitive.
        let other = PolicySong {
            song_id: Some("trackabc".to_string()),
            name: Some("Different recording".to_string()),
            ..track.clone()
        };
        assert!(!harness.policy.blocked(&other).await.unwrap());

        // A URL is never persisted as a track identity or a token.
        let url = PolicySong {
            song_id: Some("https://example.test/?token=secret".to_string()),
            name: Some("Other song".to_string()),
            ..track.clone()
        };
        harness.policy.suppress(&url, 1).await.unwrap();
        let conn = harness.policy.conn().await.unwrap();
        let rows = conn
            .fetch_all(
                "SELECT track_id, title, artist, album, fallback_key, reason \
                 FROM download_policy",
                &[],
            )
            .await
            .unwrap();
        for row in &rows {
            let dump = format!(
                "{}|{}|{}|{}|{}|{}",
                row.text("track_id").unwrap(),
                row.text("title").unwrap(),
                row.text("artist").unwrap(),
                row.text("album").unwrap(),
                row.text("fallback_key").unwrap(),
                row.text("reason").unwrap(),
            );
            assert!(
                !dump.contains("secret"),
                "a URL/token leaked into a row: {dump}"
            );
        }
    }

    #[tokio::test]
    async fn automatic_match_never_merges_across_an_empty_album() {
        // A non-manual (budget) row is only ever matched when the album agrees
        // (Python `album and row['album_key'] == album`), so an incoming song
        // with no album never merges into it by title and artist alone.
        let harness = Harness::new("album").await;
        let first = PolicySong {
            album_name: Some(String::new()),
            ..base_song()
        };
        let mut attempt = harness.policy.begin(&first, 5).await.unwrap();
        harness.advance(6.0);
        assert!(matches!(
            attempt.check(true).await.unwrap_err(),
            PolicyError::DownloadExcluded
        ));
        attempt.finish(false).await.unwrap();
        assert!(harness.policy.blocked(&first).await.unwrap());

        // Same title/artist, no album, a different track id: a new identity.
        let second = PolicySong {
            song_id: Some("TrackDEF".to_string()),
            ..first.clone()
        };
        assert!(!harness.policy.blocked(&second).await.unwrap());
    }

    #[tokio::test]
    async fn an_unnamable_song_is_identity_uncertain() {
        // A song with no track id and nothing to hash is refused.
        let harness = Harness::new("uncertain").await;
        let blank = PolicySong::default();
        let err = harness.policy.suppress(&blank, 1).await.unwrap_err();
        assert!(matches!(err, PolicyError::IdentityUncertain));
    }

    #[tokio::test]
    async fn suppression_during_an_attempt_stops_it_before_return() {
        // The store half of `test_suppression_during_attempt_stops_publication_
        // before_return`: a manual block mid-attempt makes the next checkpoint
        // fail, and the row stays blocked.
        let harness = Harness::new("mid").await;
        let track = base_song();
        let mut attempt = harness.policy.begin(&track, 100).await.unwrap();

        harness.policy.suppress(&track, 1).await.unwrap();
        let err = attempt.check(true).await.unwrap_err();
        assert!(matches!(err, PolicyError::DownloadExcluded));
        attempt.finish(false).await.unwrap();
        assert!(harness.policy.blocked(&track).await.unwrap());
    }
}
