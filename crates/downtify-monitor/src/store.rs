//! The monitor database: watches, what they downloaded and what they saw
//! (`CAP-08`, `TA-209`).
//!
//! This is the Rust home of the `PlaylistMonitorDB` half of
//! `downtify/monitor/core.py`: the `monitored_playlists` table a watch is a row
//! of, the `downloaded_tracks` table that keeps a watch from fetching the same
//! song twice, and the `seen_albums` table an artist watch records the releases
//! it has dealt with in.
//!
//! All three live in the `monitor` store group (`downtify_monitor.db`). The
//! table shape is the **final** one - the legacy `ALTER TABLE` migrations in
//! the Python original are there to upgrade years-old SQLite files, which a
//! brand-new Rust database never has.

use downtify_db::{AnyRow, Backend, Conn, Db, Result as DbResult, StoreGroup, Value};

use crate::artist_release_store::ArtistReleaseStore;
use crate::download_policy::DownloadPolicy;
use crate::watch::{ALL_RELEASE_TYPES, KIND_PLAYLIST, MonitoredPlaylist};
use crate::watch_history::WatchHistoryStore;

/// The schema a fresh monitor database gets ([`MonitorStore::ensure_schema`]).
///
/// `album,single,ep` is [`diff`][crate::watch::ALL_RELEASE_TYPES] spelled out
/// for the column default, and `playlist` is [`KIND_PLAYLIST`].
pub const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS monitored_playlists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    spotify_id TEXT NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    interval_minutes INTEGER NOT NULL DEFAULT 60,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_checked TEXT,
    last_track_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'playlist',
    release_types TEXT NOT NULL DEFAULT 'album,single,ep',
    new_only INTEGER NOT NULL DEFAULT 0,
    baseline_pending INTEGER NOT NULL DEFAULT 0,
    user_id INTEGER NOT NULL DEFAULT 0,
    deezer_id TEXT NOT NULL DEFAULT '',
    musicbrainz_id TEXT NOT NULL DEFAULT '',
    musicbrainz_kinds TEXT,
    UNIQUE(spotify_id, user_id)
);
CREATE TABLE IF NOT EXISTS downloaded_tracks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id INTEGER NOT NULL,
    track_spotify_id TEXT NOT NULL,
    filename TEXT,
    downloaded_at TEXT NOT NULL,
    FOREIGN KEY (playlist_id) REFERENCES monitored_playlists(id)
        ON DELETE CASCADE,
    UNIQUE(playlist_id, track_spotify_id)
);
CREATE TABLE IF NOT EXISTS seen_albums (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id INTEGER NOT NULL,
    album_id TEXT NOT NULL,
    name TEXT,
    seen_at TEXT NOT NULL,
    skipped INTEGER NOT NULL DEFAULT 0,
    last_attempt TEXT,
    FOREIGN KEY (playlist_id) REFERENCES monitored_playlists(id)
        ON DELETE CASCADE,
    UNIQUE(playlist_id, album_id)
);
";

/// How many `downloaded_tracks` rows [`MonitorStore::reconcile_page`] reads at
/// a time: one `stat()` per row is off the event loop, and a page must not
/// hold a connection across that file I/O (the Python `_RECONCILE_PAGE`).
const RECONCILE_PAGE: i64 = 500;

/// The monitor store, over the [`StoreGroup::Monitor`] database.
#[derive(Clone)]
pub struct MonitorStore {
    db: Db,
    history: WatchHistoryStore,
    releases: ArtistReleaseStore,
    policy: DownloadPolicy,
}

/// The fields [`MonitorStore::update_playlist`] may change, each `None` when
/// left alone.
///
/// `last_checked` and `musicbrainz_kinds` are double-`Option`s: the outer
/// `None` means "leave it", `Some(None)` means "set it to SQL NULL".
#[derive(Debug, Default, Clone)]
pub struct WatchUpdate {
    /// How often to check it, in minutes.
    pub interval_minutes: Option<i64>,
    /// Whether the sweep checks it at all.
    pub enabled: Option<bool>,
    /// When it was last checked (`Some(None)`: forget the last check).
    pub last_checked: Option<Option<String>>,
    /// How many tracks it held at its last check.
    pub last_track_count: Option<i64>,
    /// Its display name.
    pub name: Option<String>,
    /// The URL it was added with.
    pub url: Option<String>,
    /// Artist watches: the release types to download.
    pub release_types: Option<String>,
    /// Artist watches: "new releases only".
    pub new_only: Option<bool>,
    /// Artist watches: still to record the current discography.
    pub baseline_pending: Option<bool>,
    /// Artist watches: the artist's Deezer id.
    pub deezer_id: Option<String>,
    /// Artist watches: the artist's MusicBrainz id.
    pub musicbrainz_id: Option<String>,
    /// Artist watches: the MusicBrainz kinds this watch lets in
    /// (`Some(None)`: follow the setting).
    pub musicbrainz_kinds: Option<Option<String>>,
}

