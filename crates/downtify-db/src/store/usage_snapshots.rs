//! The library's size once a day (DATA-01).
//!
//! The Rust home of the `UsageSnapshots` store in
//! `downtify/library/usage.py`. The hourly reading keeps one row per day (the
//! last reading of the day wins), so the usage page can say how the library
//! grew without re-walking it. [`UsageSnapshots::since`] answers the rows from
//! a day on, **plus** the last one before it (which still stands for that day),
//! oldest first — the shape `usage::growth` reads.
//!
//! The table lives in the `library` store group (`downtify_library.db`).

use chrono::{DateTime, Utc};
use serde_json::{Value as Json, json};

use crate::backend::Backend;
use crate::conn::Value;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;

/// SQLite schema for the usage snapshots (library group).
pub const SQLITE_USAGE_SNAPSHOTS_DDL: &str = "
CREATE TABLE IF NOT EXISTS library_usage_snapshots (
    day TEXT PRIMARY KEY,
    taken_at TEXT NOT NULL,
    files INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0,
    working_files INTEGER NOT NULL DEFAULT 0,
    working_bytes INTEGER NOT NULL DEFAULT 0,
    detail_json TEXT NOT NULL DEFAULT '{}'
);
";

/// The library's size once a day (the last reading of the day wins).
#[derive(Clone)]
pub struct UsageSnapshots {
    db: Db,
}

impl UsageSnapshots {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        UsageSnapshots { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_USAGE_SNAPSHOTS_DDL).await?;
        }
        Ok(())
    }

    /// Keep *snapshot* as this day's reading, replacing an earlier one.
    pub async fn record(&self, snapshot: &Json, now: DateTime<Utc>) -> Result<()> {
        let detail = json!({
            "by_provider": snapshot.get("by_provider").cloned().unwrap_or_else(|| json!([])),
            "by_location": snapshot.get("by_location").cloned().unwrap_or_else(|| json!([])),
        });
        self.conn()
            .await?
            .execute(
                "INSERT INTO library_usage_snapshots \
                 (day, taken_at, files, bytes, working_files, working_bytes, detail_json) \
                 VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(day) DO UPDATE SET \
                 taken_at = excluded.taken_at, \
                 files = excluded.files, \
                 bytes = excluded.bytes, \
                 working_files = excluded.working_files, \
                 working_bytes = excluded.working_bytes, \
                 detail_json = excluded.detail_json",
                &[
                    Value::text(now.date_naive().format("%Y-%m-%d").to_string()),
                    Value::text(now.to_rfc3339()),
                    Value::int(int_or(snapshot, "files")),
                    Value::int(int_or(snapshot, "bytes")),
                    Value::int(int_or(snapshot, "working_files")),
                    Value::int(int_or(snapshot, "working_bytes")),
                    Value::text(detail.to_string()),
                ],
            )
            .await?;
        Ok(())
    }

    /// Snapshots from *day* (`YYYY-MM-DD`) on, oldest first — plus the last one
    /// before it, which still stands for that day.
    pub async fn since(&self, day: &str) -> Result<Vec<Json>> {
        const COLUMNS: &str = "SELECT day, files, bytes, working_files, working_bytes \
                               FROM library_usage_snapshots";
        let conn = self.conn().await?;
        let before = conn
            .fetch_optional(
                &format!("{COLUMNS} WHERE day < ? ORDER BY day DESC LIMIT 1"),
                &[Value::text(day)],
            )
            .await?;
        let rows = conn
            .fetch_all(
                &format!("{COLUMNS} WHERE day >= ? ORDER BY day"),
                &[Value::text(day)],
            )
            .await?;
        let mut out = Vec::new();
        if let Some(row) = before {
            out.push(row_to_json(&row)?);
        }
        for row in &rows {
            out.push(row_to_json(row)?);
        }
        Ok(out)
    }
}

/// `int(value or 0)` for a snapshot field.
fn int_or(snapshot: &Json, key: &str) -> i64 {
    match snapshot.get(key) {
        Some(Json::Number(number)) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

/// `{day, files, bytes, working_files, working_bytes}` from a row.
fn row_to_json(row: &crate::conn::AnyRow) -> Result<Json> {
    Ok(json!({
        "day": row.text("day")?,
        "files": row.i64("files")?,
        "bytes": row.i64("bytes")?,
        "working_files": row.i64("working_files")?,
        "working_bytes": row.i64("working_bytes")?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;
    use chrono::TimeZone;

    async fn store(tag: &str) -> (UsageSnapshots, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-usage-snapshots-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = UsageSnapshots::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    fn at(year: i32, month: u32, day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, 12, 0, 0).unwrap()
    }

    async fn record(store: &UsageSnapshots, day: u32, files: i64) {
        let snapshot =
            json!({"files": files, "bytes": files * 10, "working_files": 0, "working_bytes": 0});
        store.record(&snapshot, at(2026, 10, day)).await.unwrap();
    }

    #[tokio::test]
    async fn keeping_one_reading_a_day() {
        let (store, dir) = store("day").await;
        record(&store, 18, 10).await;
        record(&store, 25, 20).await;
        record(&store, 27, 40).await;
        // The last reading of a day wins.
        record(&store, 27, 45).await;

        let rows = store.since("2026-10-20").await.unwrap();
        let days: Vec<(String, i64)> = rows
            .iter()
            .map(|row| {
                (
                    row["day"].as_str().unwrap().to_string(),
                    row["files"].as_i64().unwrap(),
                )
            })
            .collect();
        // The row before the window (the 18th) leads, then the ones inside it.
        assert_eq!(
            days,
            vec![
                ("2026-10-18".to_string(), 10),
                ("2026-10-25".to_string(), 20),
                ("2026-10-27".to_string(), 45),
            ]
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_stored_detail_keeps_the_breakdown() {
        let (store, dir) = store("detail").await;
        let snapshot = json!({
            "files": 1, "bytes": 2, "working_files": 3, "working_bytes": 4,
            "by_provider": [{"id": "youtube", "files": 1, "bytes": 2}],
            "by_location": [{"id": "downloads", "files": 1, "bytes": 2}],
        });
        store.record(&snapshot, at(2026, 10, 27)).await.unwrap();
        let row = store
            .conn()
            .await
            .unwrap()
            .fetch_optional(
                "SELECT detail_json FROM library_usage_snapshots WHERE day = ?",
                &[Value::text("2026-10-27")],
            )
            .await
            .unwrap()
            .unwrap();
        let detail: Json = serde_json::from_str(&row.text("detail_json").unwrap()).unwrap();
        assert_eq!(detail["by_provider"][0]["id"], "youtube");
        assert_eq!(detail["by_location"][0]["id"], "downloads");

        let _ = std::fs::remove_dir_all(dir);
    }
}
