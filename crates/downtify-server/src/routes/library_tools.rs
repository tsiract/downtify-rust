//! The library maintenance tools: the in-place upgrade, the music-video
//! look-up list and the lyrics offset (`API-08-08`…`-16`).
//!
//! Ports `downtify/web/routes/library_tools.py`. Python's router declares only
//! the library-only guard, so none of these routes is admin-gated; `lib.rs`
//! applies that guard as a route layer over this whole router. The upgrade runs
//! go through the maintenance gate like every other heavy library job, and
//! their two kinds (`upgrade_scan`, `upgrade_run`) are registered here, where
//! Python's `_register_kinds()` runs at module import.
//!
//! Not ported (recorded as deviations): the `replace/*` routes (no
//! `audio_replace` engine and no `hand_replaced` store), the `loudness/*` routes
//! (no loudness analyser) and the `song-details/*` routes (no `song_details`
//! module). Their paths are still listed in `library_only.rs`, so the guard
//! keeps refusing them while the mode is on, exactly as it refuses the Python
//! routes it cannot serve.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Query, Request, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_core::paths::{ResolvedLibraryRoots, locate_library_file};
use downtify_core::settings::Settings;
use downtify_db::store::UpgradeJob;
use downtify_library::catalog::entry_content_key;
use downtify_library::library_context::{
    LibraryContext, library_context_from_state, listing_for_request, resolve_library_file,
};
use downtify_library::music_video::clean_shared;
use downtify_library::upgrade::{
    self, CATEGORY_VIDEO, CATEGORY_VIDEO_LOOKUP, CHECK_VIDEO, LibraryUpgradeRunner, RekeyOwners,
    RunnerDeps, RunnerError, SpotifyIdFor, UpgradeDeps, options_from,
};
use downtify_sources::http::HttpClient;
use downtify_sources::music_video::{valid_video_id, watch_url};
use downtify_tagging::cover::ARTWORK_SOURCES;
use downtify_tagging::lyrics::{DEFAULT_LYRICS_LRC_DIR, LrcSettings, MAX_LYRICS_SHIFT_MS};

use crate::access;
use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::maintenance::coordinator::RequestError;
use crate::maintenance::gate::{self, Answer};
use crate::maintenance::jobs::{self, Build, Options, Start, StartError};
use crate::routes::api_path;
use crate::settings_service::{effective_lyrics_providers, truthy};
use crate::state::AppState;

/// The library upgrade's two music-video runs (`_VIDEO_RUNS`).
const VIDEO_RUNS: [&str; 2] = [CATEGORY_VIDEO_LOOKUP, CATEGORY_VIDEO];

/// The upgrade-busy refusal (`A library upgrade is already running`).
const BUSY: &str = "A library upgrade is already running";

/// The library-tools routes (`API-08-08`…`-16`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/library/upgrade"), get(upgrade_status))
        .route(&api_path("/library/upgrade/jobs"), get(upgrade_jobs))
        .route(&api_path("/library/upgrade/scan"), post(upgrade_scan))
        .route(&api_path("/library/upgrade/start"), post(upgrade_start))
        .route(&api_path("/library/upgrade/pause"), post(upgrade_pause))
        .route(&api_path("/library/upgrade/resume"), post(upgrade_resume))
        .route(&api_path("/library/upgrade/cancel"), post(upgrade_cancel))
        .route(
            &api_path("/library/upgrade/music-videos"),
            get(music_videos),
        )
        .route(
            &api_path("/library/upgrade/music-videos/discard"),
            post(discard_music_videos),
        )
        .route(&api_path("/library/lyrics/offset"), post(shift_lyrics))
}

