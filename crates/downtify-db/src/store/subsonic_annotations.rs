//! What Subsonic apps keep on the server for each account (DATA-03-5): the
//! **stars and ratings** of albums and artists, and the **play queue** an app
//! saves to pick up on another device.
//!
//! This is the Rust home of `downtify/subsonic/store.py`. A song's Subsonic
//! star is its **like** ([`crate::store::likes`]), so only an album's or an
//! artist's star lives here, together with a song's rating. Albums and artists
//! are named by the ids the Subsonic bridge gives them, which follow their
//! tags, so a star stays while the album artist and title stay the same.
//!
//! Every table lives in the `library` store group (`downtify_library.db`).

use std::collections::HashMap;

use crate::backend::Backend;
use crate::conn::Value;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// What can be starred or rated here (a song's star is its like).
pub const KINDS: [&str; 3] = ["song", "album", "artist"];
/// Most songs kept in a saved play queue.
pub const MAX_QUEUE: usize = 1000;
/// Longest id kept (a song, album or artist id).
pub const MAX_ID_LENGTH: usize = 64;

/// SQLite schema for the Subsonic annotation and play-queue tables (library
/// group).
pub const SQLITE_SUBSONIC_STATE_DDL: &str = "
CREATE TABLE IF NOT EXISTS subsonic_annotations (
    user_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    starred_at TEXT,
    rating INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, kind, item_id)
);
CREATE TABLE IF NOT EXISTS subsonic_play_queues (
    user_id INTEGER PRIMARY KEY,
    entries_json TEXT NOT NULL DEFAULT '[]',
    current TEXT NOT NULL DEFAULT '',
    position_ms INTEGER NOT NULL DEFAULT 0,
    changed_at TEXT NOT NULL,
    changed_by TEXT NOT NULL DEFAULT ''
);
";

/// One account's star and rating of an item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Note {
    /// When it was starred (empty when it isn't).
    pub starred: String,
    /// Its rating, 0–5.
    pub rating: i64,
}

/// A saved play queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedQueue {
    /// The song ids, in order.
    pub ids: Vec<String>,
    /// The id of the song that was playing.
    pub current: String,
    /// How far into it, in milliseconds.
    pub position_ms: i64,
    /// When it was last saved.
    pub changed_at: String,
    /// Which client saved it.
    pub changed_by: String,
}

/// Stars, ratings and saved play queues of Subsonic apps.
#[derive(Clone)]
pub struct SubsonicAnnotations {
    db: Db,
}

