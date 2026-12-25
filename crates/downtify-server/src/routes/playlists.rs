//! The playlist API (`API-09`, `API-20`): the owner- and visibility-aware
//! playlist surface, over the [`Playlists`] store.
//!
//! This is the native half of `downtify/web/routes/playlists.py` (the
//! `/api/library/playlists*` family) and the follow/unfollow half of
//! `downtify/web/routes/mobile.py` (`/api/v1/playlists/*`). It settles the
//! maintainers' playlist deviations **once**, at the surface every client reads:
//!
//! * `DEV-15` — names are **per user** (`create`/`rename` answer a clear `409`
//!   on a duplicate for the same owner, never a silent success);
//! * `DEV-16` — the listing carries `owner` and `visibility`, and a `public`
//!   playlist is listed for every signed-in user (an admin sees all);
//! * `DEV-17` — `delete`/`rename`/`visibility` are **owner-only**, and a
//!   non-owner **leaves** a playlist via `DELETE /api/v1/playlists/follow`
//!   (recorded per user, attributable through the activity log, never a
//!   blacklist);
//! * `DEV-18` — a leave never rewrites the owner's `visibility`; a `public`
//!   playlist stays `public` and still shows to users added later.
//!
//! **Deferred, and why** (the store is complete; these need services of later
//! slices): the cover routes (`API-09-02`/`03`), the external-import family
//! (`API-09-04`/`05`), copy/detach (`API-09-14`/`15`), details/diagnostics
//! (`API-09-16`/`17`), hidden songs (`API-09-18`/`19`), saved links
//! (`API-09-10`…`12`) and the batches/incomplete family (`API-09-21`…`26`).
//! The `track_ids` the mobile listing carries are the sync id scheme
//! (`server.sync.ids_for_paths`), which is not ported — the listing returns an
//! empty `track_ids` and the `files` it can resolve. `new`/`hidden_count` are
//! `false`/`0` until the share "seen" marker and the hidden-songs store land.

use crate::routes::api_path;
use std::collections::{HashMap, HashSet};

use axum::extract::{Extension, Query, Request, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_core::naming::file_name_key;
use downtify_db::store::{
    Playlist, PlaylistRow as StoreRow, PlaylistTrack, Playlists, valid_visibility,
};
use downtify_tagging::m3u;

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Longest playlist name a caller may set (`manual.MAX_NAME_LENGTH`).
const MAX_PLAYLIST_NAME_LEN: usize = 120;
/// Most tracks one edit may add or remove (`manual.MAX_TRACKS_PER_EDIT`).
const MAX_TRACKS_PER_EDIT: usize = 10_000;
/// The admin switch that gates sharing (`access.sharing_enabled`).
const ALLOW_PLAYLIST_SHARING: &str = "allow_playlist_sharing";

/// The playlist write routes, plus the mobile follow/unfollow pair.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/library/playlists"), post(create))
        .route(&api_path("/library/playlists/tracks"), post(edit_tracks))
        .route(&api_path("/library/playlists/order"), put(reorder))
        .route(&api_path("/library/playlists/rename"), post(rename))
        .route(&api_path("/library/playlists/favorite"), put(favorite))
        .route(&api_path("/library/playlists/visibility"), put(visibility))
        .route(&api_path("/library/playlist"), delete(delete_playlist))
        .route(
            &api_path("/v1/playlists/follow"),
            post(follow).delete(unfollow),
        )
        .route(&api_path("/v1/playlists/seen"), post(seen))
        .route(&api_path("/v1/usernames"), get(list_usernames))
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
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

/// `str(payload.get(key) or '')` the way Python renders it.
fn text_field(payload: &Value, key: &str) -> String {
    match payload.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(value) if !truthy(value) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => if *flag { "True" } else { "False" }.into(),
        Some(other) => other.to_string(),
    }
}

/// The list of strings under `key` (`[]` for anything that is not a list).
fn string_list(payload: &Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| match item {
                    Value::String(text) => text.trim().to_string(),
                    other => other.to_string(),
                })
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The signed-in user id, or `401` (`_require_playlist_writer`).
fn require_user(principal: &Principal) -> Result<i64, ApiError> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    Ok(principal.user_id)
}

/// `409` for a name the owner already holds (`DEV-15`).
fn name_exists() -> ApiError {
    ApiError::Conflict {
        detail: "A playlist with that name already exists".into(),
        code: None,
    }
}

/// Validate a playlist name (`manual`: at most 120 characters).
fn valid_name(name: &str) -> Result<(), ApiError> {
    if name.trim().is_empty() || name.chars().count() > MAX_PLAYLIST_NAME_LEN {
        return Err(ApiError::BadRequest(
            "Enter a name of at most 120 characters".into(),
        ));
    }
    Ok(())
}

/// Every account's `username -> id` and `id -> username`, for the visibility
/// routes (`access.resolve_usernames`).
async fn usernames(state: &AppState) -> ApiResult<(HashMap<String, i64>, HashMap<i64, String>)> {
    let users = state.stores.auth.list().await.map_err(internal)?;
    let mut by_name = HashMap::new();
    let mut by_id = HashMap::new();
    for user in users {
        by_name.insert(user.username.to_lowercase(), user.id);
        by_id.insert(user.id, user.username);
    }
    Ok((by_name, by_id))
}

