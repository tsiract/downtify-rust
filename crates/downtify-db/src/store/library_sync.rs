//! The library as a client syncs it (DATA-01-10): stable track ids and a
//! change feed.
//!
//! This is the Rust home of `downtify/library/sync.py`'s stateful half — the
//! `sync_tracks` / `sync_meta` tables in the `library` store group. Each track
//! keeps a **track id** of its own (`t…`) so a phone recognises it across time
//! (files move when the output template or folder layout changes); a single
//! sequence number drives the incremental feed a client reads with its last
//! cursor.
//!
//! The store is deliberately **purely mechanical**: it never looks at a tag or
//! a file. The caller (the library layer) hands it the fields it reconciles on
//! — the file path, the content key, the tag key, the row hash and the row as
//! JSON — and reads back ids and rows. `grouping_keys` / `public_row`, which
//! turn a `Entry` into those fields, live in the library crate because they
//! need the catalogue rules.
//!
//! The `library_trash` table is guarded with `table_exists` exactly as
//! `sync.py` does: a song sitting in the recoverable trash keeps its id — and
//! its row — reserved, a restored id whose file is back is put back live, and
//! the tombstone purge never forgets an id the trash still holds. The
//! audio-replacement aliases remain unported (their tables are absent), so that
//! branch stays out. Writes are sequential statements under one in-process lock
//! (this server is single-process; `Conn` exposes no explicit transaction).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::backend::Backend;
use crate::conn::{Conn, Value as SqlValue};
use crate::crypto::{hex, random_bytes};
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// How long a removed track's id is kept for clients to hear about it
/// (`TOMBSTONE_DAYS`).
pub const TOMBSTONE_DAYS: i64 = 90;

/// SQLite schema for the sync feed (library group).
pub const SQLITE_LIBRARY_SYNC_DDL: &str = "
CREATE TABLE IF NOT EXISTS sync_tracks (
    track_id TEXT PRIMARY KEY,
    path TEXT,
    content_key TEXT NOT NULL DEFAULT '',
    tag_key TEXT NOT NULL DEFAULT '',
    row_json TEXT NOT NULL DEFAULT '{}',
    row_hash TEXT NOT NULL DEFAULT '',
    seq INTEGER NOT NULL,
    deleted_at TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_sync_tracks_path
    ON sync_tracks (path) WHERE path IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_sync_tracks_seq ON sync_tracks (seq);
CREATE TABLE IF NOT EXISTS sync_meta (
    key TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);
";

/// One row handed to [`LibrarySync::refresh`]: the fields the store reconciles
/// on, already computed by the caller from a listing [`Entry`].
///
/// [`Entry`]: downtify_library::catalog::Entry
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncInput {
    /// The stored file path (`Entry.file`).
    pub file: String,
    /// The content key (name + size), empty when unknown.
    pub content_key: String,
    /// The tag key (title/artist/album/length), empty when there is no title.
    pub tag_key: String,
    /// The row hash that tells a change from a no-op.
    pub row_hash: String,
    /// The row as JSON (the `public_row` shape).
    pub row_json: String,
}

/// One live track read back from the feed.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncTrack {
    /// The stable track id (`t…`).
    pub id: String,
    /// The stored row (an object), without the `id`.
    pub row: Value,
}

impl SyncTrack {
    /// The row with its `id` merged in, the shape `changes` reports
    /// (`{'id': track_id, **row_json}`).
    pub fn as_value(&self) -> Value {
        let mut object = match self.row.clone() {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        object.insert("id".into(), Value::String(self.id.clone()));
        Value::Object(object)
    }
}

/// The answer of [`LibrarySync::changes`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeSet {
    /// The current cursor.
    pub cursor: i64,
    /// `true` for a full sync (the client replaces what it has).
    pub full: bool,
    /// The live tracks after the cursor.
    pub tracks: Vec<SyncTrack>,
    /// The ids removed after the cursor.
    pub deleted: Vec<String>,
}

/// Stable track ids and the change feed, in `downtify_library.db`.
#[derive(Clone)]
pub struct LibrarySync {
    db: Db,
    /// Serialises writers in this process so seq numbers never interleave.
    writes: Arc<tokio::sync::Mutex<()>>,
}

