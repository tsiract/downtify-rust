//! The per-file library metadata cache (`DATA-01`, `RG-STEP-06`).
//!
//! Reading a file's tags is slow (disk seeks, NAS round-trips), so the `/list`
//! rows a client sees are cached here — keyed by the **content key** (the
//! basename and size), not the path, so a move or folder rename never
//! invalidates the row. A row is served only when the file's mtime and size
//! still match **and** it was written by this [`META_VERSION`]; anything else
//! is re-read from disk and stored. Ports `downtify/library/metadata_cache.py`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use downtify_core::paths::locate_library_file;
use downtify_db::dialect;
use downtify_db::time::now_iso;
use downtify_db::{AnyRow, Backend, Conn, Db, StoreGroup, Value};

use crate::cache_keys::{file_content_key, file_content_key_from_name_and_size};
use crate::catalog::Entry;
use crate::error::{LibraryError, Result};
use crate::metadata::library_entry_for_file;

/// Bumped whenever a row gains a tag-derived field; older rows are treated as
/// stale and re-read once. `9` adds the ISRC (songs are matched by it first).
pub const META_VERSION: i64 = 9;

/// How many values go into one `IN (…)` lookup.
const CHUNK: usize = 400;

/// Columns added after the table was first created, with their SQL type.
const ADDED_COLUMNS: [(&str, &str); 17] = [
    ("has_cover", "INTEGER NOT NULL DEFAULT 0"),
    ("cover_px", "INTEGER NOT NULL DEFAULT 0"),
    ("album_artist", "TEXT NOT NULL DEFAULT ''"),
    ("track_number", "INTEGER NOT NULL DEFAULT 0"),
    ("year", "TEXT NOT NULL DEFAULT ''"),
    ("release_date", "TEXT NOT NULL DEFAULT ''"),
    ("duration", "REAL NOT NULL DEFAULT 0"),
    ("meta_version", "INTEGER NOT NULL DEFAULT 1"),
    ("codec", "TEXT NOT NULL DEFAULT ''"),
    ("bitrate", "INTEGER NOT NULL DEFAULT 0"),
    ("sample_rate", "INTEGER NOT NULL DEFAULT 0"),
    ("channels", "INTEGER NOT NULL DEFAULT 0"),
    ("genre", "TEXT NOT NULL DEFAULT ''"),
    ("explicit", "INTEGER NOT NULL DEFAULT 0"),
    ("artists", "TEXT NOT NULL DEFAULT '[]'"),
    ("compilation", "INTEGER NOT NULL DEFAULT 0"),
    ("isrc", "TEXT NOT NULL DEFAULT ''"),
];

/// The columns a listing row is read back with.
const ROW_COLUMNS: &str = "content_key, filename, file_mtime_ns, file_size, title, artist, \
    album, has_cover, cover_px, album_artist, track_number, year, release_date, \
    duration, meta_version, codec, bitrate, sample_rate, channels, \
    genre, explicit, artists, compilation, isrc";

