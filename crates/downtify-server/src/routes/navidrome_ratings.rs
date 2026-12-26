//! Navidrome star ratings (`API-16`, `API-36`), admins only.
//!
//! Ports `downtify/web/routes/navidrome_ratings.py` (prefix
//! `/api/navidrome/ratings`):
//!
//! * `GET  /api/navidrome/ratings` — the running or last job, the saved last
//!   result and when the next scheduled run is due (`API-36`);
//! * `POST /api/navidrome/ratings/run` — start a run (or a preview) with these
//!   options over the saved ones; it takes its turn with the other heavy
//!   library jobs (`202` while waiting) (`API-36`);
//! * `POST /api/navidrome/ratings/cancel` — ask the running run to stop.
//!
//! One job runs at a time. The walk itself lives in
//! [`crate::navidrome_ratings::RatingRun`]; this module supplies it the real
//! [`crate::navidrome::NavidromeClient`] and
//! [`crate::navidrome_ratings::DeezerClient`], keeps the job the Settings page
//! polls, and saves every outcome to `navidrome_ratings.json` so the last
//! result, the resume point and the time of the last real run survive a
//! restart. It also registers the `ratings` kind so the coordinator gives it a
//! turn after a restart or from the Maintenance page, and runs the hourly
//! schedule check.
//!
//! Every route answers admins only. The auth scope table classifies the whole
//! `/api/` tree as `Client`, so the middleware does not turn a non-admin away:
//! each handler re-checks the role the way Python's `admin_user` does, and a
//! refusal is `403 {"detail": {"code": "admin_required"}}`. The library-only
//! `409` is raised by the run itself (`refuse_now`), so this router carries no
//! router-level guard — exactly as Python's is not part of `API_ROUTERS`.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * `DEV-31`: the state file lives in `state.paths.database_dir`; the Rust
//!   state has no `settings_path`, which is how Python finds its data directory
//!   (else `/data`);
//! * Python's `_navidrome_message` appends the `httpx` error's class name
//!   (`Could not reach Navidrome (ConnectError)`); the Rust Subsonic client
//!   folds transport and unreadable failures into one message, so the text is
//!   `navidrome::UNREACHABLE_NAVIDROME` / `navidrome::UNREADABLE_NAVIDROME` or
//!   `HTTP <n>` with no suffix;
//! * Python's `ValueError` (an unreadable Subsonic body) is folded into a
//!   `SubsonicError` by the client, so it fails the job as `navidrome_failed`
//!   the same way (`ratings_failed` is left for an unexpected panic);
//! * Rust has no `asyncio.CancelledError`: a `Ctrl-C` flips the run's cancel
//!   flag (best effort) so it stops promptly and the finished run is marked
//!   `interrupted`; the process may still exit before the run notices.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::extract::{Extension, Request, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use downtify_db::time::now_iso;

use crate::auth::{Principal, PrincipalKind, ROLE_ADMIN, random_token};
use crate::error::{ApiError, ApiResult};
use crate::library_only;
use crate::maintenance::coordinator::RequestError;
use crate::maintenance::gate::{self, Answer};
use crate::maintenance::jobs::{self, Build, CannotRebuild, JobSpec, Options, Start, StartError};
use crate::navidrome::{self, NavidromeClient, SubsonicError};
use crate::navidrome_ratings::{
    self, DeezerClient, DeezerUnavailable, RatError, RatingRun, next_run_at,
};
use crate::routes::api_path;
use crate::settings_service::truthy;
use crate::state::AppState;

/// The file every outcome is saved to (`STATE_FILE`).
const STATE_FILE: &str = "navidrome_ratings.json";

/// Albums between two saves of a running run's progress, so a restart that
/// gives no time to save (a container killed) loses little (`SAVE_EVERY`).
const SAVE_EVERY: usize = 25;

/// The first schedule check waits this long after boot (`first_delay`).
const FIRST_DELAY: f64 = 600.0;
/// How long between two schedule checks (`interval`).
const SCHEDULE_INTERVAL: f64 = 3600.0;

/// The ratings routes (`API-16`, `API-36`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/navidrome/ratings"), get(ratings_status))
        .route(&api_path("/navidrome/ratings/run"), post(ratings_run))
        .route(&api_path("/navidrome/ratings/cancel"), post(ratings_cancel))
}

/// Register this kind's start so the coordinator can run it after a restart or
/// from the Maintenance page (`jobs.register(...)`, at module import in
/// Python). `state` is captured because the run needs the settings and the data
/// directory — Python reads its module-global `app_state.state`.
pub fn configure(state: &AppState) {
    let state = state.clone();
    let build: Build = Arc::new(move |options: &Options| build_ratings(&state, options));
    jobs::register(
        JobSpec::new(
            "ratings",
            "Star ratings",
            "Maintenance",
            "ratings",
            "Star ratings",
        )
        .with_build(build)
        // A run asked for while one waits joins it: the newest choice (a run
        // over a preview, other options) wins.
        .with_merge(Arc::new(|_waiting, new| new.clone()))
        // The Doctor's "Ratings" section shows it.
        .with_section("ratings"),
    );
}

/// Spawn the hourly schedule check (`schedule_loop`, spawned at startup in
/// `web/app.py`).
pub fn spawn_schedule_loop(state: AppState) {
    tokio::spawn(schedule_loop(state));
}

