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

use crate::watch::{ALL_RELEASE_TYPES, KIND_PLAYLIST, MonitoredPlaylist};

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

/// The monitor store, over the [`StoreGroup::Monitor`] database.
#[derive(Clone)]
pub struct MonitorStore {
    db: Db,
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
        MonitorStore { db }
    }

    /// The `monitor` group connection.
    pub async fn conn(&self) -> DbResult<Conn> {
        self.db.conn(StoreGroup::Monitor).await
    }

    /// Create the tables when they are missing.
    ///
    /// On the server backend the schema comes from the migrations, so this is a
    /// no-op there (the SQLite DDL is SQLite-flavoured).
    pub async fn ensure_schema(&self) -> DbResult<()> {
        if self.db.backend() != Backend::Sqlite {
            return Ok(());
        }
        self.conn().await?.execute_script(SQLITE_SCHEMA).await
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
    pub async fn mark_downloaded(
        &self,
        playlist_id: i64,
        track_spotify_id: &str,
        filename: Option<&str>,
    ) -> DbResult<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO downloaded_tracks
                   (playlist_id, track_spotify_id, filename, downloaded_at)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT(playlist_id, track_spotify_id) DO UPDATE SET
                   filename = excluded.filename",
                &[
                    Value::int(playlist_id),
                    Value::text(track_spotify_id),
                    Value::opt_text(filename.map(str::to_string)),
                    Value::text(downtify_db::time::now_iso()),
                ],
            )
            .await?;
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
            .mark_downloaded(watch.id, "track-1", Some("A.mp3"))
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
            .mark_downloaded(watch.id, "t", None)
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
}
