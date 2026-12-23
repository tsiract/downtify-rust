//! Error taxonomy for the download pipeline.
//!
//! Every failure funnels through one type so a caller can decide between "fail
//! this job" (a stable code recorded on the failed row, `FAIL-101`) and "try
//! again later" (a pause, `FAIL-104`).

use std::path::PathBuf;

use thiserror::Error;

/// Anything that can go wrong while running the download pipeline.
#[derive(Debug, Error)]
pub enum DownloadError {
    /// A persistence operation failed.
    #[error(transparent)]
    Db(#[from] downtify_db::DbError),

    /// Resolving or matching a source failed.
    #[error(transparent)]
    Source(#[from] downtify_sources::SourceError),

    /// A filesystem operation on the staging or library folders failed.
    #[error("io error at {path}: {source}")]
    Io {
        /// The path the operation was applied to.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },

    /// A job produced no acceptable audio match (`FAIL-108`).
    #[error("no acceptable match: {0}")]
    NoMatch(String),

    /// An external tool (yt-dlp, ffmpeg) failed.
    #[error("{tool} failed: {detail}")]
    Driver {
        /// The tool's name.
        tool: &'static str,
        /// Its exit status and last output.
        detail: String,
    },

    /// Anything else worth surfacing as-is.
    #[error("{0}")]
    Message(String),
}

impl DownloadError {
    /// Wrap an I/O error together with the path it happened on.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        DownloadError::Io {
            path: path.into(),
            source,
        }
    }
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, DownloadError>;