impl LibrarySync {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        LibrarySync {
            db,
            writes: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_LIBRARY_SYNC_DDL).await?;
        }
        Ok(())
    }

    /// Bring the ids and the feed in line with `entries` (the whole library as
    /// it is now). Returns the current cursor.
    pub async fn refresh(&self, entries: &[SyncInput]) -> Result<i64> {
        self.refresh_at(entries, Utc::now()).await
    }

    /// [`refresh`](Self::refresh) with an explicit "now" (tombstone dating).
    async fn refresh_at(&self, entries: &[SyncInput], now: DateTime<Utc>) -> Result<i64> {
        let _guard = self.writes.lock().await;
        let conn = self.conn().await?;

        // The rows as they are now, first occurrence position, last value wins
        // (Python's `rows[row['file']] = row`).
        let mut ordered: Vec<&SyncInput> = Vec::new();
        let mut positions: BTreeMap<&str, usize> = BTreeMap::new();
        for entry in entries {
            if entry.file.is_empty() {
                continue;
            }
            match positions.get(entry.file.as_str()) {
                Some(&position) => ordered[position] = entry,
                None => {
                    positions.insert(entry.file.as_str(), ordered.len());
                    ordered.push(entry);
                }
            }
        }

        let mut seq = allocate(&conn, 0).await?;

        // A song in the recoverable trash keeps its sync id reserved while it
        // can still be restored; a restored id whose file is back is put live
        // again (`sync.py`).
        let (reserved, restored) = reserved_and_restored(&conn).await?;

        // The live rows we already know, by path.
        let live_rows = conn
            .fetch_all(
                "SELECT track_id, path, content_key, tag_key, row_hash, deleted_at \
                 FROM sync_tracks WHERE deleted_at IS NULL",
                &[],
            )
            .await?;
        let mut live: BTreeMap<String, LiveRow> = BTreeMap::new();
        for row in live_rows {
            let path = row.opt_text("path")?.unwrap_or_default();
            live.insert(
                path,
                LiveRow {
                    track_id: row.text("track_id")?,
                    content_key: row.text("content_key")?,
                    tag_key: row.text("tag_key")?,
                    row_hash: row.text("row_hash")?,
                    deleted_at: row.opt_text("deleted_at")?,
                },
            );
        }

        // A restored id whose file is back becomes live again, so the loop
        // below clears its tombstone instead of re-inserting it (`sync.py`).
        if !restored.is_empty() {
            let deleted_rows = conn
                .fetch_all(
                    "SELECT track_id, path, content_key, tag_key, row_hash, \
                     deleted_at FROM sync_tracks \
                     WHERE deleted_at IS NOT NULL AND path IS NOT NULL",
                    &[],
                )
                .await?;
            for row in deleted_rows {
                let track_id = row.text("track_id")?;
                let path = row.opt_text("path")?.unwrap_or_default();
                if restored.contains(&track_id) && positions.contains_key(path.as_str()) {
                    live.insert(
                        path,
                        LiveRow {
                            track_id,
                            content_key: row.text("content_key")?,
                            tag_key: row.text("tag_key")?,
                            row_hash: row.text("row_hash")?,
                            deleted_at: row.opt_text("deleted_at")?,
                        },
                    );
                }
            }
        }

        // What vanished since last time, indexed to recognise a move.
        let mut vanished: BTreeMap<String, LiveRow> = live
            .iter()
            .filter(|(path, _)| !positions.contains_key(path.as_str()))
            .map(|(path, row)| (path.clone(), row.clone()))
            .collect();
        let mut by_content: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut by_tags: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (path, row) in &vanished {
            if !row.content_key.is_empty() {
                by_content
                    .entry(row.content_key.clone())
                    .or_default()
                    .push(path.clone());
            }
            if !row.tag_key.is_empty() {
                by_tags
                    .entry(row.tag_key.clone())
                    .or_default()
                    .push(path.clone());
            }
        }

        for entry in &ordered {
            let path = entry.file.as_str();
            if let Some(known) = live.get(path) {
                if known.row_hash == entry.row_hash && known.deleted_at.is_none() {
                    continue;
                }
                seq += 1;
                conn.execute(
                    "UPDATE sync_tracks SET content_key = ?, tag_key = ?, \
                     row_json = ?, row_hash = ?, seq = ?, deleted_at = NULL \
                     WHERE track_id = ?",
                    &[
                        SqlValue::text(&entry.content_key),
                        SqlValue::text(&entry.tag_key),
                        SqlValue::text(&entry.row_json),
                        SqlValue::text(&entry.row_hash),
                        SqlValue::int(seq),
                        SqlValue::text(&known.track_id),
                    ],
                )
                .await?;
                continue;
            }
            let old_path = claim(&by_content, &entry.content_key, &vanished)
                .or_else(|| claim(&by_tags, &entry.tag_key, &vanished));
            seq += 1;
            if let Some(old_path) = old_path {
                if let Some(moved) = vanished.remove(&old_path) {
                    conn.execute(
                        "UPDATE sync_tracks SET path = ?, content_key = ?, \
                         tag_key = ?, row_json = ?, row_hash = ?, seq = ? \
                         WHERE track_id = ?",
                        &[
                            SqlValue::text(path),
                            SqlValue::text(&entry.content_key),
                            SqlValue::text(&entry.tag_key),
                            SqlValue::text(&entry.row_json),
                            SqlValue::text(&entry.row_hash),
                            SqlValue::int(seq),
                            SqlValue::text(&moved.track_id),
                        ],
                    )
                    .await?;
                }
                continue;
            }
            conn.execute(
                "INSERT INTO sync_tracks (track_id, path, content_key, tag_key, \
                 row_json, row_hash, seq) VALUES (?, ?, ?, ?, ?, ?, ?)",
                &[
                    SqlValue::text(new_track_id()),
                    SqlValue::text(path),
                    SqlValue::text(&entry.content_key),
                    SqlValue::text(&entry.tag_key),
                    SqlValue::text(&entry.row_json),
                    SqlValue::text(&entry.row_hash),
                    SqlValue::int(seq),
                ],
            )
            .await?;
        }

        for gone in vanished.values() {
            seq += 1;
            // A reserved id (its song is in the trash) keeps its path and row,
            // only the tombstone date moves: the phone still shows it while it
            // can be restored (`sync.py`).
            if reserved.contains(&gone.track_id) {
                conn.execute(
                    "UPDATE sync_tracks SET deleted_at = ?, seq = ? WHERE track_id = ?",
                    &[
                        SqlValue::text(time::format_iso(now)),
                        SqlValue::int(seq),
                        SqlValue::text(&gone.track_id),
                    ],
                )
                .await?;
                continue;
            }
            conn.execute(
                "UPDATE sync_tracks SET path = NULL, deleted_at = ?, seq = ?, \
                 row_json = '{}' WHERE track_id = ?",
                &[
                    SqlValue::text(time::format_iso(now)),
                    SqlValue::int(seq),
                    SqlValue::text(&gone.track_id),
                ],
            )
            .await?;
        }

        purge(&conn, now).await?;
        set_meta(&conn, "seq", seq).await?;
        Ok(seq)
    }

    /// Poke a live row so the next feed carries it, without changing it.
    /// Returns whether a row was poked.
    pub async fn touch(&self, path: &str) -> Result<bool> {
        if path.is_empty() {
            return Ok(false);
        }
        let _guard = self.writes.lock().await;
        let conn = self.conn().await?;
        let mut seq = allocate(&conn, 1).await?;
        let affected = conn
            .execute(
                "UPDATE sync_tracks SET seq = ? WHERE path = ? \
                 AND deleted_at IS NULL",
                &[SqlValue::int(seq), SqlValue::text(path)],
            )
            .await?;
        if affected == 0 {
            // Nothing to stamp: hand the number back.
            seq -= 1;
            set_meta(&conn, "seq", seq).await?;
            return Ok(false);
        }
        Ok(true)
    }

    /// Poke every live row so the next feed re-emits the library. Returns how
    /// many rows were poked.
    pub async fn touch_all(&self) -> Result<u64> {
        let _guard = self.writes.lock().await;
        let conn = self.conn().await?;
        let mut seq = allocate(&conn, 1).await?;
        let affected = conn
            .execute(
                "UPDATE sync_tracks SET seq = ? WHERE deleted_at IS NULL",
                &[SqlValue::int(seq)],
            )
            .await?;
        if affected == 0 {
            seq -= 1;
            set_meta(&conn, "seq", seq).await?;
            return Ok(0);
        }
        Ok(affected)
    }

    /// The current cursor.
    pub async fn cursor(&self) -> Result<i64> {
        let conn = self.conn().await?;
        meta(&conn, "seq").await
    }

    /// `{cursor, full, tracks, deleted}` after `since`.
    ///
    /// `full` is `true` for `since == 0` (or older than what's remembered);
    /// `allowed_keys` keeps only a non-admin's own rows (by content key), and a
    /// live row outside it joins `deleted` on incremental syncs.
    pub async fn changes(
        &self,
        since: i64,
        allowed_keys: Option<&std::collections::HashSet<String>>,
    ) -> Result<ChangeSet> {
        let conn = self.conn().await?;
        let cursor = meta(&conn, "seq").await?;
        let floor = meta(&conn, "floor").await?;
        let full = since <= 0 || since < floor || since > cursor;
        let (live, mut deleted) = if full {
            let rows = conn
                .fetch_all(
                    "SELECT track_id, content_key, row_json FROM sync_tracks \
                     WHERE deleted_at IS NULL ORDER BY path",
                    &[],
                )
                .await?;
            (rows, Vec::new())
        } else {
            let rows = conn
                .fetch_all(
                    "SELECT track_id, content_key, row_json FROM sync_tracks \
                     WHERE deleted_at IS NULL AND seq > ? ORDER BY seq",
                    &[SqlValue::int(since)],
                )
                .await?;
            let gone = conn
                .fetch_all(
                    "SELECT track_id FROM sync_tracks \
                     WHERE deleted_at IS NOT NULL AND seq > ? ORDER BY seq",
                    &[SqlValue::int(since)],
                )
                .await?;
            let mut deleted = Vec::new();
            for row in gone {
                deleted.push(row.text("track_id")?);
            }
            (rows, deleted)
        };
        let mut tracks: Vec<SyncTrack> = Vec::new();
        for row in live {
            let key = row.text("content_key")?;
            let track_id = row.text("track_id")?;
            let allowed = allowed_keys.map(|keys| keys.contains(&key)).unwrap_or(true);
            if allowed {
                let parsed: Value =
                    serde_json::from_str(&row.text("row_json")?).unwrap_or(Value::Null);
                tracks.push(SyncTrack {
                    id: track_id,
                    row: parsed,
                });
            } else if !full {
                deleted.push(track_id);
            }
        }
        Ok(ChangeSet {
            cursor,
            full,
            tracks,
            deleted,
        })
    }

    /// The live path of a track id, or `None`.
    pub async fn path_for(&self, track_id: &str) -> Result<Option<String>> {
        let conn = self.conn().await?;
        let row = conn
            .fetch_optional(
                "SELECT path FROM sync_tracks WHERE track_id = ? \
                 AND deleted_at IS NULL",
                &[SqlValue::text(track_id)],
            )
            .await?;
        Ok(row.map(|row| row.opt_text("path")).transpose()?.flatten())
    }

    /// The live row of a track id, with its `id`, or `None`.
    pub async fn row_for(&self, track_id: &str) -> Result<Option<SyncTrack>> {
        let conn = self.conn().await?;
        let row = conn
            .fetch_optional(
                "SELECT track_id, row_json FROM sync_tracks \
                 WHERE track_id = ? AND deleted_at IS NULL",
                &[SqlValue::text(track_id)],
            )
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(SyncTrack {
            id: row.text("track_id")?,
            row: serde_json::from_str(&row.text("row_json")?).unwrap_or(Value::Null),
        }))
    }

    /// Resolve many live ids in one go. Missing and deleted ids are omitted.
    pub async fn rows_for(&self, track_ids: &[String]) -> Result<BTreeMap<String, SyncTrack>> {
        let mut wanted: Vec<String> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for id in track_ids {
            if seen.insert(id.clone()) {
                wanted.push(id.clone());
            }
        }
        let mut found: BTreeMap<String, SyncTrack> = BTreeMap::new();
        let conn = self.conn().await?;
        for chunk in wanted.chunks(400) {
            let marks = marks(chunk.len());
            let mut args: Vec<SqlValue> = Vec::with_capacity(chunk.len());
            for id in chunk {
                args.push(SqlValue::text(id));
            }
            let sql = format!(
                "SELECT track_id, row_json FROM sync_tracks \
                 WHERE deleted_at IS NULL AND track_id IN ({marks})"
            );
            for row in conn.fetch_all(&sql, &args).await? {
                let id = row.text("track_id")?;
                let parsed: Value =
                    serde_json::from_str(&row.text("row_json")?).unwrap_or(Value::Null);
                found.insert(id.clone(), SyncTrack { id, row: parsed });
            }
        }
        Ok(found)
    }

    /// `{path: track_id}` for the paths that are known.
    pub async fn ids_for_paths(&self, paths: &[String]) -> Result<BTreeMap<String, String>> {
        let wanted: Vec<&String> = paths.iter().filter(|path| !path.is_empty()).collect();
        let mut found: BTreeMap<String, String> = BTreeMap::new();
        let conn = self.conn().await?;
        for chunk in wanted.chunks(500) {
            let marks = marks(chunk.len());
            let mut args: Vec<SqlValue> = Vec::with_capacity(chunk.len());
            for path in chunk {
                args.push(SqlValue::text((*path).as_str()));
            }
            let sql = format!(
                "SELECT track_id, path FROM sync_tracks \
                 WHERE deleted_at IS NULL AND path IN ({marks})"
            );
            for row in conn.fetch_all(&sql, &args).await? {
                found.insert(row.text("path")?, row.text("track_id")?);
            }
        }
        Ok(found)
    }
}

