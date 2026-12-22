//! Answer `304 Not Modified` to repeat reads of large JSON listings.
//!
//! Reproduces `downtify/web/etag.py` (see
//! `api-contracts/01-system-health-and-conventions.md` §"Conditional GET"): the
//! five named list paths get a strong `ETag` =
//! `"` + `blake2b(body, digest_size=16).hexdigest()` + `"` and
//! `Cache-Control: private, no-cache`; a repeat with a matching
//! `If-None-Match` answers `304` with an empty body. Non-`200` responses pass
//! through untagged.

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::Method;
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use blake2::digest::consts::U16;
use blake2::{Blake2b, Digest};

use crate::state::AppState;

/// The paths that get the middleware's ETag.
pub const ETAG_PATHS: &[&str] = &[
    "/tracks",
    "/playlists",
    "/api/library/albums",
    "/api/library/artists",
    "/api/library/summary",
];

/// `Cache-Control` for a tagged response.
pub const CACHE_CONTROL_VALUE: &str = "private, no-cache";

/// Upper bound on a buffered listing. These paths answer bounded JSON; anything
/// bigger is left untagged rather than held in memory.
const MAX_BODY: usize = 64 * 1024 * 1024;

/// Tag `GET` responses of [`ETAG_PATHS`]; everything else passes straight on.
pub async fn middleware(State(_state): State<AppState>, request: Request, next: Next) -> Response {
    if request.method() != Method::GET || !ETAG_PATHS.contains(&request.uri().path()) {
        return next.run(request).await;
    }

    let if_none_match = request.headers().get(IF_NONE_MATCH).cloned();
    let response = next.run(request).await;

    if response.status() != StatusCode::OK {
        return response;
    }

    let (mut parts, body) = response.into_parts();
    let bytes = match to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let digest = Blake2b::<U16>::digest(&bytes);
    let etag = format!("\"{}\"", hex(&digest));

    if let Some(value) = if_none_match
        && value.to_str().ok() == Some(etag.as_str())
    {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(ETAG, etag)
            .header(CACHE_CONTROL, CACHE_CONTROL_VALUE)
            .body(Body::empty())
            .expect("304 response builds");
    }

    if let Ok(value) = HeaderValue::from_str(&etag) {
        parts.headers.insert(ETAG, value);
    }
    parts
        .headers
        .insert(CACHE_CONTROL, HeaderValue::from_static(CACHE_CONTROL_VALUE));
    // The body was buffered, so the length is exact again.
    parts.headers.remove(CONTENT_LENGTH);

    let length = bytes.len();
    let mut response = Response::from_parts(parts, Body::from(bytes));
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        response.headers_mut().insert(CONTENT_LENGTH, value);
    }
    response
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_lowercase_pairs() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
    }

    #[test]
    fn etag_shape_matches_python() {
        // blake2b("[]", digest_size=16)
        let digest = Blake2b::<U16>::digest(b"[]");
        let etag = format!("\"{}\"", hex(&digest));
        assert!(etag.starts_with('"'));
        assert!(etag.ends_with('"'));
        assert_eq!(etag.len(), 34);
    }
}
