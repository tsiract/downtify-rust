//! HTTP routes: settings and the integration probes (`API-16`).
//!
//! Ports `downtify/web/routes/settings.py`:
//!
//! * `GET`/`DELETE /api/slskd/misses` — why downloads didn't come from slskd;
//! * `GET`/`POST`/`DELETE /api/cookies` and `POST /api/cookies/check` — the
//!   uploaded YouTube `cookies.txt` and its keep-alive;
//! * `GET /api/settings`, `POST /api/settings/update`;
//! * `GET /api/fs/dirs` — directory-name suggestions for the path fields;
//! * `POST /api/deemix|slskd|navidrome|proxy/test` — try a configuration as it
//!   stands in the form, without saving it.
//!
//! Every route answers admins only (the scope table in `downtify-core::scopes`
//! classifies all of them `Admin`), so the handlers never re-check the role:
//! the auth middleware already turned a non-admin away.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * `state.upgrade_runner.busy()` has no Rust counterpart — there is no
//!   library-upgrade runner yet, so the second half of Python's
//!   `_set_library_only` busy check is not modelled;
//! * `library_only.Policy`'s own in-flight counter (`external`/`_active`) is not
//!   modelled either (see `library_only`'s module doc);
//! * `state.downloader`'s settings threading (Python `settings.py:413-505`) is
//!   absent: the Rust [`DownloadRunner`](crate::downloader::DownloadRunner)
//!   reads [`Settings`](downtify_core::settings::Settings) live, so there is no
//!   mutable downloader object to update;
//! * the `state.download_semaphore` / `state.maintenance_semaphore` rebuilds and
//!   `maintenance_slots.refresh()` are handled inside
//!   [`SlotPool`](downtify_download::SlotPool), which rebuilds its pools when a
//!   slot setting changes;
//! * `invalidate_library_paths_cache`, `unmap_removed_extra_folders`,
//!   `normalize_lyrics_location` and `bind_lrc_resolver` have no Rust
//!   counterpart at this seam;
//! * Python merges `DEFAULT_SETTINGS` over the saved file at boot
//!   (`load_settings`); Rust's [`Settings::load`] reads the raw file, so the
//!   update route works over that raw map (falling back to the defaults when a
//!   key a cross-key read needs is absent);
//! * `DELETE /api/cookies`'s Python `OSError → 500` path has no Rust
//!   equivalent: [`CookiesStore::delete`] answers `bool`.

use axum::extract::{Extension, Query, Request, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use downtify_core::{backup, fs_suggest, memory};
use downtify_download::{disk_guard, slots};
use downtify_library::external::{MAX_EXTERNAL_FOLDERS, effective_external_library};
use downtify_library::music_video;
use downtify_sources::audio_formats::normalize_formats;
use downtify_sources::cookie_refresh::{self, LiveSession, NoopNotifier};
use downtify_sources::cookies::{CookiesStore, InvalidCookiesFile, MAX_COOKIES_BYTES};
use downtify_sources::deemix;
use downtify_sources::http::ProxyPolicy;
use downtify_sources::providers;
use downtify_sources::quality_ladder::normalize_ladder;
use downtify_sources::slskd::{SlskdClient, reset_slskd_parallelism};
use downtify_tagging::lyrics;

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::integration_check::{self, LiveProbe};
use crate::library_only;
use crate::navidrome;
use crate::navidrome_ratings;
use crate::routes::api_path;
use crate::settings_service;
use crate::state::AppState;

/// The message a request gets while `DOWNTIFY_COOKIES_FILE` owns the jar.
const LOCKED_DETAIL: &str = "Cookies are configured through the DOWNTIFY_COOKIES_FILE environment variable. Unset it to manage the file here.";

/// The settings and integration-probe routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/slskd/misses"),
            get(slskd_misses_summary).delete(slskd_misses_reset),
        )
        .route(
            &api_path("/cookies"),
            get(get_cookies).post(upload_cookies).delete(delete_cookies),
        )
        .route(&api_path("/cookies/check"), post(check_cookies))
        .route(&api_path("/settings"), get(get_settings))
        .route(&api_path("/settings/update"), post(update_settings))
        .route(&api_path("/fs/dirs"), get(suggest_fs_dirs))
        .route(&api_path("/deemix/test"), post(test_deemix))
        .route(&api_path("/slskd/test"), post(test_slskd))
        .route(&api_path("/navidrome/test"), post(test_navidrome))
        .route(&api_path("/proxy/test"), post(test_proxy))
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store or IO failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The body of a request as a JSON value (`{}` for anything that isn't one).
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

/// `str(value or '')` the way Python renders it.
fn str_or_empty(value: &Value) -> String {
    if truthy(value) {
        settings_service::value_str(value)
    } else {
        String::new()
    }
}

/// `str(value if value is not None else '')`.
fn str_or_none(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        _ => settings_service::value_str(value),
    }
}

