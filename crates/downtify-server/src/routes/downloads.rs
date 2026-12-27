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
//! It also carries the batch family (`API-05-02/03/04`): `POST
//! /api/download/batch` (a list of songs, optionally a named playlist saved as
//! one album), `POST /api/download/csv` (a library-export file imported row by
//! row) and `POST /api/download/album` (a YouTube Music album/browse URL, waited
//! for or queued at once). They register a queue row per song, announce
//! `queue_reload` once and hand the jobs to the queue. The M3U rewrite, the
//! resumable playlist-batch store and the `skip_if_in_library` library match are
//! deferred with their own capabilities (noted where they would sit).
//!
//! The router is a library-only remote set, mounted behind `library_only`, so a
//! `POST` answers `409` while the app is serving a read-only library.
//!
//! Deferred, each its own capability, and documented here so nothing is silently
//! missing: the `skip_if_in_library` early return and the `{status:
//! "already_in_library", …}` answer (they need the library-ownership index, which
//! no route wires yet and the SPA does not call); the playlist context a
//! `client_hints` body may carry (`subdir`, `spotify_playlist_id`,
//! `track_order` — the playlist-sync work); and a yt-dlp metadata probe for a
//! *bare* YouTube/SoundCloud link, so those rows are built from the client's own
//! resolved metadata (or a minimal row) rather than re-fetched.
//!
//! The storage-quota guard is wired: every handler calls
//! [`crate::quota::ensure_storage_quota`] before it does any work, so an account
//! out of space is answered `507` (`QUOTA_STATUS_CODE`) instead of registering a
//! job, and the queue refuses a job that started with space and ran out while it
//! waited (`SEC-AUTH-11a`).

use crate::routes::api_path;
use axum::Json;
use axum::Router;
use axum::extract::{Extension, Query, Request, State};
use axum::routing::post;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use downtify_core::naming::VARIOUS_ARTISTS;
use downtify_db::DownloadJob;
use downtify_db::crypto::{hex, random_bytes};
use downtify_download::progress::{STATUS_DOWNLOADING, STATUS_QUEUED};
use downtify_download::queue::JobOutcome;
use downtify_library::csv_import::parse_library_csv;
use downtify_sources::deezer;
use downtify_sources::http::HttpClient;
use downtify_sources::song::Song;
use downtify_sources::soundcloud::parse_soundcloud_url;
use downtify_sources::spotify::{self, SpotifyClient};
use downtify_sources::urls::{YouTubeRef, parse_youtube_url};
use downtify_sources::ytmusic::album_tracks_from_browse_id;
use downtify_sources::ytmusic_search::InnerTubeSearch;

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::quota::{QuotaContext, ensure_storage_quota};
use crate::state::AppState;
use crate::ws::queue_reload_frame;

/// Sources whose rows are already resolved and have no URL this app can fetch.
const CLIENT_RESOLVED_SOURCES: [&str; 2] = ["text_search", "deezer"];

/// The download routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/download/url"), post(download_url))
        .route(&api_path("/download/batch"), post(download_batch))
        .route(&api_path("/download/csv"), post(download_csv))
        .route(&api_path("/download/album"), post(download_album))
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

    // Out of space: say so before resolving anything (`ensure_storage_quota`).
    ensure_storage_quota(&QuotaContext::from_state(&state), &principal).await?;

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

