//! A backend-neutral connection, row and value abstraction (DATA-00-3).
//!
//! Store code is written **once**: it prepares SQL with `?` placeholders through
//! [`dialect::prepare`] and binds [`Value`]s. This type hides which concrete
//! pool — SQLite or PostgreSQL — is behind it, and which driver-specific row
//! type comes back, so no store branches on the backend.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sqlx::Row as _;
use sqlx::postgres::{PgPool, PgRow};
use sqlx::sqlite::{SqlitePool, SqliteRow};

use crate::backend::Backend;
use crate::dialect;
use crate::error::{DbError, Result};

/// One bound parameter.
///
/// The schema needs a handful of shapes: 64-bit integers (ids, counts, flags),
/// 64-bit floats (`duration` and other `REAL` columns), text, and a SQL NULL in
/// a text column. Booleans are stored as integers, the way both backends
/// already keep them.
#[derive(Debug, Clone)]
pub enum Value {
    /// A SQL NULL (always bound to a text/`NULL`-able column).
    Null,
    /// A 64-bit integer.
    Int(i64),
    /// A 64-bit float (a `REAL` / `double precision` column).
    Float(f64),
    /// A text value.
    Text(String),
}

impl Value {
    /// An integer value.
    pub fn int(n: i64) -> Value {
        Value::Int(n)
    }

    /// A float value.
    pub fn float(n: f64) -> Value {
        Value::Float(n)
    }

    /// A text value from anything string-like.
    pub fn text(s: impl Into<String>) -> Value {
        Value::Text(s.into())
    }

    /// A text value that may be NULL.
    pub fn opt_text(s: Option<String>) -> Value {
        match s {
            Some(text) => Value::Text(text),
            None => Value::Null,
        }
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Self {
        Value::Int(n)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Int(if b { 1 } else { 0 })
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Text(s.to_string())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Text(s)
    }
}

impl From<Option<String>> for Value {
    fn from(s: Option<String>) -> Self {
        Value::opt_text(s)
    }
}

/// A returned row, from either driver. Columns are read **by name**, so a store
/// never depends on positional layout.
pub enum AnyRow {
    /// A SQLite row.
    Sqlite(SqliteRow),
    /// A PostgreSQL row.
    Postgres(PgRow),
}

impl AnyRow {
    /// A required 64-bit integer column.
    pub fn i64(&self, name: &str) -> Result<i64> {
        match self {
            AnyRow::Sqlite(row) => row.try_get::<i64, _>(name).map_err(DbError::from),
            AnyRow::Postgres(row) => row.try_get::<i64, _>(name).map_err(DbError::from),
        }
    }

    /// A nullable 64-bit integer column.
    pub fn opt_i64(&self, name: &str) -> Result<Option<i64>> {
        match self {
            AnyRow::Sqlite(row) => row.try_get::<Option<i64>, _>(name).map_err(DbError::from),
            AnyRow::Postgres(row) => row.try_get::<Option<i64>, _>(name).map_err(DbError::from),
        }
    }

    /// A required 64-bit float column.
    pub fn f64(&self, name: &str) -> Result<f64> {
        match self {
            AnyRow::Sqlite(row) => row.try_get::<f64, _>(name).map_err(DbError::from),
            AnyRow::Postgres(row) => row.try_get::<f64, _>(name).map_err(DbError::from),
        }
    }

    /// A nullable 64-bit float column (a `REAL` / `double precision` that may
    /// be SQL NULL, e.g. the trash journal's `expires` / `moved`).
    pub fn opt_f64(&self, name: &str) -> Result<Option<f64>> {
        match self {
            AnyRow::Sqlite(row) => row.try_get::<Option<f64>, _>(name).map_err(DbError::from),
            AnyRow::Postgres(row) => row.try_get::<Option<f64>, _>(name).map_err(DbError::from),
        }
    }

    /// A required text column.
    pub fn text(&self, name: &str) -> Result<String> {
        match self {
            AnyRow::Sqlite(row) => row.try_get::<String, _>(name).map_err(DbError::from),
            AnyRow::Postgres(row) => row.try_get::<String, _>(name).map_err(DbError::from),
        }
    }

    /// A nullable text column.
    pub fn opt_text(&self, name: &str) -> Result<Option<String>> {
        match self {
            AnyRow::Sqlite(row) => row
                .try_get::<Option<String>, _>(name)
                .map_err(DbError::from),
            AnyRow::Postgres(row) => row
                .try_get::<Option<String>, _>(name)
                .map_err(DbError::from),
        }
    }
}

/// Bind the prepared `?`-statement's arguments in order.
macro_rules! bind_all {
    ($query:expr, $args:expr) => {{
        let mut query = $query;
        for value in $args {
            query = match value {
                Value::Null => query.bind(Option::<String>::None),
                Value::Int(n) => query.bind(*n),
                Value::Float(n) => query.bind(*n),
                Value::Text(s) => query.bind(s.clone()),
            };
        }
        query
    }};
}

/// A handle to whichever pool is active, that a store runs prepared SQL against.
#[derive(Clone)]
pub struct Conn {
    backend: Backend,
    sqlite: Option<SqlitePool>,
    postgres: Option<PgPool>,
    /// Counts the statements this handle runs, shared with its [`crate::Db`] —
    /// the fixed-query-count invariants (a report runs *N* queries however many
    /// rows there are) are testable because of it.
    count: Arc<AtomicU64>,
}

impl Conn {
    /// Wrap a SQLite pool.
    pub fn sqlite(pool: SqlitePool, count: Arc<AtomicU64>) -> Self {
        Conn {
            backend: Backend::Sqlite,
            sqlite: Some(pool),
            postgres: None,
            count,
        }
    }