/// `int(value)`, as Python coerces it, or `None`.
fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f.trunc() as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `maintenance_slots.clamp(value)`: whole number from 0 to `MAX_SLOTS`.
fn slot_count(value: &Value) -> usize {
    slots::clamp_maintenance_slots(py_int(value).unwrap_or(0).max(0) as usize)
}

/// `maintenance_slots.dedicated(settings)` off a plain map.
fn dedicated_slots(settings: &Map<String, Value>) -> usize {
    match settings.get(slots::SETTING) {
        Some(value) => slot_count(value),
        None => 0,
    }
}

/// The settings object a route answers with (`state.settings`).
fn settings_value(state: &AppState) -> Value {
    Value::Object(state.settings.all())
}

/// The cookie store, or the `503` the routes answer while it isn't built.
fn cookies_store(state: &AppState) -> ApiResult<&CookiesStore> {
    state
        .cookies_store
        .as_ref()
        .ok_or_else(|| ApiError::ServiceUnavailable("Cookie storage is not ready yet".into()))
}

// ── slskd misses ──────────────────────────────────────────────────────────

/// `GET /api/slskd/misses` — why downloads didn't come from slskd: counts per
/// reason, what was used instead, and the latest songs (`admins only`).
async fn slskd_misses_summary(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let summary = state
        .stores
        .slskd_misses
        .summary()
        .await
        .map_err(internal)?;
    Ok(Json(summary))
}

/// `DELETE /api/slskd/misses` — start the count over.
async fn slskd_misses_reset(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let removed = state.stores.slskd_misses.reset().await.map_err(internal)?;
    Ok(Json(json!({ "removed": removed })))
}

// ── cookies ───────────────────────────────────────────────────────────────

/// `GET /api/cookies` — the current cookie configuration for the settings UI.
///
/// `locked` means `DOWNTIFY_COOKIES_FILE` is set: that deployment manages its
/// own cookie file, so uploads and deletions are refused.
async fn get_cookies(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(cookies_store(&state)?.status()))
}

/// `POST /api/cookies` — store an uploaded Netscape `cookies.txt`, replacing
/// any previous one. The body is the raw file, not a multipart form.
async fn upload_cookies(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
    let store = cookies_store(&state)?;
    // Python checks the lock before reading the body (`upload_cookies_endpoint`).
    if store.is_locked() {
        return Err(ApiError::Conflict {
            detail: LOCKED_DETAIL.into(),
            code: None,
        });
    }
    let content = match axum::body::to_bytes(request.into_body(), MAX_COOKIES_BYTES + 1).await {
        Ok(bytes) => bytes,
        Err(_) => return Err(ApiError::PayloadTooLarge("File is too large".into())),
    };
    let status = apply_upload(store, &content)?;
    // Tell the settings page right away whether the new jar is signed in,
    // instead of waiting for the next keep-alive run (`cookie-check-after-upload`).
    let store_task = store.clone();
    tokio::spawn(async move {
        let mut session = LiveSession::new();
        cookie_refresh::refresh_cookies(&store_task, &mut session, &NoopNotifier).await;
    });
    Ok(Json(status))
}

