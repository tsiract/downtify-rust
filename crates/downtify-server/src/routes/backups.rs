//! `/api/backups`: back up and restore a Downtify install (`API-29`), admins
//! only.
//!
//! Ports `downtify/web/routes/backups.py` (prefix `/api/backups`):
//!
//! * `GET  /api/backups` — the schedule and the saved backups;
//! * `POST /api/backups` — back up now (one at a time);
//! * `PUT  /api/backups/schedule` — `{interval_hours}` (`0`: off);
//! * `POST /api/backups/restore` — restore an uploaded backup (the request
//!   body);
//! * `GET  /api/backups/{name}` — download one backup file;
//! * `POST /api/backups/{name}/restore` — restore a saved backup; both restores
//!   take `settings`, `watches` and `songs` query flags saying what to bring
//!   back.
//!
//! The engine itself lives in [`downtify_core::backup`]; this module supplies it
//! the settings, the watches (`monitor`) and the library rows to save, keeps the
//! one-at-a-time switch and the last failure, restores the three halves, and
//! runs the schedule check that makes a backup when one is due (every
//! `SCHEDULE_CHECK_SECONDS`, first after `FIRST_DELAY`).
//!
//! Every route answers admins only. The auth scope table classifies the whole
//! `/api/backups` tree `Admin` (`downtify-core::scopes`), so the middleware
//! already turned a non-admin away: the handlers never re-check the role.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * `DEV-34`: the backups folder is always `state.paths.database_dir/backups`.
//!   Python's `folder()` derives it from `state.settings_path` and is `None`
//!   when there is no settings file, so its `_folder_or_503` "No data folder"
//!   branch collapses here;
//! * Python's `state.downloader is None` (`503 "Downloader not ready"`) and
//!   `state.monitor_db is None` (`503 "Monitor not ready"`) guards have no Rust
//!   counterpart — the download runner and the monitor store always exist;
//! * listing the library and its watchers is `async` here (`listing_for_request`,
//!   `list_playlists`, `spotify_ids_by_filename`, `file_providers.lookup`) where
//!   Python's are blocking; the blocking filesystem halves
//!   (`write_backup`/`list_backups`/`read`/`parse`/`missing_songs`) run off the
//!   runtime on `spawn_blocking`;
//! * the restored settings go through [`settings_routes::apply_update`] (the
//!   Rust `update_settings_endpoint`), which clamps and persists exactly as the
//!   settings form does;
//! * `app_version` is [`AppState::version`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Extension, Path as UrlPath, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use downtify_core::backup;
use downtify_db::crypto::{hex, random_bytes};
use downtify_library::library_context::{
    LibraryContext, library_context_from_state, listing_for_request, resolve_library_file,
};
use downtify_monitor::WatchUpdate;
use downtify_monitor::watch::{ALL_RELEASE_TYPES, KIND_PLAYLIST};

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::notifications;
use crate::routes::api_path;
use crate::routes::downloads::queue_batch;
use crate::routes::settings as settings_routes;
use crate::settings_service;
use crate::state::AppState;
use crate::ws::queue_reload_frame;

/// How often the schedule is looked at, in seconds (`SCHEDULE_CHECK_SECONDS`).
const SCHEDULE_CHECK_SECONDS: u64 = 600;
/// The first schedule check waits this long after boot (`first_delay=120`).
const FIRST_DELAY: f64 = 120.0;

/// The one-at-a-time switch (`_lock`).
static LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// The last failed backup (`_last_error`): an object, or `null` when none.
static LAST_ERROR: LazyLock<Mutex<Value>> = LazyLock::new(|| Mutex::new(Value::Null));

/// The backups routes (`API-29`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/backups"),
            get(backups_status).post(backups_create),
        )
        .route(&api_path("/backups/schedule"), put(backups_schedule))
        .route(&api_path("/backups/restore"), post(backups_restore_upload))
        .route(&api_path("/backups/{name}"), get(backups_download))
        .route(
            &api_path("/backups/{name}/restore"),
            post(backups_restore_saved),
        )
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store or IO failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// Whether a backup is going (`_lock.locked()`).
fn lock_running() -> bool {
    LOCK.try_lock().is_err()
}

