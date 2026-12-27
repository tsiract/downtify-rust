//! Queue routes: read, clear, pause and resume the download queue (`API-06`,
//! `RG-STEP-08`).
//!
//! Ports `downtify/web/routes/queue.py` on top of the in-memory [`JobRegistry`]
//! (`state.download_jobs`), the persistent queue and the monitor's failure
//! history:
//!
//! * `GET /api/queue` — every row an admin may see, the caller's own (plus
//!   shared rows) otherwise, each with its 1-based `position` among the still
//!   waiting jobs;
//! * `GET /api/queue/missing` — the watches' failing songs and the saved failed
//!   queue jobs, merged by [`still_missing`] (a song some watch holds a file
//!   for is left out; one queued again reads `retrying`);
//! * `DELETE /api/queue` — an admin clears every row and the saved lists, a user
//!   only their visible rows;
//! * `DELETE /api/queue/completed` and `DELETE /api/queue/item` — drop finished
//!   rows, or one named song;
//! * `GET /api/queue/state` — the switch's status plus `monitors_paused`, the
//!   `global_pause_supported` flag and whether the caller may `can_control` it;
//! * `POST /api/queue/pause|resume` — the admin's switch, announced to every
//!   open page as the `queue_state` WebSocket frame.
//!
//! Deferred with their own capabilities, and noted here so nothing looks
//! missing: the Focus / disk-guard pause owners (`admin_took_over`,
//! `focus.keep_paused_after` — Focus is not ported), and the `per-slice`
//! position split beyond the visible rows a non-admin already gets.

use crate::routes::api_path;
use std::collections::HashMap;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Query, State};
use axum::routing::{delete, get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_db::FailedJob;
use downtify_download::pause::QueueStatus;
use downtify_download::progress::{STATUS_DOWNLOADING, STATUS_QUEUED};
use downtify_download::still_missing::{MissingFailure, still_missing};
use downtify_monitor::{KIND_PODCAST, WatchFailure};

use crate::auth::{Principal, PrincipalKind};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// The queue routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/queue"), get(get_queue).delete(clear_queue))
        .route(&api_path("/queue/missing"), get(queue_still_missing))
        .route(&api_path("/queue/state"), get(get_queue_state))
        .route(&api_path("/queue/pause"), post(pause_queue))
        .route(&api_path("/queue/resume"), post(resume_queue))
        .route(&api_path("/queue/completed"), delete(clear_completed_queue))
        .route(&api_path("/queue/item"), delete(remove_queue_item))
}

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The switch's status as the flat object the SPA reads (`queue_pause.status()`).
fn status_value(status: &QueueStatus) -> Value {
    json!({
        "paused": status.paused,
        "focus": status.focus,
        "state": status.state.as_str(),
        "active": status.active,
        "memory": status.memory.as_str(),
    })
}

/// The queue's status with a Library upgrade still finishing its track counted
/// as a further active one while the queue is paused (`global_queue_status`).
fn queue_status(state: &AppState) -> Value {
    let status = state.queue.status();
    let mut value = status_value(&status);
    if status.paused
        && state
            .upgrade_runner
            .as_ref()
            .is_some_and(|runner| runner.busy())
        && let Some(map) = value.as_object_mut()
    {
        if let Some(active) = map.get("active").and_then(Value::as_i64) {
            map.insert("active".into(), Value::from(active + 1));
        }
        map.insert("state".into(), Value::from("pausing"));
    }
    value
}

/// `GET /api/queue` — the queue: everyone's for an admin, one's own otherwise.
async fn get_queue(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let rows = state
        .downloads
        .visible(principal.is_admin(), principal.user_id);
    let mut position: i64 = 0;
    let mut out: Vec<Value> = Vec::with_capacity(rows.len());
    for mut row in rows {
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        let place = if status == STATUS_QUEUED || status == STATUS_DOWNLOADING {
            position += 1;
            Value::from(position)
        } else {
            Value::Null
        };
        if let Some(map) = row.as_object_mut() {
            map.insert("position".into(), place);
        }
        out.push(row);
    }
    Ok(Json(Value::Array(out)))
}

