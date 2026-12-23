//! Shared error type for the persistence layer.

use std::path::PathBuf;

/// Everything the persistence layer can fail on.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// A driver-level failure (connection, query, decode).
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),

    /// A file the layer had to touch could not be read or created.
    #[error("io error at {path}: {source}")]
    Io {
        /// The path the operation was applied to.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },

    /// PostgreSQL was selected but no usable connection URL could be resolved.
    #[error("postgres backend selected but no connection URL was found")]
    MissingPostgresUrl,

    /// A configured schema name was not a plain SQL identifier.
    #[error("invalid postgres schema name: {0}")]
    InvalidSchema(String),

    /// A migration registered a duplicate version.
    #[error("duplicate migration version {0}")]
    DuplicateMigration(i64),

    /// The layer itself noticed a broken invariant, not the driver.
    #[error("{0}")]
    Message(String),
}

impl DbError {
    /// Wrap an I/O error together with the path it happened on.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        DbError::Io {
            path: path.into(),
            source,
        }
    }

    /// A free-form error message (a broken invariant a store noticed itself).
    pub fn message(message: impl Into<String>) -> Self {
        DbError::Message(message.into())
    }
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, DbError>;
