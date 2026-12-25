//! The liked-tracks store (DATA-01): the heart on a library file, per account.
//!
//! This is the Rust home of `downtify/playlists/likes.py`. A like keeps the
//! file's library path, a **content key** so it can follow the file when it is
//! moved, and a snapshot of its title, artist and length so rewriting the
//! on-disk liked playlist never has to read the file's tags again.
//!
//! `user_id` `0` rows predate per-user likes and belong to the admin, like every
//! other ownerless thing. A song's Subsonic *star* is its like (`RG-SUB`): a
//! heart tapped in the web app shows as a star and back.
//!
//! Every table lives in the `library` store group (`downtify_library.db`).

use crate::backend::Backend;
use crate::conn::{AnyRow, Value};
use crate::dialect::insertion_order_col;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// The name of the M3U written out of the admin's likes. Reserved, so no
/// downloaded playlist can write over it (`likes.py`).
pub const LIKED_PLAYLIST_NAME: &str = "Downtify Liked Songs";

/// SQLite schema for the liked-tracks table (library group).
pub const SQLITE_LIKES_DDL: &str = "
CREATE TABLE IF NOT EXISTS liked_tracks (
    stored_path TEXT NOT NULL,
    user_id INTEGER NOT NULL DEFAULT 0,
    content_key TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',
    duration REAL NOT NULL DEFAULT 0,
    liked_at TEXT NOT NULL,
    PRIMARY KEY (user_id, stored_path)
);
";

/// Whether *name* is the reserved liked-songs playlist name, however it was
/// cased or spaced.
pub fn is_liked_playlist(name: &str) -> bool {
    name.trim().to_lowercase() == LIKED_PLAYLIST_NAME.to_lowercase()
}

/// One liked file, as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct LikeRow {
    /// The stored library path.
    pub stored_path: String,
    /// The account that likes it (`0`: the admin's legacy set).
    pub user_id: i64,
    /// The content key, so the like can follow a moved file.
    pub content_key: String,
    /// A snapshot of the file's title.
    pub title: String,
    /// A snapshot of the file's artist.
    pub artist: String,
    /// A snapshot of the file's length, in seconds.
    pub duration: f64,
    /// When it was liked (UTC ISO-8601).
    pub liked_at: String,
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
fn norm_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// The liked-tracks store, over the [`StoreGroup::Library`] database.
#[derive(Clone)]
pub struct LikedTracks {
    db: Db,
}

