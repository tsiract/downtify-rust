//! Backend selection and connection settings.
//!
//! Only one backend is active at a time and the choice is **presence-based**
//! (DATA-00-1): a PostgreSQL URL (`DATABASE_URL`, then `DATABASE_URL_FILE`) or
//! `POSTGRES_HOST` (with friends) turns PostgreSQL on; otherwise the embedded
//! SQLite backend is used. `POSTGRES_USER`/`PASSWORD`/`DB`/`PORT` alone do *not*
//! switch the backend — `POSTGRES_HOST` is the switch. The precedence and the
//! "host is the switch" rule are load-bearing and must not drift.

use std::env;
use std::path::PathBuf;

use downtify_core::config;

use crate::error::{DbError, Result};

/// Which storage backend is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Embedded SQLite, one file per group.
    Sqlite,
    /// A PostgreSQL server, all groups in one database/schema.
    Postgres,
}

impl Backend {
    /// The lowercase name (`sqlite`, `postgres`).
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Sqlite => "sqlite",
            Backend::Postgres => "postgres",
        }
    }
}

/// Which environment variable (if any) chose the PostgreSQL URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlSource {
    /// `DATABASE_URL` held the URL directly.
    DatabaseUrl,
    /// `DATABASE_URL_FILE` pointed at a file holding the URL.
    DatabaseUrlFile,
    /// The URL was assembled from the `POSTGRES_*` parts.
    PostgresHost,
    /// No PostgreSQL URL; the SQLite backend is active.
    None,
}

impl UrlSource {
    /// A label safe to log (never contains a credential-bearing URL).
    pub fn label(self) -> &'static str {
        match self {
            UrlSource::DatabaseUrl => "DATABASE_URL",
            UrlSource::DatabaseUrlFile => "DATABASE_URL_FILE",
            UrlSource::PostgresHost => "POSTGRES_HOST",
            UrlSource::None => "embedded sqlite",
        }
    }
}

/// Pool sizes and timeouts applied to the connection pools.
#[derive(Debug, Clone)]
pub struct DatabaseSettings {
    /// The active backend.
    pub backend: Backend,
    /// Where the SQLite files live (`DATABASE_DIR`, default `/data`).
    pub data_dir: PathBuf,
    /// SQLite pool width (connection reuse for the file backend).
    pub sqlite_pool_max: u32,
    /// PostgreSQL pool width.
    pub postgres_pool_max: u32,
    /// Acquire timeout, in seconds, for a pooled connection.
    pub connect_timeout_secs: u64,
    /// The resolved PostgreSQL URL, if PostgreSQL is active. Never logged.
    pub postgres_dsn: Option<String>,
    /// An optional schema search path (validated as a plain identifier).
    pub search_path: Option<String>,
    /// Which source chose the PostgreSQL URL.
    pub url_source: UrlSource,
}

impl DatabaseSettings {
    /// A plain embedded-SQLite configuration for `data_dir`, used as the safe
    /// fallback when the environment cannot be resolved.
    pub fn sqlite_default(data_dir: PathBuf) -> Self {
        DatabaseSettings {
            backend: Backend::Sqlite,
            data_dir,
            sqlite_pool_max: 5,
            postgres_pool_max: 10,
            connect_timeout_secs: 10,
            postgres_dsn: None,
            search_path: None,
            url_source: UrlSource::None,
        }
    }

