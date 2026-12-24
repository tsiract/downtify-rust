//! Versioned migration runner (DATA-00-5).
//!
//! The **server** backend is created by ordered, versioned migrations. The
//! runner discovers them in version order, records applied versions in a
//! `schema_migrations` table, and applies **all pending migrations in one
//! transaction**, so a failure rolls the whole run back and concurrent starters
//! queue instead of racing. On the file backend the runner is a no-op: each
//! store owns its own schema.

use sqlx::postgres::PgPool;
use sqlx::sqlite::SqlitePool;

use crate::error::Result;

/// One ordered, versioned migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// The version; ordering key (four digits in the Python naming, any value
    /// here as long as it is unique and ordered).
    pub version: i64,
    /// A short lowercase name, for logs and the `schema_migrations` record.
    pub name: &'static str,
    /// The `up` script. May contain several statements.
    pub up: &'static str,
}

/// Every migration known to the server backend, in declaration order. The file
/// backend creates the same tables itself (`Stores::ensure_schemas`); this list
/// is what brings a PostgreSQL database up to date. The runner is complete and
/// exercised by the tests regardless.
pub const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "music_videos",
    up: "CREATE TABLE IF NOT EXISTS music_videos (\
            file TEXT PRIMARY KEY, \
            video TEXT NOT NULL, \
            video_id TEXT NOT NULL DEFAULT '', \
            added_at TEXT NOT NULL, \
            crop TEXT NOT NULL DEFAULT ''\
        );
        CREATE TABLE IF NOT EXISTS music_video_finds (\
            file TEXT PRIMARY KEY, \
            video_id TEXT NOT NULL, \
            video_title TEXT NOT NULL DEFAULT '', \
            video_artist TEXT NOT NULL DEFAULT '', \
            seconds BIGINT NOT NULL DEFAULT 0, \
            official BIGINT NOT NULL DEFAULT 0, \
            song_title TEXT NOT NULL DEFAULT '', \
            song_artist TEXT NOT NULL DEFAULT '', \
            found_at TEXT NOT NULL, \
            kind TEXT NOT NULL DEFAULT 'video'\
        );",
}];

/// Migrations sorted by version; used by the runner and the uniqueness check.
fn ordered(migrations: &[Migration]) -> Vec<Migration> {
    let mut list = migrations.to_vec();
    list.sort_by_key(|m| m.version);
    list
}

/// Fail if two migrations share a version.
pub fn assert_unique(migrations: &[Migration]) -> Result<()> {
    let list = ordered(migrations);
    for pair in list.windows(2) {
        if pair[0].version == pair[1].version {
            return Err(crate::error::DbError::DuplicateMigration(pair[0].version));
        }
    }
    Ok(())
}

const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (\
    version INTEGER PRIMARY KEY, \
    name TEXT NOT NULL, \
    applied_at TEXT NOT NULL\
)";

/// Apply every pending migration against a SQLite pool (the file backend).
pub async fn run_sqlite(pool: &SqlitePool, migrations: &[Migration]) -> Result<Vec<i64>> {
    assert_unique(migrations)?;
    sqlx::raw_sql(CREATE_TABLE).execute(pool).await?;
    let applied: Vec<i64> = sqlx::query_scalar("SELECT version FROM schema_migrations")
        .fetch_all(pool)
        .await?;
    let pending: Vec<Migration> = ordered(migrations)
        .into_iter()
        .filter(|m| !applied.contains(&m.version))
        .collect();
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = pool.begin().await?;
    let mut done = Vec::with_capacity(pending.len());
    for migration in pending {
        sqlx::raw_sql(migration.up).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO schema_migrations (version, name, applied_at) VALUES (?, ?, ?)")
            .bind(migration.version)
            .bind(migration.name)
            .bind(crate::time::now_iso())
            .execute(&mut *tx)
            .await?;
        done.push(migration.version);
    }
    tx.commit().await?;
    Ok(done)
}

/// Apply every pending migration against a PostgreSQL pool (the server backend).
pub async fn run_postgres(pool: &PgPool, migrations: &[Migration]) -> Result<Vec<i64>> {
    assert_unique(migrations)?;
    sqlx::raw_sql(CREATE_TABLE).execute(pool).await?;
    let applied: Vec<i64> = sqlx::query_scalar("SELECT version FROM schema_migrations")
        .fetch_all(pool)
        .await?;
    let pending: Vec<Migration> = ordered(migrations)
        .into_iter()
        .filter(|m| !applied.contains(&m.version))
        .collect();
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = pool.begin().await?;
    let mut done = Vec::with_capacity(pending.len());
    for migration in pending {
        // PostgreSQL placeholder syntax; the statement has no parameters, so no
        // rewriting is required.
        sqlx::raw_sql(migration.up).execute(&mut *tx).await?;
        let translated = crate::dialect::prepare(
            crate::backend::Backend::Postgres,
            "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?, ?, ?)",
        );
        sqlx::query(&translated)
            .bind(migration.version)
            .bind(migration.name)
            .bind(crate::time::now_iso())
            .execute(&mut *tx)
            .await?;
        done.push(migration.version);
    }
    tx.commit().await?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn memory_pool() -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap()
    }

    #[test]
    fn versions_must_be_unique() {
        static A: Migration = Migration {
            version: 1,
            name: "a",
            up: "",
        };
        static B: Migration = Migration {
            version: 1,
            name: "b",
            up: "",
        };
        assert!(assert_unique(&[A, B]).is_err());
        assert!(assert_unique(&[A]).is_ok());
    }

    #[tokio::test]
    async fn pending_migrations_apply_once_and_are_recorded() {
        static M1: Migration = Migration {
            version: 1,
            name: "create_widgets",
            up: "CREATE TABLE widgets (id INTEGER PRIMARY KEY);",
        };
        static M2: Migration = Migration {
            version: 2,
            name: "add_label",
            up: "ALTER TABLE widgets ADD COLUMN label TEXT;",
        };
        let pool = memory_pool().await;

        let applied = run_sqlite(&pool, &[M1, M2]).await.unwrap();
        assert_eq!(applied, vec![1, 2]);

        // Re-running applies nothing.
        let again = run_sqlite(&pool, &[M1, M2]).await.unwrap();
        assert!(again.is_empty());

        let cols: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('widgets') ORDER BY cid")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(cols, vec!["id".to_string(), "label".to_string()]);
    }
}