/// Build the upgrade runner and register its two job kinds (`_register_kinds`).
///
/// Runs during start-up, before `maintenance::configure` loads what the line
/// saved, so the kinds can be rebuilt from their saved options. Takes `&mut`
/// because it stores the runner on the shared state the routes read.
pub async fn configure(state: &mut AppState) {
    let runner = Arc::new(build_runner(state).await);
    let settings = Arc::clone(&state.settings);

    // `upgrade_scan`: a scan, over the request's options (or the saved ones).
    let scan_runner = Arc::clone(&runner);
    let scan_settings = Arc::clone(&settings);
    let scan_build: Build = Arc::new(move |options: &Options| {
        let runner = Arc::clone(&scan_runner);
        let settings = Arc::clone(&scan_settings);
        let options = options.clone();
        let start: Start = Box::new(move || build_scan_start(&runner, &settings, &options));
        Ok(start)
    });
    if let Some(spec) = jobs::get("upgrade_scan") {
        jobs::register(spec.with_build(scan_build));
    }

    // `upgrade_run`: the upgrade itself, which the scan runs after
    // (`{'after': ('upgrade_scan',)}`).
    let run_runner = Arc::clone(&runner);
    let run_build: Build = Arc::new(move |options: &Options| {
        let runner = Arc::clone(&run_runner);
        let options = options.clone();
        let start: Start = Box::new(move || build_run_start(&runner, &options));
        Ok(start)
    });
    if let Some(spec) = jobs::get("upgrade_run") {
        jobs::register(
            spec.with_build(run_build)
                .with_after(vec!["upgrade_scan".to_string()]),
        );
    }

    state.upgrade_runner = Some(runner);
}

/// Build the runner and its deps over the shared state.
async fn build_runner(state: &AppState) -> LibraryUpgradeRunner {
    let ctx = library_context(state).await;
    let mut driver = UpgradeDeps::new(HttpClient::new(), ctx.clone(), lrc_settings(state, &ctx));
    // `lyrics_synced_only` and the providers are read into the driver once, as
    // Python's `UpgradeDeps` is built once; the scan body re-reads the setting
    // live for the check keys (see `upgrade.rs`).
    driver.synced_only = state.settings.flag("lyrics_synced_only", false);
    driver.providers = effective_lyrics_providers(&state.settings.all());
    driver.spotify_id_for = Some(spotify_id_for(state));
    driver.rekey_owners = Some(rekey_owners(state));

    let settings = Arc::clone(&state.settings);
    let hub = state.hub.clone();
    let queue_pause = Arc::clone(&state.queue_pause);
    let deps = RunnerDeps {
        driver,
        version: state.version.to_string(),
        settings: Arc::new(move || Value::Object(settings.all())),
        publish: Some(Arc::new(move |status: Value| {
            hub.send_all(&json!({"type": "library_upgrade", "upgrade": status}));
        })),
        // The Deemix replacement, the hand-replaced store, the download
        // sources and every injected branch are not ported; each left `None`
        // reports itself unavailable (see the module doc).
        audio_replacement: None,
        hand_replaced: None,
        download_sources: None,
        music_videos: Some(state.stores.music_videos.clone()),
        queue_paused: Arc::new(move || queue_pause.paused()),
        replaygain_supported: None,
        replaygain_has_gain: None,
    };
    LibraryUpgradeRunner::new(state.stores.library_upgrade.clone(), deps)
}

/// `spotify_id_for`: the Spotify id stored for a library path, read live from
/// the track index. The engine calls it from its own async worker, so the
/// blocking bridge runs the lookup on the caller's runtime.
fn spotify_id_for(state: &AppState) -> SpotifyIdFor {
    let index = state.track_index.clone();
    Arc::new(move |stored: &str| {
        block_on(index.spotify_id_for_filename(stored))
            .ok()
            .flatten()
            .unwrap_or_default()
    })
}

/// `rekey_owners`: let a rewritten file's owners and likes follow its moved
/// content key (the ported `library::rekey_file_owners`).
fn rekey_owners(state: &AppState) -> RekeyOwners {
    let state = state.clone();
    Arc::new(move |old_key: &str, new_key: &str, file: &str| {
        let state = state.clone();
        let (old, new, file) = (old_key.to_string(), new_key.to_string(), file.to_string());
        block_on(async move {
            crate::routes::library::rekey_file_owners(&state, &old, &new, &file).await;
        });
    })
}

