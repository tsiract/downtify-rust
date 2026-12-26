//! Check and upgrade playlist and album pictures (`API-33`), admins only.
//!
//! Ports `downtify/web/routes/covers.py` (prefix `/api/covers`):
//!
//! * `GET  /check` — the running or last check (`API-33-01`);
//! * `POST /check` — `{"look_only": true}` lists what could be bigger and
//!   writes nothing, `false` also replaces those pictures; it takes its turn
//!   with the other big library jobs (`202` while waiting) (`API-33-02`);
//! * `POST /check/stop` — stop after the playlist or album in hand.
//!
//! The engine itself lives in [`downtify_library::cover_check`]; this module
//! supplies it the two lists of targets (a watched playlist's saved picture,
//! an album folder's `cover.jpg`) and registers the `cover_upgrade` kind so
//! the coordinator gives it a turn after a restart or when the Maintenance
//! page asks (`API-36`).
//!
//! Every route answers admins only. The auth scope table classifies the whole
//! `/api/` tree as `Client`, so the middleware does not turn a non-admin away:
//! each handler re-checks the role the way Python's `admin_user` does (a
//! signed-in browser, a paired app or anyone while sign-in is off — never a
//! signed URL, and the account must still be an admin). A refusal is
//! `403 {"detail": {"code": "admin_required"}}`.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * the playlist targets are listed by an async call (`list_playlists`),
//!   where Python's store is blocking — the whole listing runs in the check's
//!   task either way;
//! * `library_context` mints no metadata cache (Python passes
//!   `state.metadata_cache`): the Rust state has no such store, so `cover_px`
//!   comes from the listing read.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Extension, Request, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use downtify_core::naming::casefold;
use downtify_core::paths::locate_library_file;
use downtify_library::cover_check::{self, Prepare};
use downtify_library::library_context::{
    LibraryContext, library_context_from_state, list_library_entries,
};
use downtify_library::storage_scan::ALBUM_COVER_FILENAME;
use downtify_monitor::{
    KIND_PLAYLIST, SOURCE_DEEZER, SOURCE_SPOTIFY, SOURCE_YOUTUBE_MUSIC, fetch_playlist_cover_url,
    saved_watch_cover,
};
use downtify_tagging::cover_upgrade::{AlbumTarget, Lookup, PlaylistTarget};

use crate::auth::{Principal, PrincipalKind, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::maintenance::coordinator::RequestError;
use crate::maintenance::gate::{self, Answer};
use crate::maintenance::jobs::{self, Build, JobSpec, Options, Start, StartError};
use crate::routes::api_path;
use crate::state::AppState;

/// The cover routes (`API-33`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/covers/check"),
            get(check_status).post(check_start),
        )
        .route(&api_path("/covers/check/stop"), post(check_stop))
}

/// Watches whose picture comes from a service that has one
/// (`_SOURCES_WITH_PICTURES`).
const SOURCES_WITH_PICTURES: [&str; 3] = [SOURCE_SPOTIFY, SOURCE_YOUTUBE_MUSIC, SOURCE_DEEZER];

/// Register this kind's start so the coordinator can run it after a restart
/// or from the Maintenance page (`jobs.register(...)`, at module import in
/// Python). `state` is captured because the target listing needs it — Python
/// reads its module-global `app_state.state`.
pub fn configure(state: &AppState) {
    let state = state.clone();
    let build: Build = Arc::new(move |options: &Options| {
        let look_only = look_only_of(options);
        let state = state.clone();
        let start: Start = Box::new(move || starter(&state, look_only));
        Ok(start)
    });
    jobs::register(
        JobSpec::new(
            "cover_upgrade",
            "Upgrade playlist and album covers",
            "Maintenance",
            "covers",
            "Covers",
        )
        .with_build(build)
        // Listing the library can take a while: a worker thread.
        .with_on_loop(false)
        // The Doctor shows the check (its "Covers" section).
        .with_section("doctor"),
    );
}

