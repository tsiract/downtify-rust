//! The monitor routes: the watches, their progress, the reconcile log, the
//! "Wanted" list and the checks that download (`API-13`, `RG-STEP-08`).
//!
//! The store-backed port of `downtify/web/routes/monitor.py` and the whole of
//! `downtify/web/routes/wanted.py`. Reads answer from what the monitor sweeps
//! already kept and from the library as it stands; the writes start the live
//! engine ([`MonitorEngine`]): adding or retargeting a watch, an immediate
//! check, downloading what a watch misses, and the `wanted` check-all /
//! download-all job. "Check what I have" reads a release's tracklist in the
//! background and stores it, downloading nothing.
//!
//! **Deferred, documented inline.** The `spotify_companion` is not ported, so a
//! personal Spotify mix is never queued for a read and `POST …/check` always
//! answers `check_started` (never `companion_queued`); the artist and podcast
//! checks are their own capability (`RES-01`), so `download-missing` and the
//! `wanted` job start a check that this engine answers with a clear error for
//! an artist watch (the playlist half is complete). The companion-only
//! `PlaylistNotPublic` fallback in the URL resolver is kept. The discover store
//! is not ported either, so `GET /api/monitor/artist-suggestions` answers its
//! *library* half (the artists the caller can see, by track then album count)
//! with an empty *listening* list (`API-13-01`).

use crate::routes::api_path;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use axum::extract::{Extension, Path as UrlPath, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_core::naming::file_name_key;
use downtify_core::paths::resolve_library_file;
use downtify_library::catalog::Entry;
use downtify_library::library_context::{
    LibraryContext, library_artist_index, list_entries_for_stored_paths,
};
use downtify_monitor::artist_suggestions::{artist_candidates, artist_suggestions};
use downtify_monitor::retry_backoff::{Backoff, every_failure};
use downtify_monitor::watch::normalize_release_types;
use downtify_monitor::watch::{musicbrainz_artist_key, playlist_watch_key};
use downtify_monitor::watch_cover::{saved_watch_cover, watch_cover_url};
use downtify_monitor::watch_progress::{
    add_up, artist_progress, held_by_watch, playlist_progress, progress_row, repeats_by_watch,
};
use downtify_monitor::watch_stats::{first_events, holders_by_file, providers_from_events};
use downtify_monitor::{
    CHOICES, EventFilter, Holding, KIND_ARTIST, KIND_PLAYLIST, KIND_PODCAST, LibrarySongs,
    MonitoredPlaylist, OUTCOME_UNKNOWN, QueuePause, ReconcileRoots, WatchEvent, WatchFailure,
    WatchUpdate, artist_releases, artist_watches, fetch_playlist, musicbrainz_kinds_from,
    parse_playlist_url, provenance, reads, reconcile_downloaded_tracks, source_tracks,
    take_inventory, wanted_view, watch_stats,
};
use downtify_sources::http::HttpClient;
use downtify_sources::ytmusic_artists::{
    artist_name_from_channel_id, resolve_artist_channel_id, search_artists,
};
use downtify_sources::{SourceError, musicbrainz, spotify, urls};

use crate::access::{admin_hidden_rules, allowed_entry_keys};
use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::library;
use crate::monitor_engine::{MonitorEngine, check_running};
use crate::state::AppState;

/// The monitor routes, reads and writes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/monitor/artist-suggestions"),
            get(artist_suggestions_route),
        )
        .route(
            &api_path("/monitor/artist-suggestions/resolve"),
            get(resolve_artist_suggestion),
        )
        .route(
            &api_path("/monitor/playlists"),
            get(list_playlists)
                .post(add_monitor_playlist)
                .patch(update_playlists),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}"),
            patch(update_watch).delete(delete_watch),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/check"),
            post(manual_check),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/releases"),
            get(watch_releases).patch(switch_releases),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/releases/tracks"),
            get(release_tracks),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/releases/inventory"),
            post(check_inventory),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/releases/download-missing"),
            post(download_missing),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/tracks"),
            get(watch_tracks),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/cover"),
            get(watch_cover),
        )
        .route(
            &api_path("/monitor/playlists/{playlist_id}/failures"),
            delete(forget_failures),
        )
        .route(&api_path("/monitor/progress"), get(progress))
        .route(&api_path("/monitor/stats"), get(monitor_stats))
        .route(&api_path("/monitor/provenance"), get(monitor_provenance))
        .route(&api_path("/monitor/reconcile"), get(reconcile_status))
        .route(
            &api_path("/monitor/reconcile/forget"),
            post(reconcile_forget),
        )
        .route(&api_path("/monitor/reconcile/clear"), post(reconcile_clear))
        .route(&api_path("/monitor/wanted"), get(wanted))
        .route(
            &api_path("/monitor/wanted/check-all"),
            post(wanted_check_all),
        )
        .route(
            &api_path("/monitor/wanted/download-all"),
            post(wanted_download_all),
        )
        .route(&api_path("/monitor/wanted/stop"), post(wanted_stop))
        .route(&api_path("/monitor/wanted/job"), get(wanted_job))
}

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The persisted settings as a JSON object (`state.settings`).
fn settings_value(state: &AppState) -> Value {
    Value::Object(state.settings.all())
}

/// The body of a request as an object (`{}` for anything else).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return json!({}),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

/// Python truthiness for a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `int(payload[...])`, Python's `int()` on the JSON numbers a request sends.
fn int_of(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number.as_i64().unwrap_or_else(|| {
            number
                .as_f64()
                .map(|n| n.trunc() as i64)
                .unwrap_or_default()
        }),
        Value::Bool(flag) => i64::from(*flag),
        Value::String(text) => text.trim().parse().unwrap_or_default(),
        _ => 0,
    }
}

/// The id scope a request may read: every watch for an admin, only their own
/// otherwise (`None` = unrestricted).
fn scope_of(principal: &Principal) -> Option<i64> {
    if principal.is_admin() {
        None
    } else {
        Some(principal.user_id)
    }
}

/// The watch `playlist_id`, when *principal* may touch it: an admin's any, a
/// user's only their own (`_monitor_watch_for_request`).
async fn watch_for(
    state: &AppState,
    principal: &Principal,
    playlist_id: i64,
) -> Result<MonitoredPlaylist, ApiError> {
    let watch = state
        .monitor
        .get_playlist(playlist_id)
        .await
        .map_err(internal)?;
    match watch {
        Some(watch)
            if principal.is_admin()
                || (principal.user_id != 0 && watch.user_id == principal.user_id) =>
        {
            Ok(watch)
        }
        _ => Err(ApiError::NotFound("Monitored playlist not found".into())),
    }
}

/// `GET /api/monitor/playlists` — every watch the request may see, each with
/// its `read_failure` (`None` while it reads fine).
async fn list_playlists(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let watches = state
        .monitor
        .list_playlists(scope_of(&principal))
        .await
        .map_err(internal)?;
    let rows: Vec<Value> = watches
        .iter()
        .map(|watch| {
            let mut row = watch.to_dict();
            if let Some(map) = row.as_object_mut() {
                map.insert(
                    "read_failure".into(),
                    reads().status(watch.id).unwrap_or(Value::Null),
                );
            }
            row
        })
        .collect();
    Ok(Json(Value::Array(rows)))
}

/// `?name=` — the artist name a suggestion is resolved for.
#[derive(Debug, Deserialize)]
struct ResolveQuery {
    name: Option<String>,
}

/// Most candidates a suggestion resolver offers (`artist_candidates`).
const ARTIST_CANDIDATE_LIMIT: usize = 10;

/// The default and maximum page size of a suggestion list (`limit`).
const SUGGESTION_LIMIT_DEFAULT: usize = 20;
const SUGGESTION_LIMIT_MAX: usize = 100;

/// The paging a suggestion list request carries.
#[derive(Debug, Deserialize)]
struct SuggestionQuery {
    listening_offset: Option<usize>,
    library_offset: Option<usize>,
    limit: Option<usize>,
}

/// The suggestion `limit`: the default page size, clamped to 1..=100.
fn suggestion_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(SUGGESTION_LIMIT_DEFAULT)
        .clamp(1, SUGGESTION_LIMIT_MAX)
}

/// `GET /api/monitor/artist-suggestions` — artists to follow, from the library
/// the caller can see (`monitor_artist_suggestions`).
///
/// The *library* list is the artists the request may see, ranked by track then
/// album count, minus the ones already watched. The *listening* list needs the
/// discover store, which is not ported, so it is always empty here; the shape
/// (`{listening, library, half_life_days}`, each a page) is unchanged.
async fn artist_suggestions_route(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<SuggestionQuery>,
) -> ApiResult<Json<Value>> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    let ctx = LibraryContext::new(state.paths.download_dir.clone());
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let hidden = admin_hidden_rules(&state, &principal).await;
    let artists = library_artist_index(&ctx, None, allowed.as_ref(), hidden.as_ref()).await;
    let library: Vec<Value> = artists
        .iter()
        .map(|row| serde_json::to_value(row).map_err(internal))
        .collect::<ApiResult<Vec<Value>>>()?;
    // Listens and watches are always the caller's own, an admin's too.
    let watches = state
        .monitor
        .list_playlists(Some(principal.user_id))
        .await
        .map_err(internal)?;
    let limit = suggestion_limit(query.limit);
    Ok(Json(artist_suggestions(
        &library,
        &[],
        &watches,
        query.listening_offset.unwrap_or(0),
        query.library_offset.unwrap_or(0),
        limit,
        None,
    )))
}

/// `GET /api/monitor/artist-suggestions/resolve` — the YouTube Music artist to
/// follow for a suggested *name*, or the ones to choose from
/// (`resolve_monitor_artist_suggestion`).
///
/// Searched for only when the user clicks Follow; it never adds the watch — the
/// page then posts the chosen link to `POST /api/monitor/playlists`, as a pasted
/// one.
async fn resolve_artist_suggestion(
    Extension(principal): Extension<Principal>,
    Query(query): Query<ResolveQuery>,
) -> ApiResult<Json<Value>> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    let name = query.name.unwrap_or_default().trim().to_string();
    if name.is_empty() {
        return Err(ApiError::BadRequest("Artist name required".into()));
    }
    let results = search_artists(&HttpClient::new(), &name, ARTIST_CANDIDATE_LIMIT).await;
    Ok(Json(artist_candidates(
        &name,
        &results,
        ARTIST_CANDIDATE_LIMIT,
    )))
}