/// The last failed backup (`dict(_last_error) or None`).
fn last_error() -> Value {
    LAST_ERROR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Remember the last failed backup.
fn set_last_error(value: Value) {
    let mut guard = LAST_ERROR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = value;
}

/// The `created_at`-style stamp for a failure (`isoformat(timespec='seconds')`).
fn now_seconds() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// Where backups are kept: `backups` in the data directory (`folder`).
fn folder(state: &AppState) -> PathBuf {
    state.paths.database_dir.join("backups")
}

/// The schedule in hours, clamped to [`backup::INTERVALS`] (`_interval`).
fn interval(state: &AppState) -> i64 {
    let raw = state
        .settings
        .get("backup_interval_hours")
        .unwrap_or_else(|| Value::from(0));
    backup::clamp_interval(&raw)
}

/// Python's `str(value)`.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(flag) => if *flag { "True" } else { "False" }.to_string(),
        other => other.to_string(),
    }
}

/// Python's `str(value or '')`.
fn text_of(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(value) if !settings_service::truthy(value) => String::new(),
        Some(value) => py_str(value),
    }
}

/// Python's `int(value or 0)`.
fn int_of(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| {
                text.trim()
                    .parse::<f64>()
                    .ok()
                    .map(|float| float.trunc() as i64)
            })
            .unwrap_or(0),
        Some(Value::Bool(true)) => 1,
        _ => 0,
    }
}

/// `?settings=`/`?watches=`/`?songs=` say what to bring back (`_flag`).
fn flag(params: &HashMap<String, String>, name: &str) -> bool {
    match params.get(name) {
        None => true,
        Some(value) => !matches!(value.as_str(), "0" | "false" | ""),
    }
}

/// The library context for a backup (`services.state.library_context`).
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
        None,
        hidden_files,
        hidden_resolved,
    )
}

// ── Making one ──────────────────────────────────────────────────────────

/// Every watch with its options (`_watches`).
async fn watches(state: &AppState) -> Result<Vec<Value>, String> {
    let list = state
        .monitor
        .list_playlists(None)
        .await
        .map_err(|err| err.to_string())?;
    Ok(list.into_iter().map(|watch| watch.to_dict()).collect())
}

/// One record per library row, with its Spotify id and provider (`_songs`).
async fn songs(state: &AppState) -> Result<Vec<Value>, String> {
    let ctx = library_context(state).await;
    let rows = listing_for_request(&ctx, None).await;
    let index = state
        .track_index
        .spotify_ids_by_filename()
        .await
        .map_err(|err| err.to_string())?;
    let mut keys_by_path: HashMap<String, String> = HashMap::new();
    for row in &rows {
        if !row.file.is_empty() {
            keys_by_path.insert(row.file.clone(), String::new());
        }
    }
    let providers = state
        .stores
        .file_providers
        .lookup(&keys_by_path)
        .await
        .map_err(|err| err.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        if row.file.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::to_value(&row) else {
            continue;
        };
        let spotify_id = index.get(&row.file).cloned().unwrap_or_default();
        let provider = providers.get(&row.file).cloned().unwrap_or_default();
        out.push(backup::song_record(&value, &spotify_id, &provider));
    }
    Ok(out)
}

/// Build the document and write it to the folder (`_make`).
async fn make(state: &AppState) -> Result<backup::BackupInfo, String> {
    let watches = watches(state).await?;
    let songs = songs(state).await?;
    let settings = Value::Object(state.settings.all());
    let data = backup::build(settings, watches, songs, state.version, None);
    let dir = folder(state);
    tokio::task::spawn_blocking(move || backup::write_backup(&dir, &data))
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| err.to_string())
}

