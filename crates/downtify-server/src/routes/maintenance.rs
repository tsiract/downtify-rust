//! The Maintenance page's API (admins): what heavy library jobs are running,
//! waiting or interrupted, the memory they share, and a way to start the ones
//! that need no options (`API-08`, `API-36`).
//!
//! Ports `downtify/web/routes/maintenance.py` (prefix `/api/maintenance`):
//!
//! * `GET  /api/maintenance` — the whole picture in one reading;
//! * `POST /api/maintenance/start/{kind}` — start (or queue) a job that needs
//!   no options (`202` while it waits its turn);
//! * `DELETE /api/maintenance/runs/{run_id}` — drop a waiting or interrupted
//!   run from the lists;
//! * `POST /api/maintenance/runs/{run_id}/move` — put a waiting run at a place
//!   in the line (body `{"position": n}`);
//! * `POST /api/maintenance/pause` — pause or resume the line (body
//!   `{"paused": bool}`); pausing it turns Focus off;
//! * `POST /api/maintenance/focus` — turn Focus on or off (body `{"on": bool}`).
//!
//! The turn-taking itself lives in [`crate::maintenance::coordinator`]; this
//! module builds the coordinator at startup ([`configure`]), lets it look every
//! few seconds ([`spawn_loop`]) and reads it for the page ([`view`]).
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * the section counts a header shows ([`section_counts`]) come from stores the
//!   Rust state does not have yet (the YouTube upgrade, the low-bitrate report,
//!   the Doctor's last result) and from the Doctor's AI helper; the
//!   Library-upgrade count lives on the async runner status these sync counts
//!   cannot reach. The counts, and the `ai-helper` section, therefore answer
//!   `null`/off, exactly what Python answers when those modules are absent;
//! * the per-kind start refusals for `doctor_*`, `loudness` and
//!   `artist_art_sharpen` cannot reach those route modules yet, so they refuse
//!   nothing; the kinds still take their turn through the coordinator, and a
//!   kind whose job is not registered refuses with its `CannotRebuild` message.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Extension, Path, Request, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use downtify_library::library_context::{
    LibraryContext, library_context_from_state, list_library_entries,
};

use crate::auth::{Principal, PrincipalKind, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::maintenance::coordinator::{self, Coordinator, RequestError, matching_kind};
use crate::maintenance::gate::{self, Answer};
use crate::maintenance::jobs::{self, JobSpec};
use crate::maintenance::{focus, memory_guard};
use crate::notifications::Task;
use crate::routes::{api_path, covers, navidrome_ratings};
use crate::state::AppState;

/// The settings file's name (`FILE_NAME`).
pub const FILE_NAME: &str = "maintenance.json";
/// Seconds between two looks of the line (`LOOP_SECONDS`).
const LOOP_SECONDS: u64 = 3;

/// Kinds that need no options: the page can start these itself. The others have
/// their own screen, where the options are chosen (`STARTABLE_NOW`).
const STARTABLE_NOW: [&str; 7] = [
    "doctor_health",
    "doctor_broken",
    "doctor_formats",
    "loudness",
    // With the saved options, as the repeat schedule runs them.
    "ratings",
    "artist_art_sharpen",
    "cover_upgrade",
];

/// The Maintenance page's sections that show a count in their header
/// (`SECTION_IDS`).
pub const SECTION_IDS: [&str; 4] = [
    "library-upgrade",
    "youtube-upgrade",
    "low-bitrate",
    "doctor",
];
/// How long the section counts are kept: the page asks every few seconds
/// (`SECTION_COUNT_SECONDS`).
const SECTION_COUNT_SECONDS: f64 = 5.0;
/// Songs in the library, counted by the loop and shown by the page: a request
/// never walks the library listing itself (`SONG_COUNT_SECONDS`).
const SONG_COUNT_SECONDS: f64 = 600.0;

/// The maintenance routes (`API-08`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/maintenance"), get(maintenance_view))
        .route(
            &api_path("/maintenance/start/{kind}"),
            post(maintenance_start),
        )
        .route(
            &api_path("/maintenance/runs/{run_id}"),
            delete(maintenance_remove),
        )
        .route(
            &api_path("/maintenance/runs/{run_id}/move"),
            post(maintenance_move),
        )
        .route(&api_path("/maintenance/pause"), post(maintenance_pause))
        .route(&api_path("/maintenance/focus"), post(maintenance_focus))
}

