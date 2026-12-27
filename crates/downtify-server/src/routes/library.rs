//! The library catalogue and visibility routes (`API-07`).
//!
//! Ports the read half of `downtify/web/routes/library.py`:
//!
//! * `GET  /api/library/summary` — Home-page counts and a short recent-album
//!   shelf, narrowed to what the caller may see (`API-07-05`);
//! * `GET  /api/library/albums` — album tiles for the Library grid (`API-07-06`);
//! * `GET  /api/library/artists` — artist tiles for the Library grid and
//!   Discover (`API-07-08`);
//! * `GET  /api/library/visibility` — what admins hid from users (`API-07-09`);
//! * `POST /api/library/visibility` — hide songs, albums or artists from users,
//!   or show them again (`API-07-10`);
//! * `POST /api/library/lookup` — library rows for search/link songs that are
//!   already downloaded (`API-07-11`);
//! * `POST /api/library/reconcile` — detect moved files, repoint the track
//!   index / playlist catalog / monitor watch rows and refresh the M3U files
//!   (`API-07-01`);
//! * `GET  /api/library/albums/complete` — the songs a library album is
//!   missing, its Deezer / YouTube Music editions best pick first (`API-07-07`);
//! * `GET  /api/library/usage` — the library's size by provider, location and
//!   format, what came in during the period, how downloads ended, songs stored
//!   more than once, slskd's working copies and the disk forecast (`API-07-12`);
//! * `GET  /api/library/usage/scan` — a walk of the downloads, slskd and lyrics
//!   folders, kept for a few minutes (`API-07-13`);
//! * `POST /api/library/compilation` — mark or unmark a library album as a
//!   various-artists compilation (`API-08`).
//!
//! The router is mounted behind `library_only` like the Python one (its
//! `dependencies=[library_only_guard]`): `GET /api/library/albums/complete`
//! reaches Deezer / YouTube Music, so the guard refuses it with `409` while
//! library-only mode is on; every other route below has a local answer and
//! stays open.
//!
//! Deferred, and why (`api-contracts/06-library-catalog-and-tools.md`):
//!
//! * `POST|GET /api/library/external/sync`, `POST /api/library/external/unmap`
//!   (`API-07-02`…`04`) — need the `ExternalSyncJob` runner and the folder
//!   mapping in settings, none of which is ported yet;
//! * the whole maintenance family (`API-08`: `upgrade/*`, `low-bitrate/*`,
//!   `replace*`) — needs the maintenance job runner.
//!
//! The Python side effects the visibility write performs beyond the rules —
//! `library_sync.touch` per flipped path and `library_events.announce_…` — are
//! Python-only: the sync feed and the event announcer are not ported. The same
//! goes for the compilation write's `announce_library_changed` and its
//! `invalidate_library_paths_cache`.

use crate::routes::api_path;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Query, Request, State};
use axum::routing::{get, post};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_core::paths::library_stored_path;
use downtify_db::time::format_iso;
use downtify_library::album_completion::{self, AlbumCompletionError, EngineFuture, Lookup};
use downtify_library::cache_keys::file_content_key;
use downtify_library::catalog::{Entry, VideoCounts, entry_content_key, home_summary};
use downtify_library::compilation::{CompilationFailure, set_album_compilation};
use downtify_library::library_context::{
    LOOKUP_SONG_MAX, LibraryContext, library_album_index, library_artist_index,
    library_context_from_state, list_library_paths, listing_for_request, lookup_library_songs,
    resolve_library_file, resolve_library_video,
};
use downtify_library::matcher::LibraryMatcher;
use downtify_library::reconcile::{reconcile_and_refresh, remap_moved};
use downtify_library::storage_forecast::{held_counts, window_start};
use downtify_library::storage_scan::{plan_folders, scan_folders};
use downtify_library::usage::{DEFAULT_DAYS, clamp_days, snapshot_of, usage_report};
use downtify_library::visibility::{
    KIND_ALBUM, KIND_ARTIST, KIND_TRACK, LibraryVisibility, album_key, artist_key,
};
use downtify_monitor::{EventFilter, KIND_PLAYLIST};
use downtify_sources::deezer;
use downtify_sources::http::HttpClient;
use downtify_sources::providers;
use downtify_sources::song::Song;
use downtify_sources::ytmusic::album_tracks_from_browse_id;
use downtify_sources::ytmusic_search::InnerTubeSearch;
use downtify_tagging::lyrics::DEFAULT_LYRICS_LRC_DIR;

use crate::access::{admin_hidden_rules, allowed_entry_keys};
use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::routes::likes::{announce_likes, sync_liked_playlist};
use crate::settings_service::effective_slskd_settings;
use crate::state::AppState;

/// The number of recent albums the Home summary carries (`library.catalog`).
const RECENT_ALBUMS: usize = 12;
/// Most items one visibility request may carry.
const MAX_VISIBILITY_ITEMS: usize = 2000;
/// How long a walk of the folders is reused, in seconds (`usage.USAGE_SCAN_TTL`).
const USAGE_SCAN_TTL: f64 = 600.0;

/// The library catalogue and visibility routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/library/summary"), get(summary))
        .route(&api_path("/library/albums"), get(albums))
        .route(&api_path("/library/artists"), get(artists))
        .route(
            &api_path("/library/visibility"),
            get(visibility_list).post(visibility_update),
        )
        .route(&api_path("/library/lookup"), post(lookup))
        .route(&api_path("/library/reconcile"), post(reconcile))
        .route(&api_path("/library/albums/complete"), get(complete_album))
        .route(&api_path("/library/usage"), get(library_usage))
        .route(&api_path("/library/usage/scan"), get(library_usage_scan))
        .route(&api_path("/library/compilation"), post(album_compilation))
}

/// The last folder walk, kept for [`USAGE_SCAN_TTL`] (`usage._usage_scan`).
#[derive(Default)]
struct ScanCache {
    /// The whole scan report, `scanned_at` included.
    result: Option<Value>,
    /// When it was taken, for the TTL.
    at: Option<Instant>,
}

/// The process-wide scan cache (`usage._usage_scan`).
static USAGE_SCAN: OnceLock<Mutex<ScanCache>> = OnceLock::new();

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The request's library context (just the download root, like every other
/// server route).
fn context(state: &AppState) -> LibraryContext {
    LibraryContext::new(state.paths.download_dir.clone())
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
fn normalise(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// The saved music videos of the songs a request may see
/// (`usage.music_video_usage` + `music_video.disk_usage`). A hard-linked video
/// counts once, by its `(device, inode)` identity.
async fn music_video_usage(
    state: &AppState,
    ctx: &LibraryContext,
    allowed_files: Option<&HashSet<String>>,
) -> VideoCounts {
    let rows = match state.stores.music_videos.all().await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the saved music videos");
            return VideoCounts::default();
        }
    };
    let wanted: Option<HashSet<String>> =
        allowed_files.map(|files| files.iter().map(|file| normalise(file)).collect());
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut songs = 0i64;
    let mut bytes = 0i64;
    for row in rows {
        if let Some(wanted) = &wanted
            && !wanted.contains(&normalise(&row.file))
        {
            continue;
        }
        let Some(path) = resolve_library_video(&row.video, ctx) else {
            continue;
        };
        let Ok(stat) = std::fs::metadata(&path) else {
            continue;
        };
        songs += 1;
        if seen.insert((stat.dev(), stat.ino())) {
            bytes += stat.len() as i64;
        }
    }
    VideoCounts {
        files: seen.len() as i64,
        songs,
        bytes,
    }
}