/// The one ratings job (`_job`): `null` until the first, then the live record
/// the worker updates and the routes read.
static JOB: LazyLock<Mutex<Value>> = LazyLock::new(|| Mutex::new(Value::Null));

/// Lock the live job (`JOB`).
fn job_lock() -> std::sync::MutexGuard<'static, Value> {
    JOB.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether a run is going (`_job.get('state') == 'running'`).
fn job_is_running() -> bool {
    let guard = job_lock();
    matches!(&*guard, Value::Object(map) if map.get("state").and_then(Value::as_str) == Some("running"))
}

/// Whether the run has been asked to stop (`job['cancel']`).
fn job_cancelled() -> bool {
    let guard = job_lock();
    matches!(&*guard, Value::Object(map) if map.get("cancel").and_then(Value::as_bool) == Some(true))
}

/// *job* with the private fields dropped (`{"cancel", "albums_done"}`); an empty
/// object when there is no job.
fn stripped_job() -> Value {
    let guard = job_lock();
    strip(&guard)
}

/// [`stripped_job`] for a job already in hand.
fn strip(job: &Value) -> Value {
    match job {
        Value::Object(map) => {
            let mut out = map.clone();
            out.remove("cancel");
            out.remove("albums_done");
            Value::Object(out)
        }
        _ => Value::Object(Map::new()),
    }
}

/// `_public_job() or None`: the job the page sees, `null` when there is none.
fn public_job() -> Value {
    let stripped = stripped_job();
    let empty = stripped
        .as_object()
        .map(serde_json::Map::is_empty)
        .unwrap_or(true);
    if empty { Value::Null } else { stripped }
}

/// The albums a job record has finished (`albums_done`), as a set.
fn albums_of(job: &Value) -> HashSet<String> {
    job.get("albums_done")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The albums a job record has finished, sorted (`sorted(job['albums_done'])`).
fn sorted_albums(job: &Value) -> Value {
    let mut albums: Vec<String> = albums_of(job).into_iter().collect();
    albums.sort();
    json!(albums)
}

/// Note a running run's progress and the albums it finished, so a run cut off
/// without a goodbye is resumed by the schedule (`_save_progress`).
fn save_progress(state: &AppState, started: bool) {
    let (options, albums, started_at) = {
        let guard = job_lock();
        match &*guard {
            Value::Object(map) => (
                map.get("options").cloned().unwrap_or(Value::Null),
                sorted_albums(&Value::Object(map.clone())),
                map.get("started_at").cloned().unwrap_or(Value::Null),
            ),
            _ => (Value::Null, json!([]), Value::Null),
        }
    };
    let dir = state.paths.database_dir.clone();
    let mut saved = read_state(&dir);
    saved.insert(
        "resume".into(),
        json!({ "options": options, "albums": albums }),
    );
    if started {
        saved.insert(
            "last_rating_run".into(),
            json!({ "started_at": started_at, "finished_at": Value::Null, "state": "running" }),
        );
    }
    write_state(&dir, &saved);
}

/// Record how a run ended and save what the next one needs (`_finish`).
fn finish(state: &AppState) {
    let finished_at = now_iso();
    let job = {
        let mut guard = job_lock();
        match &mut *guard {
            Value::Object(map) => {
                map.insert("finished_at".into(), json!(finished_at));
                Value::Object(map.clone())
            }
            _ => return,
        }
    };
    let result = job.get("result").cloned().unwrap_or(Value::Null);
    let state_label = job.get("state").and_then(Value::as_str).unwrap_or("");
    let preview_flag = job.get("preview").and_then(Value::as_bool).unwrap_or(false);
    let rated = result.get("rated").and_then(Value::as_i64).unwrap_or(0);
    let skipped = result.get("skipped").and_then(Value::as_i64).unwrap_or(0);
    let not_found = result.get("not_found").and_then(Value::as_i64).unwrap_or(0);
    let total = result.get("total").and_then(Value::as_i64).unwrap_or(0);
    tracing::info!(
        state = state_label,
        preview = preview_flag,
        rated,
        skipped,
        not_found,
        total,
        "ratings: run finished"
    );

    let dir = state.paths.database_dir.clone();
    let mut saved = read_state(&dir);
    saved.insert("last_run".into(), strip(&job));

    let preview = job.get("preview").and_then(Value::as_bool).unwrap_or(false);
    if !preview {
        let run_state = job
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if run_state == "done" {
            // A finished run starts the next one afresh.
            saved.remove("resume");
        } else {
            // An unfinished run leaves the albums it finished, so the next one
            // (scheduled again within hours after a failure) carries on.
            saved.insert(
                "resume".into(),
                json!({
                    "options": job.get("options").cloned().unwrap_or(Value::Null),
                    "albums": sorted_albums(&job),
                }),
            );
        }
        let interrupted = job
            .get("interrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let state_text = if interrupted {
            "interrupted".to_string()
        } else {
            run_state
        };
        saved.insert(
            "last_rating_run".into(),
            json!({
                "started_at": job.get("started_at").cloned().unwrap_or(Value::Null),
                "finished_at": job.get("finished_at").cloned().unwrap_or(Value::Null),
                "state": state_text,
            }),
        );
    }
    write_state(&dir, &saved);
}

/// A message for a Navidrome failure that never holds a URL (the request URL
/// carries the Subsonic token and salt) (`_navidrome_message`).
fn navidrome_message(err: &SubsonicError) -> String {
    err.message.chars().take(160).collect()
}

/// Mark the job failed with a code the page branches on (`_fail`).
fn fail(code: &str, message: &str) {
    tracing::warn!("ratings: run failed ({code}): {message}");
    let mut guard = job_lock();
    if let Value::Object(map) = &mut *guard {
        map.insert("state".into(), json!("failed"));
        map.insert("error".into(), json!({ "code": code, "message": message }));
    }
}

/// Turn the engine's failure into the recorded one.
fn fail_for(err: &RatError) {
    match err {
        RatError::Deezer(DeezerUnavailable { message }) => fail("deezer_unreachable", message),
        RatError::Navidrome(err) => fail("navidrome_failed", &navidrome_message(err)),
    }
}

/// The path of the state file (`_data_dir() / STATE_FILE`, `DEV-31`).
fn state_path(dir: &Path) -> PathBuf {
    dir.join(STATE_FILE)
}

/// The saved state, `{}` when the file is missing, unreadable or not an object
/// (`_read_state`).
fn read_state(dir: &Path) -> Map<String, Value> {
    match std::fs::read_to_string(state_path(dir)) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
        Err(_) => Map::new(),
    }
}

