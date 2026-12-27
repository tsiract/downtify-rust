//! The recoverable music trash routes (`API-21`): the admin-only journal that
//! moves a song aside instead of deleting it, keeps it for a retention window
//! and can put it back.
//!
//! Ports `downtify/web/routes/trash.py` (prefix `/api/v1/library/trash`):
//!
//! * `GET  /capabilities` — whether this build covers a trash and who may use
//!   it (`API-21-01`);
//! * `POST /preview` — start preparing a batch (answered `202`) (`API-21-02`);
//! * `GET  /preview/{job_id}` — the prepared batch, still preparing or refused
//!   (`API-21-03`);
//! * `POST /confirm` — confirm a prepared batch into the queue (`API-21-04`);
//! * `GET  ''` — the journal page (`API-21-05`);
//! * `GET  /exclusions` — the purged items whose identity is still held back
//!   (`API-21-06`);
//! * `POST /restore` — put a set of items back (answered `202`) (`API-21-07`);
//! * `POST /allow-download` — allow new downloads of an identified song again
//!   (`API-21-08`);
//! * `POST /retry` — re-queue failed operations (answered `202`) (`API-21-09`).
//!
//! The store itself lives in
//! [`downtify_library::trash::LibraryTrash`]; the routes reach it through
//! [`AppState::library_trash`](crate::state::AppState), which is `None` unless
//! `DOWNTIFY_TRASH` (or `DOWNTIFY_TRASH_CONFIG`) turned it on — every handler
//! then answers `503 trash_not_configured`.
//!
//! Every route answers admins only. Unlike `settings`, the auth scope table
//! lets a request through to the handler, so each one re-checks the role the
//! way Python's `admin_user` does (a signed-in browser, a paired app or anyone
//! while sign-in is off — never a signed URL, and the account must still be an
//! admin). A refusal is `403 {"detail": {"code": "admin_required"}}`.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * the prepared batches live in a process-global table here (the same as
//!   Python's `_previews`), because the store has no place for a half-finished
//!   batch — a restart drops a preview that was still preparing;
//! * `ensure_idle`'s *library upgrade is rewriting* half
//!   (`library_task_active`) reads the runner's live `busy` flag where Python
//!   reads its status text, so a paused-but-idle run no longer holds a delete
//!   back;
//! * `publish_changes`' `invalidate_library_paths_cache(drop_entries=True)` has
//!   no Rust counterpart (the listing snapshot cache is not ported) — the sync
//!   feed is refreshed and the two WebSocket frames are pushed instead;
//! * the embedded worker's *is this admin still an admin* check reads the admin
//!   set once at the start of a pass (Python re-reads each account during it);
//! * a query string that fails a bound answers `422` (a single message) rather
//!   than FastAPI's list-shaped `detail`; the coded refusals keep their exact
//!   `{"detail": {"code": …}}` shape.

use crate::routes::api_path;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Extension, Path as UrlPath, Query, Request, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_core::paths::{ResolvedLibraryRoots, library_file_root, resolved};
use downtify_library::catalog::Entry;
use downtify_library::library_context::{
    LibraryContext, library_context_from_state, list_library_entries,
};
use downtify_library::sync::sync_input;
use downtify_library::trash::{
    LibraryTrash, PREVIEW_JOB_TTL, Preview, ProcessOutcome, RETENTION_DAYS, SidecarRef, TrashError,
    TrashItem, TrashSelection, WATCH_SECONDS, WORKER_BATCH, WorkerMode,
};
use downtify_tagging::lyrics::{DEFAULT_LYRICS_LRC_DIR, LrcSettings, lrc_sidecar_path};

use crate::activity_service;
use crate::auth::{self, Principal, PrincipalKind, ROLE_ADMIN, random_token};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// The trash routes (`API-21`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/v1/library/trash/capabilities"),
            get(capabilities),
        )
        .route(&api_path("/v1/library/trash/preview"), post(preview))
        .route(
            &api_path("/v1/library/trash/preview/{job_id}"),
            get(preview_status),
        )
        .route(&api_path("/v1/library/trash/confirm"), post(confirm))
        .route(&api_path("/v1/library/trash"), get(listing))
        .route(&api_path("/v1/library/trash/exclusions"), get(exclusions))
        .route(&api_path("/v1/library/trash/restore"), post(restore))
        .route(
            &api_path("/v1/library/trash/allow-download"),
            post(allow_download),
        )
        .route(&api_path("/v1/library/trash/retry"), post(retry))
}

// ── Process-global job state ────────────────────────────────────────────

/// The preview jobs, keyed by their request id (`trash.py:_previews`).
static PREVIEWS: LazyLock<Mutex<HashMap<String, PreviewJob>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// One preview prepares at a time (`trash.py:_preview_slots`).
static PREVIEW_SLOTS: LazyLock<tokio::sync::Semaphore> =
    LazyLock::new(|| tokio::sync::Semaphore::new(1));

/// The watcher's wake-up signal (`trash.py:_wake`); a request that queued work
/// notifies it so the pass runs now rather than at the next tick.
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// The journal revision [`publish_changes`] last pushed (`trash.py:_revision`).
static REVISION_SEEN: LazyLock<Mutex<Option<i64>>> = LazyLock::new(|| Mutex::new(None));

