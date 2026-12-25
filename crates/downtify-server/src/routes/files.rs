//! The raw library file surface (`API-32`).
//!
//! Reproduces `downtify/web/routes/files.py` (see
//! `api-contracts/16-file-routes.md`): enumerate the library, read a file,
//! download a selection as a streamed ZIP, delete tracks, and read lyrics and
//! cover art. These paths are part of the historical web surface, so the
//! method+path pairs must not change. Access is enforced by the auth middleware
//! (`client` for the reads, `user` for delete and the archive).

use crate::routes::api_path;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::extract::Path as UrlPath;
use axum::extract::{Extension, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_core::paths::{guess_mime, resolve_library_file};

use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::library::{self, TrackFilter, TrackRow};
use crate::media::archive::{self, MAX_ARCHIVE_FILES};
use crate::state::AppState;

/// Cap on one batch delete, mirroring the archive cap (`library/delete.py`).
pub const MAX_BATCH_DELETE: usize = 2000;

/// A resolved cover image is cacheable for a day (`files.py:386-437`).
const COVER_CACHE: &str = "public, max-age=86400";

/// A playlist sidecar may be replaced in place, so it is always revalidated.
const PLAYLIST_COVER_CACHE: &str = "no-cache";

/// The library file routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/list", get(list))
        .route("/playlists", get(playlists))
        .route("/tracks", get(tracks))
        .route("/media/{*path}", get(crate::static_files::serve_media))
        .route(
            "/downloads/{*path}",
            get(crate::static_files::serve_download),
        )
        .route(&api_path("/library/archive"), post(prepare_archive))
        .route(&api_path("/library/archive/{token}"), get(download_archive))
        .route("/delete", delete(delete_one))
        .route("/delete/batch", delete(delete_batch))
        .route("/lyrics", get(lyrics))
        .route("/cover", get(cover))
        .route("/playlist-cover", get(playlist_cover))
}

/// `GET /list` — every playable file under the library root, as sorted
/// library-relative paths.
async fn list(State(state): State<AppState>) -> Json<Vec<String>> {
    Json(library::list_paths(&state.paths.download_dir))
}

/// `GET /playlists` — the playlists the caller may see, each with its
/// `files`/`count`/`added`/`cover` and its sharing and ownership flags
/// (`access.playlists_for_request`). This is the **same** visibility-aware
/// listing the native playlist API carries, so the SPA and the Subsonic
/// bridge read one answer (`DEV-16`, `DEV-17`).
async fn playlists(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    crate::routes::playlists::listing(&state, &principal).await
}

/// The filters `GET /tracks` accepts.
#[derive(Debug, Deserialize)]
struct TracksQuery {
    playlist: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    q: Option<String>,
    #[serde(default)]
    limit: usize,
}

/// `GET /tracks` — metadata rows, filtered by the documented query parameters.
async fn tracks(
    State(state): State<AppState>,
    Query(query): Query<TracksQuery>,
) -> Json<Vec<TrackRow>> {
    let filter = TrackFilter {
        playlist: query.playlist,
        artist: query.artist,
        album: query.album,
        q: query.q,
        limit: query.limit,
    };
    Json(library::query_tracks(&state.paths.download_dir, &filter))
}

/// A request body carrying a list of library paths.
#[derive(Debug, Deserialize)]
struct FilesBody {
    #[serde(default)]
    files: Vec<String>,
}

/// `POST /api/library/archive` — resolve a selection and hand back a ticket.
async fn prepare_archive(
    State(state): State<AppState>,
    Json(body): Json<FilesBody>,
) -> Result<Json<Value>, ApiError> {
    let files: Vec<String> = body
        .files
        .into_iter()
        .filter(|file| !file.trim().is_empty())
        .collect();
    if files.is_empty() {
        return Err(ApiError::BadRequest("No files selected".into()));
    }
    if files.len() > MAX_ARCHIVE_FILES {
        return Err(ApiError::PayloadTooLarge(format!(
            "At most {MAX_ARCHIVE_FILES} files"
        )));
    }

    let root = &state.paths.download_dir;
    let entries: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter_map(|stored| {
            let full = resolve_library_file(root, &stored)?;
            Some((stored, full))
        })
        .collect();
    if entries.is_empty() {
        return Err(ApiError::NotFound("No files found".into()));
    }

    let count = entries.len();
    let token = state.archive.lock().expect("archive lock").create(entries);
    Ok(Json(json!({
        "token": token,
        "count": count,
        "filename": archive::archive_filename(),
    })))
}

/// `GET /api/library/archive/{token}` — stream the ticket's ZIP (single use).
async fn download_archive(
    State(state): State<AppState>,
    UrlPath(token): UrlPath<String>,
) -> Response {
    let entries = state.archive.lock().expect("archive lock").pop(&token);
    match entries {
        Some(entries) if !entries.is_empty() => {
            archive::zip_response(entries, archive::archive_filename())
        }
        _ => ApiError::NotFound("Archive expired or already downloaded".into()).into_response(),
    }
}

/// `?file=` — the query every single-file route takes.
#[derive(Debug, Deserialize)]
struct FileQuery {
    file: String,
}