/// `GET /api/library/summary` — Home-page counts and a short recent-album
/// shelf. A user's counts leave out what an admin hid from users.
async fn summary(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let entries = listing_for_request(&ctx, allowed.as_ref()).await;
    // Only the videos of the songs this request may see.
    let files: Option<HashSet<String>> = allowed
        .as_ref()
        .map(|_| entries.iter().map(|entry| entry.file.clone()).collect());
    let videos = music_video_usage(&state, &ctx, files.as_ref()).await;
    let summary = home_summary(&entries, RECENT_ALBUMS, videos);
    Ok(Json(serde_json::to_value(summary).map_err(internal)?))
}

/// `GET /api/library/albums` — album tiles for the Library page, without every
/// track row. An admin's tiles note what is hidden from users.
async fn albums(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let hidden = admin_hidden_rules(&state, &principal).await;
    let rows = library_album_index(&ctx, allowed.as_ref(), hidden.as_ref()).await;
    Ok(Json(serde_json::to_value(rows).map_err(internal)?))
}

/// `GET /api/library/artists` — artist tiles for the Library page and
/// Discover. No likes store exists yet, so `liked_paths` is `None`.
async fn artists(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let hidden = admin_hidden_rules(&state, &principal).await;
    let rows = library_artist_index(&ctx, None, allowed.as_ref(), hidden.as_ref()).await;
    Ok(Json(serde_json::to_value(rows).map_err(internal)?))
}

/// `GET /api/library/visibility` — what admins hid from users:
/// `{tracks, albums, artists}`. The store is always built (it is not optional
/// here), so the Python `503 "Library visibility is not ready"` has no path.
async fn visibility_list(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let items = state.visibility.items().await.map_err(internal)?;
    Ok(Json(serde_json::to_value(items).map_err(internal)?))
}

/// `POST /api/library/visibility` — hide songs, albums or artists from users
/// (or show them again). Body: `{"action": "hide"|"show", "items": [...]}`.
/// Admins keep seeing everything either way.
async fn visibility_update(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    // Read what the activity log needs off the request before its body is taken.
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let body = read_json(request).await;

    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let Some(items) = body.get("items").and_then(Value::as_array) else {
        return Err(needs_action_and_items());
    };
    if action != "hide" && action != "show" {
        return Err(needs_action_and_items());
    }
    if items.len() > MAX_VISIBILITY_ITEMS {
        return Err(ApiError::PayloadTooLarge("Too many items".into()));
    }
    let hide = action == "hide";

    // Every apply runs against the library as a user sees it.
    let ctx = context(&state);
    let by_path: HashMap<String, Entry> = listing_for_request(&ctx, None)
        .await
        .into_iter()
        .map(|entry| (normalise(&entry.file), entry))
        .collect();

    let store = &state.visibility;
    let mut labels: Vec<String> = Vec::new();
    for item in items {
        let label = apply_item(store, hide, item, &by_path).await?;
        if !label.is_empty() {
            labels.push(label);
        }
    }
    let changed = labels.len();

    if !labels.is_empty() {
        let shown = labels
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let shown = if labels.len() > 3 {
            format!("{shown} …")
        } else {
            shown
        };
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            if hide {
                "library_hidden"
            } else {
                "library_shown"
            },
            &shown,
            Some(json!({ "count": labels.len() })),
        )
        .await;
    }

    let items = store.items().await.map_err(internal)?;
    Ok(Json(json!({
        "changed": changed,
        "tracks": items.tracks,
        "albums": items.albums,
        "artists": items.artists,
    })))
}

/// `400` for a missing action or item list (`_update_visibility`'s guard).
fn needs_action_and_items() -> ApiError {
    ApiError::BadRequest("Needs an action and a list of items".into())
}

/// Hide or show one item (`_apply_visibility_item`). The label when the rules
/// changed, else `''`.
async fn apply_item(
    store: &LibraryVisibility,
    hide: bool,
    item: &Value,
    by_path: &HashMap<String, Entry>,
) -> ApiResult<String> {
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind == KIND_TRACK {
        let file = normalise(item.get("file").and_then(Value::as_str).unwrap_or(""));
        let entry = by_path.get(&file);
        let title = match entry.and_then(|entry| non_empty(&entry.title)) {
            Some(title) => title.to_string(),
            None => file.clone(),
        };
        let artist = entry
            .map(|entry| entry.artist.trim().to_string())
            .unwrap_or_default();
        let label = if artist.is_empty() {
            title.clone()
        } else {
            format!("{artist} - {title}")
        };
        if !hide {
            let key = match entry {
                Some(entry) => entry_content_key(entry),
                None => item
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            };
            let changed = if key.is_empty() {
                false
            } else {
                store.show(KIND_TRACK, &key).await.map_err(internal)?
            };
            let removed = store.show_track_by_path(&file).await.map_err(internal)?;
            return Ok(if removed > 0 || changed {
                label
            } else {
                String::new()
            });
        }
        let Some(entry) = entry else {
            return Err(ApiError::NotFound("No such track".into()));
        };
        let added = store
            .hide(
                KIND_TRACK,
                &entry_content_key(entry),
                &label,
                entry.album.trim(),
                &file,
            )
            .await
            .map_err(internal)?;
        return Ok(if added { label } else { String::new() });
    }
    if kind == KIND_ALBUM {
        let artist = item
            .get("artist")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            return Err(ApiError::BadRequest("Album needs a title".into()));
        }
        let key = album_key(&artist, &title);
        let changed = if hide {
            store
                .hide(KIND_ALBUM, &key, &title, &artist, "")
                .await
                .map_err(internal)?
        } else {
            store.show(KIND_ALBUM, &key).await.map_err(internal)?
        };
        return Ok(if changed { title } else { String::new() });
    }
    if kind == KIND_ARTIST {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() {
            return Err(ApiError::BadRequest("Artist needs a name".into()));
        }
        let key = artist_key(&name);
        let changed = if hide {
            store
                .hide(KIND_ARTIST, &key, &name, "", "")
                .await
                .map_err(internal)?
        } else {
            store.show(KIND_ARTIST, &key).await.map_err(internal)?
        };
        return Ok(if changed { name } else { String::new() });
    }
    Err(ApiError::BadRequest("Unknown item kind".into()))
}

