//! Error taxonomy for tagging, lyrics, cover art and ReplayGain.
//!
//! Tagging is best-effort by design (`FAIL-*`, CAP-05): a file that can't be
//! tagged, a lyrics provider that is down or a cover that can't be fetched is
//! logged and skipped, never fatal to the download. The error type still
//! exists so a caller that wants to react can, and so the few genuinely fatal
//! paths (a missing lyrics directory) have a home.

use std::path::PathBuf;

use thiserror::Error;

/// Anything that can go wrong while tagging, fetching lyrics or writing tags.
#[derive(Debug, Error)]
pub enum TaggingError {
    /// A filesystem operation failed.
    #[error("io error at {path}: {source}")]
    Io {
        /// The path the operation was applied to.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },

    /// Reading or writing an audio file's tags failed (`lofty`).
    #[error("tag error at {path}: {source}")]
    Tag {
        /// The audio file.
        path: PathBuf,
        /// The underlying tag failure.
        #[source]
        source: lofty::error::LoftyError,
    },

    /// An outbound HTTP request failed.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    /// A lyrics or cover response could not be understood.
    #[error("{0}")]
    Message(String),
}

impl TaggingError {
    /// Wrap an I/O error together with the path it happened on.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        TaggingError::Io {
            path: path.into(),
            source,
        }
    }

    /// Wrap a tag error together with the file it happened on.
    pub fn tag(path: impl Into<PathBuf>, source: lofty::error::LoftyError) -> Self {
        TaggingError::Tag {
            path: path.into(),
            source,
        }
    }

    /// A free-form error message (an unexpected response, a missing tag).
    pub fn message(message: impl Into<String>) -> Self {
        TaggingError::Message(message.into())
    }
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, TaggingError>;