impl SubsonicAnnotations {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        SubsonicAnnotations { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_SUBSONIC_STATE_DDL).await?;
        }
        Ok(())
    }

    /// Star an album or artist (starring it again keeps the date).
    pub async fn star(&self, user_id: i64, kind: &str, item_id: &str) -> Result<()> {
        self.upsert(user_id, kind, item_id, Some(time::now_iso()), None, false)
            .await
    }

    /// Take a star away.
    pub async fn unstar(&self, user_id: i64, kind: &str, item_id: &str) -> Result<()> {
        self.upsert(user_id, kind, item_id, None, None, true).await
    }

    /// Rate 1–5 stars; `0` takes the rating away.
    pub async fn set_rating(
        &self,
        user_id: i64,
        kind: &str,
        item_id: &str,
        rating: i64,
    ) -> Result<()> {
        self.upsert(
            user_id,
            kind,
            item_id,
            None,
            Some(rating.clamp(0, 5)),
            false,
        )
        .await
    }

    /// `{(kind, id): {starred, rating}}` of everything *user_id* starred or
    /// rated.
    pub async fn annotations(&self, user_id: i64) -> Result<HashMap<(String, String), Note>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT kind, item_id, starred_at, rating FROM subsonic_annotations \
                 WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
        let mut out = HashMap::new();
        for row in rows {
            out.insert(
                (row.text("kind")?, row.text("item_id")?),
                Note {
                    starred: row.opt_text("starred_at")?.unwrap_or_default(),
                    rating: row.i64("rating")?,
                },
            );
        }
        Ok(out)
    }

    /// Keep *user_id*'s play queue (an empty one forgets it).
    pub async fn save_queue(
        &self,
        user_id: i64,
        ids: &[String],
        current: &str,
        position_ms: i64,
        changed_by: &str,
    ) -> Result<()> {
        if user_id == 0 {
            return Ok(());
        }
        let clean: Vec<String> = ids
            .iter()
            .filter(|item| !item.is_empty() && item.chars().count() <= MAX_ID_LENGTH)
            .take(MAX_QUEUE)
            .cloned()
            .collect();
        let conn = self.conn().await?;
        if clean.is_empty() {
            conn.execute(
                "DELETE FROM subsonic_play_queues WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
            return Ok(());
        }
        let current = if clean.iter().any(|item| item == current) {
            current.to_string()
        } else {
            clean[0].clone()
        };
        let entries = serde_json::to_string(&clean).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "INSERT INTO subsonic_play_queues \
             (user_id, entries_json, current, position_ms, changed_at, changed_by) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (user_id) DO UPDATE SET \
             entries_json = excluded.entries_json, \
             current = excluded.current, \
             position_ms = excluded.position_ms, \
             changed_at = excluded.changed_at, \
             changed_by = excluded.changed_by",
            &[
                Value::int(user_id),
                Value::text(entries),
                Value::text(current),
                Value::int(position_ms.max(0)),
                Value::text(time::now_iso()),
                Value::text(changed_by.chars().take(100).collect::<String>()),
            ],
        )
        .await?;
        Ok(())
    }

    /// *user_id*'s saved queue, or `None`.
    pub async fn queue(&self, user_id: i64) -> Result<Option<SavedQueue>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT entries_json, current, position_ms, changed_at, changed_by \
                 FROM subsonic_play_queues WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let ids: Vec<String> = serde_json::from_str(&row.text("entries_json")?).unwrap_or_default();
        Ok(Some(SavedQueue {
            ids,
            current: row.text("current")?,
            position_ms: row.i64("position_ms")?,
            changed_at: row.text("changed_at")?,
            changed_by: row.text("changed_by")?,
        }))
    }

    /// Forget a deleted account's stars, ratings and queue.
    pub async fn remove_user(&self, user_id: i64) -> Result<()> {
        let conn = self.conn().await?;
        conn.execute(
            "DELETE FROM subsonic_annotations WHERE user_id = ?",
            &[Value::int(user_id)],
        )
        .await?;
        conn.execute(
            "DELETE FROM subsonic_play_queues WHERE user_id = ?",
            &[Value::int(user_id)],
        )
        .await?;
        Ok(())
    }

    /// The merge rule of `store.py`'s `_upsert`.
    async fn upsert(
        &self,
        user_id: i64,
        kind: &str,
        item_id: &str,
        starred_at: Option<String>,
        rating: Option<i64>,
        unstar: bool,
    ) -> Result<()> {
        if !KINDS.contains(&kind)
            || item_id.is_empty()
            || item_id.chars().count() > MAX_ID_LENGTH
            || user_id == 0
        {
            return Ok(());
        }
        let conn = self.conn().await?;
        let row = conn
            .fetch_optional(
                "SELECT starred_at, rating FROM subsonic_annotations \
                 WHERE user_id = ? AND kind = ? AND item_id = ?",
                &[Value::int(user_id), Value::text(kind), Value::text(item_id)],
            )
            .await?;
        let (existing_starred, existing_rating) = match &row {
            Some(row) => (row.opt_text("starred_at")?, row.i64("rating")?),
            None => (None, 0),
        };
        let mut starred = existing_starred;
        let mut current = existing_rating;
        if unstar {
            starred = None;
        } else if starred_at.is_some() && starred.is_none() {
            starred = starred_at;
        }
        if let Some(rating) = rating {
            current = rating;
        }
        if starred.is_none() && current == 0 {
            conn.execute(
                "DELETE FROM subsonic_annotations WHERE user_id = ? AND kind = ? AND item_id = ?",
                &[Value::int(user_id), Value::text(kind), Value::text(item_id)],
            )
            .await?;
            return Ok(());
        }
        conn.execute(
            "INSERT INTO subsonic_annotations (user_id, kind, item_id, starred_at, rating) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (user_id, kind, item_id) DO UPDATE SET \
             starred_at = excluded.starred_at, rating = excluded.rating",
            &[
                Value::int(user_id),
                Value::text(kind),
                Value::text(item_id),
                Value::opt_text(starred),
                Value::int(current),
            ],
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    async fn store(tag: &str) -> (SubsonicAnnotations, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("downtify-substate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = SubsonicAnnotations::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn a_star_keeps_its_date_and_a_rating_is_clamped() {
        let (store, dir) = store("star").await;
        store.star(1, "artist", "ar-x").await.unwrap();
        let first = store
            .annotations(1)
            .await
            .unwrap()
            .get(&("artist".to_string(), "ar-x".to_string()))
            .cloned()
            .unwrap();
        assert!(!first.starred.is_empty());

        // Re-starring keeps the date.
        store.star(1, "artist", "ar-x").await.unwrap();
        let again = store
            .annotations(1)
            .await
            .unwrap()
            .get(&("artist".to_string(), "ar-x".to_string()))
            .cloned()
            .unwrap();
        assert_eq!(first.starred, again.starred);

        // A rating out of range is clamped; `0` clears it back.
        store.set_rating(1, "album", "al-y", 9).await.unwrap();
        let rated = store
            .annotations(1)
            .await
            .unwrap()
            .get(&("album".to_string(), "al-y".to_string()))
            .cloned()
            .unwrap();
        assert_eq!(rated.rating, 5);
        store.set_rating(1, "album", "al-y", 0).await.unwrap();
        assert!(
            !store
                .annotations(1)
                .await
                .unwrap()
                .contains_key(&("album".to_string(), "al-y".to_string()))
        );

        // Unstarring a starred item removes the row when nothing else is set.
        store.unstar(1, "artist", "ar-x").await.unwrap();
        assert!(store.annotations(1).await.unwrap().is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_play_queue_round_trips_and_caps() {
        let (store, dir) = store("queue").await;
        let ids = vec!["t1".to_string(), "t2".to_string(), "t3".to_string()];
        store.save_queue(1, &ids, "t2", 1234, "app").await.unwrap();
        let saved = store.queue(1).await.unwrap().unwrap();
        assert_eq!(saved.ids, ids);
        assert_eq!(saved.current, "t2");
        assert_eq!(saved.position_ms, 1234);

        // A current id not in the list falls back to the first.
        store.save_queue(1, &ids, "nope", 0, "").await.unwrap();
        assert_eq!(store.queue(1).await.unwrap().unwrap().current, "t1");

        // An empty queue forgets it.
        store.save_queue(1, &[], "", 0, "").await.unwrap();
        assert!(store.queue(1).await.unwrap().is_none());

        let _ = std::fs::remove_dir_all(dir);
    }
}