/// The upload once the body is in hand: the size cap, the save and the
/// status the settings page is answered with, plus `warnings`
/// (`upload_cookies_endpoint`).
///
/// Kept apart from the handler so a test drives it without the post-save
/// keep-alive spawn (which signs in to YouTube).
fn apply_upload(store: &CookiesStore, content: &[u8]) -> ApiResult<Value> {
    if content.len() > MAX_COOKIES_BYTES {
        return Err(ApiError::PayloadTooLarge("File is too large".into()));
    }
    let warnings = store.save(content).map_err(save_failure)?;
    let mut status = store.status();
    if let Value::Object(map) = &mut status {
        map.insert("warnings".into(), json!(warnings));
    }
    Ok(status)
}

/// Map an [`InvalidCookiesFile`] onto the Python branches: a validation failure
/// is a `400`, an IO failure (tagged `__io__:`) a `500`.
fn save_failure(err: InvalidCookiesFile) -> ApiError {
    let message = err.message().to_string();
    match message.strip_prefix("__io__:") {
        Some(io) => internal(format!("Could not save the file: {io}")),
        None => ApiError::BadRequest(message),
    }
}

/// `POST /api/cookies/check` — run the cookie keep-alive now and report
/// whether YouTube still sees a signed-in account.
async fn check_cookies(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let store = cookies_store(&state)?;
    let mut session = LiveSession::new();
    cookie_refresh::refresh_cookies(store, &mut session, &NoopNotifier).await;
    Ok(Json(store.status()))
}

/// `DELETE /api/cookies` — remove the uploaded `cookies.txt`.
async fn delete_cookies(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let store = cookies_store(&state)?;
    if store.is_locked() {
        return Err(ApiError::Conflict {
            detail: LOCKED_DETAIL.into(),
            code: None,
        });
    }
    Ok(Json(apply_delete(store)))
}

/// The delete once the lock is clear: remove the file and answer the new status
/// with `deleted` (`delete_cookies_endpoint`).
///
/// Python's `OSError → 500` branch has no counterpart: [`CookiesStore::delete`]
/// answers `bool`.
fn apply_delete(store: &CookiesStore) -> Value {
    let deleted = store.delete();
    let mut status = store.status();
    if let Value::Object(map) = &mut status {
        map.insert("deleted".into(), Value::Bool(deleted));
    }
    status
}

// ── settings ──────────────────────────────────────────────────────────────

/// `GET /api/settings` — the persisted settings the SPA hydrates from.
async fn get_settings(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(settings_value(&state)))
}

/// `GET /api/fs/dirs?path=` — directory names that complete `path` as typed in
/// Settings.
async fn suggest_fs_dirs(Query(query): Query<PathQuery>) -> ApiResult<Json<Value>> {
    Ok(Json(
        json!({ "dirs": fs_suggest::suggest_directories(&query.path) }),
    ))
}

/// The `?path=` of `GET /api/fs/dirs`.
#[derive(Debug, Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

/// `POST /api/settings/update` — save the settings form, validating and
/// clamping each value the way `services/settings.py` does.
async fn update_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let payload = read_json(request).await;
    let value = apply_update(&state, &principal, &headers, &ip, &payload).await?;
    Ok(Json(value))
}

