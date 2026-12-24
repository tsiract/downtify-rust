//! The music-video store (DATA-01-3): which video belongs to which song, and
//! the videos looked up but not saved yet.
//!
//! Both tables live in `downtify_library.db` (group [`StoreGroup::Library`]):
//!
//! * `music_videos` — one row per library song that has a music video saved
//!   (`file` is the song's stored path, `video` its video's, `crop` the picture
//!   box burnt into the video when it was measured);
//! * `music_video_finds` — the video a library upgrade looked up for a song
//!   without one, waiting for an admin to pick it.
//!
//! This reproduces `downtify/downloads/music_video.py: MusicVideos`.

use std::collections::HashSet;

use crate::backend::Backend;
use crate::conn::{AnyRow, Value};
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// SQLite schema for the music-video tables (library group).
pub const SQLITE_MUSIC_VIDEO_DDL: &str = "
CREATE TABLE IF NOT EXISTS music_videos (
    file TEXT PRIMARY KEY,
    video TEXT NOT NULL,
    video_id TEXT NOT NULL DEFAULT '',
    added_at TEXT NOT NULL,
    crop TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS music_video_finds (
    file TEXT PRIMARY KEY,
    video_id TEXT NOT NULL,
    video_title TEXT NOT NULL DEFAULT '',
    video_artist TEXT NOT NULL DEFAULT '',
    seconds INTEGER NOT NULL DEFAULT 0,
    official INTEGER NOT NULL DEFAULT 0,
    song_title TEXT NOT NULL DEFAULT '',
    song_artist TEXT NOT NULL DEFAULT '',
    found_at TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'video'
);
";

/// A saved music video (`music_videos`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusicVideo {
    /// The song's stored path.
    pub file: String,
    /// The video's stored path.
    pub video: String,
    /// The YouTube id, when it was recorded (else empty).
    pub video_id: String,
    /// When it was saved (UTC ISO-8601).
    pub added_at: String,
    /// The measured picture box (`''`, `'full'`, or `w:h:x:y:W:H`).
    pub crop: String,
}

/// A video looked up for a song, not saved yet (`music_video_finds`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoFind {
    /// The song's stored path.
    pub file: String,
    /// The candidate video's YouTube id.
    pub video_id: String,
    /// The candidate video's title as YouTube Music lists it.
    pub video_title: String,
    /// Its uploader, joined.
    pub video_artist: String,
    /// Its length in seconds (0 when unknown).
    pub seconds: i64,
    /// Whether YouTube Music types it as the official music video.
    pub official: bool,
    /// The song's title.
    pub song_title: String,
    /// The song's artist.
    pub song_artist: String,
    /// When it was found (UTC ISO-8601).
    pub found_at: String,
    /// `video` or `lyric`.
    pub kind: String,
}

/// A song that has one YouTube video saved (`saved_as`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedVideo {
    /// The song's stored path.
    pub file: String,
    /// The video's stored path.
    pub video: String,
    /// The measured picture box.
    pub crop: String,
}

/// The music-video store.
#[derive(Clone)]
pub struct MusicVideos {
    db: Db,
}

