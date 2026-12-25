//! Who put each library file on the server (DATA-01).
//!
//! The Rust home of `downtify/library/track_owners.py`. A `user` only sees the
//! tracks they asked to download; an `admin` sees everything. Files are never
//! duplicated: when two users download the same track it lands on disk once and
//! every downloader gets an ownership row here, keyed by the file's **content
//! key** (basename + size, stable across folder moves).
//!
//! The key changes when a file is rewritten in place (a re-download with
//! different bytes, a tags/artwork upgrade, an audio replace). Rows heal
//! themselves: every record carries the file's library path, so recording an
//! owner re-points stale rows at the same path to the fresh key, and
//! [`TrackOwners::rekey`] does the same for flows that rewrite files without
//! downloading.
//!
//! Every table lives in the `library` store group (`downtify_library.db`).

use std::collections::HashSet;

use crate::backend::Backend;
use crate::conn::{AnyRow, Value};
use crate::dialect::insertion_order_col;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// SQLite schema for the track-owners table (library group).
pub const SQLITE_TRACK_OWNERS_DDL: &str = "
CREATE TABLE IF NOT EXISTS track_owners (
    content_key TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    added_at TEXT NOT NULL,
    stored_path TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (content_key, user_id)
);
CREATE INDEX IF NOT EXISTS idx_track_owners_user
    ON track_owners (user_id);
CREATE INDEX IF NOT EXISTS idx_track_owners_path
    ON track_owners (stored_path);
";

/// One ownership row: which file (*content key*) an account owns and since when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedRow {
    /// The file's content key.
    pub content_key: String,
    /// When the account came to own it (UTC ISO-8601).
    pub added_at: String,
    /// The file's stored library path (may be empty on legacy rows).
    pub stored_path: String,
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
fn norm_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// The track-owners store, over the [`StoreGroup::Library`] database.
#[derive(Clone)]
pub struct TrackOwners {
    db: Db,
}