/// The playlist store.
fn store(state: &AppState) -> &Playlists {
    &state.stores.playlists
}

/// The caller's own playlist named *name*, if any.
async fn own_by_name(state: &AppState, user: i64, name: &str) -> ApiResult<Option<Playlist>> {
    store(state).get_by_name(user, name).await.map_err(internal)
}

/// Every playlist visible to the caller, matching *name* (case/space folded).
///
/// The caller's own wins; otherwise the first visible one is returned
/// (`DEV-16`: a `public` or shared playlist is visible to a non-owner).
async fn visible_by_name(
    state: &AppState,
    principal: &Principal,
    name: &str,
) -> ApiResult<Option<StoreRow>> {
    let key = file_name_key(name);
    let rows = store(state)
        .list_for(principal.user_id, principal.is_admin())
        .await
        .map_err(internal)?;
    let mut fallback: Option<StoreRow> = None;
    for row in rows {
        if row.playlist.name_key != key {
            continue;
        }
        if row.mine {
            return Ok(Some(row));
        }
        fallback.get_or_insert(row);
    }
    Ok(fallback)
}

/// Tell every page the playlist set changed (`announce_playlists_changed`).
fn announce(state: &AppState) {
    state.hub.send_all(&crate::ws::playlists_changed_frame());
}

/// Write (or refresh) a manual playlist's M3U on disk, best-effort.
///
/// The store is the source of truth (`DEV-16`); the M3U is a side artifact a
/// media server picks up. A failure is logged, never fatal.
fn write_manual_m3u(state: &AppState, name: &str, files: &[String]) {
    let entries: Vec<m3u::M3uEntry> = files
        .iter()
        .map(|file| m3u::M3uEntry {
            filename: file.clone(),
            ..Default::default()
        })
        .collect();
    if let Err(err) = m3u::write_m3u(
        &state.paths.download_dir,
        name,
        &entries,
        None,
        None,
        &[],
        true,
        true,
    ) {
        tracing::warn!(%err, name, "could not write the playlist M3U");
    }
}

/// Remove a playlist's M3U from disk, best-effort.
fn remove_m3u(state: &AppState, name: &str) {
    if let Some(path) = m3u::find_m3u_for_name(&state.paths.download_dir, name)
        && let Err(err) = std::fs::remove_file(&path)
    {
        tracing::warn!(%err, path = %path.display(), "could not remove the playlist M3U");
    }
}

/// The playlist's resolved track files.
async fn track_files(state: &AppState, id: i64) -> ApiResult<Vec<PlaylistTrack>> {
    store(state).tracks(id).await.map_err(internal)
}

// ── The listing (GET /playlists) ────────────────────────────────────────

/// The playlist listing the SPA reads at `GET /playlists`
/// (`access.playlists_for_request`).
///
/// Built from the `.m3u` sidecars — what the Library shows: each row's `files`,
/// `count`, `added`, `cover` and `manual` — and merged **by name** with the
/// playlist store, so every row also carries `owner`, `visibility`, `mine`,
/// `followed`, `shared_with_me`, `can_edit_tracks` and `favorite`, and the
/// owner's `shared_with`/`editors` (`DEV-16`, `DEV-17`). A store playlist with
/// no M3U yet (a Library playlist created before its file was written) is
/// listed too, from its stored tracks.
pub async fn listing(state: &AppState, principal: &Principal) -> ApiResult<Json<Value>> {
    Ok(Json(Value::Array(listing_rows(state, principal).await?)))
}

/// The playlist listing rows themselves (`access.playlists_for_request`),
/// the array [`listing`] wraps. The Subsonic bridge reads the same rows, so
/// both surfaces see one answer (`DEV-16`, `DEV-17`).
pub async fn listing_rows(state: &AppState, principal: &Principal) -> ApiResult<Vec<Value>> {
    let rows = store(state)
        .list_for(principal.user_id, principal.is_admin())
        .await
        .map_err(internal)?;
    let (_, by_id) = usernames(state).await?;
    let mut store_by_key: HashMap<String, StoreRow> = HashMap::new();
    for row in rows {
        store_by_key.insert(row.playlist.name_key.clone(), row);
    }

    let dir = state.paths.download_dir.clone();
    // `(favorite, name-folded, row)`, so the listing can be ordered last.
    let mut entries: Vec<(bool, String, Value)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for sidecar in crate::library::list_playlists(&dir) {
        let full = dir.join(&sidecar.file);
        let files = crate::library::read_m3u(&full);
        let manual = m3u::is_manual_m3u(&full);
        // An empty downloaded playlist is not listed; an empty Library one is
        // (`_scan_library_playlists`).
        if files.is_empty() && !manual {
            continue;
        }
        let key = file_name_key(&sidecar.name);
        seen.insert(key.clone());
        let row = store_by_key.get(&key);
        let favorite = match row {
            Some(row) => store(state)
                .is_favorite(principal.user_id, row.playlist.id)
                .await
                .map_err(internal)?,
            None => false,
        };
        let (shared_with, editors) = share_names(state, row, &by_id).await?;
        let facts = Sidecar {
            name: &sidecar.name,
            files: &files,
            added: mtime_seconds(&full),
            cover: sidecar.cover.as_deref().unwrap_or(""),
            manual,
        };
        let value = listing_row(facts, row, favorite, &by_id, shared_with, editors);
        entries.push((favorite, sidecar.name.to_lowercase(), value));
    }

    for (key, row) in &store_by_key {
        if seen.contains(key) {
            continue;
        }
        let files: Vec<String> = store(state)
            .tracks(row.playlist.id)
            .await
            .map_err(internal)?
            .into_iter()
            .map(|track| track.file)
            .collect();
        let favorite = store(state)
            .is_favorite(principal.user_id, row.playlist.id)
            .await
            .map_err(internal)?;
        let (shared_with, editors) = share_names(state, Some(row), &by_id).await?;
        let cover = row.playlist.cover.clone().unwrap_or_default();
        let facts = Sidecar {
            name: &row.playlist.name,
            files: &files,
            added: 0,
            cover: &cover,
            manual: row.playlist.manual,
        };
        let value = listing_row(facts, Some(row), favorite, &by_id, shared_with, editors);
        entries.push((favorite, row.playlist.name.to_lowercase(), value));
    }

    // Favourites first, then by name (`_filter_playlists_for`).
    entries.sort_by(|a, b| (!a.0, &a.1).cmp(&(!b.0, &b.1)));
    Ok(entries.into_iter().map(|(_, _, value)| value).collect())
}