/// `GET /api/monitor/playlists/{id}/releases` — an artist watch's whole
/// catalogue from its last check (`artist_releases`).
async fn watch_releases(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    let watch = artist_watch_for(&state, &principal, playlist_id).await?;
    let songs = library_songs(&state).await;
    let view = artist_releases(
        &state.monitor,
        &state.catalogue,
        &watch,
        &settings_value(&state),
        Some(&songs as &dyn LibrarySongs),
        inventory_of(watch.id),
        check_running(watch.id),
    )
    .await
    .map_err(internal)?;
    Ok(Json(view))
}

/// "Check what I have" per artist watch: `{running, done, total, checked,
/// failed, started_at, finished_at}`, the last one kept (`inventories`).
static INVENTORIES: LazyLock<Mutex<HashMap<i64, Value>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Watch *playlist_id*'s last "check what I have" state, if any
/// (`inventories.get(id)`).
fn inventory_of(playlist_id: i64) -> Option<Value> {
    INVENTORIES.lock().ok()?.get(&playlist_id).cloned()
}

/// Change watch *playlist_id*'s inventory state in place, if it is still there.
fn update_inventory(playlist_id: i64, change: impl FnOnce(&mut Value)) {
    let Ok(mut jobs) = INVENTORIES.lock() else {
        return;
    };
    if let Some(job) = jobs.get_mut(&playlist_id) {
        change(job);
    }
}

/// `POST /api/monitor/playlists/{id}/releases/inventory` — "Check what I
/// have": read, in the background, the tracklist of every release of the
/// watch's catalogue that has none kept, so `GET …/releases` counts what the
/// library has of each (`check_artist_watch_inventory`). Downloads nothing.
/// A second call while it runs returns the running state.
async fn check_inventory(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    let watch = artist_watch_for(&state, &principal, playlist_id).await?;
    if let Some(job) = inventory_of(watch.id)
        && job["running"].as_bool().unwrap_or(false)
    {
        return Ok(Json(json!({ "inventory": job })));
    }
    let job = json!({
        "running": true,
        "done": 0,
        "total": 0,
        "checked": 0,
        "failed": 0,
        "started_at": downtify_db::time::now_iso(),
        "finished_at": "",
    });
    update_or_insert_inventory(watch.id, job.clone());

    let catalogue = state.catalogue.clone();
    let id = watch.id;
    let name = watch.name.clone();
    tokio::spawn(async move {
        let progress = move |done: usize, total: usize| {
            update_inventory(id, |job| {
                job["done"] = json!(done);
                job["total"] = json!(total);
            });
        };
        let result =
            take_inventory(&catalogue, source_tracks(), &watch, Some(&progress), None).await;
        match result {
            Ok(fields) => {
                let checked = fields["checked"].clone();
                let failed = fields["failed"].clone();
                update_inventory(id, |job| {
                    job["checked"] = checked;
                    job["failed"] = failed;
                });
            }
            Err(err) => {
                tracing::error!("checking what the library has of \"{name}\" failed: {err}");
                update_inventory(id, |job| {
                    job["error"] = json!(true);
                });
            }
        }
        update_inventory(id, |job| {
            job["running"] = json!(false);
            job["finished_at"] = json!(downtify_db::time::now_iso());
        });
    });
    Ok(Json(json!({ "inventory": job })))
}

/// Seed watch *playlist_id*'s inventory state.
fn update_or_insert_inventory(playlist_id: i64, job: Value) {
    if let Ok(mut jobs) = INVENTORIES.lock() {
        jobs.insert(playlist_id, job);
    }
}

/// `GET /api/monitor/progress` — how far each watch has got: songs in the
/// library, failing and still to try, plus the totals per kind.
async fn progress(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let watches: Vec<MonitoredPlaylist> = state
        .monitor
        .list_playlists(scope_of(&principal))
        .await
        .map_err(internal)?
        .into_iter()
        .filter(|watch| watch.kind != KIND_PODCAST)
        .collect();

    let failing = state
        .monitor
        .history()
        .failure_counts()
        .await
        .map_err(internal)?;
    let keys: HashMap<i64, String> = watches
        .iter()
        .map(|watch| (watch.id, watch.spotify_id.clone()))
        .collect();
    let repeats = repeats_by_watch(
        &state
            .monitor
            .history()
            .repeat_counts()
            .await
            .map_err(internal)?,
        &keys,
    );
    let holdings: Vec<Value> = state
        .monitor
        .list_all_downloaded_tracks()
        .await
        .map_err(internal)?
        .iter()
        .map(|holding| json!({ "playlist_id": holding.playlist_id }))
        .collect();
    let held = held_by_watch(&holdings);

    let settings = settings_value(&state);
    // One read of the library for every artist watch (`_monitor_progress`).
    let mut songs: Option<LibrarySnapshot> = None;
    let mut rows: Vec<Value> = Vec::with_capacity(watches.len());
    for watch in &watches {
        let failing = *failing.get(&watch.id).unwrap_or(&0);
        let part = if watch.kind == KIND_ARTIST {
            if songs.is_none() {
                // One read of the library for every artist watch.
                songs = Some(library_songs(&state).await);
            }
            let songs = songs.as_ref().expect("just filled");
            let view = artist_releases(
                &state.monitor,
                &state.catalogue,
                watch,
                &settings,
                Some(songs as &dyn LibrarySongs),
                None,
                check_running(watch.id),
            )
            .await
            .map_err(internal)?;
            let releases = view["releases"].as_array().cloned().unwrap_or_default();
            artist_progress(&releases, failing)
        } else {
            playlist_progress(
                watch.last_track_count,
                *held.get(&watch.id).unwrap_or(&0),
                failing,
            )
        };
        rows.push(progress_row(
            watch.id,
            &watch.kind,
            part,
            *repeats.get(&watch.id).unwrap_or(&0),
        ));
    }

    let mut totals = serde_json::Map::new();
    totals.insert(KIND_ARTIST.to_string(), totals_of(&rows, KIND_ARTIST));
    totals.insert(KIND_PLAYLIST.to_string(), totals_of(&rows, KIND_PLAYLIST));
    Ok(Json(json!({
        "watches": rows,
        "totals": Value::Object(totals),
    })))
}

/// The rings of the rows of *kind*, added up.
fn totals_of(rows: &[Value], kind: &str) -> Value {
    let of_kind: Vec<Value> = rows
        .iter()
        .filter(|row| row["kind"].as_str() == Some(kind))
        .cloned()
        .collect();
    add_up(&of_kind)
}

// ── Statistics and provenance ───────────────────────────────────────────

/// `?days=` — the period the stats cover (`DEFAULT_DAYS` when absent).
#[derive(Debug, Deserialize)]
struct StatsQuery {
    days: Option<i64>,
}

/// A `downloaded_tracks` row as `watch_stats` reads it.
fn holding_value(holding: &Holding) -> Value {
    json!({
        "playlist_id": holding.playlist_id,
        "track_spotify_id": holding.track_id,
        "filename": holding.filename,
        "downloaded_at": holding.downloaded_at,
    })
}

/// A `watch_events` row as `watch_stats` reads it.
fn event_value(event: &WatchEvent) -> Value {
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
}

/// `{library file: size}` for the files among *paths* still on disk
/// (`_watch_file_facts`).
///
/// A file the library still has contributes its size; one that is gone is left
/// out (Python records `-1` and drops it). Python reads the size off the cached
/// listing first, then `stat()`s; with no listing cache here it goes straight to
/// disk. The `{file: provider}` half is left to the call sites: this server does
/// not carry `state.file_providers` yet.
fn watch_file_sizes(root: &Path, paths: &[String]) -> HashMap<String, i64> {
    let mut sizes: HashMap<String, i64> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for path in paths {
        let name = downtify_monitor::watch_stats::norm_path(path);
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let size = resolve_library_file(root, &name)
            .and_then(|full| std::fs::metadata(full).ok())
            .map(|meta| meta.len() as i64)
            .unwrap_or(-1);
        if size >= 0 {
            sizes.insert(name, size);
        }
    }
    sizes
}