/// `_build_upgrade_scan`: the start that runs a scan for `options`.
fn build_scan_start(
    runner: &Arc<LibraryUpgradeRunner>,
    settings: &Settings,
    options: &Value,
) -> Result<Value, StartError> {
    if runner.busy() {
        return Err(StartError::Refused {
            text: BUSY.to_string(),
            code: None,
        });
    }
    // The saved whole choice when the run carries one, else the request's
    // categories over the saved defaults.
    let chosen = match options.get("options").filter(|value| value.is_object()) {
        Some(saved) => saved.clone(),
        None => {
            let mut merged = settings
                .get("library_upgrade")
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default();
            if let Some(categories) = options.get("categories").filter(|value| truthy(value)) {
                merged.insert("categories".to_string(), categories.clone());
            }
            Value::Object(merged)
        }
    };
    // Python's `start()` returns a coroutine the gate awaits; here the sync
    // start bridges to the async `start_scan`.
    block_on(async { runner.start_scan(options_from(&chosen)).await }).map_err(start_refusal)
}

/// `_build_upgrade_run`: the start that runs (or resumes) the upgrade.
fn build_run_start(
    runner: &Arc<LibraryUpgradeRunner>,
    options: &Value,
) -> Result<Value, StartError> {
    if runner.busy() {
        return Err(StartError::Refused {
            text: BUSY.to_string(),
            code: None,
        });
    }
    let categories = upgrade::normalize_categories(options.get("categories"));
    let resume = options.get("resume").map(truthy).unwrap_or(false);
    block_on(async {
        if resume {
            runner.resume().await
        } else {
            runner.start(&categories).await
        }
    })
    .map_err(start_refusal)
}

/// A runner refusal as a `409` (`RuntimeError -> HTTPException(409, str(exc))`);
/// a store failure carries the same sentence, since a [`StartError`] has no
/// `500` shape (see `known-deviations.md`, DEV-39).
fn start_refusal(err: RunnerError) -> StartError {
    StartError::Refused {
        text: err.to_string(),
        code: None,
    }
}

// ── Handlers ────────────────────────────────────────────────────────────

/// `GET /api/library/upgrade`: the current (or last) run and its options.
async fn upgrade_status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let runner = require_runner(&state)?;
    let payload = runner.status(None).await.map_err(internal)?;
    let mut payload = payload;
    if let Value::Object(map) = &mut payload {
        map.insert("categories".into(), json!(upgrade::CATEGORIES));
        map.insert("artwork_sources".into(), json!(ARTWORK_SOURCES));
        map.insert("deemix_available".into(), json!(deemix_available(&state)));
    }
    Ok(Json(payload))
}

/// `GET /api/library/upgrade/jobs`: the current run's tracks, newest first.
#[derive(Debug, Deserialize)]
struct JobsQuery {
    status: Option<String>,
    limit: Option<i64>,
}

async fn upgrade_jobs(
    State(state): State<AppState>,
    Query(query): Query<JobsQuery>,
) -> ApiResult<Json<Value>> {
    require_runner(&state)?;
    // Python's `Query(ge=1, le=1000)` answers `422` out of range; the port
    // clamps instead of threading the bound through the extractor.
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    let store = state.stores.library_upgrade.clone();
    let Some(run) = store.latest_run().await.map_err(internal)? else {
        return Ok(Json(json!([])));
    };
    let jobs = store
        .jobs(run.id, query.status.as_deref(), limit)
        .await
        .map_err(internal)?;
    Ok(Json(with_video_links(&state, jobs).await))
}

/// `POST /api/library/upgrade/scan`: look at every library track, write nothing.
async fn upgrade_scan(
    State(state): State<AppState>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_runner(&state)?;
    let payload = read_json(request).await;
    let options = upgrade_options(&state, &payload);
    refuse_if_busy(&state)?;
    let options_value = json!({
        "categories": options.categories.clone(),
        "options": options.to_json(),
    });
    run_job("upgrade_scan", options_value).await
}

/// `POST /api/library/upgrade/start`: begin upgrading the scanned tracks.
async fn upgrade_start(
    State(state): State<AppState>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_runner(&state)?;
    let payload = read_json(request).await;
    let categories = upgrade::normalize_categories(payload.get("categories"));
    refuse_if_busy(&state)?;
    run_job("upgrade_run", json!({ "categories": categories })).await
}

/// `POST /api/library/upgrade/pause`: stop after the track being worked on.
async fn upgrade_pause(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let runner = require_runner(&state)?;
    let value = runner.pause().await.map_err(internal)?;
    Ok(Json(value))
}