/// The tracked columns of a live row.
#[derive(Debug, Clone)]
struct LiveRow {
    track_id: String,
    content_key: String,
    tag_key: String,
    row_hash: String,
    deleted_at: Option<String>,
}

/// `?` placeholders for `count` bound values.
fn marks(count: usize) -> String {
    let mut out = String::with_capacity(count * 2);
    for index in 0..count {
        if index > 0 {
            out.push(',');
        }
        out.push('?');
    }
    out
}

/// A one-vanished-path claim for a move: the single live vanished path under
/// `key`, or `None`.
fn claim(
    index: &BTreeMap<String, Vec<String>>,
    key: &str,
    vanished: &BTreeMap<String, LiveRow>,
) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let paths = index.get(key)?;
    let alive: Vec<&String> = paths
        .iter()
        .filter(|path| vanished.contains_key(path.as_str()))
        .collect();
    if alive.len() == 1 {
        Some(alive[0].clone())
    } else {
        None
    }
}

/// `'t'` + 8 random bytes as hex (`new_track_id`).
fn new_track_id() -> String {
    format!("t{}", hex(&random_bytes(8)))
}

/// A `sync_meta` value (0 when unset).
async fn meta(conn: &Conn, key: &str) -> Result<i64> {
    let row = conn
        .fetch_optional(
            "SELECT value FROM sync_meta WHERE key = ?",
            &[SqlValue::text(key)],
        )
        .await?;
    Ok(row.map(|row| row.i64("value")).transpose()?.unwrap_or(0))
}

