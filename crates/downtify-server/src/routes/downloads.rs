//! Download routes: `POST /api/download/url` (`API-05-01`, `RG-STEP-05`).
//!
//! The single-song entry point of the download surface: a URL (or a
//! client-resolved song row) becomes one queued job that is run right away, and
//! the answer is the stored filename. It ports the route body of
//! `downtify/web/routes/downloads.py:download_endpoint` and the resolution
//! helpers of `downtify/services/downloads.py`:
//!
//! * `song_from_download_request` — a row the client resolved itself
//!   (`download_by_metadata: true`, or a `text_search`/`deezer` row) is taken as
//!   it is; anything else is resolved from the URL and the client's track hints
//!   (`track_number`, `album_track_total`, `explicit`, `release_date`, `year`)
//!   are merged onto it;
//! * `_song_for_download` — a Spotify, YouTube, Deezer or SoundCloud *track*
//!   link resolves to a song; any other URL is refused;
//! * `mark_queued_by` — the song records what queued it (`song` or `playlist`);
//! * the job runs in the caller's task (not fire-and-forget) so the filename can
//!   be the answer, and `NoAudioMatchError`/`TrackTooLongError` become `404`/`400`
//!   while anything else is a `500`.
//!
//! The route is a library-only remote route, mounted behind `library_only`, so
//! it answers `409` while the app is serving a read-only library.
//!
//! Deferred, each its own capability, and documented here so nothing is silently
//! missing: the `skip_if_in_library` early return and the `{status:
//! "already_in_library", …}` answer (they need the library-ownership index, which
//! no route wires yet and the SPA does not call); the storage-quota guard and its
//! `507` (`QUOTA_STATUS_CODE`, no quota infrastructure exists yet); the playlist
//! context a `client_hints` body may carry (`subdir`, `spotify_playlist_id`,
//! `track_order` — the playlist-sync work); and a yt-dlp metadata probe for a
//! *bare* YouTube/SoundCloud link, so those rows are built from the client's own
//! resolved metadata (or a minimal row) rather than re-fetched.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Query, Request, State};
use axum::routing::post;
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_db::DownloadJob;
use downtify_download::progress::STATUS_QUEUED;
use downtify_download::queue::JobOutcome;
use downtify_sources::deezer;
use downtify_sources::http::HttpClient;
use downtify_sources::song::Song;
use downtify_sources::soundcloud::parse_soundcloud_url;
use downtify_sources::spotify::{self, SpotifyClient};
use downtify_sources::urls::{YouTubeRef, parse_youtube_url};

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Sources whose rows are already resolved and have no URL this app can fetch.
const CLIENT_RESOLVED_SOURCES: [&str; 2] = ["text_search", "deezer"];

/// The download routes.
pub fn router() -> Router<AppState> {
    Router::new().route("/api/download/url", post(download_url))
}

/// A store or provider failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// `POST /api/download/url?url=…` — download one song and answer its filename.
async fn download_url(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<DownloadQuery>,
    request: Request,
) -> ApiResult<Json<String>> {
    let url = params.url.trim().to_string();
    if url.is_empty() {
        return Err(ApiError::BadRequest("url is required".to_string()));
    }
    // Read what the activity log needs off the request before its body is taken.
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let hints = read_json(request).await;

    let mut song = resolve_song(&url, &hints).await?;

    let playlist_name = text_hint(hints.get("playlist_name")).unwrap_or_default();
    if playlist_name.is_empty() {
        mark_queued_by(&mut song, "song", "", &url);
    } else {
        mark_queued_by(&mut song, "playlist", &playlist_name, &url);
    }

    // Register the queue row first (`register_job`), so the Queue page shows
    // the job as `queued` while it runs; its key is the job's `song_id`.
    let song_id = state
        .downloads
        .register(&song, STATUS_QUEUED, principal.user_id);

    let mut job = DownloadJob::new(song_id, song.clone());
    if principal.user_id != 0 {
        job.user_ids = vec![principal.user_id];
    }

    let summary = song_label(&song).unwrap_or_else(|| truncate(&url, 200));
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "download",
        &summary,
        Some(json!({ "url": truncate(&url, 500) })),
    )
    .await;

    match state.queue.run_now(job, false).await.map_err(internal)? {
        JobOutcome::Completed { filename, .. } | JobOutcome::Skipped { filename, .. } => {
            Ok(Json(filename))
        }
        JobOutcome::Failed { message } => Err(failure_status(&message)),
    }
}

/// `?url=` — the song to download. `client_id` is accepted and ignored, like the
/// original.
#[derive(Debug, Deserialize)]
struct DownloadQuery {
    url: String,
}

/// The body of a request as an object (`{}` for anything else).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return json!({}),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