/// The body of `POST /api/settings/update`, split out so it can be exercised
/// without a socket.
pub(crate) async fn apply_update(
    state: &AppState,
    principal: &Principal,
    headers: &HeaderMap,
    ip: &str,
    payload: &Value,
) -> ApiResult<Value> {
    let previous = state.settings.all();
    let defaults = settings_service::default_settings();
    let mut current = previous.clone();
    let mut payload_map: Map<String, Value> = match payload {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };

    if payload.is_object() {
        let mut pending = previous.clone();
        for (key, value) in &payload_map {
            pending.insert(key.clone(), value.clone());
        }

        // Validated up front so a rejected save changes nothing.
        if payload_map.contains_key("memory_budget_gb") {
            validate(memory::parse_budget_gb(&payload_map["memory_budget_gb"]))?;
        }
        if let Some(Value::Object(slskd)) = payload_map.get("slskd")
            && let Some(ladder) = slskd.get("ladder")
            && truthy(ladder)
        {
            if !ladder.is_object() {
                return Err(ApiError::BadRequest(
                    "The quality ladder must be an object.".into(),
                ));
            }
            normalize_ladder(ladder).map_err(ApiError::BadRequest)?;
        }
        let slskd_cfg = settings_service::effective_slskd_settings(&pending);
        let navidrome_cfg = navidrome::effective_settings(&pending);
        let deemix_cfg = settings_service::effective_deemix_settings(&pending);
        if deemix_cfg.get("enabled").is_some_and(truthy) {
            deemix::validate_settings(&deemix_cfg).map_err(|err| internal_as_bad_request(&err))?;
            let mut external = effective_external_library(&pending);
            let folder = deemix_cfg
                .get("source_dir")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !external.folders.contains(&folder) {
                if external.folders.len() >= MAX_EXTERNAL_FOLDERS {
                    return Err(ApiError::BadRequest("Too many library folders".into()));
                }
                external.folders.push(folder);
            }
            let mut block = Map::new();
            block.insert("folders".into(), json!(external.folders));
            if let Some(primary) = external.primary_folder {
                block.insert("primary_folder".into(), Value::String(primary));
            }
            payload_map.insert("external_library".into(), Value::Object(block));
        }
        let slskd_arg = if payload_map.contains_key("slskd") {
            slskd_cfg.clone()
        } else {
            json!({})
        };
        let navidrome_arg = if payload_map.contains_key("navidrome") {
            navidrome_cfg.clone()
        } else {
            json!({})
        };
        settings_service::validate_integration_settings(&slskd_arg, &navidrome_arg)
            .map_err(ApiError::BadRequest)?;
        if let Some(value) = payload_map.get("library_only") {
            let _ = library_only::validated_enable(
                &state.settings,
                value,
                state.downloads.any_running(),
            )?;
        }

        for (key, raw_value) in &payload_map {
            if !defaults.contains_key(key.as_str()) {
                continue;
            }
            let value = match key.as_str() {
                "max_parallel_downloads" => {
                    json!(settings_service::clamp_parallel_downloads(raw_value))
                }
                "maintenance_download_slots" => json!(slot_count(raw_value) as i64),
                "min_free_space_gb" => {
                    json!(disk_guard::min_free_gb_value(
                        &json!({ "min_free_space_gb": raw_value })
                    ))
                }
                "memory_budget_gb" => memory::parse_budget_gb(raw_value).unwrap_or(Value::Null),
                "download_retry_budget_minutes" => {
                    json!(settings_service::clamp_retry_budget(raw_value))
                }
                "download_delay_seconds" | "external_sync_delay_seconds" => {
                    json!(settings_service::clamp_download_delay(raw_value))
                }
                "max_track_duration_seconds" => {
                    json!(settings_service::clamp_track_duration(raw_value))
                }
                "cover_resolution" => {
                    json!(settings_service::clamp_cover_resolution(raw_value))
                }
                "cover_min_resolution" => {
                    json!(settings_service::clamp_cover_min_resolution(raw_value))
                }
                "backup_interval_hours" => json!(backup::clamp_interval(raw_value)),
                "artist_watch_musicbrainz_kinds" => {
                    json!(settings_service::default_musicbrainz_kinds(
                        raw_value,
                        current.get("artist_watch_musicbrainz_kinds"),
                    ))
                }
                "cover_largest"
                | "overwrite_keep_better"
                | "match_folder_case"
                | "write_replaygain"
                | "verify_downloaded_audio"
                | "keep_youtube_original"
                | "artist_watch_deezer"
                | "artist_watch_musicbrainz"
                | "artist_watch_complete_albums"
                | "aurral_enabled"
                | "subsonic_enabled"
                | "subsonic_online_search"
                | "per_user_library"
                | "user_folders"
                | "discover_navidrome_plays" => Value::Bool(raw_value == &Value::Bool(true)),
                "ui_language" => {
                    // Not a language code: the saved one stays.
                    let cleaned = settings_service::clean_ui_language(raw_value);
                    if cleaned.is_empty() {
                        current.get("ui_language").cloned().unwrap_or(json!(""))
                    } else {
                        Value::String(cleaned)
                    }
                }
                "slskd" => {
                    // The parallel limit is derived from max_parallel_downloads,
                    // not stored with slskd's own options.
                    let mut block = slskd_cfg.as_object().cloned().unwrap_or_default();
                    block.remove("max_parallel_downloads");
                    Value::Object(block)
                }
                "navidrome" => navidrome_cfg.clone(),
                "avoid_formats" => {
                    let exclude = exclude_format(&payload_map, &current);
                    json!(normalize_formats(raw_value, &[exclude]))
                }
                "navidrome_ratings" => navidrome_ratings::effective_settings(raw_value),
                "deemix" => deemix_cfg.clone(),
                "external_library" => {
                    let raw = if raw_value.is_object() {
                        raw_value.clone()
                    } else {
                        json!({})
                    };
                    let mut block = Map::new();
                    block.insert("external_library".into(), raw);
                    settings_service::external_library_value(&block)
                }
                "lyrics_lrc_beside" => Value::Bool(lyrics::coerce_bool(Some(raw_value), true)),
                "download_music_videos" | "music_video_lyric_videos" => {
                    Value::Bool(raw_value == &Value::Bool(true))
                }
                "music_video_artists" => json!(music_video::clean_artists(Some(raw_value))),
                "music_video_name" => {
                    json!(music_video::clean_template(Some(&str_or_empty(raw_value))))
                }
                "music_video_format" => {
                    json!(music_video::clean_format(Some(&str_or_empty(raw_value))))
                }
                "music_video_quality" => {
                    json!(music_video::clean_quality(Some(&str_or_none(raw_value))))
                }
                "music_video_shared" => json!(music_video::clean_shared(raw_value.as_str())),
                "lyrics_lrc_dir" => Value::String(str_or_empty(raw_value).trim().to_string()),
                _ => raw_value.clone(),
            };
            current.insert(key.clone(), value);
        }

        if ["audio_providers", "slskd", "deemix"]
            .iter()
            .any(|key| payload_map.contains_key(*key))
        {
            let providers_now = settings_service::effective_audio_providers(&current);
            if providers_now != settings_service::effective_audio_providers(&previous) {
                // Other sources may have what failed: every failing watch song
                // is tried on its next check.
                state.backoff.start_over(chrono::Utc::now());
            }
            current.insert("audio_providers".into(), json!(providers_now));
        }
        if payload_map.contains_key("format") {
            // The Downloads format can't be one to avoid.
            let exclude = current
                .get("format")
                .map(settings_service::value_str)
                .unwrap_or_else(|| "mp3".to_string());
            let avoid = current.get("avoid_formats").cloned().unwrap_or(Value::Null);
            current.insert(
                "avoid_formats".into(),
                json!(normalize_formats(&avoid, &[exclude])),
            );
        }

        // A new pool: downloads already running keep the slot they hold in the
        // old one (`SlotPool` rebuilds itself off the live settings).
        if payload_map.contains_key("max_parallel_downloads") {
            let before_parallel = settings_service::clamp_parallel_downloads(
                &previous
                    .get("max_parallel_downloads")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            let after_parallel = current
                .get("max_parallel_downloads")
                .and_then(Value::as_i64)
                .unwrap_or(before_parallel);
            if after_parallel != before_parallel {
                reset_slskd_parallelism(&settings_service::effective_slskd_settings(&current));
            }
        }
        if payload_map.contains_key("maintenance_download_slots")
            && dedicated_slots(&current) != dedicated_slots(&previous)
        {
            reset_slskd_parallelism(&settings_service::effective_slskd_settings(&current));
        }
        if payload_map.contains_key("cover_resolution") {
            providers::set_cover_resolution(
                current
                    .get("cover_resolution")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            );
        }
        if payload_map.contains_key("cover_min_resolution") {
            providers::set_cover_minimum(
                current
                    .get("cover_min_resolution")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            );
        }
    }

    // Names only: values may be passwords and API keys. The page telling the
    // server its language isn't somebody changing settings.
    let mut changed: Vec<String> = current
        .iter()
        .filter(|(key, value)| key.as_str() != "ui_language" && Some(*value) != previous.get(*key))
        .map(|(key, _)| key.clone())
        .collect();
    changed.sort();

    let before_library_only = previous
        .get("library_only")
        .cloned()
        .unwrap_or(Value::Bool(false));
    let after_library_only = current
        .get("library_only")
        .cloned()
        .unwrap_or(Value::Bool(false));

    state.settings.replace_all(current.clone());

    if !changed.is_empty() {
        activity_service::log_activity(
            &state.stores,
            headers,
            Some(principal),
            ip,
            "settings_changed",
            &changed.join(", "),
            Some(json!({ "keys": changed })),
        )
        .await;
    }
    if current != previous && before_library_only != after_library_only {
        state.hub.send_all(&json!({
            "type": "music_policy_changed",
            "library_only": library_only::enabled(&state.settings),
        }));
    }
    Ok(settings_value(state))
}

/// `payload.get('format') or state.settings['format']`, the format the "avoid"
/// list is normalized against.
fn exclude_format(payload: &Map<String, Value>, current: &Map<String, Value>) -> String {
    match payload.get("format") {
        Some(value) if truthy(value) => settings_service::value_str(value),
        _ => current
            .get("format")
            .map(settings_service::value_str)
            .unwrap_or_else(|| "mp3".to_string()),
    }
}

/// A `Result` whose error carries a user-facing message, as a `400`.
fn validate(result: Result<Value, String>) -> Result<(), ApiError> {
    result.map(|_| ()).map_err(ApiError::BadRequest)
}

/// A provider error's message as a `400` (`raise HTTPException(400, str(exc))`).
fn internal_as_bad_request(err: &impl std::fmt::Display) -> ApiError {
    ApiError::BadRequest(err.to_string())
}

// ── integration probes ────────────────────────────────────────────────────

/// `POST /api/deemix/test` — test the unsaved Deemix form without adding any
/// queue item.
async fn test_deemix(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
    let payload = read_json(request).await;
    let raw = if truthy(&payload) {
        payload
    } else {
        state.settings.get("deemix").unwrap_or(Value::Null)
    };
    let cfg = deemix::normalize_settings(&raw);
    match deemix::check_deemix(&cfg).await {
        Ok(answer) => Ok(Json(answer)),
        Err(err) => Err(internal(err)),
    }
}

/// `POST /api/slskd/test` — try a slskd configuration without saving it.
///
/// A failed test is a normal answer, not an error:
/// `{ok, server, checks: [{id, status, code, detail}]}`.
async fn test_slskd(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
    let payload = read_json(request).await;
    let saved = state.settings.get("slskd");
    let body = if truthy(&payload) {
        payload
    } else {
        as_object_or_empty(saved)
    };
    let mut merged = state.settings.all();
    merged.insert("slskd".into(), body);
    let cfg = settings_service::effective_slskd_settings(&merged);
    let remote_dirs = SlskdClient::new(&cfg).remote_download_directories().await;
    let answer = integration_check::check_slskd(&cfg, &LiveProbe::new(), &remote_dirs).await;
    Ok(Json(answer))
}

/// `POST /api/navidrome/test` — try a Navidrome configuration without saving it.
async fn test_navidrome(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
    let payload = read_json(request).await;
    let saved = state.settings.get("navidrome");
    let body = if truthy(&payload) {
        payload
    } else {
        as_object_or_empty(saved)
    };
    let mut merged = state.settings.all();
    merged.insert("navidrome".into(), body);
    let cfg = navidrome::effective_settings(&merged);
    let answer = integration_check::check_navidrome(&cfg, &LiveProbe::new()).await;
    Ok(Json(answer))
}

/// `POST /api/proxy/test` — check the outbound proxy without exposing its
/// egress IP.
async fn test_proxy() -> ApiResult<Json<Value>> {
    let policy = ProxyPolicy::from_env();
    let answer = integration_check::check_outbound_proxy(&policy, &LiveProbe::new()).await;
    Ok(Json(answer))
}

/// The saved block as an object, or `{}` (Python `saved if isinstance(saved,
/// dict) else {}`).
fn as_object_or_empty(saved: Option<Value>) -> Value {
    match saved {
        Some(value @ Value::Object(_)) => value,
        _ => json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-settings-route-{tag}-{}-{:?}",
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
        (state, dir)
    }

    fn admin() -> Principal {
        Principal {
            kind: PrincipalKind::Session,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 1,
            username: "admin".into(),
            role: crate::auth::ROLE_ADMIN.into(),
        }
    }

    async fn update(state: &AppState, payload: Value) -> ApiResult<Value> {
        let headers = HeaderMap::new();
        apply_update(state, &admin(), &headers, "127.0.0.1", &payload).await
    }

    #[test]
    fn slot_count_matches_the_python_clamp() {
        assert_eq!(slot_count(&json!(3)), 3);
        assert_eq!(slot_count(&json!(99)), 8);
        assert_eq!(slot_count(&json!(-5)), 0);
        assert_eq!(slot_count(&json!("4")), 4);
        assert_eq!(slot_count(&json!(3.9)), 3);
        assert_eq!(slot_count(&json!("nope")), 0);
        assert_eq!(slot_count(&Value::Null), 0);
    }

    #[test]
    fn string_coercions_follow_python() {
        assert_eq!(str_or_empty(&json!(" x ")), " x ");
        assert_eq!(str_or_empty(&json!(0)), "");
        assert_eq!(str_or_empty(&json!(42)), "42");
        assert_eq!(str_or_none(&json!(0)), "0");
        assert_eq!(str_or_none(&Value::Null), "");
    }

    // ── /api/cookies (`tests/test_cookies_store.py`) ────────────────────────

    /// A Netscape cookies.txt body (`VALID_COOKIES`).
    fn cookie_bytes() -> Vec<u8> {
        b"# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t1800000000\tSID\tvalue\n"
            .to_vec()
    }

    #[tokio::test]
    async fn cookie_upload_then_delete_round_trip() {
        // Mirrors `test_endpoint_upload_and_delete_round_trip`.
        let (state, dir) = state("cookies-round-trip").await;
        let store = cookies_store(&state).unwrap().clone();

        let uploaded = apply_upload(&store, &cookie_bytes()).unwrap();
        assert_eq!(uploaded["configured"], json!(true));
        assert_eq!(uploaded["warnings"], json!([]));
        assert_eq!(store.status()["source"], json!("upload"));

        let deleted = apply_delete(&store);
        assert_eq!(deleted["deleted"], json!(true));
        assert_eq!(deleted["configured"], json!(false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cookie_upload_rejects_an_invalid_file() {
        // Mirrors `test_endpoint_rejects_invalid_upload`, a `400`.
        let (state, dir) = state("cookies-invalid").await;
        let store = cookies_store(&state).unwrap().clone();
        let error = apply_upload(&store, b"nope").unwrap_err();
        assert!(matches!(error, ApiError::BadRequest(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cookie_upload_reports_the_warnings() {
        // Mirrors `test_endpoint_reports_warnings_from_upload`.
        let (state, dir) = state("cookies-warnings").await;
        let store = cookies_store(&state).unwrap().clone();
        let content = b".example.com\tTRUE\t/\tTRUE\t1800000000\tSID\tvalue\n";
        let result = apply_upload(&store, content).unwrap();
        assert_eq!(result["configured"], json!(true));
        assert_eq!(result["warnings"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cookie_upload_refuses_an_oversized_body() {
        // The size cap the handler enforces, answered `413`.
        let (state, dir) = state("cookies-large").await;
        let store = cookies_store(&state).unwrap().clone();
        let oversized = vec![b'x'; MAX_COOKIES_BYTES + 1];
        let error = apply_upload(&store, &oversized).unwrap_err();
        assert!(matches!(error, ApiError::PayloadTooLarge(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_simple_save_persists_and_returns() {
        let (state, dir) = state("save").await;
        let result = update(
            &state,
            json!({ "format": "flac", "mini_player_enabled": false }),
        )
        .await
        .unwrap();
        assert_eq!(result.get("format"), Some(&json!("flac")));
        assert_eq!(state.settings.get("format"), Some(json!("flac")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn avoid_formats_keeps_known_formats_only() {
        // Mirror of `test_avoid_formats.py::test_the_setting_is_saved_as_
        // known_formats_only`: case folded onto `FORMATS`, unknowns dropped.
        let (state, dir) = state("avoid-known").await;
        let result = update(&state, json!({ "avoid_formats": ["FLAC", "aif", "junk"] }))
            .await
            .unwrap();
        assert_eq!(result.get("avoid_formats"), Some(&json!(["flac", "aiff"])));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn avoid_formats_drops_the_chosen_format() {
        // Mirror of `test_avoid_formats.py::test_the_downloads_format_cannot_
        // be_avoided`: the Downloads format is left out. `mp3` is never a
        // `FORMATS` member, so the case uses two avoidable lossless formats.
        let (state, dir) = state("avoid").await;
        let result = update(
            &state,
            json!({ "format": "flac", "avoid_formats": ["flac", "wav"] }),
        )
        .await
        .unwrap();
        assert_eq!(result.get("avoid_formats"), Some(&json!(["wav"])));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn switching_the_downloads_format_takes_it_off_the_list() {
        // Mirror of `test_avoid_formats.py::test_switching_the_downloads_
        // format_takes_it_off_the_list`.
        let (state, dir) = state("avoid-switch").await;
        update(&state, json!({ "avoid_formats": ["flac", "opus"] }))
            .await
            .unwrap();
        let result = update(&state, json!({ "format": "opus" })).await.unwrap();
        assert_eq!(result.get("avoid_formats"), Some(&json!(["flac"])));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_junk_language_keeps_the_saved_one() {
        let (state, dir) = state("lang").await;
        state.settings.set("ui_language", json!("en"));
        let result = update(&state, json!({ "ui_language": "english" }))
            .await
            .unwrap();
        assert_eq!(result.get("ui_language"), Some(&json!("en")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_invalid_memory_budget_is_refused() {
        let (state, dir) = state("memory").await;
        let err = update(&state, json!({ "memory_budget_gb": "abc" }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m == "Memory budget must be a number")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_non_object_ladder_is_refused() {
        let (state, dir) = state("ladder").await;
        let err = update(&state, json!({ "slskd": { "ladder": "nope" } }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m == "The quality ladder must be an object.")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn enabling_slskd_without_a_key_is_refused() {
        let (state, dir) = state("slskd").await;
        let err = update(&state, json!({ "slskd": { "enabled": true } }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m == "slskd base URL is required when enabled")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn library_only_round_trips_over_the_hub() {
        let (state, dir) = state("library-only").await;
        let result = update(&state, json!({ "library_only": true }))
            .await
            .unwrap();
        assert_eq!(result.get("library_only"), Some(&json!(true)));
        assert!(library_only::enabled(&state.settings));
        let _ = std::fs::remove_dir_all(dir);
    }
}
