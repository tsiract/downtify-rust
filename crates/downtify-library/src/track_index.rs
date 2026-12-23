//! Global Spotify track id → library file mapping (`DATA-01`).
//!
//! One canonical relative path per Spotify track id, kept in the **library**
//! database group, so a track that appears in two playlists is stored once and
//! a file survives a folder move without a duplicate row. Ports
//! `downtify/library/track_index.py`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use downtify_db::conn::Value;
use downtify_db::group::StoreGroup;
use downtify_db::pool::Db;
use downtify_db::{Backend, time};
use downtify_sources::song::Song;

use crate::cache_keys::file_content_key;
use crate::error::Result;

/// A Spotify track id: 22 letters and digits.
static SPOTIFY_TRACK_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9]{22}$").expect("valid regex"));

/// The `…/track/<id>` half of a Spotify track URL.
static SPOTIFY_TRACK_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:open\.spotify\.com|spotify\.com)/track/([a-zA-Z0-9]{22})").expect("valid regex")
});

/// SQLite schema for the library-tracks index.
const SQLITE_DDL: &str = "
CREATE TABLE IF NOT EXISTS library_tracks (
    spotify_track_id TEXT PRIMARY KEY,
    filename TEXT NOT NULL,
    content_key TEXT,
    registered_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_library_tracks_content_key
    ON library_tracks (content_key)
    WHERE content_key IS NOT NULL;
";

/// Add the `content_key` column to a table created before it existed.
const SQLITE_ADD_CONTENT_KEY: &str = "ALTER TABLE library_tracks ADD COLUMN content_key TEXT";

/// The upsert that keeps `content_key` when the new row has none.
const UPSERT: &str = "INSERT INTO library_tracks \
    (spotify_track_id, filename, content_key, registered_at) \
    VALUES (?, ?, ?, ?) \
    ON CONFLICT(spotify_track_id) DO UPDATE SET \
    filename = excluded.filename, \
    content_key = COALESCE(excluded.content_key, library_tracks.content_key), \
    registered_at = excluded.registered_at";

/// One `library_tracks` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRow {
    /// The Spotify track id.
    pub spotify_track_id: String,
    /// The library-relative filename (forward slashes).
    pub filename: String,
    /// The content key, when known.
    pub content_key: Option<String>,
}

/// Whether `value` is a Spotify id (22 letters and digits).
///
/// Tells a Spotify playlist apart from what other watches keep in the same
/// `spotify_id` columns: a YouTube channel (`UC` + 22) or playlist id, a Deezer
/// number, a MusicBrainz UUID.
pub fn is_spotify_id(value: &str) -> bool {
    SPOTIFY_TRACK_ID.is_match(value.trim())
}

/// A 22-char Spotify track id when `song` has one, else `None`.
pub fn normalize_spotify_track_id(song: &Song) -> Option<String> {
    let mut raw = song.song_id.trim().to_string();
    if raw.is_empty() {
        let url = song.url.trim();
        if url.is_empty() {
            return None;
        }
        raw = url.to_string();
    }
    if let Some(rest) = raw.strip_prefix("spotify:track:") {
        raw = rest.rsplit(':').next().unwrap_or(rest).to_string();
    } else if let Some(captures) = SPOTIFY_TRACK_URL.captures(&raw) {
        raw = captures[1].to_string();
    }
    SPOTIFY_TRACK_ID.is_match(&raw).then_some(raw)
}

/// Normalize a stored filename to forward slashes.
fn normalize_filename(filename: &str) -> String {
    filename.trim().replace('\\', "/")
}

/// Index: one canonical relative path per Spotify track id.
#[derive(Clone)]
pub struct TrackIndex {
    db: Db,
}