impl MonitorStore {
    /// A store over *db*.
    pub fn new(db: Db) -> Self {
        MonitorStore {
            history: WatchHistoryStore::new(db.clone()),
            releases: ArtistReleaseStore::new(db.clone()),
            policy: DownloadPolicy::new(db.clone()),
            db,
        }
    }

    /// The `monitor` group connection.
    pub async fn conn(&self) -> DbResult<Conn> {
        self.db.conn(StoreGroup::Monitor).await
    }

    /// The `watch_events` / `watch_failures` half of the same database.
    pub fn history(&self) -> &WatchHistoryStore {
        &self.history
    }

    /// The `artist_release_tracks` half of the same database.
    pub fn releases(&self) -> &ArtistReleaseStore {
        &self.releases
    }

    /// The automatic-download exclusions and their cumulative budgets
    /// (`CAP-11`, `API-28`).
    pub fn download_policy(&self) -> &DownloadPolicy {
        &self.policy
    }

    /// Create the tables when they are missing.
    ///
    /// On the server backend the schema comes from the migrations, so only the
    /// SQLite DDL runs here.
    pub async fn ensure_schema(&self) -> DbResult<()> {
        if self.db.backend() == Backend::Sqlite {
            self.conn().await?.execute_script(SQLITE_SCHEMA).await?;
        }
        self.history.ensure_schema().await?;
        self.releases.ensure_schema().await?;
        self.policy.ensure_schema().await
    }

    /// Add a watch and return it.
    #[allow(clippy::too_many_arguments)]
    pub async fn add_playlist(
        &self,
        spotify_id: &str,
        name: &str,
        url: &str,
        interval_minutes: i64,
        kind: &str,
        release_types: &str,
        new_only: bool,
        user_id: i64,
    ) -> DbResult<MonitoredPlaylist> {
        let conn = self.conn().await?;
        let release_types = if release_types.is_empty() {
            ALL_RELEASE_TYPES
        } else {
            release_types
        };
        let new_id = conn
            .insert_returning_id(
                "INSERT INTO monitored_playlists
                   (spotify_id, name, url, interval_minutes, enabled,
                    created_at, kind, release_types, new_only,
                    baseline_pending, user_id)
                 VALUES (?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?)",
                &[
                    Value::text(spotify_id),
                    Value::text(name),
                    Value::text(url),
                    Value::int(interval_minutes),
                    Value::text(downtify_db::time::now_iso()),
                    Value::text(kind),
                    Value::text(release_types),
                    Value::from(new_only),
                    Value::from(new_only),
                    Value::int(user_id),
                ],
            )
            .await?;
        self.get_playlist(new_id)
            .await?
            .ok_or_else(|| downtify_db::DbError::message("the watch vanished after insert"))
    }

    /// Give pre-feature watches (`user_id` `0`) to *user_id*; returns how many
    /// rows changed.
    pub async fn reassign_legacy(&self, user_id: i64) -> DbResult<u64> {
        if user_id == 0 {
            return Ok(0);
        }
        self.conn()
            .await?
            .execute(
                "UPDATE monitored_playlists SET user_id = ? WHERE user_id = 0",
                &[Value::int(user_id)],
            )
            .await
    }

    /// Every watch, newest first; only *user_id*'s when given.
    pub async fn list_playlists(&self, user_id: Option<i64>) -> DbResult<Vec<MonitoredPlaylist>> {
        let conn = self.conn().await?;
        let rows = match user_id {
            Some(user_id) => {
                conn.fetch_all(
                    "SELECT * FROM monitored_playlists WHERE user_id = ? \
                     ORDER BY created_at DESC",
                    &[Value::int(user_id)],
                )
                .await?
            }
            None => {
                conn.fetch_all(
                    "SELECT * FROM monitored_playlists ORDER BY created_at DESC",
                    &[],
                )
                .await?
            }
        };
        rows.iter().map(row_to_watch).collect()
    }