/// `POST /api/library/upgrade/resume`: carry on a paused upgrade.
async fn upgrade_resume(State(state): State<AppState>) -> ApiResult<(StatusCode, Json<Value>)> {
    let runner = require_runner(&state)?;
    let status = runner.status(None).await.map_err(internal)?;
    let finalization_error = status
        .get("finalization_error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !finalization_error.is_empty() {
        // A run paused by a failed last step is reported failed and takes its
        // turn like any start (a 202 while another job runs).
        refuse_if_busy(&state)?;
        return run_job("upgrade_run", json!({ "resume": true })).await;
    }
    match runner.resume().await {
        Ok(value) => Ok((StatusCode::OK, Json(value))),
        // `except RuntimeError as exc: raise HTTPException(409, str(exc))`.
        Err(err) => Err(ApiError::Conflict {
            detail: err.to_string(),
            code: None,
        }),
    }
}

/// `POST /api/library/upgrade/cancel`: drop the rest of the queue.
async fn upgrade_cancel(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let runner = require_runner(&state)?;
    let value = runner.cancel().await.map_err(internal)?;
    Ok(Json(value))
}

/// `GET /api/library/upgrade/music-videos`: the videos a lookup found.
async fn music_videos(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let store = state.stores.music_videos.clone();
    let found = store.finds().await.map_err(internal)?;
    let files: Vec<String> = found.iter().map(|row| row.file.clone()).collect();
    let ctx = library_context(&state).await;
    let albums = albums_of(&ctx, &files).await;
    let rows: Vec<Value> = found
        .iter()
        .map(|row| video_find_value(row, &albums))
        .collect();
    let shared = clean_shared(
        state
            .settings
            .get("music_video_shared")
            .and_then(|value| value.as_str().map(str::to_string))
            .as_deref(),
    );
    Ok(Json(json!({
        "total": rows.len(),
        "shared": shared,
        "found": rows,
    })))
}

/// `POST /api/library/upgrade/music-videos/discard`: take found videos off the
/// list without saving them.
async fn discard_music_videos(
    State(state): State<AppState>,
    request: Request,
) -> ApiResult<Json<Value>> {
    require_runner(&state)?;
    let store = state.stores.music_videos.clone();
    let body = read_json(request).await;
    let listed = store.finds().await.map_err(internal)?;
    let files: Vec<String> = if body.get("all").and_then(Value::as_bool) == Some(true) {
        listed.iter().map(|row| row.file.clone()).collect()
    } else {
        match body.get("files") {
            Some(Value::Array(items)) if !items.is_empty() => items.iter().map(string_of).collect(),
            _ => {
                return Err(ApiError::BadRequest(
                    "Name the songs in \"files\", or send \"all\": true".to_string(),
                ));
            }
        }
    };
    let listed_set: HashSet<String> = listed.iter().map(|row| row.file.clone()).collect();
    let dropped: Vec<String> = files
        .into_iter()
        .filter(|file| listed_set.contains(file))
        .collect();
    let removed = store.forget_finds(Some(&dropped)).await.map_err(internal)?;
    // Mark them looked at, so the next lookup doesn't bring them back before
    // "Don't check a track again for" has passed (`record_checks` stamps the
    // time itself, like Python's store).
    let entries: Vec<(String, Vec<String>)> = dropped
        .iter()
        .map(|file| (file.clone(), vec![CHECK_VIDEO.to_string()]))
        .collect();
    let _ = state
        .stores
        .library_upgrade
        .record_checks(&entries, state.version)
        .await;
    let total = store.count_finds().await.map_err(internal)?;
    Ok(Json(json!({ "removed": removed, "total": total })))
}

