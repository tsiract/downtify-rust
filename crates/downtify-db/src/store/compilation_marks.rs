//! Albums whose compilation status an admin set by hand, kept for their later
//! downloads.
//!
//! The Rust home of `downtify/tagging/compilation.py`'s `CompilationMarks`.
//! Whether an album is a various-artists compilation comes from its source
//! (only an album the source credits to "Various Artists" is one), but a
//! source can be wrong for a given release: a single credited to its first
//! artist though four share it equally. An admin can mark such an album from
//! its page, or unmark one the source got wrong the other way; the mark is
//! kept here so a track of the same album downloaded later gets the same tags
//! ([`CompilationMarks::override_for`], applied by the downloader).
//!
//! One row per album, keyed by the album artist its tracks were downloaded with
//! and its title (both compared as `file_name_key`): `compilation` 1 with
//! `album_artist` "Various Artists" for a marked album, 0 with the album artist
//! to use instead for one unmarked against its source.
//!
//! On PostgreSQL migration `0008` created the same table; on SQLite
//! [`CompilationMarks::ensure_schema`] creates it.

use downtify_core::naming::{VARIOUS_ARTISTS, file_name_key};

use crate::backend::Backend;
use crate::conn::Value;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// SQLite schema for the `album_compilation_marks` table (library group).
pub const SQLITE_ALBUM_COMPILATION_MARKS_DDL: &str = "
CREATE TABLE IF NOT EXISTS album_compilation_marks (
    artist_key TEXT NOT NULL,
    album_key TEXT NOT NULL,
    artist TEXT NOT NULL,
    album TEXT NOT NULL,
    compilation INTEGER NOT NULL,
    album_artist TEXT NOT NULL,
    marked_at TEXT NOT NULL,
    PRIMARY KEY (artist_key, album_key)
);
";

/// A mark to apply to a song about to be downloaded: the album artist to give
/// it and whether the album is a compilation (`CompilationMarks.override_for`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilationOverride {
    /// The album artist to write, from the mark.
    pub album_artist: String,
    /// Whether the album is a compilation, from the mark.
    pub compilation: bool,
}

/// An album marked as a compilation by hand, as
/// [`CompilationMarks::marked_albums`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkedAlbum {
    /// The album artist the album was marked under.
    pub artist: String,
    /// The album title.
    pub album: String,
    /// The album artist the mark remembered.
    pub album_artist: String,
}

/// The `album_compilation_marks` table of `downtify_library.db`.
#[derive(Clone)]
pub struct CompilationMarks {
    db: Db,
}