    /// The watch with *playlist_id*, if any.
    pub async fn get_playlist(&self, playlist_id: i64) -> DbResult<Option<MonitoredPlaylist>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT * FROM monitored_playlists WHERE id = ?",
                &[Value::int(playlist_id)],
            )
            .await?;
        row.as_ref().map(row_to_watch).transpose()
    }

    /// The watch keyed by *spotify_id*, the first of *user_id*'s when given.
    pub async fn get_by_spotify_id(
        &self,
        spotify_id: &str,
        user_id: Option<i64>,
    ) -> DbResult<Option<MonitoredPlaylist>> {
        let conn = self.conn().await?;
        let row = match user_id {
            Some(user_id) => {
                conn.fetch_optional(
                    "SELECT * FROM monitored_playlists WHERE spotify_id = ? \
                     AND user_id = ?",
                    &[Value::text(spotify_id), Value::int(user_id)],
                )
                .await?
            }
            None => {
                conn.fetch_optional(
                    "SELECT * FROM monitored_playlists WHERE spotify_id = ? \
                     ORDER BY id LIMIT 1",
                    &[Value::text(spotify_id)],
                )
                .await?
            }
        };
        row.as_ref().map(row_to_watch).transpose()
    }

    /// Delete a watch (its downloaded-track and seen-album rows cascade).
    pub async fn delete_playlist(&self, playlist_id: i64) -> DbResult<bool> {
        let affected = self
            .conn()
            .await?
            .execute(
                "DELETE FROM monitored_playlists WHERE id = ?",
                &[Value::int(playlist_id)],
            )
            .await?;
        Ok(affected > 0)
    }

    /// Apply *update* to a watch and return it (`None` when it is gone).
    pub async fn update_playlist(
        &self,
        playlist_id: i64,
        update: &WatchUpdate,
    ) -> DbResult<Option<MonitoredPlaylist>> {
        let mut sets: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();

        let add = |sets: &mut Vec<String>, args: &mut Vec<Value>, column: &str, value: Value| {
            sets.push(format!("{column} = ?"));
            args.push(value);
        };

        if let Some(value) = update.interval_minutes {
            add(&mut sets, &mut args, "interval_minutes", Value::int(value));
        }
        if let Some(value) = update.enabled {
            add(&mut sets, &mut args, "enabled", Value::from(value));
        }
        if let Some(value) = &update.last_checked {
            add(
                &mut sets,
                &mut args,
                "last_checked",
                Value::opt_text(value.clone()),
            );
        }
        if let Some(value) = update.last_track_count {
            add(&mut sets, &mut args, "last_track_count", Value::int(value));
        }
        if let Some(value) = &update.name {
            add(&mut sets, &mut args, "name", Value::text(value));
        }
        if let Some(value) = &update.url {
            add(&mut sets, &mut args, "url", Value::text(value));
        }
        if let Some(value) = &update.release_types {
            add(&mut sets, &mut args, "release_types", Value::text(value));
        }
        if let Some(value) = update.new_only {
            add(&mut sets, &mut args, "new_only", Value::from(value));
        }
        if let Some(value) = update.baseline_pending {
            add(&mut sets, &mut args, "baseline_pending", Value::from(value));
        }
        if let Some(value) = &update.deezer_id {
            add(&mut sets, &mut args, "deezer_id", Value::text(value));
        }
        if let Some(value) = &update.musicbrainz_id {
            add(&mut sets, &mut args, "musicbrainz_id", Value::text(value));
        }
        if let Some(value) = &update.musicbrainz_kinds {
            add(
                &mut sets,
                &mut args,
                "musicbrainz_kinds",
                Value::opt_text(value.clone()),
            );
        }

        if sets.is_empty() {
            return self.get_playlist(playlist_id).await;
        }

        let sql = format!(
            "UPDATE monitored_playlists SET {} WHERE id = ?",
            sets.join(", ")
        );
        args.push(Value::int(playlist_id));
        self.conn().await?.execute(&sql, &args).await?;
        self.get_playlist(playlist_id).await
    }

    /// Point a watch at a different playlist or artist.
    ///
    /// Keeps its id, interval and enabled state, but starts over like a new
    /// watch: the name follows the new target and the download and release
    /// history of the old one is dropped.
    pub async fn retarget_playlist(
        &self,
        playlist_id: i64,
        spotify_id: &str,
        name: &str,
        url: &str,
    ) -> DbResult<Option<MonitoredPlaylist>> {
        let conn = self.conn().await?;
        let affected = conn
            .execute(
                "UPDATE monitored_playlists
                    SET spotify_id = ?, name = ?, url = ?,
                        last_checked = NULL, last_track_count = 0,
                        baseline_pending = new_only, deezer_id = '',
                        musicbrainz_id = ''
                  WHERE id = ?",
                &[
                    Value::text(spotify_id),
                    Value::text(name),
                    Value::text(url),
                    Value::int(playlist_id),
                ],
            )
            .await?;
        if affected == 0 {
            return Ok(None);
        }
        conn.execute(
            "DELETE FROM downloaded_tracks WHERE playlist_id = ?",
            &[Value::int(playlist_id)],
        )
        .await?;
        conn.execute(
            "DELETE FROM seen_albums WHERE playlist_id = ?",
            &[Value::int(playlist_id)],
        )
        .await?;
        self.get_playlist(playlist_id).await
    }

    /// `{track id: filename}` for everything a watch has downloaded.
    pub async fn get_track_filenames(
        &self,
        playlist_id: i64,
    ) -> DbResult<std::collections::HashMap<String, Option<String>>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT track_spotify_id, filename FROM downloaded_tracks \
                 WHERE playlist_id = ?",
                &[Value::int(playlist_id)],
            )
            .await?;
        let mut out = std::collections::HashMap::new();
        for row in &rows {
            out.insert(row.text("track_spotify_id")?, row.opt_text("filename")?);
        }
        Ok(out)
    }

    /// Record that a watch downloaded *track_spotify_id*.
    ///
    /// *outcome* names how it got there ([`crate::watch_history::OUTCOME_DOWNLOADED`]
    /// or `_LINKED`); `None` records the track without an event (a caller that
    /// only needs `downloaded_tracks`). Recording an outcome also clears the
    /// track's failure, if it had one.
    pub async fn mark_downloaded(
        &self,
        playlist_id: i64,
        track_spotify_id: &str,
        filename: Option<&str>,
        outcome: Option<&str>,
        provider: &str,
        initial: bool,
    ) -> DbResult<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO downloaded_tracks
                   (playlist_id, track_spotify_id, filename, downloaded_at)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT(playlist_id, track_spotify_id) DO UPDATE SET
                   downloaded_at = excluded.downloaded_at,
                   filename = excluded.filename",
                &[
                    Value::int(playlist_id),
                    Value::text(track_spotify_id),
                    Value::opt_text(filename.map(str::to_string)),
                    Value::text(downtify_db::time::now_iso()),
                ],
            )
            .await?;
        if let Some(outcome) = outcome {
            self.history
                .record_added(
                    playlist_id,
                    track_spotify_id,
                    filename,
                    outcome,
                    provider,
                    initial,
                )
                .await?;
        }
        Ok(())
    }

    /// The album ids an artist watch has already dealt with.
    pub async fn get_seen_album_ids(
        &self,
        playlist_id: i64,
    ) -> DbResult<std::collections::HashSet<String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT album_id FROM seen_albums WHERE playlist_id = ?",
                &[Value::int(playlist_id)],
            )
            .await?;
        let mut out = std::collections::HashSet::new();
        for row in &rows {
            out.insert(row.text("album_id")?);
        }
        Ok(out)
    }

    /// Record that an artist watch has dealt with *album_id*.
    pub async fn mark_album_seen(
        &self,
        playlist_id: i64,
        album_id: &str,
        name: Option<&str>,
    ) -> DbResult<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO seen_albums
                   (playlist_id, album_id, name, seen_at, skipped, last_attempt)
                 VALUES (?, ?, ?, ?, 0, ?)
                 ON CONFLICT(playlist_id, album_id) DO UPDATE SET
                   name = excluded.name, skipped = 0,
                   last_attempt = excluded.last_attempt",
                &[
                    Value::int(playlist_id),
                    Value::text(album_id),
                    Value::opt_text(name.map(str::to_string)),
                    Value::text(downtify_db::time::now_iso()),
                    Value::text(downtify_db::time::now_iso()),
                ],
            )
            .await?;
        Ok(())
    }

    /// Record *albums* as already there when a "new releases only" watch
    /// starts, without downloading them; returns how many were added.
    ///
    /// A release that was downloaded before keeps its row as is.
    pub async fn mark_albums_skipped(
        &self,
        playlist_id: i64,
        albums: &[(&str, Option<&str>)],
    ) -> DbResult<u64> {
        let conn = self.conn().await?;
        let now = downtify_db::time::now_iso();
        let mut added = 0;
        for (album_id, name) in albums {
            if album_id.is_empty() {
                continue;
            }
            added += conn
                .execute(
                    "INSERT INTO seen_albums
                       (playlist_id, album_id, name, seen_at, skipped)
                     VALUES (?, ?, ?, ?, 1)
                     ON CONFLICT(playlist_id, album_id) DO NOTHING",
                    &[
                        Value::int(playlist_id),
                        Value::text(*album_id),
                        Value::opt_text(name.map(str::to_string)),
                        Value::text(&now),
                    ],
                )
                .await?;
        }
        Ok(added)
    }

    /// Drop the releases a "new releases only" watch skipped, so the next
    /// check downloads them — turning the option off; returns how many.
    pub async fn forget_skipped_albums(&self, playlist_id: i64) -> DbResult<u64> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM seen_albums WHERE playlist_id = ? AND skipped = 1",
                &[Value::int(playlist_id)],
            )
            .await
    }

    /// Turn "new releases only" on or off for an artist watch.
    ///
    /// On: the next check records whatever the artist has released by then as
    /// already there, so only later releases download. Off: the releases it
    /// skipped are forgotten, so the next check downloads the back catalogue
    /// after all.
    pub async fn set_new_only(
        &self,
        playlist_id: i64,
        new_only: bool,
    ) -> DbResult<Option<MonitoredPlaylist>> {
        let current = self.get_playlist(playlist_id).await?;
        match &current {
            Some(watch) if watch.new_only != new_only => {}
            _ => return Ok(current),
        }
        if new_only {
            return self
                .update_playlist(
                    playlist_id,
                    &WatchUpdate {
                        new_only: Some(true),
                        baseline_pending: Some(true),
                        ..WatchUpdate::default()
                    },
                )
                .await;
        }
        self.forget_skipped_albums(playlist_id).await?;
        self.update_playlist(
            playlist_id,
            &WatchUpdate {
                new_only: Some(false),
                baseline_pending: Some(false),
                ..WatchUpdate::default()
            },
        )
        .await
    }

    /// Names of the watched playlists that downloaded *track_spotify_id*.
    pub async fn playlists_for_track(
        &self,
        track_spotify_id: &str,
    ) -> DbResult<std::collections::HashSet<String>> {
        let track_id = track_spotify_id.trim();
        if track_id.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT DISTINCT p.name FROM downloaded_tracks dt
                 JOIN monitored_playlists p ON p.id = dt.playlist_id
                 WHERE dt.track_spotify_id = ?",
                &[Value::text(track_id)],
            )
            .await?;
        let mut out = std::collections::HashSet::new();
        for row in &rows {
            out.insert(row.text("name")?);
        }
        Ok(out)
    }

    /// Point every watch's record of this track at *filename*.
    ///
    /// Used when the track is downloaded again elsewhere (another playlist, a
    /// single download), so a watch doesn't keep a stale path. Returns the
    /// playlists that have the track.
    pub async fn update_filename_for_spotify(
        &self,
        track_spotify_id: &str,
        filename: &str,
    ) -> DbResult<std::collections::HashSet<String>> {
        let track_id = track_spotify_id.trim();
        let name = filename.trim().replace('\\', "/");
        if track_id.is_empty() || name.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        self.conn()
            .await?
            .execute(
                "UPDATE downloaded_tracks SET filename = ?
                 WHERE track_spotify_id = ?
                 AND (filename IS NULL OR filename != ?)",
                &[
                    Value::text(&name),
                    Value::text(track_id),
                    Value::text(&name),
                ],
            )
            .await?;
        self.history.rename_file(track_id, &name).await?;
        self.playlists_for_track(track_id).await
    }

    /// Every `downloaded_tracks` row that has a filename, across every watch.
    ///
    /// For reports; the hourly sweep reads bounded pages instead
    /// ([`MonitorStore::reconcile_page`]).
    pub async fn list_all_downloaded_tracks(&self) -> DbResult<Vec<Holding>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT playlist_id, track_spotify_id, filename, downloaded_at
                 FROM downloaded_tracks WHERE filename IS NOT NULL",
                &[],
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

    /// The id the next [`MonitorStore::last_downloaded_track_id`] page starts
    /// from, when the sweep begins.
    pub async fn last_downloaded_track_id(&self) -> DbResult<i64> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT COALESCE(MAX(id), 0) AS last FROM downloaded_tracks",
                &[],
            )
            .await?;
        match row {
            Some(row) => row.i64("last"),
            None => Ok(0),
        }
    }

    /// Read one page of the reconcile sweep without holding a transaction
    /// across file I/O.
    ///
    /// The rows carry their `id` so the very file a check found gone can be
    /// forgotten by that id, and only while it still holds the filename and
    /// moment the check saw ([`MonitorStore::forget_missing_files`]).
    pub async fn reconcile_page(&self, after: i64, through: i64) -> DbResult<Vec<HeldTrack>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT id, playlist_id, track_spotify_id, filename, downloaded_at
                 FROM downloaded_tracks
                 WHERE id > ? AND id <= ? AND filename IS NOT NULL
                 ORDER BY id LIMIT ?",
                &[
                    Value::int(after),
                    Value::int(through),
                    Value::int(RECONCILE_PAGE),
                ],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(HeldTrack {
                    id: row.i64("id")?,
                    playlist_id: row.i64("playlist_id")?,
                    track_id: row.text("track_spotify_id")?,
                    filename: row.text("filename")?,
                    downloaded_at: row.text("downloaded_at")?,
                })
            })
            .collect()
    }

    /// Forgive the file names that only *seemed* gone: a row is dropped only
    /// while it still holds the filename and moment the check saw.
    pub async fn forget_missing_files(&self, missing: &[MissingFile]) -> DbResult<u64> {
        let conn = self.conn().await?;
        let mut dropped = 0;
        for file in missing {
            dropped += conn
                .execute(
                    "DELETE FROM downloaded_tracks
                     WHERE id = ? AND filename = ? AND downloaded_at = ?",
                    &[
                        Value::int(file.id),
                        Value::text(&file.filename),
                        Value::text(&file.downloaded_at),
                    ],
                )
                .await?;
        }
        Ok(dropped)
    }

    /// Delete the given `(playlist_id, track_spotify_id)` rows.
    ///
    /// The track becomes eligible for the watch's next check.
    pub async fn remove_downloaded_tracks(&self, pairs: &[(i64, String)]) -> DbResult<u64> {
        if pairs.is_empty() {
            return Ok(0);
        }
        let conn = self.conn().await?;
        for (playlist_id, track_id) in pairs {
            conn.execute(
                "DELETE FROM downloaded_tracks
                 WHERE playlist_id = ? AND track_spotify_id = ?",
                &[Value::int(*playlist_id), Value::text(track_id)],
            )
            .await?;
        }
        Ok(pairs.len() as u64)
    }
}

