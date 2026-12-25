//! The music-video routes (`API-05-05`…`API-05-12`).
//!
//! Ports the music-video half of `downtify/web/routes/downloads.py`:
//!
//! * `GET  /api/music-video` — the video saved for one library song
//!   (`API-05-05`), measured the first time it is asked;
//! * `GET  /api/music-video/file` — that video's file, seekable
//!   (`API-05-06`);
//! * `GET  /api/music-videos` — every saved video the caller may see, the most
//!   recent first, with its poster and length (`API-05-07`);
//! * `GET  /api/music-video/poster` — a picture taken from the video, JPEG
//!   (`API-05-08`);
//! * `GET  /api/music-video/search` — YouTube Music's music videos for a query,
//!   each with the library song it belongs to (`API-05-09`);
//! * `GET  /api/music-video/preview` — a small MP4 of a candidate video, from
//!   the preview cache (`API-05-10`);
//! * `GET  /api/music-video/song` — the song a music video belongs to, as a row
//!   `POST /api/download/url` accepts (`API-05-11`);
//! * `POST /api/music-video/download` — save a hand-picked video as a song's
//!   music video (`API-05-12`).
//!
//! The router is a library-only remote set, mounted behind `library_only`, like
//! `routes::downloads`: a `POST` answers `409` while the app serves a read-only
//! library. Replacing a song's video is admin-only, enforced inside the handler
//! (`403` otherwise). The storage-quota guard (`quota.ensure_storage_quota`) is
//! wired (an out-of-space account is answered `507`); the stream-fetch traffic
//! record is skipped: no per-file traffic infrastructure exists on this rebuild
//! yet.

use crate::routes::api_path;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Extension, Query, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use downtify_core::paths::guess_mime;
use downtify_db::store::MusicVideos;
use downtify_library::catalog::Entry;
use downtify_library::library_context::{
    LibraryContext, listing_for_request, resolve_library_file, resolve_library_video,
};
use downtify_library::matcher::LibraryMatcher;
use downtify_library::music_video::{Crop, detect_crop, format_crop, parse_crop};
use downtify_sources::music_video::{VideoCard, find_song, search_videos, valid_video_id};
use downtify_sources::song::Song;
use downtify_sources::ytmusic_search::InnerTubeSearch;

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::quota::{QuotaContext, ensure_storage_quota};
use crate::state::AppState;
use crate::stream::{self, StreamError};

/// The music-video routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/music-video"), get(get_music_video))
        .route(&api_path("/music-video/file"), get(stream_music_video))
        .route(&api_path("/music-videos"), get(list_music_videos))
        .route(&api_path("/music-video/poster"), get(music_video_poster))
        .route(&api_path("/music-video/search"), get(search_music_videos))
        .route(&api_path("/music-video/preview"), get(preview_music_video))
        .route(&api_path("/music-video/song"), get(music_video_song))
        .route(
            &api_path("/music-video/download"),
            post(download_music_video),
        )
}

/// A store or provider failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The request's library context (just the download root, like every other
/// server route).
fn context(state: &AppState) -> LibraryContext {
    LibraryContext::new(state.paths.download_dir.clone())
}

/// `?file=` — the query the single-video routes take.
#[derive(Debug, Deserialize)]
struct FileQuery {
    file: String,
}

/// `GET /api/music-video?file=` — the saved video's path, stream URL, picture
/// box and YouTube id. A video saved before its bars were measured is measured
/// now.
async fn get_music_video(
    State(state): State<AppState>,
    Query(query): Query<FileQuery>,
) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    if resolve_library_file(&query.file, &ctx).is_none() {
        return Err(ApiError::NotFound("No music video".into()));
    }
    let store = &state.stores.music_videos;
    let video = store.get(&query.file).await.map_err(internal)?;
    let Some(full) = video
        .as_deref()
        .and_then(|video| resolve_library_video(video, &ctx))
    else {
        return Err(ApiError::NotFound("No music video".into()));
    };
    let mut crop = store.crop(&query.file).await.map_err(internal)?;
    if crop.is_empty() {
        crop = format_crop(detect_crop(&full).await);
        store.set_crop(&query.file, &crop).await.map_err(internal)?;
    }
    let video_id = store
        .video_id(&query.file)
        .await
        .map_err(internal)?
        .unwrap_or_default();
    Ok(Json(json!({
        "video": video,
        "url": format!("/api/music-video/file?{}", urlencode(&[("file", query.file.as_str())])),
        "crop": parse_crop(&crop),
        "video_id": video_id,
    })))
}