/// `POST /api/download/batch` — queue a list of songs as one batch
/// (`API-05-02`, `submit_playlist_batch`).
///
/// Body `{songs, playlist_url?, playlist_name?, cover_url?, as_album?}`:
/// `songs` must be a non-empty list. With `as_album` and a `playlist_name` the
/// tracks are filed as one various-artists album (`as_playlist_album`). Each
/// song records what queued it (`playlist`, or `album`), gets its queue row,
/// and the whole batch is announced with a single `queue_reload` before the
/// jobs are handed to the queue. Answers `{job_ids, count}`. `skip_if_in_library`
/// is deferred (see the module doc).
async fn download_batch(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let body = read_json_strict(request).await?;

    let wanted = body
        .get("songs")
        .and_then(Value::as_array)
        .filter(|songs| !songs.is_empty())
        .ok_or_else(|| ApiError::BadRequest("songs must be a non-empty list".to_string()))?;
    let mut songs = wanted.clone();

    // Out of space: say so before queueing anything (`ensure_storage_quota`).
    ensure_storage_quota(&QuotaContext::from_state(&state), &principal).await?;

    let playlist_url = text_hint(body.get("playlist_url")).unwrap_or_default();
    let playlist_name = text_hint(body.get("playlist_name")).unwrap_or_default();
    let cover_url = text_hint(body.get("cover_url")).unwrap_or_default();
    let as_album = body.get("as_album") == Some(&Value::Bool(true));
    if as_album {
        apply_playlist_album(&mut songs, &playlist_name, &cover_url);
    }

    let first_song = songs.first().cloned().unwrap_or(Value::Null);
    let summary = if playlist_name.is_empty() {
        text_hint(first_song.get("album_name"))
            .or_else(|| song_label(&first_song))
            .unwrap_or_default()
    } else {
        playlist_name.clone()
    };
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "download",
        &summary,
        Some(json!({ "songs": songs.len(), "url": truncate(&playlist_url, 500) })),
    )
    .await;

    let kind = if as_album { "album" } else { "playlist" };
    let (job_ids, jobs) = queue_batch(
        &state,
        &mut songs,
        kind,
        &playlist_name,
        &playlist_url,
        principal.user_id,
    );
    state.hub.send_all(&queue_reload_frame());
    state.queue.submit(jobs, false).await.map_err(internal)?;
    Ok(Json(json!({ "job_ids": job_ids, "count": job_ids.len() })))
}

/// `POST /api/download/csv` — import a library-export CSV (`API-05-03`).
///
/// Body `{csv, playlist_name?, generate_m3u?}`: `csv` must be the file's raw
/// text. Its rows are resolved the way a free-text search would be, one job
/// each. The parser restarts its `csv:N` ids at zero per file, so every id is
/// re-scoped with a token unique to this import (two imports would otherwise
/// share the queue's `csv:0` keys). Answers `{job_ids, count, playlist_name}`.
async fn download_csv(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    // Out of space: say so before reading the file (`ensure_storage_quota`).
    ensure_storage_quota(&QuotaContext::from_state(&state), &principal).await?;

    let body = read_json_strict(request).await?;
    let Some(payload) = body.as_object() else {
        return Err(ApiError::BadRequest("Invalid payload".to_string()));
    };
    let csv = payload
        .get("csv")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("csv must be a non-empty string".to_string()))?;

    let mut songs = parse_library_csv(csv).map_err(|err| ApiError::BadRequest(err.to_string()))?;
    let playlist_name =
        text_hint(payload.get("playlist_name")).unwrap_or_else(|| "Imported Library".to_string());
    scope_csv_song_ids(&mut songs);

    let (job_ids, jobs) = queue_batch(
        &state,
        &mut songs,
        "csv",
        &playlist_name,
        "",
        principal.user_id,
    );
    state.hub.send_all(&queue_reload_frame());
    state.queue.submit(jobs, false).await.map_err(internal)?;
    Ok(Json(json!({
        "job_ids": job_ids,
        "count": job_ids.len(),
        "playlist_name": playlist_name,
    })))
}

/// `POST /api/download/album?url=…&wait=…` — download a YouTube Music album
/// (`API-05-04`).
///
/// The album's full tracklist is resolved once (`album_tracks_from_browse_id`)
/// so every track is tagged from the same consistent metadata, instead of being
/// re-matched video by video. With `wait=false` one job per track is queued and
/// the answer is `{album, album_artist, track_count, job_ids}`; otherwise each
/// track runs to completion and the answer is `{song_id: filename}` for the
/// tracks that downloaded (failures are omitted, not raised).
/// `skip_if_in_library` is deferred (see the module doc).
async fn download_album(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<AlbumQuery>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let url = params.url.trim().to_string();

    // Out of space: say so before resolving the tracklist
    // (`ensure_storage_quota`).
    ensure_storage_quota(&QuotaContext::from_state(&state), &principal).await?;

    let Some(YouTubeRef::Album(browse_id)) = parse_youtube_url(&url) else {
        return Err(ApiError::BadRequest(
            "Only YouTube Music album/browse URLs are supported here".to_string(),
        ));
    };
    let songs = album_tracks_from_browse_id(&InnerTubeSearch::new(), &browse_id).await;
    if songs.is_empty() {
        return Err(ApiError::NotFound(
            "Album not found or has no tracks".to_string(),
        ));
    }
    let total = songs.len();
    let mut rows: Vec<Value> = songs
        .iter()
        .map(|song| serde_json::to_value(song).unwrap_or(Value::Null))
        .collect();
    for row in rows.iter_mut() {
        let album_name = text_hint(row.get("album_name")).unwrap_or_default();
        mark_queued_by(row, "album", &album_name, &url);
    }

    let first = rows.first().cloned().unwrap_or(Value::Null);
    let summary = text_hint(first.get("album_name")).unwrap_or_else(|| truncate(&url, 200));
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "download",
        &summary,
        Some(json!({ "songs": total, "url": truncate(&url, 500) })),
    )
    .await;

    if params.wait {
        return Ok(Json(
            download_album_now(&state, rows, principal.user_id).await,
        ));
    }

    let (job_ids, jobs) = queue_batch(&state, &mut rows, "album", "", "", principal.user_id);
    state.hub.send_all(&queue_reload_frame());
    state.queue.submit(jobs, false).await.map_err(internal)?;
    let album = text_hint(first.get("album_name")).unwrap_or_default();
    let album_artist = text_hint(first.get("album_artist"))
        .or_else(|| text_hint(first.get("artist")))
        .unwrap_or_default();
    Ok(Json(json!({
        "album": album,
        "album_artist": album_artist,
        "track_count": total,
        "job_ids": job_ids,
    })))
}