    /// Resolve from the process environment.
    pub fn from_env() -> Result<Self> {
        let data_dir = env::var("DATABASE_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(config::storage::DATA_DIR));
        Self::resolve(data_dir, |key| env::var(key).ok())
    }

    /// Resolve from an injected lookup (for tests and callers that pre-read the
    /// environment). `data_dir` is the resolved data directory.
    pub fn resolve(data_dir: PathBuf, get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let nonempty = |key: &str| {
            get(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let sqlite_pool_max = nonempty("DATABASE_POOL_MAX")
            .and_then(|v| v.parse().ok())
            .unwrap_or(5);
        let postgres_pool_max = nonempty("POSTGRES_POOL_MAX")
            .and_then(|v| v.parse().ok())
            .unwrap_or(10);
        let connect_timeout_secs = nonempty("DATABASE_CONNECT_TIMEOUT")
            .and_then(|v| v.parse().ok())
            .unwrap_or(10);
        let search_path = match nonempty("POSTGRES_SCHEMA").or_else(|| nonempty("DATABASE_SCHEMA"))
        {
            Some(schema) => {
                if !is_identifier(&schema) {
                    return Err(DbError::InvalidSchema(schema));
                }
                Some(schema)
            }
            None => None,
        };

        let base = |backend, dsn, url_source| DatabaseSettings {
            backend,
            data_dir: data_dir.clone(),
            sqlite_pool_max,
            postgres_pool_max,
            connect_timeout_secs,
            postgres_dsn: dsn,
            search_path: search_path.clone(),
            url_source,
        };

        if let Some(url) = nonempty("DATABASE_URL") {
            return Ok(base(Backend::Postgres, Some(url), UrlSource::DatabaseUrl));
        }
        if let Some(file) = nonempty("DATABASE_URL_FILE")
            && let Some(url) = read_url_file(&file)?
        {
            return Ok(base(
                Backend::Postgres,
                Some(url),
                UrlSource::DatabaseUrlFile,
            ));
        }
        if let Some(host) = nonempty("POSTGRES_HOST") {
            let url = PostgresParts::from(get).build_url(&host);
            return Ok(base(Backend::Postgres, Some(url), UrlSource::PostgresHost));
        }

        Ok(base(Backend::Sqlite, None, UrlSource::None))
    }
}

/// The `POSTGRES_*` parts that complete a `POSTGRES_HOST`-selected URL.
struct PostgresParts {
    user: String,
    password: String,
    db: String,
    port: String,
}

impl PostgresParts {
    fn from(get: impl Fn(&str) -> Option<String>) -> Self {
        let nonempty = |key: &str| {
            get(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        PostgresParts {
            user: nonempty("POSTGRES_USER").unwrap_or_else(|| "postgres".into()),
            password: nonempty("POSTGRES_PASSWORD").unwrap_or_default(),
            db: nonempty("POSTGRES_DB").unwrap_or_else(|| "downtify".into()),
            port: nonempty("POSTGRES_PORT").unwrap_or_else(|| "5432".into()),
        }
    }

    /// Assemble a `postgres://` URL. The result carries credentials, so it is
    /// never logged or echoed in an error.
    fn build_url(&self, host: &str) -> String {
        let auth = if self.user.is_empty() && self.password.is_empty() {
            String::new()
        } else {
            format!(
                "{}:{}@",
                encode_userinfo(&self.user),
                encode_userinfo(&self.password)
            )
        };
        format!("postgres://{auth}{host}:{}/{db}", self.port, db = self.db)
    }
}

fn read_url_file(path: &str) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents.trim().to_string()).filter(|v| !v.is_empty())),
        // A missing URL file is not an error: the layer falls through to the
        // next source (or SQLite), exactly like the file backend.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(DbError::io(path, err)),
    }
}

/// Whether `value` is a plain `[A-Za-z_][A-Za-z0-9_]*` identifier.
fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Percent-encode a URL userinfo component (user or password).
fn encode_userinfo(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn settings(pairs: &[(&str, &str)]) -> DatabaseSettings {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        DatabaseSettings::resolve(PathBuf::from("/data"), |k| map.get(k).cloned()).unwrap()
    }

    #[test]
    fn defaults_to_sqlite() {
        let s = settings(&[]);
        assert_eq!(s.backend, Backend::Sqlite);
        assert_eq!(s.url_source, UrlSource::None);
        assert!(s.postgres_dsn.is_none());
    }

    #[test]
    fn parts_alone_do_not_switch_backend() {
        let s = settings(&[
            ("POSTGRES_USER", "downtify"),
            ("POSTGRES_PASSWORD", "secret"),
            ("POSTGRES_DB", "downtify"),
            ("POSTGRES_PORT", "5432"),
        ]);
        assert_eq!(s.backend, Backend::Sqlite);
    }

    #[test]
    fn host_switches_backend_and_wins_over_parts() {
        let s = settings(&[
            ("POSTGRES_HOST", "db.internal"),
            ("POSTGRES_USER", "downtify"),
            ("POSTGRES_PASSWORD", "p@ss"),
            ("POSTGRES_DB", "music"),
            ("POSTGRES_PORT", "6000"),
        ]);
        assert_eq!(s.backend, Backend::Postgres);
        assert_eq!(s.url_source, UrlSource::PostgresHost);
        assert_eq!(
            s.postgres_dsn.as_deref(),
            Some("postgres://downtify:p%40ss@db.internal:6000/music")
        );
    }

    #[test]
    fn database_url_wins_over_host() {
        let s = settings(&[
            ("DATABASE_URL", "postgres://u:p@primary:5432/db"),
            ("POSTGRES_HOST", "other"),
        ]);
        assert_eq!(s.url_source, UrlSource::DatabaseUrl);
        assert_eq!(
            s.postgres_dsn.as_deref(),
            Some("postgres://u:p@primary:5432/db")
        );
    }

    #[test]
    fn rejects_non_identifier_schema() {
        let err = DatabaseSettings::resolve(PathBuf::from("/data"), |k| {
            (k == "POSTGRES_SCHEMA").then(|| "public; drop".to_string())
        });
        assert!(matches!(err, Err(DbError::InvalidSchema(_))));
    }
}