/// `GET /api/music-video/file?file=` — the video's file, seekable.
async fn stream_music_video(
    State(state): State<AppState>,
    Query(query): Query<FileQuery>,
    request: Request,
) -> Response {
    match stream_music_video_inner(&state, &query.file, request).await {
        Ok(response) => response,
        Err(err) => err.into_response(),
    }
}

async fn stream_music_video_inner(
    state: &AppState,
    file: &str,
    request: Request,
) -> Result<Response, ApiError> {
    let ctx = context(state);
    let store = &state.stores.music_videos;
    let video = store.get(file).await.map_err(internal)?;
    let Some(full) = video
        .as_deref()
        .and_then(|video| resolve_library_video(video, &ctx))
    else {
        return Err(ApiError::NotFound("No music video".into()));
    };
    if resolve_library_file(file, &ctx).is_none() {
        return Err(ApiError::NotFound("No music video".into()));
    }
    let media_type = video_media_type(&full);
    serve_cached(full, &media_type, None, request).await
}

/// `GET /api/music-videos` — every saved video whose song the caller may see,
/// the most recent first, with its poster, length and width/height.
async fn list_music_videos(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    let posters = state.video_posters.as_ref();
    let entries = listing_for_request(&ctx, None).await;
    let songs: HashMap<String, Entry> = entries
        .into_iter()
        .map(|entry| (entry.file.replace('\\', "/"), entry))
        .collect();

    let mut videos: Vec<Value> = Vec::new();
    let mut to_warm: Vec<(PathBuf, Option<Crop>)> = Vec::new();
    for row in state.stores.music_videos.all().await.map_err(internal)? {
        let Some(song) = songs.get(&row.file) else {
            continue;
        };
        let Some(full) = resolve_library_video(&row.video, &ctx) else {
            continue;
        };
        let info = posters
            .and_then(|posters| posters.info(&full))
            .unwrap_or(Value::Null);
        let crop = parse_crop(&row.crop);
        if info.is_null() {
            to_warm.push((full, crop.clone()));
        }
        let version = if row.video_id.is_empty() {
            row.added_at.clone()
        } else {
            row.video_id.clone()
        };
        videos.push(json!({
            "file": row.file,
            "video": row.video,
            "video_id": row.video_id,
            "added_at": row.added_at,
            "crop": crop,
            "url": format!("/api/music-video/file?{}", urlencode(&[("file", row.file.as_str())])),
            "poster": format!(
                "/api/music-video/poster?{}",
                urlencode(&[("file", row.file.as_str()), ("v", version.as_str())]),
            ),
            "duration": info.get("duration").cloned().unwrap_or(Value::Null),
            "width": info.get("width").cloned().unwrap_or(Value::Null),
            "height": info.get("height").cloned().unwrap_or(Value::Null),
            "song": song,
        }));
    }
    if let Some(posters) = posters
        && !to_warm.is_empty()
    {
        posters.warm(to_warm);
    }
    Ok(Json(json!({ "videos": videos })))
}

/// `?file=&v=` — the query the poster route takes.
#[derive(Debug, Deserialize)]
struct PosterQuery {
    file: String,
    #[serde(default)]
    v: String,
}

/// `GET /api/music-video/poster?file=&v=` — a picture of the video (JPEG),
/// taken the first time. `v` only tells versions apart in the browser cache.
async fn music_video_poster(
    State(state): State<AppState>,
    Query(query): Query<PosterQuery>,
) -> Response {
    match music_video_poster_inner(&state, &query).await {
        Ok(response) => response,
        Err(err) => err.into_response(),
    }
}