/// One `downloaded_tracks` row, as a reconcile page returns it.
pub type Holding = crate::watch_history::Holding;

/// One `downloaded_tracks` row as the reconcile sweep reads it, page by page.
///
/// Unlike a [`Holding`] this carries the row `id` and a non-`None` filename
/// (the page skips rows without one), which is exactly what a missing file
/// has to name to be forgotten safely ([`MonitorStore::forget_missing_files`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldTrack {
    /// The row's id.
    pub id: i64,
    /// The watch holding it.
    pub playlist_id: i64,
    /// The track it holds.
    pub track_id: String,
    /// The file it recorded.
    pub filename: String,
    /// When it was recorded.
    pub downloaded_at: String,
}

impl HeldTrack {
    /// This row as the [`MissingFile`] the sweep forgets.
    pub fn as_missing(&self) -> MissingFile {
        MissingFile {
            id: self.id,
            filename: self.filename.clone(),
            downloaded_at: self.downloaded_at.clone(),
        }
    }
}

/// A `downloaded_tracks` row the sweep believes the filesystem lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingFile {
    /// The row's id.
    pub id: i64,
    /// The filename it recorded.
    pub filename: String,
    /// When it was recorded.
    pub downloaded_at: String,
}

/// Build a [`MonitoredPlaylist`] from a `monitored_playlists` row.
fn row_to_watch(row: &AnyRow) -> DbResult<MonitoredPlaylist> {
    let kind = row.text("kind")?;
    let release_types = row.text("release_types")?;
    Ok(MonitoredPlaylist {
        id: row.i64("id")?,
        spotify_id: row.text("spotify_id")?,
        name: row.text("name")?,
        url: row.text("url")?,
        interval_minutes: row.i64("interval_minutes")?,
        enabled: row.i64("enabled")? != 0,
        last_checked: row.opt_text("last_checked")?,
        last_track_count: row.i64("last_track_count")?,
        created_at: row.text("created_at")?,
        user_id: row.i64("user_id")?,
        kind: if kind.is_empty() {
            KIND_PLAYLIST.to_string()
        } else {
            kind
        },
        release_types: if release_types.is_empty() {
            ALL_RELEASE_TYPES.to_string()
        } else {
            release_types
        },
        new_only: row.i64("new_only")? != 0,
        baseline_pending: row.i64("baseline_pending")? != 0,
        deezer_id: row.opt_text("deezer_id")?.unwrap_or_default(),
        musicbrainz_id: row.opt_text("musicbrainz_id")?.unwrap_or_default(),
        musicbrainz_kinds: row.opt_text("musicbrainz_kinds")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::DatabaseSettings;

    struct TempDb {
        dir: std::path::PathBuf,
        store: MonitorStore,
    }

    impl TempDb {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-monitor-store-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
            let store = MonitorStore::new(db);
            store.ensure_schema().await.unwrap();
            TempDb { dir, store }
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn add(store: &MonitorStore, key: &str, user_id: i64) -> MonitoredPlaylist {
        store
            .add_playlist(
                key,
                "Chill",
                "https://open.spotify.com/playlist/xyz",
                60,
                KIND_PLAYLIST,
                ALL_RELEASE_TYPES,
                false,
                user_id,
            )
            .await
            .unwrap()
    }

    async fn add_named(
        store: &MonitorStore,
        key: &str,
        name: &str,
        user_id: i64,
    ) -> MonitoredPlaylist {
        store
            .add_playlist(
                key,
                name,
                "https://open.spotify.com/playlist/xyz",
                60,
                crate::watch::KIND_ARTIST,
                ALL_RELEASE_TYPES,
                false,
                user_id,
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_watch_round_trips_through_the_store() {
        let temp = TempDb::new("roundtrip").await;
        let added = add(&temp.store, "abc", 0).await;
        assert!(added.id > 0);
        assert!(added.enabled);
        assert_eq!(added.release_types, ALL_RELEASE_TYPES);
        assert_eq!(added.last_checked, None);
        assert_eq!(added.musicbrainz_kinds, None);

        let fetched = temp.store.get_playlist(added.id).await.unwrap().unwrap();
        assert_eq!(fetched, added);
        let by_key = temp
            .store
            .get_by_spotify_id("abc", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_key.id, added.id);
    }

    #[tokio::test]
    async fn the_same_playlist_can_be_watched_by_two_accounts() {
        let temp = TempDb::new("owners").await;
        let one = add(&temp.store, "abc", 1).await;
        let two = add(&temp.store, "abc", 2).await;
        assert_ne!(one.id, two.id);
        assert_eq!(temp.store.list_playlists(None).await.unwrap().len(), 2);
        assert_eq!(temp.store.list_playlists(Some(1)).await.unwrap().len(), 1);
        assert_eq!(
            temp.store
                .get_by_spotify_id("abc", Some(2))
                .await
                .unwrap()
                .unwrap()
                .id,
            two.id
        );
    }

    #[tokio::test]
    async fn legacy_watches_are_reassigned_to_the_first_owner() {
        let temp = TempDb::new("legacy").await;
        add(&temp.store, "one", 0).await;
        add(&temp.store, "two", 0).await;
        assert_eq!(temp.store.reassign_legacy(5).await.unwrap(), 2);
        assert_eq!(temp.store.reassign_legacy(5).await.unwrap(), 0);
        assert_eq!(temp.store.list_playlists(Some(5)).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn an_update_changes_only_what_it_names() {
        let temp = TempDb::new("update").await;
        let watch = add(&temp.store, "abc", 0).await;
        let updated = temp
            .store
            .update_playlist(
                watch.id,
                &WatchUpdate {
                    interval_minutes: Some(1440),
                    enabled: Some(false),
                    last_checked: Some(Some("2026-01-01T00:00:00+00:00".into())),
                    new_only: Some(true),
                    ..WatchUpdate::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.interval_minutes, 1440);
        assert!(!updated.enabled);
        assert_eq!(
            updated.last_checked.as_deref(),
            Some("2026-01-01T00:00:00+00:00")
        );
        assert!(updated.new_only);
        // Untouched columns keep their old value, `baseline_pending` included.
        assert!(!updated.baseline_pending);
        assert_eq!(updated.name, watch.name);
        assert_eq!(updated.release_types, watch.release_types);

        // An empty update is a plain read.
        let same = temp
            .store
            .update_playlist(watch.id, &WatchUpdate::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(same, updated);
    }

    #[tokio::test]
    async fn deleting_a_watch_forgets_what_it_downloaded() {
        let temp = TempDb::new("delete").await;
        let watch = add(&temp.store, "abc", 0).await;
        temp.store
            .mark_downloaded(watch.id, "track-1", Some("A.mp3"), None, "", false)
            .await
            .unwrap();
        let names = temp.store.get_track_filenames(watch.id).await.unwrap();
        assert_eq!(names.get("track-1"), Some(&Some("A.mp3".to_string())));

        assert!(temp.store.delete_playlist(watch.id).await.unwrap());
        assert!(temp.store.get_playlist(watch.id).await.unwrap().is_none());
        assert!(!temp.store.delete_playlist(watch.id).await.unwrap());
    }

    #[tokio::test]
    async fn retargeting_a_watch_drops_its_history() {
        let temp = TempDb::new("retarget").await;
        let watch = add(&temp.store, "old", 0).await;
        temp.store
            .mark_downloaded(watch.id, "t", None, None, "", false)
            .await
            .unwrap();
        temp.store
            .mark_album_seen(watch.id, "album-1", Some("Debut"))
            .await
            .unwrap();

        let retargeted = temp
            .store
            .retarget_playlist(watch.id, "new", "Other", "https://youtu.be/x")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retargeted.spotify_id, "new");
        assert_eq!(retargeted.name, "Other");
        assert_eq!(retargeted.last_checked, None);
        assert!(
            temp.store
                .get_track_filenames(watch.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            temp.store
                .get_seen_album_ids(watch.id)
                .await
                .unwrap()
                .is_empty()
        );

        assert!(
            temp.store
                .retarget_playlist(9999, "x", "x", "x")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_seen_album_can_be_recorded_twice() {
        let temp = TempDb::new("seen").await;
        let watch = add(&temp.store, "abc", 0).await;
        temp.store
            .mark_album_seen(watch.id, "album-1", Some("Debut"))
            .await
            .unwrap();
        temp.store
            .mark_album_seen(watch.id, "album-1", Some("Debut (Deluxe)"))
            .await
            .unwrap();
        let seen = temp.store.get_seen_album_ids(watch.id).await.unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen.contains("album-1"));
    }

    #[tokio::test]
    async fn skipping_releases_can_be_undone() {
        let temp = TempDb::new("skipped").await;
        let watch = add_named(&temp.store, "artist-1", "Boards", 0).await;

        // Turning "new releases only" on arms the baseline; turning it on
        // again changes nothing.
        let on = temp
            .store
            .set_new_only(watch.id, true)
            .await
            .unwrap()
            .unwrap();
        assert!(on.new_only);
        assert!(on.baseline_pending);
        let again = temp
            .store
            .set_new_only(watch.id, true)
            .await
            .unwrap()
            .unwrap();
        assert!(again.new_only);

        // The current discography is recorded as already there, no download.
        assert_eq!(
            temp.store
                .mark_albums_skipped(watch.id, &[("album-1", Some("Debut")), ("album-2", None)],)
                .await
                .unwrap(),
            2
        );
        // A release already recorded keeps its row as is.
        assert_eq!(
            temp.store
                .mark_albums_skipped(watch.id, &[("album-1", None)])
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            temp.store.get_seen_album_ids(watch.id).await.unwrap().len(),
            2
        );

        // Turning it off forgets what it skipped, so the next check
        // downloads the back catalogue after all.
        let off = temp
            .store
            .set_new_only(watch.id, false)
            .await
            .unwrap()
            .unwrap();
        assert!(!off.new_only);
        assert!(!off.baseline_pending);
        assert!(
            temp.store
                .get_seen_album_ids(watch.id)
                .await
                .unwrap()
                .is_empty()
        );
        // Already off: nothing to forget, so the watch comes back unchanged.
        assert!(
            !temp
                .store
                .set_new_only(watch.id, false)
                .await
                .unwrap()
                .unwrap()
                .new_only
        );
    }

    #[tokio::test]
    async fn renaming_a_track_points_every_watch_at_the_new_file() {
        let temp = TempDb::new("rename").await;
        let one = add_named(&temp.store, "abc", "One", 0).await;
        let two = add_named(&temp.store, "def", "Two", 0).await;
        for watch in [one.id, two.id] {
            temp.store
                .mark_downloaded(watch, "t", Some("A.mp3"), None, "", false)
                .await
                .unwrap();
        }

        let names = temp
            .store
            .update_filename_for_spotify("t", "B.mp3")
            .await
            .unwrap();
        assert_eq!(names.len(), 2);
        assert!(names.contains("One"));
        assert!(names.contains("Two"));
        for watch in [one.id, two.id] {
            let files = temp.store.get_track_filenames(watch).await.unwrap();
            assert_eq!(files.get("t"), Some(&Some("B.mp3".to_string())));
        }

        // An empty id or name changes nothing.
        assert!(
            temp.store
                .update_filename_for_spotify("", "B.mp3")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            temp.store
                .update_filename_for_spotify("t", "  ")
                .await
                .unwrap()
                .is_empty()
        );

        // `playlists_for_track` names the same two watches.
        let named = temp.store.playlists_for_track("t").await.unwrap();
        assert_eq!(named.len(), 2);
        assert!(
            temp.store
                .playlists_for_track("  ")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_reconcile_page_carries_the_id_a_missing_file_needs() {
        let temp = TempDb::new("reconcile").await;
        let watch = add(&temp.store, "abc", 0).await;
        temp.store
            .mark_downloaded(watch.id, "t1", Some("A.mp3"), None, "", false)
            .await
            .unwrap();
        temp.store
            .mark_downloaded(watch.id, "t2", Some("B.mp3"), None, "", false)
            .await
            .unwrap();
        // A row with no file is never handed to the sweep.
        temp.store
            .mark_downloaded(watch.id, "t3", None, None, "", false)
            .await
            .unwrap();

        let through = temp.store.last_downloaded_track_id().await.unwrap();
        let page = temp.store.reconcile_page(0, through).await.unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].track_id, "t1");
        assert_eq!(page[0].filename, "A.mp3");

        // The sweep finds B.mp3 gone and forgets that very row.
        let missing = vec![page[1].as_missing()];
        assert_eq!(temp.store.forget_missing_files(&missing).await.unwrap(), 1);
        let files = temp.store.get_track_filenames(watch.id).await.unwrap();
        assert!(files.contains_key("t1"));
        assert!(!files.contains_key("t2"));
    }

    #[tokio::test]
    async fn a_missing_file_is_only_forgotten_while_it_still_matches() {
        let temp = TempDb::new("guard").await;
        let watch = add(&temp.store, "abc", 0).await;
        temp.store
            .mark_downloaded(watch.id, "t", Some("A.mp3"), None, "", false)
            .await
            .unwrap();
        let through = temp.store.last_downloaded_track_id().await.unwrap();
        let stale = temp.store.reconcile_page(0, through).await.unwrap()[0].as_missing();

        // The track was re-downloaded elsewhere before the sweep ran: same
        // row, a new filename, so the stale claim is refused.
        temp.store
            .update_filename_for_spotify("t", "B.mp3")
            .await
            .unwrap();
        assert_eq!(temp.store.forget_missing_files(&[stale]).await.unwrap(), 0);
        assert!(
            temp.store
                .get_track_filenames(watch.id)
                .await
                .unwrap()
                .contains_key("t")
        );
    }

    #[tokio::test]
    async fn removing_a_downloaded_track_makes_it_eligible_again() {
        let temp = TempDb::new("remove").await;
        let watch = add(&temp.store, "abc", 0).await;
        temp.store
            .mark_downloaded(watch.id, "t1", Some("A.mp3"), None, "", false)
            .await
            .unwrap();
        temp.store
            .mark_downloaded(watch.id, "t2", Some("B.mp3"), None, "", false)
            .await
            .unwrap();
        assert_eq!(temp.store.remove_downloaded_tracks(&[]).await.unwrap(), 0);
        let pairs = vec![(watch.id, "t1".to_string())];
        assert_eq!(
            temp.store.remove_downloaded_tracks(&pairs).await.unwrap(),
            1
        );
        let files = temp.store.get_track_filenames(watch.id).await.unwrap();
        assert!(!files.contains_key("t1"));
        assert!(files.contains_key("t2"));
    }

    #[tokio::test]
    async fn the_full_list_reports_every_row_with_a_file() {
        let temp = TempDb::new("list").await;
        let watch = add(&temp.store, "abc", 0).await;
        temp.store
            .mark_downloaded(watch.id, "t1", Some("A.mp3"), None, "", false)
            .await
            .unwrap();
        temp.store
            .mark_downloaded(watch.id, "t2", None, None, "", false)
            .await
            .unwrap();
        let all = temp.store.list_all_downloaded_tracks().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].track_id, "t1");
    }
}