/// `GET /api/queue/missing` — every song that failed and hasn't come in since.
async fn queue_still_missing(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let admin = principal.is_admin();
    let user_id = principal.user_id;

    // The watches the asker may see, without podcast watches (`watches`).
    let watches_scope = if admin { None } else { Some(user_id) };
    let watches_list = state
        .monitor
        .list_playlists(watches_scope)
        .await
        .map_err(internal)?;
    let mut watches: HashMap<i64, Value> = HashMap::new();
    for watch in &watches_list {
        if watch.kind == KIND_PODCAST {
            continue;
        }
        watches.insert(
            watch.id,
            json!({ "id": watch.id, "name": watch.name, "kind": watch.kind }),
        );
    }
    let watch_ids: Vec<i64> = watches.keys().copied().collect();
    let watch_rows: Vec<WatchFailure> = state
        .monitor
        .history()
        .all_failures(Some(&watch_ids))
        .await
        .map_err(internal)?;

    // The saved failed queue jobs the asker may see.
    let failed: Vec<FailedJob> = state.queue.failed().await.map_err(internal)?;
    let queue_rows: Vec<FailedJob> = failed
        .into_iter()
        .filter(|row| admin || (user_id != 0 && row.user_ids.contains(&user_id)))
        .collect();

    // Which of those failed songs are queued or downloading again right now.
    let song_ids: Vec<String> = queue_rows.iter().map(|row| row.song_id.clone()).collect();
    let running = state.downloads.running_among(&song_ids);

    // Which of them some watch already holds a file for (they aren't missing).
    let mut ids: Vec<String> = watch_rows.iter().map(|row| row.track_id.clone()).collect();
    ids.extend(song_ids);
    let downloaded = state
        .monitor
        .history()
        .downloaded_track_ids(&ids)
        .await
        .map_err(internal)?;

    let watch_failures: Vec<MissingFailure> = watch_rows.iter().map(to_watch_failure).collect();
    let queue_failures: Vec<MissingFailure> = queue_rows.iter().map(to_queue_failure).collect();
    let songs = still_missing(
        &watch_failures,
        &watches,
        &queue_failures,
        &downloaded,
        &running,
    );
    let total = songs.len();
    Ok(Json(json!({ "songs": songs, "total": total })))
}

/// One `watch_failures` row as the merge's plain shape.
fn to_watch_failure(row: &WatchFailure) -> MissingFailure {
    MissingFailure {
        song_id: row.track_id.clone(),
        name: row.name.clone(),
        artists: row.artists.clone(),
        error: row.error.clone(),
        attempts: row.attempts,
        first_failed_at: row.first_failed_at.clone(),
        last_failed_at: row.last_failed_at.clone(),
        playlist_id: row.playlist_id,
        song: None,
    }
}

/// One saved failed queue job as the merge's plain shape (a queue failure is
/// `saw`n once, with its message and its `failed_at`).
fn to_queue_failure(row: &FailedJob) -> MissingFailure {
    MissingFailure {
        song_id: row.song_id.clone(),
        error: row.message.clone(),
        first_failed_at: row.failed_at.clone(),
        last_failed_at: row.failed_at.clone(),
        attempts: 1,
        song: Some(row.song.clone()),
        ..Default::default()
    }
}

/// `DELETE /api/queue` — clear the queue.
async fn clear_queue(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    if principal.is_admin() {
        state.downloads.clear_all();
        state.queue.clear().await.map_err(internal)?;
        state.queue.clear_failed().await.map_err(internal)?;
    } else {
        let removed = state.downloads.take_visible(false, principal.user_id);
        state.queue.forget(&removed).await.map_err(internal)?;
        state
            .queue
            .forget_failed(&removed)
            .await
            .map_err(internal)?;
    }
    Ok(Json(json!({ "cleared": true })))
}

/// `DELETE /api/queue/completed` — drop the finished rows.
async fn clear_completed_queue(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let removed = state
        .downloads
        .take_completed(principal.is_admin(), principal.user_id);
    Ok(Json(json!({ "removed": removed })))
}

/// `?song_id=` — the queue row to drop.
#[derive(Debug, Deserialize)]
struct ItemQuery {
    song_id: String,
}

/// `DELETE /api/queue/item?song_id=…` — drop one row.
async fn remove_queue_item(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    query: Query<ItemQuery>,
) -> ApiResult<Json<Value>> {
    let song_id = query.song_id.trim().to_string();
    let removed = state
        .downloads
        .remove(&song_id, principal.is_admin(), principal.user_id);
    if removed {
        state
            .queue
            .forget(std::slice::from_ref(&song_id))
            .await
            .map_err(internal)?;
        state
            .queue
            .forget_failed(std::slice::from_ref(&song_id))
            .await
            .map_err(internal)?;
    }
    Ok(Json(json!({ "removed": removed })))
}

