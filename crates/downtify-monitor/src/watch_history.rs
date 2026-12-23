//! What each watch added to the library, and what it failed to
//! (`CAP-08`, `RG-RECIPE-08`).
//!
//! The `downloaded_tracks` table (see [`crate::store`]) only says which tracks a
//! watch holds *right now*. This keeps the history behind it, in the same
//! database:
//!
//! * `watch_events` — one row each time a watch adds a track: when, the file,
//!   which provider fetched it, whether the watch downloaded it or found it
//!   already in the library ([`OUTCOME_DOWNLOADED`] / [`OUTCOME_LINKED`]) and
//!   whether it came with the watch's first check (its backfill). Rows name the
//!   watch as it was then (id, target key, name, owner) and **outlive it** —
//!   deleting or retargeting a watch keeps them — so a song's origin can be
//!   told later.
//! * `watch_failures` — the tracks a watch keeps failing to download, until one
//!   succeeds, the track leaves the playlist or the watch is retargeted. This is
//!   the table [`crate::retry_backoff`] reads its waits from.
//!
//! [`crate::watch_stats`] turns both into provenance and statistics.
//!
//! This ports `downtify/monitor/watch_history.py`.

use std::collections::{HashMap, HashSet};

use downtify_db::{AnyRow, Backend, Conn, Db, Result as DbResult, StoreGroup, Value, dialect};

/// The watch fetched new audio for the track.
pub const OUTCOME_DOWNLOADED: &str = "downloaded";
/// The song was already in the library and was only linked.
pub const OUTCOME_LINKED: &str = "linked";
/// Recorded before outcomes were kept.
pub const OUTCOME_UNKNOWN: &str = "unknown";

/// The event columns every read and write names, in order.
const EVENT_COLUMNS: &str = "playlist_id, watch_key, watch_name, user_id, track_id, \
                             outcome, filename, provider, initial, happened_at";

/// The schema a fresh monitor database gets ([`WatchHistoryStore::ensure_schema`]).
pub const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS watch_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id INTEGER NOT NULL,
    watch_key TEXT NOT NULL,
    watch_name TEXT NOT NULL,
    user_id INTEGER NOT NULL DEFAULT 0,
    track_id TEXT NOT NULL,
    outcome TEXT NOT NULL,
    filename TEXT,
    provider TEXT NOT NULL DEFAULT '',
    initial INTEGER NOT NULL DEFAULT 0,
    happened_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_watch_events_watch
    ON watch_events (playlist_id, happened_at);
CREATE INDEX IF NOT EXISTS idx_watch_events_track
    ON watch_events (track_id);
CREATE INDEX IF NOT EXISTS idx_watch_events_file
    ON watch_events (filename);
CREATE TABLE IF NOT EXISTS watch_failures (
    playlist_id INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    artists TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 1,
    first_failed_at TEXT NOT NULL,
    last_failed_at TEXT NOT NULL,
    PRIMARY KEY (playlist_id, track_id),
    FOREIGN KEY (playlist_id)
        REFERENCES monitored_playlists(id) ON DELETE CASCADE
);
";

/// One `watch_events` row: a track a watch added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    /// The watch's id, as it was then.
    pub playlist_id: i64,
    /// The watch's target key, as it was then.
    pub watch_key: String,
    /// The watch's name, as it was then.
    pub watch_name: String,
    /// The watch's owner, as it was then.
    pub user_id: i64,
    /// The track that was added.
    pub track_id: String,
    /// [`OUTCOME_DOWNLOADED`], [`OUTCOME_LINKED`] or [`OUTCOME_UNKNOWN`].
    pub outcome: String,
    /// The file holding the track, when it is known.
    pub filename: Option<String>,
    /// Which provider fetched it (`''` when linked).
    pub provider: String,
    /// Whether this came with the watch's first check.
    pub initial: bool,
    /// When it happened (UTC ISO-8601).
    pub happened_at: String,
}

/// One `watch_failures` row: a track a watch keeps failing to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchFailure {
    /// The watch that failed.
    pub playlist_id: i64,
    /// The track that failed.
    pub track_id: String,
    /// The song's title, as the source named it.
    pub name: String,
    /// The song's artists, joined with `, `.
    pub artists: String,
    /// Why the last try failed (at most 500 characters).
    pub error: String,
    /// How many times it has failed.
    pub attempts: i64,
    /// When it first failed (UTC ISO-8601).
    pub first_failed_at: String,
    /// When it last failed (UTC ISO-8601).
    pub last_failed_at: String,
}