async fn music_video_poster_inner(
    state: &AppState,
    query: &PosterQuery,
) -> Result<Response, ApiError> {
    let ctx = context(state);
    let store = &state.stores.music_videos;
    let video = store.get(&query.file).await.map_err(internal)?;
    let full = video
        .as_deref()
        .and_then(|video| resolve_library_video(video, &ctx));
    let (Some(full), Some(posters)) = (full, state.video_posters.as_ref()) else {
        return Err(ApiError::NotFound("No music video".into()));
    };
    let crop = parse_crop(&store.crop(&query.file).await.map_err(internal)?);
    let Some(poster) = posters.poster(&full, crop.as_ref()).await else {
        return Err(ApiError::NotFound("No poster".into()));
    };
    let bytes = tokio::fs::read(&poster)
        .await
        .map_err(|_| ApiError::NotFound("No poster".into()))?;
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    if !query.v.is_empty() {
        builder = builder.header(
            CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=604800"),
        );
    }
    Ok(builder
        .body(Body::from(bytes))
        .expect("poster response builds"))
}

/// `?query=&limit=` — the search route's query.
#[derive(Debug, Deserialize)]
struct SearchQuery {
    #[serde(default)]
    query: String,
    #[serde(default = "default_search_limit")]
    limit: usize,
}

/// The search page's default page size (`Query(12, ge=1, le=30)`).
fn default_search_limit() -> usize {
    12
}

/// `GET /api/music-video/search?query=&limit=` — YouTube Music's music videos
/// for `query`, each with the library song it belongs to.
async fn search_music_videos(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    if query.query.trim().is_empty() {
        return Ok(Json(json!([])));
    }
    let limit = query.limit.clamp(1, 30);
    let cards = search_videos(&InnerTubeSearch::new(), &query.query, limit).await;
    if cards.is_empty() {
        return Ok(Json(json!([])));
    }
    let ctx = context(&state);
    let matcher = LibraryMatcher::build(listing_for_request(&ctx, None).await);
    let store = &state.stores.music_videos;

    let mut out: Vec<Value> = Vec::with_capacity(cards.len());
    for card in &cards {
        let library = video_library_row(store, &matcher, card).await?;
        let mut value = serde_json::to_value(card).map_err(internal)?;
        if let Value::Object(map) = &mut value {
            map.insert("library".to_string(), library.unwrap_or(Value::Null));
        }
        out.push(value);
    }
    Ok(Json(json!(out)))
}

/// The library song a search card belongs to, as the result's `library`: the
/// video's own upload first (a song downloaded from it), then title + each
/// credited artist.
async fn video_library_row(
    store: &MusicVideos,
    matcher: &LibraryMatcher,
    card: &VideoCard,
) -> ApiResult<Option<Value>> {
    let artists = if card.song_artists.is_empty() {
        vec![String::new()]
    } else {
        card.song_artists.clone()
    };
    for artist in artists {
        let Some(row) = matcher.match_song(&card.song_title, &artist) else {
            continue;
        };
        let file = row.file.clone();
        let saved_id = store.video_id(&file).await.map_err(internal)?;
        let saved = saved_id.as_deref() == Some(card.video_id.as_str());
        let has_video = saved_id.is_some();
        return Ok(Some(json!({
            "file": file,
            "title": row.title,
            "artist": row.artist,
            "has_video": has_video,
            "saved": saved,
        })));
    }
    Ok(None)
}

/// `?video_id=&duration=` — the preview route's query.
#[derive(Debug, Deserialize)]
struct PreviewQuery {
    #[serde(default)]
    video_id: String,
    #[serde(default)]
    duration: f64,
}

/// `GET /api/music-video/preview?video_id=&duration=` — a small MP4 of a
/// candidate video, fetched once into the preview cache then served from disk
/// with seeking.
async fn preview_music_video(
    State(state): State<AppState>,
    Query(query): Query<PreviewQuery>,
    request: Request,
) -> Response {
    match preview_inner(&state, query, request).await {
        Ok(response) => response,
        Err(err) => err.into_response(),
    }
}

