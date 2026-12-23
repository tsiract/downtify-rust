//! Error taxonomy for the library catalog.

use std::path::PathBuf;

use thiserror::Error;

/// Anything that can go wrong while maintaining the library catalog.
#[derive(Debug, Error)]
pub enum LibraryError {
    /// A persistence operation failed.
    #[error(transparent)]
    Db(#[from] downtify_db::DbError),

    /// A filesystem operation failed.
    #[error("io error at {path}: {source}")]
    Io {
        /// The path the operation was applied to.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },

    /// A tagging / cover / M3U operation failed.
    #[error(transparent)]
    Tagging(#[from] downtify_tagging::TaggingError),

    /// Anything else worth surfacing as-is.
    #[error("{0}")]
    Message(String),
}

impl LibraryError {
    /// Wrap an I/O error together with the path it happened on.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        LibraryError::Io {
            path: path.into(),
            source,
        }
    }
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, LibraryError>;
