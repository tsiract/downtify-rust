//! Per-release progress of an artist watch (`CAP-08`, `RG-RECIPE-08`).
//!
//! An artist watch downloads releases, not playlists, and the same recording
//! can sit on several of them (a single, then the album). `downloaded_tracks`
//! keys on a track id and cannot tell those apart, so which file holds *which*
//! position of *which* release is kept here, in `artist_release_tracks`, beside
//! the `seen_albums` rows that say which releases the watch has dealt with.
//!
//! [`ArtistReleaseStore::next_release`] hands out one historical release per
//! pass: the least recently attempted one, `NULL` attempts (rows from before
//! attempts were kept) first. [`ArtistReleaseStore::attempt`] moves a release
//! to the back of that queue before a provider is contacted, so one release no
//! source can satisfy never starves the others.
//!
//! This ports `downtify/monitor/artist_release_store.py`.

use std::collections::{HashMap, HashSet};

use downtify_db::{Backend, Conn, Db, Result as DbResult, StoreGroup, Value};

/// The schema a fresh monitor database gets ([`ArtistReleaseStore::ensure_schema`]).
pub const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS artist_release_tracks (
    playlist_id INTEGER NOT NULL,
    album_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    PRIMARY KEY (playlist_id, album_id, position),
    FOREIGN KEY (playlist_id) REFERENCES monitored_playlists(id)
        ON DELETE CASCADE
);
";

/// `artist_release_tracks`, beside the watches.
#[derive(Clone)]
pub struct ArtistReleaseStore {
    db: Db,
}

impl ArtistReleaseStore {
    /// A store over *db*.
    pub fn new(db: Db) -> Self {
        ArtistReleaseStore { db }
    }

    /// The `monitor` group connection.
    pub async fn conn(&self) -> DbResult<Conn> {
        self.db.conn(StoreGroup::Monitor).await
    }

    /// Create the table when it is missing.
    ///
    /// On the server backend the migrations own the schema, so only the SQLite
    /// DDL runs here.
    pub async fn ensure_schema(&self) -> DbResult<()> {
        if self.db.backend() == Backend::Sqlite {
            self.conn().await?.execute_script(SQLITE_SCHEMA).await?;
        }
        Ok(())
    }