impl TrackOwners {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        TrackOwners { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_TRACK_OWNERS_DDL).await?;
        }
        Ok(())
    }

    /// Move `(old_key, user_id)` rows onto *new_key*, dropping the exact
    /// duplicates a row already owned under *new_key* would leave.
    async fn repoint(
        &self,
        conn: &crate::conn::Conn,
        rows: &[(String, i64)],
        new_key: &str,
        path: &str,
    ) -> Result<usize> {
        let owned_rows = conn
            .fetch_all(
                "SELECT user_id FROM track_owners WHERE content_key = ?",
                &[Value::text(new_key)],
            )
            .await?;
        let mut owned: HashSet<i64> = HashSet::new();
        for row in &owned_rows {
            owned.insert(row.i64("user_id")?);
        }
        let mut moved = 0usize;
        for (old_key, user_id) in rows {
            if owned.contains(user_id) {
                conn.execute(
                    "DELETE FROM track_owners WHERE content_key = ? AND user_id = ?",
                    &[Value::text(old_key.clone()), Value::int(*user_id)],
                )
                .await?;
                continue;
            }
            owned.insert(*user_id);
            if path.is_empty() {
                conn.execute(
                    "UPDATE track_owners SET content_key = ? \
                     WHERE content_key = ? AND user_id = ?",
                    &[
                        Value::text(new_key),
                        Value::text(old_key.clone()),
                        Value::int(*user_id),
                    ],
                )
                .await?;
            } else {
                conn.execute(
                    "UPDATE track_owners SET content_key = ?, stored_path = ? \
                     WHERE content_key = ? AND user_id = ?",
                    &[
                        Value::text(new_key),
                        Value::text(path),
                        Value::text(old_key.clone()),
                        Value::int(*user_id),
                    ],
                )
                .await?;
            }
            moved += 1;
        }
        Ok(moved)
    }

    /// Re-point rows at *path* whose key went stale, dropping the duplicates.
    async fn heal_path(&self, conn: &crate::conn::Conn, path: &str, key: &str) -> Result<()> {
        let order = insertion_order_col(self.db.backend());
        let rows = conn
            .fetch_all(
                &format!(
                    "SELECT content_key, user_id FROM track_owners \
                     WHERE stored_path = ? AND content_key != ? ORDER BY {order}"
                ),
                &[Value::text(path), Value::text(key)],
            )
            .await?;
        let stale: Vec<(String, i64)> = rows
            .iter()
            .map(|row| Ok((row.text("content_key")?, row.i64("user_id")?)))
            .collect::<Result<_>>()?;
        self.repoint(conn, &stale, key, path).await?;
        Ok(())
    }

    /// Record *user_id* as an owner; `true` when it is new.
    ///
    /// Stale rows at the same path (the file was rewritten since) are re-pointed
    /// at the fresh key along the way, so an upgrade or a re-download never
    /// orphans anyone's ownership.
    pub async fn add(&self, content_key: &str, user_id: i64, stored_path: &str) -> Result<bool> {
        let key = content_key.trim();
        if key.is_empty() || user_id == 0 {
            return Ok(false);
        }
        let path = norm_path(stored_path);
        let conn = self.conn().await?;
        let affected = conn
            .execute(
                "INSERT INTO track_owners (content_key, user_id, added_at, stored_path) \
                 VALUES (?, ?, ?, ?) ON CONFLICT (content_key, user_id) DO NOTHING",
                &[
                    Value::text(key),
                    Value::int(user_id),
                    Value::text(time::now_iso()),
                    Value::text(path.clone()),
                ],
            )
            .await?;
        if !path.is_empty() {
            conn.execute(
                "UPDATE track_owners SET stored_path = ? WHERE content_key = ? AND user_id = ?",
                &[
                    Value::text(path.as_str()),
                    Value::text(key),
                    Value::int(user_id),
                ],
            )
            .await?;
            self.heal_path(&conn, &path, key).await?;
        }
        Ok(affected > 0)
    }

    /// Point rows at a rewritten file (upgrade/replace in place); how many moved.
    pub async fn rekey(&self, old_key: &str, new_key: &str, stored_path: &str) -> Result<usize> {
        let old = old_key.trim();
        let new = new_key.trim();
        if old.is_empty() || new.is_empty() || old == new {
            return Ok(0);
        }
        let path = norm_path(stored_path);
        let order = insertion_order_col(self.db.backend());
        let conn = self.conn().await?;
        let rows = conn
            .fetch_all(
                &format!(
                    "SELECT content_key, user_id FROM track_owners \
                     WHERE content_key = ? ORDER BY {order}"
                ),
                &[Value::text(old)],
            )
            .await?;
        let stale: Vec<(String, i64)> = rows
            .iter()
            .map(|row| Ok((row.text("content_key")?, row.i64("user_id")?)))
            .collect::<Result<_>>()?;
        self.repoint(&conn, &stale, new, &path).await
    }

    /// Drop one owner's row; how many owners remain for the file.
    pub async fn remove(&self, content_key: &str, user_id: i64) -> Result<i64> {
        let key = content_key.trim();
        if key.is_empty() || user_id == 0 {
            return self.count(key).await;
        }
        let conn = self.conn().await?;
        conn.execute(
            "DELETE FROM track_owners WHERE content_key = ? AND user_id = ?",
            &[Value::text(key), Value::int(user_id)],
        )
        .await?;
        self.count(key).await
    }

    /// Forget every owner (the file itself is already gone).
    pub async fn drop_file(&self, content_key: &str) -> Result<()> {
        let key = content_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        self.conn()
            .await?
            .execute(
                "DELETE FROM track_owners WHERE content_key = ?",
                &[Value::text(key)],
            )
            .await?;
        Ok(())
    }

    /// How many owners the file has.
    pub async fn count(&self, content_key: &str) -> Result<i64> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT COUNT(*) AS n FROM track_owners WHERE content_key = ?",
                &[Value::text(content_key.trim())],
            )
            .await?;
        Ok(row.map(|row| row.i64("n")).transpose()?.unwrap_or(0))
    }

    /// Whether no ownership was recorded yet (first start).
    pub async fn is_empty(&self) -> Result<bool> {
        let row = self
            .conn()
            .await?
            .fetch_optional("SELECT 1 AS one FROM track_owners LIMIT 1", &[])
            .await?;
        Ok(row.is_none())
    }

    /// Every owner's user id, oldest first.
    pub async fn owners(&self, content_key: &str) -> Result<Vec<i64>> {
        let order = insertion_order_col(self.db.backend());
        let rows = self
            .conn()
            .await?
            .fetch_all(
                &format!(
                    "SELECT user_id FROM track_owners WHERE content_key = ? \
                     ORDER BY added_at, {order}"
                ),
                &[Value::text(content_key.trim())],
            )
            .await?;
        rows.iter().map(|row| row.i64("user_id")).collect()
    }

    /// Every content key *user_id* owns.
    pub async fn owned_keys(&self, user_id: i64) -> Result<HashSet<String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT content_key FROM track_owners WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
        rows.iter()
            .map(|row| row.text("content_key"))
            .collect::<Result<HashSet<_>>>()
    }

    /// The library paths of every file *user_id* owns (rows recorded before
    /// paths were kept have none).
    pub async fn owned_paths(&self, user_id: i64) -> Result<HashSet<String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT stored_path FROM track_owners WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
        let mut out = HashSet::new();
        for row in &rows {
            let path = row.text("stored_path")?;
            if !path.is_empty() {
                out.insert(path);
            }
        }
        Ok(out)
    }

    /// `{content_key, added_at, stored_path}` for every file *user_id* owns —
    /// since when, for their Stats page.
    pub async fn owned_rows(&self, user_id: i64) -> Result<Vec<OwnedRow>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT content_key, added_at, stored_path FROM track_owners \
                 WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
        rows.iter().map(row_to_owned).collect()
    }

    /// How many ownership rows each account has (download history).
    pub async fn count_by_user(&self) -> Result<Vec<(i64, i64)>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT user_id, COUNT(*) AS n FROM track_owners GROUP BY user_id",
                &[],
            )
            .await?;
        rows.iter()
            .map(|row| Ok((row.i64("user_id")?, row.i64("n")?)))
            .collect()
    }

    /// Drop every row of a deleted account; how many went.
    pub async fn remove_user(&self, user_id: i64) -> Result<u64> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM track_owners WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await
    }

    /// Which of *content_keys* *user_id* owns (one query per 500 keys).
    pub async fn owned_subset(
        &self,
        content_keys: &[String],
        user_id: i64,
    ) -> Result<HashSet<String>> {
        let wanted: Vec<&str> = content_keys
            .iter()
            .map(|key| key.trim())
            .filter(|key| !key.is_empty())
            .collect();
        if wanted.is_empty() || user_id == 0 {
            return Ok(HashSet::new());
        }
        let conn = self.conn().await?;
        let mut found = HashSet::new();
        for chunk in wanted.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut args = vec![Value::int(user_id)];
            args.extend(chunk.iter().map(|key| Value::text(*key)));
            let rows = conn
                .fetch_all(
                    &format!(
                        "SELECT content_key FROM track_owners \
                         WHERE user_id = ? AND content_key IN ({marks})"
                    ),
                    &args,
                )
                .await?;
            for row in &rows {
                found.insert(row.text("content_key")?);
            }
        }
        Ok(found)
    }
}