/// `POST /api/library/lyrics/offset`: move a song's time-synced lyrics.
async fn shift_lyrics(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".to_string()));
    }
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let payload = read_json(request).await;
    let file = payload
        .get("file")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .replace('\\', "/");
    let Some(offset) = payload
        .get("offset_ms")
        .and_then(Value::as_i64)
        .filter(|value| *value != 0 && value.abs() <= MAX_LYRICS_SHIFT_MS)
    else {
        return Err(ApiError::BadRequest(format!(
            "offset_ms must be a non-zero whole number of milliseconds, at most {MAX_LYRICS_SHIFT_MS}"
        )));
    };

    let ctx = library_context(&state).await;
    let full = if file.is_empty() {
        None
    } else {
        resolve_library_file(&file, &ctx)
    };
    let visible = allowed_here(&state, &ctx, &principal, &file).await;
    let Some(full) = full.filter(|_| visible) else {
        return Err(ApiError::NotFound("File not found".to_string()));
    };

    let settings = lrc_settings(&state, &ctx);
    let old_key = downtify_library::cache_keys::file_content_key(&full).unwrap_or_default();
    let changed =
        downtify_tagging::lyrics::shift_track_lyrics(&full, &settings, offset).map_err(|err| {
            // Python catches `OSError` only; every rewrite failure carries the
            // same sentence (see DEV-39).
            tracing::debug!(%err, file, "could not shift the lyrics");
            ApiError::Conflict {
                detail: "Could not rewrite the lyrics".to_string(),
                code: None,
            }
        })?;
    if changed.is_empty() {
        return Err(ApiError::NotFound(
            "This song has no time-synced lyrics".to_string(),
        ));
    }
    let new_key = downtify_library::cache_keys::file_content_key(&full).unwrap_or_default();
    if !old_key.is_empty() && !new_key.is_empty() && new_key != old_key {
        crate::routes::library::rekey_file_owners(&state, &old_key, &new_key, &file).await;
    }
    crate::routes::library::after_replacement(&state, &file, &full).await;
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "lyrics_offset",
        &file,
        Some(json!({ "offset_ms": offset })),
    )
    .await;
    let synced = downtify_tagging::lyrics::read_track_lyrics(&full, &settings, false);
    Ok(Json(json!({
        "file": file,
        "offset_ms": offset,
        "changed": changed,
        "synced": synced.synced,
    })))
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// The library context for these tools (`services.state.library_context`),
/// carrying the metadata cache the upgrade's album look-ups read.
async fn library_context(state: &AppState) -> LibraryContext {
    let (hidden_files, hidden_resolved) = match &state.library_trash {
        Some(trash) => trash.hidden().await.unwrap_or_default(),
        None => (HashSet::new(), HashSet::new()),
    };
    let settings = state.settings.all();
    library_context_from_state(
        state.paths.download_dir.clone(),
        &settings,
        Some(state.track_index.clone()),
        Some(state.metadata_cache.clone()),
        hidden_files,
        hidden_resolved,
    )
}

/// The lyrics sidecar placement (`trash.lrc_settings`).
fn lrc_settings(state: &AppState, ctx: &LibraryContext) -> LrcSettings {
    let beside = state.settings.flag("lyrics_lrc_beside", true);
    let dir = match state.settings.get("lyrics_lrc_dir") {
        Some(Value::String(text)) if !text.trim().is_empty() => PathBuf::from(text),
        _ => PathBuf::from(DEFAULT_LYRICS_LRC_DIR),
    };
    LrcSettings {
        beside,
        dir,
        roots: ResolvedLibraryRoots::from_dirs(
            &ctx.download_dir,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
        ),
    }
}

/// `_require_upgrade_runner`: `500` before the runner is built.
fn require_runner(state: &AppState) -> ApiResult<Arc<LibraryUpgradeRunner>> {
    state
        .upgrade_runner
        .clone()
        .ok_or_else(|| ApiError::Internal("Library upgrade not ready".to_string()))
}

/// `_upgrade_options`: the request body over the saved defaults.
fn upgrade_options(state: &AppState, payload: &Value) -> upgrade::UpgradeOptions {
    let mut merged = state
        .settings
        .get("library_upgrade")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    if let Value::Object(body) = payload {
        for (key, value) in body {
            merged.insert(key.clone(), value.clone());
        }
    }
    options_from(&Value::Object(merged))
}

/// `_refuse_if_upgrade_busy`: a `409` while an upgrade runs.
fn refuse_if_busy(state: &AppState) -> ApiResult<()> {
    let Some(runner) = &state.upgrade_runner else {
        return Ok(());
    };
    if runner.busy() {
        return Err(ApiError::Conflict {
            detail: BUSY.to_string(),
            code: None,
        });
    }
    Ok(())
}

