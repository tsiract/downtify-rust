//! Why slskd wasn't used: the reasons downloads fell through to another source.
//!
//! This is the Rust home of `downtify/sources/slskd_misses.py`. With slskd
//! first in the source order, every song it can't serve is fetched by the next
//! source or fails. The downloader carries the reason slskd gave up to the
//! download outcome, and one row lands here per such download: when, why, what
//! was used instead (`fallback`, `''` when nothing was found anywhere) and the
//! song. `GET /api/slskd/misses` counts them by reason; `DELETE` starts the
//! count over.
//!
//! The `slskd_misses` table lives in the `library` store group
//! (`downtify_library.db`); on PostgreSQL migration 0004 created it.

use std::collections::HashMap;

use serde_json::{Map, Value as Json, json};

use crate::backend::Backend;
use crate::conn::Value;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// Like the download log: long enough for a year's view.
pub const RETENTION_DAYS: i64 = 400;
/// How many recent songs the summary lists.
pub const RECENT: usize = 50;

/// SQLite schema for the `slskd_misses` table (library group).
pub const SQLITE_SLSKD_MISSES_DDL: &str = "
CREATE TABLE IF NOT EXISTS slskd_misses (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    reason TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT '',
    fallback TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_slskd_misses_at ON slskd_misses (at);
";

/// The `slskd_misses` table of `downtify_library.db`.
#[derive(Clone)]
pub struct SlskdMisses {
    db: Db,
}

impl SlskdMisses {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        SlskdMisses { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_SLSKD_MISSES_DDL).await?;
        }
        Ok(())
    }

    /// Keep one row for a download slskd did not serve.
    pub async fn record(
        &self,
        reason: &str,
        detail: &str,
        fallback: &str,
        title: &str,
        artist: &str,
    ) -> Result<()> {
        let reason = if reason.is_empty() { "unknown" } else { reason };
        self.conn()
            .await?
            .execute(
                "INSERT INTO slskd_misses \
                 (at, reason, detail, fallback, title, artist) \
                 VALUES (?, ?, ?, ?, ?, ?)",
                &[
                    Value::text(time::now_iso()),
                    Value::text(truncate(reason, 40)),
                    Value::text(truncate(detail, 200)),
                    Value::text(truncate(fallback, 40)),
                    Value::text(truncate(title, 200)),
                    Value::text(truncate(artist, 200)),
                ],
            )
            .await?;
        Ok(())
    }

    /// `{total, since, reasons: [{reason, count}], fallbacks: {source: count},
    /// recent: [...]}`, most frequent reason first.
    pub async fn summary(&self) -> Result<Json> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT at, reason, detail, fallback, title, artist \
                 FROM slskd_misses ORDER BY id DESC",
                &[],
            )
            .await?;

        let mut records: Vec<Json> = Vec::with_capacity(rows.len());
        let mut reasons_seen: Vec<String> = Vec::with_capacity(rows.len());
        let mut fallbacks_seen: Vec<String> = Vec::with_capacity(rows.len());
        for row in &rows {
            let reason = row.text("reason")?;
            let fallback = row.text("fallback")?;
            reasons_seen.push(reason.clone());
            fallbacks_seen.push(if fallback.is_empty() {
                "none".to_string()
            } else {
                fallback.clone()
            });
            records.push(json!({
                "at": row.text("at")?,
                "reason": reason,
                "detail": row.text("detail")?,
                "fallback": fallback,
                "title": row.text("title")?,
                "artist": row.text("artist")?,
            }));
        }

        let since = match rows.last() {
            Some(row) => Json::String(row.text("at")?),
            None => Json::Null,
        };
        let reasons: Vec<Json> = most_common(reasons_seen)
            .into_iter()
            .map(|(reason, count)| json!({"reason": reason, "count": count}))
            .collect();
        let mut fallbacks = Map::new();
        for (source, count) in most_common(fallbacks_seen) {
            fallbacks.insert(source, Json::from(count));
        }
        let recent: Vec<Json> = records.into_iter().take(RECENT).collect();

        Ok(json!({
            "total": rows.len(),
            "since": since,
            "reasons": reasons,
            "fallbacks": Json::Object(fallbacks),
            "recent": recent,
        }))
    }

    /// Start over: forget every recorded reason. Returns how many rows went.
    pub async fn reset(&self) -> Result<u64> {
        self.conn()
            .await?
            .execute("DELETE FROM slskd_misses", &[])
            .await
    }

    /// Drop rows older than `days`. Returns how many rows went.
    pub async fn prune(&self, days: i64) -> Result<u64> {
        let cutoff = time::format_iso(chrono::Utc::now() - chrono::Duration::days(days));
        self.conn()
            .await?
            .execute(
                "DELETE FROM slskd_misses WHERE at < ?",
                &[Value::text(cutoff)],
            )
            .await
    }
}