/// Read a `track_owners` row.
fn row_to_owned(row: &AnyRow) -> Result<OwnedRow> {
    Ok(OwnedRow {
        content_key: row.text("content_key")?,
        added_at: row.text("added_at")?,
        stored_path: row.text("stored_path")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    async fn store(tag: &str) -> (TrackOwners, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-owners-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = TrackOwners::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn adding_is_idempotent_and_per_account() {
        let (store, dir) = store("add").await;
        assert!(store.add("k1", 1, "A.mp3").await.unwrap());
        assert!(!store.add("k1", 1, "A.mp3").await.unwrap());
        assert_eq!(store.count("k1").await.unwrap(), 1);
        // Another account owns the same file too.
        assert!(store.add("k1", 2, "A.mp3").await.unwrap());
        assert_eq!(store.count("k1").await.unwrap(), 2);
        assert_eq!(store.owners("k1").await.unwrap(), vec![1, 2]);

        // A blank key or a user `0` is ignored.
        assert!(!store.add("", 1, "A.mp3").await.unwrap());
        assert!(!store.add("k2", 0, "B.mp3").await.unwrap());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn rekey_heals_a_rewritten_file() {
        let (store, dir) = store("rekey").await;
        store.add("old", 1, "A.mp3").await.unwrap();
        store.add("old", 2, "A.mp3").await.unwrap();
        assert_eq!(store.rekey("old", "new", "A.mp3").await.unwrap(), 2);
        assert!(store.count("old").await.unwrap() == 0);
        assert_eq!(store.count("new").await.unwrap(), 2);

        // A row whose user already owns the fresh key is an exact duplicate:
        // it is dropped, not moved.
        store.add("new", 3, "A.mp3").await.unwrap();
        store.add("twin", 3, "C.mp3").await.unwrap();
        assert_eq!(store.rekey("twin", "new", "C.mp3").await.unwrap(), 0);
        assert_eq!(store.count("twin").await.unwrap(), 0);
        assert_eq!(store.count("new").await.unwrap(), 3);

        // A row for a user who does not own the fresh key moves.
        store.add("twin2", 4, "D.mp3").await.unwrap();
        assert_eq!(store.rekey("twin2", "new", "D.mp3").await.unwrap(), 1);
        assert_eq!(store.count("new").await.unwrap(), 4);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn adding_at_a_path_heals_the_stale_key() {
        let (store, dir) = store("heal").await;
        store.add("stale", 1, "A.mp3").await.unwrap();
        // A re-download gives the file a new content key at the same path.
        assert!(store.add("fresh", 1, "A.mp3").await.unwrap());
        assert_eq!(store.count("stale").await.unwrap(), 0);
        assert_eq!(store.count("fresh").await.unwrap(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn removing_the_last_owner_reports_zero() {
        let (store, _dir) = store("remove").await;
        store.add("k", 1, "A.mp3").await.unwrap();
        store.add("k", 2, "A.mp3").await.unwrap();
        assert_eq!(store.remove("k", 1).await.unwrap(), 1);
        assert_eq!(store.remove("k", 2).await.unwrap(), 0);
        assert!(store.is_empty().await.unwrap());
    }

    #[tokio::test]
    async fn owned_reads_are_per_account() {
        let (store, dir) = store("owned").await;
        store.add("k1", 1, "A.mp3").await.unwrap();
        store.add("k2", 1, "B.mp3").await.unwrap();
        store.add("k3", 2, "C.mp3").await.unwrap();

        let keys = store.owned_keys(1).await.unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains("k1") && keys.contains("k2"));
        let paths = store.owned_paths(1).await.unwrap();
        assert!(paths.contains("A.mp3") && paths.contains("B.mp3"));

        let owned = store.owned_rows(1).await.unwrap();
        assert_eq!(owned.len(), 2);
        assert!(owned.iter().all(|row| !row.added_at.is_empty()));

        let per_user = store.count_by_user().await.unwrap();
        assert!(per_user.contains(&(1, 2)) && per_user.contains(&(2, 1)));

        let subset = store
            .owned_subset(&["k1".to_string(), "k3".to_string()], 1)
            .await
            .unwrap();
        assert_eq!(subset, HashSet::from(["k1".to_string()]));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn removing_an_account_drops_its_rows() {
        let (store, dir) = store("rmuser").await;
        store.add("k1", 1, "A.mp3").await.unwrap();
        store.add("k2", 2, "B.mp3").await.unwrap();
        assert_eq!(store.remove_user(1).await.unwrap(), 1);
        assert!(store.owned_keys(1).await.unwrap().is_empty());
        assert_eq!(store.count("k2").await.unwrap(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }
}