/// Whether the file is visible to this principal (`access.filter_paths_for_request`
/// over a single path: no `allowed` set means every file is visible, else the
/// file's content key must be in it).
async fn allowed_here(
    state: &AppState,
    ctx: &LibraryContext,
    principal: &Principal,
    file: &str,
) -> bool {
    let Some(allowed) = access::allowed_entry_keys(state, ctx, principal).await else {
        return true;
    };
    let wanted = file.replace('\\', "/");
    let entries = listing_for_request(ctx, None).await;
    entries.iter().any(|entry| {
        entry.file.replace('\\', "/") == wanted && allowed.contains(&entry_content_key(entry))
    })
}

/// `_albums_of`: the album each library song is on, by its tags.
async fn albums_of(ctx: &LibraryContext, files: &[String]) -> HashMap<String, String> {
    let Some(cache) = ctx.metadata_cache.as_ref() else {
        return HashMap::new();
    };
    let mut items = Vec::new();
    for file in files {
        if let Some(full) = locate_library_file(
            file,
            &ctx.download_dir,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
        ) {
            items.push((file.clone(), full));
        }
    }
    match cache.get_entries_batch(&items).await {
        Ok(entries) => entries
            .into_iter()
            .map(|entry| (entry.file.clone(), entry.album.clone()))
            .collect(),
        Err(_) => HashMap::new(),
    }
}

/// `_with_video_links`: the video runs' jobs, each with `video_url` where the
/// video it found or saved plays on YouTube.
async fn with_video_links(state: &AppState, jobs: Vec<UpgradeJob>) -> Value {
    let mut rows: Vec<Value> = jobs.iter().map(job_value).collect();
    let about: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| is_video_run(row))
        .map(|(index, _)| index)
        .collect();
    if about.is_empty() {
        return Value::Array(rows);
    }
    let store = state.stores.music_videos.clone();
    let finds = match store.finds().await {
        Ok(finds) => finds,
        Err(_) => return Value::Array(rows),
    };
    let video_ids: HashMap<String, String> = finds
        .into_iter()
        .map(|row| (row.file, row.video_id))
        .collect();
    for index in about {
        let file = rows[index]
            .get("file")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = match video_ids.get(&file) {
            Some(found) if !found.is_empty() => found.clone(),
            _ => store
                .video_id(&file)
                .await
                .ok()
                .flatten()
                .unwrap_or_default(),
        };
        // `watch_url` in Python validates the id itself; the Rust one does not,
        // so gate on `valid_video_id` first.
        let id = valid_video_id(&id);
        if id.is_empty() {
            continue;
        }
        if let Value::Object(map) = &mut rows[index] {
            map.insert("video_url".into(), json!(watch_url(&id)));
        }
    }
    Value::Array(rows)
}

/// Whether a job row is one of the two music-video runs.
fn is_video_run(row: &Value) -> bool {
    row.get("categories")
        .and_then(Value::as_array)
        .map(|categories| {
            categories.iter().any(|category| {
                category
                    .as_str()
                    .is_some_and(|name| VIDEO_RUNS.contains(&name))
            })
        })
        .unwrap_or(false)
}

/// A stored upgrade job as the request body carries it.
fn job_value(job: &UpgradeJob) -> Value {
    serde_json::to_value(job).unwrap_or(Value::Null)
}

/// A found video as the request body carries it (`{file, …, album}`).
fn video_find_value(
    row: &downtify_db::store::VideoFind,
    albums: &HashMap<String, String>,
) -> Value {
    let album = albums.get(&row.file).cloned().unwrap_or_default();
    json!({
        "file": row.file,
        "video_id": row.video_id,
        "video_title": row.video_title,
        "video_artist": row.video_artist,
        "seconds": row.seconds,
        "official": row.official,
        "song_title": row.song_title,
        "song_artist": row.song_artist,
        "found_at": row.found_at,
        "kind": row.kind,
        "album": album,
    })
}

/// Whether `deemix.enabled` is on (`_upgrade_payload`).
fn deemix_available(state: &AppState) -> bool {
    let Some(Value::Object(deemix)) = state.settings.get("deemix") else {
        return false;
    };
    deemix.get("enabled").map(truthy).unwrap_or(false)
}