/// `GET /api/monitor/stats` — each watch's storage, download status and
/// activity over the last `days` (`watch_stats`).
///
/// An admin sees every watch; anyone else only their own. The provider a file
/// came from is read off the watch events (this server does not carry
/// `state.file_providers` yet).
async fn monitor_stats(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<StatsQuery>,
) -> ApiResult<Json<Value>> {
    let watches: Vec<MonitoredPlaylist> = state
        .monitor
        .list_playlists(scope_of(&principal))
        .await
        .map_err(internal)?
        .into_iter()
        .filter(|watch| watch.kind != KIND_PODCAST)
        .collect();

    let associations: Vec<Value> = state
        .monitor
        .list_all_downloaded_tracks()
        .await
        .map_err(internal)?
        .iter()
        .map(holding_value)
        .collect();
    let events: Vec<Value> = state
        .monitor
        .history()
        .events(EventFilter::All)
        .await
        .map_err(internal)?
        .iter()
        .map(event_value)
        .collect();
    let failures = state
        .monitor
        .history()
        .failure_counts()
        .await
        .map_err(internal)?;

    let root = state.paths.download_dir.clone();
    let names: Vec<String> = associations
        .iter()
        .filter_map(|row| {
            row.get("filename")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let sizes = tokio::task::spawn_blocking(move || watch_file_sizes(&root, &names))
        .await
        .unwrap_or_default();

    let view = watch_stats(
        &watches,
        &associations,
        &events,
        &sizes,
        chrono::Utc::now(),
        query.days.unwrap_or(downtify_monitor::DEFAULT_DAYS),
        None,
        Some(&failures),
    );
    Ok(Json(view))
}

/// Whether *principal* may see a watch of *owner_id* by name
/// (`_sees_watch`).
fn sees_watch(principal: &Principal, owner_id: i64) -> bool {
    principal.is_admin() || (principal.user_id != 0 && owner_id == principal.user_id)
}

/// `{user id: username}` for the admin-only owner labels (`access._usernames`).
async fn usernames_of(state: &AppState) -> HashMap<i64, String> {
    match state.stores.auth.list().await {
        Ok(users) => users
            .into_iter()
            .map(|user| (user.id, user.username))
            .collect(),
        Err(_) => HashMap::new(),
    }
}

/// What the provenance panel shows of a watch — enough to tell two watches of
/// the same link apart (`_watch_summary`).
fn watch_summary(watch: &Value, usernames: &HashMap<i64, String>) -> Value {
    let owner_id = watch.get("user_id").and_then(Value::as_i64).unwrap_or(0);
    json!({
        "id": watch.get("id").cloned().unwrap_or(Value::Null),
        "name": watch.get("name").cloned().unwrap_or(Value::Null),
        "url": watch.get("url").cloned().unwrap_or(Value::Null),
        "kind": watch.get("kind").cloned().unwrap_or(Value::Null),
        "source": watch.get("source").cloned().unwrap_or(Value::Null),
        "enabled": watch.get("enabled").cloned().unwrap_or(Value::Null),
        "created_at": watch.get("created_at").cloned().unwrap_or(Value::Null),
        "owner": usernames.get(&owner_id).cloned().unwrap_or_default(),
    })
}

/// The `origin` of a file, as *principal* may see it: another account's watch
/// keeps only when and whether it was a download, not whose (`_monitor_provenance`).
fn shape_origin(origin: &Value, principal: &Principal, usernames: &HashMap<i64, String>) -> Value {
    let Some(map) = origin.as_object() else {
        return Value::Null;
    };
    let owner_id = map.get("user_id").and_then(Value::as_i64).unwrap_or(0);
    if !sees_watch(principal, owner_id) {
        return json!({
            "hidden": true,
            "at": map.get("at").cloned().unwrap_or(Value::Null),
            "initial": map.get("initial").cloned().unwrap_or(Value::Null),
            "estimated": map.get("estimated").cloned().unwrap_or(Value::Null),
        });
    }
    let watch = map.get("watch").cloned().unwrap_or(Value::Null);
    let mut shaped = map.clone();
    shaped.remove("user_id");
    shaped.insert(
        "watch".into(),
        if watch.is_null() {
            Value::Null
        } else {
            watch_summary(&watch, usernames)
        },
    );
    Value::Object(shaped)
}

/// `?file=` — the library file to trace in `GET /api/monitor/provenance`.
#[derive(Debug, Deserialize)]
struct ProvenanceQuery {
    #[serde(default)]
    file: String,
}

/// `GET /api/monitor/provenance` — which watch first downloaded a library file,
/// and which hold it (`provenance`).
async fn monitor_provenance(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<ProvenanceQuery>,
) -> ApiResult<Json<Value>> {
    let name = downtify_monitor::watch_stats::norm_path(&query.file);
    if name.is_empty() {
        return Err(ApiError::BadRequest("A file is required".into()));
    }
    let history = state.monitor.history();
    let holdings = history.holdings(&name, &[]).await.map_err(internal)?;
    let events = history
        .events(EventFilter::Files {
            filename: Some(&name),
            track_ids: &[],
        })
        .await
        .map_err(internal)?;
    // `state.track_index` (a song's old paths) is not carried by this server
    // yet, so a file the watches only name by its old path is not followed.

    let associations: Vec<Value> = holdings.iter().map(holding_value).collect();
    let events: Vec<Value> = events.iter().map(event_value).collect();
    let watch_rows = state.monitor.list_playlists(None).await.map_err(internal)?;
    let watches_by_id: HashMap<i64, MonitoredPlaylist> = watch_rows
        .iter()
        .map(|watch| (watch.id, watch.clone()))
        .collect();
    let found = provenance(&associations, &events, &watches_by_id);

    let usernames = if principal.is_admin() {
        usernames_of(&state).await
    } else {
        HashMap::new()
    };
    let holder_rows = found["holders"].as_array().cloned().unwrap_or_default();
    let mut watches: Vec<Value> = Vec::new();
    for holder in &holder_rows {
        let watch = holder.get("watch").cloned().unwrap_or(Value::Null);
        let owner_id = watch.get("user_id").and_then(Value::as_i64).unwrap_or(0);
        if !sees_watch(&principal, owner_id) {
            continue;
        }
        let mut row = watch_summary(&watch, &usernames);
        if let Some(map) = row.as_object_mut() {
            map.insert(
                "added_at".into(),
                holder.get("added_at").cloned().unwrap_or(Value::Null),
            );
            map.insert(
                "outcome".into(),
                holder.get("outcome").cloned().unwrap_or(Value::Null),
            );
            map.insert(
                "initial".into(),
                holder.get("initial").cloned().unwrap_or(Value::Null),
            );
        }
        watches.push(row);
    }
    let others = holder_rows.len() - watches.len();
    let origin = shape_origin(&found["origin"], &principal, &usernames);

    Ok(Json(json!({
        "file": name,
        "origin": origin,
        "watches": watches,
        "others": others,
    })))
}

/// `GET /api/monitor/reconcile` — what the hourly sweep forgot lately, and a
/// sweep it held back.
async fn reconcile_status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(state.reconcile_log.status().to_value()))
}

/// `POST /api/monitor/reconcile/clear` — empty the list of forgotten songs (a
/// held sweep stays).
async fn reconcile_clear(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    state.reconcile_log.clear();
    Ok(Json(state.reconcile_log.status().to_value()))
}

/// The reconcile log with how many songs this sweep forgot
/// (`monitor_reconcile_forget`).
fn with_forgotten(status: Value, removed: usize) -> Value {
    let mut status = status;
    if let Some(map) = status.as_object_mut() {
        map.insert("forgotten".into(), Value::from(removed as i64));
    }
    status
}

/// `POST /api/monitor/reconcile/forget` — sweep now and forget every missing
/// song, however many: what an admin asks for once a held sweep's songs really
/// are gone (`monitor_reconcile_forget`).
///
/// Python refuses with `503` while no downloader is up; the sweep reads the
/// filesystem only, so it runs without one here. The scan never waits on the
/// queue with `allow_many` (an admin asked for it), so a fresh [`QueuePause`]
/// stands in for the downloader's switch.
async fn reconcile_forget(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let pause = QueuePause::new();
    let roots =
        ReconcileRoots::from_settings(&state.settings.all(), state.paths.download_dir.clone());
    let removed =
        reconcile_downloaded_tracks(&state.monitor, &pause, &state.reconcile_log, &roots, true)
            .await
            .map_err(internal)?;
    Ok(Json(with_forgotten(
        state.reconcile_log.status().to_value(),
        removed,
    )))
}

/// `GET /api/monitor/wanted` — the wanted list across the enabled artist
/// watches, plus the running or last check-all / download-all job (its starter
/// and admins only).
async fn wanted(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let watches = artist_watches(&state.monitor, principal.is_admin(), principal.user_id)
        .await
        .map_err(internal)?;
    let songs = library_songs(&state).await;
    let mut view = wanted_view(
        &state.monitor,
        &state.catalogue,
        &watches,
        &settings_value(&state),
        Some(&songs as &dyn LibrarySongs),
        &check_running,
    )
    .await
    .map_err(internal)?;
    let job = visible_job(&principal)
        .as_ref()
        .and_then(public_job)
        .unwrap_or(Value::Null);
    if let Some(map) = view.as_object_mut() {
        map.insert("job".into(), job);
    }
    Ok(Json(view))
}

/// The one wanted job (`wanted.py:_job`): `{}` until the first, then the live
/// record the worker updates and the routes read.
static WANTED_JOB: LazyLock<Mutex<Value>> = LazyLock::new(|| Mutex::new(Value::Null));

/// The live job, when there is one (`None` while the record is empty).
fn current_job() -> Option<Value> {
    let job = WANTED_JOB.lock().ok()?.clone();
    job.as_object().filter(|map| !map.is_empty())?;
    Some(job)
}

/// Change the live job in place; a no-op when there is none (`job.update`).
fn change_job(change: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    if let Ok(mut job) = WANTED_JOB.lock()
        && let Some(map) = job.as_object_mut()
    {
        change(map);
    }
}

/// Add *delta* to a counter of the live job.
fn bump_job(field: &str, delta: i64) {
    change_job(|job| {
        let now = job.get(field).and_then(Value::as_i64).unwrap_or(0);
        job.insert(field.to_string(), json!(now + delta));
    });
}