/// One background preview job.
struct PreviewJob {
    /// The admin who asked for it.
    user_id: i64,
    /// Where it stands.
    state: PreviewState,
    /// When it was created (`time.monotonic()`).
    created: Instant,
}

/// Where a preview job stands.
#[derive(Clone)]
enum PreviewState {
    /// Still preparing (and holding the one preview slot).
    Preparing,
    /// Ready, carrying the batch to confirm.
    Ready(Preview),
    /// Refused, carrying the stable code.
    Failed(&'static str),
}

impl PreviewState {
    /// Whether the job is still preparing (`job['state'] == 'preparing'`).
    fn is_preparing(&self) -> bool {
        matches!(self, PreviewState::Preparing)
    }
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// A coded refusal (`{"detail": {"code": …}}`).
fn coded(status: StatusCode, code: &'static str) -> ApiError {
    ApiError::Coded { status, code }
}

/// A `409` coded refusal (`TrashError`).
fn conflict(code: &'static str) -> ApiError {
    coded(StatusCode::CONFLICT, code)
}

/// `403 {"detail": {"code": "admin_required"}}` (`admin_user`).
fn admin_required() -> ApiError {
    coded(StatusCode::FORBIDDEN, "admin_required")
}

/// Map a store refusal onto the API: a coded one is the `409` Python answers,
/// an io failure is the retryable `503 filesystem_unavailable`, anything else
/// is a `500`.
fn trash_error(err: TrashError) -> ApiError {
    if let Some(code) = err.code() {
        return conflict(code);
    }
    if err.is_io() {
        return coded(StatusCode::SERVICE_UNAVAILABLE, "filesystem_unavailable");
    }
    ApiError::Internal(err.to_string())
}

/// The stable code a background preview job records for a store refusal.
fn trash_error_code(err: &TrashError) -> &'static str {
    if err.is_io() {
        "filesystem_unavailable"
    } else {
        err.code().unwrap_or("unavailable")
    }
}

/// The configured trash, or the `503` a build without one answers.
fn trash_store(state: &AppState) -> ApiResult<Arc<LibraryTrash>> {
    state
        .library_trash
        .clone()
        .ok_or_else(|| coded(StatusCode::SERVICE_UNAVAILABLE, "trash_not_configured"))
}

/// Revalidate administrator privileges for a sensitive mutation (`admin_user`).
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

/// The library context for a trash request, with the songs the journal hides
/// folded out (Python's `services.state.library_context`).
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

/// The stored paths of the songs playing right now (`ensure_idle`).
fn playing_files(state: &AppState) -> HashSet<String> {
    state
        .now_playing
        .active()
        .iter()
        .filter(|player| {
            !player
                .get("paused")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .map(|player| {
            player
                .get("track")
                .and_then(|track| track.get("file"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

/// Refuse while one of `files` is playing, or while the library upgrade is
/// rewriting the library (`ensure_idle`).
///
/// Python reads the runner's status text; the port uses the runner's live
/// `busy` flag, which is set for exactly the window a scan or run is
/// rewriting files (a paused-but-idle run no longer blocks a delete).
fn ensure_idle_local(state: &AppState, files: &[String]) -> Result<(), &'static str> {
    let active = playing_files(state);
    if files.iter().any(|file| active.contains(file)) {
        return Err("track_is_playing");
    }
    if state
        .upgrade_runner
        .as_ref()
        .is_some_and(|runner| runner.busy())
    {
        return Err("library_task_active");
    }
    Ok(())
}

/// `std::path::absolute` with a fallback for the rare empty path.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The `.lrc` placement settings for `_selection`'s sidecar derivation.
fn lrc_settings(ctx: &LibraryContext, state: &AppState) -> LrcSettings {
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

// ── The request models ──────────────────────────────────────────────────

/// The `Selection` body: stored files and/or client sync ids (`trash.py`).
#[derive(Debug, Default)]
struct Selection {
    /// The stored library paths to move.
    files: Vec<String>,
    /// The client sync ids to resolve to paths.
    track_ids: Vec<String>,
}

/// Parse a bounded list of strings (`Selection`, `max_length=200`).
fn parse_string_list(body: &Value, key: &str) -> ApiResult<Vec<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            if items.len() > 200 {
                return Err(ApiError::Unprocessable(format!(
                    "{key} must have at most 200 items"
                )));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(text) => out.push(text.clone()),
                    _ => {
                        return Err(ApiError::Unprocessable(format!(
                            "{key} must be a list of text"
                        )));
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err(ApiError::Unprocessable(format!("{key} must be a list"))),
    }
}

/// Parse the `Selection` body (`trash.py:Selection`).
fn parse_selection(body: &Value) -> ApiResult<Selection> {
    Ok(Selection {
        files: parse_string_list(body, "files")?,
        track_ids: parse_string_list(body, "track_ids")?,
    })
}

/// Parse the `Confirmation` body (`min_length=20 max_length=100`).
fn parse_confirmation(body: &Value) -> ApiResult<String> {
    match body.get("confirmation") {
        Some(Value::String(text)) => {
            let length = text.chars().count();
            if !(20..=100).contains(&length) {
                return Err(ApiError::Unprocessable(
                    "confirmation must be between 20 and 100 characters".into(),
                ));
            }
            Ok(text.clone())
        }
        Some(_) => Err(ApiError::Unprocessable("confirmation must be text".into())),
        None => Err(ApiError::Unprocessable("confirmation is required".into())),
    }
}

/// Parse the `Items` body (`min_length=1 max_length=200`).
fn parse_items(body: &Value) -> ApiResult<Vec<String>> {
    match body.get("ids") {
        Some(Value::Array(items)) => {
            if items.is_empty() || items.len() > 200 {
                return Err(ApiError::Unprocessable(
                    "ids must have between 1 and 200 items".into(),
                ));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(text) => out.push(text.clone()),
                    _ => {
                        return Err(ApiError::Unprocessable("ids must be a list of text".into()));
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err(ApiError::Unprocessable("ids must be a list".into())),
        None => Err(ApiError::Unprocessable("ids is required".into())),
    }
}

/// The parsed `GET ''` query (`Query(0, ge=0)`, `Query(50, ge=1, le=100)`,
/// `Query('', max_length=200)`).
#[derive(Debug, Deserialize)]
struct ListingQuery {
    /// Skip this many items (default 0).
    #[serde(default)]
    offset: Option<String>,
    /// Return at most this many (default 50).
    #[serde(default)]
    limit: Option<String>,
    /// Filter by this substring (default empty).
    #[serde(default)]
    search: Option<String>,
}

/// Parse `offset` (`ge=0`).
fn parse_offset(raw: Option<&str>) -> ApiResult<usize> {
    match raw {
        None => Ok(0),
        Some(text) => {
            let value: i64 = text
                .trim()
                .parse()
                .map_err(|_| ApiError::Unprocessable("offset must be an integer".into()))?;
            if value < 0 {
                return Err(ApiError::Unprocessable("offset must be at least 0".into()));
            }
            Ok(value as usize)
        }
    }
}

/// Parse `limit` (`ge=1 le=100`).
fn parse_limit(raw: Option<&str>) -> ApiResult<usize> {
    match raw {
        None => Ok(50),
        Some(text) => {
            let value: i64 = text
                .trim()
                .parse()
                .map_err(|_| ApiError::Unprocessable("limit must be an integer".into()))?;
            if !(1..=100).contains(&value) {
                return Err(ApiError::Unprocessable(
                    "limit must be between 1 and 100".into(),
                ));
            }
            Ok(value as usize)
        }
    }
}

// ── `_selection` ────────────────────────────────────────────────────────

/// A refusal from [`selection`].
enum SelectionError {
    /// A stable code the preview job records (`item_not_found`, …).
    Code(&'static str),
    /// An unexpected store failure (`500`, recorded as `unavailable`).
    Internal(String),
}

impl SelectionError {
    /// The stable code a background preview job records.
    fn code(&self) -> &'static str {
        match self {
            SelectionError::Code(code) => code,
            SelectionError::Internal(_) => "unavailable",
        }
    }
}

/// Turn the request's files and sync ids into the rows the store previews
/// (`trash.py:_selection`).
async fn selection(
    state: &AppState,
    payload: &Selection,
) -> Result<Vec<TrashSelection>, SelectionError> {
    let Some(trash) = state.library_trash.clone() else {
        return Err(SelectionError::Code("unavailable"));
    };
    let ctx = library_context(state).await;
    let entries: HashMap<String, Entry> = list_library_entries(&ctx, true, None)
        .await
        .into_iter()
        .map(|entry| (entry.file.clone(), entry))
        .collect();

    let mut files: Vec<String> = payload.files.clone();
    for track_id in &payload.track_ids {
        let row = state
            .stores
            .library_sync
            .row_for(track_id)
            .await
            .map_err(|err| SelectionError::Internal(err.to_string()))?;
        let Some(row) = row else {
            return Err(SelectionError::Code("item_not_found"));
        };
        files.push(
            row.row
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        );
    }
    let mut seen: HashSet<String> = HashSet::new();
    files.retain(|file| seen.insert(file.clone()));
    if files.is_empty() || files.len() > 200 {
        return Err(SelectionError::Code("invalid_selection"));
    }
    ensure_idle_local(state, &files).map_err(SelectionError::Code)?;

    let ids = state
        .stores
        .library_sync
        .ids_for_paths(&files)
        .await
        .map_err(|err| SelectionError::Internal(err.to_string()))?;

    let lrc = lrc_settings(&ctx, state);
    let mut selected = Vec::with_capacity(files.len());
    for file in &files {
        let Some(entry) = entries.get(file) else {
            return Err(SelectionError::Code("item_not_found"));
        };
        let (root, relative) = library_file_root(
            file,
            &ctx.download_dir,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
        );
        let key = trash
            .roots()
            .iter()
            .find(|(_, value)| resolved(&value.path) == resolved(&root))
            .map(|(key, _)| key.clone());
        let Some(key) = key else {
            return Err(SelectionError::Code("unsupported_collection"));
        };
        let mut metadata = serde_json::to_value(entry).unwrap_or(Value::Null);
        match state.track_index.spotify_id_for_filename(file).await {
            Ok(Some(spotify_id)) if !spotify_id.is_empty() => {
                if let Value::Object(map) = &mut metadata {
                    map.insert("spotify_id".into(), Value::String(spotify_id));
                }
            }
            Ok(_) => {}
            Err(err) => return Err(SelectionError::Internal(err.to_string())),
        }

        // A `.lrc` kept in a dedicated lyrics tree (not beside the audio) is
        // moved along with its song, when that tree is one the trash covers.
        let audio_path = root.join(&relative);
        let configured_lrc = lrc_sidecar_path(&audio_path, &lrc);
        let beside = audio_path.with_extension("lrc");
        let mut extra_sidecars: Vec<SidecarRef> = Vec::new();
        if configured_lrc != beside && (configured_lrc.exists() || configured_lrc.is_symlink()) {
            let configured_abs = absolute(&configured_lrc);
            let lrc_key = trash
                .roots()
                .iter()
                .find(|(_, value)| configured_abs.starts_with(absolute(&value.path)))
                .map(|(key, _)| key.clone());
            let Some(lrc_key) = lrc_key else {
                return Err(SelectionError::Code("unsupported_lyrics_location"));
            };
            let side_root = trash
                .roots()
                .get(&lrc_key)
                .map(|value| absolute(&value.path))
                .unwrap_or_default();
            let side_relative = configured_abs
                .strip_prefix(&side_root)
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            extra_sidecars.push(SidecarRef {
                root_key: lrc_key,
                relative: side_relative,
            });
        }

        selected.push(TrashSelection {
            stored: file.clone(),
            root_key: key,
            relative,
            track_id: ids.get(file).cloned().unwrap_or_default(),
            metadata,
            extra_sidecars,
        });
    }
    Ok(selected)
}

// ── Background preview ──────────────────────────────────────────────────

/// Prepare a batch, re-checking the admin against the live account
/// (`trash.py:_prepare_preview`).
async fn prepare_preview(
    state: &AppState,
    payload: &Selection,
    user_id: i64,
) -> Result<Preview, &'static str> {
    let tracks = match selection(state, payload).await {
        Ok(tracks) => tracks,
        Err(err) => {
            if let SelectionError::Internal(message) = &err {
                tracing::warn!(error = %message, "trash: could not prepare the selection");
            }
            return Err(err.code());
        }
    };
    let current = state
        .stores
        .auth
        .get(user_id)
        .await
        .map_err(|_| "unavailable")?;
    match current {
        Some(found) if found.role == ROLE_ADMIN => {}
        _ => return Err("admin_access_revoked"),
    }
    let Some(trash) = state.library_trash.clone() else {
        return Err("unavailable");
    };
    trash
        .preview(user_id, &tracks)
        .await
        .map_err(|err| trash_error_code(&err))
}

/// Run one preview job, recording its outcome (`trash.py:_run_preview`).
async fn run_preview(state: AppState, job_id: String, payload: Selection, user_id: i64) {
    let Ok(_permit) = PREVIEW_SLOTS.acquire().await else {
        return;
    };
    let outcome = prepare_preview(&state, &payload, user_id).await;
    let mut jobs = PREVIEWS.lock().expect("trash previews lock");
    if let Some(job) = jobs.get_mut(&job_id) {
        job.state = match outcome {
            Ok(preview) => PreviewState::Ready(preview),
            Err(code) => PreviewState::Failed(code),
        };
    }
}

/// Drop non-preparing jobs older than [`PREVIEW_JOB_TTL`]
/// (`trash.py:_clean_preview_jobs`).
fn clean_preview_jobs() {
    let now = Instant::now();
    let mut jobs = PREVIEWS.lock().expect("trash previews lock");
    jobs.retain(|_, job| {
        job.state.is_preparing() || now.duration_since(job.created) <= PREVIEW_JOB_TTL
    });
}

// ── Worker, publishing and the watcher ──────────────────────────────────

/// The ids of the accounts that are still admins, read once per pass.
async fn admin_ids(state: &AppState) -> HashSet<i64> {
    match state.stores.auth.list().await {
        Ok(users) => users
            .into_iter()
            .filter(|user| user.role == ROLE_ADMIN)
            .map(|user| user.id)
            .collect(),
        Err(err) => {
            tracing::warn!(error = %err, "trash: could not re-check the admins");
            HashSet::new()
        }
    }
}

/// The work ids whose file is playing, so a pass holds them back
/// (`trash.py:_held_back`).
async fn held_back(state: &AppState, trash: &LibraryTrash) -> Option<HashSet<String>> {
    // Python returns `None` (hold every operation back) while the library
    // upgrade rewrites files; that runner is not ported, so a pass proceeds.
    let playing = playing_files(state);
    let files = match trash.work_files().await {
        Ok(files) => files,
        Err(err) => {
            tracing::warn!(error = %err, "trash: could not read the pending work files");
            return Some(HashSet::new());
        }
    };
    Some(
        files
            .into_iter()
            .filter(|(_, file)| playing.contains(file))
            .map(|(id, _)| id)
            .collect(),
    )
}

/// One bounded pass of the embedded worker (`trash.py:run_worker_pass`).
async fn run_worker_pass(state: &AppState, trash: &LibraryTrash) -> Vec<ProcessOutcome> {
    if trash.worker() != WorkerMode::Embedded {
        return Vec::new();
    }
    match trash.has_work().await {
        Ok(true) => {}
        Ok(false) => return Vec::new(),
        Err(err) => {
            tracing::warn!(error = %err, "trash: could not check for work");
            return Vec::new();
        }
    }
    let skip = match held_back(state, trash).await {
        Some(skip) => skip,
        None => return Vec::new(),
    };
    let admins = admin_ids(state).await;
    let authorized = move |user_id: i64| admins.contains(&user_id);
    match trash.process(WORKER_BATCH, &authorized, &skip).await {
        Ok(done) => {
            for row in &done {
                if !row.ok {
                    tracing::warn!(
                        id = %row.id,
                        error = row.error.as_deref().unwrap_or(""),
                        "trash operation stopped"
                    );
                }
            }
            done
        }
        Err(err) => {
            tracing::warn!(error = %err, "trash: the worker pass failed");
            Vec::new()
        }
    }
}

/// Publish the journal's changes to the library (`trash.py:publish_changes`).
///
/// Gated on the journal revision: nothing happens until the store bumped it, so
/// an idle watcher does no work. The paths cache has no Rust counterpart, so
/// the sync feed is refreshed and the two WebSocket frames are pushed instead.
async fn publish_changes(state: &AppState) {
    let Some(trash) = state.library_trash.clone() else {
        return;
    };
    let revision = match trash.revision().await {
        Ok(revision) => revision,
        Err(err) => {
            tracing::warn!(error = %err, "trash: could not read the journal revision");
            return;
        }
    };
    {
        let seen = REVISION_SEEN.lock().expect("trash revision lock");
        if *seen == Some(revision) {
            return;
        }
    }
    state.visibility.invalidate().await;
    let ctx = library_context(state).await;
    let entries = list_library_entries(&ctx, true, None).await;
    let inputs: Vec<_> = entries.iter().map(sync_input).collect();
    if let Err(err) = state.stores.library_sync.refresh(&inputs).await {
        tracing::warn!(error = %err, "trash: could not refresh the sync feed");
    }
    state.hub.send_all(&crate::ws::library_changed_frame());
    state.hub.send_all(&crate::ws::playlists_changed_frame());
    *REVISION_SEEN.lock().expect("trash revision lock") = Some(revision);
}

/// Run the watcher now: a request just queued work for it (`trash.py:wake_worker`).
fn wake_worker() {
    WAKE.notify_one();
}

/// Watch the trash: publish the journal's changes and, with the embedded
/// worker, carry out the queued moves, restores and expiries
/// (`trash.py:watch_trash`).
pub(crate) async fn watch_trash(state: AppState) {
    loop {
        let mut did_work = false;
        if let Some(trash) = state.library_trash.clone()
            && trash.worker() == WorkerMode::Embedded
        {
            did_work = !run_worker_pass(&state, &trash).await.is_empty();
        }
        publish_changes(&state).await;
        if did_work {
            // More may be waiting: don't sit out the interval.
            continue;
        }
        let _ = tokio::time::timeout(Duration::from_secs_f64(WATCH_SECONDS), WAKE.notified()).await;
    }
}

// ── The routes ──────────────────────────────────────────────────────────

/// `GET /api/v1/library/trash/capabilities` — whether this build covers a
/// trash and who may use it (`API-21-01`).
async fn capabilities(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Json<Value> {
    let enabled = state.library_trash.is_some();
    let admin = require_admin(&state, &principal).await.is_ok();
    Json(json!({
        "can_manage": enabled && admin,
        "enabled": enabled,
        "retention_days": RETENTION_DAYS,
    }))
}

/// `POST /api/v1/library/trash/preview` — start preparing a batch, answered
/// `202` (`API-21-02`).
async fn preview(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = require_admin(&state, &principal).await?;
    trash_store(&state)?;
    let body = read_json(request).await;
    let payload = parse_selection(&body)?;
    if payload.files.is_empty() && payload.track_ids.is_empty() {
        return Err(conflict("invalid_selection"));
    }
    clean_preview_jobs();
    {
        let jobs = PREVIEWS.lock().expect("trash previews lock");
        if jobs
            .values()
            .any(|job| job.user_id == user && job.state.is_preparing())
        {
            return Err(conflict("preview_busy"));
        }
        if jobs.values().filter(|job| job.state.is_preparing()).count() >= 4 {
            return Err(coded(StatusCode::TOO_MANY_REQUESTS, "preview_busy"));
        }
    }
    let job_id = random_token(32);
    PREVIEWS.lock().expect("trash previews lock").insert(
        job_id.clone(),
        PreviewJob {
            user_id: user,
            state: PreviewState::Preparing,
            created: Instant::now(),
        },
    );
    let spawned_state = state.clone();
    let spawned_id = job_id.clone();
    tokio::spawn(async move {
        run_preview(spawned_state, spawned_id, payload, user).await;
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "request_id": job_id, "state": "preparing" })),
    ))
}

/// `GET /api/v1/library/trash/preview/{job_id}` — the prepared batch, still
/// preparing, or refused (`API-21-03`).
async fn preview_status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(job_id): UrlPath<String>,
) -> ApiResult<Json<Value>> {
    let user = require_admin(&state, &principal).await?;
    clean_preview_jobs();
    let job = {
        let jobs = PREVIEWS.lock().expect("trash previews lock");
        match jobs.get(&job_id) {
            Some(job) if job.user_id == user => Some(job.state.clone()),
            _ => None,
        }
    };
    let Some(job) = job else {
        return Err(coded(StatusCode::NOT_FOUND, "preview_unavailable"));
    };
    match job {
        PreviewState::Failed(code) => Err(conflict(code)),
        PreviewState::Ready(preview) => Ok(Json(json!({ "state": "ready", "preview": preview }))),
        PreviewState::Preparing => Ok(Json(json!({ "state": "preparing" }))),
    }
}

/// `POST /api/v1/library/trash/confirm` — confirm a prepared batch into the
/// queue, answered `202` (`API-21-04`).
async fn confirm(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let user = require_admin(&state, &principal).await?;
    let body = read_json(request).await;
    let confirmation = parse_confirmation(&body)?;
    let trash = trash_store(&state)?;
    let files = trash
        .confirmation_files(user, &confirmation)
        .await
        .map_err(trash_error)?;
    ensure_idle_local(&state, &files).map_err(conflict)?;
    let ids = trash
        .confirm(user, &confirmation)
        .await
        .map_err(trash_error)?;
    publish_changes(&state).await;
    wake_worker();
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "library_trash_requested",
        &ids.len().to_string(),
        None,
    )
    .await;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "ids": ids, "state": "pending" })),
    ))
}

/// `GET /api/v1/library/trash` — the journal page, newest first (`API-21-05`).
async fn listing(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<ListingQuery>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let trash = trash_store(&state)?;
    let offset = parse_offset(params.offset.as_deref())?;
    let limit = parse_limit(params.limit.as_deref())?;
    let search = params.search.unwrap_or_default();
    if search.chars().count() > 200 {
        return Err(ApiError::Unprocessable(
            "search must be at most 200 characters".into(),
        ));
    }
    publish_changes(&state).await;
    let result = trash
        .list(offset, limit, &search)
        .await
        .map_err(trash_error)?;
    Ok(Json(serde_json::to_value(result).unwrap_or(Value::Null)))
}

/// `GET /api/v1/library/trash/exclusions` — the purged items whose identity is
/// still held back (`API-21-06`).
async fn exclusions(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let trash = trash_store(&state)?;
    let items: Vec<TrashItem> = trash.exclusions().await.map_err(trash_error)?;
    Ok(Json(json!({ "items": items })))
}

/// `POST /api/v1/library/trash/restore` — put a set of items back, answered
/// `202` (`API-21-07`).
async fn restore(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let user = require_admin(&state, &principal).await?;
    let body = read_json(request).await;
    let ids = parse_items(&body)?;
    let trash = trash_store(&state)?;
    trash
        .request_restore(&ids, user)
        .await
        .map_err(trash_error)?;
    wake_worker();
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        "library_trash_restore_requested",
        &ids.len().to_string(),
        None,
    )
    .await;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "state": "restore_pending" })),
    ))
}