/// While a recoverable trash is configured, deletion is a two-step affair: the
/// trash routes answer it instead, so `/delete` refuses
/// (`trash_confirmation_required`, `files.py`).
fn refuse_when_trash_configured(state: &AppState) -> ApiResult<()> {
    if state.library_trash.is_some() {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "trash_confirmation_required",
        });
    }
    Ok(())
}

/// `DELETE /delete?file=...` — remove one track from disk.
async fn delete_one(
    State(state): State<AppState>,
    Query(query): Query<FileQuery>,
) -> Result<Json<Value>, ApiError> {
    refuse_when_trash_configured(&state)?;
    let full = resolve_library_file(&state.paths.download_dir, &query.file)
        .ok_or_else(|| ApiError::NotFound("File not found".into()))?;
    match std::fs::remove_file(&full) {
        Ok(()) => Ok(Json(json!({ "deleted": true }))),
        Err(err) => Ok(Json(json!({ "deleted": false, "error": err.to_string() }))),
    }
}

/// `DELETE /delete/batch` — remove many tracks; one bad path does not stop the
/// rest. The selection is deduplicated (order-preserving) and capped.
async fn delete_batch(
    State(state): State<AppState>,
    Json(body): Json<FilesBody>,
) -> Result<Json<Value>, ApiError> {
    refuse_when_trash_configured(&state)?;
    let files = dedupe(body.files);
    if files.len() > MAX_BATCH_DELETE {
        return Err(ApiError::PayloadTooLarge(format!(
            "At most {MAX_BATCH_DELETE} files"
        )));
    }

    let mut deleted = 0u64;
    let mut failed = 0u64;
    let mut results = Vec::with_capacity(files.len());
    for stored in files {
        let outcome = match resolve_library_file(&state.paths.download_dir, &stored) {
            Some(full) => match std::fs::remove_file(&full) {
                Ok(()) => {
                    deleted += 1;
                    json!({ "file": stored, "deleted": true })
                }
                Err(err) => {
                    failed += 1;
                    json!({ "file": stored, "deleted": false, "error": err.to_string() })
                }
            },
            None => {
                failed += 1;
                json!({ "file": stored, "deleted": false, "error": "File not found" })
            }
        };
        results.push(outcome);
    }

    Ok(Json(json!({
        "deleted_count": deleted,
        // Ownership is a later slice: nothing is "released" rather than deleted.
        "released_count": 0,
        "failed_count": failed,
        "results": results,
    })))
}

/// Keep the first occurrence of each non-empty path.
fn dedupe(files: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for file in files {
        let trimmed = file.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

/// `GET /lyrics?file=...` — the `.lrc` sidecar and the embedded lyrics.
async fn lyrics(
    State(state): State<AppState>,
    Query(query): Query<FileQuery>,
) -> Result<Json<Value>, ApiError> {
    let full = resolve_library_file(&state.paths.download_dir, &query.file)
        .ok_or_else(|| ApiError::NotFound("File not found".into()))?;
    let (synced, plain) = library::read_lyrics(&full);
    Ok(Json(json!({
        "synced": synced.unwrap_or_default(),
        "plain": plain.unwrap_or_default(),
    })))
}

/// `GET /cover?file=...&size=...` — the embedded cover art.
///
/// Thumbnail generation belongs to the cover-cache slice; a `size` is accepted
/// and, as the contract allows when only the full image is known, the full
/// image is served with the documented caching.
async fn cover(State(state): State<AppState>, Query(query): Query<FileQuery>) -> Response {
    let full = match resolve_library_file(&state.paths.download_dir, &query.file) {
        Some(full) => full,
        None => return ApiError::NotFound("File not found".into()).into_response(),
    };
    match library::read_cover(&full) {
        Some((bytes, mime)) => image_response(bytes, &mime, COVER_CACHE, etag_seconds(&full)),
        None => ApiError::NotFound("No embedded cover".into()).into_response(),
    }
}

/// `GET /playlist-cover?file=...` — a playlist's sidecar image.
async fn playlist_cover(State(state): State<AppState>, Query(query): Query<FileQuery>) -> Response {
    let full = match library::resolve_playlist_cover(&state.paths.download_dir, &query.file) {
        Some(full) => full,
        None => return ApiError::NotFound("File not found".into()).into_response(),
    };
    match tokio::fs::read(&full).await {
        Ok(bytes) => {
            let mime = guess_mime(&full);
            image_response(bytes, &mime, PLAYLIST_COVER_CACHE, etag_nanos(&full))
        }
        Err(_) => ApiError::NotFound("File not found".into()).into_response(),
    }
}

/// Build an image response with its content type, cache rule and validator.
fn image_response(
    bytes: Vec<u8>,
    mime: &str,
    cache: &'static str,
    etag: Option<String>,
) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(
            CONTENT_TYPE,
            HeaderValue::from_str(mime)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        )
        .header(CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Some(etag) = etag
        && let Ok(value) = HeaderValue::from_str(&etag)
    {
        builder = builder.header(ETAG, value);
    }
    builder
        .body(Body::from(bytes))
        .expect("image response builds")
}

/// `ETag: "<mtime seconds>"` (`files.py:386-437`).
fn etag_seconds(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = modified.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(format!("\"{secs}\""))
}

/// `ETag: "<mtime_ns>"` (`files.py:440-459`).
fn etag_nanos(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("\"{nanos}\""))
}
