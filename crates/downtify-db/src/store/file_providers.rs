//! Which audio provider fetched each library file (DATA-01).
//!
//! The Rust home of `downtify/downloads/file_providers.py`. A file carries no
//! mark of where its audio came from — YouTube Music, YouTube, Soulseek (slskd)
//! or Deemix all end up as a tagged file in the library — so the provider is
//! remembered when a download finishes, by the file's **content key**
//! (basename plus size, which survives a folder move) and its **library
//! path** (which survives a rewrite in place). Flows that rewrite or delete
//! a file re-point or drop the row ([`FileProviders::rekey`] /
//! [`FileProviders::drop`]).
//!
//! Files downloaded before this was kept have no row; [`guess_provider`] still
//! recognises the ones whose path says it — slskd files left in place
//! (`slskd/…`) and files from extra music folders (`ext/…`).
//!
//! A row also keeps when the file was downloaded (`recorded_at`) and, for an
//! slskd transfer copied into the library instead of left in place, the
//! absolute path of the transfer it was copied from (`source`): that copy in
//! slskd's folder is no library content of its own, which the library usage
//! page (`downtify/library/usage.py`) tells apart.
//!
//! The table lives in the `library` store group (`downtify_library.db`).

use std::collections::{BTreeMap, HashMap};

use crate::backend::Backend;
use crate::conn::{AnyRow, Value};
use crate::dialect;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

use downtify_core::paths::{EXTERNAL_LIBRARY_PREFIX, SLSKD_LIBRARY_PREFIX};

/// Not a download at all: a file from an extra music folder.
pub const FOLDER: &str = "folder";

/// SQLite schema for the file-providers table (library group).
pub const SQLITE_FILE_PROVIDERS_DDL: &str = "
CREATE TABLE IF NOT EXISTS file_providers (
    content_key TEXT PRIMARY KEY,
    path TEXT NOT NULL DEFAULT '',
    provider TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_file_providers_path
    ON file_providers (path);
";

/// Python's `str(path or '').strip().replace('\\', '/')`.
fn norm_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// The provider a library path gives away, or `''`.
///
/// slskd files left in place (`slskd/…`) and files from extra music folders
/// (`ext/…`) announce where they came from; everything else is unknown.
pub fn guess_provider(path: &str) -> String {
    let normal = norm_path(path);
    if normal.starts_with(SLSKD_LIBRARY_PREFIX) {
        return "slskd".to_string();
    }
    if normal.starts_with(EXTERNAL_LIBRARY_PREFIX) {
        return FOLDER.to_string();
    }
    String::new()
}

/// Split `values` into chunks of at most `size` (SQLite's bound-parameter cap).
fn chunked(values: &[String], size: usize) -> impl Iterator<Item = &[String]> {
    values.chunks(size.max(1))
}

/// What a recorded file remembers: the provider and when it was recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDetails {
    /// The provider that fetched the file.
    pub provider: String,
    /// When the provider was recorded (UTC ISO-8601).
    pub recorded_at: String,
}

/// `content key -> provider` (plus the path), in the library database.
#[derive(Clone)]
pub struct FileProviders {
    db: Db,
}