/// `POST /api/v1/library/trash/allow-download` — allow new downloads of an
/// identified song again (`API-21-08`).
async fn allow_download(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let body = read_json(request).await;
    let ids = parse_items(&body)?;
    let trash = trash_store(&state)?;
    trash.allow_download(&ids).await.map_err(trash_error)?;
    publish_changes(&state).await;
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/v1/library/trash/retry` — re-queue failed operations, answered
/// `202` (`API-21-09`).
async fn retry(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = require_admin(&state, &principal).await?;
    let body = read_json(request).await;
    let ids = parse_items(&body)?;
    let trash = trash_store(&state)?;
    trash.retry(&ids, user).await.map_err(trash_error)?;
    wake_worker();
    Ok((StatusCode::ACCEPTED, Json(json!({ "state": "pending" }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};
    use downtify_library::trash::{TrashRoot, WorkerMode};

    use crate::auth::PrincipalKind;

    /// A state over a fresh temp volume pair, with every schema created and a
    /// `music` trash covering the download folder.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-trash-route-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let download_dir = dir.join("downloads");
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let paths = Paths {
            download_dir: download_dir.clone(),
            database_dir: data_dir.clone(),
            ytdlp_dir: data_dir.join("ytdlp"),
            web_gui_location: data_dir.join("dist"),
        };
        let db = Db::new(DatabaseSettings::sqlite_default(data_dir));
        let mut state = AppState::new(paths, db.clone());
        state.stores.ensure_schemas().await.unwrap();
        state.track_index.ensure_schema().await.unwrap();
        state.monitor.ensure_schema().await.unwrap();
        let trash = LibraryTrash::new(
            db,
            HashMap::from([("music".to_string(), TrashRoot::new(&download_dir))]),
            WorkerMode::Embedded,
        );
        trash.ensure_schema().await.unwrap();
        state.library_trash = Some(std::sync::Arc::new(trash));
        (state, dir)
    }

    /// A principal of *kind* with the given role.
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

    #[test]
    fn the_selection_body_bounds_follow_the_model() {
        assert!(parse_selection(&json!({})).unwrap().files.is_empty());
        assert_eq!(
            parse_selection(&json!({ "files": ["a.mp3"] }))
                .unwrap()
                .files
                .len(),
            1
        );
        assert!(parse_selection(&json!({ "track_ids": ["t1"] })).is_ok());
        // Items must be text, and bounded at 200.
        assert!(parse_selection(&json!({ "files": [1] })).is_err());
        let many: Vec<Value> = (0..201).map(|i| json!(format!("f{i}.mp3"))).collect();
        assert!(parse_selection(&json!({ "files": many })).is_err());
        assert!(parse_selection(&json!({ "files": "nope" })).is_err());
    }

    #[test]
    fn the_confirmation_and_items_bounds_follow_the_model() {
        assert!(parse_confirmation(&json!({ "confirmation": "x".repeat(20) })).is_ok());
        assert!(parse_confirmation(&json!({ "confirmation": "x".repeat(19) })).is_err());
        assert!(parse_confirmation(&json!({ "confirmation": "x".repeat(101) })).is_err());
        assert!(parse_confirmation(&json!({})).is_err());
        assert!(parse_confirmation(&json!({ "confirmation": 1 })).is_err());

        assert!(parse_items(&json!({ "ids": ["a"] })).is_ok());
        assert!(parse_items(&json!({ "ids": [] })).is_err());
        let many: Vec<Value> = (0..201).map(|i| json!(format!("id{i}"))).collect();
        assert!(parse_items(&json!({ "ids": many })).is_err());
        assert!(parse_items(&json!({ "ids": [1] })).is_err());
        assert!(parse_items(&json!({})).is_err());
    }

    #[test]
    fn the_listing_query_bounds_follow_the_model() {
        assert_eq!(parse_offset(None).unwrap(), 0);
        assert_eq!(parse_offset(Some("5")).unwrap(), 5);
        assert!(parse_offset(Some("-1")).is_err());
        assert!(parse_offset(Some("nope")).is_err());

        assert_eq!(parse_limit(None).unwrap(), 50);
        assert_eq!(parse_limit(Some("1")).unwrap(), 1);
        assert_eq!(parse_limit(Some("100")).unwrap(), 100);
        assert!(parse_limit(Some("0")).is_err());
        assert!(parse_limit(Some("101")).is_err());
        assert!(parse_limit(Some("nope")).is_err());
    }

    #[test]
    fn a_store_refusal_maps_onto_the_api() {
        // A coded refusal is a `409` with the code beneath `detail`.
        match trash_error(TrashError::ItemNotFound) {
            ApiError::Coded { status, code } => {
                assert_eq!(status, StatusCode::CONFLICT);
                assert_eq!(code, "item_not_found");
            }
            other => panic!("expected a coded refusal, got {other:?}"),
        }
        // An io failure is the retryable `503`.
        match trash_error(TrashError::Io("boom".into())) {
            ApiError::Coded { status, code } => {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(code, "filesystem_unavailable");
            }
            other => panic!("expected a coded failure, got {other:?}"),
        }
        // A journal failure is a `500`.
        assert!(matches!(
            trash_error(TrashError::Storage("db".into())),
            ApiError::Internal(_)
        ));
    }

    #[tokio::test]
    async fn the_admin_gate_rejects_a_non_admin() {
        let (state, dir) = state("gate").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();

        // A signed URL is never an administrator.
        let signed = principal(PrincipalKind::Signed, ROLE_ADMIN);
        assert!(matches!(
            require_admin(&state, &signed).await,
            Err(ApiError::Coded {
                code: "admin_required",
                ..
            })
        ));

        // A signed-in user whose role is not admin is refused too.
        let user = principal(PrincipalKind::Session, "user");
        assert!(require_admin(&state, &user).await.is_err());

        // An administrator passes.
        let admin = principal(PrincipalKind::Session, ROLE_ADMIN);
        assert_eq!(require_admin(&state, &admin).await.unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn capabilities_are_account_specific() {
        let (mut state, dir) = state("caps").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();
        let admin = principal(PrincipalKind::Session, ROLE_ADMIN);

        let value = capabilities(State(state.clone()), Extension(admin.clone()))
            .await
            .0;
        assert_eq!(value.get("can_manage"), Some(&json!(true)));
        assert_eq!(value.get("enabled"), Some(&json!(true)));
        assert_eq!(value.get("retention_days"), Some(&json!(RETENTION_DAYS)));

        let user = principal(PrincipalKind::Session, "user");
        let value = capabilities(State(state.clone()), Extension(user)).await.0;
        assert_eq!(value.get("can_manage"), Some(&json!(false)));
        assert_eq!(value.get("enabled"), Some(&json!(true)));

        // With the trash off, `enabled` and `can_manage` are both false, even
        // for an administrator.
        state.library_trash = None;
        let value = capabilities(State(state.clone()), Extension(admin)).await.0;
        assert_eq!(value.get("enabled"), Some(&json!(false)));
        assert_eq!(value.get("can_manage"), Some(&json!(false)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_selection_refuses_what_it_cannot_place() {
        let (state, dir) = state("selection").await;

        // An empty selection is refused before anything is looked up.
        let empty = selection(&state, &Selection::default()).await;
        assert!(matches!(
            empty,
            Err(SelectionError::Code("invalid_selection"))
        ));

        // A file that is not in the library is `item_not_found`.
        let missing = selection(
            &state,
            &Selection {
                files: vec!["missing.flac".into()],
                track_ids: Vec::new(),
            },
        )
        .await;
        assert!(matches!(
            missing,
            Err(SelectionError::Code("item_not_found"))
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_build_without_a_trash_answers_trash_not_configured() {
        let (mut state, dir) = state("off").await;
        state.library_trash = None;
        match trash_store(&state) {
            Err(ApiError::Coded { status, code }) => {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(code, "trash_not_configured");
            }
            Ok(_) => panic!("expected a coded refusal, got a store"),
            Err(other) => panic!("expected a coded refusal, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn nothing_playing_leaves_an_operation_free() {
        let (state, dir) = state("idle").await;
        assert!(ensure_idle_local(&state, &["song.flac".to_string()]).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    // ── Mirrors of `tests/test_trash_embedded.py` (the embedded worker) ──

    /// A `TrashSelection` for `file` under the `music` root, the shape the
    /// route builds before calling [`LibraryTrash::preview`].
    fn a_song(file: &str) -> TrashSelection {
        TrashSelection {
            stored: file.to_string(),
            root_key: "music".to_string(),
            relative: file.to_string(),
            track_id: "stable-id".to_string(),
            metadata: json!({
                "title": "Track",
                "artist": "Artist",
                "album": "Album",
            }),
            extra_sidecars: Vec::new(),
        }
    }

    /// Write `Artist/track.flac`, confirm its move, and hand back the file and
    /// the item id.
    async fn confirm_a_song(state: &AppState) -> (std::path::PathBuf, String) {
        let audio = state.paths.download_dir.join("Artist/track.flac");
        std::fs::create_dir_all(audio.parent().unwrap()).unwrap();
        std::fs::write(&audio, b"original audio").unwrap();
        let trash = trash_store(state).unwrap();
        let preview = trash
            .preview(1, &[a_song("Artist/track.flac")])
            .await
            .unwrap();
        let ids = trash.confirm(1, &preview.confirmation).await.unwrap();
        (audio, ids[0].clone())
    }

    #[tokio::test]
    async fn the_embedded_worker_moves_what_was_confirmed() {
        let (state, dir) = state("worker-moves").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();
        let trash = trash_store(&state).unwrap();
        // Nothing to do before anything is confirmed.
        assert!(run_worker_pass(&state, &trash).await.is_empty());
        let (audio, id) = confirm_a_song(&state).await;
        assert!(trash.has_work().await.unwrap());
        let done = run_worker_pass(&state, &trash).await;
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].id, id);
        assert!(done[0].ok, "{done:?}");
        assert!(!audio.exists());
        assert!(!trash.has_work().await.unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_embedded_worker_holds_back_a_song_that_is_playing() {
        let (state, dir) = state("worker-playing").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();
        let trash = trash_store(&state).unwrap();
        let (audio, _) = confirm_a_song(&state).await;
        state.now_playing.report(crate::now_playing::Report {
            user_id: 1,
            username: "u".into(),
            player: "p".into(),
            client: "browser".into(),
            state: "playing".into(),
            track: json!({ "file": "Artist/track.flac" }),
            position: 0.0,
            ip: "127.0.0.1".into(),
            queue: None,
            volume: None,
        });
        // Held back while the song is playing.
        assert!(run_worker_pass(&state, &trash).await.is_empty());
        assert!(audio.exists());
        // Once the player goes quiet the pass moves it.
        state.now_playing.forget_user(1);
        assert!(run_worker_pass(&state, &trash).await[0].ok);
        assert!(!audio.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_embedded_worker_rechecks_the_admin() {
        let (state, dir) = state("worker-revoked").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();
        // A second admin, so the first may be demoted.
        state
            .stores
            .auth
            .create("admin2", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();
        let trash = trash_store(&state).unwrap();
        let (audio, id) = confirm_a_song(&state).await;
        // The account that asked is no longer an admin when the pass runs.
        state
            .stores
            .auth
            .update(1, None, Some("user"))
            .await
            .unwrap();
        let done = run_worker_pass(&state, &trash).await;
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].id, id);
        assert!(!done[0].ok);
        assert_eq!(done[0].error.as_deref(), Some("admin_access_revoked"));
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_external_worker_leaves_files_alone() {
        let (mut state, dir) = state("worker-external").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();
        // Swap the embedded worker for an external one: the app then only
        // records what to do.
        let external = LibraryTrash::new(
            state.db.clone(),
            HashMap::from([(
                "music".to_string(),
                TrashRoot::new(&state.paths.download_dir),
            )]),
            WorkerMode::External,
        );
        external.ensure_schema().await.unwrap();
        state.library_trash = Some(Arc::new(external));
        let trash = trash_store(&state).unwrap();
        let (audio, _) = confirm_a_song(&state).await;
        assert!(run_worker_pass(&state, &trash).await.is_empty());
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