/// Make a backup now, one at a time (`back_up`). A success clears the last
/// failure and says nothing; a failure records it and notifies.
async fn back_up(state: &AppState, trigger: &str) -> Result<backup::BackupInfo, String> {
    let _guard = LOCK.lock().await;
    match make(state).await {
        Ok(info) => {
            set_last_error(Value::Null);
            Ok(info)
        }
        Err(message) => {
            set_last_error(json!({
                "at": now_seconds(),
                "error": message,
                "trigger": trigger,
            }));
            notifications::task_finished("backup", "Backup", true, Vec::new(), &message);
            Err(message)
        }
    }
}

/// Make a scheduled backup when one is due (`maybe_back_up`).
async fn maybe_back_up(state: &AppState) -> bool {
    if lock_running() {
        return false;
    }
    let dir = folder(state);
    let saved = match tokio::task::spawn_blocking(move || backup::list_backups(&dir)).await {
        Ok(saved) => saved,
        Err(_) => return false,
    };
    let newest = saved.first().map(|info| info.created_at.as_str());
    if !backup::due(newest, interval(state), None) {
        return false;
    }
    if back_up(state, "schedule").await.is_err() {
        tracing::warn!("Scheduled backup failed");
        return false;
    }
    true
}

/// Look every few minutes whether a scheduled backup is due (`schedule_loop`).
async fn schedule_loop(state: AppState) {
    tokio::time::sleep(Duration::from_secs_f64(FIRST_DELAY)).await;
    loop {
        let _ = maybe_back_up(&state).await;
        tokio::time::sleep(Duration::from_secs(SCHEDULE_CHECK_SECONDS)).await;
    }
}

/// Spawn the schedule check (`schedule_loop`, spawned at startup in
/// `web/app.py`).
pub fn spawn_schedule_loop(state: AppState) {
    tokio::spawn(schedule_loop(state));
}

// ── Restoring ───────────────────────────────────────────────────────────

/// The backup's settings that are Downtify's own, applied
/// (`_restore_settings`). Returns the sorted keys brought back.
async fn restore_settings(
    state: &AppState,
    principal: &Principal,
    headers: &HeaderMap,
    ip: &str,
    saved: &Value,
) -> ApiResult<Vec<String>> {
    let defaults = settings_service::default_settings();
    let mut payload = Map::new();
    if let Some(map) = saved.as_object() {
        for (key, value) in map {
            if defaults.contains_key(key.as_str()) {
                payload.insert(key.clone(), value.clone());
            }
        }
    }
    let mut keys: Vec<String> = payload.keys().cloned().collect();
    keys.sort();
    settings_routes::apply_update(state, principal, headers, ip, &Value::Object(payload)).await?;
    Ok(keys)
}

/// The options a restore writes after adding a watch (`WATCH_OPTIONS`).
fn watch_update(obj: &Map<String, Value>) -> WatchUpdate {
    let mut update = WatchUpdate::default();
    if let Some(value) = obj.get("enabled") {
        update.enabled = Some(settings_service::truthy(value));
    }
    if let Some(value) = obj.get("deezer_id") {
        update.deezer_id = Some(py_str(value));
    }
    if let Some(value) = obj.get("musicbrainz_id") {
        update.musicbrainz_id = Some(py_str(value));
    }
    if let Some(value) = obj.get("musicbrainz_kinds") {
        update.musicbrainz_kinds = Some(match value {
            Value::Null => None,
            other => Some(py_str(other)),
        });
    }
    update
}