/// The M3U-side facts of one listing row.
struct Sidecar<'a> {
    name: &'a str,
    files: &'a [String],
    added: i64,
    cover: &'a str,
    manual: bool,
}

/// An owner's named users and editors as usernames (`[]` for anyone else).
async fn share_names(
    state: &AppState,
    row: Option<&StoreRow>,
    by_id: &HashMap<i64, String>,
) -> ApiResult<(Vec<String>, Vec<String>)> {
    let Some(row) = row.filter(|row| row.mine) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let (shared_with, editors) = store(state)
        .shares(row.playlist.id)
        .await
        .map_err(internal)?;
    let label = |ids: Vec<i64>| -> Vec<String> {
        ids.into_iter()
            .filter_map(|id| by_id.get(&id).cloned())
            .collect()
    };
    Ok((label(shared_with), label(editors)))
}

/// The mtime of *path* in whole seconds (`0` when it cannot be read).
fn mtime_seconds(path: &std::path::Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0)
}

/// One listing row: the M3U side's facts plus what the viewer may do with it.
fn listing_row(
    facts: Sidecar<'_>,
    row: Option<&StoreRow>,
    favorite: bool,
    owners: &HashMap<i64, String>,
    shared_with: Vec<String>,
    editors: Vec<String>,
) -> Value {
    let (owner, visibility, mine, followed, shared_with_me, can_edit_tracks) = match row {
        Some(row) => (
            owners
                .get(&row.playlist.owner_id)
                .cloned()
                .unwrap_or_default(),
            row.playlist.visibility.clone(),
            row.mine,
            row.followed,
            row.shared_with_me,
            row.can_edit_tracks,
        ),
        // An M3U with no store row: the caller's own, private, editable
        // (the pre-sharing default the SPA falls back to).
        None => (
            String::new(),
            "private".to_string(),
            true,
            true,
            false,
            true,
        ),
    };
    json!({
        "name": facts.name,
        "display_name": facts.name,
        "files": facts.files,
        "count": facts.files.len(),
        "added": facts.added,
        "cover": facts.cover,
        "liked": false,
        "manual": facts.manual,
        "explicit_cover": false,
        "track_ids": [],
        "owner": owner,
        "visibility": visibility,
        "mine": mine,
        "followed": followed,
        "can_edit_tracks": can_edit_tracks,
        "favorite": favorite,
        "shared_with_me": shared_with_me,
        "shared_with": shared_with,
        "editors": editors,
        "new": false,
        "hidden_count": 0,
    })
}

// ── Creating, renaming, favouriting ─────────────────────────────────────

/// `POST /api/library/playlists` — create an empty Library playlist
/// (`API-09-01`). `409` when the caller already holds the name (`DEV-15`).
async fn create(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    Ok(Json(create_named(&state, &principal, &name).await?))
}

/// Create an empty Library playlist called *name*; `409` when the caller
/// already holds it (`API-09-01`, `DEV-15`). The Subsonic bridge's
/// `createPlaylist` reuses this.
pub async fn create_named(state: &AppState, principal: &Principal, name: &str) -> ApiResult<Value> {
    let user = require_user(principal)?;
    valid_name(name)?;
    let Some(playlist) = store(state)
        .create(user, name, true, "")
        .await
        .map_err(internal)?
    else {
        return Err(name_exists());
    };
    write_manual_m3u(state, &playlist.name, &[]);
    announce(state);
    Ok(json!({
        "name": playlist.name,
        "manual": true,
        "files": [],
        "count": 0,
    }))
}