async fn preview_inner(
    state: &AppState,
    query: PreviewQuery,
    request: Request,
) -> Result<Response, ApiError> {
    let vid = valid_video_id(&query.video_id);
    if vid.is_empty() {
        return Err(ApiError::BadRequest("Not a YouTube video id".into()));
    }
    let limit = max_track_duration_seconds(state);
    if limit > 0 && query.duration > limit as f64 {
        return Err(ApiError::BadRequest(stream::too_long_detail(limit)));
    }
    let Some(cache) = &state.video_preview_cache else {
        return Err(ApiError::ServiceUnavailable(
            "Video previews are not ready yet".into(),
        ));
    };
    let cookies = stream::resolve_cookies_file();
    let path = cache
        .get(&vid, &cookies, Some(limit))
        .await
        .map_err(stream_error)?;
    let media_type = stream::media_type_for(&path, true);
    let filename = Some(format!("{vid}{}", suffix_of(&path)));
    serve_cached(path, media_type, filename, request).await
}

/// `GET /api/music-video/song?title=&artist=&duration=&video_id=` — the song a
/// music video belongs to, as a row `POST /api/download/url` accepts. `artist`
/// may repeat (up to five are used); with `video_id`, the row carries it as
/// `music_video_id`.
async fn music_video_song(Query(pairs): Query<Vec<(String, String)>>) -> ApiResult<Json<Value>> {
    let mut title = String::new();
    let mut artists: Vec<String> = Vec::new();
    let mut duration = 0.0f64;
    let mut video_id = String::new();
    for (key, value) in pairs {
        match key.as_str() {
            "title" => title = value,
            "artist" => {
                let artist = value.trim().to_string();
                if !artist.is_empty() {
                    artists.push(artist);
                }
            }
            "duration" => duration = value.trim().parse().unwrap_or(0.0),
            "video_id" => video_id = value,
            _ => {}
        }
    }
    artists.truncate(5);

    let found = find_song(
        &InnerTubeSearch::new(),
        &title,
        &artists,
        if duration != 0.0 {
            Some(duration)
        } else {
            None
        },
    )
    .await;
    let Some(song) = found else {
        return Err(ApiError::NotFound(
            "No song matches this music video".into(),
        ));
    };
    let mut row = serde_json::to_value(&song).map_err(internal)?;
    if let Value::Object(map) = &mut row {
        map.insert("download_by_metadata".to_string(), Value::Bool(true));
        let chosen = valid_video_id(&video_id);
        if !chosen.is_empty() {
            map.insert("music_video_id".to_string(), Value::String(chosen));
        }
    }
    Ok(Json(row))
}

/// `POST /api/music-video/download` — save the video `video_id` as the music
/// video of the library song `file` (JSON body). Replacing an existing video is
/// for admins (`403` otherwise); `502` when YouTube gave no video.
async fn download_music_video(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    // Read what the activity log needs off the request before its body is taken.
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let body = read_json(request).await;

    let vid = valid_video_id(
        body.get("video_id")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    if vid.is_empty() {
        return Err(ApiError::BadRequest("Not a YouTube video id".into()));
    }
    let Some(saver) = &state.music_video_saver else {
        return Err(ApiError::ServiceUnavailable("Downloader not ready".into()));
    };

    let file = body
        .get("file")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let ctx = context(&state);
    let entry = if file.is_empty() {
        None
    } else {
        visible_entry(&ctx, &file).await
    };
    let Some(entry) = entry else {
        return Err(ApiError::NotFound("Song not found".into()));
    };
    let stored = entry.file.clone();

    let store = &state.stores.music_videos;
    let saved_id = store.video_id(&stored).await.map_err(internal)?;
    if saved_id.is_some() && saved_id.as_deref() != Some(vid.as_str()) && !principal.is_admin() {
        return Err(ApiError::Forbidden(
            "Only an admin can replace a song's music video".into(),
        ));
    }

    // Out of space: say so before saving anything (`ensure_storage_quota`).
    ensure_storage_quota(&QuotaContext::from_state(&state), &principal).await?;

    let label = activity_service::song_label(&json!({
        "name": entry.title,
        "artists": if entry.artist.is_empty() { Vec::<String>::new() } else { vec![entry.artist.clone()] },
    }));
    let summary = if label.is_empty() {
        truncate(&stored, 200)
    } else {
        label
    };
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "download",
        &format!("{summary} (music video)"),
        Some(json!({ "video_id": vid, "file": truncate(&stored, 500) })),
    )
    .await;

    let full = resolve_library_file(&stored, &ctx)
        .ok_or_else(|| ApiError::NotFound("Song not found in the library".into()))?;
    let song = song_for_entry(&entry);
    match saver.save_chosen(&stored, &vid, &song, &full, &ctx).await {
        Ok(Some(video)) => Ok(Json(json!({
            "file": stored,
            "video": video,
            "video_id": vid,
        }))),
        Ok(None) => Err(ApiError::BadGateway(
            "YouTube gave no file for this video".into(),
        )),
        Err(message) => Err(ApiError::BadGateway(message)),
    }
}