/// The song to download for a request (`song_from_download_request`).
async fn resolve_song(url: &str, hints: &Value) -> ApiResult<Value> {
    if hints.get("download_by_metadata").and_then(Value::as_bool) == Some(true) {
        let mut row = hints.clone();
        if let Value::Object(map) = &mut row {
            map.remove("download_by_metadata");
            map.insert("_match_by_metadata".to_string(), Value::Bool(true));
        }
        return Ok(row);
    }
    if let Some(source) = hints.get("source").and_then(Value::as_str)
        && CLIENT_RESOLVED_SOURCES.contains(&source)
    {
        return Ok(hints.clone());
    }
    let mut song = song_for_download(url, hints).await?;
    merge_client_track_hints(&mut song, hints);
    Ok(song)
}

/// Resolve a *track* URL to a song row (`_song_for_download`).
async fn song_for_download(url: &str, hints: &Value) -> ApiResult<Value> {
    if let Some((kind, spotify_id)) = spotify::parse_spotify_url(url) {
        if kind == "track" {
            let client = SpotifyClient::with_http(HttpClient::new());
            let song = client
                .track_from_id(&spotify_id, true)
                .await
                .map_err(internal)?;
            return serde_json::to_value(song).map_err(internal);
        }
        return Err(ApiError::BadRequest(
            "Only Spotify track URLs are supported here".to_string(),
        ));
    }
    if let Some(reference) = parse_youtube_url(url) {
        if let YouTubeRef::Track(video_id) = reference {
            return Ok(youtube_row(&video_id, hints));
        }
        return Err(ApiError::BadRequest(
            "Only single YouTube video URLs are supported here".to_string(),
        ));
    }
    if let Some((kind, deezer_id)) = deezer::parse_deezer_url(url) {
        if kind == "track" {
            let client = HttpClient::new();
            let song = deezer::track_from_id(&client, &deezer_id)
                .await
                .map_err(internal)?;
            return serde_json::to_value(song).map_err(internal);
        }
        return Err(ApiError::BadRequest(
            "Only Deezer track URLs are supported here".to_string(),
        ));
    }
    if parse_soundcloud_url(url).is_some() {
        return Ok(soundcloud_row(url, hints));
    }
    Err(ApiError::BadRequest("Unsupported URL".to_string()))
}

/// A YouTube row from the video id, carrying the client's own metadata when the
/// body already resolved it (a bare link falls back to the video id as the
/// name — `song_from_video_id`'s yt-dlp probe is not ported yet).
fn youtube_row(video_id: &str, hints: &Value) -> Value {
    let mut song = row_from_hints(hints).unwrap_or_default();
    song.song_id = video_id.to_string();
    song.source = "youtube".to_string();
    song.url = format!("https://music.youtube.com/watch?v={video_id}");
    if song.name.is_empty() {
        song.name = video_id.to_string();
    }
    serde_json::to_value(song).unwrap_or(Value::Null)
}

/// A SoundCloud row from the canonical track link (metadata from the client's
/// own row, like [`youtube_row`]).
fn soundcloud_row(url: &str, hints: &Value) -> Value {
    let canonical = parse_soundcloud_url(url)
        .map(|(_kind, canonical)| canonical)
        .unwrap_or_else(|| url.to_string());
    let mut song = row_from_hints(hints).unwrap_or_default();
    song.song_id = format!("soundcloud:{canonical}");
    song.source = "soundcloud".to_string();
    song.url = canonical;
    if song.name.is_empty() {
        song.name = song.url.clone();
    }
    serde_json::to_value(song).unwrap_or(Value::Null)
}

/// The client's own row as a [`Song`], when it carries a title.
fn row_from_hints(hints: &Value) -> Option<Song> {
    let song: Song = serde_json::from_value(hints.clone()).ok()?;
    (!song.name.is_empty()).then_some(song)
}

/// Copy the tagging fields a re-fetch loses from the client's row
/// (`_merge_client_track_hints`).
fn merge_client_track_hints(base: &mut Value, hints: &Value) {
    let Some(map) = hints.as_object() else {
        return;
    };
    if map.is_empty() {
        return;
    }
    if let Some(track_number) = int_hint(map.get("track_number"))
        && track_number > 0
    {
        base["track_number"] = json!(track_number);
    }
    if let Some(total) = int_hint(map.get("album_track_total"))
        && total > 0
    {
        base["album_track_total"] = json!(total);
    }
    // The row says whether *that* upload has explicit lyrics, which the URL
    // alone (a bare video id) can't. It only ever adds the mark.
    if map.get("explicit").and_then(Value::as_bool) == Some(true) {
        base["explicit"] = Value::Bool(true);
    }
    if let Some(release_date) = text_hint(map.get("release_date")) {
        base["release_date"] = Value::String(release_date);
    }
    if let Some(year) = text_hint(map.get("year")) {
        base["year"] = Value::String(year);
    }
}