    /// `{(position, track id): filename}` recorded for one release.
    pub async fn tracks(
        &self,
        playlist_id: i64,
        album_id: &str,
    ) -> DbResult<HashMap<(i64, String), String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT position, track_id, filename FROM artist_release_tracks \
                 WHERE playlist_id = ? AND album_id = ?",
                &[Value::int(playlist_id), Value::text(album_id)],
            )
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            out.insert(
                (row.i64("position")?, row.text("track_id")?),
                row.text("filename")?,
            );
        }
        Ok(out)
    }

    /// Files recorded by an artist watch: its downloaded tracks and every
    /// release inventory, with `\` normalised to `/`.
    pub async fn artist_watch_filenames(&self) -> DbResult<HashSet<String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT d.filename AS filename FROM downloaded_tracks d
                 JOIN monitored_playlists p ON p.id = d.playlist_id
                 WHERE p.kind = 'artist' AND d.filename IS NOT NULL
                 UNION SELECT filename FROM artist_release_tracks",
                &[],
            )
            .await?;
        let mut out = HashSet::new();
        for row in &rows {
            out.insert(row.text("filename")?.replace('\\', "/"));
        }
        Ok(out)
    }

    /// `{album id: {position: filename}}` the watch recorded.
    pub async fn files(&self, playlist_id: i64) -> DbResult<HashMap<String, HashMap<i64, String>>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT album_id, position, filename FROM artist_release_tracks \
                 WHERE playlist_id = ?",
                &[Value::int(playlist_id)],
            )
            .await?;
        let mut found: HashMap<String, HashMap<i64, String>> = HashMap::new();
        for row in &rows {
            found
                .entry(row.text("album_id")?)
                .or_default()
                .insert(row.i64("position")?, row.text("filename")?);
        }
        Ok(found)
    }

    /// `{album id: tracks recorded}` for an artist watch.
    pub async fn counts(&self, playlist_id: i64) -> DbResult<HashMap<String, i64>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT album_id, COUNT(*) AS n FROM artist_release_tracks \
                 WHERE playlist_id = ? GROUP BY album_id",
                &[Value::int(playlist_id)],
            )
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            out.insert(row.text("album_id")?, row.i64("n")?);
        }
        Ok(out)
    }

    /// Record that *position* of *album_id* is the file *filename*.
    pub async fn record(
        &self,
        playlist_id: i64,
        album_id: &str,
        position: i64,
        track_id: &str,
        filename: &str,
    ) -> DbResult<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO artist_release_tracks
                   (playlist_id, album_id, position, track_id, filename)
                 VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT(playlist_id, album_id, position) DO UPDATE SET
                   track_id = excluded.track_id,
                   filename = excluded.filename",
                &[
                    Value::int(playlist_id),
                    Value::text(album_id),
                    Value::int(position),
                    Value::text(track_id),
                    Value::text(filename),
                ],
            )
            .await?;
        Ok(())
    }

    /// One historical release for the watch to work on, or `None` when it has
    /// none left. Skipped baselines stay skipped; `NULL` attempts come first,
    /// then the least recently attempted.
    pub async fn next_release(&self, playlist_id: i64) -> DbResult<Option<String>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT album_id FROM seen_albums
                 WHERE playlist_id = ? AND skipped = 0
                 ORDER BY last_attempt NULLS FIRST, id LIMIT 1",
                &[Value::int(playlist_id)],
            )
            .await?;
        match row {
            Some(row) => Ok(Some(row.text("album_id")?)),
            None => Ok(None),
        }
    }

    /// Mark *album_id* as attempted now, moving it to the back of the queue.
    pub async fn attempt(&self, playlist_id: i64, album_id: &str) -> DbResult<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE seen_albums SET last_attempt = ? \
                 WHERE playlist_id = ? AND album_id = ?",
                &[
                    Value::text(downtify_db::time::now_iso()),
                    Value::int(playlist_id),
                    Value::text(album_id),
                ],
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MonitorStore;
    use crate::watch::{ALL_RELEASE_TYPES, KIND_ARTIST, KIND_PLAYLIST};
    use downtify_db::DatabaseSettings;

    struct TempDb {
        dir: std::path::PathBuf,
        watches: MonitorStore,
        releases: ArtistReleaseStore,
    }

    impl TempDb {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-artist-releases-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
            let watches = MonitorStore::new(db.clone());
            watches.ensure_schema().await.unwrap();
            let releases = ArtistReleaseStore::new(db);
            releases.ensure_schema().await.unwrap();
            TempDb {
                dir,
                watches,
                releases,
            }
        }

        async fn watch(&self, key: &str, kind: &str) -> i64 {
            self.watches
                .add_playlist(
                    key,
                    "Boards",
                    "https://music.youtube.com/channel/UCabc",
                    60,
                    kind,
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

    #[tokio::test]
    async fn a_release_position_round_trips() {
        let temp = TempDb::new("roundtrip").await;
        let watch = temp.watch("artist-1", KIND_ARTIST).await;
        temp.releases
            .record(watch, "album-1", 1, "track-1", "01 One.mp3")
            .await
            .unwrap();
        temp.releases
            .record(watch, "album-1", 2, "track-2", "02 Two.mp3")
            .await
            .unwrap();
        // Recording a position again overwrites it.
        temp.releases
            .record(watch, "album-1", 2, "track-2b", "02 Two (fixed).mp3")
            .await
            .unwrap();

        let tracks = temp.releases.tracks(watch, "album-1").await.unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(
            tracks.get(&(2, "track-2b".to_string())),
            Some(&"02 Two (fixed).mp3".to_string())
        );

        let files = temp.releases.files(watch).await.unwrap();
        assert_eq!(files["album-1"][&1], "01 One.mp3");
        assert_eq!(files["album-1"][&2], "02 Two (fixed).mp3");

        let counts = temp.releases.counts(watch).await.unwrap();
        assert_eq!(counts.get("album-1"), Some(&2));
    }

    #[tokio::test]
    async fn the_artist_filenames_cover_downloads_and_inventory() {
        let temp = TempDb::new("filenames").await;
        let artist = temp.watch("artist-1", KIND_ARTIST).await;
        let playlist = temp.watch("playlist-1", KIND_PLAYLIST).await;
        // A downloaded track of the *playlist* watch is not the artist's.
        temp.watches
            .mark_downloaded(playlist, "p", Some("Playlist.mp3"), None, "", false)
            .await
            .unwrap();
        temp.watches
            .mark_downloaded(artist, "a", Some("Downloads\\Song.mp3"), None, "", false)
            .await
            .unwrap();
        temp.releases
            .record(artist, "album-1", 1, "t", "Inventory/Song.mp3")
            .await
            .unwrap();

        let names = temp.releases.artist_watch_filenames().await.unwrap();
        assert_eq!(names.len(), 2);
        assert!(names.contains("Downloads/Song.mp3"));
        assert!(names.contains("Inventory/Song.mp3"));
        assert!(!names.contains("Playlist.mp3"));
    }

    #[tokio::test]
    async fn releases_are_attempted_one_at_a_time_and_rotate() {
        let temp = TempDb::new("rotate").await;
        let watch = temp.watch("artist-1", KIND_ARTIST).await;
        // Oldest first: their attempts are NULL (recorded, never attempted).
        temp.watches
            .mark_album_seen(watch, "album-1", Some("First"))
            .await
            .unwrap();
        temp.watches
            .mark_album_seen(watch, "album-2", Some("Second"))
            .await
            .unwrap();

        assert_eq!(
            temp.releases.next_release(watch).await.unwrap().as_deref(),
            Some("album-1")
        );
        temp.releases.attempt(watch, "album-1").await.unwrap();
        assert_eq!(
            temp.releases.next_release(watch).await.unwrap().as_deref(),
            Some("album-2")
        );
        temp.releases.attempt(watch, "album-2").await.unwrap();
        // Both attempted now: the least recently attempted one is next.
        assert_eq!(
            temp.releases.next_release(watch).await.unwrap().as_deref(),
            Some("album-1")
        );
    }

    #[tokio::test]
    async fn a_skipped_baseline_is_not_handed_out() {
        let temp = TempDb::new("skipped").await;
        let watch = temp.watch("artist-1", KIND_ARTIST).await;
        // Only a skipped release: nothing to hand out.
        temp.watches
            .mark_albums_skipped(watch, &[("album-1", Some("Skipped"))])
            .await
            .unwrap();
        assert_eq!(temp.releases.next_release(watch).await.unwrap(), None);

        // A wanted release joins it, and that is the one handed out.
        temp.watches
            .mark_album_seen(watch, "album-2", Some("Wanted"))
            .await
            .unwrap();
        assert_eq!(
            temp.releases.next_release(watch).await.unwrap().as_deref(),
            Some("album-2")
        );
    }
}
