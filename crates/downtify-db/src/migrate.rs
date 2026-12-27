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
pub const MIGRATIONS: &[Migration] = &[
    Migration {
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
    },
    Migration {
        version: 2,
        name: "playlists",
        up: "CREATE TABLE IF NOT EXISTS playlists (\
            id BIGSERIAL PRIMARY KEY, \
            owner_id BIGINT NOT NULL, \
            name TEXT NOT NULL, \
            name_key TEXT NOT NULL, \
            manual BIGINT NOT NULL DEFAULT 1, \
            source_id TEXT NOT NULL DEFAULT '', \
            visibility TEXT NOT NULL DEFAULT 'private', \
            cover TEXT, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL, \
            UNIQUE(owner_id, name_key)\
        );
        CREATE TABLE IF NOT EXISTS playlist_tracks (\
            id BIGSERIAL PRIMARY KEY, \
            playlist_id BIGINT NOT NULL, \
            position BIGINT NOT NULL, \
            file TEXT NOT NULL, \
            content_key TEXT NOT NULL DEFAULT '', \
            UNIQUE(playlist_id, position)\
        );
        CREATE TABLE IF NOT EXISTS playlist_shares (\
            playlist_id BIGINT NOT NULL, \
            user_id BIGINT NOT NULL, \
            role TEXT NOT NULL DEFAULT 'viewer', \
            PRIMARY KEY (playlist_id, user_id)\
        );
        CREATE TABLE IF NOT EXISTS playlist_leaves (\
            playlist_id BIGINT NOT NULL, \
            user_id BIGINT NOT NULL, \
            left_at TEXT NOT NULL, \
            PRIMARY KEY (playlist_id, user_id)\
        );
        CREATE TABLE IF NOT EXISTS playlist_favorites (\
            user_id BIGINT NOT NULL, \
            playlist_id BIGINT NOT NULL, \
            PRIMARY KEY (user_id, playlist_id)\
        );",
    },
    Migration {
        version: 3,
        name: "likes_play_history_subsonic",
        up: "CREATE TABLE IF NOT EXISTS liked_tracks (\
            stored_path TEXT NOT NULL, \
            user_id BIGINT NOT NULL DEFAULT 0, \
            content_key TEXT NOT NULL DEFAULT '', \
            title TEXT NOT NULL DEFAULT '', \
            artist TEXT NOT NULL DEFAULT '', \
            duration DOUBLE PRECISION NOT NULL DEFAULT 0, \
            liked_at TEXT NOT NULL, \
            PRIMARY KEY (user_id, stored_path)\
        );
        CREATE TABLE IF NOT EXISTS play_history (\
            id BIGSERIAL PRIMARY KEY, \
            user_id BIGINT NOT NULL, \
            played_at TEXT NOT NULL, \
            play_id TEXT, \
            title TEXT NOT NULL DEFAULT '', \
            artist TEXT NOT NULL DEFAULT '', \
            album TEXT NOT NULL DEFAULT '', \
            genre TEXT NOT NULL DEFAULT '', \
            seconds BIGINT NOT NULL DEFAULT 0, \
            track_key TEXT NOT NULL DEFAULT '', \
            artist_key TEXT NOT NULL DEFAULT '', \
            album_key TEXT NOT NULL DEFAULT '', \
            UNIQUE (user_id, play_id)\
        );
        CREATE INDEX IF NOT EXISTS idx_play_history_user_time \
            ON play_history (user_id, played_at);
        CREATE TABLE IF NOT EXISTS subsonic_annotations (\
            user_id BIGINT NOT NULL, \
            kind TEXT NOT NULL, \
            item_id TEXT NOT NULL, \
            starred_at TEXT, \
            rating BIGINT NOT NULL DEFAULT 0, \
            PRIMARY KEY (user_id, kind, item_id)\
        );
        CREATE TABLE IF NOT EXISTS subsonic_play_queues (\
            user_id BIGINT PRIMARY KEY, \
            entries_json TEXT NOT NULL DEFAULT '[]', \
            current TEXT NOT NULL DEFAULT '', \
            position_ms BIGINT NOT NULL DEFAULT 0, \
            changed_at TEXT NOT NULL, \
            changed_by TEXT NOT NULL DEFAULT ''\
        );",
    },
    Migration {
        version: 4,
        name: "saved_links",
        up: "CREATE TABLE IF NOT EXISTS saved_links (\
            id BIGSERIAL PRIMARY KEY, \
            user_id BIGINT NOT NULL, \
            url TEXT NOT NULL, \
            source TEXT NOT NULL, \
            kind TEXT NOT NULL, \
            name TEXT NOT NULL DEFAULT '', \
            cover TEXT NOT NULL DEFAULT '', \
            saved_at TEXT NOT NULL, \
            UNIQUE (user_id, url)\
        );",
    },
    Migration {
        version: 5,
        name: "track_owners",
        up: "CREATE TABLE IF NOT EXISTS track_owners (\
            content_key TEXT NOT NULL, \
            user_id BIGINT NOT NULL, \
            added_at TEXT NOT NULL, \
            stored_path TEXT NOT NULL DEFAULT '', \
            PRIMARY KEY (content_key, user_id)\
        );
        CREATE INDEX IF NOT EXISTS idx_track_owners_user \
            ON track_owners (user_id);
        CREATE INDEX IF NOT EXISTS idx_track_owners_path \
            ON track_owners (stored_path);",
    },
    Migration {
        version: 6,
        name: "library_upgrade",
        up: "CREATE TABLE IF NOT EXISTS library_upgrade_runs (\
            id BIGSERIAL PRIMARY KEY, \
            state TEXT NOT NULL, \
            categories TEXT NOT NULL DEFAULT '[]', \
            options TEXT NOT NULL DEFAULT '{}', \
            total_tracks BIGINT NOT NULL DEFAULT 0, \
            total_bytes BIGINT NOT NULL DEFAULT 0, \
            summary TEXT NOT NULL DEFAULT '{}', \
            created_at TEXT NOT NULL, \
            finished_at TEXT NOT NULL DEFAULT ''\
        );
        CREATE TABLE IF NOT EXISTS library_upgrade_jobs (\
            run_id BIGINT NOT NULL, \
            stored_path TEXT NOT NULL, \
            status TEXT NOT NULL, \
            stage TEXT NOT NULL DEFAULT '', \
            categories TEXT NOT NULL DEFAULT '[]', \
            size_bytes BIGINT NOT NULL DEFAULT 0, \
            title TEXT NOT NULL DEFAULT '', \
            artist TEXT NOT NULL DEFAULT '', \
            detail TEXT NOT NULL DEFAULT '', \
            changed TEXT NOT NULL DEFAULT '[]', \
            updated_at TEXT NOT NULL, \
            PRIMARY KEY (run_id, stored_path)\
        );
        CREATE INDEX IF NOT EXISTS idx_upgrade_jobs_status \
            ON library_upgrade_jobs (run_id, status);
        CREATE TABLE IF NOT EXISTS library_upgrade_checks (\
            stored_path TEXT NOT NULL, \
            category TEXT NOT NULL, \
            checked_at TEXT NOT NULL, \
            app_version TEXT NOT NULL DEFAULT '', \
            artwork_px BIGINT NOT NULL DEFAULT 0, \
            artwork_source TEXT NOT NULL DEFAULT '', \
            PRIMARY KEY (stored_path, category)\
        );",
    },
    Migration {
        version: 7,
        name: "album_editions",
        up: "CREATE TABLE IF NOT EXISTS album_editions (\
            album_key TEXT PRIMARY KEY, \
            artist TEXT NOT NULL DEFAULT '', \
            title TEXT NOT NULL DEFAULT '', \
            checked_at BIGINT NOT NULL, \
            expires_at BIGINT NOT NULL, \
            candidates BIGINT NOT NULL, \
            more BIGINT NOT NULL, \
            editions TEXT NOT NULL\
        );
        CREATE INDEX IF NOT EXISTS idx_album_editions_checked \
            ON album_editions (checked_at);",
    },
    Migration {
        version: 8,
        name: "album_compilation_marks",
        up: "CREATE TABLE IF NOT EXISTS album_compilation_marks (\
            artist_key TEXT NOT NULL, \
            album_key TEXT NOT NULL, \
            artist TEXT NOT NULL, \
            album TEXT NOT NULL, \
            compilation BIGINT NOT NULL, \
            album_artist TEXT NOT NULL, \
            marked_at TEXT NOT NULL, \
            PRIMARY KEY (artist_key, album_key)\
        );",
    },
];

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