/// SQLite schema for the cache.
pub const SQLITE_DDL: &str = "
CREATE TABLE IF NOT EXISTS library_metadata (
    content_key TEXT PRIMARY KEY,
    filename TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',
    album TEXT NOT NULL DEFAULT '',
    has_cover INTEGER NOT NULL DEFAULT 0,
    cover_px INTEGER NOT NULL DEFAULT 0,
    album_artist TEXT NOT NULL DEFAULT '',
    track_number INTEGER NOT NULL DEFAULT 0,
    year TEXT NOT NULL DEFAULT '',
    release_date TEXT NOT NULL DEFAULT '',
    duration REAL NOT NULL DEFAULT 0,
    meta_version INTEGER NOT NULL DEFAULT 1,
    codec TEXT NOT NULL DEFAULT '',
    bitrate INTEGER NOT NULL DEFAULT 0,
    sample_rate INTEGER NOT NULL DEFAULT 0,
    channels INTEGER NOT NULL DEFAULT 0,
    genre TEXT NOT NULL DEFAULT '',
    explicit INTEGER NOT NULL DEFAULT 0,
    artists TEXT NOT NULL DEFAULT '[]',
    compilation INTEGER NOT NULL DEFAULT 0,
    isrc TEXT NOT NULL DEFAULT '',
    file_mtime_ns INTEGER NOT NULL,
    file_size INTEGER NOT NULL,
    cached_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_library_metadata_filename
    ON library_metadata (filename);
";

/// The upsert that stores one row (keyed by the content key).
const UPSERT: &str = "INSERT INTO library_metadata (\
content_key, filename, title, artist, album, has_cover, cover_px, album_artist, \
track_number, year, release_date, duration, meta_version, codec, bitrate, \
sample_rate, channels, genre, explicit, artists, compilation, isrc, \
file_mtime_ns, file_size, cached_at) \
VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
ON CONFLICT(content_key) DO UPDATE SET \
filename=excluded.filename, title=excluded.title, artist=excluded.artist, \
album=excluded.album, has_cover=excluded.has_cover, cover_px=excluded.cover_px, \
album_artist=excluded.album_artist, track_number=excluded.track_number, \
year=excluded.year, release_date=excluded.release_date, duration=excluded.duration, \
meta_version=excluded.meta_version, codec=excluded.codec, bitrate=excluded.bitrate, \
sample_rate=excluded.sample_rate, channels=excluded.channels, genre=excluded.genre, \
explicit=excluded.explicit, artists=excluded.artists, compilation=excluded.compilation, \
isrc=excluded.isrc, file_mtime_ns=excluded.file_mtime_ns, file_size=excluded.file_size, \
cached_at=excluded.cached_at";

/// The columns the SQLite-only legacy-table rebuild carries over.
const LEGACY_INSERT: &str = "INSERT INTO library_metadata_new (\
content_key, filename, title, artist, album, file_mtime_ns, file_size, cached_at) \
VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
ON CONFLICT(content_key) DO UPDATE SET \
filename=excluded.filename, title=excluded.title, artist=excluded.artist, \
album=excluded.album, file_mtime_ns=excluded.file_mtime_ns, \
file_size=excluded.file_size, cached_at=excluded.cached_at";

/// A patch to cached display fields, applied without re-reading the file.
#[derive(Debug, Clone, Default)]
pub struct MergeFields {
    /// Set the cover-presence flag.
    pub has_cover: Option<bool>,
    /// Set the cover's short side in pixels.
    pub cover_px: Option<i64>,
    /// Set the genre.
    pub genre: Option<String>,
}

impl MergeFields {
    /// Whether any field would be written.
    fn is_empty(&self) -> bool {
        self.has_cover.is_none() && self.cover_px.is_none() && self.genre.is_none()
    }
}

/// Caches `/list` rows; the primary key is basename + size, not the full path.
#[derive(Clone)]
pub struct LibraryMetadataCache {
    db: Db,
}

impl LibraryMetadataCache {
    /// Build a cache over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        LibraryMetadataCache { db }
    }

    /// Create the schema on the file backend (Postgres uses migrations).
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        if conn.backend() != Backend::Sqlite {
            return Ok(());
        }
        if !conn.table_exists("library_metadata").await? {
            conn.execute_script(SQLITE_DDL).await?;
            return Ok(());
        }
        let columns = column_names(&conn).await?;
        if !columns.iter().any(|name| name == "content_key") {
            migrate_legacy_table(&conn).await?;
        }
        ensure_columns(&conn).await?;
        Ok(())
    }

    /// A `/list` row, read from the cache or (on a miss) from the tags.
    pub async fn get_entry(&self, stored_path: &str, full_path: &Path) -> Result<Entry> {
        let rows = self
            .get_entries_batch(&[(stored_path.to_string(), full_path.to_path_buf())])
            .await?;
        Ok(rows
            .into_iter()
            .next()
            .unwrap_or_else(|| library_entry_for_file(stored_path, full_path)))
    }

    /// Resolve many `/list` rows with one connection and batched lookups.
    pub async fn get_entries_batch(&self, items: &[(String, PathBuf)]) -> Result<Vec<Entry>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut prepared: Vec<Prepared> = Vec::with_capacity(items.len());
        for (stored_path, full_path) in items {
            let name = norm_filename(stored_path);
            if name.is_empty() {
                prepared.push(Prepared::not_ready(stored_path, full_path));
                continue;
            }
            let Ok(meta) = std::fs::metadata(full_path) else {
                prepared.push(Prepared::not_ready(stored_path, full_path));
                continue;
            };
            if !meta.is_file() {
                prepared.push(Prepared::not_ready(stored_path, full_path));
                continue;
            }
            let size = meta.len() as i64;
            let content_key = full_path.file_name().and_then(|name| {
                file_content_key_from_name_and_size(&name.to_string_lossy(), size)
            });
            prepared.push(Prepared {
                stored: stored_path.clone(),
                full: full_path.clone(),
                ready: true,
                name,
                content_key,
                mtime_ns: mtime_ns(&meta),
                size,
            });
        }

        let content_keys: Vec<&str> = prepared
            .iter()
            .filter(|item| item.ready)
            .filter_map(|item| item.content_key.as_deref())
            .collect();
        let filenames: Vec<&str> = prepared
            .iter()
            .filter(|item| item.ready)
            .map(|item| item.name.as_str())
            .collect();

        let mut by_key: HashMap<String, CacheRow> = HashMap::new();
        let mut by_name: HashMap<String, CacheRow> = HashMap::new();
        let conn = self.db.conn(StoreGroup::Library).await?;
        for chunk in content_keys.chunks(CHUNK) {
            let sql = format!(
                "SELECT {ROW_COLUMNS} FROM library_metadata WHERE content_key IN ({})",
                placeholders(chunk.len())
            );
            let args: Vec<Value> = chunk.iter().map(|key| Value::text(*key)).collect();
            for row in conn.fetch_all(&sql, &args).await? {
                let row = CacheRow::from_row(&row)?;
                by_key.insert(row.content_key.clone(), row);
            }
        }
        for chunk in filenames.chunks(CHUNK) {
            let sql = format!(
                "SELECT {ROW_COLUMNS} FROM library_metadata WHERE filename IN ({})",
                placeholders(chunk.len())
            );
            let args: Vec<Value> = chunk.iter().map(|name| Value::text(*name)).collect();
            for row in conn.fetch_all(&sql, &args).await? {
                let row = CacheRow::from_row(&row)?;
                by_name.insert(norm_filename(&row.filename), row);
            }
        }

        let mut results: Vec<Option<Entry>> = vec![None; prepared.len()];
        let mut filename_updates: Vec<(String, String)> = Vec::new();
        let mut misses: Vec<usize> = Vec::new();

        for (index, item) in prepared.iter().enumerate() {
            if !item.ready {
                misses.push(index);
                continue;
            }
            let row = item
                .content_key
                .as_ref()
                .and_then(|key| by_key.get(key))
                .or_else(|| by_name.get(&item.name));
            if let Some(row) = row
                && row.file_mtime_ns == item.mtime_ns
                && row.file_size == item.size
                && row.meta_version >= META_VERSION
            {
                if let Some(key) = &item.content_key
                    && norm_filename(&row.filename) != item.name
                {
                    filename_updates.push((item.name.clone(), key.clone()));
                }
                results[index] = Some(row_entry(&item.stored, row, item.mtime_ns, item.size));
                continue;
            }
            misses.push(index);
        }

        // Tag reads mostly wait on the disk; read the misses off the async
        // runtime so a listing never stalls the reactor.
        let read_items: Vec<(String, PathBuf)> = misses
            .iter()
            .map(|&index| (prepared[index].stored.clone(), prepared[index].full.clone()))
            .collect();
        let read: Vec<Entry> = tokio::task::spawn_blocking(move || {
            read_items
                .iter()
                .map(|(stored, full)| library_entry_for_file(stored, full))
                .collect()
        })
        .await
        .map_err(|err| LibraryError::Message(format!("tag read task failed: {err}")))?;

        let mut pending: Vec<(String, Option<String>, Entry, i64, i64)> = Vec::new();
        for (offset, &index) in misses.iter().enumerate() {
            let item = &prepared[index];
            let entry = &read[offset];
            results[index] = Some(entry.clone());
            if item.ready {
                pending.push((
                    item.name.clone(),
                    item.content_key.clone(),
                    entry.clone(),
                    item.mtime_ns,
                    item.size,
                ));
            }
        }

        if !filename_updates.is_empty() || !pending.is_empty() {
            for (name, key, entry, mtime_ns, size) in &pending {
                store_conn(&conn, name, key.as_deref(), entry, *mtime_ns, *size).await?;
            }
            for (name, key) in &filename_updates {
                conn.execute(
                    "UPDATE library_metadata SET filename = ? WHERE content_key = ?",
                    &[Value::text(name), Value::text(key)],
                )
                .await?;
            }
        }

        Ok(results.into_iter().flatten().collect())
    }

    /// Re-read tags from disk and update the cache (e.g. after a download).
    pub async fn refresh(&self, stored_path: &str, full_path: &Path) -> Result<Option<Entry>> {
        let name = norm_filename(stored_path);
        if name.is_empty() || !full_path.is_file() {
            self.forget(stored_path, Some(full_path)).await?;
            return Ok(None);
        }
        let Ok(meta) = std::fs::metadata(full_path) else {
            self.forget(stored_path, Some(full_path)).await?;
            return Ok(None);
        };
        let entry = library_entry_for_file(stored_path, full_path);
        self.store(&name, full_path, &entry, mtime_ns(&meta), meta.len() as i64)
            .await?;
        Ok(Some(entry))
    }

    /// Refresh a stored path by locating it under the library roots first.
    pub async fn refresh_stored_path(
        &self,
        stored_path: &str,
        download_dir: &Path,
        slskd_dir: Option<&Path>,
        extra_dirs: &[PathBuf],
    ) -> Result<()> {
        if let Some(full) = locate_library_file(stored_path, download_dir, slskd_dir, extra_dirs) {
            self.refresh(stored_path, &full).await?;
        }
        Ok(())
    }

    /// Forget a row by name (and by content key when the file is known).
    pub async fn forget(&self, filename: &str, full_path: Option<&Path>) -> Result<()> {
        let name = norm_filename(filename);
        if name.is_empty() {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(
            "DELETE FROM library_metadata WHERE filename = ?",
            &[Value::text(&name)],
        )
        .await?;
        if let Some(full) = full_path
            && let Some(key) = file_content_key(full)
        {
            conn.execute(
                "DELETE FROM library_metadata WHERE content_key = ?",
                &[Value::text(&key)],
            )
            .await?;
        }
        Ok(())
    }

    /// Patch cached display fields without re-reading the audio file.
    pub async fn merge_fields(
        &self,
        stored_path: &str,
        full_path: &Path,
        fields: &MergeFields,
    ) -> Result<()> {
        let name = norm_filename(stored_path);
        let Some(key) = file_content_key(full_path) else {
            return Ok(());
        };
        if name.is_empty() || fields.is_empty() {
            return Ok(());
        }
        let mut assignments: Vec<&str> = Vec::new();
        let mut values: Vec<Value> = Vec::new();
        if let Some(has_cover) = fields.has_cover {
            assignments.push("has_cover = ?");
            values.push(Value::from(has_cover));
        }
        if let Some(cover_px) = fields.cover_px {
            assignments.push("cover_px = ?");
            values.push(Value::int(cover_px));
        }
        if let Some(genre) = &fields.genre {
            assignments.push("genre = ?");
            values.push(Value::text(genre));
        }
        if assignments.is_empty() {
            return Ok(());
        }
        assignments.push("cached_at = ?");
        values.push(Value::text(now_iso()));
        values.push(Value::text(&key));
        let sql = format!(
            "UPDATE library_metadata SET {} WHERE content_key = ?",
            assignments.join(", ")
        );
        let conn = self.db.conn(StoreGroup::Library).await?;
        conn.execute(&sql, &values).await?;
        Ok(())
    }

    async fn store(
        &self,
        filename: &str,
        full_path: &Path,
        entry: &Entry,
        mtime_ns: i64,
        file_size: i64,
    ) -> Result<()> {
        let Some(key) = file_content_key(full_path) else {
            return Ok(());
        };
        let conn = self.db.conn(StoreGroup::Library).await?;
        store_conn(&conn, filename, Some(&key), entry, mtime_ns, file_size).await
    }
}