/// Save the state through a temp file and a rename (`_write_state`). A failed
/// write is logged, never raised.
fn write_state(dir: &Path, data: &Map<String, Value>) {
    let path = state_path(dir);
    let tmp = path.with_file_name(format!("{STATE_FILE}.tmp"));
    match serde_json::to_string(&Value::Object(data.clone())) {
        Ok(text) => {
            if std::fs::write(&tmp, text)
                .and_then(|()| std::fs::rename(&tmp, &path))
                .is_err()
            {
                tracing::error!("ratings: could not save {}", path.display());
                let _ = std::fs::remove_file(&tmp);
            }
        }
        Err(err) => tracing::error!("ratings: could not encode the state: {err}"),
    }
}

/// The effective Navidrome settings when a run can start, else `None`
/// (`_navidrome_ready`).
fn navidrome_ready(state: &AppState) -> Option<Map<String, Value>> {
    let settings = state.settings.all();
    let Value::Object(cfg) = navidrome::effective_settings(&settings) else {
        return None;
    };
    let enabled = cfg.get("enabled").map(truthy).unwrap_or(false);
    if enabled && NavidromeClient::new(&cfg).configured() {
        Some(cfg)
    } else {
        None
    }
}

/// The ratings options saved on the Settings page (`_saved_options`).
fn saved_options(state: &AppState) -> Value {
    navidrome_ratings::effective_settings(
        &state
            .settings
            .get("navidrome_ratings")
            .unwrap_or(Value::Null),
    )
}

// ── The run seam ────────────────────────────────────────────────────────

/// A cancel check the engine reads between steps.
type CancelFn = Arc<dyn Fn() -> bool + Send + Sync>;
/// A progress report `(done, total, step)`.
type ProgressFn = Arc<dyn Fn(i64, i64, &str) + Send + Sync>;
/// A finished-album report.
type AlbumDoneFn = Arc<dyn Fn(&str) + Send + Sync>;

/// What a runner is handed (`RatingRun`'s keyword arguments).
pub(crate) struct RunInputs {
    options: Map<String, Value>,
    preview: bool,
    done_albums: HashSet<String>,
    progress: ProgressFn,
    album_done: AlbumDoneFn,
    cancelled: CancelFn,
}

/// A replacement for the real walk, so the route can be tested offline.
type Runner = Arc<dyn Fn(RunInputs) -> Result<Value, RatError> + Send + Sync>;

/// The process-wide runner override; `None` uses the real [`RatingRun`].
static RUNNER: Mutex<Option<Runner>> = Mutex::new(None);