impl MusicVideos {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        MusicVideos { db }
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_MUSIC_VIDEO_DDL).await?;
        }
        Ok(())
    }

    /// A song path as it is stored: trimmed, with `\` normalised to `/`.
    fn key(file: &str) -> String {
        file.trim().replace('\\', "/")
    }

    /// Remember the video looked up for the song `file` (`remember_find`), in
    /// place of an earlier answer. Nothing is downloaded.
    pub async fn remember_find(&self, file: &str, find: &VideoFind) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "INSERT INTO music_video_finds \
             (file, video_id, video_title, video_artist, seconds, official, \
              song_title, song_artist, found_at, kind) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (file) DO UPDATE SET \
             video_id = excluded.video_id, \
             video_title = excluded.video_title, \
             video_artist = excluded.video_artist, \
             seconds = excluded.seconds, \
             official = excluded.official, \
             song_title = excluded.song_title, \
             song_artist = excluded.song_artist, \
             found_at = excluded.found_at, \
             kind = excluded.kind",
            &[
                Value::text(Self::key(file)),
                Value::text(&find.video_id),
                Value::text(&find.video_title),
                Value::text(&find.video_artist),
                Value::int(find.seconds),
                Value::int(i64::from(find.official)),
                Value::text(&find.song_title),
                Value::text(&find.song_artist),
                Value::text(time::now_iso()),
                Value::text(&find.kind),
            ],
        )
        .await?;
        Ok(())
    }

    /// The video found for the song `file` and not saved yet.
    pub async fn find(&self, file: &str) -> Result<Option<VideoFind>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                "SELECT file, video_id, video_title, video_artist, seconds, \
                 official, song_title, song_artist, found_at, kind \
                 FROM music_video_finds WHERE file = ?",
                &[Value::text(Self::key(file))],
            )
            .await?;
        Ok(row.as_ref().map(decode_find))
    }

    /// Every found video waiting to be picked, by song path.
    pub async fn finds(&self) -> Result<Vec<VideoFind>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT file, video_id, video_title, video_artist, seconds, \
                 official, song_title, song_artist, found_at, kind \
                 FROM music_video_finds ORDER BY file",
                &[],
            )
            .await?;
        Ok(rows.iter().map(decode_find).collect())
    }

    /// How many found videos are waiting.
    pub async fn count_finds(&self) -> Result<i64> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional("SELECT COUNT(*) AS n FROM music_video_finds", &[])
            .await?;
        Ok(row.map(|r| r.i64("n")).transpose()?.unwrap_or(0))
    }

    /// Drop the found videos of `files` (all of them when `None`); how many were
    /// dropped.
    pub async fn forget_finds(&self, files: Option<&[String]>) -> Result<i64> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let Some(files) = files else {
            let dropped = conn.execute("DELETE FROM music_video_finds", &[]).await?;
            return Ok(dropped as i64);
        };
        let mut dropped = 0u64;
        for file in files {
            dropped += conn
                .execute(
                    "DELETE FROM music_video_finds WHERE file = ?",
                    &[Value::text(Self::key(file))],
                )
                .await?;
        }
        Ok(dropped as i64)
    }

    /// Drop the found videos of songs that are not in `keep` any more; how many
    /// were dropped.
    pub async fn prune_finds(&self, keep: &HashSet<String>) -> Result<i64> {
        let gone: Vec<String> = self
            .finds()
            .await?
            .into_iter()
            .filter(|row| !keep.contains(&row.file))
            .map(|row| row.file)
            .collect();
        if gone.is_empty() {
            return Ok(0);
        }
        self.forget_finds(Some(&gone)).await
    }

    /// The stored path of `file`'s video, if one was saved.
    pub async fn get(&self, file: &str) -> Result<Option<String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                "SELECT video FROM music_videos WHERE file = ?",
                &[Value::text(Self::key(file))],
            )
            .await?;
        row.map(|r| r.text("video")).transpose()
    }

    /// The YouTube id of `file`'s video (`''` when not recorded), `None` when it
    /// has no video at all.
    pub async fn video_id(&self, file: &str) -> Result<Option<String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                "SELECT video_id FROM music_videos WHERE file = ?",
                &[Value::text(Self::key(file))],
            )
            .await?;
        match row {
            Some(row) => Ok(Some(row.text("video_id").unwrap_or_default())),
            None => Ok(None),
        }
    }

    /// Save `video` as the music video of the song `file`, dropping any find.
    pub async fn set(&self, file: &str, video: &str, video_id: &str) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "INSERT INTO music_videos (file, video, video_id, added_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT (file) DO UPDATE SET video = excluded.video, \
             video_id = excluded.video_id, added_at = excluded.added_at",
            &[
                Value::text(Self::key(file)),
                Value::text(Self::key(video)),
                Value::text(video_id),
                Value::text(time::now_iso()),
            ],
        )
        .await?;
        // The song has its video: nothing is left to pick for it.
        conn.execute(
            "DELETE FROM music_video_finds WHERE file = ?",
            &[Value::text(Self::key(file))],
        )
        .await?;
        Ok(())
    }

    /// The measured picture box of `file`'s video (`''` not measured yet).
    pub async fn crop(&self, file: &str) -> Result<String> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                "SELECT crop FROM music_videos WHERE file = ?",
                &[Value::text(Self::key(file))],
            )
            .await?;
        Ok(row
            .map(|r| r.text("crop").unwrap_or_default())
            .unwrap_or_default())
    }

    /// Record the measured picture box of `file`'s video.
    pub async fn set_crop(&self, file: &str, crop: &str) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "UPDATE music_videos SET crop = ? WHERE file = ?",
            &[Value::text(crop), Value::text(Self::key(file))],
        )
        .await?;
        Ok(())
    }

    /// Drop `file`'s row(s); the video's stored path it named, if any.
    pub async fn forget(&self, file: &str) -> Result<Option<String>> {
        let video = self.get(file).await?;
        let conn = self.db.conn(StoreGroup::Library).await?;
        if video.is_some() {
            conn.execute(
                "DELETE FROM music_videos WHERE file = ?",
                &[Value::text(Self::key(file))],
            )
            .await?;
        }
        conn.execute(
            "DELETE FROM music_video_finds WHERE file = ?",
            &[Value::text(Self::key(file))],
        )
        .await?;
        Ok(video)
    }

    /// Every saved video, the most recently added first.
    pub async fn all(&self) -> Result<Vec<MusicVideo>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT file, video, video_id, added_at, crop FROM music_videos \
                 ORDER BY added_at DESC",
                &[],
            )
            .await?;
        let mut videos = Vec::with_capacity(rows.len());
        for row in &rows {
            let Ok(file) = row.text("file") else {
                continue;
            };
            let Ok(video) = row.text("video") else {
                continue;
            };
            videos.push(MusicVideo {
                file,
                video,
                video_id: row.text("video_id").unwrap_or_default(),
                added_at: row.text("added_at").unwrap_or_default(),
                crop: row.text("crop").unwrap_or_default(),
            });
        }
        Ok(videos)
    }

    /// How many songs have a saved video.
    pub async fn count(&self) -> Result<i64> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional("SELECT COUNT(*) AS n FROM music_videos", &[])
            .await?;
        Ok(row.map(|r| r.i64("n")).transpose()?.unwrap_or(0))
    }

    /// The songs that have the YouTube video `video_id` saved, the most
    /// recently added first.
    pub async fn saved_as(&self, video_id: &str) -> Result<Vec<SavedVideo>> {
        if video_id.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT file, video, crop FROM music_videos \
                 WHERE video_id = ? ORDER BY added_at DESC",
                &[Value::text(video_id)],
            )
            .await?;
        let mut found = Vec::with_capacity(rows.len());
        for row in &rows {
            let Ok(file) = row.text("file") else {
                continue;
            };
            let Ok(video) = row.text("video") else {
                continue;
            };
            found.push(SavedVideo {
                file,
                video,
                crop: row.text("crop").unwrap_or_default(),
            });
        }
        Ok(found)
    }
}