impl LikedTracks {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        LikedTracks { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_LIKES_DDL).await?;
        }
        Ok(())
    }

    /// Like a file; `true` when it wasn't liked yet.
    ///
    /// Liking it again is a no-op that keeps its place in the order, so a
    /// double tap never moves a song to the top.
    pub async fn like(
        &self,
        stored_path: &str,
        user_id: i64,
        content_key: &str,
        title: &str,
        artist: &str,
        duration: f64,
    ) -> Result<bool> {
        let path = norm_path(stored_path);
        if path.is_empty() {
            return Ok(false);
        }
        let affected = self
            .conn()
            .await?
            .execute(
                "INSERT INTO liked_tracks \
                 (stored_path, user_id, content_key, title, artist, duration, liked_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (user_id, stored_path) DO NOTHING",
                &[
                    Value::text(path),
                    Value::int(user_id),
                    Value::text(content_key),
                    Value::text(title),
                    Value::text(artist),
                    Value::float(duration),
                    Value::text(time::now_iso()),
                ],
            )
            .await?;
        Ok(affected > 0)
    }

    /// Remove a like; `true` when there was one.
    ///
    /// With `Some(user_id)` only that account's heart goes (a user unliking);
    /// with `None` every row for the path goes (the file itself is gone).
    pub async fn unlike(&self, stored_path: &str, user_id: Option<i64>) -> Result<bool> {
        let path = norm_path(stored_path);
        if path.is_empty() {
            return Ok(false);
        }
        let conn = self.conn().await?;
        let affected = match user_id {
            None => {
                conn.execute(
                    "DELETE FROM liked_tracks WHERE stored_path = ?",
                    &[Value::text(path)],
                )
                .await?
            }
            Some(user_id) => {
                conn.execute(
                    "DELETE FROM liked_tracks WHERE stored_path = ? AND user_id = ?",
                    &[Value::text(path), Value::int(user_id)],
                )
                .await?
            }
        };
        Ok(affected > 0)
    }

    /// Unlike everything (`Some(user_id)`: that account's, `None`: all);
    /// how many went.
    pub async fn clear(&self, user_id: Option<i64>) -> Result<u64> {
        let conn = self.conn().await?;
        match user_id {
            None => conn.execute("DELETE FROM liked_tracks", &[]).await,
            Some(user_id) => {
                conn.execute(
                    "DELETE FROM liked_tracks WHERE user_id = ?",
                    &[Value::int(user_id)],
                )
                .await
            }
        }
    }

    /// How many likes there are (`Some(user_id)`: that account's).
    pub async fn count(&self, user_id: Option<i64>) -> Result<i64> {
        let conn = self.conn().await?;
        let row = match user_id {
            None => {
                conn.fetch_optional("SELECT COUNT(*) AS n FROM liked_tracks", &[])
                    .await?
            }
            Some(user_id) => {
                conn.fetch_optional(
                    "SELECT COUNT(*) AS n FROM liked_tracks WHERE user_id = ?",
                    &[Value::int(user_id)],
                )
                .await?
            }
        };
        Ok(row.map(|row| row.i64("n")).transpose()?.unwrap_or(0))
    }

    /// Likes per account (`Settings → Users` summary).
    pub async fn count_by_user(&self) -> Result<Vec<(i64, i64)>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT user_id, COUNT(*) AS n FROM liked_tracks GROUP BY user_id",
                &[],
            )
            .await?;
        rows.iter()
            .map(|row| Ok((row.i64("user_id")?, row.i64("n")?)))
            .collect()
    }

    /// Every like, newest first (`Some(user_id)`: that account's).
    pub async fn rows(&self, user_id: Option<i64>) -> Result<Vec<LikeRow>> {
        let order = insertion_order_col(self.db.backend());
        let conn = self.conn().await?;
        let sql = format!(
            "SELECT stored_path, user_id, content_key, title, artist, duration, liked_at \
             FROM liked_tracks {} ORDER BY liked_at DESC, {order} DESC",
            match user_id {
                Some(_) => "WHERE user_id = ?",
                None => "",
            }
        );
        let args = match user_id {
            Some(user_id) => vec![Value::int(user_id)],
            None => Vec::new(),
        };
        let rows = conn.fetch_all(&sql, &args).await?;
        rows.iter().map(row_to_like).collect()
    }

    /// The liked files' library paths, newest first.
    pub async fn paths(&self, user_id: Option<i64>) -> Result<Vec<String>> {
        Ok(self
            .rows(user_id)
            .await?
            .into_iter()
            .map(|row| row.stored_path)
            .collect())
    }

    /// Drop a deleted account's likes; how many went.
    pub async fn remove_user(&self, user_id: i64) -> Result<u64> {
        self.clear(Some(user_id)).await
    }

    /// Give pre-feature rows (`user_id` `0`) to *user_id*.
    pub async fn reassign_legacy(&self, user_id: i64) -> Result<u64> {
        if user_id == 0 {
            return Ok(0);
        }
        self.conn()
            .await?
            .execute(
                "UPDATE liked_tracks SET user_id = ? WHERE user_id = 0",
                &[Value::int(user_id)],
            )
            .await
    }

    /// Point a like at the file's new path, after it moved.
    ///
    /// A file already liked at the destination makes the old row a duplicate,
    /// which is dropped. `Some(user_id)` confines the update to one account,
    /// `None` moves every account's like of that path.
    pub async fn update_path(&self, old: &str, new: &str, user_id: Option<i64>) -> Result<bool> {
        let old_path = norm_path(old);
        let new_path = norm_path(new);
        if old_path.is_empty() || new_path.is_empty() || old_path == new_path {
            return Ok(false);
        }
        let scope = match user_id {
            Some(_) => " AND user_id = ?",
            None => "",
        };
        // A `stored_path = ?{scope}` predicate, used by all three statements.
        let at_path = |path: &str| {
            let mut args = vec![Value::text(path)];
            if let Some(user_id) = user_id {
                args.push(Value::int(user_id));
            }
            args
        };
        let conn = self.conn().await?;
        if conn
            .fetch_optional(
                &format!("SELECT 1 FROM liked_tracks WHERE stored_path = ?{scope}"),
                &at_path(&new_path),
            )
            .await?
            .is_some()
        {
            // Already liked there: the old row is just a duplicate.
            conn.execute(
                &format!("DELETE FROM liked_tracks WHERE stored_path = ?{scope}"),
                &at_path(&old_path),
            )
            .await?;
            return Ok(true);
        }
        let affected = conn
            .execute(
                &format!("UPDATE liked_tracks SET stored_path = ? WHERE stored_path = ?{scope}"),
                &{
                    let mut args = vec![Value::text(&new_path)];
                    args.extend(at_path(&old_path));
                    args
                },
            )
            .await?;
        Ok(affected > 0)
    }
}