/// Add the backup's watches this install doesn't have yet (`_restore_watches`).
/// Returns `(added, already there)`.
async fn restore_watches(state: &AppState, saved: &Value) -> Result<(usize, usize), String> {
    let Some(items) = saved.as_array() else {
        return Ok((0, 0));
    };
    let mut added = 0usize;
    let mut present = 0usize;
    for raw in items {
        let Some(obj) = raw.as_object() else {
            continue;
        };
        let key = text_of(obj.get("spotify_id"));
        let url = text_of(obj.get("url"));
        if key.is_empty() || url.is_empty() {
            continue;
        }
        let user_id = int_of(obj.get("user_id"));
        let found = state
            .monitor
            .get_by_spotify_id(&key, Some(user_id))
            .await
            .map_err(|err| err.to_string())?;
        if found.is_some() {
            present += 1;
            continue;
        }
        let name = match obj
            .get("name")
            .filter(|value| settings_service::truthy(value))
        {
            Some(value) => py_str(value),
            None => key.clone(),
        };
        let interval_minutes = match obj
            .get("interval_minutes")
            .filter(|value| settings_service::truthy(value))
        {
            Some(value) => int_of(Some(value)),
            None => 60,
        };
        let kind = match obj
            .get("kind")
            .filter(|value| settings_service::truthy(value))
        {
            Some(value) => py_str(value),
            None => KIND_PLAYLIST.to_string(),
        };
        let release_types = match obj.get("release_types") {
            Some(Value::Array(list)) => list.iter().map(py_str).collect::<Vec<_>>().join(","),
            other => text_of(other),
        };
        let release_types = if release_types.is_empty() {
            ALL_RELEASE_TYPES.to_string()
        } else {
            release_types
        };
        let new_only = obj.get("new_only").is_some_and(settings_service::truthy);
        let watch = state
            .monitor
            .add_playlist(
                &key,
                &name,
                &url,
                interval_minutes,
                &kind,
                &release_types,
                new_only,
                user_id,
            )
            .await
            .map_err(|err| err.to_string())?;
        let update = watch_update(obj);
        state
            .monitor
            .update_playlist(watch.id, &update)
            .await
            .map_err(|err| err.to_string())?;
        added += 1;
    }
    Ok((added, present))
}

/// Give the missing songs ids unique to this restore (`song.setdefault`, a
/// `backup:<12-char token>:<position>` id).
fn stamp_backup_ids(songs: &mut [Value], token: &str) {
    for (position, song) in songs.iter_mut().enumerate() {
        if let Some(map) = song.as_object_mut() {
            map.entry("song_id".to_string())
                .or_insert_with(|| Value::String(format!("backup:{token}:{position}")));
        }
    }
}

/// Queue the backup's songs whose file is missing (`_restore_songs`). Returns
/// `(missing, queued)`.
async fn restore_songs(
    state: &AppState,
    saved: &Value,
    user_id: i64,
) -> Result<(usize, usize), String> {
    let items: Vec<Value> = saved.as_array().cloned().unwrap_or_default();
    let ctx = library_context(state).await;
    let mut missing = tokio::task::spawn_blocking(move || {
        backup::missing_songs(&items, &|stored: &str| {
            resolve_library_file(stored, &ctx).is_some()
        })
    })
    .await
    .map_err(|err| err.to_string())?;
    if missing.is_empty() {
        return Ok((0, 0));
    }
    stamp_backup_ids(&mut missing, &hex(&random_bytes(6)));
    let (job_ids, jobs) = queue_batch(state, &mut missing, "backup", "", "", user_id);
    state.hub.send_all(&queue_reload_frame());
    state
        .queue
        .submit(jobs, false)
        .await
        .map_err(|err| err.to_string())?;
    let queued = if job_ids.is_empty() {
        missing.len()
    } else {
        job_ids.len()
    };
    Ok((missing.len(), queued))
}