/// Decode one `music_video_finds` row.
fn decode_find(row: &AnyRow) -> VideoFind {
    VideoFind {
        file: row.text("file").unwrap_or_default(),
        video_id: row.text("video_id").unwrap_or_default(),
        video_title: row.text("video_title").unwrap_or_default(),
        video_artist: row.text("video_artist").unwrap_or_default(),
        seconds: row.i64("seconds").unwrap_or(0),
        official: row.i64("official").unwrap_or(0) != 0,
        song_title: row.text("song_title").unwrap_or_default(),
        song_artist: row.text("song_artist").unwrap_or_default(),
        found_at: row.text("found_at").unwrap_or_default(),
        kind: row.text("kind").unwrap_or_else(|_| "video".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    fn db() -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-videos-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        (db, dir)
    }

    async fn store() -> (MusicVideos, std::path::PathBuf) {
        let (db, dir) = db();
        let store = MusicVideos::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn a_saved_video_round_trips_and_answers_by_song() {
        let (store, dir) = store().await;
        assert_eq!(store.get("Album/Song.mp3").await.unwrap(), None);
        assert_eq!(store.video_id("Album/Song.mp3").await.unwrap(), None);

        store
            .set("Album/Song.mp3", "Album/Song-video.mp4", "abcdefghijk")
            .await
            .unwrap();
        assert_eq!(
            store.get("Album/Song.mp3").await.unwrap().as_deref(),
            Some("Album/Song-video.mp4")
        );
        assert_eq!(
            store.video_id("Album/Song.mp3").await.unwrap().as_deref(),
            Some("abcdefghijk")
        );
        // The backslash form normalises to the same key.
        assert_eq!(
            store.get("Album\\Song.mp3").await.unwrap().as_deref(),
            Some("Album/Song-video.mp4")
        );
        assert_eq!(store.count().await.unwrap(), 1);

        // A row without a recorded id answers `''`, not `None`.
        store.set("Other.mp3", "Other-video.mp4", "").await.unwrap();
        assert_eq!(
            store.video_id("Other.mp3").await.unwrap().as_deref(),
            Some("")
        );

        let all = store.all().await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].crop, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_measured_crop_is_kept() {
        let (store, dir) = store().await;
        store.set("a.mp3", "a.mp4", "v1").await.unwrap();
        assert_eq!(store.crop("a.mp3").await.unwrap(), "");
        store
            .set_crop("a.mp3", "640:480:0:120:1280:720")
            .await
            .unwrap();
        assert_eq!(store.crop("a.mp3").await.unwrap(), "640:480:0:120:1280:720");
        assert_eq!(store.crop("missing.mp3").await.unwrap(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_saved_video_can_be_found_by_its_youtube_id() {
        let (store, dir) = store().await;
        store.set("a.mp3", "a.mp4", "shared00001").await.unwrap();
        store.set("b.mp3", "b.mp4", "other000001").await.unwrap();
        store.set("c.mp3", "c.mp4", "shared00001").await.unwrap();

        let saved = store.saved_as("shared00001").await.unwrap();
        let files: Vec<&str> = saved.iter().map(|row| row.file.as_str()).collect();
        assert!(files.contains(&"a.mp3"));
        assert!(files.contains(&"c.mp3"));
        assert_eq!(saved.len(), 2);
        // An empty id never matches anything.
        assert!(store.saved_as("").await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn forgetting_a_song_drops_its_video_and_returns_its_path() {
        let (store, dir) = store().await;
        store.set("a.mp3", "a.mp4", "v1").await.unwrap();
        let named = store.forget("a.mp3").await.unwrap();
        assert_eq!(named.as_deref(), Some("a.mp4"));
        assert_eq!(store.get("a.mp3").await.unwrap(), None);
        // Forgetting a song with no video says so.
        assert_eq!(store.forget("a.mp3").await.unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_find_round_trips_and_is_replaced_in_place() {
        let (store, dir) = store().await;
        let find = VideoFind {
            video_id: "abcdefghijk".into(),
            video_title: "Artist - Song (Official Video)".into(),
            video_artist: "Artist".into(),
            seconds: 210,
            official: true,
            song_title: "Song".into(),
            song_artist: "Artist".into(),
            kind: "video".into(),
            ..VideoFind::default()
        };
        store.remember_find("a.mp3", &find).await.unwrap();
        let stored = store.find("a.mp3").await.unwrap().unwrap();
        assert_eq!(stored.video_id, "abcdefghijk");
        assert_eq!(stored.seconds, 210);
        assert!(stored.official);
        assert!(!stored.found_at.is_empty());

        // A second look-up replaces the first, in place.
        let again = VideoFind {
            video_id: "zzzzzzzzzzz".into(),
            kind: "lyric".into(),
            ..VideoFind::default()
        };
        store.remember_find("a.mp3", &again).await.unwrap();
        assert_eq!(
            store.find("a.mp3").await.unwrap().unwrap().video_id,
            "zzzzzzzzzzz"
        );
        assert_eq!(store.count_finds().await.unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn saving_a_video_drops_the_find_for_that_song() {
        let (store, dir) = store().await;
        store
            .remember_find("a.mp3", &VideoFind::default())
            .await
            .unwrap();
        assert_eq!(store.count_finds().await.unwrap(), 1);
        store.set("a.mp3", "a.mp4", "v1").await.unwrap();
        assert_eq!(store.find("a.mp3").await.unwrap(), None);
        assert_eq!(store.count_finds().await.unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finds_are_pruned_to_the_songs_that_remain() {
        let (store, dir) = store().await;
        store
            .remember_find("keep.mp3", &VideoFind::default())
            .await
            .unwrap();
        store
            .remember_find("gone.mp3", &VideoFind::default())
            .await
            .unwrap();

        let mut keep = HashSet::new();
        keep.insert("keep.mp3".to_string());
        assert_eq!(store.prune_finds(&keep).await.unwrap(), 1);
        assert_eq!(store.find("gone.mp3").await.unwrap(), None);
        assert!(store.find("keep.mp3").await.unwrap().is_some());

        // Forgetting everything drops the rest.
        assert_eq!(store.forget_finds(None).await.unwrap(), 1);
        assert_eq!(store.count_finds().await.unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
