//! Shared error type for the core crate.

use std::path::PathBuf;

/// Everything the core layer can fail on.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A configured path could not be created or read.
    #[error("io error at {path}: {source}")]
    Io {
        /// The path the operation was applied to.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },

    /// A requested library path escaped the library roots (traversal) or was
    /// otherwise rejected.
    #[error("unsafe library path: {0}")]
    UnsafePath(String),

    /// A port value was outside the accepted range (or not a number).
    #[error("invalid port: {0}")]
    InvalidPort(String),
}

impl CoreError {
    /// Wrap an I/O error together with the path it happened on.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        CoreError::Io {
            path: path.into(),
            source,
        }
    }
}

/// Convenience alias used across the core crate.
pub type Result<T> = std::result::Result<T, CoreError>;
