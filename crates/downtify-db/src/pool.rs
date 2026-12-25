//! Connections and pools (DATA-00-2, DATA-00-7, DATA-00-9).
//!
//! [`Db`] is the single handle the stores hold. It resolves the backend once
//! and then hands out a pool **by store group**: on the file backend a
//! per-group SQLite pool is created on first use (WAL, `busy_timeout=30s`,
//! `synchronous=NORMAL`); on the server backend one shared PostgreSQL pool
//! serves every group (all groups collapse into one database/schema).

use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use tokio::sync::{OnceCell, RwLock};

use crate::backend::{Backend, DatabaseSettings};
use crate::conn::Conn;
use crate::error::{DbError, Result};
use crate::group::StoreGroup;

/// The persistence handle shared by every store.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

struct Inner {
    settings: DatabaseSettings,
    sqlite: RwLock<HashMap<StoreGroup, SqlitePool>>,
    postgres: OnceCell<PgPool>,
    /// Statements run through every [`Conn`] this handle hands out (see
    /// [`Db::query_count`]). Shared, so a `Conn` counts into it.
    queries: Arc<AtomicU64>,
}

impl Db {
    /// Resolve the backend from the environment and build the handle.
    pub fn from_env() -> Result<Self> {
        Ok(Db::new(DatabaseSettings::from_env()?))
    }

    /// Build the handle from already-resolved settings.
    pub fn new(settings: DatabaseSettings) -> Self {
        Db {
            inner: Arc::new(Inner {
                settings,
                sqlite: RwLock::new(HashMap::new()),
                postgres: OnceCell::new(),
                queries: Arc::new(AtomicU64::new(0)),
            }),
        }
    }

    /// The active backend.
    pub fn backend(&self) -> Backend {
        self.inner.settings.backend
    }

    /// The resolved settings (read-only).
    pub fn settings(&self) -> &DatabaseSettings {
        &self.inner.settings
    }

    /// How many statements every [`Conn`] of this handle has run so far — the
    /// fixed-query-count invariants ("a report runs *N* queries however many
    /// rows there are") are asserted with it.
    pub fn query_count(&self) -> u64 {
        self.inner.queries.load(Ordering::Relaxed)
    }

    /// Forget the statements counted so far (call after setting up a schema).
    pub fn reset_query_count(&self) {
        self.inner.queries.store(0, Ordering::Relaxed);
    }

    /// A backend-neutral [`Conn`] for `group`: the per-group SQLite pool on the
    /// file backend, or the shared PostgreSQL pool on the server backend.
    pub async fn conn(&self, group: StoreGroup) -> Result<Conn> {
        let count = Arc::clone(&self.inner.queries);
        match self.backend() {
            Backend::Sqlite => Ok(Conn::sqlite(self.sqlite_pool(group).await?, count)),
            Backend::Postgres => Ok(Conn::postgres(self.postgres_pool().await?, count)),
        }
    }

    /// The data directory the SQLite files live under.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.inner.settings.data_dir
    }

    /// The SQLite pool for `group`, created (and tuned) on first use and cached
    /// for the life of the process.
    pub async fn sqlite_pool(&self, group: StoreGroup) -> Result<SqlitePool> {
        if let Some(pool) = self.inner.sqlite.read().await.get(&group) {
            return Ok(pool.clone());
        }
        let mut write = self.inner.sqlite.write().await;
        if let Some(pool) = write.get(&group) {
            return Ok(pool.clone());
        }
        let path = group.sqlite_path(&self.inner.settings.data_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| DbError::io(parent, e))?;
        }
        let pool = connect_sqlite(&path, self.inner.settings.sqlite_pool_max).await?;
        write.insert(group, pool.clone());
        Ok(pool)
    }

    /// The shared PostgreSQL pool, created once per process.
    pub async fn postgres_pool(&self) -> Result<PgPool> {
        let pool = self
            .inner
            .postgres
            .get_or_try_init(|| async {
                let dsn = self
                    .inner
                    .settings
                    .postgres_dsn
                    .clone()
                    .ok_or(DbError::MissingPostgresUrl)?;
                connect_postgres(&dsn, &self.inner.settings).await
            })
            .await?;
        Ok(pool.clone())
    }

    /// A health probe: `None` on the file backend (nothing to fail), `Some(ok)`
    /// on the server backend (DATA-00-7, §Health check).
    pub async fn health(&self) -> Option<bool> {
        match self.backend() {
            Backend::Sqlite => None,
            Backend::Postgres => {
                let ok = match self.postgres_pool().await {
                    Ok(pool) => sqlx::query("SELECT 1").execute(&pool).await.is_ok(),
                    Err(err) => {
                        tracing::warn!(error = %err, "postgres health probe failed");
                        false
                    }
                };
                Some(ok)
            }
        }
    }
}

/// Open (creating if missing) a tuned SQLite pool (DATA-00-9).
async fn connect_sqlite(path: &Path, max_connections: u32) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_millis(30_000))
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(max_connections.max(1))
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Open the shared PostgreSQL pool, applying the optional search path.
async fn connect_postgres(dsn: &str, settings: &DatabaseSettings) -> Result<PgPool> {
    let mut options = PgConnectOptions::from_str(dsn)?;
    if let Some(schema) = &settings.search_path {
        options = options.options([("search_path", schema.as_str())]);
    }
    let pool = PgPoolOptions::new()
        .max_connections(settings.postgres_pool_max.max(1))
        .acquire_timeout(Duration::from_secs(settings.connect_timeout_secs.max(1)))
        .connect_with(options)
        .await?;
    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    fn sqlite_settings(dir: &Path) -> DatabaseSettings {
        DatabaseSettings::resolve(dir.to_path_buf(), |_| None).unwrap()
    }

    #[tokio::test]
    async fn sqlite_pool_is_created_and_reused_per_group() {
        let dir = std::env::temp_dir().join(format!("downtify-db-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(sqlite_settings(&dir));

        let library = db.sqlite_pool(StoreGroup::Library).await.unwrap();
        let again = db.sqlite_pool(StoreGroup::Library).await.unwrap();
        // Same cached pool: a round-trip through both handles works and the file
        // exists on disk.
        sqlx::query("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .execute(&library)
            .await
            .unwrap();
        sqlx::query("INSERT INTO t (id) VALUES (1)")
            .execute(&again)
            .await
            .unwrap();
        assert!(StoreGroup::Library.sqlite_path(&dir).exists());

        // A different group is a different file.
        let auth = db.sqlite_pool(StoreGroup::Auth).await.unwrap();
        assert!(StoreGroup::Auth.sqlite_path(&dir).exists());
        drop(auth);

        assert_eq!(db.backend(), Backend::Sqlite);
        assert_eq!(db.health().await, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