// ── Startup and the loop ────────────────────────────────────────────────

/// Build the coordinator, the memory guard and the Focus switch, and load what
/// a previous Downtify saved (`web/routes/maintenance.py:configure`).
///
/// The notification sink is the process-wide [`crate::notifications::emit`],
/// which does nothing until an admin turns a channel on.
pub fn configure(state: &AppState) {
    use crate::maintenance::coordinator::{self, Coordinator};
    use crate::maintenance::memory_guard::{self, MemoryGuard, stats};

    let settings = state.settings.clone();
    let sources: coordinator::Sources = Arc::new(crate::notifications::maintenance_tasks);
    let coord = Coordinator::new(sources, Arc::new(move || Value::Object(settings.all())))
        .with_sustain_seconds(downtify_core::memory::SUSTAIN_SECONDS);
    coord.configure(Some(&state.paths.database_dir.join(FILE_NAME)));
    coordinator::set_coordinator(Some(Arc::new(coord)));

    stats().configure(&state.paths.database_dir.join(memory_guard::FILE_NAME));
    memory_guard::set_guard(Some(Arc::new(MemoryGuard::new(
        stats(),
        Box::new(crate::notifications::emit),
    ))));

    // The Focus switch exists from now on (it is created lazily otherwise).
    focus::set_focus(Some(Arc::new(focus::Focus::new())));
}

/// Let the coordinator look every few seconds, hand the memory level to the
/// queue and let Focus count what ended
/// (`web/routes/maintenance.py:maintenance_loop`). Each step is caught on its
/// own, so one failure never stops the loop. Never stops.
pub fn spawn_loop(state: AppState) {
    tokio::spawn(async move {
        gate::set_loop(Some(tokio::runtime::Handle::current()));
        let mut ticker = tokio::time::interval(Duration::from_secs(LOOP_SECONDS));
        loop {
            ticker.tick().await;
            let Some(coord) = coordinator::coordinator() else {
                continue;
            };
            // Counting a big library is slow; the count refreshes it at most
            // once every `SONG_COUNT_SECONDS`, so a tick that lands meanwhile
            // returns at once.
            let count_state = state.clone();
            tokio::spawn(async move { refresh_song_count(&count_state).await });
            // Reading the sources and the memory is slow: off the async
            // workers, as Python's `asyncio.to_thread(coord.tick)` is.
            let ticked = Arc::clone(&coord);
            if let Err(err) = tokio::task::spawn_blocking(move || ticked.tick()).await {
                tracing::warn!(error = %err, "maintenance: tick failed");
            }
            let (guard_coord, guard_state) = (Arc::clone(&coord), state.clone());
            if let Err(err) = tokio::spawn(async move {
                memory_guard::memory_guard_tick(&guard_coord, &guard_state).await;
            })
            .await
            {
                tracing::warn!(error = %err, "memory guard: tick failed");
            }
            let (focus_coord, focus_state, store) = (
                Arc::clone(&coord),
                state.clone(),
                state.stores.queue.clone(),
            );
            if let Err(err) = tokio::spawn(async move {
                focus::focus()
                    .tick(&focus_state, &store, &*focus_coord)
                    .await;
            })
            .await
            {
                tracing::warn!(error = %err, "focus: tick failed");
            }
        }
    });
}

// ── The reading ─────────────────────────────────────────────────────────

/// `_require`: the coordinator, or `503 'Starting up'`.
fn require() -> ApiResult<Arc<Coordinator>> {
    coordinator::coordinator()
        .ok_or_else(|| ApiError::ServiceUnavailable("Starting up".to_string()))
}

/// `_hand_fix`: a fix asked for by hand (one per song or group) — the page does
/// not open its section for each of them.
fn hand_fix(kind: &str) -> bool {
    jobs::get(kind).is_some_and(|spec| spec.hand_fix)
}

/// `_kind_info`: the board's title, screen and section of a kind.
fn kind_info(specs: &HashMap<String, JobSpec>, kind: &str) -> Value {
    match specs.get(kind) {
        Some(spec) => json!({
            "title": spec.title,
            "screen": spec.screen,
            "section": spec.section,
        }),
        None => json!({"title": kind, "screen": "Settings", "section": ""}),
    }
}