/// `bool(options.get('look_only', False))`.
fn look_only_of(options: &Options) -> bool {
    options
        .get("look_only")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `_lookup`: a closure asking the watch's service for its picture address.
fn lookup(source: &str, playlist_id: String) -> Lookup {
    let source = source.to_string();
    Arc::new(move || {
        let source = source.clone();
        let playlist_id = playlist_id.clone();
        Box::pin(async move { fetch_playlist_cover_url(&source, &playlist_id).await })
    })
}

/// Every watched playlist with a picture saved beside its M3U
/// (`playlist_targets`, without Python's `db is None` guard — the monitor
/// store always exists here).
async fn playlist_targets(state: &AppState) -> Result<Vec<PlaylistTarget>, String> {
    let organize = state.settings.flag("organize_by_artist", true)
        || state.settings.flag("organize_by_album", true);
    let download_dir = state.paths.download_dir.clone();
    let watches = state
        .monitor
        .list_playlists(None)
        .await
        .map_err(|err| err.to_string())?;
    let mut out: Vec<PlaylistTarget> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for watch in watches {
        if watch.kind != KIND_PLAYLIST {
            continue;
        }
        let source = watch.source();
        if !SOURCES_WITH_PICTURES.contains(&source) {
            continue;
        }
        let Some(path) = saved_watch_cover(&download_dir, organize, &watch) else {
            continue;
        };
        if !seen.insert(path.to_string_lossy().into_owned()) {
            continue;
        }
        out.push(PlaylistTarget {
            name: watch.name.clone(),
            m3u_path: path,
            lookup: lookup(source, watch.spotify_id.clone()),
        });
    }
    Ok(out)
}

/// Every folder in the download folder that has a `cover.jpg` and songs, with
/// each song's cover size as the library listing knows it (`album_targets`).
/// Folders of an existing music folder (Settings > Library) are the owner's
/// and are left out.
async fn album_targets(state: &AppState) -> Vec<AlbumTarget> {
    let ctx = library_context(state).await;
    let root = ctx
        .download_dir
        .canonicalize()
        .unwrap_or_else(|_| ctx.download_dir.clone());
    let mut folders: HashMap<PathBuf, Vec<(PathBuf, i64)>> = HashMap::new();
    for entry in list_library_entries(&ctx, true, None).await {
        let stored = entry.file.trim();
        if stored.is_empty() {
            continue;
        }
        let Some(full) = locate_library_file(
            stored,
            &ctx.download_dir,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
        ) else {
            continue;
        };
        let Some(folder) = full.parent().map(PathBuf::from) else {
            continue;
        };
        // A folder that walks out of the music root (`OSError` -> False).
        let inside = folder
            .canonicalize()
            .map(|resolved| resolved.starts_with(&root))
            .unwrap_or(false);
        if !inside || folder == root {
            continue;
        }
        folders
            .entry(folder)
            .or_default()
            .push((full, entry.cover_px));
    }
    let mut out: Vec<AlbumTarget> = Vec::new();
    for (folder, songs) in folders {
        if !folder.join(ALBUM_COVER_FILENAME).is_file() {
            continue;
        }
        // `folder.relative_to(root).as_posix()`, else `folder.name`.
        let name = folder
            .canonicalize()
            .ok()
            .and_then(|resolved| {
                resolved
                    .strip_prefix(&root)
                    .ok()
                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            })
            .unwrap_or_else(|| {
                folder
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        out.push(AlbumTarget {
            folder,
            name,
            songs,
        });
    }
    out.sort_by_key(|target| casefold(&target.name));
    out
}

/// The library context for a cover check (`services.state.library_context`).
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

/// `_prepare`: list the targets, then let the check walk them.
fn prepare_for(state: &AppState) -> Prepare {
    let state = state.clone();
    Arc::new(move || {
        let state = state.clone();
        Box::pin(async move {
            let playlists = playlist_targets(&state).await?;
            let albums = album_targets(&state).await;
            Ok((playlists, albums))
        })
    })
}

/// `starter`: a start that begins a check. `Err` when one already runs.
fn starter(state: &AppState, look_only: bool) -> Result<Value, StartError> {
    let prepare = prepare_for(state);
    cover_check::check()
        .start(prepare, look_only)
        .map_err(|text| StartError::Refused { text, code: None })
}

/// `refuse_if_running`: a `409` while a check runs.
pub(crate) fn refuse_if_running() -> ApiResult<()> {
    if cover_check::check().active() {
        return Err(ApiError::Conflict {
            detail: "A cover check is already running".to_string(),
            code: None,
        });
    }
    Ok(())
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

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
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

// ── Handlers ────────────────────────────────────────────────────────────

/// `GET /check`: the running or last check.
async fn check_status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    Ok(Json(cover_check::check().status()))
}

/// `POST /check`: start a check (its turn with the other big jobs).
async fn check_start(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_admin(&state, &principal).await?;
    refuse_if_running()?;
    let payload = read_json(request).await;
    let look_only = payload
        .get("look_only")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    tracing::info!(look_only, "cover check started");
    let start: Start = Box::new({
        let state = state.clone();
        move || starter(&state, look_only)
    });
    match gate::run(
        "cover_upgrade",
        Some(start),
        Some(json!({ "look_only": look_only })),
        Some(false),
        false,
    )
    .await
    {
        Ok(Answer::Started(value)) => Ok((StatusCode::OK, Json(value))),
        Ok(Answer::Waiting(value)) => Ok((StatusCode::ACCEPTED, Json(value))),
        Err(err) => Err(gate_error(err)),
    }
}

/// `POST /check/stop`: stop after the playlist or album in hand.
async fn check_stop(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    cover_check::check().stop();
    Ok(Json(cover_check::check().status()))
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
            "downtify-covers-route-{tag}-{}-{:?}",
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

    #[tokio::test]
    async fn the_cover_check_is_registered_for_the_maintenance_line() {
        let _guard = jobs::RegistryGuard::hold();
        let (state, dir) = state("register").await;

        configure(&state);

        let spec = jobs::get("cover_upgrade").expect("the kind is registered");
        assert_eq!(spec.kind, "cover_upgrade");
        assert_eq!(spec.title, "Upgrade playlist and album covers");
        assert_eq!(spec.task_kind, "covers");
        assert_eq!(spec.task_title_prefix, "Covers");
        // Listing the library can block, so the start runs off the loop.
        assert!(!spec.on_loop);
        // The Doctor shows the check.
        assert_eq!(spec.section, "doctor");
        // A default spec cannot rebuild; this one can.
        assert!((*spec.build)(&json!({})).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_saved_options_choose_look_only() {
        // The Maintenance page sends none: its button upgrades.
        assert!(!look_only_of(&json!({})));
        assert!(look_only_of(&json!({ "look_only": true })));
        assert!(!look_only_of(&json!({ "look_only": false })));
    }

    #[test]
    fn a_refused_start_is_a_conflict() {
        let error = gate_error(RequestError::Start(StartError::Refused {
            text: "A cover check is already running".to_string(),
            code: None,
        }));
        match error {
            ApiError::Conflict { detail, code } => {
                assert_eq!(detail, "A cover check is already running");
                assert!(code.is_none());
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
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
}