/// `Some(text)` when `text` has non-whitespace content.
fn non_empty(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// `POST /api/library/lookup` — library rows for search/link songs already
/// downloaded, up to 200 (`API-07-11`).
///
/// With `detailed: true`: `{matches: [{input_index, id?, match, row}]}`, one
/// per requested song the library has, matched by song key. The Python matcher
/// tries a catalog id first (`match.py`'s other half); that index is not ported,
/// so every match here reports `"song_key"`.
async fn lookup(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let body = read_json(request).await;
    let raw = body
        .get("songs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;

    if body.get("detailed").and_then(Value::as_bool) == Some(true) {
        let songs: Vec<Song> = raw
            .iter()
            .take(LOOKUP_SONG_MAX)
            .map(song_from_value)
            .collect();
        let matcher = LibraryMatcher::build(listing_for_request(&ctx, allowed.as_ref()).await);
        let mut matches: Vec<Value> = Vec::new();
        for (index, (song, source)) in songs.iter().zip(raw.iter()).enumerate() {
            let artist = lookup_artist(song);
            let Some(row) = matcher.match_song(&song.name, &artist) else {
                continue;
            };
            let mut item = json!({
                "input_index": index,
                "match": "song_key",
                "row": row,
            });
            if let Some(id) = source.get("id")
                && !id.is_null()
            {
                item["id"] = id.clone();
            }
            matches.push(item);
        }
        return Ok(Json(json!({ "matches": matches })));
    }

    let songs: Vec<Song> = raw.iter().map(song_from_value).collect();
    let rows = lookup_library_songs(&ctx, &songs, allowed.as_ref()).await;
    Ok(Json(serde_json::to_value(rows).map_err(internal)?))
}

/// The query for `GET /api/library/albums/complete`.
#[derive(Deserialize)]
struct AlbumCompleteQuery {
    /// The album's artist (`artist`).
    artist: Option<String>,
    /// The album's title (`album`).
    album: Option<String>,
}

/// `GET /api/library/albums/complete` — the songs a library album is missing
/// (`API-07-07`).
///
/// `{album, candidates, partial}` from the album-editions engine: the Deezer
/// (else YouTube Music) editions of `artist` - `album`, each an edition's
/// tracks marked `owned` with the `library_file` holding them, best pick
/// first. A `400` when either query parameter is blank, a `404` when the album
/// is not in the library, and a `502` when neither catalogue answers.
async fn complete_album(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<AlbumCompleteQuery>,
) -> ApiResult<Json<Value>> {
    let artist = query.artist.unwrap_or_default();
    let title = query.album.unwrap_or_default();
    if non_empty(&artist).is_none() || non_empty(&title).is_none() {
        return Err(ApiError::BadRequest(
            "artist and album are required".to_string(),
        ));
    }
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let lookup = LiveLookup::new();
    let answer = album_completion::complete_album(
        &ctx,
        &artist,
        &title,
        allowed.as_ref(),
        &lookup,
        Some(&state.stores.album_editions),
    )
    .await;
    match answer {
        Ok(value) => Ok(Json(value)),
        Err(AlbumCompletionError::NotInLibrary(_)) => Err(ApiError::NotFound(
            "This album is not in your library".to_string(),
        )),
        Err(AlbumCompletionError::Lookup(message)) => Err(ApiError::BadGateway(message)),
    }
}

/// The live catalogue lookup the Complete-album route injects into the engine
/// (`album_completion.Lookup`): Deezer for the primary search and edition
/// reads, YouTube Music for the fallback.
struct LiveLookup {
    /// Deezer's throttle-aware HTTP client.
    http: HttpClient,
    /// YouTube Music's anonymous search reader.
    ytm: InnerTubeSearch,
}

impl LiveLookup {
    /// A lookup over fresh clients.
    fn new() -> Self {
        LiveLookup {
            http: HttpClient::new(),
            ytm: InnerTubeSearch::new(),
        }
    }
}

impl Lookup for LiveLookup {
    fn search_deezer<'a>(
        &'a self,
        artist: &'a str,
        title: &'a str,
    ) -> EngineFuture<'a, Result<Vec<Value>, String>> {
        Box::pin(async move {
            deezer::search_albums_by(&self.http, artist, title)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn read_deezer<'a>(&'a self, album_id: &'a str) -> EngineFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            deezer::album_release(&self.http, album_id)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn search_youtube<'a>(&'a self, query: &'a str, limit: usize) -> EngineFuture<'a, Vec<Value>> {
        Box::pin(async move { providers::search_albums(&self.ytm, query, limit).await })
    }

    fn read_youtube<'a>(&'a self, browse_id: &'a str) -> EngineFuture<'a, Vec<Value>> {
        Box::pin(async move {
            album_tracks_from_browse_id(&self.ytm, browse_id)
                .await
                .iter()
                .filter_map(|song| serde_json::to_value(song).ok())
                .collect()
        })
    }
}

/// `POST /api/library/reconcile` — detect moved files and refresh the playlist
/// M3U files (`API-07-01`).
///
/// The response is the reconcile result plus `likes_updated`. Unlike Python
/// there is no "Downloader not ready" path: the download runner is always built
/// with the state. The monitor's watch rows are repointed here, after the
/// library pass, because the library crate does not own the monitor store.
async fn reconcile(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let settings = state.settings.all();
    let ctx = library_context_from_state(
        state.paths.download_dir.clone(),
        &settings,
        Some(state.track_index.clone()),
        None,
        HashSet::new(),
        HashSet::new(),
    );

    let catalog = state.stores.playlists.clone();
    let mut result =
        reconcile_and_refresh(&ctx, &settings, Some(&state.track_index), Some(&catalog))
            .await
            .map_err(internal)?;

    // Point the monitor's watch rows at the moved files (the library crate does
    // not own the monitor store). The watch's affected playlists join the set.
    for (tid, path) in &result.moved {
        match state.monitor.update_filename_for_spotify(tid, path).await {
            Ok(names) => result.playlists_affected.extend(names),
            Err(err) => {
                tracing::warn!(%err, "library reconcile: monitor refresh failed");
            }
        }
    }
    result.playlists_affected.sort();
    result.playlists_affected.dedup();

    // Liked files follow their moves too; a moved like rewrites the M3U and
    // tells open pages.
    let likes_updated = remap_moved(&state.stores.likes, &ctx)
        .await
        .map_err(internal)?;
    if likes_updated > 0 {
        sync_liked_playlist(&state).await;
        announce_likes(&state).await;
    }

    Ok(Json(json!({
        "paths_updated": result.paths_updated,
        "pruned_stale": result.pruned_stale,
        "content_keys_backfilled": result.content_keys_backfilled,
        "playlists_affected": result.playlists_affected,
        "refresh_m3u": result.refresh_m3u,
        "refresh_navidrome": result.refresh_navidrome,
        "likes_updated": likes_updated,
    })))
}

/// `GET /api/library/usage` query (`?days=`, 1–365, default 30).
#[derive(Debug, Deserialize)]
struct UsageQuery {
    /// The period the usage page covers, as text (parse failures fall back).
    days: Option<String>,
}

/// `GET /api/library/usage/scan` query (`?refresh=`).
#[derive(Debug, Deserialize)]
struct ScanQuery {
    /// Bypass the cached walk.
    refresh: Option<String>,
}

/// The full library context a usage request reads (`services.state.library_context`):
/// the slskd and extra roots resolved from settings, the track index and what
/// the trash hides. Unlike the other catalogue routes (a bare download root),
/// the usage report needs the slskd folder to split working copies and to plan
/// the scan.
async fn usage_context(state: &AppState) -> LibraryContext {
    let (hidden_files, hidden_resolved) = match &state.library_trash {
        Some(trash) => trash.hidden().await.unwrap_or_default(),
        None => (HashSet::new(), HashSet::new()),
    };
    let settings = state.settings.all();
    library_context_from_state(
        state.paths.download_dir.clone(),
        &settings,
        Some(state.track_index.clone()),
        None,
        hidden_files,
        hidden_resolved,
    )
}

/// What [`usage_report`] reads of the library (`services.usage.usage_library_inputs`).
struct UsageInputs {
    /// The listing rows.
    entries: Vec<Value>,
    /// `{stored path: provider}`.
    providers: BTreeMap<String, String>,
    /// `{stored path: download time}`.
    recorded: BTreeMap<String, String>,
    /// `{library path: size}` of the slskd transfers still on disk.
    sources: BTreeMap<String, i64>,
    /// Whether slskd leaves its files in place.
    slskd_in_place: bool,
    /// Every path the track index or the provider log knows.
    referenced: HashSet<String>,
}

/// The listing and what is known of its files (`services.usage.usage_library_inputs`).
async fn usage_inputs(state: &AppState, ctx: &LibraryContext) -> ApiResult<UsageInputs> {
    let rows = listing_for_request(ctx, None).await;
    // `{path: content key}` by the (normalised) stored path; the empty path is
    // dropped, duplicates keep the last row, exactly like the Python dict.
    let mut keys: HashMap<String, String> = HashMap::new();
    let mut entries: Vec<Value> = Vec::with_capacity(rows.len());
    for entry in rows {
        let path = normalise(&entry.file);
        if !path.is_empty() {
            keys.insert(path, entry_content_key(&entry));
        }
        entries.push(serde_json::to_value(&entry).map_err(internal)?);
    }

    let recorded = state
        .stores
        .file_providers
        .recorded(&keys)
        .await
        .map_err(internal)?;
    let mut providers: BTreeMap<String, String> = BTreeMap::new();
    let mut recorded_at: BTreeMap<String, String> = BTreeMap::new();
    let mut referenced: HashSet<String> = HashSet::new();
    for (path, details) in &recorded {
        providers.insert(path.clone(), details.provider.clone());
        recorded_at.insert(path.clone(), details.recorded_at.clone());
        referenced.insert(path.clone());
    }
    let filenames = state.track_index.list_filenames().await.map_err(internal)?;
    for filename in filenames {
        referenced.insert(filename);
    }

    let sources = working_sources(state, ctx).await?;
    let settings = state.settings.all();
    let slskd_in_place = effective_slskd_settings(&settings)
        .get("leave_in_place")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    Ok(UsageInputs {
        entries,
        providers,
        recorded: recorded_at,
        sources,
        slskd_in_place,
        referenced,
    })
}

/// `{library path: size}` of the slskd transfers copied into the library and
/// still on disk (`services.usage._working_sources`).
async fn working_sources(
    state: &AppState,
    ctx: &LibraryContext,
) -> ApiResult<BTreeMap<String, i64>> {
    let mut found: BTreeMap<String, i64> = BTreeMap::new();
    let raw = state
        .stores
        .file_providers
        .sources()
        .await
        .map_err(internal)?;
    for source in raw {
        let path = PathBuf::from(&source);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let stored = library_stored_path(
            &path,
            &ctx.download_dir,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
        );
        found.insert(stored, meta.len() as i64);
    }
    Ok(found)
}

/// The volume's `{total, used, free}` bytes (`services.usage._disk_usage`).
fn disk_usage(path: &Path) -> Option<BTreeMap<String, i64>> {
    let (total, used, free) = downtify_download::disk_guard::disk_usage(path)?;
    let mut map = BTreeMap::new();
    map.insert("total".to_string(), total as i64);
    map.insert("used".to_string(), used as i64);
    map.insert("free".to_string(), free as i64);
    Some(map)
}

/// `(watch_events, watched_playlists, queued)` — what the storage forecast needs
/// from the Playlist Monitor and the queue (`services.usage._forecast_inputs`).
async fn forecast_inputs(state: &AppState) -> (Vec<Value>, Vec<Value>, i64) {
    let queued = state.stores.queue.len().await.unwrap_or(0);

    let monitor = &state.monitor;
    let holdings = monitor
        .list_all_downloaded_tracks()
        .await
        .unwrap_or_default();
    let held_rows: Vec<Value> = holdings
        .iter()
        .map(|holding| {
            json!({
                "playlist_id": holding.playlist_id,
                "filename": holding.filename,
            })
        })
        .collect();
    let held = held_counts(&held_rows);
    let failing = monitor.history().failure_counts().await.unwrap_or_default();

    let mut watched: Vec<Value> = Vec::new();
    for watch in monitor.list_playlists(None).await.unwrap_or_default() {
        // Artist watches count releases, not songs.
        if watch.kind == KIND_PLAYLIST && watch.enabled && watch.last_checked.is_some() {
            watched.push(json!({
                "id": watch.id,
                "name": watch.name,
                "expected": watch.last_track_count,
                "held": held.get(&watch.id).copied().unwrap_or(0),
                "failing": failing.get(&watch.id).copied().unwrap_or(0),
            }));
        }
    }

    let events = monitor
        .history()
        .events(EventFilter::All)
        .await
        .unwrap_or_default();
    let watch_events: Vec<Value> = events
        .iter()
        .map(|event| {
            json!({
                "playlist_id": event.playlist_id,
                "watch_key": event.watch_key,
                "watch_name": event.watch_name,
                "user_id": event.user_id,
                "track_id": event.track_id,
                "outcome": event.outcome,
                "filename": event.filename,
                "provider": event.provider,
                "initial": event.initial,
                "happened_at": event.happened_at,
            })
        })
        .collect();
    (watch_events, watched, queued)
}

/// `GET /api/library/usage` — the library's size by provider, location and
/// format, the period's additions, download outcomes, duplicates, slskd's
/// working copies, the music videos and the disk forecast (`API-07-12`).
async fn library_usage(
    State(state): State<AppState>,
    Query(query): Query<UsageQuery>,
) -> ApiResult<Json<Value>> {
    let days = clamp_days(
        query
            .days
            .as_deref()
            .and_then(parse_int)
            .unwrap_or(DEFAULT_DAYS),
    );
    let now = Utc::now();
    let start = now - Duration::days(days);
    let ctx = usage_context(&state).await;
    let inputs = usage_inputs(&state, &ctx).await?;

    // One read covers the period and the forecast's own window.
    let first_day = std::cmp::min(start.date_naive(), window_start(now))
        .format("%Y-%m-%d")
        .to_string();
    let snapshots = state
        .stores
        .usage_snapshots
        .since(&first_day)
        .await
        .map_err(internal)?;
    let downloads: Vec<Value> = state
        .stores
        .downloads
        .since(&format_iso(start))
        .await
        .map_err(internal)?
        .into_iter()
        .map(|row| {
            json!({
                "at": row.at,
                "outcome": row.outcome,
                "provider": row.provider,
                "bytes": row.bytes,
            })
        })
        .collect();
    let downloads_since = state.stores.downloads.first_at().await.map_err(internal)?;
    let disk = disk_usage(&ctx.download_dir);
    let (watch_events, watched_playlists, queued) = forecast_inputs(&state).await;

    let mut report = usage_report(
        &inputs.entries,
        &inputs.providers,
        &inputs.recorded,
        &inputs.sources,
        inputs.slskd_in_place,
        &inputs.referenced,
        &snapshots,
        &downloads,
        downloads_since,
        disk.as_ref(),
        now,
        days,
        None,
        &watch_events,
        &watched_playlists,
        queued,
        // No extra-folder service is ported yet, so no duplicate is attributed
        // to a user folder (the Python `user_folder_service.folders()`).
        &[],
    );
    let videos = music_video_usage(&state, &ctx, None).await;
    if let Value::Object(map) = &mut report {
        map.insert(
            "music_videos".to_string(),
            serde_json::to_value(videos).map_err(internal)?,
        );
    }
    // Note the day's size, so the usage page has a growth curve even when
    // nobody opens it. A failure is not the request's problem.
    let _ = state
        .stores
        .usage_snapshots
        .record(&snapshot_of(&report), now)
        .await;
    Ok(Json(report))
}

/// `GET /api/library/usage/scan` — what the downloads, slskd and lyrics folders
/// hold by kind, leftover temporary files and orphaned sidecars. The walk is
/// kept for [`USAGE_SCAN_TTL`] seconds unless `?refresh=` (`API-07-13`).
async fn library_usage_scan(
    State(state): State<AppState>,
    Query(query): Query<ScanQuery>,
) -> ApiResult<Json<Value>> {
    let refresh = query.refresh.as_deref().map(parse_flag).unwrap_or(false);

    let cache = USAGE_SCAN.get_or_init(|| Mutex::new(ScanCache::default()));
    {
        let guard = cache.lock().unwrap();
        let fresh = guard
            .at
            .is_some_and(|at| at.elapsed().as_secs_f64() < USAGE_SCAN_TTL);
        if !refresh
            && fresh
            && let Some(result) = &guard.result
        {
            return Ok(Json(result.clone()));
        }
    }

    let ctx = usage_context(&state).await;
    let lyrics_dir = match state.settings.get("lyrics_lrc_dir") {
        Some(Value::String(text)) if !text.trim().is_empty() => PathBuf::from(text),
        _ => PathBuf::from(DEFAULT_LYRICS_LRC_DIR),
    };
    let (folders, lyrics_folder) = plan_folders(
        &ctx.download_dir,
        ctx.slskd_dir.as_deref(),
        Some(&lyrics_dir),
    );
    let stems: Vec<String> = list_library_paths(&ctx)
        .await
        .into_iter()
        .map(|stored| strip_suffix_posix(&stored))
        .collect();

    let mut result = scan_folders(&folders, lyrics_folder.as_ref(), &stems, None);
    if let Value::Object(map) = &mut result {
        map.insert("scanned_at".to_string(), Value::String(now_rfc3339()));
    }

    let mut guard = cache.lock().unwrap();
    guard.result = Some(result.clone());
    guard.at = Some(Instant::now());
    Ok(Json(result))
}

/// `POST /api/library/compilation` — mark (`compilation: true`) or unmark a
/// library album as a various-artists compilation (`API-08`).
///
/// Body `{files, compilation}` -> `{album, album_artist, compilation, changed,
/// failed}`. Rewrites only the album-artist tag and the compilation flag of
/// every file, keeps them where they are, and remembers the album for its later
/// downloads (`downtify/tagging/compilation.py`). Files already in the asked
/// state are only re-read into the Library's listing (`changed` is empty): the
/// button is only offered from a listing that disagrees with the tags, so that
/// listing is what's stale.
///
/// The marks store is always built (unlike Python's optional one), so the
/// `500 "Library not ready"` has no path here.
async fn album_compilation(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    // Read what the activity log needs off the request before its body is taken.
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let body = read_json(request).await;

    let raw_files = body.get("files").and_then(Value::as_array);
    if raw_files.is_none_or(|files| files.is_empty()) {
        return Err(ApiError::BadRequest("files is required".into()));
    }
    let raw_files = raw_files.expect("checked above");
    let Some(want) = body.get("compilation").and_then(Value::as_bool) else {
        return Err(ApiError::BadRequest(
            "compilation must be true or false".into(),
        ));
    };

    let ctx = context(&state);
    let mut files: Vec<(String, PathBuf)> = Vec::with_capacity(raw_files.len());
    for raw in raw_files {
        let file = normalise(raw.as_str().unwrap_or_default());
        let full = if file.is_empty() {
            None
        } else {
            resolve_library_file(&file, &ctx)
        };
        let Some(full) = full else {
            return Err(ApiError::NotFound(format!("File not found: {file}")));
        };
        files.push((file, full));
    }
    // A rewrite can change a file's size, so its content key: whatever is keyed
    // by it (owners, hidden rules, provider) follows it below.
    let old_keys: Vec<String> = files
        .iter()
        .map(|(_, full)| file_content_key(full).unwrap_or_default())
        .collect();

    let marks = &state.stores.compilation_marks;
    let result = match set_album_compilation(&files, want, marks).await {
        Ok(result) => result,
        Err(CompilationFailure::Already(result)) => {
            for (file, full) in &files {
                after_replacement(&state, file, full).await;
            }
            return Ok(Json(json!({
                "album": result.album,
                "album_artist": result.album_artist,
                "compilation": result.compilation,
                "changed": [],
                "failed": [],
            })));
        }
        Err(CompilationFailure::Rejected(err)) => {
            return Err(ApiError::BadRequest(err.to_string()));
        }
        Err(CompilationFailure::Store(message)) => {
            return Err(ApiError::Internal(message));
        }
    };

    for (index, (file, full)) in files.iter().enumerate() {
        if !result.changed.iter().any(|changed| changed == file) {
            continue;
        }
        let new_key = file_content_key(full).unwrap_or_default();
        rekey_file_owners(&state, &old_keys[index], &new_key, file).await;
        after_replacement(&state, file, full).await;
    }

    let label = format!("{} - {}", result.album_artist, result.album);
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "album_compilation",
        label.trim_matches(|c| c == ' ' || c == '-'),
        Some(json!({
            "album": result.album,
            "compilation": result.compilation,
            "files": result.changed.len(),
        })),
    )
    .await;

    Ok(Json(json!({
        "album": result.album,
        "album_artist": result.album_artist,
        "compilation": result.compilation,
        "changed": result.changed,
        "failed": result.failed,
    })))
}

/// Point a rewritten file's keyed rows at its new content key
/// (`services.ownership.rekey_file_owners`). A failure of any one store is
/// logged and ignored, as the Python best-effort pass does. The
/// playlist-hidden and YouTube-upgrade stores it also rekeys are not ported.
pub(crate) async fn rekey_file_owners(state: &AppState, old_key: &str, new_key: &str, file: &str) {
    if old_key.is_empty() || new_key.is_empty() || new_key == old_key {
        return;
    }
    if let Err(err) = state
        .stores
        .track_owners
        .rekey(old_key, new_key, file)
        .await
    {
        tracing::debug!(%err, file, "could not rekey owners");
    }
    if let Err(err) = state.visibility.rekey_track(old_key, new_key, file).await {
        tracing::debug!(%err, file, "could not rekey a hidden track");
    }
    if let Err(err) = state
        .stores
        .file_providers
        .rekey(old_key, new_key, file)
        .await
    {
        tracing::debug!(%err, file, "could not rekey the provider");
    }
}

/// The caches that describe `file` by its contents catch up after a rewrite
/// (`library_tools.after_replacement`). The library-listing refresh and
/// `invalidate_library_paths_cache` are not ported; what is left is the
/// metadata cache re-reading the file's tags and the track index picking it up
/// again under its (possibly new) size.
pub(crate) async fn after_replacement(state: &AppState, file: &str, full: &Path) {
    if let Err(err) = state.metadata_cache.refresh(file, full).await {
        tracing::debug!(%err, file, "metadata cache refresh failed");
    }
    if let Ok(Some(spotify_id)) = state.track_index.spotify_id_for_filename(file).await {
        let _ = state
            .track_index
            .register(&spotify_id, file, Some(full))
            .await;
    }
}

/// The current instant as RFC-3339 (`datetime.now(timezone.utc).isoformat()`).
fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// A stored path without its extension, POSIX-separated
/// (`Path(stored).with_suffix('').as_posix()`).
fn strip_suffix_posix(stored: &str) -> String {
    Path::new(stored)
        .with_extension("")
        .to_string_lossy()
        .replace('\\', "/")
}

/// Python's `int(text)`, `None` when it isn't a number.
fn parse_int(text: &str) -> Option<i64> {
    text.trim().parse::<i64>().ok()
}

/// A query flag the way FastAPI reads a `bool` (`1`, `true`, `yes`, `on`, …).
fn parse_flag(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on" | "t" | "y"
    )
}