/// Bring a backup back in (`_restore`).
async fn restore(
    state: &AppState,
    principal: &Principal,
    headers: &HeaderMap,
    ip: &str,
    params: &HashMap<String, String>,
    data: &Value,
) -> ApiResult<Value> {
    let mut result = Map::new();
    result.insert(
        "created_at".into(),
        data.get("created_at").cloned().unwrap_or(Value::Null),
    );
    result.insert("settings".into(), Value::Array(Vec::new()));
    result.insert("watches_added".into(), Value::from(0));
    result.insert("watches_present".into(), Value::from(0));
    result.insert("songs_checked".into(), Value::Bool(false));
    result.insert("songs_missing".into(), Value::from(0));
    result.insert("songs_queued".into(), Value::from(0));

    let empty = Value::Null;
    if flag(params, "settings") {
        let keys = restore_settings(
            state,
            principal,
            headers,
            ip,
            data.get("settings").unwrap_or(&empty),
        )
        .await?;
        result.insert("settings".into(), json!(keys));
    }
    if flag(params, "watches") {
        let (added, present) = restore_watches(state, data.get("watches").unwrap_or(&empty))
            .await
            .map_err(ApiError::Internal)?;
        result.insert("watches_added".into(), Value::from(added));
        result.insert("watches_present".into(), Value::from(present));
    }
    if flag(params, "songs") {
        let (missing, queued) = restore_songs(
            state,
            data.get("songs").unwrap_or(&empty),
            principal.user_id,
        )
        .await
        .map_err(ApiError::Internal)?;
        result.insert("songs_checked".into(), Value::Bool(true));
        result.insert("songs_missing".into(), Value::from(missing));
        result.insert("songs_queued".into(), Value::from(queued));
    }

    let mut detail = result.clone();
    detail.remove("settings");
    let created_at = text_of(data.get("created_at"));
    activity_service::log_activity(
        &state.stores,
        headers,
        Some(principal),
        ip,
        "backup_restored",
        &created_at,
        Some(Value::Object(detail)),
    )
    .await;
    let result = Value::Object(result);
    tracing::info!(result = %result, "Backup restored");
    Ok(result)
}

// ── Handlers ────────────────────────────────────────────────────────────

/// `GET /api/backups`: the schedule and the saved backups.
async fn backups_status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let dir = folder(&state);
    let saved = tokio::task::spawn_blocking(move || backup::list_backups(&dir))
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "interval_hours": interval(&state),
        "intervals": backup::INTERVALS,
        "keep": backup::KEEP,
        "running": lock_running(),
        "folder": folder(&state).to_string_lossy(),
        "last_error": last_error(),
        "backups": saved.iter().map(backup::BackupInfo::to_dict).collect::<Vec<_>>(),
    })))
}

/// `POST /api/backups`: back up now.
async fn backups_create(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    if lock_running() {
        return Err(ApiError::Conflict {
            detail: "A backup is running".to_string(),
            code: None,
        });
    }
    let info = back_up(&state, "manual").await.map_err(|err| {
        tracing::error!(error = %err, "Backup failed");
        ApiError::Internal("Backup failed".to_string())
    })?;
    Ok(Json(info.to_dict()))
}

/// `PUT /api/backups/schedule`: `{interval_hours}` (`0`: off).
async fn backups_schedule(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let hours = body.get("interval_hours").and_then(Value::as_i64);
    match hours {
        Some(hours) if backup::INTERVALS.contains(&hours) => {
            state
                .settings
                .set("backup_interval_hours", Value::from(hours));
        }
        _ => return Err(ApiError::BadRequest("Unknown interval".to_string())),
    }
    backups_status(State(state)).await
}

/// `POST /api/backups/restore`: restore an uploaded backup file.
async fn backups_restore_upload(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    // One byte past the cap is enough to tell "too large" from "within it".
    let raw = axum::body::to_bytes(request.into_body(), backup::MAX_UPLOAD_BYTES + 1)
        .await
        .map_err(|_| ApiError::PayloadTooLarge("Backup file too large".to_string()))?;
    if raw.is_empty() {
        return Err(ApiError::BadRequest("No backup file sent".to_string()));
    }
    if raw.len() > backup::MAX_UPLOAD_BYTES {
        return Err(ApiError::PayloadTooLarge(
            "Backup file too large".to_string(),
        ));
    }
    let data = tokio::task::spawn_blocking(move || backup::parse(&raw))
        .await
        .map_err(internal)?
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    let value = restore(&state, &principal, &headers, &ip, &params, &data).await?;
    Ok(Json(value))
}