/// One prepared listing item: the stat needed to decide cache-hit vs re-read.
struct Prepared {
    stored: String,
    full: PathBuf,
    ready: bool,
    name: String,
    content_key: Option<String>,
    mtime_ns: i64,
    size: i64,
}

impl Prepared {
    fn not_ready(stored: &str, full: &Path) -> Self {
        Prepared {
            stored: stored.to_string(),
            full: full.to_path_buf(),
            ready: false,
            name: String::new(),
            content_key: None,
            mtime_ns: 0,
            size: 0,
        }
    }
}

/// A cache row, read out of a driver row by name.
struct CacheRow {
    content_key: String,
    filename: String,
    title: String,
    artist: String,
    artists: String,
    album: String,
    album_artist: String,
    track_number: i64,
    year: String,
    release_date: String,
    duration: f64,
    codec: String,
    bitrate: i64,
    sample_rate: i64,
    channels: i64,
    genre: String,
    explicit: i64,
    compilation: i64,
    isrc: String,
    has_cover: i64,
    cover_px: i64,
    file_mtime_ns: i64,
    file_size: i64,
    meta_version: i64,
}

impl CacheRow {
    fn from_row(row: &AnyRow) -> Result<CacheRow> {
        Ok(CacheRow {
            content_key: row.text("content_key")?,
            filename: row.text("filename")?,
            title: row.text("title")?,
            artist: row.text("artist")?,
            artists: row.text("artists")?,
            album: row.text("album")?,
            album_artist: row.text("album_artist")?,
            track_number: row.i64("track_number")?,
            year: row.text("year")?,
            release_date: row.text("release_date")?,
            duration: row.f64("duration")?,
            codec: row.text("codec")?,
            bitrate: row.i64("bitrate")?,
            sample_rate: row.i64("sample_rate")?,
            channels: row.i64("channels")?,
            genre: row.text("genre")?,
            explicit: row.i64("explicit")?,
            compilation: row.i64("compilation")?,
            isrc: row.text("isrc")?,
            has_cover: row.i64("has_cover")?,
            cover_px: row.i64("cover_px")?,
            file_mtime_ns: row.i64("file_mtime_ns")?,
            file_size: row.i64("file_size")?,
            meta_version: row.i64("meta_version")?,
        })
    }
}