impl WatchFailure {
    /// This row as the backoff's minimal shape.
    pub fn as_failure(&self) -> crate::retry_backoff::Failure {
        crate::retry_backoff::Failure {
            track_id: self.track_id.clone(),
            first_failed_at: self.first_failed_at.clone(),
            last_failed_at: self.last_failed_at.clone(),
        }
    }
}

/// One `downloaded_tracks` row: who holds the file *now*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holding {
    /// The watch holding it.
    pub playlist_id: i64,
    /// The track it holds.
    pub track_id: String,
    /// The file it holds (`None` when the download left no file).
    pub filename: Option<String>,
    /// When it was added.
    pub downloaded_at: String,
}

/// A song a watch failed on, as the failure table records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedSong {
    /// The track id the failure is keyed by.
    pub song_id: String,
    /// The song's title.
    pub name: String,
    /// The song's artists.
    pub artists: Vec<String>,
}

/// Which events to read.
#[derive(Debug, Clone, Copy)]
pub enum EventFilter<'a> {
    /// Every event of every watch.
    All,
    /// Every event of one watch.
    Watch(i64),
    /// Every event about *filename* or any of *track_ids*.
    Files {
        /// A file an event named, when the caller has one.
        filename: Option<&'a str>,
        /// Track ids the event may be about.
        track_ids: &'a [String],
    },
}

/// `watch_events` and `watch_failures`, beside the watches.
#[derive(Clone)]
pub struct WatchHistoryStore {
    db: Db,
}

impl WatchHistoryStore {
    /// A store over *db*.
    pub fn new(db: Db) -> Self {
        WatchHistoryStore { db }
    }

    /// The `monitor` group connection.
    pub async fn conn(&self) -> DbResult<Conn> {
        self.db.conn(StoreGroup::Monitor).await
    }

    /// Create the tables when they are missing, and backfill the events of
    /// tracks a watch recorded before the history existed.
    ///
    /// On the server backend the migrations own the schema; there the backfill
    /// happens only while the table is still empty.
    pub async fn ensure_schema(&self) -> DbResult<()> {
        let conn = self.conn().await?;
        if self.db.backend() == Backend::Sqlite {
            let existed = conn.table_exists("watch_events").await?;
            conn.execute_script(SQLITE_SCHEMA).await?;
            if !existed {
                self.backfill().await?;
            }
        } else if conn
            .fetch_optional("SELECT 1 FROM watch_events LIMIT 1", &[])
            .await?
            .is_none()
        {
            self.backfill().await?;
        }
        Ok(())
    }

    /// Once, when the table is new: the tracks watches recorded before events
    /// were kept become events of unknown outcome.
    ///
    /// Those from a watch's first day are taken for its first check's backfill
    /// (the migration `downtify/monitor/watch_history.py:_backfill` performs).
    pub async fn backfill(&self) -> DbResult<u64> {
        let first_day = format!(
            "{} <= 1",
            dialect::days_between_sql(self.db.backend(), "dt.downloaded_at", "p.created_at")
        );
        self.conn()
            .await?
            .execute(
                &format!(
                    "INSERT INTO watch_events ({EVENT_COLUMNS})
                     SELECT dt.playlist_id, p.spotify_id, p.name, p.user_id,
                            dt.track_spotify_id, '{OUTCOME_UNKNOWN}',
                            dt.filename, '',
                            CASE WHEN {first_day} THEN 1 ELSE 0 END,
                            dt.downloaded_at
                     FROM downloaded_tracks dt
                     JOIN monitored_playlists p ON p.id = dt.playlist_id
                     ORDER BY dt.downloaded_at, dt.id"
                ),
                &[],
            )
            .await
    }