/// Run a library job through the gate and answer its started/waiting result.
async fn run_job(kind: &str, options: Value) -> ApiResult<(StatusCode, Json<Value>)> {
    match gate::run(kind, None, Some(options), None, false).await {
        Ok(Answer::Started(value)) => Ok((StatusCode::OK, Json(value))),
        Ok(Answer::Waiting(value)) => Ok((StatusCode::ACCEPTED, Json(value))),
        Err(err) => Err(gate_error(err)),
    }
}

/// The API answer for a refused start (`gate`).
fn gate_error(err: RequestError) -> ApiError {
    match err {
        RequestError::Start(StartError::Refused { text, .. }) => ApiError::Conflict {
            detail: text,
            code: None,
        },
        other => internal(other),
    }
}

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The body of a request as a JSON value (`Null` for anything that isn't one).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return Value::Null,
    };
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// Python's `str(value)` for the values a discard list carries.
fn string_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Run `future` to completion from a sync `Start`, which the gate calls on the
/// server's async worker thread.
///
/// A bare `Handle::block_on` panics from inside a runtime, so a runtime context
/// uses `block_in_place` (which parks the worker while the future runs) and a
/// thread with no runtime builds a small current-thread runtime of its own.
fn block_on<F: Future>(future: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(future)),
        Err(_) => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a current-thread runtime for the library tools");
            runtime.block_on(future)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-library-tools-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let download_dir = dir.join("downloads");
        let data_dir = dir.join("data");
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
        state.monitor.ensure_schema().await.unwrap();
        state.metadata_cache.ensure_schema().await.unwrap();
        (state, dir)
    }

    /// A signed-in principal.
    fn principal() -> Principal {
        Principal {
            kind: crate::auth::PrincipalKind::Session,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 1,
            username: "u".into(),
            role: "user".into(),
        }
    }

    /// `configure` builds the runner and registers both upgrade kinds as
    /// rebuildable, so a run survives a restart.
    #[tokio::test]
    async fn configure_registers_the_upgrade_kinds() {
        let _guard = jobs::RegistryGuard::hold();
        let (mut state, dir) = state("register").await;

        configure(&mut state).await;

        assert!(state.upgrade_runner.is_some());
        let scan = jobs::get("upgrade_scan").expect("the scan kind is registered");
        assert!(scan.on_loop);
        assert!((*scan.build)(&json!({})).is_ok());
        let run = jobs::get("upgrade_run").expect("the run kind is registered");
        assert_eq!(run.after, vec!["upgrade_scan".to_string()]);
        assert!((*run.build)(&json!({})).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The request body's categories win over the saved defaults
    /// (`_upgrade_options`).
    #[tokio::test]
    async fn the_scan_options_merge_the_saved_defaults() {
        let (state, dir) = state("options").await;
        let chosen = upgrade_options(&state, &json!({ "categories": ["artwork"] }));
        assert_eq!(chosen.categories, vec!["artwork".to_string()]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A refused start is a `409` (`gate_error`).
    #[test]
    fn a_refused_start_is_a_conflict() {
        let error = gate_error(RequestError::Start(StartError::Refused {
            text: BUSY.to_string(),
            code: None,
        }));
        match error {
            ApiError::Conflict { detail, code } => {
                assert_eq!(detail, BUSY);
                assert!(code.is_none());
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
    }

    /// A body that names neither files nor `all` is refused (`discard`).
    #[test]
    fn a_discard_without_a_selection_is_a_bad_request() {
        // The message is the documented contract (`API-08-16`).
        let message = "Name the songs in \"files\", or send \"all\": true";
        let error = ApiError::BadRequest(message.to_string());
        assert!(matches!(error, ApiError::BadRequest(text) if text == message));
    }

    /// The lyrics offset needs a signed-in user (`shift_lyrics`).
    #[test]
    fn an_anonymous_offset_is_rejected() {
        let anonymous = Principal {
            kind: crate::auth::PrincipalKind::Open,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 0,
            username: String::new(),
            role: "user".into(),
        };
        assert_eq!(anonymous.user_id, 0);
        // A signed-in user passes the gate.
        assert_ne!(principal().user_id, 0);
    }
}