/// Run every album track to completion and answer `{song_id: filename}` for the
/// successes (`download_album_endpoint`'s `wait` path).
async fn download_album_now(state: &AppState, songs: Vec<Value>, user_id: i64) -> Value {
    let mut set = tokio::task::JoinSet::new();
    for song in songs {
        let state = state.clone();
        set.spawn(async move {
            let Some(song_id) = text_hint(song.get("song_id")) else {
                return (String::new(), None);
            };
            state.downloads.register(&song, STATUS_DOWNLOADING, user_id);
            let mut job = DownloadJob::new(song_id.clone(), song);
            if user_id != 0 {
                job.user_ids = vec![user_id];
            }
            match state.queue.run_now(job, false).await {
                Ok(JobOutcome::Completed { filename, .. })
                | Ok(JobOutcome::Skipped { filename, .. }) => (song_id, Some(filename)),
                Ok(JobOutcome::Failed { .. }) | Err(_) => (song_id, None),
            }
        });
    }
    let mut done = Map::new();
    while let Some(joined) = set.join_next().await {
        if let Ok((song_id, Some(filename))) = joined
            && !song_id.is_empty()
        {
            done.insert(song_id, Value::String(filename));
        }
    }
    Value::Object(done)
}

/// Stamp each song with its origin (`submit_playlist_batch`'s loop), register a
/// queue row per song and build the jobs. `kind` is `playlist`, `album` or
/// `csv`; for an album without a name the song's own `album_name` is used.
pub(crate) fn queue_batch(
    state: &AppState,
    songs: &mut [Value],
    kind: &str,
    playlist_name: &str,
    playlist_url: &str,
    user_id: i64,
) -> (Vec<String>, Vec<DownloadJob>) {
    let mut job_ids = Vec::with_capacity(songs.len());
    let mut jobs = Vec::with_capacity(songs.len());
    for song in songs.iter_mut() {
        let mut name = playlist_name.to_string();
        if kind == "album" && name.is_empty() {
            name = text_hint(song.get("album_name")).unwrap_or_default();
        }
        mark_queued_by(song, kind, &name, playlist_url);
        let song_id = state.downloads.register(song, STATUS_QUEUED, user_id);
        let mut job = DownloadJob::new(song_id.clone(), song.clone());
        if user_id != 0 {
            job.user_ids = vec![user_id];
        }
        job_ids.push(song_id);
        jobs.push(job);
    }
    (job_ids, jobs)
}

/// Re-scope the parser's per-file `csv:N` ids to ids unique to this import
/// (`_scope_csv_song_ids`): `csv:<12-char token>:N`.
fn scope_csv_song_ids(songs: &mut [Value]) {
    let token = hex(&random_bytes(6));
    for (index, song) in songs.iter_mut().enumerate() {
        if let Some(map) = song.as_object_mut() {
            map.insert("song_id".to_string(), json!(format!("csv:{token}:{index}")));
        }
    }
}