/// Python `str(value)[:limit]`: truncate by *characters*, not bytes.
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

/// Python `Counter(...).most_common()`: by count descending, ties in the order
/// the keys were first seen.
fn most_common(keys: Vec<String>) -> Vec<(String, i64)> {
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, i64> = HashMap::new();
    for key in keys {
        match counts.get_mut(&key) {
            Some(count) => *count += 1,
            None => {
                counts.insert(key.clone(), 1);
                order.push(key);
            }
        }
    }
    let mut pairs: Vec<(String, i64)> = order
        .into_iter()
        .map(|key| {
            let count = counts[&key];
            (key, count)
        })
        .collect();
    // `sort_by_key` is stable, so equal counts keep their first-seen order.
    pairs.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    async fn store(tag: &str) -> (SlskdMisses, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("downtify-slskdmiss-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = SlskdMisses::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn only_downloads_slskd_didnt_serve_are_counted() {
        let (store, dir) = store("count").await;
        store
            .record("no_match", "x", "youtube-music", "Light", "Tom Jung")
            .await
            .unwrap();
        store
            .record("no_results", "x", "youtube", "Light", "Tom Jung")
            .await
            .unwrap();
        store
            .record("no_results", "x", "", "Light", "Tom Jung")
            .await
            .unwrap();

        let summary = store.summary().await.unwrap();

        assert_eq!(summary["total"], json!(3));
        assert_eq!(
            summary["reasons"],
            json!([
                {"reason": "no_results", "count": 2},
                {"reason": "no_match", "count": 1},
            ])
        );
        assert_eq!(
            summary["fallbacks"],
            json!({"youtube-music": 1, "youtube": 1, "none": 1})
        );
        assert_eq!(summary["recent"][0]["title"], json!("Light"));
        assert_eq!(summary["recent"][0]["artist"], json!("Tom Jung"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn reset_starts_the_count_over() {
        let (store, dir) = store("reset").await;
        store
            .record("no_match", "", "youtube", "Light", "Tom Jung")
            .await
            .unwrap();
        assert_eq!(store.reset().await.unwrap(), 1);
        assert_eq!(store.summary().await.unwrap()["total"], json!(0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn spent_rows_prune_and_the_oldest_stamp_is_reported() {
        let (store, dir) = store("prune").await;
        store.record("a", "", "", "x", "y").await.unwrap();
        store.record("b", "", "", "x", "y").await.unwrap();

        // Nothing is old enough yet.
        assert_eq!(store.prune(RETENTION_DAYS).await.unwrap(), 0);
        // An empty window drops everything.
        assert_eq!(store.prune(0).await.unwrap(), 2);
        assert_eq!(store.summary().await.unwrap()["total"], json!(0));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_empty_reason_is_unknown_and_fields_are_capped() {
        let (store, dir) = store("caps").await;
        let long = "r".repeat(60);
        store.record("", "", "", &long, "").await.unwrap();
        let row = &store.summary().await.unwrap()["recent"][0];
        assert_eq!(row["reason"], json!("unknown"));
        assert_eq!(row["title"].as_str().unwrap().chars().count(), 60);
        assert_eq!(row["artist"], json!(""));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn most_common_breaks_ties_by_first_seen() {
        let pairs = most_common(vec![
            "b".to_string(),
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
        ]);
        assert_eq!(
            pairs,
            vec![
                ("b".to_string(), 2),
                ("a".to_string(), 1),
                ("c".to_string(), 1),
            ]
        );
    }
}