/// The runner override, when a test installed one.
fn runner_override() -> Option<Runner> {
    RUNNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Install or clear the runner override (tests only).
#[cfg(test)]
pub(crate) fn set_runner(runner: Option<Runner>) {
    *RUNNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = runner;
}

/// A best-effort signal that the process is shutting down
/// (`asyncio.CancelledError`).
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Flip the running run's cancel flag on shutdown, so it stops promptly and is
/// recorded as `interrupted` (best effort; see the module doc).
pub fn cancel_on_shutdown() {
    SHUTDOWN.store(true, Ordering::SeqCst);
    let mut guard = job_lock();
    if let Value::Object(map) = &mut *guard
        && !map.is_empty()
    {
        map.insert("cancel".into(), json!(true));
    }
}

/// Whether the process was asked to shut down.
fn shutdown_requested() -> bool {
    SHUTDOWN.load(Ordering::SeqCst)
}

// ── Starting a run ──────────────────────────────────────────────────────

/// Start the one ratings job; refused with a code when it cannot (`start_run`).
fn start_run(
    state: &AppState,
    preview: bool,
    options: Map<String, Value>,
    trigger: &str,
) -> Result<Value, StartError> {
    if job_is_running() {
        return Err(busy());
    }
    let Some(cfg) = navidrome_ready(state) else {
        return Err(not_configured());
    };

    let options_value = Value::Object(options.clone());
    let dir = state.paths.database_dir.clone();
    let resume = if preview {
        Map::new()
    } else {
        read_state(&dir)
            .get("resume")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let mut albums_done: Vec<String> = Vec::new();
    let mut resumed_albums: Option<usize> = None;
    if resume.get("options") == Some(&options_value) {
        albums_done = resume
            .get("albums")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        resumed_albums = Some(albums_done.len());
    }

    let mut job = Map::new();
    job.insert("id".into(), json!(random_token(8)));
    job.insert("state".into(), json!("running"));
    job.insert("trigger".into(), json!(trigger));
    job.insert("preview".into(), json!(preview));
    job.insert("started_at".into(), json!(now_iso()));
    job.insert("finished_at".into(), Value::Null);
    job.insert(
        "progress".into(),
        json!({ "done": 0, "total": 0, "step": "" }),
    );
    job.insert("result".into(), Value::Null);
    job.insert("error".into(), Value::Null);
    job.insert("cancel".into(), json!(false));
    job.insert("options".into(), options_value);
    job.insert("albums_done".into(), json!(albums_done));
    if let Some(count) = resumed_albums {
        job.insert("resumed_albums".into(), json!(count));
    }
    tracing::info!(trigger, preview, "ratings: run started");
    {
        let mut guard = job_lock();
        *guard = Value::Object(job);
    }

    let work_state = state.clone();
    tokio::spawn(async move { work(work_state, cfg, options, preview).await });

    if !preview {
        save_progress(state, true);
    }
    Ok(public_job())
}

/// The worker: run the walk off the runtime and record its outcome (`work`).
async fn work(
    state: AppState,
    cfg: Map<String, Value>,
    options: Map<String, Value>,
    preview: bool,
) {
    let cancelled: CancelFn = Arc::new(job_cancelled);
    let progress: ProgressFn = Arc::new(set_progress);
    let album_state = state.clone();
    let album_done_fn: AlbumDoneFn =
        Arc::new(move |album_id| album_done(album_id, preview, &album_state));
    let done_albums: HashSet<String> = {
        let guard = job_lock();
        albums_of(&guard)
    };
    let runner = runner_override();

    // The walk and its HTTP calls are blocking: run them on a worker thread
    // (`asyncio.to_thread(run.run)`).
    let outcome = tokio::task::spawn_blocking(move || {
        let inputs = RunInputs {
            options,
            preview,
            done_albums,
            progress,
            album_done: album_done_fn,
            cancelled,
        };
        if let Some(run) = runner {
            return run(inputs);
        }
        let options_value = Value::Object(inputs.options);
        let mut run = RatingRun::new(
            Box::new(NavidromeClient::new(&cfg)),
            Box::new(DeezerClient::new()),
            &options_value,
        )
        .preview(inputs.preview)
        .cancelled(inputs.cancelled)
        .progress(inputs.progress)
        .done_albums(inputs.done_albums)
        .album_done(inputs.album_done);
        run.run()
    })
    .await;

    match outcome {
        Ok(Ok(summary)) => {
            let mut guard = job_lock();
            if let Value::Object(map) = &mut *guard {
                map.insert(
                    "state".into(),
                    summary.get("state").cloned().unwrap_or(Value::Null),
                );
                map.insert("result".into(), summary);
            }
        }
        Ok(Err(err)) => fail_for(&err),
        Err(join) => fail("ratings_failed", &join.to_string()),
    }

    if shutdown_requested() {
        let mut guard = job_lock();
        if let Value::Object(map) = &mut *guard
            && map.get("state").and_then(Value::as_str) == Some("stopped")
        {
            map.insert("interrupted".into(), json!(true));
        }
    }
    finish(&state);
}

/// Record a run's progress (`progress`).
fn set_progress(done: i64, total: i64, step: &str) {
    let mut guard = job_lock();
    if let Value::Object(map) = &mut *guard {
        map.insert(
            "progress".into(),
            json!({ "done": done, "total": total, "step": step }),
        );
    }
}

/// Note a finished album, saving the resume point every [`SAVE_EVERY`]
/// (`album_done`).
fn album_done(album_id: &str, preview: bool, state: &AppState) {
    let save = {
        let mut guard = job_lock();
        match &mut *guard {
            Value::Object(map) => {
                let albums = map.entry("albums_done").or_insert_with(|| json!([]));
                match albums {
                    Value::Array(items) => {
                        if !items.iter().any(|item| item.as_str() == Some(album_id)) {
                            items.push(json!(album_id));
                        }
                        !preview && items.len() % SAVE_EVERY == 0
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    };
    if save {
        // The guard is dropped above; re-locking here is what Python's
        // `_save_progress(job)` does from inside `album_done`.
        save_progress(state, false);
    }
}

// ── The schedule ────────────────────────────────────────────────────────

/// Start a scheduled run when one is due; whether it did
/// (`maybe_start_scheduled`).
async fn maybe_start_scheduled(state: &AppState, now: DateTime<Utc>) -> bool {
    let options = saved_options(state);
    if options.get("repeat").and_then(Value::as_str) == Some("off") {
        return false;
    }
    if navidrome_ready(state).is_none() {
        return false;
    }
    if library_only::enabled(&state.settings) || job_is_running() {
        return false;
    }
    let last = read_state(&state.paths.database_dir)
        .get("last_rating_run")
        .cloned();
    if next_run_at(&options, last.as_ref()).is_none_or(|due| due > now) {
        return false;
    }
    let payload = json!({ "preview": false, "options": options, "trigger": "schedule" });
    match gate::queue_scheduled_or_start("ratings", Some(payload)).await {
        Ok(_) => true,
        Err(err) => {
            tracing::info!("ratings: scheduled run not started: {err}");
            false
        }
    }
}

/// Check hourly whether a scheduled run is due (`schedule_loop`).
async fn schedule_loop(state: AppState) {
    tokio::time::sleep(Duration::from_secs_f64(FIRST_DELAY)).await;
    loop {
        let _ = maybe_start_scheduled(&state, Utc::now()).await;
        tokio::time::sleep(Duration::from_secs_f64(SCHEDULE_INTERVAL)).await;
    }
}

// ── Handlers ────────────────────────────────────────────────────────────

/// `GET /api/navidrome/ratings`: the running or last job, the saved last
/// result and the next run.
async fn ratings_status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let saved = read_state(&state.paths.database_dir);
    let mut due: Option<String> = None;
    if navidrome_ready(&state).is_some() && !library_only::enabled(&state.settings) {
        let mut last = saved.get("last_rating_run").cloned();
        if job_is_running()
            && let Some(Value::Object(map)) = &last
        {
            // This run is going on: the next one comes a repeat later.
            let mut map = map.clone();
            map.insert("state".into(), json!("done"));
            last = Some(Value::Object(map));
        }
        let options = saved_options(&state);
        due = next_run_at(&options, last.as_ref()).map(|due| due.to_rfc3339());
    }
    Ok(Json(json!({
        "job": public_job(),
        "last": saved.get("last_run").cloned().unwrap_or(Value::Null),
        "next_run_at": due,
    })))
}

/// What `start_run` refuses, answered at request time: a run is going,
/// Navidrome is not set up, library-only mode (`refuse_now`).
pub(crate) fn refuse_now(state: &AppState) -> ApiResult<()> {
    if job_is_running() {
        return Err(busy_code());
    }
    if navidrome_ready(state).is_none() {
        return Err(not_configured_code());
    }
    if library_only::enabled(&state.settings) {
        return Err(ApiError::Conflict {
            detail: library_only::DETAIL.to_string(),
            code: None,
        });
    }
    Ok(())
}

/// `POST /api/navidrome/ratings/run`: start a run (or a preview) with these
/// options over the saved ones.
async fn ratings_run(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_admin(&state, &principal).await?;
    let payload = read_json(request).await;
    let preview = payload
        .get("preview")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut merged = match saved_options(&state) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    // `body.model_dump()` minus `preview`, minus the unset (`None`) optionals.
    for key in ["skip_rated", "skip_starred", "grading"] {
        if let Some(value) = payload.get(key).filter(|value| !value.is_null()) {
            merged.insert(key.to_string(), value.clone());
        }
    }
    let options = navidrome_ratings::effective_settings(&Value::Object(merged));
    refuse_now(&state)?;
    let payload = json!({ "preview": preview, "options": options, "trigger": "manual" });
    match gate::run("ratings", None, Some(payload), None, false).await {
        Ok(Answer::Started(value)) => Ok((StatusCode::OK, Json(value))),
        Ok(Answer::Waiting(value)) => Ok((StatusCode::ACCEPTED, Json(value))),
        Err(err) => Err(gate_error(err)),
    }
}

/// `POST /api/navidrome/ratings/cancel`: ask the running run to stop.
async fn ratings_cancel(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    {
        let mut guard = job_lock();
        if let Value::Object(map) = &mut *guard
            && !map.is_empty()
        {
            map.insert("cancel".into(), json!(true));
        }
    }
    Ok(Json(stripped_job()))
}

/// A run from *options* (`preview`, `options`, `trigger`); the saved options
/// when it has none (the Maintenance page's start) or when the timetable asked
/// for it (`_build_ratings`).
fn build_ratings(state: &AppState, options: &Options) -> Result<Start, CannotRebuild> {
    if job_is_running() {
        return Err(CannotRebuild::new("ratings_busy"));
    }
    let trigger = options
        .get("trigger")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .unwrap_or("manual")
        .to_string();
    let saved = options
        .get("options")
        .filter(|value| value.is_object())
        .cloned();
    // A scheduled run uses the options saved when its turn comes: they may have
    // been changed on the page while it waited.
    let chosen = if trigger == "schedule" || saved.is_none() {
        saved_options(state)
    } else {
        saved.unwrap_or(Value::Null)
    };
    let chosen = match chosen {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let preview = options
        .get("preview")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let state = state.clone();
    let start: Start = Box::new(move || start_run(&state, preview, chosen.clone(), &trigger));
    Ok(start)
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// `409 {"detail": {"code": "ratings_busy"}}`.
fn busy_code() -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: "ratings_busy",
    }
}

/// `400 {"detail": {"code": "navidrome_not_configured"}}`.
fn not_configured_code() -> ApiError {
    ApiError::Coded {
        status: StatusCode::BAD_REQUEST,
        code: "navidrome_not_configured",
    }
}

/// The named `409 ratings_busy` a start refuses with.
fn busy() -> StartError {
    StartError::Refused {
        text: "ratings_busy".to_string(),
        code: Some("ratings_busy".to_string()),
    }
}

/// The named `400 navidrome_not_configured` a start refuses with.
fn not_configured() -> StartError {
    StartError::Refused {
        text: "navidrome_not_configured".to_string(),
        code: Some("navidrome_not_configured".to_string()),
    }
}

/// The API answer for a refused start (`gate`), keeping the coded refusals the
/// page branches on.
fn gate_error(err: RequestError) -> ApiError {
    match err {
        RequestError::Start(StartError::Refused { text, code }) => {
            if code.as_deref() == Some("ratings_busy") || text == "ratings_busy" {
                busy_code()
            } else if code.as_deref() == Some("navidrome_not_configured")
                || text == "navidrome_not_configured"
            {
                not_configured_code()
            } else {
                ApiError::Conflict {
                    detail: text,
                    code: None,
                }
            }
        }
        other => internal(other),
    }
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
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use axum::body::Body;
    use axum::http::Request as HttpRequest;

    /// Serialize the tests that share the process-wide job and runner.
    fn test_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        &LOCK
    }

    /// Reset the live job to empty.
    fn reset_job() {
        *job_lock() = Value::Null;
    }

    /// Clear the runner override when the test ends.
    struct RunnerGuard;

    impl Drop for RunnerGuard {
        fn drop(&mut self) {
            set_runner(None);
        }
    }

    /// A state over a fresh temp volume pair, with every schema created and one
    /// administrator.
    async fn admin_state(tag: &str) -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-ratings-route-{tag}-{}-{:?}",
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
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();
        (state, dir)
    }

    /// A state whose `ratings` kind is registered, so the start gate can build
    /// it. Must not be held across an `await`.
    fn ready(state: &AppState) {
        configure(state);
    }

    /// Write the settings the run reads.
    fn save_settings(state: &AppState, value: Value) {
        let map = match value {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        state.settings.replace_all(map);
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

    /// A `POST` request whose body is *value*.
    fn json_request(value: Value) -> Request {
        HttpRequest::builder()
            .method("POST")
            .uri("/api/navidrome/ratings/run")
            .header("content-type", "application/json")
            .body(Body::from(value.to_string()))
            .unwrap()
    }

    /// The navidrome + ratings settings the tests start from.
    fn base_settings() -> Value {
        json!({
            "navidrome": {
                "enabled": true,
                "url": "http://navidrome.local",
                "username": "u",
                "password": "p"
            },
            "navidrome_ratings": {
                "repeat": "off",
                "skip_rated": false,
                "skip_starred": true,
                "grading": "absolute"
            }
        })
    }

    /// Poll the live job until it is no longer running, then return it
    /// (stripped).
    async fn wait_finished() -> Value {
        for _ in 0..500 {
            let (running, job) = {
                let guard = job_lock();
                let running = matches!(&*guard, Value::Object(map) if map.get("state").and_then(Value::as_str) == Some("running"));
                (running, strip(&guard))
            };
            if !running {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the job never finished");
    }

    fn done_result() -> Value {
        json!({
            "state": "done",
            "preview": false,
            "total": 3,
            "rated": 2,
            "skipped": 1,
            "not_found": 0,
            "changes": [],
            "unmatched": []
        })
    }

    /// A runner that reports progress and returns `done_result()` with the
    /// run's preview.
    fn done_runner() -> Runner {
        Arc::new(move |inputs: RunInputs| {
            (inputs.progress)(1, 3, "rating");
            let mut result = done_result();
            if let Value::Object(map) = &mut result {
                map.insert("preview".into(), json!(inputs.preview));
            }
            Ok(result)
        })
    }

    #[tokio::test]
    async fn run_needs_a_configured_navidrome() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("needs-config").await;
        ready(&state);
        let mut settings = base_settings();
        settings["navidrome"]["password"] = json!("");
        save_settings(&state, settings);

        let error = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({})),
        )
        .await
        .unwrap_err();
        match error {
            ApiError::Coded { status, code } => {
                assert_eq!(status, StatusCode::BAD_REQUEST);
                assert_eq!(code, "navidrome_not_configured");
            }
            other => panic!("expected a coded refusal, got {other:?}"),
        }
        assert!(stripped_job().as_object().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn second_run_is_refused_while_one_runs() {
        let _guard = test_lock().lock().await;
        let (state, dir) = admin_state("busy").await;
        ready(&state);
        save_settings(&state, base_settings());
        {
            let mut guard = job_lock();
            *guard = json!({ "state": "running" });
        }

        let error = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({})),
        )
        .await
        .unwrap_err();
        match error {
            ApiError::Coded { status, code } => {
                assert_eq!(status, StatusCode::CONFLICT);
                assert_eq!(code, "ratings_busy");
            }
            other => panic!("expected a coded refusal, got {other:?}"),
        }
        reset_job();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn run_overrides_the_saved_options_and_saves_the_result() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("overrides").await;
        ready(&state);
        save_settings(&state, base_settings());
        let seen: Arc<Mutex<Vec<Map<String, Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        set_runner(Some(Arc::new(move |inputs: RunInputs| {
            seen2.lock().unwrap().push(inputs.options.clone());
            (inputs.progress)(1, 3, "rating");
            let mut result = done_result();
            if let Value::Object(map) = &mut result {
                map.insert("preview".into(), json!(inputs.preview));
            }
            Ok(result)
        })));
        let _runner_guard = RunnerGuard;

        let answer = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({ "grading": "artist" })),
        )
        .await
        .unwrap();
        assert_eq!(answer.0, StatusCode::OK);

        let job = wait_finished().await;
        assert_eq!(job.get("trigger").and_then(Value::as_str), Some("manual"));
        assert_eq!(job.get("state").and_then(Value::as_str), Some("done"));
        assert_eq!(
            job.get("progress"),
            Some(&json!({ "done": 1, "total": 3, "step": "rating" }))
        );
        assert_eq!(
            job.get("result")
                .and_then(|r| r.get("rated"))
                .and_then(Value::as_i64),
            Some(2)
        );
        assert!(job.get("cancel").is_none());

        let scoring = seen.lock().unwrap();
        assert_eq!(scoring.len(), 1);
        assert_eq!(
            scoring[0].get("grading").and_then(Value::as_str),
            Some("artist")
        );
        assert_eq!(
            scoring[0].get("skip_starred").and_then(Value::as_bool),
            Some(true)
        );
        drop(scoring);

        // The outcome is saved and no temp file is left behind.
        let saved = read_state(&state.paths.database_dir);
        assert_eq!(
            saved.get("last_rating_run").and_then(|r| r.get("state")),
            Some(&json!("done"))
        );
        assert!(saved.get("last_run").is_some());
        assert!(
            !state
                .paths
                .database_dir
                .join(format!("{STATE_FILE}.tmp"))
                .exists()
        );
        reset_job();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_unreadable_state_file_reads_as_empty() {
        let (state, dir) = admin_state("unreadable").await;
        ready(&state);
        save_settings(&state, base_settings());
        std::fs::write(state_path(&state.paths.database_dir), "{oops").unwrap();

        let Json(view) = ratings_status(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
        )
        .await
        .unwrap();
        assert_eq!(view.get("job"), Some(&Value::Null));
        assert_eq!(view.get("last"), Some(&Value::Null));
        assert_eq!(view.get("next_run_at"), Some(&Value::Null));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_navidrome_error_fails_the_job() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("navidrome-fail").await;
        ready(&state);
        save_settings(&state, base_settings());
        set_runner(Some(Arc::new(|_inputs: RunInputs| {
            Err(RatError::Navidrome(SubsonicError::new(
                "bad credentials",
                40,
            )))
        })));
        let _runner_guard = RunnerGuard;

        let _ = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({})),
        )
        .await
        .unwrap();
        let job = wait_finished().await;
        assert_eq!(job.get("state").and_then(Value::as_str), Some("failed"));
        assert_eq!(
            job.get("error"),
            Some(&json!({ "code": "navidrome_failed", "message": "bad credentials" }))
        );
        let saved = read_state(&state.paths.database_dir);
        assert_eq!(
            saved.get("last_rating_run").and_then(|r| r.get("state")),
            Some(&json!("failed"))
        );
        reset_job();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_deezer_error_fails_the_job() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("deezer-fail").await;
        ready(&state);
        save_settings(&state, base_settings());
        set_runner(Some(Arc::new(|_inputs: RunInputs| {
            Err(RatError::Deezer(DeezerUnavailable {
                message: "Deezer is not answering".to_string(),
            }))
        })));
        let _runner_guard = RunnerGuard;

        let _ = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({})),
        )
        .await
        .unwrap();
        let job = wait_finished().await;
        assert_eq!(
            job.get("error"),
            Some(&json!({ "code": "deezer_unreachable", "message": "Deezer is not answering" }))
        );
        reset_job();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cancel_sets_the_flag_the_run_reads() {
        let _guard = test_lock().lock().await;
        let (state, dir) = admin_state("cancel").await;
        ready(&state);
        save_settings(&state, base_settings());
        {
            let mut guard = job_lock();
            *guard = json!({ "state": "running", "cancel": false });
        }

        let Json(view) = ratings_cancel(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
        )
        .await
        .unwrap();
        assert!(job_cancelled());
        assert!(view.get("cancel").is_none());
        reset_job();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_schedule_starts_only_when_due() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("schedule").await;
        ready(&state);
        set_runner(Some(done_runner()));
        let _runner_guard = RunnerGuard;
        let now = DateTime::parse_from_rfc3339("2026-03-10T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        // Repeat off: never.
        save_settings(&state, base_settings());
        assert!(!maybe_start_scheduled(&state, now).await);

        // Weekly, never run: due now.
        let mut settings = base_settings();
        settings["navidrome_ratings"]["repeat"] = json!("weekly");
        save_settings(&state, settings.clone());
        assert!(maybe_start_scheduled(&state, now).await);
        assert_eq!(
            stripped_job().get("state").and_then(Value::as_str),
            Some("running")
        );
        assert_eq!(
            stripped_job().get("trigger").and_then(Value::as_str),
            Some("schedule")
        );
        let _ = wait_finished().await;

        // Already running: refused.
        reset_job();
        {
            let mut guard = job_lock();
            *guard = json!({ "state": "running" });
        }
        assert!(!maybe_start_scheduled(&state, now).await);
        reset_job();

        // Navidrome disabled: refused.
        let mut settings = base_settings();
        settings["navidrome"]["enabled"] = json!(false);
        settings["navidrome_ratings"]["repeat"] = json!("daily");
        save_settings(&state, settings);
        assert!(!maybe_start_scheduled(&state, now).await);
        assert!(stripped_job().as_object().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn status_reports_the_next_run_and_respects_library_only() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("status").await;
        ready(&state);
        let mut settings = base_settings();
        settings["navidrome_ratings"]["repeat"] = json!("weekly");
        save_settings(&state, settings);
        // Last finished two days before the "now" the next-run rule reads.
        let mut saved = Map::new();
        saved.insert(
            "last_rating_run".into(),
            json!({
                "started_at": "2026-03-08T12:00:00+00:00",
                "finished_at": "2026-03-08T12:05:00+00:00",
                "state": "done"
            }),
        );
        write_state(&state.paths.database_dir, &saved);

        let Json(view) = ratings_status(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
        )
        .await
        .unwrap();
        // 2026-03-08 + 7 days = 2026-03-15T12:00:00+00:00.
        assert_eq!(
            view.get("next_run_at").and_then(Value::as_str),
            Some("2026-03-15T12:00:00+00:00")
        );

        // Library-only: no next run at all.
        state.settings.set("library_only", json!(true));
        let Json(view) = ratings_status(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
        )
        .await
        .unwrap();
        assert_eq!(view.get("next_run_at"), Some(&Value::Null));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn library_only_blocks_run_and_schedule() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("library-only").await;
        ready(&state);
        let mut settings = base_settings();
        settings["navidrome_ratings"]["repeat"] = json!("daily");
        save_settings(&state, settings);
        state.settings.set("library_only", json!(true));

        let error = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({})),
        )
        .await
        .unwrap_err();
        match error {
            ApiError::Conflict { detail, .. } => {
                assert_eq!(detail, library_only::DETAIL);
            }
            other => panic!("expected a plain conflict, got {other:?}"),
        }

        // A scheduled run is refused too, and nothing starts.
        assert!(!maybe_start_scheduled(&state, Utc::now()).await);
        assert!(stripped_job().as_object().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_interrupted_run_carries_on_where_it_stopped() {
        let _guard = test_lock().lock().await;
        reset_job();
        let (state, dir) = admin_state("resume").await;
        ready(&state);
        save_settings(&state, base_settings());

        // A run that finishes two albums, then Deezer fails: it leaves them.
        set_runner(Some(Arc::new(|inputs: RunInputs| {
            (inputs.album_done)("al1");
            (inputs.album_done)("al2");
            Err(RatError::Deezer(DeezerUnavailable {
                message: "Deezer is not answering".to_string(),
            }))
        })));
        let _runner_guard = RunnerGuard;

        let _ = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({})),
        )
        .await
        .unwrap();
        let _ = wait_finished().await;

        let saved = read_state(&state.paths.database_dir);
        let resume_albums: Vec<String> = saved
            .get("resume")
            .and_then(|r| r.get("albums"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(resume_albums, vec!["al1".to_string(), "al2".to_string()]);

        // The next run resumes those albums.
        reset_job();
        let seen: Arc<Mutex<Vec<HashSet<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        set_runner(Some(Arc::new(move |inputs: RunInputs| {
            seen2.lock().unwrap().push(inputs.done_albums.clone());
            Ok(done_result())
        })));
        let _ = ratings_run(
            State(state.clone()),
            Extension(principal(PrincipalKind::Session, ROLE_ADMIN)),
            json_request(json!({})),
        )
        .await
        .unwrap();
        let _ = wait_finished().await;

        let runs = seen.lock().unwrap();
        assert_eq!(runs.len(), 1);
        assert!(runs[0].contains("al1") && runs[0].contains("al2"));
        drop(runs);

        // A finished run forgets the resume point.
        let saved = read_state(&state.paths.database_dir);
        assert!(saved.get("resume").is_none());
        reset_job();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_admin_gate_rejects_a_non_admin() {
        let (state, dir) = admin_state("gate").await;
        let signed = principal(PrincipalKind::Signed, ROLE_ADMIN);
        assert!(matches!(
            require_admin(&state, &signed).await,
            Err(ApiError::Coded {
                code: "admin_required",
                ..
            })
        ));
        let user = principal(PrincipalKind::Session, "user");
        assert!(require_admin(&state, &user).await.is_err());
        let admin = principal(PrincipalKind::Session, ROLE_ADMIN);
        assert_eq!(require_admin(&state, &admin).await.unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_ratings_kind_is_registered_for_the_maintenance_line() {
        let _lock = test_lock().lock().await;
        let (state, dir) = admin_state("register").await;
        let _registry = jobs::RegistryGuard::hold();

        configure(&state);

        let spec = jobs::get("ratings").expect("the kind is registered");
        assert_eq!(spec.kind, "ratings");
        assert_eq!(spec.title, "Star ratings");
        assert_eq!(spec.task_kind, "ratings");
        assert_eq!(spec.task_title_prefix, "Star ratings");
        assert_eq!(spec.section, "ratings");
        // A run creates a task on the runtime, so it starts on the loop.
        assert!(spec.on_loop);
        // A default spec cannot rebuild; this one can.
        reset_job();
        assert!((*spec.build)(&json!({})).is_ok());
        reset_job();
        let _ = std::fs::remove_dir_all(dir);
    }
}