/// `POST /api/library/playlists/rename` — rename a Library playlist
/// (`API-09-08`). Owner-only; `409` on a name the owner already holds.
async fn rename(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    let new_name = text_field(&body, "new_name").trim().to_string();
    Ok(Json(
        rename_named(&state, &principal, &name, &new_name).await?,
    ))
}

/// Rename a Library playlist; owner-only, `409` on a name the owner already
/// holds (`API-09-08`). The Subsonic bridge's `updatePlaylist` reuses this.
pub async fn rename_named(
    state: &AppState,
    principal: &Principal,
    name: &str,
    new_name: &str,
) -> ApiResult<Value> {
    let user = require_user(principal)?;
    let Some(playlist) = own_by_name(state, user, name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if !principal.is_admin() && playlist.owner_id != user {
        return Err(ApiError::Forbidden(
            "Only the owner can rename this playlist".into(),
        ));
    }
    valid_name(new_name)?;
    let Some(renamed) = store(state)
        .rename(playlist.id, new_name)
        .await
        .map_err(internal)?
    else {
        return Err(name_exists());
    };
    let files: Vec<String> = track_files(state, playlist.id)
        .await?
        .into_iter()
        .map(|track| track.file)
        .collect();
    remove_m3u(state, &playlist.name);
    write_manual_m3u(state, &renamed.name, &files);
    announce(state);
    Ok(json!({
        "name": renamed.name,
        "manual": renamed.manual,
        "files": files,
        "count": files.len(),
    }))
}

/// `PUT /api/library/playlists/favorite` — an account-level preference
/// (`API-09-09`).
async fn favorite(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user = require_user(&principal)?;
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    if name.is_empty() {
        return Err(ApiError::BadRequest("name is required".into()));
    }
    let flag = body.get("favorite");
    let Some(favorite) = flag.and_then(Value::as_bool) else {
        return Err(ApiError::BadRequest("favorite must be a boolean".into()));
    };
    let Some(row) = visible_by_name(&state, &principal, &name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    store(&state)
        .set_favorite(user, row.playlist.id, favorite)
        .await
        .map_err(internal)?;
    Ok(Json(
        json!({ "name": row.playlist.name, "favorite": favorite }),
    ))
}

// ── Editing the songs ───────────────────────────────────────────────────

/// `POST /api/library/playlists/tracks` — add or remove songs on a Library
/// playlist (`API-09-06`). The owner, an admin, or an **editor**.
async fn edit_tracks(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    let add = string_list(&body, "add");
    let remove = string_list(&body, "remove");
    let remove_entries = entry_refs(&body);
    let allow_duplicates = body.get("allow_duplicates").and_then(Value::as_bool) == Some(true);
    Ok(Json(
        edit_named(
            &state,
            &principal,
            &name,
            &add,
            &remove,
            &remove_entries,
            allow_duplicates,
        )
        .await?,
    ))
}

/// Add and remove songs on a Library playlist (`API-09-06`): the owner, an
/// admin, or an editor. The Subsonic bridge's playlist edits reuse this.
pub async fn edit_named(
    state: &AppState,
    principal: &Principal,
    name: &str,
    add: &[String],
    remove: &[String],
    remove_entries: &[(String, usize)],
    allow_duplicates: bool,
) -> ApiResult<Value> {
    let _ = require_user(principal)?;
    let Some(row) = visible_by_name(state, principal, name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if !can_edit(principal, &row) {
        return Err(ApiError::Forbidden(
            "Only the owner can change this playlist".into(),
        ));
    }
    if add.len() + remove.len() + remove_entries.len() > MAX_TRACKS_PER_EDIT {
        return Err(ApiError::PayloadTooLarge("Too many tracks".into()));
    }
    let id = row.playlist.id;
    let mut tracks = track_files(state, id).await?;
    let (added, already) = add_tracks(&mut tracks, add, allow_duplicates);
    let removed = remove_tracks(&mut tracks, remove, remove_entries);
    store(state)
        .set_tracks(id, &tracks)
        .await
        .map_err(internal)?;
    let files: Vec<String> = tracks.into_iter().map(|track| track.file).collect();
    write_manual_m3u(state, &row.playlist.name, &files);
    announce(state);
    Ok(json!({
        "name": row.playlist.name,
        "manual": row.playlist.manual,
        "files": files,
        "count": files.len(),
        "added": added,
        "removed": removed,
        "already": already,
    }))
}

/// `PUT /api/library/playlists/order` — put a manual playlist's songs in a new
/// order (`API-09-07`). The owner, an admin, or an editor.
async fn reorder(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let _ = require_user(&principal)?;
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    let Some(row) = visible_by_name(&state, &principal, &name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if !can_edit(&principal, &row) {
        return Err(ApiError::Forbidden(
            "Only the owner can change this playlist".into(),
        ));
    }
    let Some(files) = body.get("files").and_then(Value::as_array) else {
        return Err(ApiError::BadRequest("Send the new order".into()));
    };
    let order: Vec<String> = files
        .iter()
        .map(|item| match item {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .collect();
    let existing = track_files(&state, row.playlist.id).await?;
    let mut by_file: HashMap<String, PlaylistTrack> = HashMap::new();
    for track in existing {
        by_file.entry(track.file.clone()).or_insert(track);
    }
    let reordered: Vec<PlaylistTrack> = order
        .iter()
        .map(|file| {
            by_file.get(file).cloned().unwrap_or(PlaylistTrack {
                file: file.clone(),
                content_key: String::new(),
            })
        })
        .collect();
    store(&state)
        .set_tracks(row.playlist.id, &reordered)
        .await
        .map_err(internal)?;
    let files: Vec<String> = reordered.into_iter().map(|track| track.file).collect();
    write_manual_m3u(&state, &row.playlist.name, &files);
    announce(&state);
    Ok(Json(json!({
        "name": row.playlist.name,
        "manual": row.playlist.manual,
        "files": files,
        "count": files.len(),
    })))
}

/// Whether the caller may change the playlist's tracks (owner, admin, editor).
fn can_edit(principal: &Principal, row: &StoreRow) -> bool {
    principal.is_admin() || row.mine || row.can_edit_tracks
}

/// Append *add* to *tracks*; `(added, already)` file lists.
fn add_tracks(
    tracks: &mut Vec<PlaylistTrack>,
    add: &[String],
    allow_duplicates: bool,
) -> (Vec<String>, Vec<String>) {
    let mut added = Vec::new();
    let mut already = Vec::new();
    for file in add {
        if !allow_duplicates && tracks.iter().any(|track| &track.file == file) {
            already.push(file.clone());
            continue;
        }
        tracks.push(PlaylistTrack {
            file: file.clone(),
            content_key: String::new(),
        });
        added.push(file.clone());
    }
    (added, already)
}

/// Drop *remove* (every copy) and the `(file, occurrence)` pairs from *tracks*;
/// returns how many lines went.
fn remove_tracks(
    tracks: &mut Vec<PlaylistTrack>,
    remove: &[String],
    remove_entries: &[(String, usize)],
) -> usize {
    let drop_all: HashSet<&String> = remove.iter().collect();
    let before = tracks.len();
    if !drop_all.is_empty() {
        tracks.retain(|track| !drop_all.contains(&track.file));
    }
    // Highest occurrence first, so an earlier removal never shifts a later one.
    let mut refs: Vec<&(String, usize)> = remove_entries.iter().collect();
    refs.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (file, occurrence) in refs {
        let mut seen = 0;
        let mut at: Option<usize> = None;
        for (index, track) in tracks.iter().enumerate() {
            if &track.file == file {
                if seen == *occurrence {
                    at = Some(index);
                    break;
                }
                seen += 1;
            }
        }
        if let Some(index) = at {
            tracks.remove(index);
        }
    }
    before - tracks.len()
}

/// The `[{file, occurrence}]` refs a `remove_entries` list carries
/// (`_playlist_entry_refs`).
fn entry_refs(body: &Value) -> Vec<(String, usize)> {
    body.get("remove_entries")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let file = item.get("file").and_then(Value::as_str)?.trim().to_string();
                    if file.is_empty() {
                        return None;
                    }
                    let occurrence =
                        item.get("occurrence").and_then(Value::as_u64).unwrap_or(0) as usize;
                    Some((file, occurrence))
                })
                .collect()
        })
        .unwrap_or_default()
}

// ── Sharing (owner-only) ────────────────────────────────────────────────

/// `PUT /api/library/playlists/visibility` — set a playlist you own to
/// `private`/`shared`/`public`, choosing named users and editors
/// (`API-09-13`). Owner-only; the playlist's own state is authoritative
/// (`DEV-16`, `DEV-18`).
async fn visibility(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user = require_user(&principal)?;
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    let level = text_field(&body, "visibility").trim().to_string();
    if !valid_visibility(&level) {
        return Err(ApiError::BadRequest("Unknown visibility".into()));
    }
    let Some(playlist) = own_by_name(&state, user, &name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if !principal.is_admin() && playlist.owner_id != user {
        return Err(ApiError::Forbidden(
            "Only the owner can share this playlist".into(),
        ));
    }
    if !state.settings.flag(ALLOW_PLAYLIST_SHARING, true) {
        return Err(ApiError::Forbidden(
            "Sharing playlists is turned off".into(),
        ));
    }
    let (by_name, by_id) = usernames(&state).await?;
    let shared_with = resolve_users(&body, "shared_with", &by_name)?;
    let editors = resolve_users(&body, "editors", &by_name)?;
    if !playlist.manual && !editors.is_empty() {
        return Err(ApiError::BadRequest(
            "Only playlists made in the Library can have editors".into(),
        ));
    }
    let shared_set: HashSet<i64> = shared_with.iter().copied().collect();
    if editors.iter().any(|editor| !shared_set.contains(editor)) {
        return Err(ApiError::BadRequest(
            "Editors must be among the people it is shared with".into(),
        ));
    }
    store(&state)
        .set_visibility(playlist.id, &level, &shared_with, &editors)
        .await
        .map_err(internal)?;
    announce(&state);
    let names = |ids: &[i64]| -> Vec<String> {
        ids.iter()
            .map(|id| by_id.get(id).cloned().unwrap_or_default())
            .filter(|name| !name.is_empty())
            .collect()
    };
    Ok(Json(json!({
        "name": playlist.name,
        "visibility": level,
        "shared_with": names(&shared_with),
        "editors": names(&editors),
    })))
}

/// Set a playlist's visibility to `public`/`private` for its owner — the
/// bridge the Subsonic `updatePlaylist` uses for the client's Public/Private
/// toggle (`RG-SUB-01`).
///
/// It writes the **same authoritative** store the native
/// `PUT /api/library/playlists/visibility` writes, so a "make public" from a
/// Subsonic app is exactly what the web surface and every other client read
/// (`DEV-16`). Owner-only, and gated on the same sharing switch, so a non-owner
/// can never flip a playlist they merely follow.
pub(crate) async fn set_public(
    state: &AppState,
    principal: &Principal,
    name: &str,
    public: bool,
) -> ApiResult<()> {
    let user = require_user(principal)?;
    let Some(playlist) = own_by_name(state, user, name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if !principal.is_admin() && playlist.owner_id != user {
        return Err(ApiError::Forbidden(
            "Only the owner can share this playlist".into(),
        ));
    }
    if !state.settings.flag(ALLOW_PLAYLIST_SHARING, true) {
        return Err(ApiError::Forbidden(
            "Sharing playlists is turned off".into(),
        ));
    }
    let level = if public { "public" } else { "private" };
    store(state)
        .set_visibility(playlist.id, level, &[], &[])
        .await
        .map_err(internal)?;
    announce(state);
    Ok(())
}

/// The user ids named by `body[key]`, refusing an unknown username.
fn resolve_users(
    body: &Value,
    key: &str,
    by_name: &HashMap<String, i64>,
) -> Result<Vec<i64>, ApiError> {
    let mut ids = Vec::new();
    for raw in string_list(body, key) {
        match by_name.get(&raw.to_lowercase()) {
            Some(id) => ids.push(*id),
            None => return Err(ApiError::BadRequest(format!("Unknown user {raw}"))),
        }
    }
    Ok(ids)
}

// ── Deleting (owner-only) and leaving (self-scoped) ─────────────────────

/// The `?playlist_name=` the delete route takes.
#[derive(Debug, Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    playlist_name: String,
}

/// `DELETE /api/library/playlist` — delete a Library playlist, keeping the
/// audio (`API-09-20`). **Owner-only** (`DEV-17`): a non-owner is refused, and
/// leaves through `DELETE /api/v1/playlists/follow` instead.
async fn delete_playlist(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<DeleteQuery>,
) -> ApiResult<Json<Value>> {
    let name = query.playlist_name.trim().to_string();
    Ok(Json(delete_named(&state, &principal, &name).await?))
}

/// Delete a Library playlist, keeping the audio (`API-09-20`). **Owner-only**
/// (`DEV-17`): a non-owner is refused, and leaves through
/// `DELETE /api/v1/playlists/follow` instead. The Subsonic bridge's
/// `deletePlaylist` reuses this.
pub async fn delete_named(state: &AppState, principal: &Principal, name: &str) -> ApiResult<Value> {
    let user = require_user(principal)?;
    let Some(playlist) = own_by_name(state, user, name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if !principal.is_admin() && playlist.owner_id != user {
        return Err(ApiError::Forbidden(
            "Only the owner can delete this playlist".into(),
        ));
    }
    let files = track_files(state, playlist.id).await?;
    let count = files.len();
    store(state).delete(playlist.id).await.map_err(internal)?;
    remove_m3u(state, &playlist.name);
    announce(state);
    Ok(json!({
        "ok": true,
        "playlist": playlist.name,
        "files": files.into_iter().map(|t| t.file).collect::<Vec<_>>(),
        "deleted_count": count,
    }))
}

/// `POST /api/v1/playlists/follow` — follow a public/shared playlist that is
/// not the caller's own (`API-20-13`). Undoes any earlier leave.
async fn follow(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user = require_user(&principal)?;
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    let Some(row) = visible_by_name(&state, &principal, &name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if row.playlist.visibility != "public" {
        return Err(ApiError::BadRequest(
            "Only public playlists can be followed".into(),
        ));
    }
    store(&state)
        .follow(row.playlist.id, user)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "name": row.playlist.name, "followed": true })))
}

/// `DELETE /api/v1/playlists/follow` — leave a playlist the caller does not
/// own (`API-20-14`).
///
/// This is a **leave**, not a delete: recorded per user in the store, it never
/// touches the owner's playlist — and, crucially, never rewrites its
/// `visibility`, so a `public` playlist stays `public` and still shows to users
/// added later (`DEV-17` refinement, `DEV-18`). The leave is attributable: an
/// activity entry names the leaver, labelled a *share removal*, not a deletion,
/// and it is not a blacklist — the owner may re-share later.
async fn unfollow(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    Ok(Json(
        leave_named(&state, &principal, &name, &headers, &ip).await?,
    ))
}

/// Record a **leave** (`DEV-17`, `DEV-18`): drop the caller's own follow of the
/// playlist *name*, attributed through an activity entry, never touching the
/// owner's copy or its visibility.
///
/// The native `DELETE /api/v1/playlists/follow` and the Subsonic
/// `deletePlaylist` bridge (a **non-owner's** delete, `RG-SUB-10`) both call
/// this, so a shared playlist offered a delete in a client is downgraded to a
/// leave everywhere, in one place.
pub(crate) async fn leave_named(
    state: &AppState,
    principal: &Principal,
    name: &str,
    headers: &HeaderMap,
    ip: &str,
) -> ApiResult<Value> {
    let user = require_user(principal)?;
    let Some(row) = visible_by_name(state, principal, name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    if row.mine && !principal.is_admin() {
        return Err(ApiError::BadRequest(
            "You cannot leave your own playlist".into(),
        ));
    }
    store(state)
        .leave(row.playlist.id, user)
        .await
        .map_err(internal)?;
    activity_service::log_activity(
        &state.stores,
        headers,
        Some(principal),
        ip,
        "share_removed",
        &row.playlist.name,
        Some(json!({ "owner_id": row.playlist.owner_id })),
    )
    .await;
    announce(state);
    Ok(json!({ "name": row.playlist.name, "followed": false }))
}

/// `POST /api/v1/playlists/seen` — clear the *new* marker of a playlist shared
/// with the caller (`API-20-15`).
///
/// The share "seen" marker is not modelled in the store (a share is never
/// flagged *new* here), so this is an idempotent no-op that still validates the
/// playlist is visible to the caller.
async fn seen(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let _ = require_user(&principal)?;
    let body = read_json(request).await;
    let name = text_field(&body, "name").trim().to_string();
    let Some(row) = visible_by_name(&state, &principal, &name).await? else {
        return Err(ApiError::NotFound("No such playlist".into()));
    };
    Ok(Json(json!({ "name": row.playlist.name, "new": false })))
}

/// `GET /api/v1/usernames` — `{enabled, usernames}`: who a playlist can be
/// shared with (everyone but you) — names only, since users can't list
/// accounts. `enabled` is the admin's *Allow users to share playlists*.
async fn list_usernames(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let enabled = state.settings.flag(ALLOW_PLAYLIST_SHARING, true);
    let mut names: Vec<String> = if enabled {
        state
            .stores
            .auth
            .list()
            .await
            .map_err(internal)?
            .into_iter()
            .filter(|user| user.id != principal.user_id)
            .map(|user| user.username)
            .collect()
    } else {
        Vec::new()
    };
    names.sort_by_key(|name| name.to_lowercase());
    Ok(Json(json!({ "enabled": enabled, "usernames": names })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_capped_at_120() {
        assert!(valid_name("Chill").is_ok());
        assert!(valid_name("").is_err());
        assert!(valid_name("   ").is_err());
        assert!(valid_name(&"x".repeat(MAX_PLAYLIST_NAME_LEN)).is_ok());
        assert!(valid_name(&"x".repeat(MAX_PLAYLIST_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn add_skips_a_duplicate_unless_allowed() {
        let mut tracks = vec![PlaylistTrack {
            file: "a.mp3".into(),
            content_key: String::new(),
        }];
        let (added, already) = add_tracks(&mut tracks, &["a.mp3".into(), "b.mp3".into()], false);
        assert_eq!(added, vec!["b.mp3".to_string()]);
        assert_eq!(already, vec!["a.mp3".to_string()]);
        assert_eq!(tracks.len(), 2);

        let (added, already) = add_tracks(&mut tracks, &["a.mp3".into()], true);
        assert_eq!(added, vec!["a.mp3".to_string()]);
        assert!(already.is_empty());
        assert_eq!(tracks.len(), 3);
    }

    #[test]
    fn remove_takes_every_copy_or_one_by_occurrence() {
        let mut tracks = vec![
            PlaylistTrack {
                file: "a.mp3".into(),
                content_key: String::new(),
            },
            PlaylistTrack {
                file: "a.mp3".into(),
                content_key: String::new(),
            },
            PlaylistTrack {
                file: "b.mp3".into(),
                content_key: String::new(),
            },
        ];
        // Remove the second copy of `a` (occurrence 1), keep the first.
        let removed = remove_tracks(&mut tracks, &[], &[("a.mp3".into(), 1)]);
        assert_eq!(removed, 1);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].file, "a.mp3");
        assert_eq!(tracks[1].file, "b.mp3");

        // Remove every copy by path.
        let removed = remove_tracks(&mut tracks, &["a.mp3".into()], &[]);
        assert_eq!(removed, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].file, "b.mp3");
    }

    #[test]
    fn entry_refs_reads_file_and_occurrence() {
        let body = json!({
            "remove_entries": [
                { "file": "a.mp3", "occurrence": 2 },
                { "occurrence": 0 },
                { "file": "  " },
                { "file": "b.mp3" },
            ]
        });
        assert_eq!(
            entry_refs(&body),
            vec![("a.mp3".to_string(), 2), ("b.mp3".to_string(), 0)]
        );
    }

    #[test]
    fn text_field_matches_python() {
        assert_eq!(text_field(&json!({ "name": "Chill" }), "name"), "Chill");
        assert_eq!(text_field(&json!({ "name": null }), "name"), "");
        assert_eq!(text_field(&json!({}), "name"), "");
    }

    // ---- `UP-03`: a playlist delete is metadata-only (`#692`) ----

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-playlists-route-{tag}-{}-{:?}",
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

    /// A signed-in owner.
    fn owner(id: i64) -> Principal {
        Principal {
            kind: PrincipalKind::Session,
            scope: Scope::User,
            device_id: String::new(),
            user_id: id,
            username: "ana".into(),
            role: "user".into(),
        }
    }

    #[tokio::test]
    async fn deleting_a_playlist_keeps_its_audio() {
        let (state, dir) = state("up03").await;
        let download_dir = state.paths.download_dir.clone();

        // A file on disk that the playlist lists.
        let audio = download_dir.join("Artist/Song.mp3");
        std::fs::create_dir_all(audio.parent().unwrap()).unwrap();
        std::fs::write(&audio, b"audio").unwrap();

        let list = state
            .stores
            .playlists
            .create(1, "Chill", true, "")
            .await
            .unwrap()
            .unwrap();
        state
            .stores
            .playlists
            .set_tracks(
                list.id,
                &[PlaylistTrack {
                    file: "Artist/Song.mp3".to_string(),
                    content_key: String::new(),
                }],
            )
            .await
            .unwrap();

        // Its sidecar M3U on disk.
        let m3u = download_dir.join("Playlists/Chill.m3u");
        std::fs::create_dir_all(m3u.parent().unwrap()).unwrap();
        std::fs::write(&m3u, "#EXTM3U\n../Artist/Song.mp3\n").unwrap();

        let result = delete_named(&state, &owner(1), "Chill").await.unwrap();
        assert_eq!(result["deleted_count"], 1);
        // The audio is untouched — a file shared with another playlist must
        // never be unlinked (`#692`).
        assert!(
            audio.exists(),
            "deleting a playlist must not delete its audio"
        );
        // Only the playlist's own sidecar goes.
        assert!(!m3u.exists(), "the playlist M3U should be removed");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_store_playlist_and_its_m3u_are_one_card() {
        let (state, dir) = state("up05").await;
        let download_dir = state.paths.download_dir.clone();

        // A downloaded playlist exists both as a store row and as its M3U.
        let audio = download_dir.join("Artist/Song.mp3");
        std::fs::create_dir_all(audio.parent().unwrap()).unwrap();
        std::fs::write(&audio, b"audio").unwrap();
        let list = state
            .stores
            .playlists
            .create(1, "Chill", false, "")
            .await
            .unwrap()
            .unwrap();
        state
            .stores
            .playlists
            .set_tracks(
                list.id,
                &[PlaylistTrack {
                    file: "Artist/Song.mp3".to_string(),
                    content_key: String::new(),
                }],
            )
            .await
            .unwrap();
        let m3u = download_dir.join("Playlists/Chill.m3u");
        std::fs::create_dir_all(m3u.parent().unwrap()).unwrap();
        std::fs::write(&m3u, "#EXTM3U\n../Artist/Song.mp3\n").unwrap();

        // One card, not two (`#691`): the listing merges the M3U side and the
        // store side by name.
        let rows = listing_rows(&state, &owner(1)).await.unwrap();
        let chill: Vec<&Value> = rows.iter().filter(|row| row["name"] == "Chill").collect();
        assert_eq!(chill.len(), 1, "a playlist must not be listed twice");
        assert_eq!(chill[0]["count"], 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    // ---- `RG-SUB-01`: a Subsonic `public` toggle writes the authoritative
    // visibility the web surface reads (`DEV-16`) ----

    #[tokio::test]
    async fn set_public_writes_the_authoritative_visibility() {
        let (state, dir) = state("rgsub01").await;
        let list = state
            .stores
            .playlists
            .create(1, "Chill", true, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            state
                .stores
                .playlists
                .get(list.id)
                .await
                .unwrap()
                .unwrap()
                .visibility,
            "private",
            "a new playlist starts private"
        );

        // The owner's "make public" reaches the same store the native
        // `PUT /api/library/playlists/visibility` and every other surface read,
        // so a Subsonic toggle is observable to peers (`DEV-16`).
        set_public(&state, &owner(1), "Chill", true).await.unwrap();
        assert_eq!(
            state
                .stores
                .playlists
                .get(list.id)
                .await
                .unwrap()
                .unwrap()
                .visibility,
            "public"
        );

        // …and the "make private" side of the toggle comes back.
        set_public(&state, &owner(1), "Chill", false).await.unwrap();
        assert_eq!(
            state
                .stores
                .playlists
                .get(list.id)
                .await
                .unwrap()
                .unwrap()
                .visibility,
            "private"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn set_public_is_owner_only_and_gated_on_sharing() {
        let (state, dir) = state("rgsub01b").await;
        state
            .stores
            .playlists
            .create(1, "Chill", true, "")
            .await
            .unwrap()
            .unwrap();

        // A non-owner can never flip a playlist they merely follow.
        assert!(
            set_public(&state, &owner(2), "Chill", true).await.is_err(),
            "only the owner may share a playlist"
        );

        // With sharing switched off, even the owner is refused.
        state
            .settings
            .set(ALLOW_PLAYLIST_SHARING, Value::Bool(false));
        assert!(
            set_public(&state, &owner(1), "Chill", true).await.is_err(),
            "sharing playlists is turned off"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