/// `GET /api/queue/state` — whether the queue is paused, and who may change it.
async fn get_queue_state(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let mut value = queue_status(&state);
    if let Some(map) = value.as_object_mut() {
        map.insert(
            "monitors_paused".into(),
            Value::Bool(state.queue.pause_switch().blocked()),
        );
        map.insert("global_pause_supported".into(), Value::Bool(true));
        map.insert(
            "can_control".into(),
            Value::Bool(principal.is_admin() && principal.kind != PrincipalKind::Device),
        );
    }
    Ok(Json(value))
}

/// `POST /api/queue/pause` — start no new download until resumed. Focus stays
/// on, and downloads stay paused after it (`queue.py:pause_queue`).
async fn pause_queue(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    // An admin is deciding by hand: no feature lifts this pause later.
    crate::downloads_service::admin_took_over(&state);
    // Focus keeps downloads paused once it ends.
    crate::maintenance::focus::focus().keep_paused_after();
    state.queue.pause().await.map_err(internal)?;
    // Pausing also pauses a running Library upgrade (`set_queue_paused`).
    if let Some(runner) = &state.upgrade_runner
        && runner.busy()
    {
        let _ = runner.pause().await;
    }
    crate::announce_queue_state(&state);
    Ok(Json(queue_status(&state)))
}

/// `POST /api/queue/resume` — carry on with the waiting jobs. Focus holds them
/// too, so this also turns it off (`queue.py:resume_queue`).
async fn resume_queue(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    crate::downloads_service::admin_took_over(&state);
    let focus = crate::maintenance::focus::focus();
    // At once: a pause pressed while this waits for Focus must win.
    focus.resume_downloads(&state);
    focus
        .turn_off(&state, &state.stores.queue, "downloads_resumed")
        .await;
    // `queue_pause_changed`: save the switch as it is now and tell everyone.
    crate::downloads_service::save_pause(&state, &state.stores.queue).await;
    crate::announce_queue_state(&state);
    Ok(Json(queue_status(&state)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_download::pause::{MemoryLevel, QueueState};

    #[test]
    fn the_status_value_is_the_flat_switch_object() {
        let status = QueueStatus {
            paused: true,
            focus: false,
            state: QueueState::Pausing,
            active: 2,
            memory: MemoryLevel::Careful,
        };
        assert_eq!(
            status_value(&status),
            json!({
                "paused": true,
                "focus": false,
                "state": "pausing",
                "active": 2,
                "memory": "careful",
            })
        );
    }

    #[test]
    fn a_watch_failure_converts_to_the_merge_shape() {
        let row = WatchFailure {
            playlist_id: 7,
            track_id: "t1".into(),
            name: "Song".into(),
            artists: "Artist".into(),
            error: "no match".into(),
            attempts: 3,
            first_failed_at: "2026-01-01T00:00:00Z".into(),
            last_failed_at: "2026-01-02T00:00:00Z".into(),
        };
        let failure = to_watch_failure(&row);
        assert_eq!(failure.song_id, "t1");
        assert_eq!(failure.attempts, 3);
        assert_eq!(failure.playlist_id, 7);
        assert!(
            failure.song.is_none(),
            "a watch's song is tried again by checking the watch"
        );
    }

    #[test]
    fn a_saved_queue_failure_converts_to_the_merge_shape() {
        let row = FailedJob {
            song_id: "q1".into(),
            song: json!({ "name": "Other", "artists": ["Band"] }),
            options: json!({}),
            user_ids: vec![1],
            message: "yt-dlp failed".into(),
            failed_at: "2026-03-01T00:00:00Z".into(),
        };
        let failure = to_queue_failure(&row);
        assert_eq!(failure.song_id, "q1");
        assert_eq!(failure.error, "yt-dlp failed");
        // A queue failure is `saw`n with `failed_at` as both ends, once.
        assert_eq!(failure.first_failed_at, "2026-03-01T00:00:00Z");
        assert_eq!(failure.last_failed_at, "2026-03-01T00:00:00Z");
        assert_eq!(failure.attempts, 1);
        assert!(
            failure.song.is_some(),
            "a queue job carries its song so Retry can run it"
        );
    }
}