    /// Log that the watch added *track_id*, and clear its failure.
    ///
    /// The event takes the watch's key, name and owner **as they are now**, so
    /// it can be read after the watch is renamed, retargeted or deleted.
    pub async fn record_added(
        &self,
        playlist_id: i64,
        track_id: &str,
        filename: Option<&str>,
        outcome: &str,
        provider: &str,
        initial: bool,
    ) -> DbResult<()> {
        let conn = self.conn().await?;
        conn.execute(
            &format!(
                "INSERT INTO watch_events ({EVENT_COLUMNS})
                 SELECT id, spotify_id, name, user_id, ?, ?, ?, ?, ?, ?
                 FROM monitored_playlists WHERE id = ?"
            ),
            &[
                Value::text(track_id),
                Value::text(outcome),
                Value::opt_text(filename.map(str::to_string)),
                Value::text(provider),
                Value::from(initial),
                Value::text(downtify_db::time::now_iso()),
                Value::int(playlist_id),
            ],
        )
        .await?;
        conn.execute(
            "DELETE FROM watch_failures WHERE playlist_id = ? AND track_id = ?",
            &[Value::int(playlist_id), Value::text(track_id)],
        )
        .await?;
        Ok(())
    }

    /// Point the events of *track_id* at the file now holding it.
    pub async fn rename_file(&self, track_id: &str, filename: &str) -> DbResult<u64> {
        self.conn()
            .await?
            .execute(
                "UPDATE watch_events SET filename = ?
                 WHERE track_id = ? AND (filename IS NULL OR filename != ?)",
                &[
                    Value::text(filename),
                    Value::text(track_id),
                    Value::text(filename),
                ],
            )
            .await
    }

    /// Events, oldest first, the ones *filter* names.
    pub async fn events(&self, filter: EventFilter<'_>) -> DbResult<Vec<WatchEvent>> {
        let mut args: Vec<Value> = Vec::new();
        let where_clause = match filter {
            EventFilter::All => String::new(),
            EventFilter::Watch(playlist_id) => {
                args.push(Value::int(playlist_id));
                " WHERE playlist_id = ?".to_string()
            }
            EventFilter::Files {
                filename,
                track_ids,
            } => {
                let mut clauses: Vec<String> = Vec::new();
                if let Some(filename) = filename {
                    clauses.push("filename = ?".to_string());
                    args.push(Value::text(filename));
                }
                if !track_ids.is_empty() {
                    clauses.push(format!("track_id IN ({})", marks(track_ids.len())));
                    args.extend(track_ids.iter().map(Value::text));
                }
                if clauses.is_empty() {
                    String::new()
                } else {
                    format!(" WHERE {}", clauses.join(" OR "))
                }
            }
        };
        let rows = self
            .conn()
            .await?
            .fetch_all(
                &format!(
                    "SELECT {EVENT_COLUMNS} FROM watch_events{where_clause} \
                     ORDER BY happened_at, id"
                ),
                &args,
            )
            .await?;
        rows.iter().map(row_to_event).collect()
    }