impl FileProviders {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        FileProviders { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    ///
    /// A table created before `source` existed gains the column here.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() != Backend::Sqlite {
            return Ok(());
        }
        conn.execute_script(SQLITE_FILE_PROVIDERS_DDL).await?;
        let columns = column_names(&conn).await?;
        if !columns.iter().any(|name| name == "source") {
            conn.execute(
                "ALTER TABLE file_providers \
                 ADD COLUMN source TEXT NOT NULL DEFAULT ''",
                &[],
            )
            .await?;
        }
        Ok(())
    }

    /// Remember that *provider* fetched the file (the latest wins: a file
    /// downloaded again replaced the old one) and, when it is a copy, the
    /// absolute path of the transfer it was copied from.
    pub async fn record(
        &self,
        content_key: &str,
        path: &str,
        provider: &str,
        source: &str,
    ) -> Result<()> {
        let key = content_key.trim();
        let name = provider.trim();
        if key.is_empty() || name.is_empty() {
            return Ok(());
        }
        self.conn()
            .await?
            .execute(
                "INSERT INTO file_providers \
                 (content_key, path, provider, recorded_at, source) \
                 VALUES (?, ?, ?, ?, ?) \
                 ON CONFLICT(content_key) DO UPDATE SET \
                 path = excluded.path, \
                 provider = excluded.provider, \
                 recorded_at = excluded.recorded_at, \
                 source = excluded.source",
                &[
                    Value::text(key),
                    Value::text(norm_path(path)),
                    Value::text(name),
                    Value::text(time::now_iso()),
                    Value::text(source.trim()),
                ],
            )
            .await?;
        Ok(())
    }

    /// `{path: provider}` for the library files `{path: content key}` — by
    /// content key, else by path; files nobody recorded are left out.
    pub async fn lookup(
        &self,
        keys_by_path: &HashMap<String, String>,
    ) -> Result<BTreeMap<String, String>> {
        let recorded = self.recorded(keys_by_path).await?;
        Ok(recorded
            .into_iter()
            .map(|(path, details)| (path, details.provider))
            .collect())
    }

    /// `{path: {provider, recorded_at}}` for the library files `{path: content
    /// key}` — by content key, else by path; files nobody recorded are left
    /// out.
    pub async fn recorded(
        &self,
        keys_by_path: &HashMap<String, String>,
    ) -> Result<BTreeMap<String, ProviderDetails>> {
        let mut wanted: BTreeMap<String, String> = BTreeMap::new();
        for (path, key) in keys_by_path {
            let normal = norm_path(path);
            if normal.is_empty() {
                continue;
            }
            wanted.insert(normal, key.trim().to_string());
        }
        if wanted.is_empty() {
            return Ok(BTreeMap::new());
        }
        let keys: Vec<String> = wanted
            .values()
            .filter(|key| !key.is_empty())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let paths: Vec<String> = wanted.keys().cloned().collect();

        let conn = self.conn().await?;
        let mut by_key: BTreeMap<String, ProviderDetails> = BTreeMap::new();
        for chunk in chunked(&keys, 400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let rows = conn
                .fetch_all(
                    &format!(
                        "SELECT content_key, provider, recorded_at \
                         FROM file_providers WHERE content_key IN ({marks})"
                    ),
                    &chunk.iter().map(Value::text).collect::<Vec<_>>(),
                )
                .await?;
            for row in &rows {
                by_key.insert(row.text("content_key")?, details_of(row)?);
            }
        }
        let mut by_path: BTreeMap<String, ProviderDetails> = BTreeMap::new();
        for chunk in chunked(&paths, 400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let rows = conn
                .fetch_all(
                    &format!(
                        "SELECT path, provider, recorded_at \
                         FROM file_providers WHERE path IN ({marks})"
                    ),
                    &chunk.iter().map(Value::text).collect::<Vec<_>>(),
                )
                .await?;
            for row in &rows {
                by_path.entry(row.text("path")?).or_insert(details_of(row)?);
            }
        }

        let mut found: BTreeMap<String, ProviderDetails> = BTreeMap::new();
        for (path, key) in &wanted {
            if let Some(details) = by_key.get(key).or_else(|| by_path.get(path)) {
                found.insert(path.clone(), details.clone());
            }
        }
        Ok(found)
    }

    /// The absolute paths library files were copied from (slskd transfers not
    /// left in place), whether or not still on disk.
    pub async fn sources(&self) -> Result<Vec<String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT DISTINCT source FROM file_providers WHERE source != ''",
                &[],
            )
            .await?;
        rows.iter().map(|row| row.text("source")).collect()
    }

    /// Follow a file rewritten in place (upgrade, replaced audio); how many
    /// rows moved.
    pub async fn rekey(&self, old_key: &str, new_key: &str, stored_path: &str) -> Result<usize> {
        let old = old_key.trim();
        let new = new_key.trim();
        if old.is_empty() || new.is_empty() || old == new {
            return Ok(0);
        }
        let conn = self.conn().await?;
        // SQLite's `UPDATE OR REPLACE`, spelled portably: drop the row already
        // under the new key, but only when the old one exists.
        conn.execute(
            "DELETE FROM file_providers WHERE content_key = ? AND \
             EXISTS (SELECT 1 FROM file_providers WHERE content_key = ?)",
            &[Value::text(new), Value::text(old)],
        )
        .await?;
        let moved = conn
            .execute(
                "UPDATE file_providers SET content_key = ?, \
                 path = COALESCE(NULLIF(?, ''), path) WHERE content_key = ?",
                &[
                    Value::text(new),
                    Value::text(norm_path(stored_path)),
                    Value::text(old),
                ],
            )
            .await?;
        Ok(moved as usize)
    }

    /// Forget a deleted file.
    pub async fn drop_file(&self, content_key: &str) -> Result<()> {
        let key = content_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        self.conn()
            .await?
            .execute(
                "DELETE FROM file_providers WHERE content_key = ?",
                &[Value::text(key)],
            )
            .await?;
        Ok(())
    }
}