/// Whether the live job has been asked to stop (`job['cancel']`).
fn job_cancelled() -> bool {
    WANTED_JOB
        .lock()
        .ok()
        .and_then(|job| job.get("cancel").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// *job* as the page sees it, private fields dropped; `None` when there is none
/// (`public_job`).
fn public_job(job: &Value) -> Option<Value> {
    let map = job.as_object()?;
    if map.is_empty() {
        return None;
    }
    let mut out = map.clone();
    out.remove("cancel");
    out.remove("user_id");
    out.remove("watch_ids");
    Some(Value::Object(out))
}

/// The job when *principal* may see it: admins and its starter (`_visible_job`).
fn visible_job(principal: &Principal) -> Option<Value> {
    let job = current_job()?;
    if principal.is_admin() || job.get("user_id").and_then(Value::as_i64) == Some(principal.user_id)
    {
        Some(job)
    } else {
        None
    }
}

/// The enabled artist watches *principal* may see: all for an admin, their own
/// otherwise (`scoped_artist_watches`).
async fn scoped_artist_watches(
    state: &AppState,
    principal: &Principal,
) -> Result<Vec<MonitoredPlaylist>, ApiError> {
    artist_watches(&state.monitor, principal.is_admin(), principal.user_id)
        .await
        .map_err(internal)
}

/// Read *watch*'s unread tracklists, mirroring the progress into its own
/// "Check what I have" state; `false` means it was already running
/// (`_check_one`).
async fn check_one(state: &AppState, watch: &MonitoredPlaylist) -> Result<bool, String> {
    if inventory_of(watch.id)
        .and_then(|job| job["running"].as_bool())
        .unwrap_or(false)
    {
        return Ok(false);
    }
    update_or_insert_inventory(
        watch.id,
        json!({
            "running": true,
            "done": 0,
            "total": 0,
            "checked": 0,
            "failed": 0,
            "started_at": downtify_db::time::now_iso(),
            "finished_at": "",
        }),
    );
    let id = watch.id;
    let progress = move |done: usize, total: usize| {
        update_inventory(id, |job| {
            job["done"] = json!(done);
            job["total"] = json!(total);
        });
    };
    let stop = || job_cancelled();
    let result = take_inventory(
        &state.catalogue,
        source_tracks(),
        watch,
        Some(&progress),
        Some(&stop),
    )
    .await;
    let outcome = match result {
        Ok(fields) => {
            let checked = fields["checked"].clone();
            let failed = fields["failed"].clone();
            update_inventory(id, |job| {
                job["checked"] = checked;
                job["failed"] = failed;
            });
            Ok(true)
        }
        Err(error) => {
            tracing::error!(
                "checking what the library has of \"{}\" failed: {error}",
                watch.name
            );
            update_inventory(id, |job| job["error"] = json!(true));
            Err(error.to_string())
        }
    };
    update_inventory(id, |job| {
        job["running"] = json!(false);
        job["finished_at"] = json!(downtify_db::time::now_iso());
    });
    outcome
}

/// Go through the job's artists, one at a time (`_work`). The artist check is
/// its own capability (`RES-01`): a download-all's check answers that for an
/// artist watch and is recorded as a failure, while a check-all reads the
/// tracklists through [`take_inventory`], which is built for artist watches.
async fn work(state: AppState, kind: &'static str, watch_ids: Vec<i64>) {
    for watch_id in watch_ids {
        if job_cancelled() {
            break;
        }
        match state.monitor.get_playlist(watch_id).await {
            Ok(_) if job_cancelled() => break,
            Ok(Some(watch)) if !watch.enabled => {
                bump_job("skipped", 1);
                bump_job("done", 1);
                continue;
            }
            Ok(Some(watch)) => {
                let name = watch.name.clone();
                change_job(|job| {
                    job.insert("current".into(), json!(name));
                });
                let result = if kind == "check" {
                    match check_one(&state, &watch).await {
                        Ok(true) => Ok(()),
                        Ok(false) => {
                            bump_job("skipped", 1);
                            Ok(())
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    every_failure(MonitorEngine::new(&state).check_now(watch))
                        .await
                        .map(|_| ())
                };
                if let Err(error) = result {
                    tracing::warn!("Wanted: {kind} failed for \"{name}\": {error}");
                    bump_job("failed", 1);
                }
            }
            Ok(None) => {
                bump_job("skipped", 1);
                bump_job("done", 1);
                continue;
            }
            Err(error) => {
                let name = format!("#{watch_id}");
                tracing::warn!("Wanted: {kind} failed for \"{name}\": {error}");
                bump_job("failed", 1);
            }
        }
        bump_job("done", 1);
    }
    // The job stops being `running` whatever happened (`finally`), its
    // `stopped` recording whether it was asked to. A cancelled *task* is not
    // handled: this server's shutdown drops the task, and the process ends.
    change_job(|job| {
        let stopped = job.get("stopped").and_then(Value::as_bool).unwrap_or(false)
            || job.get("cancel").and_then(Value::as_bool).unwrap_or(false);
        job.insert("running".into(), json!(false));
        job.insert("stopping".into(), json!(false));
        job.insert("stopped".into(), json!(stopped));
        job.insert("current".into(), json!(""));
        job.insert("finished_at".into(), json!(downtify_db::time::now_iso()));
    });
}

/// Start a check-all or download-all over the artists the view picks out
/// (`_start`); `409 wanted_busy` while one runs.
async fn start_wanted_job(
    kind: &'static str,
    state: &AppState,
    principal: &Principal,
) -> Result<Value, ApiError> {
    if current_job()
        .and_then(|job| job["running"].as_bool())
        .unwrap_or(false)
    {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "wanted_busy",
        });
    }
    let watches = scoped_artist_watches(state, principal).await?;
    let songs = library_songs(state).await;
    let view = wanted_view(
        &state.monitor,
        &state.catalogue,
        &watches,
        &settings_value(state),
        Some(&songs as &dyn LibrarySongs),
        &check_running,
    )
    .await
    .map_err(internal)?;
    let artists = view["artists"].as_array().cloned().unwrap_or_default();
    let picked: Vec<i64> = artists
        .iter()
        .filter(|artist| {
            let unchecked = artist["unchecked"].as_i64().unwrap_or(0);
            if kind == "check" {
                unchecked > 0
            } else {
                artist["missing"]["tracks"].as_i64().unwrap_or(0) > 0 || unchecked > 0
            }
        })
        .filter_map(|artist| artist["watch"]["id"].as_i64())
        .collect();
    if current_job()
        .and_then(|job| job["running"].as_bool())
        .unwrap_or(false)
    {
        // Another start got in while the view was read.
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "wanted_busy",
        });
    }
    let job = json!({
        "id": crate::auth::random_token(8),
        "kind": kind,
        "running": true,
        "stopping": false,
        "done": 0,
        "total": picked.len(),
        "current": "",
        "failed": 0,
        "skipped": 0,
        "stopped": false,
        "started_at": downtify_db::time::now_iso(),
        "finished_at": "",
        "cancel": false,
        "user_id": principal.user_id,
        "watch_ids": picked,
    });
    {
        let mut live = WANTED_JOB
            .lock()
            .map_err(|_| internal("the wanted job lock is poisoned"))?;
        if live["running"].as_bool().unwrap_or(false) {
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: "wanted_busy",
            });
        }
        *live = job;
    }
    let work_state = state.clone();
    tokio::spawn(async move { work(work_state, kind, picked).await });
    current_job()
        .as_ref()
        .and_then(public_job)
        .ok_or_else(|| internal("the wanted job vanished"))
}

/// `POST /api/monitor/wanted/check-all` — read the tracklists of every artist
/// with unchecked releases.
async fn wanted_check_all(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    Ok(Json(start_wanted_job("check", &state, &principal).await?))
}

/// `POST /api/monitor/wanted/download-all` — download what every artist with
/// gaps (or unchecked releases) misses.
async fn wanted_download_all(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        start_wanted_job("download", &state, &principal).await?,
    ))
}

/// `POST /api/monitor/wanted/stop` — stop the job: a download-all after the
/// artist it is on, a check-all at the next release it reads (`stop`).
async fn wanted_stop(Extension(principal): Extension<Principal>) -> ApiResult<Json<Value>> {
    let job = visible_job(&principal);
    if job.is_none() && current_job().is_some() {
        return Err(ApiError::Coded {
            status: StatusCode::NOT_FOUND,
            code: "no_job",
        });
    }
    if let Some(job) = job.as_ref()
        && job["running"].as_bool().unwrap_or(false)
    {
        change_job(|live| {
            live.insert("cancel".into(), json!(true));
            live.insert("stopping".into(), json!(true));
        });
    }
    Ok(Json(
        job.as_ref().and_then(public_job).unwrap_or(Value::Null),
    ))
}

/// `GET /api/monitor/wanted/job` — just the job, for polling while it runs
/// (`{'job': None}` when there is none, or it is someone else's).
async fn wanted_job(Extension(principal): Extension<Principal>) -> ApiResult<Json<Value>> {
    let job = visible_job(&principal);
    Ok(Json(json!({
        "job": job.as_ref().and_then(public_job).unwrap_or(Value::Null),
    })))
}

/// The watch `playlist_id`, when it exists, *principal* may touch it and it is
/// an artist watch (`_artist_watch_for_request`).
async fn artist_watch_for(
    state: &AppState,
    principal: &Principal,
    playlist_id: i64,
) -> Result<MonitoredPlaylist, ApiError> {
    let watch = watch_for(state, principal, playlist_id).await?;
    if watch.kind != KIND_ARTIST {
        return Err(ApiError::BadRequest(
            "Only an artist watch has releases".into(),
        ));
    }
    Ok(watch)
}

// ── Editing the watches ─────────────────────────────────────────────────

/// Most watches one bulk edit may name (`MONITOR_BULK_LIMIT`).
const MONITOR_BULK_LIMIT: usize = 5000;

/// A watch id from a request body, `None` for anything that is not one.
fn watch_id_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|n| n.trunc() as i64)),
        Value::String(text) => text.trim().parse().ok(),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// `release_types` from a body, in its stored form; every type when it isn't
/// given, `400` for a list that names none (`_release_types_from`).
fn release_types_from(payload: &Value) -> Result<String, ApiError> {
    let Some(value) = payload.get("release_types") else {
        return Ok(downtify_monitor::watch::ALL_RELEASE_TYPES.to_string());
    };
    let types = normalize_release_types(value);
    if types.is_empty() {
        return Err(ApiError::BadRequest(
            "Choose at least one kind of release: album, single or ep".into(),
        ));
    }
    Ok(types)
}

/// A Spotify listener-account URL, never an artist link.
fn spotify_user_link(url: &str) -> bool {
    let lower = url.trim().to_lowercase();
    if lower.starts_with("spotify:user:") {
        return true;
    }
    let Some((_, path)) = lower.split_once("spotify.com/") else {
        return false;
    };
    let segments: Vec<&str> = path
        .split(['/', '?', '#'])
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.first() == Some(&"user") {
        return true;
    }
    let Some(locale) = segments.first().and_then(|part| part.strip_prefix("intl-")) else {
        return false;
    };
    let valid_locale = match locale.split_once('-') {
        Some((language, region)) => {
            language.len() == 2 && region.len() == 2 && !region.contains('-')
        }
        None => locale.len() == 2,
    };
    valid_locale && segments.get(1) == Some(&"user")
}