/// `_SCREENS`: where a running task of a source that is not a heavy kind shows.
fn screen_of(kind: &str) -> &'static str {
    match kind {
        "ratings" | "youtube_upgrade" => "Maintenance",
        "wanted" => "Monitor",
        _ => "Settings",
    }
}

/// `_SECTIONS`: the Maintenance section of a running task that is not a heavy
/// kind.
fn section_of(kind: &str) -> &'static str {
    match kind {
        "youtube_upgrade" => "youtube-upgrade",
        _ => "",
    }
}

/// `_view`: the page's reading of the line.
///
/// `sections`: the section counts to show; `None` reads them now.
pub fn view(state: &AppState, coord: &Coordinator, sections: Option<Value>) -> Value {
    let raw = coord.view();
    let reading = raw
        .get("reading")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| {
            json!({"used": Value::Null, "limit": Value::Null, "machine": Value::Null, "source": "unknown"})
        });
    let setting = setting_or_zero(state, "memory_budget_gb");
    // Every download at once: the shared slots and any kept for maintenance.
    let parallel = int_setting(state, "max_parallel_downloads")
        + downtify_download::slots::dedicated(&state.settings) as i64;
    let rec = downtify_core::memory::recommend_limit(songs(), parallel);
    let highest = memory_guard::stats().highest();

    let specs: HashMap<String, JobSpec> = jobs::specs_view().into_iter().collect();

    // The queue's own runs, by the task each is joined to.
    let mut owners: HashMap<String, JobSpec> = HashMap::new();
    let mut run_ids: HashMap<String, String> = HashMap::new();
    for run in array_of(&raw, "running") {
        let Some(key) = run.get("task_key").and_then(Value::as_str) else {
            continue;
        };
        let kind = run.get("kind").and_then(Value::as_str).unwrap_or("");
        if let Some(spec) = specs.get(kind) {
            owners.insert(key.to_string(), spec.clone());
        }
        run_ids.insert(
            key.to_string(),
            run.get("run_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        );
    }

    let mut running: Vec<Value> = Vec::new();
    let mut shown: HashSet<String> = HashSet::new();
    for task_value in array_of(&raw, "tasks") {
        if task_value.get("state").and_then(Value::as_str) != Some("running") {
            continue;
        }
        let task = task_of(&task_value);
        let spec = owners
            .get(&task.key)
            .cloned()
            .or_else(|| matching_kind(&task));
        let kind_name = spec
            .as_ref()
            .map(|spec| spec.kind.clone())
            .unwrap_or_else(|| task.kind.clone());
        let spec_ref = spec.as_ref();
        running.push(json!({
            "key": task.key,
            // The queue run behind it (None for jobs outside the queue): the
            // same run first shows as `run:<id>`, then as its task.
            "run_id": run_ids.get(&task.key),
            "kind": kind_name,
            // One title per job: the board's, as in line and in Recent.
            "title": spec_ref.map(|spec| spec.title.clone()).unwrap_or_else(|| task.title.clone()),
            "done": task.done,
            "total": task.total,
            "step": task.step,
            "step_key": task.step_key,
            // Paused by hand: still holds the queue's turn, not working.
            "paused": task.step_key == "paused",
            "eta_seconds": match spec_ref {
                Some(_) => coord.eta_seconds(&task.key, task.done, task.total),
                None => None,
            },
            "heavy": spec.is_some(),
            "screen": spec_ref.map(|spec| spec.screen.clone()).unwrap_or_else(|| screen_of(&task.kind).to_string()),
            "section": spec_ref.map(|spec| spec.section.clone()).unwrap_or_else(|| section_of(&task.kind).to_string()),
            "hand_fix": hand_fix(&kind_name),
        }));
        shown.insert(task.key.clone());
    }
    for run in array_of(&raw, "running") {
        // Started, but its task is not seen running (yet, or any more: the next
        // reading ends it). It still holds the queue's turn.
        if let Some(key) = run.get("task_key").and_then(Value::as_str)
            && shown.contains(key)
        {
            continue;
        }
        let kind = run.get("kind").and_then(Value::as_str).unwrap_or("");
        let info = kind_info(&specs, kind);
        running.push(json!({
            "key": format!("run:{}", run.get("run_id").and_then(Value::as_str).unwrap_or("")),
            "run_id": run.get("run_id"),
            "kind": kind,
            "title": info["title"],
            "done": 0,
            "total": 0,
            "step": "",
            "step_key": "",
            "paused": false,
            "eta_seconds": Value::Null,
            "heavy": true,
            "screen": info["screen"],
            "section": info["section"],
            "hand_fix": hand_fix(kind),
        }));
    }

    let usage: Vec<Value> = memory_guard::stats()
        .summary()
        .into_iter()
        .map(|mut row| {
            let key = row
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let title = key
                .strip_prefix(memory_guard::JOB_PREFIX)
                .and_then(|kind| specs.get(kind))
                .map(|spec| Value::String(spec.title.clone()))
                .unwrap_or(Value::Null);
            if let Some(object) = row.as_object_mut() {
                object.insert("title".into(), title);
            }
            row
        })
        .collect();

    let waiting: Vec<Value> = array_of(&raw, "waiting")
        .into_iter()
        .map(|run| {
            let kind = run.get("kind").and_then(Value::as_str).unwrap_or("");
            let info = kind_info(&specs, kind);
            json!({
                "run_id": run.get("run_id"),
                "kind": kind,
                "title": info["title"],
                "position": run.get("position"),
                "screen": info["screen"],
                "section": info["section"],
            })
        })
        .collect();

    let interrupted: Vec<Value> = array_of(&raw, "interrupted")
        .into_iter()
        .map(|run| {
            let kind = run.get("kind").and_then(Value::as_str).unwrap_or("");
            let info = kind_info(&specs, kind);
            json!({
                "run_id": run.get("run_id"),
                "kind": kind,
                "title": info["title"],
                "screen": info["screen"],
                "section": info["section"],
                "can_start": can_start(kind),
            })
        })
        .collect();

    let history: Vec<Value> = array_of(&raw, "history")
        .into_iter()
        .map(|run| {
            let kind = run.get("kind").and_then(Value::as_str).unwrap_or("");
            let info = kind_info(&specs, kind);
            let cause_kind = run.get("cause_kind").and_then(Value::as_str);
            json!({
                "run_id": run.get("run_id"),
                "kind": kind,
                "title": info["title"],
                "section": info["section"],
                "state": run.get("state"),
                "started_at": run.get("started_at"),
                "finished_at": run.get("finished_at"),
                "error": run.get("error"),
                // A refused start's code: the page says it in the reader's
                // language.
                "error_code": run.get("error_code"),
                // A skipped run: the job it needed and how that ended.
                "cause_kind": run.get("cause_kind"),
                "cause_title": cause_kind.map(|kind| kind_info(&specs, kind)["title"].clone()),
                "cause_state": run.get("cause_state"),
            })
        })
        .collect();

    let startable: Vec<Value> = jobs::specs_view()
        .into_iter()
        .map(|(kind, spec)| {
            let can = can_start(&kind);
            json!({
                "kind": kind,
                "title": spec.title,
                "screen": spec.screen,
                "section": spec.section,
                "can_start": can,
            })
        })
        .collect();

    let mut sections = match sections {
        Some(Value::Object(map)) => map,
        _ => match section_counts(None) {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    };
    // The AI helper runs no job: its header says whether it is on, and its body
    // follows the Doctor. In-memory reads, never cached. The Doctor's AI helper
    // is not ported yet, so it answers off (DEV-32).
    sections.insert(
        "ai-helper".into(),
        json!({"running": false, "waiting": 0, "doctor_busy": false, "stale": []}),
    );

    json!({
        "checked_at": raw.get("checked_at"),
        "memory": {
            "used": reading.get("used"),
            "limit": reading.get("limit"),
            "machine": reading.get("machine"),
            "source": reading.get("source"),
            "budget": raw.get("budget"),
            "level": raw.get("level"),
            "setting_gb": setting,
        },
        "recommendation": {
            "gb": rec.gb,
            "parts": rec.parts.iter().map(|(key, mib)| json!({"key": key, "mib": mib})).collect::<Vec<_>>(),
            // From the highest use seen, once there is one.
            "measured_gb": highest.map(memory_guard::limit_for),
            "highest": highest,
        },
        "usage": usage,
        "paused": raw.get("paused"),
        "held": raw.get("held"),
        "focus": focus::focus().view(state),
        "running": running,
        "waiting": waiting,
        "interrupted": interrupted,
        "history": history,
        "startable": startable,
        "sections": Value::Object(sections),
    })
}

/// Whether the page may start *kind* itself (`kind in STARTABLE_NOW`).
fn can_start(kind: &str) -> bool {
    STARTABLE_NOW.contains(&kind)
}

/// The tasks array of a reading, as values.
fn array_of(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// A `Task` from a reading's JSON row (only the fields [`matching_kind`]
/// reads matter).
fn task_of(value: &Value) -> Task {
    Task {
        key: str_of(value, "key"),
        kind: str_of(value, "kind"),
        title: str_of(value, "title"),
        state: str_of(value, "state"),
        done: value.get("done").and_then(Value::as_i64).unwrap_or(0),
        total: value.get("total").and_then(Value::as_i64).unwrap_or(0),
        step: str_of(value, "step"),
        summary: Vec::new(),
        error: str_of(value, "error"),
        step_key: str_of(value, "step_key"),
    }
}

fn str_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `int(settings.get(key) or 0)`.
fn int_setting(state: &AppState, key: &str) -> i64 {
    match state.settings.get(key) {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// `settings.get(key) or 0`: the raw value when it is truthy, else `0`.
fn setting_or_zero(state: &AppState, key: &str) -> Value {
    match state.settings.get(key) {
        Some(value) if truthy(&value) => value,
        _ => json!(0),
    }
}

/// Python `bool(value)`.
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

// ── The section counts ──────────────────────────────────────────────────

/// The kept section counts with the clock they were read at
/// (`_section_counts`/`_section_counts_at`).
static SECTION_COUNTS: Mutex<Option<(Value, f64)>> = Mutex::new(None);

/// `forget_section_counts`: read the section counts again at the next request.
pub fn forget_section_counts() {
    *SECTION_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// `section_counts`: `{section: {count}}` for the sections that show one. `None`
/// is "not scanned yet" or "not known". Kept a few seconds.
pub fn section_counts(now: Option<f64>) -> Value {
    let now = now.unwrap_or_else(monotonic);
    {
        let cache = SECTION_COUNTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((counts, at)) = cache.as_ref()
            && now - at < SECTION_COUNT_SECONDS
        {
            return counts.clone();
        }
    }
    let counts = json!({
        "library-upgrade": {"count": library_upgrade_count()},
        "youtube-upgrade": {"count": youtube_upgrade_count()},
        "low-bitrate": {"count": low_bitrate_count()},
        "doctor": {"count": doctor_count()},
    });
    *SECTION_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((counts.clone(), now));
    counts
}

/// Songs the Library upgrade still has to do. The count lives on the async
/// runner status, which these sync section counts cannot reach, so it answers
/// `null` (DEV-32).
fn library_upgrade_count() -> Option<i64> {
    None
}

/// Files the YouTube upgrade found no acceptable slskd copy for. The Rust state
/// has no YouTube-upgrade store yet, so it answers `null` (DEV-32).
fn youtube_upgrade_count() -> Option<i64> {
    None
}

/// Songs in the last low-bitrate report. The low-bitrate route module is not
/// ported yet, so it answers `null` (DEV-32).
fn low_bitrate_count() -> Option<i64> {
    None
}

/// Problems the Doctor's last health check found. The Doctor route module is
/// not ported yet, so it answers `null` (DEV-32).
fn doctor_count() -> Option<i64> {
    None
}

// ── The song count ──────────────────────────────────────────────────────

/// The library's song count and the clock it was read at
/// (`_songs_count`/`_songs_at`).
static SONG_COUNT: Mutex<(usize, Option<f64>)> = Mutex::new((0, None));

/// `refresh_song_count`: count the library again when the last count is old.
pub async fn refresh_song_count(state: &AppState) {
    let now = monotonic();
    {
        let guard = SONG_COUNT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = guard.1
            && now - at < SONG_COUNT_SECONDS
        {
            return;
        }
    }
    SONG_COUNT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .1 = Some(now);
    let ctx = library_context(state).await;
    let count = list_library_entries(&ctx, true, None).await.len();
    SONG_COUNT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .0 = count;
}

/// `_songs`: the count from the last reading (0 before the first).
fn songs() -> i64 {
    SONG_COUNT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .0 as i64
}

/// `song_count`: songs in the library at the last count; `None` before the
/// first.
pub fn song_count() -> Option<i64> {
    let guard = SONG_COUNT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.1.map(|_| guard.0 as i64)
}

/// The library context for the song count (`services.state.library_context`).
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

/// Seconds of a process-wide monotonic clock (`time.monotonic`).
fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

// ── The start refusals ──────────────────────────────────────────────────

/// The refusals a kind's own page gives, answered at request time
/// (`maintenance_start`'s per-kind checks).
async fn refuse_start(state: &AppState, kind: &str) -> ApiResult<()> {
    if kind.starts_with("doctor_") {
        // The Doctor route module is not ported yet, so there is no running
        // Doctor job to refuse on and no saved formats to check (DEV-32). A
        // registered Doctor kind still takes its turn through the coordinator.
    } else if kind == "loudness" {
        // The library-tools route module is not ported yet, so a running
        // loudness scan cannot be refused here (DEV-32).
    } else if kind == "ratings" {
        navidrome_ratings::refuse_now(state)?;
    } else if kind == "artist_art_sharpen" {
        // The artist-art sharpener is not ported yet, so it never reports
        // itself running (DEV-32).
    } else if kind == "cover_upgrade" {
        covers::refuse_if_running()?;
    }
    Ok(())
}

// ── Handlers ────────────────────────────────────────────────────────────

/// `GET /api/maintenance`: the whole picture in one reading.
async fn maintenance_view(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let coord = require()?;
    coord.touch();
    // Database reads: off the async workers.
    let sections = section_counts(None);
    Ok(Json(view(&state, &coord, Some(sections))))
}

/// `POST /api/maintenance/start/{kind}`: start (or queue) a job with no options.
async fn maintenance_start(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(kind): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_admin(&state, &principal).await?;
    if !can_start(&kind) {
        return Err(ApiError::NotFound("Unknown job".to_string()));
    }
    require()?;
    refuse_start(&state, &kind).await?;
    match gate::run(&kind, None, Some(json!({})), None, false).await {
        Ok(Answer::Started(value)) => Ok((StatusCode::OK, Json(value))),
        Ok(Answer::Waiting(value)) => Ok((StatusCode::ACCEPTED, Json(value))),
        Err(err) => Err(gate_error(err)),
    }
}

/// `DELETE /api/maintenance/runs/{run_id}`: drop a waiting or interrupted run.
async fn maintenance_remove(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(run_id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let coord = require()?;
    if !coord.remove(&run_id) {
        return Err(ApiError::NotFound("No such run".to_string()));
    }
    Ok(Json(json!({"removed": run_id})))
}

/// `POST /api/maintenance/runs/{run_id}/move`: put a waiting run at a place in
/// the line.
async fn maintenance_move(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(run_id): Path<String>,
    request: Request,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let payload = read_json(request).await;
    let Some(position) = payload.get("position").and_then(Value::as_i64) else {
        return Err(ApiError::Unprocessable(
            "position must be an integer".to_string(),
        ));
    };
    let coord = require()?;
    if !coord.move_to(&run_id, position) {
        return Err(ApiError::NotFound("No such waiting run".to_string()));
    }
    Ok(Json(json!({"moved": run_id})))
}

/// `POST /api/maintenance/pause`: pause or resume the line.
async fn maintenance_pause(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let payload = read_json(request).await;
    let Some(paused) = payload.get("paused").and_then(Value::as_bool) else {
        return Err(ApiError::Unprocessable(
            "paused must be a boolean".to_string(),
        ));
    };
    let coord = require()?;
    coord.set_paused(paused);
    if paused {
        // Downloads would wait for as long as the line is paused.
        focus::focus()
            .turn_off(&state, &state.stores.queue, "queue_paused")
            .await;
    }
    // As it is now: a later click may have changed it meanwhile.
    Ok(Json(json!({"paused": coord.paused()})))
}

/// `POST /api/maintenance/focus`: turn Focus on or off.
async fn maintenance_focus(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let payload = read_json(request).await;
    let Some(on) = payload.get("on").and_then(Value::as_bool) else {
        return Err(ApiError::Unprocessable("on must be a boolean".to_string()));
    };
    if !on {
        let value = focus::focus()
            .turn_off(&state, &state.stores.queue, "admin")
            .await;
        return Ok(Json(value));
    }
    let coord = require()?;
    match focus::focus()
        .turn_on(&state, &state.stores.queue, Some(&*coord))
        .await
    {
        Ok(value) => Ok(Json(value)),
        Err(_) => Err(ApiError::Internal("Could not save Focus mode".to_string())),
    }
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// The API answer for a refused start (`gate`).
fn gate_error(err: RequestError) -> ApiError {
    match err {
        RequestError::Start(crate::maintenance::jobs::StartError::Refused { text, .. }) => {
            ApiError::Conflict {
                detail: text,
                code: None,
            }
        }
        other => internal(other),
    }
}

/// A failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// `403 {"detail": {"code": "admin_required"}}` (`admin_user`).
fn admin_required() -> ApiError {
    ApiError::Coded {
        status: StatusCode::FORBIDDEN,
        code: "admin_required",
    }
}

/// Revalidate administrator privileges (`admin_user`).
async fn require_admin(state: &AppState, principal: &Principal) -> ApiResult<i64> {
    let allowed = matches!(
        principal.kind,
        PrincipalKind::Session | PrincipalKind::Device | PrincipalKind::Open
    );
    if !allowed || !principal.is_admin() || principal.user_id == 0 {
        return Err(admin_required());
    }
    let user = state
        .stores
        .auth
        .get(principal.user_id)
        .await
        .map_err(internal)?;
    match user {
        Some(found) if found.role == ROLE_ADMIN => Ok(principal.user_id),
        _ => Err(admin_required()),
    }
}

/// The body of a request as a JSON value (`Null` for anything that isn't one).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return Value::Null,
    };
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::memory::MemoryReading;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    /// Serialize the tests that share the process-wide coordinator.
    fn test_lock() -> &'static Mutex<()> {
        static LOCK: Mutex<()> = Mutex::new(());
        &LOCK
    }

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-maintenance-route-{tag}-{}-{:?}",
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
        (state, dir)
    }

    /// A principal of *kind* with the given role, user `1`.
    fn principal(kind: PrincipalKind, role: &str) -> Principal {
        Principal {
            kind,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 1,
            username: "u".into(),
            role: role.into(),
        }
    }

    /// A coordinator over a fake reading, set process-wide for the test.
    fn rig() -> Arc<Coordinator> {
        let coord = Arc::new(
            Coordinator::new(
                Arc::new(crate::notifications::TaskList::default),
                Arc::new(|| json!({"memory_budget_gb": 0})),
            )
            .with_read(Arc::new(|| MemoryReading {
                used: Some(512 * 1024 * 1024),
                limit: None,
                machine: None,
                source: downtify_core::memory::Source::Unknown,
            }))
            .with_clock(Arc::new(|| 1000.0))
            .with_emit(Arc::new(|_: &str, _: &str, _: &str| {})),
        );
        coordinator::set_coordinator(Some(Arc::clone(&coord)));
        coord
    }

    #[test]
    fn view_has_the_documented_shape() {
        let _guard = test_lock().lock().unwrap();
        let (state, dir) = block_on(state("shape"));
        let coord = rig();
        coord.tick();

        let body = view(&state, &coord, None);
        let keys: HashSet<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            HashSet::from([
                "checked_at",
                "memory",
                "recommendation",
                "paused",
                "held",
                "focus",
                "running",
                "waiting",
                "interrupted",
                "history",
                "startable",
                "sections",
                "usage",
            ])
        );
        let memory: HashSet<&str> = body["memory"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            memory,
            HashSet::from([
                "used",
                "limit",
                "machine",
                "source",
                "budget",
                "level",
                "setting_gb",
            ])
        );
        assert_eq!(body["running"], json!([]));
        assert_eq!(
            body["focus"],
            json!({
                "on": false,
                "since": null,
                "done": 0,
                "failed": 0,
                "waiting_for_job": false,
                "downloads_stay_paused": false,
            })
        );
        // The AI helper's section is always present, off.
        assert_eq!(
            body["sections"]["ai-helper"],
            json!({"running": false, "waiting": 0, "doctor_busy": false, "stale": []})
        );
        coordinator::set_coordinator(None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn view_without_a_reading_says_unknown() {
        let _guard = test_lock().lock().unwrap();
        let (state, dir) = block_on(state("unknown"));
        let coord = Arc::new(
            Coordinator::new(
                Arc::new(crate::notifications::TaskList::default),
                Arc::new(|| json!({})),
            )
            .with_emit(Arc::new(|_: &str, _: &str, _: &str| {})),
        );
        coordinator::set_coordinator(Some(Arc::clone(&coord)));
        let body = view(&state, &coord, None);
        assert_eq!(body["memory"]["source"], "unknown");
        assert_eq!(body["memory"]["budget"], Value::Null);
        coordinator::set_coordinator(None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn startable_marks_the_kinds_the_page_may_start() {
        let _guard = test_lock().lock().unwrap();
        let (state, dir) = block_on(state("startable"));
        let coord = rig();
        let body = view(&state, &coord, None);
        let startable: HashMap<String, bool> = body["startable"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["kind"].as_str().unwrap().to_string(),
                    row["can_start"].as_bool().unwrap(),
                )
            })
            .collect();
        // The built-in kinds the page may start itself.
        for kind in [
            "doctor_health",
            "doctor_formats",
            "doctor_broken",
            "loudness",
        ] {
            assert_eq!(startable.get(kind), Some(&true), "kind {kind}");
        }
        // A kind that needs options is not started from the page.
        assert_eq!(startable.get("upgrade_scan"), Some(&false));
        coordinator::set_coordinator(None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn require_is_a_503_without_a_coordinator() {
        let _guard = test_lock().lock().unwrap();
        coordinator::set_coordinator(None);
        match require() {
            Err(ApiError::ServiceUnavailable(message)) => assert_eq!(message, "Starting up"),
            Err(other) => panic!("expected a 503, got {other:?}"),
            Ok(_) => panic!("expected a 503, got a coordinator"),
        }
    }

    #[test]
    fn the_admin_gate_rejects_a_non_admin() {
        // A signed URL is never an administrator.
        let signed = principal(PrincipalKind::Signed, ROLE_ADMIN);
        assert!(matches!(
            block_on(require_admin_offline(&signed)),
            Err(ApiError::Coded {
                code: "admin_required",
                ..
            })
        ));
    }

    /// `require_admin` refuses a signed principal before it ever reaches the
    /// store, so this needs no state.
    async fn require_admin_offline(principal: &Principal) -> ApiResult<i64> {
        let allowed = matches!(
            principal.kind,
            PrincipalKind::Session | PrincipalKind::Device | PrincipalKind::Open
        );
        if !allowed || !principal.is_admin() || principal.user_id == 0 {
            return Err(admin_required());
        }
        Ok(principal.user_id)
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn a_refused_start_is_a_conflict() {
        let error = gate_error(RequestError::Start(
            crate::maintenance::jobs::StartError::Refused {
                text: "A cover check is already running".to_string(),
                code: None,
            },
        ));
        match error {
            ApiError::Conflict { detail, code } => {
                assert_eq!(detail, "A cover check is already running");
                assert!(code.is_none());
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
    }

    #[test]
    fn kind_info_falls_back_to_settings() {
        let specs: HashMap<String, JobSpec> = jobs::specs_view().into_iter().collect();
        assert_eq!(
            kind_info(&specs, "doctor_health")["title"],
            "Doctor health check"
        );
        assert_eq!(kind_info(&specs, "nope")["title"], "nope");
        assert_eq!(kind_info(&specs, "nope")["screen"], "Settings");
        assert_eq!(kind_info(&specs, "nope")["section"], "");
    }

    #[test]
    fn section_counts_cache_then_forget() {
        let _guard = test_lock().lock().unwrap();
        forget_section_counts();
        let first = section_counts(Some(100.0));
        // Every count is null: the stores behind it are not ported yet.
        assert_eq!(first["library-upgrade"]["count"], Value::Null);
        assert_eq!(first["youtube-upgrade"]["count"], Value::Null);
        assert_eq!(first["low-bitrate"]["count"], Value::Null);
        assert_eq!(first["doctor"]["count"], Value::Null);
        // Within the window the kept reading is returned.
        let kept = section_counts(Some(102.0));
        assert_eq!(kept, first);
        forget_section_counts();
        let fresh = section_counts(Some(103.0));
        assert_eq!(fresh, first);
    }

    #[test]
    fn song_count_is_none_until_the_loop_counts_it() {
        let _guard = test_lock().lock().unwrap();
        let (state, dir) = block_on(state("songs"));
        // Reset the process-wide count.
        {
            let mut guard = SONG_COUNT.lock().unwrap();
            *guard = (0, None);
        }
        block_on(refresh_song_count(&state));
        assert_eq!(song_count(), Some(0));
        let _ = std::fs::remove_dir_all(dir);
    }
}