/// Say on `song` what queued it, unless it already says (`mark_queued_by`).
fn mark_queued_by(song: &mut Value, kind: &str, name: &str, url: &str) {
    let Some(map) = song.as_object_mut() else {
        return;
    };
    if map.get("queued_by").is_some_and(Value::is_object) {
        return;
    }
    let mut origin = json!({ "kind": kind });
    let name = name.trim();
    if !name.is_empty() {
        origin["name"] = Value::String(truncate(name, 200));
    }
    if url.starts_with("https://") {
        origin["url"] = Value::String(truncate(url, 500));
    }
    map.insert("queued_by".to_string(), origin);
}

/// `"<artist> - <name>"`, else the name (`activity_service.song_label`).
fn song_label(song: &Value) -> Option<String> {
    let name = text_hint(song.get("name"))?;
    let artist = text_hint(song.get("artist"))
        .or_else(|| text_hint(song.get("artists")))
        .unwrap_or_default();
    if artist.is_empty() {
        Some(name)
    } else {
        Some(format!("{artist} - {name}"))
    }
}

/// The status a failed job's message maps to: no audio match is a `404`, a track
/// past the length cap a `400`, anything else a `500`.
fn failure_status(message: &str) -> ApiError {
    if message.contains("Could not find a YouTube match") {
        ApiError::NotFound(message.to_string())
    } else if message.contains("are not downloaded") {
        ApiError::BadRequest(message.to_string())
    } else {
        ApiError::Internal(message.to_string())
    }
}

/// A non-empty, trimmed string value.
fn text_hint(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// An integer value, accepting the string form too (Python's `int`).
fn int_hint(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64)),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

/// At most `limit` characters of `text`.
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_metadata_row_is_taken_as_is() {
        let hints = json!({
            "download_by_metadata": true,
            "song_id": "abc",
            "name": "Yellow",
        });
        let song = resolve_song("https://example.com/x", &hints).await.unwrap();
        assert_eq!(song["name"], "Yellow");
        assert_eq!(song["_match_by_metadata"], true);
        assert!(song.get("download_by_metadata").is_none());
    }

    #[tokio::test]
    async fn a_client_resolved_source_is_taken_as_is() {
        let hints = json!({ "source": "deezer", "song_id": "1", "name": "X" });
        let song = resolve_song("https://example.com/x", &hints).await.unwrap();
        assert_eq!(song["source"], "deezer");
        assert!(song.get("_match_by_metadata").is_none());
    }

    #[tokio::test]
    async fn an_unsupported_url_is_refused() {
        let err = resolve_song("https://example.com/nope", &json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert_eq!(err.to_string(), "Unsupported URL");
    }

    #[tokio::test]
    async fn a_wrong_spotify_kind_is_refused() {
        let err = resolve_song("https://open.spotify.com/album/abc123", &json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
    }

    #[test]
    fn client_track_hints_are_merged_onto_the_song() {
        let mut base = json!({ "name": "Yellow" });
        let hints = json!({
            "track_number": 3,
            "album_track_total": "12",
            "explicit": true,
            "release_date": " 2000-07-10 ",
            "year": "2000",
        });
        merge_client_track_hints(&mut base, &hints);
        assert_eq!(base["track_number"], 3);
        assert_eq!(base["album_track_total"], 12);
        assert_eq!(base["explicit"], true);
        assert_eq!(base["release_date"], "2000-07-10");
        assert_eq!(base["year"], "2000");
    }

    #[test]
    fn client_track_hints_never_clear_the_song() {
        let mut base = json!({ "name": "Yellow", "explicit": true });
        merge_client_track_hints(
            &mut base,
            &json!({ "track_number": 0, "explicit": false, "year": "   " }),
        );
        assert!(base.get("track_number").is_none());
        assert_eq!(base["explicit"], true, "the mark is only ever added");
        assert!(base.get("year").is_none());
    }

    #[test]
    fn queued_by_records_the_origin_once() {
        let mut song = json!({ "song_id": "1" });
        mark_queued_by(&mut song, "song", "", "https://open.spotify.com/track/1");
        assert_eq!(song["queued_by"]["kind"], "song");
        assert_eq!(song["queued_by"]["url"], "https://open.spotify.com/track/1");
        // A second stamp is ignored, like a retry keeping its first origin.
        mark_queued_by(&mut song, "playlist", "Mix", "");
        assert_eq!(song["queued_by"]["kind"], "song");
    }

    #[test]
    fn failure_messages_map_to_status_codes() {
        assert!(matches!(
            failure_status("Could not find a YouTube match for \"X\""),
            ApiError::NotFound(_)
        ));
        assert!(matches!(
            failure_status("\"X\" is 20 minutes long; tracks over 10 minutes are not downloaded"),
            ApiError::BadRequest(_)
        ));
        assert!(matches!(
            failure_status("yt-dlp could not be run"),
            ApiError::Internal(_)
        ));
    }
}
