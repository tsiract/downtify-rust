//! Error taxonomy for source resolution (`RES-01`, `RES-09`, `RES-17`).
//!
//! The Python package raises a mix of `httpx` errors, `ValueError` and provider
//! `RuntimeError`s at the boundaries; the rebuild funnels every provider failure
//! through one type so the caller (the download orchestrator) can decide between
//! "fail this track" and "try the next source".

use thiserror::Error;

/// Anything that can go wrong while resolving or matching a source.
#[derive(Debug, Error)]
pub enum SourceError {
    /// The outbound request itself failed (DNS, TLS, timeout, non-2xx).
    #[error("outbound request to {url} failed: {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    /// A 2xx response whose body was not the shape the provider documents.
    #[error("unexpected {provider} response: {detail}")]
    Shape {
        provider: &'static str,
        detail: String,
    },

    /// The caller handed us something that is not a URL for this provider.
    #[error("not a {provider} URL: {input}")]
    NotAUrl {
        provider: &'static str,
        input: String,
    },

    /// A provider that needs an operator-supplied endpoint is not configured.
    #[error("{provider} is not configured")]
    NotConfigured { provider: &'static str },

    /// Spotify's embed page says "not found" for a playlist: it is private or
    /// deleted (indistinguishable signed out).
    #[error(
        "Spotify does not show playlist {playlist_id} to anyone signed out: it is private, or it was deleted."
    )]
    PlaylistNotPublic { playlist_id: String },

    /// The provider answered "there is no such thing" (a `404`): the caller
    /// decides whether that is fatal or just "nothing matched".
    #[error("{provider} has no {kind} {id}")]
    NotFound {
        provider: &'static str,
        kind: &'static str,
        id: String,
    },

    /// A provider refused the request in a way the caller must surface as-is.
    #[error("{0}")]
    Message(String),
}

impl SourceError {
    /// Build a [`SourceError::Shape`] with a formatted detail string.
    pub fn shape(provider: &'static str, detail: impl Into<String>) -> Self {
        Self::Shape {
            provider,
            detail: detail.into(),
        }
    }

    /// Wrap a `reqwest` error together with the URL that produced it.
    pub fn http(url: impl Into<String>, source: reqwest::Error) -> Self {
        Self::Http {
            url: url.into(),
            source,
        }
    }

    /// Build a [`SourceError::NotFound`] for a provider's missing entity.
    pub fn not_found(provider: &'static str, kind: &'static str, id: impl Into<String>) -> Self {
        Self::NotFound {
            provider,
            kind,
            id: id.into(),
        }
    }
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, SourceError>;