/// Resolve an exact-name YouTube Music artist, preserving the Python route's
/// 404 (no results) versus 409 (no exact match) distinction.
async fn youtube_artist_for_name(name: &str) -> Result<(String, String), ApiError> {
    const ARTIST_LINK_HINT: &str = "paste the artist's YouTube Music link instead, or their MusicBrainz link (musicbrainz.org/artist/…) for an artist YouTube Music doesn't have";
    let results = search_artists(&HttpClient::new(), name, 10).await;
    if results.is_empty() {
        return Err(ApiError::NotFound(format!(
            "No YouTube Music artist found for {name:?}: {ARTIST_LINK_HINT}"
        )));
    }
    let wanted = file_name_key(name);
    let best = results.iter().find(|row| {
        row.get("artist_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
            && row
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|found| file_name_key(found) == wanted)
    });
    let Some(best) = best else {
        return Err(ApiError::Conflict {
            detail: format!(
                "No YouTube Music artist is named exactly {name:?}: {ARTIST_LINK_HINT}"
            ),
            code: None,
        });
    };
    let channel_id = best["artist_id"].as_str().unwrap_or_default().to_string();
    let resolved_name = best["name"]
        .as_str()
        .filter(|found| !found.is_empty())
        .unwrap_or(name)
        .to_string();
    Ok((channel_id, resolved_name))
}

/// Resolve a MusicBrainz artist as a direct watch target.
async fn musicbrainz_artist_target(artist_id: &str) -> Result<(String, String, String), ApiError> {
    let name = musicbrainz::artist_name(&musicbrainz::HttpWeb::new(), artist_id)
        .await
        .map_err(|error| match error {
            SourceError::NotFound { .. } => {
                ApiError::NotFound("MusicBrainz has no such artist".into())
            }
            other => ApiError::BadGateway(other.to_string()),
        })?;
    Ok((
        KIND_ARTIST.to_string(),
        musicbrainz_artist_key(artist_id),
        name,
    ))
}

/// Resolve *url* into `(kind, watch_key, display_name)` (`_resolve_watch_target`).
async fn resolve_watch_target(url: &str) -> Result<(String, String, String), ApiError> {
    if let Some((source, playlist_id)) = parse_playlist_url(url) {
        let name = match fetch_playlist(source, &playlist_id).await {
            Ok((name, _)) => name,
            Err(SourceError::PlaylistNotPublic { .. }) if source == "spotify" => {
                let client = spotify::SpotifyClient::new();
                match client.playlist_name_from_id(&playlist_id).await {
                    Ok(name) => name,
                    Err(SourceError::PlaylistNotPublic { .. }) => {
                        "Private Spotify playlist".to_string()
                    }
                    Err(error) => return Err(ApiError::BadGateway(error.to_string())),
                }
            }
            Err(error) => return Err(ApiError::BadGateway(error.to_string())),
        };
        return Ok((
            KIND_PLAYLIST.to_string(),
            playlist_watch_key(source, &playlist_id),
            name,
        ));
    }

    if spotify_user_link(url) {
        return Err(ApiError::BadRequest(
            "That is a Spotify user link (a listener's account), not an artist link. Use the artist page, open.spotify.com/artist/…, or search the artist by name.".into(),
        ));
    }

    if let Some((kind, artist_id)) = spotify::parse_spotify_url(url)
        && kind == "artist"
    {
        let spotify_name = spotify::SpotifyClient::new()
            .artist_name_from_id(&artist_id)
            .await
            .map_err(|error| ApiError::BadGateway(error.to_string()))?;
        match youtube_artist_for_name(&spotify_name).await {
            Ok((channel_id, name)) => {
                return Ok((KIND_ARTIST.to_string(), channel_id, name));
            }
            Err(error @ (ApiError::NotFound(_) | ApiError::Conflict { .. })) => {
                let fallback =
                    musicbrainz::artist_id_for_spotify(&musicbrainz::HttpWeb::new(), &artist_id)
                        .await
                        .unwrap_or_default();
                if !fallback.is_empty() {
                    return Ok((
                        KIND_ARTIST.to_string(),
                        musicbrainz_artist_key(&fallback),
                        spotify_name,
                    ));
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        }
    }

    if let Some(artist_id) = musicbrainz::parse_artist_url(url) {
        return musicbrainz_artist_target(&artist_id).await;
    }

    if let Some(urls::YouTubeRef::Artist(channel_or_handle)) = urls::parse_youtube_url(url) {
        let http = HttpClient::new();
        let channel_id = resolve_artist_channel_id(&http, &channel_or_handle)
            .await
            .map_err(|error| match error {
                SourceError::Message(message) => ApiError::NotFound(message),
                other => ApiError::BadGateway(other.to_string()),
            })?;
        let name = artist_name_from_channel_id(&http, &channel_id)
            .await
            .map_err(|error| ApiError::BadGateway(error.to_string()))?;
        let name = if name.is_empty() {
            channel_id.clone()
        } else {
            name
        };
        return Ok((KIND_ARTIST.to_string(), channel_id, name));
    }

    Err(ApiError::BadRequest(
        "A Spotify, Deezer, YouTube Music or ListenBrainz playlist URL, or a Spotify, YouTube Music or MusicBrainz artist URL, is required".into(),
    ))
}

/// `POST /api/monitor/playlists` — add a watch and begin its first check.
async fn add_monitor_playlist(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let payload = read_json(request).await;
    let url = payload
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let interval_minutes = payload.get("interval_minutes").map(int_of).unwrap_or(60);
    let mut release_types = release_types_from(&payload)?;
    let (kind, watch_key, name) = resolve_watch_target(&url).await?;
    let new_only = kind == KIND_ARTIST && payload.get("new_only").is_some_and(truthy);
    if kind != KIND_ARTIST {
        release_types = downtify_monitor::watch::ALL_RELEASE_TYPES.to_string();
    }
    if state
        .monitor
        .get_by_spotify_id(&watch_key, Some(principal.user_id))
        .await
        .map_err(internal)?
        .is_some()
    {
        return Err(ApiError::Conflict {
            detail: if kind == KIND_ARTIST {
                "This artist is already being watched".into()
            } else {
                "This playlist is already being monitored".into()
            },
            code: None,
        });
    }
    let watch = state
        .monitor
        .add_playlist(
            &watch_key,
            &name,
            &url,
            interval_minutes,
            &kind,
            &release_types,
            new_only,
            principal.user_id,
        )
        .await
        .map_err(internal)?;
    let engine = MonitorEngine::new(&state);
    let initial = watch.clone();
    tokio::spawn(async move {
        if let Err(error) = engine.check_now(initial).await {
            tracing::error!("Initial check failed for watch {}: {error}", watch.id);
        }
    });
    Ok(Json(watch.to_dict()))
}

/// `POST /api/monitor/playlists/{id}/check` — check the watch immediately,
/// trying failed songs regardless of their scheduled retry time.
async fn manual_check(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    let watch = watch_for(&state, &principal, playlist_id).await?;
    let engine = MonitorEngine::new(&state);
    let name = watch.name.clone();
    tokio::spawn(async move {
        if let Err(error) = every_failure(engine.check_now(watch)).await {
            tracing::error!("Manual check failed for watch {playlist_id} ({name}): {error}");
        }
    });
    Ok(Json(
        json!({ "status": "check_started", "id": playlist_id }),
    ))
}

/// `POST /api/monitor/playlists/{id}/releases/download-missing` — return the
/// current release gaps and start an immediate check for the watch.
async fn download_missing(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    let watch = artist_watch_for(&state, &principal, playlist_id).await?;
    if check_running(watch.id) {
        return Err(ApiError::Conflict {
            detail: "This artist is being checked right now".into(),
            code: None,
        });
    }
    let songs = library_songs(&state).await;
    let view = artist_releases(
        &state.monitor,
        &state.catalogue,
        &watch,
        &settings_value(&state),
        Some(&songs as &dyn LibrarySongs),
        inventory_of(watch.id),
        check_running(watch.id),
    )
    .await
    .map_err(internal)?;
    let missing = view.get("missing").cloned().unwrap_or(Value::Null);
    let engine = MonitorEngine::new(&state);
    let name = watch.name.clone();
    tokio::spawn(async move {
        if let Err(error) = every_failure(engine.check_now(watch)).await {
            tracing::error!("Downloading what \"{name}\" misses failed: {error}");
        }
    });
    Ok(Json(json!({ "started": true, "missing": missing })))
}

/// `PATCH /api/monitor/playlists` — give several watches the same
/// `interval_minutes` and/or `enabled` at once; ids that don't exist or belong
/// to another account are left out and listed under `missing`.
async fn update_playlists(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let payload = read_json(request).await;
    let raw_ids = match payload.get("ids") {
        Some(Value::Array(ids)) if !ids.is_empty() => ids.clone(),
        _ => {
            return Err(ApiError::BadRequest(
                "ids is a non-empty list of watch ids".into(),
            ));
        }
    };
    if raw_ids.len() > MONITOR_BULK_LIMIT {
        return Err(ApiError::BadRequest(format!(
            "At most {MONITOR_BULK_LIMIT} watches at once"
        )));
    }
    let mut ids: Vec<i64> = Vec::new();
    for value in &raw_ids {
        let Some(id) = watch_id_of(value) else {
            return Err(ApiError::BadRequest(
                "ids is a non-empty list of watch ids".into(),
            ));
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }

    let mut update = WatchUpdate::default();
    let mut changes = false;
    if payload.get("interval_minutes").is_some() {
        let interval = int_of(&payload["interval_minutes"]);
        if interval < 1 {
            return Err(ApiError::BadRequest(
                "interval_minutes is a positive number of minutes".into(),
            ));
        }
        update.interval_minutes = Some(interval);
        changes = true;
    }
    if payload.get("enabled").is_some() {
        update.enabled = Some(truthy(&payload["enabled"]));
        changes = true;
    }
    if !changes {
        return Err(ApiError::BadRequest(
            "Nothing to change: send interval_minutes or enabled".into(),
        ));
    }

    let mut updated: Vec<Value> = Vec::new();
    let mut missing: Vec<Value> = Vec::new();
    for id in ids {
        if watch_for(&state, &principal, id).await.is_err() {
            missing.push(json!(id));
            continue;
        }
        match state
            .monitor
            .update_playlist(id, &update)
            .await
            .map_err(internal)?
        {
            Some(watch) => updated.push(watch.to_dict()),
            None => missing.push(json!(id)),
        }
    }
    Ok(Json(json!({ "updated": updated, "missing": missing })))
}

/// `PATCH /api/monitor/playlists/{id}` — update a watch's target, schedule,
/// enabled state or artist filters (`update_monitor_playlist`).
async fn update_watch(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let payload = read_json(request).await;
    let current = watch_for(&state, &principal, playlist_id).await?;

    let mut update = WatchUpdate::default();
    let mut retargeted = false;
    let url = payload
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !url.is_empty() && url != current.url {
        let (kind, watch_key, name) = resolve_watch_target(url).await?;
        if kind != current.kind {
            return Err(ApiError::BadRequest(if current.kind == KIND_ARTIST {
                "This watch follows an artist; paste an artist URL".into()
            } else {
                "This watch follows a playlist; paste a playlist URL".into()
            }));
        }
        if watch_key == current.spotify_id {
            update.url = Some(url.to_string());
        } else {
            let duplicate_scope = if principal.is_admin() {
                None
            } else {
                Some(principal.user_id)
            };
            if let Some(other) = state
                .monitor
                .get_by_spotify_id(&watch_key, duplicate_scope)
                .await
                .map_err(internal)?
            {
                return Err(ApiError::Conflict {
                    detail: format!("\"{}\" is already being watched", other.name),
                    code: None,
                });
            }
            state
                .monitor
                .retarget_playlist(playlist_id, &watch_key, &name, url)
                .await
                .map_err(internal)?
                .ok_or_else(|| ApiError::NotFound("Monitored playlist not found".into()))?;
            retargeted = true;
        }
    }
    if payload.get("interval_minutes").is_some() {
        update.interval_minutes = Some(int_of(&payload["interval_minutes"]));
    }
    if payload.get("enabled").is_some() {
        update.enabled = Some(truthy(&payload["enabled"]));
    }

    let mut filters_changed = false;
    if let Some(value) = payload.get("musicbrainz_kinds") {
        if current.kind != KIND_ARTIST {
            return Err(ApiError::BadRequest(
                "Release kinds only apply to artist watches".into(),
            ));
        }
        let kinds = musicbrainz_kinds_from(value).map_err(ApiError::BadRequest)?;
        filters_changed = kinds != current.musicbrainz_kinds;
        update.musicbrainz_kinds = Some(kinds);
    }

    let mut new_only: Option<bool> = None;
    if payload.get("release_types").is_some() || payload.get("new_only").is_some() {
        if current.kind != KIND_ARTIST {
            return Err(ApiError::BadRequest(
                "Release filters only apply to artist watches".into(),
            ));
        }
        if payload.get("release_types").is_some() {
            let types = release_types_from(&payload)?;
            filters_changed = filters_changed || types != current.release_types;
            update.release_types = Some(types);
        }
        if let Some(value) = payload.get("new_only") {
            let flag = truthy(value);
            filters_changed = filters_changed || flag != current.new_only;
            new_only = Some(flag);
        }
    }

    // `set_new_only` also drops the skipped albums and touches the baseline.
    if let Some(flag) = new_only {
        state
            .monitor
            .set_new_only(playlist_id, flag)
            .await
            .map_err(internal)?;
    }
    let updated = state
        .monitor
        .update_playlist(playlist_id, &update)
        .await
        .map_err(internal)?;
    match updated {
        Some(watch) => {
            if (retargeted || filters_changed) && watch.enabled {
                let engine = MonitorEngine::new(&state);
                let initial = watch.clone();
                tokio::spawn(async move {
                    if let Err(error) = engine.check_now(initial).await {
                        tracing::error!("Initial check failed for watch {playlist_id}: {error}");
                    }
                });
            }
            Ok(Json(watch.to_dict()))
        }
        None => Err(ApiError::NotFound("Monitored playlist not found".into())),
    }
}

/// `DELETE /api/monitor/playlists/{id}` — stop watching one.
async fn delete_watch(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    watch_for(&state, &principal, playlist_id).await?;
    let deleted = state
        .monitor
        .delete_playlist(playlist_id)
        .await
        .map_err(internal)?;
    if !deleted {
        return Err(ApiError::NotFound("Monitored playlist not found".into()));
    }
    Ok(Json(json!({ "deleted": true, "id": playlist_id })))
}

/// `DELETE /api/monitor/playlists/{id}/failures` — forget a watch's failing
/// songs so its next checks show only what still fails.
async fn forget_failures(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    let watch = watch_for(&state, &principal, playlist_id).await?;
    let removed = state
        .monitor
        .history()
        .forget_failures(watch.id)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "removed": removed })))
}