/// File a list of songs as one various-artists album (`as_playlist_album`): the
/// album name, the "Various Artists" owner, the compilation flag, and each
/// track numbered in playlist order. A blank name is ignored.
fn apply_playlist_album(songs: &mut [Value], name: &str, cover_url: &str) {
    let album = name.trim();
    if album.is_empty() {
        return;
    }
    let order = |song: &Value, index: usize| {
        int_hint(song.get("downtify_track_order")).unwrap_or(index as i64)
    };
    let mut positions: Vec<(i64, usize)> = (0..songs.len())
        .map(|index| (order(&songs[index], index), index))
        .collect();
    positions.sort();
    let total = songs.len() as i64;
    for (offset, (_order, index)) in positions.into_iter().enumerate() {
        let Some(map) = songs[index].as_object_mut() else {
            continue;
        };
        map.insert("album_name".to_string(), Value::String(album.to_string()));
        map.insert(
            "album_artist".to_string(),
            Value::String(VARIOUS_ARTISTS.to_string()),
        );
        map.insert("compilation".to_string(), Value::Bool(true));
        map.insert("playlist_album".to_string(), Value::Bool(true));
        map.insert("track_number".to_string(), json!(offset as i64 + 1));
        map.insert("album_track_total".to_string(), json!(total));
        if !cover_url.is_empty() {
            map.insert(
                "cover_url".to_string(),
                Value::String(cover_url.to_string()),
            );
        }
    }
}

/// `?url=` — the song to download. `client_id` is accepted and ignored, like the
/// original.
#[derive(Debug, Deserialize)]
struct DownloadQuery {
    url: String,
}

/// `?url=…&wait=…` — the album to download. `wait` defaults to `true`; any
/// other query parameter (`skip_if_in_library`) is accepted and ignored.
#[derive(Debug, Deserialize)]
struct AlbumQuery {
    url: String,
    #[serde(default = "default_true")]
    wait: bool,
}

/// The `wait` default (`Query(True)`).
fn default_true() -> bool {
    true
}

/// The body as JSON, `400 Invalid JSON` when it does not parse (the batch family
/// refuses a malformed body, unlike the single-download route).
async fn read_json_strict(request: Request) -> ApiResult<Value> {
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .map_err(|_| ApiError::BadRequest("Invalid JSON".to_string()))?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::BadRequest("Invalid JSON".to_string()))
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
pub(crate) async fn resolve_song(url: &str, hints: &Value) -> ApiResult<Value> {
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
pub(crate) fn mark_queued_by(song: &mut Value, kind: &str, name: &str, url: &str) {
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
pub(crate) fn song_label(song: &Value) -> Option<String> {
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

    #[test]
    fn a_batch_is_filed_as_one_album_in_playlist_order() {
        let mut songs = vec![
            json!({"song_id": "c", "name": "Third", "downtify_track_order": 7}),
            json!({"song_id": "a", "name": "First", "downtify_track_order": 0}),
            json!({"song_id": "b", "name": "Second", "downtify_track_order": 3}),
        ];
        apply_playlist_album(&mut songs, "My Playlist", "https://cover/x.jpg");
        // Ordered by downtify_track_order, not by position in the list.
        assert_eq!(songs[1]["track_number"], 1);
        assert_eq!(songs[2]["track_number"], 2);
        assert_eq!(songs[0]["track_number"], 3);
        for song in &songs {
            assert_eq!(song["album_name"], "My Playlist");
            assert_eq!(song["album_artist"], VARIOUS_ARTISTS);
            assert_eq!(song["compilation"], true);
            assert_eq!(song["playlist_album"], true);
            assert_eq!(song["album_track_total"], 3);
            assert_eq!(song["cover_url"], "https://cover/x.jpg");
        }
    }

    #[test]
    fn a_blank_playlist_album_is_ignored() {
        let mut songs = vec![json!({"song_id": "a"})];
        apply_playlist_album(&mut songs, "   ", "https://cover/x.jpg");
        assert!(songs[0].get("album_artist").is_none());
        assert!(songs[0].get("compilation").is_none());
    }

    #[test]
    fn csv_ids_are_re_scoped_with_one_token() {
        let mut songs = vec![
            json!({"song_id": "csv:0", "name": "A"}),
            json!({"song_id": "csv:1", "name": "B"}),
        ];
        scope_csv_song_ids(&mut songs);
        let first = songs[0]["song_id"].as_str().unwrap();
        let second = songs[1]["song_id"].as_str().unwrap();
        assert!(first.ends_with(":0"));
        assert!(second.ends_with(":1"));
        let token = |id: &str| id.split(':').nth(1).unwrap().to_string();
        assert_eq!(token(first), token(second), "one token per import");
        assert_eq!(token(first).len(), 12, "a uuid4().hex[:12] shape");
        assert_ne!(first, "csv:0", "the per-file id is replaced");
    }
}