impl CompilationMarks {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        CompilationMarks { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend (PostgreSQL gets it from the
    /// migration runner).
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_ALBUM_COMPILATION_MARKS_DDL)
                .await?;
        }
        Ok(())
    }

    /// Remember that `artist` - `album` is (or is not) a compilation, with
    /// `album_artist` as the artist to write (`CompilationMarks.set`).
    pub async fn set(
        &self,
        artist: &str,
        album: &str,
        compilation: bool,
        album_artist: &str,
    ) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "INSERT INTO album_compilation_marks \
                 (artist_key, album_key, artist, album, compilation, album_artist, marked_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(artist_key, album_key) DO UPDATE SET \
                 artist = excluded.artist, album = excluded.album, \
                 compilation = excluded.compilation, \
                 album_artist = excluded.album_artist, marked_at = excluded.marked_at",
                &[
                    Value::text(file_name_key(artist)),
                    Value::text(file_name_key(album)),
                    Value::text(artist),
                    Value::text(album),
                    Value::int(if compilation { 1 } else { 0 }),
                    Value::text(album_artist),
                    Value::text(time::now_iso()),
                ],
            )
            .await?;
        Ok(())
    }

    /// Forget the mark for `artist` - `album` (`CompilationMarks.remove`).
    pub async fn remove(&self, artist: &str, album: &str) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM album_compilation_marks WHERE artist_key = ? AND album_key = ?",
                &[
                    Value::text(file_name_key(artist)),
                    Value::text(file_name_key(album)),
                ],
            )
            .await?;
        Ok(())
    }

    /// The albums titled `album` marked as compilations by hand
    /// (`CompilationMarks.marked_albums`).
    pub async fn marked_albums(&self, album: &str) -> Result<Vec<MarkedAlbum>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT artist, album, album_artist FROM album_compilation_marks \
                 WHERE album_key = ? AND compilation = 1 ORDER BY marked_at",
                &[Value::text(file_name_key(album))],
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(MarkedAlbum {
                    artist: row.text("artist")?,
                    album: row.text("album")?,
                    album_artist: row.text("album_artist")?,
                })
            })
            .collect()
    }

    /// The `album_artist` / `compilation` to give a *song* about to be
    /// downloaded, when its album was marked or unmarked by hand; else `None`.
    ///
    /// The song is matched by the album artist its source gave it (else its
    /// first artist) and its album title (`CompilationMarks.override_for`).
    pub async fn override_for(
        &self,
        album: &str,
        album_artist: &str,
        artists: &[String],
        compilation: bool,
    ) -> Result<Option<CompilationOverride>> {
        let album = album.trim();
        if album.is_empty() {
            return Ok(None);
        }
        let mut artist = album_artist.trim().to_string();
        if artist.is_empty() {
            artist = artists
                .first()
                .map(|name| name.trim().to_string())
                .unwrap_or_default();
        }
        if compilation {
            artist = VARIOUS_ARTISTS.to_string();
        }
        if file_name_key(&artist).is_empty() || file_name_key(album).is_empty() {
            return Ok(None);
        }
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT compilation, album_artist FROM album_compilation_marks \
                 WHERE artist_key = ? AND album_key = ?",
                &[
                    Value::text(file_name_key(&artist)),
                    Value::text(file_name_key(album)),
                ],
            )
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(CompilationOverride {
            album_artist: row.text("album_artist")?,
            compilation: row.i64("compilation")? != 0,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-compilation-marks-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn store(tag: &str) -> (CompilationMarks, PathBuf) {
        let dir = temp_dir(tag);
        let db = Db::new(DatabaseSettings::sqlite_default(dir.clone()));
        let store = CompilationMarks::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn a_mark_round_trips_and_is_read_back_by_key() {
        let (store, dir) = store("round-trip").await;
        // Southpaw, though the source credited it to its first artist.
        store
            .set("Novelist", "Southpaw", true, VARIOUS_ARTISTS)
            .await
            .unwrap();
        // The mark is found by the album artist it was set with.
        let found = store
            .override_for("Southpaw", "Novelist", &[], false)
            .await
            .unwrap()
            .expect("a mark");
        assert_eq!(found.album_artist, VARIOUS_ARTISTS);
        assert!(found.compilation);
        // Keys ignore case and punctuation.
        let found = store
            .override_for("southpaw", "NOVELIST", &[], false)
            .await
            .unwrap()
            .expect("a mark");
        assert!(found.compilation);
        // Unknown album: no mark.
        assert!(
            store
                .override_for("Other", "Novelist", &[], false)
                .await
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn setting_twice_updates_the_one_row() {
        let (store, dir) = store("update").await;
        store
            .set("A", "Album", true, VARIOUS_ARTISTS)
            .await
            .unwrap();
        store.set("A", "Album", false, "Solo").await.unwrap();
        let found = store
            .override_for("Album", "A", &[], false)
            .await
            .unwrap()
            .expect("a mark");
        assert_eq!(found.album_artist, "Solo");
        assert!(!found.compilation);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn marked_albums_lists_only_the_compilation_marks() {
        let (store, dir) = store("marked").await;
        store
            .set("A", "Album", true, VARIOUS_ARTISTS)
            .await
            .unwrap();
        store.set("B", "Album", false, "Solo").await.unwrap();
        let marked = store.marked_albums("Album").await.unwrap();
        assert_eq!(marked.len(), 1);
        assert_eq!(marked[0].artist, "A");
        assert_eq!(marked[0].album, "Album");
        assert_eq!(marked[0].album_artist, VARIOUS_ARTISTS);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn remove_forgets_the_mark() {
        let (store, dir) = store("remove").await;
        store
            .set("A", "Album", true, VARIOUS_ARTISTS)
            .await
            .unwrap();
        store.remove("A", "Album").await.unwrap();
        assert_eq!(store.marked_albums("Album").await.unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_override_falls_back_to_the_first_artist_and_a_compilation_source() {
        let (store, dir) = store("fallback").await;
        store
            .set(VARIOUS_ARTISTS, "Now 1", true, VARIOUS_ARTISTS)
            .await
            .unwrap();
        // A song whose source already calls it a compilation matches as
        // Various Artists, whatever its first artist was.
        let found = store
            .override_for("Now 1", "", &["Someone".to_string()], true)
            .await
            .unwrap()
            .expect("a mark");
        assert!(found.compilation);
        // A blank album never matches.
        assert!(
            store
                .override_for("  ", "A", &[], false)
                .await
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