/// `PATCH /api/monitor/playlists/{id}/releases` — switch releases of an artist
/// watch on (`on`), off (`off`) or back to following it (`''`), then answer the
/// releases as `GET` does.
async fn switch_releases(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let watch = artist_watch_for(&state, &principal, playlist_id).await?;
    let payload = read_json(request).await;
    let album_ids: Vec<String> = match payload.get("album_ids") {
        Some(Value::Array(ids)) if !ids.is_empty() => ids
            .iter()
            .map(|item| match item {
                Value::String(text) if !text.is_empty() => Some(text.clone()),
                _ => None,
            })
            .collect::<Option<Vec<String>>>()
            .ok_or_else(|| {
                ApiError::BadRequest("Send album_ids and a choice: 'on', 'off' or ''".into())
            })?,
        _ => {
            return Err(ApiError::BadRequest(
                "Send album_ids and a choice: 'on', 'off' or ''".into(),
            ));
        }
    };
    let choice = payload
        .get("choice")
        .and_then(Value::as_str)
        .filter(|choice| CHOICES.contains(choice))
        .ok_or_else(|| {
            ApiError::BadRequest("Send album_ids and a choice: 'on', 'off' or ''".into())
        })?;

    let changed = state
        .catalogue
        .set_choice(watch.id, &album_ids, choice)
        .await
        .map_err(internal)?;
    if changed == 0 {
        return Err(ApiError::NotFound("The watch lists no such release".into()));
    }
    if choice == "on" {
        state
            .catalogue
            .forget_skipped(watch.id, &album_ids)
            .await
            .map_err(internal)?;
        if watch.enabled {
            let engine = MonitorEngine::new(&state);
            let initial = watch.clone();
            tokio::spawn(async move {
                if let Err(error) = engine.check_now(initial).await {
                    tracing::error!("Initial check failed for watch {playlist_id}: {error}");
                }
            });
        }
    }

    let songs = library_songs(&state).await;
    let view = artist_releases(
        &state.monitor,
        &state.catalogue,
        &watch,
        &settings_value(&state),
        Some(&songs as &dyn LibrarySongs),
        None,
        check_running(watch.id),
    )
    .await
    .map_err(internal)?;
    Ok(Json(view))
}

// ── A release's tracklist and a watch's own songs ───────────────────────