impl TrackIndex {
    /// Build the index over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        TrackIndex { db }
    }

    /// Create the schema on the file backend. PostgreSQL gets its schema from
    /// the migrations, so this is a no-op there.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_DDL).await?;
            // A table created before `content_key` existed keeps working.
            let _ = conn.execute(SQLITE_ADD_CONTENT_KEY, &[]).await;
        }
        Ok(())
    }

    /// The canonical filename for a Spotify track id, if indexed.
    pub async fn lookup(&self, spotify_track_id: &str) -> Result<Option<String>> {
        let tid = spotify_track_id.trim();
        if !SPOTIFY_TRACK_ID.is_match(tid) {
            return Ok(None);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                "SELECT filename FROM library_tracks WHERE spotify_track_id = ?",
                &[Value::text(tid)],
            )
            .await?;
        match row {
            Some(row) => Ok(Some(normalize_filename(&row.text("filename")?))),
            None => Ok(None),
        }
    }

    /// The canonical filename for a song's Spotify id, if it has one.
    pub async fn lookup_song(&self, song: &Song) -> Result<Option<String>> {
        match normalize_spotify_track_id(song) {
            Some(tid) => self.lookup(&tid).await,
            None => Ok(None),
        }
    }

    /// `{filename: Spotify track id}` for every indexed file.
    pub async fn spotify_ids_by_filename(&self) -> Result<HashMap<String, String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all("SELECT spotify_track_id, filename FROM library_tracks", &[])
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            out.insert(
                normalize_filename(&row.text("filename")?),
                row.text("spotify_track_id")?,
            );
        }
        Ok(out)
    }

    /// The Spotify track a library file was downloaded for, if known.
    pub async fn spotify_id_for_filename(&self, filename: &str) -> Result<Option<String>> {
        let name = normalize_filename(filename);
        if name.is_empty() {
            return Ok(None);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                "SELECT spotify_track_id FROM library_tracks WHERE filename = ? LIMIT 1",
                &[Value::text(&name)],
            )
            .await?;
        match row {
            Some(row) => Ok(Some(row.text("spotify_track_id")?)),
            None => Ok(None),
        }
    }

    /// Record (or update) a track id → filename, storing the content key of
    /// `full_path` when given.
    pub async fn register(
        &self,
        spotify_track_id: &str,
        filename: &str,
        full_path: Option<&Path>,
    ) -> Result<()> {
        let tid = spotify_track_id.trim();
        let name = normalize_filename(filename);
        if !SPOTIFY_TRACK_ID.is_match(tid) || name.is_empty() {
            return Ok(());
        }
        let content_key = full_path.and_then(file_content_key);
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            UPSERT,
            &[
                Value::text(tid),
                Value::text(&name),
                Value::opt_text(content_key),
                Value::text(time::now_iso()),
            ],
        )
        .await?;
        Ok(())
    }

    /// Record a song's Spotify id, when it has one.
    pub async fn register_song(
        &self,
        song: &Song,
        filename: &str,
        full_path: Option<&Path>,
    ) -> Result<()> {
        if let Some(tid) = normalize_spotify_track_id(song) {
            self.register(&tid, filename, full_path).await?;
        }
        Ok(())
    }

    /// Point a track id at a new filename; whether a row changed.
    pub async fn update_filename(
        &self,
        spotify_track_id: &str,
        filename: &str,
        content_key: Option<&str>,
    ) -> Result<bool> {
        let tid = spotify_track_id.trim();
        let name = normalize_filename(filename);
        if !SPOTIFY_TRACK_ID.is_match(tid) || name.is_empty() {
            return Ok(false);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let affected = conn
            .execute(
                "UPDATE library_tracks SET filename = ?, \
                 content_key = COALESCE(?, content_key) \
                 WHERE spotify_track_id = ? AND filename != ?",
                &[
                    Value::text(&name),
                    Value::opt_text(content_key.map(str::to_string)),
                    Value::text(tid),
                    Value::text(&name),
                ],
            )
            .await?;
        Ok(affected > 0)
    }

    /// Every indexed row.
    pub async fn all_rows(&self) -> Result<Vec<TrackRow>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT spotify_track_id, filename, content_key FROM library_tracks",
                &[],
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(TrackRow {
                spotify_track_id: row.text("spotify_track_id")?,
                filename: normalize_filename(&row.text("filename")?),
                content_key: row.opt_text("content_key")?,
            });
        }
        Ok(out)
    }

    /// Set a track's content key when it doesn't have one yet; whether a row
    /// changed.
    pub async fn set_content_key(&self, spotify_track_id: &str, content_key: &str) -> Result<bool> {
        let tid = spotify_track_id.trim();
        let ck = content_key.trim();
        if !SPOTIFY_TRACK_ID.is_match(tid) || ck.is_empty() {
            return Ok(false);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let affected = conn
            .execute(
                "UPDATE library_tracks SET content_key = ? \
                 WHERE spotify_track_id = ? AND COALESCE(content_key, '') = ''",
                &[Value::text(ck), Value::text(tid)],
            )
            .await?;
        Ok(affected > 0)
    }

    /// Drop every row pointing at `filename`; whether any did.
    pub async fn remove_by_filename(&self, filename: &str) -> Result<bool> {
        let name = normalize_filename(filename);
        if name.is_empty() {
            return Ok(false);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let affected = conn
            .execute(
                "DELETE FROM library_tracks WHERE filename = ?",
                &[Value::text(&name)],
            )
            .await?;
        Ok(affected > 0)
    }

    /// Every indexed filename, sorted (PostgreSQL's collation order differs
    /// from SQLite's, so the sort happens here).
    pub async fn list_filenames(&self) -> Result<Vec<String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all("SELECT filename FROM library_tracks", &[])
            .await?;
        let mut names: Vec<String> = rows
            .iter()
            .filter_map(|row| row.text("filename").ok())
            .filter(|name| !name.is_empty())
            .map(|name| normalize_filename(&name))
            .collect();
        names.sort();
        Ok(names)
    }

    /// Every `{spotify_track_id: filename}`, in one query.
    pub async fn filenames_by_spotify_id(&self) -> Result<HashMap<String, String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all("SELECT spotify_track_id, filename FROM library_tracks", &[])
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            let tid = row.text("spotify_track_id")?;
            let name = normalize_filename(&row.text("filename")?);
            if !tid.is_empty() && !name.is_empty() {
                out.insert(tid, name);
            }
        }
        Ok(out)
    }

    /// Forget one track id.
    pub async fn forget(&self, spotify_track_id: &str) -> Result<()> {
        let tid = spotify_track_id.trim();
        if !SPOTIFY_TRACK_ID.is_match(tid) {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "DELETE FROM library_tracks WHERE spotify_track_id = ?",
            &[Value::text(tid)],
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::backend::DatabaseSettings;

    async fn index() -> (TrackIndex, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-track-index-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let index = TrackIndex::new(db);
        index.ensure_schema().await.unwrap();
        (index, dir)
    }

    fn spotify_song(id: &str) -> Song {
        Song {
            song_id: id.to_string(),
            name: "Fix You".to_string(),
            ..Song::default()
        }
    }

    #[test]
    fn spotify_ids_are_told_apart_from_other_ids() {
        assert!(is_spotify_id("4uLU6hMCjMI75M1A2tKUQC"));
        assert!(!is_spotify_id("UCabcdefghijklmnopqrstuv")); // 24 chars
        assert!(!is_spotify_id("1234567890"));
    }

    #[test]
    fn a_track_id_is_read_from_the_id_then_the_url() {
        let id = spotify_song("4uLU6hMCjMI75M1A2tKUQC");
        assert_eq!(
            normalize_spotify_track_id(&id).as_deref(),
            Some("4uLU6hMCjMI75M1A2tKUQC")
        );
        let from_url = Song {
            url: "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC".to_string(),
            ..Song::default()
        };
        assert_eq!(
            normalize_spotify_track_id(&from_url).as_deref(),
            Some("4uLU6hMCjMI75M1A2tKUQC")
        );
        let uri = Song {
            song_id: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".to_string(),
            ..Song::default()
        };
        assert_eq!(
            normalize_spotify_track_id(&uri).as_deref(),
            Some("4uLU6hMCjMI75M1A2tKUQC")
        );
    }

    #[tokio::test]
    async fn register_then_lookup_survives_a_move() {
        let (index, dir) = index().await;
        let id = "4uLU6hMCjMI75M1A2tKUQC";
        index
            .register(id, "Coldplay/Fix You.mp3", None)
            .await
            .unwrap();
        assert_eq!(
            index.lookup(id).await.unwrap().as_deref(),
            Some("Coldplay/Fix You.mp3")
        );
        // A move updates the filename in place rather than adding a row.
        assert!(
            index
                .update_filename(id, "Coldplay/Parachutes/Fix You.mp3", None)
                .await
                .unwrap()
        );
        assert_eq!(
            index.lookup(id).await.unwrap().as_deref(),
            Some("Coldplay/Parachutes/Fix You.mp3")
        );
        assert_eq!(index.all_rows().await.unwrap().len(), 1);
        assert_eq!(
            index.list_filenames().await.unwrap(),
            vec!["Coldplay/Parachutes/Fix You.mp3".to_string()]
        );

        index.forget(id).await.unwrap();
        assert_eq!(index.lookup(id).await.unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn register_song_uses_the_normalized_id() {
        let (index, dir) = index().await;
        let song = spotify_song("4uLU6hMCjMI75M1A2tKUQC");
        index
            .register_song(&song, "Fix You.mp3", None)
            .await
            .unwrap();
        assert_eq!(
            index
                .spotify_id_for_filename("Fix You.mp3")
                .await
                .unwrap()
                .as_deref(),
            Some("4uLU6hMCjMI75M1A2tKUQC")
        );
        // A backslash path normalizes to forward slashes.
        assert!(!index.remove_by_filename("Cold\\Fix You.mp3").await.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