/// The declared column names of the table.
async fn column_names(conn: &crate::conn::Conn) -> Result<Vec<String>> {
    let sql = dialect::column_names_sql(conn.backend(), "file_providers");
    let rows = conn.fetch_all(&sql, &[]).await?;
    let column = if conn.backend() == Backend::Sqlite {
        "name"
    } else {
        "column_name"
    };
    let mut names = Vec::new();
    for row in &rows {
        names.push(row.text(column)?);
    }
    Ok(names)
}

/// `{provider, recorded_at}` from a row.
fn details_of(row: &AnyRow) -> Result<ProviderDetails> {
    Ok(ProviderDetails {
        provider: row.text("provider")?,
        recorded_at: row.text("recorded_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    async fn store(tag: &str) -> (FileProviders, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-fileproviders-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = FileProviders::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[test]
    fn a_path_tells_where_a_file_came_from() {
        assert_eq!(guess_provider("slskd/Artist/Song.mp3"), "slskd");
        assert_eq!(guess_provider("ext/2/Song.mp3"), FOLDER);
        assert_eq!(guess_provider("Artist/Song.mp3"), "");
        assert_eq!(guess_provider(""), "");
    }

    #[tokio::test]
    async fn recording_the_latest_provider_wins() {
        let (store, dir) = store("record").await;
        store
            .record("k1", "A.mp3", "youtube-music", "")
            .await
            .unwrap();
        store
            .record("k1", "A.mp3", "deemix", "slskd/x.flac")
            .await
            .unwrap();
        let rows = store
            .recorded(&HashMap::from([("A.mp3".into(), "k1".into())]))
            .await
            .unwrap();
        assert_eq!(rows["A.mp3"].provider, "deemix");

        // A blank key or provider is ignored.
        store.record("", "A.mp3", "deemix", "").await.unwrap();
        store.record("k2", "B.mp3", "", "").await.unwrap();
        assert!(store.sources().await.unwrap() == vec!["slskd/x.flac".to_string()]);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn recorded_falls_back_to_the_path() {
        let (store, dir) = store("fallback").await;
        store.record("k1", "A.mp3", "youtube", "").await.unwrap();
        // Looked up by a stale key but the same path.
        let rows = store
            .recorded(&HashMap::from([("A.mp3".into(), "stale".into())]))
            .await
            .unwrap();
        assert_eq!(rows["A.mp3"].provider, "youtube");

        let looked = store
            .lookup(&HashMap::from([
                ("A.mp3".into(), "k1".into()),
                ("B.mp3".into(), "nobody".into()),
            ]))
            .await
            .unwrap();
        assert_eq!(looked["A.mp3"], "youtube");
        assert!(!looked.contains_key("B.mp3"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn rekey_follows_a_rewritten_file() {
        let (store, dir) = store("rekey").await;
        store.record("old", "A.mp3", "youtube", "").await.unwrap();
        assert_eq!(store.rekey("old", "new", "A.mp3").await.unwrap(), 1);
        let rows = store
            .recorded(&HashMap::from([("A.mp3".into(), "new".into())]))
            .await
            .unwrap();
        assert_eq!(rows["A.mp3"].provider, "youtube");

        // A no-op when nothing is under the old key.
        assert_eq!(store.rekey("missing", "new2", "").await.unwrap(), 0);
        assert_eq!(store.rekey("new", "new", "").await.unwrap(), 0);

        store.drop_file("new").await.unwrap();
        assert!(
            store
                .lookup(&HashMap::from([("A.mp3".into(), "new".into())]))
                .await
                .unwrap()
                .is_empty()
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_older_table_gains_the_source_column() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-fileproviders-migrate-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        // A table from before `source` existed.
        db.conn(StoreGroup::Library)
            .await
            .unwrap()
            .execute_script(
                "CREATE TABLE file_providers (\
                 content_key TEXT PRIMARY KEY, path TEXT NOT NULL DEFAULT '', \
                 provider TEXT NOT NULL, recorded_at TEXT NOT NULL)",
            )
            .await
            .unwrap();
        let store = FileProviders::new(db);
        store.ensure_schema().await.unwrap();
        store
            .record("k1", "A.mp3", "youtube", "slskd/x.mp3")
            .await
            .unwrap();
        assert_eq!(
            store.sources().await.unwrap(),
            vec!["slskd/x.mp3".to_string()]
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