    /// Wrap a PostgreSQL pool.
    pub fn postgres(pool: PgPool, count: Arc<AtomicU64>) -> Self {
        Conn {
            backend: Backend::Postgres,
            sqlite: None,
            postgres: Some(pool),
            count,
        }
    }

    /// Note that one statement ran.
    fn count_one(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    /// The active backend.
    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Rewrite `sql`'s `?` placeholders for the active backend.
    pub fn prepare(&self, sql: &str) -> String {
        dialect::prepare(self.backend, sql)
    }

    /// Run a statement, returning the number of rows affected.
    pub async fn execute(&self, sql: &str, args: &[Value]) -> Result<u64> {
        self.count_one();
        let sql = self.prepare(sql);
        let affected = match (&self.sqlite, &self.postgres) {
            (Some(pool), _) => bind_all!(sqlx::query(&sql), args)
                .execute(pool)
                .await?
                .rows_affected(),
            (_, Some(pool)) => bind_all!(sqlx::query(&sql), args)
                .execute(pool)
                .await?
                .rows_affected(),
            _ => 0,
        };
        Ok(affected)
    }

    /// Run a statement and return the first row, if any.
    pub async fn fetch_optional(&self, sql: &str, args: &[Value]) -> Result<Option<AnyRow>> {
        self.count_one();
        let sql = self.prepare(sql);
        let row = match (&self.sqlite, &self.postgres) {
            (Some(pool), _) => bind_all!(sqlx::query(&sql), args)
                .fetch_optional(pool)
                .await?
                .map(AnyRow::Sqlite),
            (_, Some(pool)) => bind_all!(sqlx::query(&sql), args)
                .fetch_optional(pool)
                .await?
                .map(AnyRow::Postgres),
            _ => None,
        };
        Ok(row)
    }

    /// Run a statement and return every row.
    pub async fn fetch_all(&self, sql: &str, args: &[Value]) -> Result<Vec<AnyRow>> {
        self.count_one();
        let sql = self.prepare(sql);
        let rows = match (&self.sqlite, &self.postgres) {
            (Some(pool), _) => bind_all!(sqlx::query(&sql), args)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(AnyRow::Sqlite)
                .collect(),
            (_, Some(pool)) => bind_all!(sqlx::query(&sql), args)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(AnyRow::Postgres)
                .collect(),
            _ => Vec::new(),
        };
        Ok(rows)
    }

    /// Run an `INSERT` and return the new row's integer identity.
    ///
    /// SQLite answers `last_insert_rowid()` on the **same** connection as the
    /// insert; PostgreSQL gets `RETURNING id` appended (DATA-00-4).
    pub async fn insert_returning_id(&self, sql: &str, args: &[Value]) -> Result<i64> {
        self.count_one();
        match (&self.sqlite, &self.postgres) {
            (Some(pool), _) => {
                let sql = self.prepare(sql);
                let mut conn = pool.acquire().await?;
                bind_all!(sqlx::query(&sql), args)
                    .execute(&mut *conn)
                    .await?;
                let id: i64 = sqlx::query_scalar("SELECT last_insert_rowid()")
                    .fetch_one(&mut *conn)
                    .await?;
                Ok(id)
            }
            (_, Some(pool)) => {
                let sql = dialect::insert_returning_id_sql(self.backend, sql);
                let sql = self.prepare(&sql);
                let row = bind_all!(sqlx::query(&sql), args).fetch_one(pool).await?;
                AnyRow::Postgres(row).i64("id")
            }
            _ => Ok(0),
        }
    }

    /// Run a multi-statement script verbatim (schema creation).
    pub async fn execute_script(&self, script: &str) -> Result<()> {
        match (&self.sqlite, &self.postgres) {
            (Some(pool), _) => {
                sqlx::raw_sql(script).execute(pool).await?;
            }
            (_, Some(pool)) => {
                sqlx::raw_sql(script).execute(pool).await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether a table exists.
    pub async fn table_exists(&self, table: &str) -> Result<bool> {
        let sql = dialect::table_exists_sql(self.backend, table);
        let row = self.fetch_optional(&sql, &[]).await?;
        Ok(row.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use crate::backend::DatabaseSettings;
    use crate::group::StoreGroup;
    use std::path::Path;

    #[tokio::test]
    async fn executes_and_reads_back_by_name() {
        let dir = std::env::temp_dir().join(format!("downtify-conn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let conn = db.conn(StoreGroup::Library).await.unwrap();

        conn.execute_script("CREATE TABLE t (id INTEGER PRIMARY KEY, label TEXT, n INTEGER)")
            .await
            .unwrap();
        let id = conn
            .insert_returning_id(
                "INSERT INTO t (label, n) VALUES (?, ?)",
                &[Value::text("hello"), Value::int(7)],
            )
            .await
            .unwrap();
        assert!(id > 0);

        let row = conn
            .fetch_optional("SELECT label, n FROM t WHERE id = ?", &[Value::int(id)])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.text("label").unwrap(), "hello");
        assert_eq!(row.i64("n").unwrap(), 7);

        // A nullable column round-trips as NULL.
        conn.execute(
            "INSERT INTO t (label, n) VALUES (?, ?)",
            &[Value::Null, Value::int(1)],
        )
        .await
        .unwrap();
        let row = conn
            .fetch_optional("SELECT label FROM t WHERE n = ?", &[Value::int(1)])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.opt_text("label").unwrap(), None);

        assert!(conn.table_exists("t").await.unwrap());
        assert!(!conn.table_exists("nope").await.unwrap());

        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }
}