/// `GET /api/backups/{name}`: download one backup file.
async fn backups_download(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> ApiResult<Response> {
    let Some(path) = backup::path_of(&folder(&state), &name) else {
        return Err(ApiError::NotFound("No such backup".to_string()));
    };
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bytes = tokio::fs::read(&path).await.map_err(internal)?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/gzip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(bytes))
        .map_err(internal)
}

/// `POST /api/backups/{name}/restore`: restore a saved backup.
async fn backups_restore_saved(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
    UrlPath(name): UrlPath<String>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let Some(path) = backup::path_of(&folder(&state), &name) else {
        return Err(ApiError::NotFound("No such backup".to_string()));
    };
    let data = tokio::task::spawn_blocking(move || backup::read(&path))
        .await
        .map_err(internal)?
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    let value = restore(&state, &principal, &headers, &ip, &params, &data).await?;
    Ok(Json(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};
    use downtify_monitor::KIND_ARTIST;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn make_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-backups-route-{tag}-{}-{:?}",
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
        state.track_index.ensure_schema().await.unwrap();
        (state, dir)
    }

    /// A signed-in administrator.
    fn principal() -> Principal {
        Principal {
            kind: crate::auth::PrincipalKind::Session,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 1,
            username: "u".into(),
            role: "admin".into(),
        }
    }

    /// Save a settings map over an empty file.
    fn save_settings(state: &AppState, value: Value) {
        let map = match value {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        state.settings.replace_all(map);
    }

    #[tokio::test]
    async fn a_backup_holds_settings_and_watches() {
        let (state, dir) = make_state("hold").await;
        let watch = state
            .monitor
            .add_playlist(
                "UCabc",
                "Band",
                "https://music.youtube.com/channel/UCabc",
                60,
                KIND_ARTIST,
                "album",
                true,
                0,
            )
            .await
            .unwrap();
        state
            .monitor
            .update_playlist(
                watch.id,
                &WatchUpdate {
                    deezer_id: Some("123".into()),
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        save_settings(&state, json!({ "backup_interval_hours": 24 }));

        let info = back_up(&state, "manual").await.unwrap();
        let data = backup::read(&folder(&state).join(&info.name)).unwrap();

        assert_eq!(data["settings"]["backup_interval_hours"], 24);
        let watch = &data["watches"][0];
        assert_eq!(watch["spotify_id"], "UCabc");
        assert_eq!(watch["kind"], KIND_ARTIST);
        assert_eq!(watch["new_only"], true);
        // The options set after adding survive too.
        assert_eq!(watch["deezer_id"], "123");
        assert_eq!(watch["enabled"], false);
        // No library files here, so no songs are saved.
        assert_eq!(data["songs"], json!([]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_fresh_install_gets_the_watches_back() {
        let (state, dir) = make_state("fresh-src").await;
        let watch = state
            .monitor
            .add_playlist(
                "UCabc",
                "Band",
                "https://music.youtube.com/channel/UCabc",
                60,
                KIND_ARTIST,
                "album",
                true,
                0,
            )
            .await
            .unwrap();
        state
            .monitor
            .update_playlist(
                watch.id,
                &WatchUpdate {
                    deezer_id: Some("123".into()),
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let saved = json!([state
            .monitor
            .get_playlist(watch.id)
            .await
            .unwrap()
            .unwrap()
            .to_dict()]);

        let (fresh, fresh_dir) = make_state("fresh-dst").await;
        assert_eq!(restore_watches(&fresh, &saved).await.unwrap(), (1, 0));
        // A second time, the watch is already there.
        assert_eq!(restore_watches(&fresh, &saved).await.unwrap(), (0, 1));

        let list = fresh.monitor.list_playlists(None).await.unwrap();
        let restored = &list[0];
        assert_eq!(restored.kind, KIND_ARTIST);
        assert_eq!(restored.release_types, "album");
        assert!(restored.new_only);
        assert_eq!(restored.deezer_id, "123");
        assert!(!restored.enabled);
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(fresh_dir);
    }

    #[test]
    fn only_the_missing_songs_are_stamped_for_a_restore() {
        let songs = json!([
            { "file": "Band/Album/Song.mp3", "title": "Song", "artists": ["Band"], "duration": 201.4 },
            { "file": "b.mp3", "title": "B", "artists": ["Band"] },
        ]);
        // Both files are gone: both are missing, and neither had an id.
        let mut missing = backup::missing_songs(songs.as_array().unwrap(), &|_stored| false);
        stamp_backup_ids(&mut missing, "abc123abc123");
        assert_eq!(missing.len(), 2);
        assert_eq!(missing[0]["name"], "Song");
        assert_eq!(missing[1]["name"], "B");
        assert_eq!(missing[0]["song_id"], "backup:abc123abc123:0");
        assert_eq!(missing[1]["song_id"], "backup:abc123abc123:1");

        // A song still on disk is left alone.
        let still = backup::missing_songs(songs.as_array().unwrap(), &|stored| stored == "b.mp3");
        assert_eq!(still.len(), 1);
        assert_eq!(still[0]["name"], "Song");

        // A spotify-backed song is already id'd, so `setdefault` keeps it.
        let with_id = json!([
            { "title": "Song", "spotify_id": "4uLU6hMCjMI75M1A2tKUQC" },
        ]);
        let mut kept = backup::missing_songs(with_id.as_array().unwrap(), &|_stored| false);
        stamp_backup_ids(&mut kept, "abc123abc123");
        assert_eq!(kept[0]["song_id"], "4uLU6hMCjMI75M1A2tKUQC");
    }

    #[tokio::test]
    async fn a_restore_with_every_flag_off_changes_nothing() {
        let (state, dir) = make_state("noop").await;
        let data = json!({
            "created_at": "2026-11-01T03:00:00+00:00",
            "settings": { "backup_interval_hours": 24 },
            "watches": [],
            "songs": [],
        });
        let params = HashMap::from([
            ("settings".to_string(), "0".to_string()),
            ("watches".to_string(), "0".to_string()),
            ("songs".to_string(), "0".to_string()),
        ]);
        let result = restore(&state, &principal(), &HeaderMap::new(), "", &params, &data)
            .await
            .unwrap();
        assert_eq!(result["settings"], json!([]));
        assert_eq!(result["watches_added"], 0);
        assert_eq!(result["songs_checked"], false);
        // Nothing was saved either.
        assert!(state.settings.get("backup_interval_hours").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_schedule_makes_a_backup_when_due() {
        let (state, dir) = make_state("due").await;
        save_settings(&state, json!({ "backup_interval_hours": 24 }));

        assert!(maybe_back_up(&state).await);
        // Just made: not due again.
        assert!(!maybe_back_up(&state).await);
        // Off: never due.
        save_settings(&state, json!({ "backup_interval_hours": 0 }));
        assert!(!maybe_back_up(&state).await);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unknown_interval_is_refused() {
        // 5 is not one of the schedule's intervals.
        assert!(!backup::INTERVALS.contains(&5));
        // The whole set is accepted.
        for hours in backup::INTERVALS {
            assert!(backup::INTERVALS.contains(&hours));
        }
        assert!(backup::INTERVALS.contains(&168));
    }

    #[test]
    fn a_flag_defaults_to_on_and_a_falsy_word_is_off() {
        let params = HashMap::from([
            ("settings".to_string(), "0".to_string()),
            ("watches".to_string(), "false".to_string()),
            ("songs".to_string(), String::new()),
        ]);
        assert!(!flag(&params, "settings"));
        assert!(!flag(&params, "watches"));
        assert!(!flag(&params, "songs"));
        // Absent: on.
        assert!(flag(&params, "keep"));
        // A truthy word: on.
        let on = HashMap::from([("settings".to_string(), "1".to_string())]);
        assert!(flag(&on, "settings"));
    }
}