/// Reset the process-wide scan cache (the Python tests swap `_usage_scan` out).
#[cfg(test)]
fn reset_scan_cache() {
    if let Some(cache) = USAGE_SCAN.get() {
        *cache.lock().unwrap() = ScanCache::default();
    }
}

/// Parse one `songs[]` row (`song_lookup_keys`: `title or name` for the title,
/// `artist or artists[0]` for the artist). The row is often just
/// `{"artist", "name"}` — the full [`Song`] shape is not required — and extra
/// keys (`id`, `isrc`, …) are ignored.
fn song_from_value(raw: &Value) -> Song {
    let artist = raw
        .get("artist")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let artists: Vec<String> = raw
        .get("artists")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(|name| name.trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    let name = raw
        .get("title")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .or_else(|| raw.get("name").and_then(Value::as_str).and_then(non_empty))
        .unwrap_or("")
        .to_string();
    Song {
        name,
        artist,
        artists,
        ..Default::default()
    }
}

/// The artist to match a lookup song by: its `artist`, else its first credited
/// artist.
fn lookup_artist(song: &Song) -> String {
    let artist = song.artist.trim();
    if !artist.is_empty() {
        return artist.to_string();
    }
    song.artists
        .first()
        .map(|name| name.trim().to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lookup_row_reads_the_title_or_the_name() {
        let named = song_from_value(&json!({ "artist": "Coldplay", "name": "Fix You" }));
        assert_eq!(named.name, "Fix You");
        // `title` wins over `name`, like the Python reader.
        let titled =
            song_from_value(&json!({ "artist": "Coldplay", "name": "n", "title": "Fix You" }));
        assert_eq!(titled.name, "Fix You");
        // Unknown keys are ignored, not an error.
        let noisy =
            song_from_value(&json!({ "id": "abc", "isrc": "X", "artist": "A", "name": "T" }));
        assert_eq!(noisy.name, "T");
        assert_eq!(noisy.artist, "A");
    }

    #[test]
    fn a_lookup_artist_falls_back_to_the_first_credited_name() {
        let mut song = Song {
            artists: vec!["First".into(), "Second".into()],
            ..Default::default()
        };
        assert_eq!(lookup_artist(&song), "First");
        song.artist = "Joined".into();
        assert_eq!(lookup_artist(&song), "Joined");
    }

    #[test]
    fn a_path_is_normalised_like_python() {
        assert_eq!(normalise("  Album\\Song.mp3 "), "Album/Song.mp3");
        assert_eq!(normalise("already/fine.mp3"), "already/fine.mp3");
    }

    #[test]
    fn only_non_blank_text_counts() {
        assert_eq!(non_empty("  x "), Some("x"));
        assert_eq!(non_empty("   "), None);
    }

    // ---- `POST /api/library/reconcile` (`API-07-01`) ----

    use downtify_core::env::Paths;
    use downtify_db::{DatabaseSettings, Db};

    /// A temp volume pair that removes itself on drop.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-library-reconcile-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A state over a fresh temp volume pair, with the schemas the reconcile
    /// route touches created (the stores, the track index, the monitor).
    async fn state(tag: &str) -> (AppState, TempDir) {
        let temp = TempDir::new(tag);
        let download_dir = temp.0.join("downloads");
        let data_dir = temp.0.join("data");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let paths = Paths {
            download_dir,
            database_dir: data_dir.clone(),
            ytdlp_dir: data_dir.join("ytdlp"),
            web_gui_location: data_dir.join("dist"),
        };
        let db = Db::new(DatabaseSettings::sqlite_default(data_dir));
        let state = AppState::new(paths, db);
        state.stores.ensure_schemas().await.unwrap();
        state.track_index.ensure_schema().await.unwrap();
        state.monitor.ensure_schema().await.unwrap();
        (state, temp)
    }

    /// Call the reconcile handler as an admin would (`state.track_index` and
    /// the playlist catalog carry the rows).
    async fn run_reconcile(state: &AppState) -> ApiResult<Json<Value>> {
        reconcile(State(state.clone())).await
    }

    #[tokio::test]
    async fn reconcile_repoints_a_moved_file_and_rewrites_the_m3u() {
        let (state, _temp) = state("reconcile").await;
        let download_dir = state.paths.download_dir.clone();

        // A downloaded file the track index and a playlist both point at.
        let original = download_dir.join("Coldplay/Yellow.mp3");
        std::fs::create_dir_all(original.parent().unwrap()).unwrap();
        std::fs::write(&original, b"data").unwrap();
        state
            .track_index
            .register(
                "4uLU6hMCjMI75M1A2tKUQC",
                "Coldplay/Yellow.mp3",
                Some(&original),
            )
            .await
            .unwrap();
        let list = state
            .stores
            .playlists
            .create(1, "Chill", true, "")
            .await
            .unwrap()
            .unwrap();
        let ck = downtify_library::cache_keys::file_content_key(&original).unwrap();
        state
            .stores
            .playlists
            .set_tracks(
                list.id,
                &[downtify_db::store::PlaylistTrack {
                    file: "Coldplay/Yellow.mp3".to_string(),
                    content_key: ck,
                }],
            )
            .await
            .unwrap();

        // The file moves (same content key); the old path is gone.
        let moved = download_dir.join("Coldplay/Parachutes/Yellow.mp3");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&original, &moved).unwrap();

        let Json(body) = run_reconcile(&state).await.unwrap();
        // Both the track-index row and the playlist row repoint (Python counts
        // one per row, so `>= 1` like `test_reconcile_updates_stale_path`).
        assert!(body["paths_updated"].as_u64().unwrap() >= 1);
        assert_eq!(body["pruned_stale"], 0);
        assert_eq!(body["refresh_m3u"], true);
        assert_eq!(body["refresh_navidrome"], false);
        assert_eq!(body["likes_updated"], 0);
        let affected = body["playlists_affected"].as_array().unwrap();
        assert!(affected.iter().any(|name| name == "Chill"));

        // The track index followed the move.
        assert_eq!(
            state
                .track_index
                .lookup("4uLU6hMCjMI75M1A2tKUQC")
                .await
                .unwrap()
                .as_deref(),
            Some("Coldplay/Parachutes/Yellow.mp3")
        );
        // The M3U was rewritten with the new path.
        let m3u_path = downtify_tagging::m3u::m3u_path_for(
            &download_dir,
            "Chill",
            Some(&downtify_tagging::m3u::sanitize_playlist_name("Chill")),
        );
        let text = std::fs::read_to_string(m3u_path).unwrap();
        assert!(text.contains("Coldplay/Parachutes/Yellow.mp3"));
    }

    #[tokio::test]
    async fn reconcile_prunes_a_file_that_is_gone() {
        let (state, _temp) = state("prune").await;
        let download_dir = state.paths.download_dir.clone();
        // A track-index row whose file never landed on disk.
        state
            .track_index
            .register("0000000000000000000000", "Gone/song.mp3", None)
            .await
            .unwrap();

        let Json(body) = run_reconcile(&state).await.unwrap();
        assert_eq!(body["pruned_stale"], 1);
        assert_eq!(body["paths_updated"], 0);
        // No playlist was affected, so nothing was rewritten.
        assert_eq!(body["refresh_m3u"], false);
        assert!(state.track_index.all_rows().await.unwrap().is_empty());
        // Nothing to do: the download root holds no audio.
        let _ = download_dir;
    }

    // ---- `GET /api/library/albums/complete` (`API-07-07`) ----

    /// Call the Complete-album handler for `artist` - `album` as a caller who
    /// may see the whole library.
    async fn run_complete_album(
        state: &AppState,
        artist: &str,
        album: &str,
    ) -> ApiResult<Json<Value>> {
        let query = AlbumCompleteQuery {
            artist: Some(artist.to_string()),
            album: Some(album.to_string()),
        };
        complete_album(
            State(state.clone()),
            Extension(Principal::public()),
            Query(query),
        )
        .await
    }

    #[tokio::test]
    async fn complete_album_refuses_a_blank_artist_or_album() {
        let (state, _temp) = state("complete-blank").await;
        for (artist, album) in [("  ", "Album"), ("Artist", "   ")] {
            let err = run_complete_album(&state, artist, album).await.unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(ref m) if m == "artist and album are required"),
                "{artist:?} - {album:?}"
            );
        }
    }

    #[tokio::test]
    async fn complete_album_is_a_404_for_an_album_not_in_the_library() {
        let (state, _temp) = state("complete-missing").await;
        // An empty download root: no rows for the album, so the engine answers
        // `AlbumNotInLibrary` before any catalogue read.
        let err = run_complete_album(&state, "Nobody", "Nothing")
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::NotFound(ref m) if m == "This album is not in your library")
        );
    }

    // ---- `GET /api/library/usage` (`API-07-12`) ----

    /// Write `size` bytes to `path`, creating its parents.
    fn write_file(path: &std::path::Path, size: usize) -> std::path::PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![b'x'; size]).unwrap();
        path.to_path_buf()
    }

    /// Point the state at an slskd source folder with copies *not* left in
    /// place (the usage report splits working copies on this).
    fn use_slskd(state: &AppState, slskd: &std::path::Path) {
        state.settings.set(
            "slskd",
            json!({
                "leave_in_place": false,
                "source_dir": slskd.to_string_lossy().to_string(),
            }),
        );
    }

    async fn run_usage(state: &AppState, days: &str) -> ApiResult<Json<Value>> {
        library_usage(
            State(state.clone()),
            Query(UsageQuery {
                days: Some(days.to_string()),
            }),
        )
        .await
    }

    #[tokio::test]
    async fn the_usage_report_keeps_the_transfer_apart_and_notes_the_day() {
        let (state, temp) = state("usage-report").await;
        let downloads = state.paths.download_dir.clone();
        let slskd = temp.0.join("slskd");
        std::fs::create_dir_all(&slskd).unwrap();

        // A library file, the slskd transfer it was copied from, and an slskd
        // stray nothing calls a song while copies aren't left in place.
        write_file(&downloads.join("Artist - Song.flac"), 60);
        let transfer = write_file(&slskd.join("user/01 Song.flac"), 50);
        write_file(&slskd.join("user/Stray.flac"), 7);
        use_slskd(&state, &slskd);
        state
            .stores
            .file_providers
            .record(
                "key",
                "Artist - Song.flac",
                "slskd",
                &transfer.to_string_lossy(),
            )
            .await
            .unwrap();

        let Json(report) = run_usage(&state, "30").await.unwrap();

        assert_eq!(report["days"], 30);
        assert_eq!(report["library"]["files"], 1);
        assert_eq!(report["library"]["bytes"], 60);
        assert_eq!(report["library"]["by_provider"][0]["id"], "slskd");
        // The recorded transfer, and an slskd file no one calls a song.
        assert_eq!(report["working"]["files"], 2);
        assert_eq!(report["working"]["bytes"], 57);
        assert_eq!(report["working"]["slskd_in_place"], false);
        assert!(report["disk"]["total"].as_i64().unwrap() > 0);
        let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();
        let snapshot = state.stores.usage_snapshots.since(&today).await.unwrap();
        let rows: Vec<(i64, i64, i64)> = snapshot
            .iter()
            .map(|row| {
                (
                    row["files"].as_i64().unwrap(),
                    row["bytes"].as_i64().unwrap(),
                    row["working_files"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(rows, vec![(1, 60, 2)]);
    }

    #[tokio::test]
    async fn the_usage_report_counts_each_music_video_file_once() {
        let (state, _temp) = state("usage-videos").await;
        let downloads = state.paths.download_dir.clone();

        // One video file under two names: it takes room once.
        let video = write_file(&downloads.join("Album/Song-video.mp4"), 40);
        std::fs::create_dir_all(downloads.join("Single")).unwrap();
        std::fs::hard_link(&video, downloads.join("Single/Song-video.mp4")).unwrap();
        state
            .stores
            .music_videos
            .set("Album/Song.mp3", "Album/Song-video.mp4", "abcdefghijk")
            .await
            .unwrap();
        state
            .stores
            .music_videos
            .set("Single/Song.mp3", "Single/Song-video.mp4", "abcdefghijk")
            .await
            .unwrap();

        let Json(report) = run_usage(&state, "30").await.unwrap();

        assert_eq!(report["music_videos"]["files"], 1);
        assert_eq!(report["music_videos"]["songs"], 2);
        assert_eq!(report["music_videos"]["bytes"], 40);
    }

    #[tokio::test]
    async fn the_usage_report_has_no_music_videos_without_rows() {
        let (state, _temp) = state("usage-no-videos").await;

        let Json(report) = run_usage(&state, "30").await.unwrap();

        assert_eq!(report["music_videos"]["files"], 0);
        assert_eq!(report["music_videos"]["songs"], 0);
        assert_eq!(report["music_videos"]["bytes"], 0);
    }

    // ---- `GET /api/library/usage/scan` (`API-07-13`) ----

    async fn run_scan(state: &AppState, refresh: Option<&str>) -> ApiResult<Json<Value>> {
        library_usage_scan(
            State(state.clone()),
            Query(ScanQuery {
                refresh: refresh.map(str::to_string),
            }),
        )
        .await
    }

    #[tokio::test]
    async fn the_folder_scan_is_kept_until_asked_again() {
        reset_scan_cache();
        let (state, temp) = state("usage-scan").await;
        let downloads = state.paths.download_dir.clone();
        let slskd = temp.0.join("slskd");
        let lyrics = temp.0.join("lyrics");
        std::fs::create_dir_all(&slskd).unwrap();
        use_slskd(&state, &slskd);
        // The lyrics folder is configured but not created, so it is not walked
        // on its own (the `.lrc` beside a song is found walking the songs).
        state.settings.set(
            "lyrics_lrc_dir",
            json!(lyrics.to_string_lossy().to_string()),
        );

        write_file(&downloads.join("Song.mp3"), 3);
        let leftover = write_file(&downloads.join("Song.webm.part"), 9);
        let old = std::time::SystemTime::now()
            - std::time::Duration::from_secs(
                downtify_library::storage_scan::LEFTOVER_MIN_AGE as u64 + 60,
            );
        let handle = std::fs::File::options()
            .write(true)
            .open(&leftover)
            .unwrap();
        handle
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        drop(handle);
        write_file(&downloads.join("Gone.lrc"), 4);

        let Json(first) = run_scan(&state, None).await.unwrap();
        let ids: Vec<String> = first["folders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|folder| folder["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, vec!["downloads".to_string(), "slskd".to_string()]);
        assert_eq!(first["leftovers"]["files"], 1);
        assert_eq!(first["orphans"]["files"], 1);

        // The walk is cached: removing the leftover doesn't change the report
        // until `?refresh=` asks for a new one.
        std::fs::remove_file(&leftover).unwrap();
        let Json(cached) = run_scan(&state, None).await.unwrap();
        assert_eq!(cached["leftovers"]["files"], 1);
        let Json(again) = run_scan(&state, Some("true")).await.unwrap();
        assert_eq!(again["leftovers"]["files"], 0);
    }

    // ---- `POST /api/library/compilation` (`API-08`) ----

    use axum::body::Body;
    use axum::http::Request as HttpRequest;

    /// A `POST` request whose body is *value*.
    fn json_request(value: Value) -> Request {
        HttpRequest::builder()
            .method("POST")
            .uri("/api/library/compilation")
            .header("content-type", "application/json")
            .body(Body::from(value.to_string()))
            .unwrap()
    }

    /// Call the compilation handler for *value* as a caller who may manage the
    /// library.
    async fn run_album_compilation(state: &AppState, value: Value) -> ApiResult<Json<Value>> {
        album_compilation(
            State(state.clone()),
            Extension(Principal::public()),
            json_request(value),
        )
        .await
    }

    /// A minimal but valid FLAC: a `fLaC` marker, a STREAMINFO block (so
    /// `lofty` reads a length), and a trailing PADDING block, with no audio
    /// frames. The tag writers add the comments.
    fn flac_fixture(seconds: u32) -> Vec<u8> {
        let sample_rate: u32 = 44_100;
        let total_samples: u32 = sample_rate * seconds;
        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        // STREAMINFO: not the last block (a PADDING block follows), 34-byte
        // body.
        out.push(0x00);
        out.extend_from_slice(&[0x00, 0x00, 0x22]);
        out.extend_from_slice(&4096u16.to_be_bytes()); // min block size
        out.extend_from_slice(&4096u16.to_be_bytes()); // max block size
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // min / max frame size
        // sample rate (20 bits) | channels-1 (3) | bits-1 (5) | total samples
        // (36 bits), packed into the eight bytes that follow.
        let packed: u64 = (u64::from(sample_rate) << 44)
            | (1u64 << 41) // channels - 1 = 1 (stereo)
            | (15u64 << 36) // bits per sample - 1 = 15 (16-bit)
            | u64::from(total_samples);
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&[0u8; 16]); // MD5 of the (absent) samples
        // PADDING: the last metadata block, 256 zero bytes.
        out.push(0x81);
        out.extend_from_slice(&[0x00, 0x01, 0x00]);
        out.extend_from_slice(&[0u8; 256]);
        out
    }

    /// Write a FLAC at *path* tagged with *album* / *album_artist* / *title*.
    fn write_album_file(path: &Path, title: &str, album: &str, album_artist: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, flac_fixture(10)).unwrap();
        let fields = downtify_tagging::tags::TagFields {
            title: title.to_string(),
            artists: vec![album_artist.to_string()],
            album_artist: Some(album_artist.to_string()),
            album: album.to_string(),
            ..Default::default()
        };
        downtify_tagging::tags::embed_metadata(path, &fields).unwrap();
    }

    #[tokio::test]
    async fn album_compilation_needs_files_and_a_flag() {
        let (state, _temp) = state("album-compilation-bad").await;

        let err = run_album_compilation(&state, json!({ "compilation": true }))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(ref m) if m == "files is required"));

        // An empty list is the same as none.
        let err = run_album_compilation(&state, json!({ "files": [] }))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(ref m) if m == "files is required"));

        // The flag is checked before the files are resolved.
        let err = run_album_compilation(&state, json!({ "files": ["a.flac"] }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m == "compilation must be true or false")
        );
    }

    #[tokio::test]
    async fn album_compilation_is_a_404_for_a_file_not_in_the_library() {
        let (state, _temp) = state("album-compilation-404").await;
        let err = run_album_compilation(
            &state,
            json!({ "files": ["Coldplay/Gone.flac"], "compilation": true }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::NotFound(ref m) if m == "File not found: Coldplay/Gone.flac")
        );
    }

    #[tokio::test]
    async fn album_compilation_marks_then_unmarks_and_remembers_it() {
        let (state, _temp) = state("album-compilation").await;
        let download_dir = state.paths.download_dir.clone();
        let yellow = download_dir.join("Coldplay/Parachutes/Yellow.flac");
        let trouble = download_dir.join("Coldplay/Parachutes/Trouble.flac");
        write_album_file(&yellow, "Yellow", "Parachutes", "Coldplay");
        write_album_file(&trouble, "Trouble", "Parachutes", "Coldplay");
        let files = json!([
            "Coldplay/Parachutes/Yellow.flac",
            "Coldplay/Parachutes/Trouble.flac"
        ]);

        // Mark it a compilation: both files get the album artist and flag.
        let Json(body) =
            run_album_compilation(&state, json!({ "files": files, "compilation": true }))
                .await
                .unwrap();
        assert_eq!(body["compilation"], true);
        assert_eq!(body["album"], "Parachutes");
        assert_eq!(body["album_artist"], "Various Artists");
        assert_eq!(body["changed"].as_array().unwrap().len(), 2);
        assert_eq!(body["failed"].as_array().unwrap().len(), 0);
        let meta = downtify_library::metadata::read_audio_metadata(&yellow);
        assert_eq!(meta.album_artist, "Various Artists");
        assert!(meta.compilation);

        // The mark is kept for the album's later downloads.
        let remembered = state
            .stores
            .compilation_marks
            .marked_albums("Parachutes")
            .await
            .unwrap();
        assert_eq!(remembered.len(), 1);
        assert_eq!(remembered[0].album_artist, "Various Artists");

        // Asking for the state it is already in rewrites nothing.
        let Json(again) =
            run_album_compilation(&state, json!({ "files": files, "compilation": true }))
                .await
                .unwrap();
        assert_eq!(again["changed"].as_array().unwrap().len(), 0);

        // Unmark it: the album artist comes back from the mark.
        let Json(back) =
            run_album_compilation(&state, json!({ "files": files, "compilation": false }))
                .await
                .unwrap();
        assert_eq!(back["compilation"], false);
        assert_eq!(back["album_artist"], "Coldplay");
        assert_eq!(back["changed"].as_array().unwrap().len(), 2);
        let meta = downtify_library::metadata::read_audio_metadata(&yellow);
        assert_eq!(meta.album_artist, "Coldplay");
        assert!(!meta.compilation);
        assert!(
            state
                .stores
                .compilation_marks
                .marked_albums("Parachutes")
                .await
                .unwrap()
                .is_empty()
        );
    }
}