/// A `/tracks` row from a fresh cache row plus the file's stat.
fn row_entry(stored: &str, row: &CacheRow, mtime_ns: i64, size: i64) -> Entry {
    Entry {
        file: stored.to_string(),
        title: row.title.clone(),
        artist: row.artist.clone(),
        artists: artists_from_json(&row.artists),
        album: row.album.clone(),
        album_artist: row.album_artist.clone(),
        track_number: row.track_number,
        year: row.year.clone(),
        release_date: row.release_date.clone(),
        genre: row.genre.clone(),
        duration: row.duration,
        codec: row.codec.clone(),
        bitrate: row.bitrate,
        sample_rate: row.sample_rate,
        channels: row.channels,
        explicit: row.explicit != 0,
        compilation: row.compilation != 0,
        isrc: row.isrc.clone(),
        has_cover: row.has_cover != 0,
        cover_px: row.cover_px,
        added: mtime_ns.div_euclid(1_000_000_000),
        size,
        playlists: Vec::new(),
    }
}

/// Store one row (skipped when the content key is unknown).
async fn store_conn(
    conn: &Conn,
    filename: &str,
    content_key: Option<&str>,
    entry: &Entry,
    mtime_ns: i64,
    file_size: i64,
) -> Result<()> {
    let Some(content_key) = content_key else {
        return Ok(());
    };
    let artists = serde_json::to_string(&entry.artists).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        UPSERT,
        &[
            Value::text(content_key),
            Value::text(norm_filename(filename)),
            Value::text(&entry.title),
            Value::text(&entry.artist),
            Value::text(&entry.album),
            Value::from(entry.has_cover),
            Value::int(entry.cover_px),
            Value::text(&entry.album_artist),
            Value::int(entry.track_number),
            Value::text(&entry.year),
            Value::text(&entry.release_date),
            Value::float(entry.duration),
            Value::int(META_VERSION),
            Value::text(&entry.codec),
            Value::int(entry.bitrate),
            Value::int(entry.sample_rate),
            Value::int(entry.channels),
            Value::text(&entry.genre),
            Value::from(entry.explicit),
            Value::text(&artists),
            Value::from(entry.compilation),
            Value::text(&entry.isrc),
            Value::int(mtime_ns),
            Value::int(file_size),
            Value::text(now_iso()),
        ],
    )
    .await?;
    Ok(())
}