/// `GET /api/monitor/playlists/{id}/releases/tracks` — one release's tracklist
/// with the library file holding each track (`artist_watch_release_tracks`).
///
/// The release is the first of the repeated `?album_id=` the watch actually
/// keeps a tracklist for; with none, `tracks` is empty and the requested id is
/// echoed back. `file` is `null` for a track the library doesn't hold.
async fn release_tracks(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> ApiResult<Json<Value>> {
    let watch = artist_watch_for(&state, &principal, playlist_id).await?;
    let album_ids: Vec<String> = pairs
        .into_iter()
        .filter(|(key, _)| key == "album_id")
        .map(|(_, value)| value)
        .collect();
    let first = match album_ids.first() {
        Some(first) => first.clone(),
        None => return Err(ApiError::BadRequest("album_id is required".into())),
    };

    let kept = state.catalogue.tracks(watch.id).await.map_err(internal)?;
    let chosen = match album_ids.iter().find(|id| kept.contains_key(*id)) {
        Some(chosen) => chosen.clone(),
        None => return Ok(Json(json!({ "album_id": first, "tracks": [] }))),
    };
    // `{position: filename}` the watch recorded for the release.
    let recorded: HashMap<i64, String> = state
        .monitor
        .releases()
        .tracks(watch.id, &chosen)
        .await
        .map_err(internal)?
        .into_iter()
        .map(|((position, _track), filename)| (position, filename))
        .collect();
    let songs = library_songs(&state).await;
    let tracks = downtify_monitor::artist_catalogue::track_list(
        &kept[&chosen],
        Some(&songs as &dyn LibrarySongs),
        &recorded,
    );
    Ok(Json(json!({ "album_id": chosen, "tracks": tracks })))
}

/// `GET /api/monitor/playlists/{id}/tracks` — the watch's songs, newest first,
/// as `/tracks` rows, each with how and when it got there, plus the ones
/// failing (`_monitor_watch_tracks`).
///
/// Visibility (`access.visible_entries`) is not carried by this server yet, so
/// every song on disk is listed; the provider is read off the watch events
/// (`state.file_providers` is not carried yet).
async fn watch_tracks(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    let watch = watch_for(&state, &principal, playlist_id).await?;

    // The events of this watch keyed the way `first_events` expects.
    let events: Vec<Value> = state
        .monitor
        .history()
        .events(EventFilter::Watch(watch.id))
        .await
        .map_err(internal)?
        .iter()
        .filter(|event| event.watch_key == watch.spotify_id)
        .map(event_value)
        .collect();
    let firsts = first_events(&events);

    // `{file: earliest {track_id, added_at, outcome, initial, provider}}`.
    let filenames = state
        .monitor
        .get_track_filenames(watch.id)
        .await
        .map_err(internal)?;
    let mut added: HashMap<String, Value> = HashMap::new();
    let mut added_at: HashMap<String, String> = HashMap::new();
    for (track_id, filename) in &filenames {
        let name = downtify_monitor::watch_stats::norm_path(filename.as_deref().unwrap_or(""));
        if name.is_empty() {
            continue;
        }
        let first = firsts.get(&(watch.id, watch.spotify_id.clone(), track_id.clone()));
        let at = first
            .and_then(|event| event.get("happened_at"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // Replace only when this is the first sighting or an earlier one.
        if added_at.get(&name).is_some_and(|known| at >= *known) {
            continue;
        }
        let info = json!({
            "track_id": track_id,
            "added_at": at,
            "outcome": first
                .and_then(|event| event.get("outcome"))
                .and_then(Value::as_str)
                .unwrap_or(OUTCOME_UNKNOWN),
            "initial": first
                .and_then(|event| event.get("initial"))
                .map(truthy)
                .unwrap_or(false),
            "provider": first
                .and_then(|event| event.get("provider"))
                .and_then(Value::as_str)
                .unwrap_or(""),
        });
        added_at.insert(name.clone(), at);
        added.insert(name, info);
    }
    let mut order: Vec<String> = added_at.keys().cloned().collect();
    order.sort_by(|a, b| added_at[b].cmp(&added_at[a]));

    let ctx = LibraryContext::new(state.paths.download_dir.clone());
    let on_disk = list_entries_for_stored_paths(&ctx, &order).await;

    let associations: Vec<Value> = state
        .monitor
        .list_all_downloaded_tracks()
        .await
        .map_err(internal)?
        .iter()
        .map(holding_value)
        .collect();
    let holders = holders_by_file(&associations, None);
    let fetched_by = providers_from_events(&events);

    let mut tracks: Vec<Value> = Vec::with_capacity(on_disk.len());
    for entry in &on_disk {
        let name = downtify_monitor::watch_stats::norm_path(&entry.file);
        let info = added.get(&name);
        tracks.push(watch_track_row(
            entry,
            info,
            fetched_by.get(&name).map(String::as_str),
            holders
                .get(&name)
                .map(|set| set.len().saturating_sub(1))
                .unwrap_or(0),
        ));
    }

    let mut watch_view = watch.to_dict();
    if let Some(map) = watch_view.as_object_mut() {
        map.insert(
            "read_failure".into(),
            reads().status(watch.id).unwrap_or(Value::Null),
        );
    }
    let failures = failure_rows(&state, watch.id).await?;
    Ok(Json(json!({
        "watch": watch_view,
        "tracks": tracks,
        "missing": order.len() as i64 - on_disk.len() as i64,
        "failures": failures,
    })))
}

/// A `/tracks` row for one of a watch's songs with its `watch` block: how and
/// when it arrived, the provider (the events' or the file's) and how many other
/// watches hold it (`_monitor_watch_tracks`).
fn watch_track_row(
    entry: &Entry,
    info: Option<&Value>,
    fetched_by: Option<&str>,
    shared_with: usize,
) -> Value {
    let provider = fetched_by
        .filter(|provider| !provider.is_empty())
        .map(str::to_string)
        .or_else(|| {
            info.and_then(|info| info.get("provider"))
                .and_then(Value::as_str)
                .filter(|provider| !provider.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default();
    let mut watch = info.cloned().unwrap_or_else(|| json!({}));
    if let Some(map) = watch.as_object_mut() {
        map.insert("provider".into(), Value::from(provider));
        map.insert("shared_with".into(), Value::from(shared_with as i64));
    }
    let mut row = serde_json::to_value(entry).unwrap_or(Value::Null);
    if let Some(map) = row.as_object_mut() {
        map.insert("watch".into(), watch);
    }
    row
}

/// A watch's failing songs, newest first, each with `next_try` — when its watch
/// tries it again (ISO), `null` on the next check (`_failures_with_next_try`).
async fn failure_rows(state: &AppState, playlist_id: i64) -> Result<Vec<Value>, ApiError> {
    let failures: Vec<WatchFailure> = state
        .monitor
        .history()
        .failures(playlist_id)
        .await
        .map_err(internal)?;
    let backoff = Backoff::new();
    let waiting = backoff.waiting(
        &failures
            .iter()
            .map(WatchFailure::as_failure)
            .collect::<Vec<_>>(),
        chrono::Utc::now(),
    );
    Ok(failures
        .iter()
        .map(|row| {
            json!({
                "track_id": row.track_id,
                "name": row.name,
                "artists": row.artists,
                "error": row.error,
                "attempts": row.attempts,
                "first_failed_at": row.first_failed_at,
                "last_failed_at": row.last_failed_at,
                "next_try": waiting.get(&row.track_id).map(|when| when.to_rfc3339()),
            })
        })
        .collect())
}

// ── A watched playlist's cover ──────────────────────────────────────────

/// `GET /api/monitor/playlists/{playlist_id}/cover` — the watch's picture.
///
/// The cover saved beside its M3U when it is there, else a `302` to the one its
/// service shows (looked up once and remembered); `404` `No cover` for an artist
/// or when there is neither, so the page keeps the initials (`API-13-04`).
async fn watch_cover(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> Response {
    let watch = match watch_for(&state, &principal, playlist_id).await {
        Ok(watch) => watch,
        Err(ApiError::NotFound(_)) => return no_cover(),
        Err(other) => return other.into_response(),
    };
    if watch.kind != KIND_PLAYLIST {
        return no_cover();
    }
    // Where the downloader would have saved the cover (it mirrors the M3U's
    // placement into artist/album folders or a per-playlist one).
    let organize = state.settings.flag("organize_by_artist", true)
        || state.settings.flag("organize_by_album", true);
    if let Some(saved) = saved_watch_cover(&state.paths.download_dir, organize, &watch)
        && let Ok(bytes) = tokio::fs::read(&saved).await
    {
        return cover_image(bytes);
    }
    let url = watch_cover_url(&watch).await;
    if url.is_empty() {
        return no_cover();
    }
    cover_redirect(&url)
}

/// A watched playlist's cover is private to the caller and cacheable for an
/// hour (`monitor.py:464`).
const MONITOR_COVER_CACHE: &str = "private, max-age=3600";

/// The `404` a watch with no cover answers.
fn no_cover() -> Response {
    ApiError::NotFound("No cover".into()).into_response()
}

/// The saved cover as a JPEG, however the file was named (`image/jpeg`).
fn cover_image(bytes: Vec<u8>) -> Response {
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(MONITOR_COVER_CACHE),
    );
    response
}

/// A `302` to the cover the service shows.
fn cover_redirect(url: &str) -> Response {
    let Ok(location) = HeaderValue::from_str(url) else {
        return no_cover();
    };
    let mut response = StatusCode::FOUND.into_response();
    let headers = response.headers_mut();
    headers.insert(header::LOCATION, location);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(MONITOR_COVER_CACHE),
    );
    response
}

// ── The library listing the release states are counted against ───────────

/// The library as [`LibrarySongs`] sees it, read once for a whole request.
struct LibrarySnapshot {
    /// `(title folded, credited artists folded, stored file)` per library row.
    rows: Vec<(String, Vec<String>, String)>,
    /// Every stored file, for `holds`.
    files: HashSet<String>,
}

impl LibrarySongs for LibrarySnapshot {
    /// The file holding *track*: the first row whose title matches and whose
    /// credited artists include one of the track's (a track with no credited
    /// artists falls back to its title alone).
    fn find(&self, track: &downtify_monitor::CatalogueTrack) -> Option<String> {
        let title = fold(&track.name);
        let artists: Vec<String> = track.artists.iter().map(|a| fold(a)).collect();
        self.rows
            .iter()
            .find(|(row_title, row_artists, _)| {
                *row_title == title
                    && (artists.is_empty() || row_artists.iter().any(|row| artists.contains(row)))
            })
            .map(|(_, _, file)| file.clone())
    }

    fn holds(&self, filename: &str) -> bool {
        self.files.contains(filename)
    }
}

/// The current library, read off the download folder (tags via `lofty`).
async fn library_songs(state: &AppState) -> LibrarySnapshot {
    let root = state.paths.download_dir.clone();
    tokio::task::spawn_blocking(move || snapshot(&root))
        .await
        .unwrap_or_else(|_| LibrarySnapshot {
            rows: Vec::new(),
            files: HashSet::new(),
        })
}

/// Walk the library once, reading each row's title and credited artists.
fn snapshot(root: &std::path::Path) -> LibrarySnapshot {
    let mut rows = Vec::new();
    let mut files = HashSet::new();
    for relative in library::list_paths(root) {
        let row = library::read_track(root, &relative);
        let artists = if row.artists.is_empty() {
            row.artist.clone().into_iter().collect()
        } else {
            row.artists.clone()
        };
        rows.push((
            fold(row.title.as_deref().unwrap_or("")),
            artists.iter().map(|a| fold(a)).collect(),
            relative.clone(),
        ));
        files.insert(relative);
    }
    LibrarySnapshot { rows, files }
}

/// Casefolded, trimmed text, for matching a track to a library row.
fn fold(text: &str) -> String {
    text.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_monitor::CatalogueTrack;

    fn track(name: &str, artists: &[&str]) -> CatalogueTrack {
        CatalogueTrack {
            position: 1,
            name: name.to_string(),
            artists: artists.iter().map(|a| a.to_string()).collect(),
            duration: 0.0,
        }
    }

    #[test]
    fn a_suggestion_limit_defaults_and_clamps() {
        assert_eq!(suggestion_limit(None), SUGGESTION_LIMIT_DEFAULT);
        assert_eq!(suggestion_limit(Some(5)), 5);
        assert_eq!(suggestion_limit(Some(0)), 1);
        assert_eq!(suggestion_limit(Some(500)), SUGGESTION_LIMIT_MAX);
    }

    #[test]
    fn a_snapshot_matches_a_track_by_title_and_artist() {
        let snapshot = LibrarySnapshot {
            rows: vec![
                (
                    "one".into(),
                    vec!["boards".into(), "guest".into()],
                    "a.mp3".into(),
                ),
                ("two".into(), vec!["other".into()], "b.mp3".into()),
            ],
            files: ["a.mp3".to_string(), "b.mp3".to_string()]
                .into_iter()
                .collect(),
        };
        assert_eq!(
            snapshot.find(&track("One", &["Boards"])),
            Some("a.mp3".into())
        );
        assert_eq!(
            snapshot.find(&track("One", &["Guest"])),
            Some("a.mp3".into())
        );
        assert_eq!(snapshot.find(&track("One", &["Nobody"])), None);
        assert_eq!(
            snapshot.find(&track("Two", &["Other"])),
            Some("b.mp3".into())
        );
    }

    #[test]
    fn a_track_with_no_artist_matches_by_title_alone() {
        let snapshot = LibrarySnapshot {
            rows: vec![("one".into(), Vec::new(), "a.mp3".into())],
            files: HashSet::new(),
        };
        assert_eq!(snapshot.find(&track("One", &[])), Some("a.mp3".into()));
    }

    #[test]
    fn holds_only_what_the_library_lists() {
        let snapshot = LibrarySnapshot {
            rows: Vec::new(),
            files: ["a.mp3".to_string()].into_iter().collect(),
        };
        assert!(snapshot.holds("a.mp3"));
        assert!(!snapshot.holds("gone.mp3"));
    }

    #[test]
    fn matching_folds_case_and_whitespace() {
        assert_eq!(fold("  Boards of Canada "), "boards of canada");
    }

    #[test]
    fn truthiness_follows_python() {
        assert!(!truthy(&Value::Null));
        assert!(!truthy(&json!(false)));
        assert!(truthy(&json!(true)));
        assert!(!truthy(&json!(0)));
        assert!(truthy(&json!(1)));
        assert!(!truthy(&json!("")));
        assert!(truthy(&json!("x")));
        assert!(!truthy(&json!([])));
        assert!(truthy(&json!([0])));
        assert!(!truthy(&json!({})));
        assert!(truthy(&json!({ "a": 1 })));
    }

    #[test]
    fn the_inventory_state_is_kept_per_watch() {
        let watch_id = 900_001;
        assert_eq!(inventory_of(watch_id), None);
        update_or_insert_inventory(
            watch_id,
            json!({ "running": true, "done": 0, "total": 0, "checked": 0 }),
        );
        assert_eq!(inventory_of(watch_id).unwrap()["running"], json!(true));
        update_inventory(watch_id, |job| job["done"] = json!(2));
        assert_eq!(inventory_of(watch_id).unwrap()["done"], json!(2));
        // A watch with no state is left alone.
        update_inventory(watch_id + 1, |job| job["done"] = json!(9));
        assert_eq!(inventory_of(watch_id + 1), None);
    }

    #[test]
    fn int_of_reads_the_numbers_a_body_sends() {
        assert_eq!(int_of(&json!(15)), 15);
        assert_eq!(int_of(&json!(15.9)), 15);
        assert_eq!(int_of(&json!(true)), 1);
        assert_eq!(int_of(&json!(false)), 0);
        assert_eq!(int_of(&json!(" 42 ")), 42);
        assert_eq!(int_of(&json!("nope")), 0);
        assert_eq!(int_of(&Value::Null), 0);
    }

    #[test]
    fn a_watch_id_reads_from_a_number_or_a_string() {
        assert_eq!(watch_id_of(&json!(7)), Some(7));
        assert_eq!(watch_id_of(&json!(7.9)), Some(7));
        assert_eq!(watch_id_of(&json!("8")), Some(8));
        assert_eq!(watch_id_of(&json!(true)), Some(1));
        assert_eq!(watch_id_of(&json!("x")), None);
        assert_eq!(watch_id_of(&Value::Null), None);
        assert_eq!(watch_id_of(&json!([1])), None);
    }

    #[test]
    fn release_types_default_to_every_kind() {
        assert_eq!(
            release_types_from(&json!({})).unwrap(),
            downtify_monitor::watch::ALL_RELEASE_TYPES
        );
        // A given list is normalized and de-duplicated.
        assert_eq!(
            release_types_from(&json!({ "release_types": ["ep", "album", "album"] })).unwrap(),
            "album,ep"
        );
        assert!(matches!(
            release_types_from(&json!({ "release_types": [] })),
            Err(ApiError::BadRequest(_))
        ));
    }

    #[test]
    fn spotify_listener_links_are_not_artist_links() {
        for url in [
            "spotify:user:alice",
            "https://open.spotify.com/user/alice",
            "https://open.spotify.com/intl-en/user/alice",
            "https://open.spotify.com/intl-en-us/user/alice",
        ] {
            assert!(spotify_user_link(url), "{url}");
        }
        for url in [
            "https://open.spotify.com/artist/123",
            "https://example.com/user/alice",
            "spotify:artist:123",
        ] {
            assert!(!spotify_user_link(url), "{url}");
        }
    }

    #[test]
    fn public_wanted_jobs_hide_private_fields() {
        let job = json!({
            "id": "job",
            "running": true,
            "cancel": false,
            "user_id": 12,
            "watch_ids": [1, 2],
        });
        let public = public_job(&job).unwrap();
        assert_eq!(public["id"], "job");
        assert_eq!(public["running"], true);
        assert!(public.get("cancel").is_none());
        assert!(public.get("user_id").is_none());
        assert!(public.get("watch_ids").is_none());
        assert_eq!(public_job(&Value::Null), None);
    }

    /// A signed-in principal for the scope checks.
    fn principal(user_id: i64, role: &str) -> Principal {
        Principal {
            kind: crate::auth::PrincipalKind::Session,
            scope: downtify_core::scopes::Scope::User,
            device_id: String::new(),
            user_id,
            username: String::new(),
            role: role.to_string(),
        }
    }

    #[test]
    fn only_admins_and_the_owner_see_a_watch() {
        assert!(sees_watch(&principal(1, "admin"), 99));
        assert!(sees_watch(&principal(5, "user"), 5));
        assert!(!sees_watch(&principal(5, "user"), 6));
        assert!(!sees_watch(&principal(0, "user"), 0));
    }

    #[test]
    fn a_watch_summary_keeps_the_owner_name() {
        let watch = json!({
            "id": 3, "name": "Mix", "url": "u", "kind": "playlist",
            "source": "spotify", "enabled": true, "created_at": "2026-01-01T00:00:00Z",
            "user_id": 7,
        });
        let usernames = HashMap::from([(7i64, "daison".to_string())]);
        let summary = watch_summary(&watch, &usernames);
        assert_eq!(summary["id"], json!(3));
        assert_eq!(summary["owner"], json!("daison"));
        assert_eq!(summary["source"], json!("spotify"));
        // No name means an empty owner.
        let unknown = watch_summary(&json!({ "user_id": 8 }), &usernames);
        assert_eq!(unknown["owner"], json!(""));
    }

    #[test]
    fn another_accounts_origin_stays_anonymous() {
        let origin = json!({
            "watch": { "user_id": 2, "id": 4 },
            "watch_id": 4, "user_id": 2, "name": "Theirs",
            "at": "2026-01-01T00:00:00Z", "provider": "youtube",
            "initial": false, "estimated": false,
        });
        let hidden = shape_origin(&origin, &principal(1, "user"), &HashMap::new());
        assert_eq!(hidden["hidden"], json!(true));
        assert_eq!(hidden["at"], json!("2026-01-01T00:00:00Z"));
        assert!(hidden.get("watch").is_none());

        // The owner sees the watch, summarised, and loses `user_id`.
        let seen = shape_origin(&origin, &principal(2, "user"), &HashMap::new());
        assert!(seen.get("hidden").is_none());
        assert!(seen.get("user_id").is_none());
        assert_eq!(seen["watch"]["id"], json!(4));
        assert_eq!(seen["watch_id"], json!(4));
    }

    #[test]
    fn the_file_sizes_of_the_watches_skip_what_is_gone() {
        let root = std::env::temp_dir().join(format!("downtify-sizes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Coldplay")).unwrap();
        std::fs::write(root.join("Coldplay/Yellow.mp3"), b"12345").unwrap();
        let sizes = watch_file_sizes(
            &root,
            &[
                "Coldplay/Yellow.mp3".into(),
                "Coldplay/Gone.mp3".into(),
                "Coldplay/Yellow.mp3".into(),
            ],
        );
        assert_eq!(sizes.len(), 1);
        assert_eq!(sizes["Coldplay/Yellow.mp3"], 5);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn forgetting_reports_how_many_the_sweep_removed() {
        let status = json!({ "last": null, "held": null, "removed": [] });
        let with = with_forgotten(status, 3);
        assert_eq!(with["forgotten"], json!(3));
        assert!(with.get("last").is_some());
    }

    #[test]
    fn a_holding_and_an_event_serialize_their_fields() {
        let holding = Holding {
            playlist_id: 2,
            track_id: "t".into(),
            filename: Some("a.mp3".into()),
            downloaded_at: "2026-01-01T00:00:00Z".into(),
        };
        let row = holding_value(&holding);
        assert_eq!(row["playlist_id"], json!(2));
        assert_eq!(row["track_spotify_id"], json!("t"));
        assert_eq!(row["filename"], json!("a.mp3"));

        let event = WatchEvent {
            playlist_id: 2,
            watch_key: "k".into(),
            watch_name: "Mix".into(),
            user_id: 1,
            track_id: "t".into(),
            outcome: "downloaded".into(),
            filename: None,
            provider: "deezer".into(),
            initial: false,
            happened_at: "2026-01-01T00:00:00Z".into(),
        };
        let row = event_value(&event);
        assert_eq!(row["watch_key"], json!("k"));
        assert_eq!(row["filename"], Value::Null);
        assert_eq!(row["provider"], json!("deezer"));
    }

    #[test]
    fn a_watch_track_row_carries_the_watch_block() {
        let entry = Entry {
            file: "Coldplay/Yellow.mp3".into(),
            title: "Yellow".into(),
            ..Default::default()
        };
        let info = json!({
            "track_id": "t1",
            "added_at": "2026-01-01T00:00:00Z",
            "outcome": "downloaded",
            "initial": false,
            "provider": "youtube",
        });
        let row = watch_track_row(&entry, Some(&info), Some("youtube-music"), 2);
        assert_eq!(row["file"], json!("Coldplay/Yellow.mp3"));
        assert_eq!(row["title"], json!("Yellow"));
        assert_eq!(row["watch"]["track_id"], json!("t1"));
        // The provider the events recorded wins over the file's own.
        assert_eq!(row["watch"]["provider"], json!("youtube-music"));
        assert_eq!(row["watch"]["shared_with"], json!(2));
    }

    #[test]
    fn a_song_the_watch_never_logged_keeps_only_the_counts() {
        let entry = Entry {
            file: "a.mp3".into(),
            ..Default::default()
        };
        let row = watch_track_row(&entry, None, Some(""), 0);
        assert_eq!(row["file"], json!("a.mp3"));
        assert_eq!(row["watch"], json!({ "provider": "", "shared_with": 0 }));
    }
}