    /// The `downloaded_tracks` rows (every watch) holding the file *filename*,
    /// or any of *track_ids*: who holds the song now.
    pub async fn holdings(&self, filename: &str, track_ids: &[String]) -> DbResult<Vec<Holding>> {
        let mut clauses = vec!["filename = ?".to_string()];
        let mut args = vec![Value::text(filename)];
        if !track_ids.is_empty() {
            clauses.push(format!("track_spotify_id IN ({})", marks(track_ids.len())));
            args.extend(track_ids.iter().map(Value::text));
        }
        let rows = self
            .conn()
            .await?
            .fetch_all(
                &format!(
                    "SELECT playlist_id, track_spotify_id, filename, downloaded_at \
                     FROM downloaded_tracks WHERE {}",
                    clauses.join(" OR ")
                ),
                &args,
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(Holding {
                    playlist_id: row.i64("playlist_id")?,
                    track_id: row.text("track_spotify_id")?,
                    filename: row.opt_text("filename")?,
                    downloaded_at: row.text("downloaded_at")?,
                })
            })
            .collect()
    }

    /// Remember that the watch could not download *song* this time.
    ///
    /// A row that already exists has its count raised and its text refreshed,
    /// so the wait grows from the first failure, not the latest.
    pub async fn record_failure(
        &self,
        playlist_id: i64,
        song: &FailedSong,
        error: &str,
    ) -> DbResult<()> {
        let track_id = song.song_id.trim();
        if track_id.is_empty() {
            return Ok(());
        }
        let artists = song
            .artists
            .iter()
            .filter(|artist| !artist.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let now = downtify_db::time::now_iso();
        self.conn()
            .await?
            .execute(
                "INSERT INTO watch_failures
                   (playlist_id, track_id, name, artists, error, attempts,
                    first_failed_at, last_failed_at)
                 VALUES (?, ?, ?, ?, ?, 1, ?, ?)
                 ON CONFLICT(playlist_id, track_id) DO UPDATE SET
                   name = excluded.name, artists = excluded.artists,
                   error = excluded.error,
                   attempts = watch_failures.attempts + 1,
                   last_failed_at = excluded.last_failed_at",
                &[
                    Value::int(playlist_id),
                    Value::text(track_id),
                    Value::text(&song.name),
                    Value::text(artists),
                    Value::text(error.chars().take(500).collect::<String>()),
                    Value::text(&now),
                    Value::text(&now),
                ],
            )
            .await?;
        Ok(())
    }

    /// Drop every failure of a watch (the user starts the count over).
    pub async fn forget_failures(&self, playlist_id: i64) -> DbResult<u64> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM watch_failures WHERE playlist_id = ?",
                &[Value::int(playlist_id)],
            )
            .await
    }

    /// Drop the failures of tracks no longer in the playlist.
    pub async fn forget_failures_except(
        &self,
        playlist_id: i64,
        track_ids: &HashSet<String>,
    ) -> DbResult<u64> {
        let conn = self.conn().await?;
        let rows = conn
            .fetch_all(
                "SELECT track_id FROM watch_failures WHERE playlist_id = ?",
                &[Value::int(playlist_id)],
            )
            .await?;
        let mut dropped = 0;
        for row in &rows {
            let track_id = row.text("track_id")?;
            if !track_ids.contains(&track_id) {
                dropped += conn
                    .execute(
                        "DELETE FROM watch_failures WHERE playlist_id = ? AND track_id = ?",
                        &[Value::int(playlist_id), Value::text(&track_id)],
                    )
                    .await?;
            }
        }
        Ok(dropped)
    }

    /// The tracks the watch keeps failing to download, latest first.
    pub async fn failures(&self, playlist_id: i64) -> DbResult<Vec<WatchFailure>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT playlist_id, track_id, name, artists, error, attempts,
                        first_failed_at, last_failed_at
                 FROM watch_failures WHERE playlist_id = ?
                 ORDER BY last_failed_at DESC",
                &[Value::int(playlist_id)],
            )
            .await?;
        rows.iter().map(row_to_failure).collect()
    }

    /// The failing tracks of every watch (or of *playlist_ids*), each with its
    /// watch id, latest first: the Queue's "Still missing" list.
    pub async fn all_failures(&self, playlist_ids: Option<&[i64]>) -> DbResult<Vec<WatchFailure>> {
        let mut args: Vec<Value> = Vec::new();
        let mut sql = "SELECT playlist_id, track_id, name, artists, error, attempts, \
                       first_failed_at, last_failed_at FROM watch_failures"
            .to_string();
        if let Some(playlist_ids) = playlist_ids {
            let mut ids = playlist_ids.to_vec();
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            sql.push_str(&format!(" WHERE playlist_id IN ({})", marks(ids.len())));
            args.extend(ids.into_iter().map(Value::int));
        }
        sql.push_str(" ORDER BY last_failed_at DESC");
        let rows = self.conn().await?.fetch_all(&sql, &args).await?;
        rows.iter().map(row_to_failure).collect()
    }

    /// Which of *track_ids* some watch holds a file for by now.
    pub async fn downloaded_track_ids(&self, track_ids: &[String]) -> DbResult<HashSet<String>> {
        let mut ids: Vec<String> = track_ids
            .iter()
            .filter(|track_id| !track_id.is_empty())
            .cloned()
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let conn = self.conn().await?;
        let mut found: HashSet<String> = HashSet::new();
        for chunk in ids.chunks(500) {
            let rows = conn
                .fetch_all(
                    &format!(
                        "SELECT DISTINCT track_spotify_id FROM downloaded_tracks \
                         WHERE track_spotify_id IN ({})",
                        marks(chunk.len())
                    ),
                    &chunk.iter().map(Value::text).collect::<Vec<_>>(),
                )
                .await?;
            for row in &rows {
                found.insert(row.text("track_spotify_id")?);
            }
        }
        Ok(found)
    }

    /// `{(watch id, target key): songs it downloaded more than once}` — fetched
    /// again each time, not just linked (see [`crate::watch_progress`]).
    pub async fn repeat_counts(&self) -> DbResult<HashMap<(i64, String), i64>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT playlist_id, watch_key, COUNT(*) AS n FROM (
                     SELECT playlist_id, watch_key, track_id
                     FROM watch_events
                     WHERE outcome = ?
                     GROUP BY playlist_id, watch_key, track_id
                     HAVING COUNT(*) > 1
                 ) AS again GROUP BY playlist_id, watch_key",
                &[Value::text(OUTCOME_DOWNLOADED)],
            )
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            out.insert(
                (row.i64("playlist_id")?, row.text("watch_key")?),
                row.i64("n")?,
            );
        }
        Ok(out)
    }

    /// `{watch id: tracks failing}`.
    pub async fn failure_counts(&self) -> DbResult<HashMap<i64, i64>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT playlist_id, COUNT(*) AS n FROM watch_failures GROUP BY playlist_id",
                &[],
            )
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            out.insert(row.i64("playlist_id")?, row.i64("n")?);
        }
        Ok(out)
    }
}