/// Upsert a `sync_meta` value.
async fn set_meta(conn: &Conn, key: &str, value: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_meta (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        &[SqlValue::text(key), SqlValue::int(value)],
    )
    .await?;
    Ok(())
}

/// Reserve `count` seq numbers and return the last one.
///
/// The Python takes a row lock on `sync_meta.seq` on PostgreSQL; here the
/// store's in-process write lock already serialises writers.
async fn allocate(conn: &Conn, count: i64) -> Result<i64> {
    let last = meta(conn, "seq").await? + count;
    set_meta(conn, "seq", last).await?;
    Ok(last)
}

/// Forget removed tracks older than [`TOMBSTONE_DAYS`]; a client whose cursor
/// predates them then needs a full sync.
async fn purge(conn: &Conn, now: DateTime<Utc>) -> Result<()> {
    let cutoff = time::format_iso(now - chrono::Duration::days(TOMBSTONE_DAYS));
    // An id the trash still holds is never forgotten (`sync.py`).
    let protected = if conn.table_exists("library_trash").await? {
        " AND track_id NOT IN (SELECT track_id FROM library_trash \
         WHERE state NOT IN ('preview','restored','purged'))"
    } else {
        ""
    };
    let row = conn
        .fetch_optional(
            &format!(
                "SELECT MAX(seq) AS seq FROM sync_tracks \
                 WHERE deleted_at IS NOT NULL AND deleted_at < ?{protected}"
            ),
            &[SqlValue::text(&cutoff)],
        )
        .await?;
    let Some(max_seq) = row.map(|row| row.opt_i64("seq")).transpose()?.flatten() else {
        return Ok(());
    };
    conn.execute(
        &format!(
            "DELETE FROM sync_tracks WHERE deleted_at IS NOT NULL \
             AND deleted_at < ?{protected}"
        ),
        &[SqlValue::text(&cutoff)],
    )
    .await?;
    let floor = meta(conn, "floor").await?.max(max_seq);
    set_meta(conn, "floor", floor).await?;
    Ok(())
}

