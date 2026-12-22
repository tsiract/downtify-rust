//! Static surfaces: the library audio mount, the file route it backs, and the
//! compiled SPA.
//!
//! Reproduces `downtify/web/static.py` (see
//! `api-contracts/16-file-routes.md` §"Static mounts") for the documented
//! slice: library audio is served with HTTP `Range` (through
//! `tower_http::services::ServeFile`), hashed files under `assets/` carry
//! `Cache-Control: public, max-age=31536000, immutable`, `index.html` is
//! `no-cache`, and an unknown path falls back to the shell so SPA routing
//! works.

use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use downtify_core::paths::{confine, guess_mime, is_trashed, resolve_library_file};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::error::ApiError;
use crate::state::AppState;

/// `Cache-Control` for the hashed files under `assets/`.
pub const IMMUTABLE_ASSET: &str = "public, max-age=31536000, immutable";

/// `Cache-Control` for the SPA shell.
pub const NO_CACHE: &str = "no-cache";

/// `GET /media/{*path}` — read a file by its library path (covers the folders
/// the `/downloads` mount cannot reach).
pub async fn serve_media(
    State(state): State<AppState>,
    UrlPath(path): UrlPath<String>,
    request: Request,
) -> Response {
    serve_library(&state, &path, request).await
}

/// `GET /downloads/{*path}` — the library audio mount. Old playback URLs keep
/// working because a lookup falls back to the shared file resolution.
pub async fn serve_download(
    State(state): State<AppState>,
    UrlPath(path): UrlPath<String>,
    request: Request,
) -> Response {
    serve_library(&state, &path, request).await
}

async fn serve_library(state: &AppState, path: &str, request: Request) -> Response {
    let Some(full) = resolve_library_file(&state.paths.download_dir, path) else {
        return ApiError::NotFound("File not found".into()).into_response();
    };
    serve_file_range(full, request).await
}

/// Serve one file with `Range` support.
async fn serve_file_range(path: PathBuf, request: Request) -> Response {
    match ServeFile::new(&path).oneshot(request).await {
        Ok(response) => response.into_response(),
        Err(_) => ApiError::Internal("could not serve file".into()).into_response(),
    }
}

/// The SPA fallback: an exact file, else the shell, with the caching rules the
/// contract names.
pub async fn serve_spa(State(state): State<AppState>, request: Request) -> Response {
    let root = state.paths.web_gui_location.clone();
    let relative = request.uri().path().trim_start_matches('/').to_string();

    // A hashed asset must resolve exactly; a miss is a real 404.
    if relative.starts_with("assets/") {
        return match confine(&root, &relative) {
            Some(full) if full.is_file() => file_response(full, Some(IMMUTABLE_ASSET)).await,
            _ => ApiError::NotFound("Not found".into()).into_response(),
        };
    }

    if !relative.is_empty()
        && let Some(full) = confine(&root, &relative)
        && full.is_file()
        && !is_trashed(&full)
    {
        let mime = guess_mime(&full);
        let cache = if mime.starts_with("text/html") {
            Some(NO_CACHE)
        } else {
            None
        };
        return file_response(full, cache).await;
    }

    // Unknown path: the shell, so client-side routing works.
    file_response(root.join("index.html"), Some(NO_CACHE)).await
}

async fn file_response(path: PathBuf, cache: Option<&'static str>) -> Response {
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mime = guess_mime(&path);
            let mut response = Response::builder()
                .status(StatusCode::OK)
                .header(
                    CONTENT_TYPE,
                    HeaderValue::from_str(&mime)
                        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
                )
                .body(Body::from(bytes))
                .expect("file response builds");
            if let Some(value) = cache {
                response
                    .headers_mut()
                    .insert(CACHE_CONTROL, HeaderValue::from_static(value));
            }
            response
        }
        Err(_) => ApiError::NotFound("Not found".into()).into_response(),
    }
}