/// `?, ?, ?` with one placeholder per value (the Python `_marks`).
fn marks(count: usize) -> String {
    vec!["?"; count].join(", ")
}

/// Build a [`WatchEvent`] from a `watch_events` row.
fn row_to_event(row: &AnyRow) -> DbResult<WatchEvent> {
    Ok(WatchEvent {
        playlist_id: row.i64("playlist_id")?,
        watch_key: row.text("watch_key")?,
        watch_name: row.text("watch_name")?,
        user_id: row.i64("user_id")?,
        track_id: row.text("track_id")?,
        outcome: row.text("outcome")?,
        filename: row.opt_text("filename")?,
        provider: row.text("provider")?,
        initial: row.i64("initial")? != 0,
        happened_at: row.text("happened_at")?,
    })
}

/// Build a [`WatchFailure`] from a `watch_failures` row.
fn row_to_failure(row: &AnyRow) -> DbResult<WatchFailure> {
    Ok(WatchFailure {
        playlist_id: row.i64("playlist_id")?,
        track_id: row.text("track_id")?,
        name: row.text("name")?,
        artists: row.text("artists")?,
        error: row.text("error")?,
        attempts: row.i64("attempts")?,
        first_failed_at: row.text("first_failed_at")?,
        last_failed_at: row.text("last_failed_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MonitorStore;
    use crate::watch::{ALL_RELEASE_TYPES, KIND_PLAYLIST};
    use downtify_db::DatabaseSettings;

    struct TempDb {
        dir: std::path::PathBuf,
        watches: MonitorStore,
        history: WatchHistoryStore,
    }

    impl TempDb {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-watch-history-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
            let watches = MonitorStore::new(db.clone());
            watches.ensure_schema().await.unwrap();
            let history = WatchHistoryStore::new(db);
            history.ensure_schema().await.unwrap();
            TempDb {
                dir,
                watches,
                history,
            }
        }

        async fn watch(&self, key: &str) -> i64 {
            self.watches
                .add_playlist(
                    key,
                    "Chill",
                    "https://open.spotify.com/playlist/xyz",
                    60,
                    KIND_PLAYLIST,
                    ALL_RELEASE_TYPES,
                    false,
                    0,
                )
                .await
                .unwrap()
                .id
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn song(id: &str, name: &str, artists: &[&str]) -> FailedSong {
        FailedSong {
            song_id: id.into(),
            name: name.into(),
            artists: artists.iter().map(|a| (*a).to_string()).collect(),
        }
    }

    #[tokio::test]
    async fn an_event_names_the_watch_as_it_was() {
        let temp = TempDb::new("event").await;
        let watch = temp.watch("abc").await;
        temp.history
            .record_added(
                watch,
                "track-1",
                Some("A.mp3"),
                OUTCOME_DOWNLOADED,
                "ytmusic",
                true,
            )
            .await
            .unwrap();
        let events = temp
            .history
            .events(EventFilter::Watch(watch))
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.watch_key, "abc");
        assert_eq!(event.watch_name, "Chill");
        assert_eq!(event.track_id, "track-1");
        assert_eq!(event.outcome, OUTCOME_DOWNLOADED);
        assert_eq!(event.filename.as_deref(), Some("A.mp3"));
        assert_eq!(event.provider, "ytmusic");
        assert!(event.initial);
    }

    #[tokio::test]
    async fn events_outlive_the_watch_they_name() {
        let temp = TempDb::new("outlive").await;
        let watch = temp.watch("abc").await;
        temp.history
            .record_added(watch, "t", None, OUTCOME_LINKED, "", false)
            .await
            .unwrap();
        temp.watches.delete_playlist(watch).await.unwrap();
        let events = temp
            .history
            .events(EventFilter::Files {
                filename: None,
                track_ids: &["t".to_string()],
            })
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].watch_key, "abc");
    }

    #[tokio::test]
    async fn recording_a_download_clears_the_failure_it_had() {
        let temp = TempDb::new("clears").await;
        let watch = temp.watch("abc").await;
        temp.history
            .record_failure(watch, &song("t", "Song", &["A"]), "no source")
            .await
            .unwrap();
        assert_eq!(temp.history.failures(watch).await.unwrap().len(), 1);
        temp.history
            .record_added(
                watch,
                "t",
                Some("A.mp3"),
                OUTCOME_DOWNLOADED,
                "ytmusic",
                false,
            )
            .await
            .unwrap();
        assert!(temp.history.failures(watch).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn failing_again_raises_the_count_and_keeps_the_first_failure() {
        let temp = TempDb::new("counts").await;
        let watch = temp.watch("abc").await;
        temp.history
            .record_failure(watch, &song("t", "Song", &["A", "B"]), "first")
            .await
            .unwrap();
        let first = temp.history.failures(watch).await.unwrap().remove(0);
        temp.history
            .record_failure(watch, &song("t", "Song", &["A", "B"]), "second")
            .await
            .unwrap();
        let second = temp.history.failures(watch).await.unwrap().remove(0);
        assert_eq!(second.attempts, 2);
        assert_eq!(second.error, "second");
        assert_eq!(second.first_failed_at, first.first_failed_at);
        assert_eq!(second.artists, "A, B");
    }

    #[tokio::test]
    async fn a_song_without_an_id_is_not_recorded() {
        let temp = TempDb::new("no-id").await;
        let watch = temp.watch("abc").await;
        temp.history
            .record_failure(watch, &song("  ", "Song", &["A"]), "boom")
            .await
            .unwrap();
        assert!(temp.history.failures(watch).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn forgetting_drops_the_failures_named_and_no_others() {
        let temp = TempDb::new("forget").await;
        let watch = temp.watch("abc").await;
        for id in ["a", "b", "c"] {
            temp.history
                .record_failure(watch, &song(id, "Song", &["A"]), "boom")
                .await
                .unwrap();
        }
        let keep: HashSet<String> = ["a".to_string(), "c".to_string()].into();
        assert_eq!(
            temp.history
                .forget_failures_except(watch, &keep)
                .await
                .unwrap(),
            1
        );
        let left: Vec<String> = temp
            .history
            .failures(watch)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.track_id)
            .collect();
        assert_eq!(left.len(), 2);
        assert!(!left.contains(&"b".to_string()));
        assert_eq!(temp.history.forget_failures(watch).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn holdings_and_downloaded_ids_report_who_has_the_song() {
        let temp = TempDb::new("holdings").await;
        let watch = temp.watch("abc").await;
        temp.watches
            .mark_downloaded(watch, "t", Some("A.mp3"), None, "", false)
            .await
            .unwrap();
        temp.watches
            .mark_downloaded(watch, "u", Some("B.mp3"), None, "", false)
            .await
            .unwrap();
        // The file names one row, the track id the other.
        let holdings = temp
            .history
            .holdings("A.mp3", &["u".to_string()])
            .await
            .unwrap();
        assert_eq!(holdings.len(), 2);
        let ids = temp
            .history
            .downloaded_track_ids(&["t".to_string(), "missing".to_string()])
            .await
            .unwrap();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("t"));
    }

    #[tokio::test]
    async fn renaming_points_the_events_at_the_new_file() {
        let temp = TempDb::new("rename").await;
        let watch = temp.watch("abc").await;
        temp.history
            .record_added(watch, "t", Some("old.mp3"), OUTCOME_DOWNLOADED, "", false)
            .await
            .unwrap();
        assert_eq!(temp.history.rename_file("t", "new.mp3").await.unwrap(), 1);
        // A second rename to the same name changes nothing.
        assert_eq!(temp.history.rename_file("t", "new.mp3").await.unwrap(), 0);
        let events = temp
            .history
            .events(EventFilter::Watch(watch))
            .await
            .unwrap();
        assert_eq!(events[0].filename.as_deref(), Some("new.mp3"));
    }

    #[tokio::test]
    async fn a_download_twice_is_counted_as_a_repeat() {
        let temp = TempDb::new("repeat").await;
        let watch = temp.watch("abc").await;
        for _ in 0..2 {
            temp.history
                .record_added(
                    watch,
                    "t",
                    Some("A.mp3"),
                    OUTCOME_DOWNLOADED,
                    "ytmusic",
                    false,
                )
                .await
                .unwrap();
        }
        temp.history
            .record_added(
                watch,
                "other",
                Some("B.mp3"),
                OUTCOME_DOWNLOADED,
                "ytmusic",
                false,
            )
            .await
            .unwrap();
        let repeats = temp.history.repeat_counts().await.unwrap();
        assert_eq!(repeats.get(&(watch, "abc".to_string())), Some(&1));
    }

    #[tokio::test]
    async fn the_counts_group_by_watch() {
        let temp = TempDb::new("grouped").await;
        let one = temp.watch("one").await;
        let two = temp.watch("two").await;
        temp.history
            .record_failure(one, &song("a", "Song", &["A"]), "boom")
            .await
            .unwrap();
        temp.history
            .record_failure(one, &song("b", "Song", &["A"]), "boom")
            .await
            .unwrap();
        temp.history
            .record_failure(two, &song("c", "Song", &["A"]), "boom")
            .await
            .unwrap();
        let counts = temp.history.failure_counts().await.unwrap();
        assert_eq!(counts.get(&one), Some(&2));
        assert_eq!(counts.get(&two), Some(&1));
        assert_eq!(temp.history.all_failures(None).await.unwrap().len(), 3);
        assert_eq!(
            temp.history.all_failures(Some(&[one])).await.unwrap().len(),
            2
        );
        assert!(
            temp.history
                .all_failures(Some(&[]))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_backfill_turns_earlier_downloads_into_events() {
        let temp = TempDb::new("backfill").await;
        let watch = temp.watch("abc").await;
        // A download recorded while the history did not exist yet.
        temp.watches
            .mark_downloaded(watch, "old", Some("Old.mp3"), None, "", false)
            .await
            .unwrap();
        assert!(
            temp.history
                .events(EventFilter::Watch(watch))
                .await
                .unwrap()
                .iter()
                .all(|event| event.track_id != "old")
        );
        assert_eq!(temp.history.backfill().await.unwrap(), 1);
        let events = temp
            .history
            .events(EventFilter::Watch(watch))
            .await
            .unwrap();
        let backfilled = events
            .iter()
            .find(|event| event.track_id == "old")
            .expect("the earlier download became an event");
        assert_eq!(backfilled.outcome, OUTCOME_UNKNOWN);
        // It was downloaded on the watch's first day, so it is its backfill.
        assert!(backfilled.initial);
    }

    #[tokio::test]
    async fn a_failure_row_becomes_the_backoffs_shape() {
        let temp = TempDb::new("shape").await;
        let watch = temp.watch("abc").await;
        temp.history
            .record_failure(watch, &song("t", "Song", &["A"]), "boom")
            .await
            .unwrap();
        let row = temp.history.failures(watch).await.unwrap().remove(0);
        let failure = row.as_failure();
        assert_eq!(failure.track_id, "t");
        assert_eq!(failure.first_failed_at, row.first_failed_at);
        assert_eq!(failure.last_failed_at, row.last_failed_at);
    }
}
