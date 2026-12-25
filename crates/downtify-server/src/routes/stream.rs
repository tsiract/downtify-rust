//! The online-audio streaming routes (`API-11`).
//!
//! Ports `downtify/web/routes/stream.py`:
//!
//! * `GET  /api/stream` — a track's full audio as a fresh, short-lived direct
//!   URL for third-party clients (`?video_id=`).
//! * `GET  /api/stream/file` — that same audio downloaded once into
//!   `<data>/stream_cache` and served from this server with seeking support;
//!   what the web player streams so playback never depends on the browser
//!   reaching YouTube itself.
//! * `POST /api/stream/prefetch` — start caching that audio in the background
//!   and answer `{queued: true}` at once.

use crate::routes::api_path;
use std::path::PathBuf;

use axum::extract::{Query, Request, State};
use axum::http::HeaderValue;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::error::ApiError;
use crate::state::AppState;
use crate::stream::{self, StreamError};

/// The streaming routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/stream"), get(stream_url))
        .route(&api_path("/stream/file"), get(stream_file))
        .route(&api_path("/stream/prefetch"), post(prefetch))
}

/// Map a stream failure onto the documented status (`400`/`503`).
fn stream_error(err: StreamError) -> ApiError {
    match err.status() {
        400 => ApiError::BadRequest(err.detail().to_string()),
        _ => ApiError::ServiceUnavailable(err.detail().to_string()),
    }
}

/// `?video_id=` (+ optional `duration`) — the query the stream routes take.
#[derive(Debug, Deserialize)]
struct StreamQuery {
    #[serde(default)]
    video_id: String,
    #[serde(default)]
    duration: f64,
}

/// `GET /api/stream?video_id=` — a fresh direct-audio URL.
async fn stream_url(Query(query): Query<StreamQuery>) -> Result<Json<Value>, ApiError> {
    if query.video_id.len() > 64 {
        return Err(ApiError::BadRequest("Not a YouTube video id".into()));
    }
    let cookies = stream::resolve_cookies_file();
    let (url, _ext) = stream::stream_url_for_video(&query.video_id, &cookies)
        .await
        .map_err(stream_error)?;
    Ok(Json(json!({ "url": url })))
}

/// `GET /api/stream/file?video_id=&duration=` — the cached audio file.
async fn stream_file(
    State(state): State<AppState>,
    Query(query): Query<StreamQuery>,
    request: Request,
) -> Response {
    match stream_file_inner(&state, query, request).await {
        Ok(response) => response,
        Err(err) => err.into_response(),
    }
}

async fn stream_file_inner(
    state: &AppState,
    query: StreamQuery,
    request: Request,
) -> Result<Response, ApiError> {
    let vid = stream::clean_video_id(&query.video_id).map_err(stream_error)?;
    let limit = max_track_duration_seconds(state);
    if limit > 0 && query.duration > limit as f64 {
        return Err(ApiError::BadRequest(stream::too_long_detail(limit)));
    }
    let Some(cache) = &state.stream_cache else {
        return Err(ApiError::ServiceUnavailable(
            "Streaming is not ready yet".into(),
        ));
    };
    let cookies = stream::resolve_cookies_file();
    let path = cache
        .get(&vid, &cookies, Some(limit))
        .await
        .map_err(stream_error)?;
    let media_type = cache.media_type(&path);
    let filename = format!(
        "{vid}{}",
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default()
    );
    serve_cached(path, media_type, filename, request).await
}

/// `POST /api/stream/prefetch` — cache a video's audio in the background.
async fn prefetch(
    State(state): State<AppState>,
    body: Option<Json<Value>>,
) -> Result<Json<Value>, ApiError> {
    let payload = body.map(|Json(value)| value).unwrap_or(Value::Null);
    let raw = payload
        .get("video_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let vid = stream::clean_video_id(raw).map_err(stream_error)?;
    let Some(cache) = &state.stream_cache else {
        return Err(ApiError::ServiceUnavailable(
            "Streaming is not ready yet".into(),
        ));
    };
    let cache = cache.clone();
    let limit = max_track_duration_seconds(&state);
    let cookies = stream::resolve_cookies_file();
    tokio::spawn(async move {
        if let Err(err) = cache.get(&vid, &cookies, Some(limit)).await {
            tracing::debug!("Stream prefetch failed for videoId={vid}: {err}");
        }
    });
    Ok(Json(json!({ "queued": true })))
}

/// Serve one cached file with `Range` support and the documented headers.
async fn serve_cached(
    path: PathBuf,
    media_type: &str,
    filename: String,
    request: Request,
) -> Result<Response, ApiError> {
    match ServeFile::new(&path).oneshot(request).await {
        Ok(response) => {
            let mut response = response.into_response();
            if let Ok(value) = HeaderValue::from_str(media_type) {
                response.headers_mut().insert(CONTENT_TYPE, value);
            }
            if let Ok(value) =
                HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            {
                response.headers_mut().insert(CONTENT_DISPOSITION, value);
            }
            Ok(response)
        }
        Err(_) => Err(ApiError::Internal("could not serve file".into())),
    }
}

/// The configured duration bound (`0` streams everything).
fn max_track_duration_seconds(state: &AppState) -> u64 {
    state
        .settings
        .get("max_track_duration_seconds")
        .and_then(|value| value.as_u64())
        .unwrap_or(stream::MAX_TRACK_DURATION_SECONDS)
}