/// The ids the recoverable trash holds, and the restored ids whose file is
/// back (`sync.py`).
///
/// `reserved` is every id the trash knows outside its `preview`/`restored`
/// states; `restored` is every id whose song is back (its state is `restored`,
/// or its blocking flag was cleared). Both are empty while there is no trash
/// table.
async fn reserved_and_restored(conn: &Conn) -> Result<(HashSet<String>, HashSet<String>)> {
    if !conn.table_exists("library_trash").await? {
        return Ok((HashSet::new(), HashSet::new()));
    }
    let mut reserved = HashSet::new();
    for row in conn
        .fetch_all(
            "SELECT track_id FROM library_trash \
             WHERE state NOT IN ('preview','restored') AND track_id<>''",
            &[],
        )
        .await?
    {
        reserved.insert(row.text("track_id")?);
    }
    let mut restored = HashSet::new();
    for row in conn
        .fetch_all(
            "SELECT track_id FROM library_trash \
             WHERE (state='restored' OR blocked=0) AND track_id<>''",
            &[],
        )
        .await?
    {
        restored.insert(row.text("track_id")?);
    }
    Ok((reserved, restored))
}

/// The `Duration` type is re-exported so callers building a store in tests do
/// not need `chrono` directly.
#[doc(hidden)]
pub const _TOMBSTONE_WINDOW: Duration = Duration::from_secs(TOMBSTONE_DAYS as u64 * 86_400);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    async fn store(tag: &str) -> (LibrarySync, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("downtify-sync-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = LibrarySync::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    fn input(file: &str, content_key: &str, tag_key: &str, row: Value) -> SyncInput {
        let row_json = serde_json::to_string(&row).unwrap();
        SyncInput {
            file: file.into(),
            content_key: content_key.into(),
            tag_key: tag_key.into(),
            row_hash: crate::crypto::sha256_hex(&row_json),
            row_json,
        }
    }

    fn row(file: &str, title: &str, size: i64) -> Value {
        serde_json::json!({"file": file, "title": title, "size": size})
    }

    #[tokio::test]
    async fn a_new_track_gets_an_id_and_the_cursor_advances() {
        let (store, dir) = store("new").await;
        assert_eq!(store.cursor().await.unwrap(), 0);
        let cursor = store
            .refresh(&[input("a.mp3", "k1", "t1", row("a.mp3", "A", 10))])
            .await
            .unwrap();
        assert_eq!(cursor, 1);

        let change = store.changes(0, None).await.unwrap();
        assert!(change.full);
        assert_eq!(change.cursor, 1);
        assert_eq!(change.tracks.len(), 1);
        assert!(change.tracks[0].id.starts_with('t'));
        assert_eq!(change.tracks[0].as_value()["title"], "A");
        assert!(change.deleted.is_empty());

        // A re-scan with the same row is a no-op.
        let again = store
            .refresh(&[input("a.mp3", "k1", "t1", row("a.mp3", "A", 10))])
            .await
            .unwrap();
        assert_eq!(again, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_moved_file_keeps_its_id() {
        let (store, dir) = store("move").await;
        store
            .refresh(&[input("old.mp3", "k1", "t1", row("old.mp3", "A", 10))])
            .await
            .unwrap();
        let first = store.changes(0, None).await.unwrap().tracks[0].id.clone();

        // The same content key at a new path is a move, not a new track.
        store
            .refresh(&[input("new.mp3", "k1", "t1", row("new.mp3", "A", 10))])
            .await
            .unwrap();
        let after = store.changes(0, None).await.unwrap();
        assert_eq!(after.tracks.len(), 1);
        assert_eq!(after.tracks[0].id, first);
        assert_eq!(after.tracks[0].as_value()["file"], "new.mp3");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_removed_file_is_a_tombstone() {
        let (store, dir) = store("gone").await;
        store
            .refresh(&[input("a.mp3", "k1", "t1", row("a.mp3", "A", 10))])
            .await
            .unwrap();
        let cursor = store.cursor().await.unwrap();
        store.refresh(&[]).await.unwrap();

        let change = store.changes(cursor, None).await.unwrap();
        assert!(!change.full);
        assert!(change.tracks.is_empty());
        assert_eq!(change.deleted.len(), 1);
        // A full sync no longer lists it.
        let full = store.changes(0, None).await.unwrap();
        assert!(full.tracks.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn allowed_keys_narrow_the_feed() {
        let (store, dir) = store("allowed").await;
        store
            .refresh(&[
                input("a.mp3", "keep", "t1", row("a.mp3", "A", 10)),
                input("b.mp3", "drop", "t2", row("b.mp3", "B", 20)),
            ])
            .await
            .unwrap();
        let allowed: std::collections::HashSet<String> = ["keep".to_string()].into_iter().collect();
        let change = store.changes(0, Some(&allowed)).await.unwrap();
        assert_eq!(change.tracks.len(), 1);
        assert_eq!(change.tracks[0].as_value()["title"], "A");

        // Incrementally, a track outside the set is reported deleted.
        let cursor = store.cursor().await.unwrap();
        store
            .refresh(&[input("a.mp3", "keep", "t1", row("a.mp3", "A", 11))])
            .await
            .unwrap();
        let inc = store.changes(cursor, Some(&allowed)).await.unwrap();
        assert_eq!(inc.tracks.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn lookups_resolve_ids_and_paths() {
        let (store, dir) = store("lookup").await;
        store
            .refresh(&[input("a.mp3", "k1", "t1", row("a.mp3", "A", 10))])
            .await
            .unwrap();
        let id = store.changes(0, None).await.unwrap().tracks[0].id.clone();

        assert_eq!(store.path_for(&id).await.unwrap().as_deref(), Some("a.mp3"));
        assert_eq!(
            store.row_for(&id).await.unwrap().unwrap().as_value()["title"],
            "A"
        );
        let rows = store
            .rows_for(&[id.clone(), "missing".into()])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let ids = store
            .ids_for_paths(&["a.mp3".into(), "nope".into()])
            .await
            .unwrap();
        assert_eq!(ids.get("a.mp3"), Some(&id));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn touch_pokes_a_live_row_only() {
        let (store, dir) = store("touch").await;
        assert!(!store.touch("missing.mp3").await.unwrap());
        store
            .refresh(&[input("a.mp3", "k1", "t1", row("a.mp3", "A", 10))])
            .await
            .unwrap();
        let before = store.cursor().await.unwrap();
        assert!(store.touch("a.mp3").await.unwrap());
        assert_eq!(store.cursor().await.unwrap(), before + 1);
        assert_eq!(store.touch_all().await.unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