/// The visible library row for a stored `file` (`_visible_entry`).
async fn visible_entry(ctx: &LibraryContext, file: &str) -> Option<Entry> {
    let key = file.trim().replace('\\', "/");
    listing_for_request(ctx, None)
        .await
        .into_iter()
        .find(|entry| entry.file.replace('\\', "/") == key)
}

/// The song row `render_name` reads, built from the library entry
/// (`save_chosen_music_video`'s `song`).
fn song_for_entry(entry: &Entry) -> Song {
    Song {
        name: entry.title.clone(),
        artist: entry.artist.clone(),
        artists: if entry.artist.is_empty() {
            Vec::new()
        } else {
            vec![entry.artist.clone()]
        },
        album_name: entry.album.clone(),
        track_number: Some(entry.track_number),
        ..Song::default()
    }
}

/// Serve one cached file with `Range` support. `filename` adds a download
/// disposition when given (the preview route), none otherwise (the video route
/// plays inline).
async fn serve_cached(
    path: PathBuf,
    media_type: &str,
    filename: Option<String>,
    request: Request,
) -> Result<Response, ApiError> {
    match ServeFile::new(&path).oneshot(request).await {
        Ok(response) => {
            let mut response = response.into_response();
            if let Ok(value) = HeaderValue::from_str(media_type) {
                response.headers_mut().insert(CONTENT_TYPE, value);
            }
            if let Some(filename) = filename
                && let Ok(value) =
                    HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            {
                response.headers_mut().insert(CONTENT_DISPOSITION, value);
            }
            Ok(response)
        }
        Err(_) => Err(ApiError::Internal("could not serve file".into())),
    }
}

/// Map a preview failure onto the documented status (`400`/`503`).
fn stream_error(err: StreamError) -> ApiError {
    match err.status() {
        400 => ApiError::BadRequest(err.detail().to_string()),
        _ => ApiError::ServiceUnavailable(err.detail().to_string()),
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

/// The video's content type (`mimetypes.guess_type(…)[0] or 'video/mp4'`).
fn video_media_type(path: &Path) -> String {
    let mime = guess_mime(path);
    if mime == "application/octet-stream" {
        "video/mp4".to_string()
    } else {
        mime
    }
}

/// The path's extension with its dot (`.mp4`), or `''`.
fn suffix_of(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default()
}

/// The request body as JSON (`{}` for anything else).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return json!({}),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

/// At most `limit` characters of `text`.
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// A query string from `pairs`, Python `urlencode`-style (`quote_plus` values).
fn urlencode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Python `quote_plus`: a space becomes `+`, the unreserved set is kept, and
/// everything else is `%XX`.
fn quote_plus(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding_matches_python() {
        assert_eq!(quote_plus("Album/Song.mp3"), "Album%2FSong.mp3");
        assert_eq!(quote_plus("a b"), "a+b");
        assert_eq!(quote_plus("A-Z_a.b~c"), "A-Z_a.b~c");
        assert_eq!(
            urlencode(&[("file", "Album/Song.mp3"), ("v", "abc")]),
            "file=Album%2FSong.mp3&v=abc"
        );
    }

    #[test]
    fn suffixes_carry_their_dot() {
        assert_eq!(suffix_of(Path::new("Song.mp4")), ".mp4");
        assert_eq!(suffix_of(Path::new("Song")), "");
    }

    #[test]
    fn a_known_video_extension_keeps_its_type() {
        assert_eq!(video_media_type(Path::new("Song.mp4")), "video/mp4");
        assert_eq!(video_media_type(Path::new("Song.unknown")), "video/mp4");
    }
}