/// The declared column names of the cache table.
async fn column_names(conn: &Conn) -> Result<Vec<String>> {
    let sql = dialect::column_names_sql(conn.backend(), "library_metadata");
    let rows = conn.fetch_all(&sql, &[]).await?;
    let column = if conn.backend() == Backend::Sqlite {
        "name"
    } else {
        "column_name"
    };
    let mut names = Vec::with_capacity(rows.len());
    for row in &rows {
        names.push(row.text(column)?);
    }
    Ok(names)
}

/// `ALTER TABLE … ADD COLUMN` for anything an older table is missing.
async fn ensure_columns(conn: &Conn) -> Result<()> {
    let columns = column_names(conn).await?;
    for (name, sql_type) in ADDED_COLUMNS {
        if !columns.iter().any(|existing| existing == name) {
            conn.execute(
                &format!("ALTER TABLE library_metadata ADD COLUMN {name} {sql_type}"),
                &[],
            )
            .await?;
        }
    }
    Ok(())
}

/// Rebuild a pre-content-key table into the current shape (SQLite only).
async fn migrate_legacy_table(conn: &Conn) -> Result<()> {
    conn.execute_script(
        "CREATE TABLE library_metadata_new (\
            content_key TEXT PRIMARY KEY,\
            filename TEXT NOT NULL,\
            title TEXT NOT NULL DEFAULT '',\
            artist TEXT NOT NULL DEFAULT '',\
            album TEXT NOT NULL DEFAULT '',\
            file_mtime_ns INTEGER NOT NULL,\
            file_size INTEGER NOT NULL,\
            cached_at TEXT NOT NULL\
        );",
    )
    .await?;
    let rows = conn
        .fetch_all("SELECT * FROM library_metadata", &[])
        .await?;
    for row in &rows {
        let filename = row.text("filename")?;
        let file_size = row.i64("file_size")?;
        let Some(key) = file_content_key_from_name_and_size(&filename, file_size) else {
            continue;
        };
        conn.execute(
            LEGACY_INSERT,
            &[
                Value::text(&key),
                Value::text(&filename),
                Value::text(row.text("title")?),
                Value::text(row.text("artist")?),
                Value::text(row.text("album")?),
                Value::int(row.i64("file_mtime_ns")?),
                Value::int(file_size),
                Value::text(row.text("cached_at")?),
            ],
        )
        .await?;
    }
    conn.execute_script(
        "DROP TABLE library_metadata;\
         ALTER TABLE library_metadata_new RENAME TO library_metadata;\
         CREATE INDEX IF NOT EXISTS idx_library_metadata_filename ON library_metadata (filename);",
    )
    .await?;
    Ok(())
}