/// Read a `liked_tracks` row.
fn row_to_like(row: &AnyRow) -> Result<LikeRow> {
    Ok(LikeRow {
        stored_path: row.text("stored_path")?,
        user_id: row.i64("user_id")?,
        content_key: row.text("content_key")?,
        title: row.text("title")?,
        artist: row.text("artist")?,
        duration: row.f64("duration")?,
        liked_at: row.text("liked_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    async fn store(tag: &str) -> (LikedTracks, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("downtify-likes-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = LikedTracks::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn liking_is_idempotent_and_per_user() {
        let (store, dir) = store("like").await;
        assert!(store.like("A.mp3", 1, "k", "A", "X", 10.0).await.unwrap());
        // A second like keeps its place, not a new row.
        assert!(!store.like("A.mp3", 1, "k", "A", "X", 10.0).await.unwrap());
        assert_eq!(store.count(Some(1)).await.unwrap(), 1);

        // Another account's heart is separate.
        assert!(store.like("A.mp3", 2, "k", "A", "X", 10.0).await.unwrap());
        assert_eq!(store.count(Some(1)).await.unwrap(), 1);
        assert_eq!(store.count(None).await.unwrap(), 2);

        // One heart goes, the other stays.
        assert!(store.unlike("A.mp3", Some(1)).await.unwrap());
        assert!(store.rows(Some(1)).await.unwrap().is_empty());
        assert_eq!(store.rows(Some(2)).await.unwrap().len(), 1);
        assert!(!store.unlike("A.mp3", Some(1)).await.unwrap());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_like_follows_a_moved_file() {
        let (store, dir) = store("move").await;
        store.like("old.mp3", 1, "k", "S", "X", 1.0).await.unwrap();
        assert!(
            store
                .update_path("old.mp3", "new.mp3", Some(1))
                .await
                .unwrap()
        );
        assert_eq!(
            store.paths(Some(1)).await.unwrap(),
            vec!["new.mp3".to_string()]
        );

        // Moving onto an already-liked path drops the duplicate.
        store
            .like("other.mp3", 1, "k2", "T", "Y", 2.0)
            .await
            .unwrap();
        store.like("dup.mp3", 1, "k3", "U", "Z", 3.0).await.unwrap();
        assert!(
            store
                .update_path("dup.mp3", "other.mp3", Some(1))
                .await
                .unwrap()
        );
        assert_eq!(store.count(Some(1)).await.unwrap(), 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_reserved_name_is_recognised_however_it_is_cased() {
        assert!(is_liked_playlist("downtify liked songs"));
        assert!(is_liked_playlist("  Downtify Liked Songs  "));
        assert!(!is_liked_playlist("Liked songs"));
    }
}