/// `st.st_mtime_ns` — the file's modification time in whole nanoseconds.
fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_nanos() as i64)
        .unwrap_or(0)
}

/// The Python `_norm_filename`: trimmed, backslashes folded to slashes.
fn norm_filename(filename: &str) -> String {
    filename.trim().replace('\\', "/")
}

/// `?` repeated `count` times, comma-separated.
fn placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

/// Parse the stored `artists` JSON array, keeping non-blank names.
fn artists_from_json(raw: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Vec<String>>(raw) else {
        return Vec::new();
    };
    value
        .into_iter()
        .filter(|name| !name.trim().is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::DatabaseSettings;

    async fn cache() -> (LibraryMetadataCache, Db, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-meta-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let cache = LibraryMetadataCache::new(db.clone());
        cache.ensure_schema().await.unwrap();
        (cache, db, dir)
    }

    async fn conn(db: &Db) -> Conn {
        db.conn(StoreGroup::Library).await.unwrap()
    }

    #[tokio::test]
    async fn a_cached_row_is_served_until_it_goes_stale() {
        let (cache, db, dir) = cache().await;
        let file = dir.join("Song.mp3");
        std::fs::write(&file, b"not really audio").unwrap();

        let first = cache.get_entry("Song.mp3", &file).await.unwrap();
        assert_eq!(first.file, "Song.mp3");
        assert_eq!(first.size, 16);

        // A value written into the row is served straight from the cache.
        let key = file_content_key(&file).unwrap();
        conn(&db)
            .await
            .execute(
                "UPDATE library_metadata SET title = ? WHERE content_key = ?",
                &[Value::text("CACHED"), Value::text(&key)],
            )
            .await
            .unwrap();
        let cached = cache.get_entry("Song.mp3", &file).await.unwrap();
        assert_eq!(cached.title, "CACHED");

        // A row from an older META_VERSION is re-read from the file.
        conn(&db)
            .await
            .execute(
                "UPDATE library_metadata SET meta_version = 1 WHERE content_key = ?",
                &[Value::text(&key)],
            )
            .await
            .unwrap();
        let reread = cache.get_entry("Song.mp3", &file).await.unwrap();
        assert_ne!(reread.title, "CACHED");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_move_updates_the_one_row_by_content_key() {
        let (cache, db, dir) = cache().await;
        let file = dir.join("Song.mp3");
        std::fs::write(&file, b"abcdef").unwrap();

        cache.refresh("old/Song.mp3", &file).await.unwrap().unwrap();
        let key = file_content_key(&file).unwrap();
        let before = conn(&db)
            .await
            .fetch_optional(
                "SELECT filename FROM library_metadata WHERE content_key = ?",
                &[Value::text(&key)],
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.text("filename").unwrap(), "old/Song.mp3");

        // The same file under a new folder is found by content key.
        cache.get_entry("new/Song.mp3", &file).await.unwrap();
        let after = conn(&db)
            .await
            .fetch_optional(
                "SELECT filename FROM library_metadata WHERE content_key = ?",
                &[Value::text(&key)],
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.text("filename").unwrap(), "new/Song.mp3");
        let count = conn(&db)
            .await
            .fetch_optional("SELECT COUNT(*) AS n FROM library_metadata", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.i64("n").unwrap(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_batch_keeps_order_and_covers_missing_files() {
        let (cache, _db, dir) = cache().await;
        std::fs::write(dir.join("a.mp3"), b"aaa").unwrap();
        std::fs::write(dir.join("b.mp3"), b"bbbb").unwrap();

        let items = vec![
            ("a.mp3".to_string(), dir.join("a.mp3")),
            ("missing.mp3".to_string(), dir.join("missing.mp3")),
            ("b.mp3".to_string(), dir.join("b.mp3")),
        ];
        let rows = cache.get_entries_batch(&items).await.unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].file, "a.mp3");
        assert_eq!(rows[0].size, 3);
        assert_eq!(rows[1].file, "missing.mp3");
        assert_eq!(rows[1].size, 0);
        assert_eq!(rows[2].file, "b.mp3");
        assert_eq!(rows[2].size, 4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn forget_drops_the_row_by_name() {
        let (cache, db, dir) = cache().await;
        let file = dir.join("Song.mp3");
        std::fs::write(&file, b"abcdef").unwrap();
        cache.refresh("Song.mp3", &file).await.unwrap().unwrap();

        cache.forget("Song.mp3", Some(&file)).await.unwrap();
        let count = conn(&db)
            .await
            .fetch_optional("SELECT COUNT(*) AS n FROM library_metadata", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.i64("n").unwrap(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn merge_fields_patches_only_the_known_columns() {
        let (cache, db, dir) = cache().await;
        let file = dir.join("Song.mp3");
        std::fs::write(&file, b"abcdef").unwrap();
        cache.refresh("Song.mp3", &file).await.unwrap().unwrap();

        cache
            .merge_fields(
                "Song.mp3",
                &file,
                &MergeFields {
                    has_cover: Some(true),
                    cover_px: Some(600),
                    genre: Some("Rock".to_string()),
                },
            )
            .await
            .unwrap();

        let key = file_content_key(&file).unwrap();
        let row = conn(&db)
            .await
            .fetch_optional(
                "SELECT has_cover, cover_px, genre FROM library_metadata WHERE content_key = ?",
                &[Value::text(&key)],
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.i64("has_cover").unwrap(), 1);
        assert_eq!(row.i64("cover_px").unwrap(), 600);
        assert_eq!(row.text("genre").unwrap(), "Rock");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refresh_stored_path_locates_the_file_under_the_download_dir() {
        let (cache, db, dir) = cache().await;
        let downloads = dir.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::write(downloads.join("Song.mp3"), b"abcdef").unwrap();

        cache
            .refresh_stored_path("Song.mp3", &downloads, None, &[])
            .await
            .unwrap();

        let count = conn(&db)
            .await
            .fetch_optional("SELECT COUNT(*) AS n FROM library_metadata", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.i64("n").unwrap(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
