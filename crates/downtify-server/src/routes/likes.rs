//! The liked-songs API: the heart on a library file, per account, and the
//! "Downtify Liked Songs" playlist it writes out.
//!
//! Ports `downtify/web/routes/likes.py` and `downtify/services/likes.py`:
//! `GET /api/likes` (the caller's liked paths, or everyone's for an admin),
//! `PUT /api/likes` (`{file, liked}` — idempotent, so a retried tap is safe)
//! and `POST /api/likes/clear`. Liking a file rewrites the on-disk liked
//! playlist from the admins' hearts (`_sync_liked_playlist`) and pushes a
//! `likes` frame, so every open page's heart and count stay in step
//! (`announce_likes`). The same [`apply_like`] backs the Subsonic *star*.
//!
//! The router is the Python router's `library_only_guard`: every route answers
//! from the library, so the guard only future-proofs it.

use crate::routes::api_path;
use std::collections::HashSet;

use axum::extract::{Extension, Request, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use downtify_db::store::LIKED_PLAYLIST_NAME;
use downtify_library::cache_keys::file_content_key;
use downtify_library::library_context::{LibraryContext, resolve_library_file};
use downtify_library::metadata::read_audio_metadata;
use downtify_tagging::m3u;

use crate::activity_service;
use crate::auth::{self, Principal, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// The liked-songs routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/likes"), get(get_likes).put(set_like))
        .route(&api_path("/likes/clear"), post(clear))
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

/// Whose likes *principal* sees: `None` (everyone's) for an admin
/// (`likes_scope`).
fn likes_scope(principal: &Principal) -> Option<i64> {
    if principal.is_admin() {
        None
    } else {
        Some(principal.user_id)
    }
}

/// Whose likes the shared playlist file holds: every admin's, plus pre-feature
/// rows (`user_id` `0`, made when likes belonged to whoever ran the
/// single-user server) — `admin_like_scope`.
async fn admin_like_scope(state: &AppState) -> HashSet<i64> {
    let mut ids = HashSet::new();
    ids.insert(0);
    match state.stores.auth.list().await {
        Ok(users) => {
            for user in users {
                if user.role == ROLE_ADMIN {
                    ids.insert(user.id);
                }
            }
        }
        Err(err) => tracing::debug!("could not resolve the admin set: {err}"),
    }
    ids
}

// ── The routes ──────────────────────────────────────────────────────────

/// `GET /api/likes` — the liked files, newest like first, and the playlist's
/// name. A user sees their own hearts; an admin sees everyone's.
async fn get_likes(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let files = state
        .stores
        .likes
        .paths(likes_scope(&principal))
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "files": files,
        "count": files.len(),
        "playlist": m3u::sanitize_playlist_name(LIKED_PLAYLIST_NAME),
    })))
}

/// `PUT /api/likes` — like or unlike one library file: `{file, liked}`.
///
/// Idempotent, so a client can retry a tap that may not have arrived. Liking
/// needs a file that is in the library; unliking accepts any path. The heart
/// belongs to whoever tapped it.
async fn set_like(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let body = read_json(request).await;
    let file = text_field(&body, "file").trim().replace('\\', "/");
    if file.is_empty() {
        return Err(ApiError::BadRequest("file is required".into()));
    }
    let liked = body.get("liked").is_none_or(truthy);
    let result = apply_like(&state, &file, liked, principal.user_id).await?;
    activity_service::log_activity(
        &state.stores,
        &headers,
        Some(&principal),
        &ip,
        if liked { "like" } else { "unlike" },
        &file,
        None,
    )
    .await;
    Ok(Json(result))
}

/// `POST /api/likes/clear` — unlike everything of one's own (everything for an
/// admin), which also takes the playlist away. Only the hearts and the playlist
/// file go; no song is deleted.
async fn clear(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let cleared = state
        .stores
        .likes
        .clear(likes_scope(&principal))
        .await
        .map_err(internal)?;
    sync_liked_playlist(&state).await;
    announce_likes(&state).await;
    Ok(Json(json!({ "cleared": cleared, "count": 0 })))
}

// ── The shared heart ────────────────────────────────────────────────────

/// Like or unlike a library path (`PUT /api/likes` and, by track id, the
/// Subsonic *star*).
///
/// Liking resolves the file in the library, snapshots its tags into the store
/// and, on a change, rewrites the liked playlist and tells the pages. Returns
/// `{file, liked, count}`, the count scoped to the caller's own hearts unless
/// they are an admin.
pub async fn apply_like(
    state: &AppState,
    file: &str,
    liked: bool,
    user_id: i64,
) -> ApiResult<Value> {
    let changed = if liked {
        let ctx = LibraryContext::new(state.paths.download_dir.clone());
        let full = resolve_library_file(file, &ctx)
            .ok_or_else(|| ApiError::NotFound("File not found".into()))?;
        let meta = read_audio_metadata(&full);
        let content_key = file_content_key(&full).unwrap_or_default();
        let title = if meta.title.trim().is_empty() {
            full.file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("")
                .to_string()
        } else {
            meta.title.clone()
        };
        state
            .stores
            .likes
            .like(
                file,
                user_id,
                &content_key,
                &title,
                &meta.artist,
                meta.duration,
            )
            .await
            .map_err(internal)?
    } else {
        state
            .stores
            .likes
            .unlike(file, Some(user_id))
            .await
            .map_err(internal)?
    };
    if changed {
        sync_liked_playlist(state).await;
        announce_likes(state).await;
    }
    let scope = if admin_like_scope(state).await.contains(&user_id) {
        None
    } else {
        Some(user_id)
    };
    let count = state.stores.likes.count(scope).await.map_err(internal)?;
    Ok(json!({ "file": file, "liked": liked, "count": count }))
}

/// Rewrite (or remove) the liked songs playlist to match the admins' likes
/// (`_sync_liked_playlist` → `sync_liked_playlist`).
///
/// The playlist exists exactly while at least one liked file is still on disk:
/// with none, the M3U is taken away rather than left stale. A failure is
/// logged, never fatal.
pub(crate) async fn sync_liked_playlist(state: &AppState) {
    let rows = match state.stores.likes.rows(None).await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(%err, "liked songs playlist sync failed");
            return;
        }
    };
    let admins = admin_like_scope(state).await;
    let entries: Vec<m3u::M3uEntry> = rows
        .into_iter()
        .filter(|row| admins.contains(&row.user_id))
        .map(|row| m3u::M3uEntry {
            filename: row.stored_path,
            title: row.title,
            artist: row.artist,
            duration: Some(row.duration.round() as i64),
        })
        .collect();

    if !entries.is_empty() {
        let ctx = LibraryContext::new(state.paths.download_dir.clone());
        match m3u::write_m3u(
            &state.paths.download_dir,
            LIKED_PLAYLIST_NAME,
            &entries,
            None,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
            false,
            false,
        ) {
            Ok((Some(_), _)) => return,
            Ok((None, _)) => {}
            Err(err) => {
                tracing::warn!(%err, "liked songs playlist sync failed");
                return;
            }
        }
    }

    // Nothing to list: take the stale M3U away.
    let stale = m3u::m3u_path_for(&state.paths.download_dir, LIKED_PLAYLIST_NAME, None);
    match std::fs::remove_file(&stale) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(%err, path = %stale.display(), "could not remove the liked songs playlist");
        }
    }
}

/// Tell open pages the likes changed (`announce_likes`): the flat
/// `{type: 'likes', count}` frame the SPA's likes model reads.
pub(crate) async fn announce_likes(state: &AppState) {
    let count = state.stores.likes.count(None).await.unwrap_or(0);
    state
        .hub
        .send_all(&json!({ "type": "likes", "count": count }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_field_matches_python() {
        assert_eq!(text_field(&json!({ "file": "a.mp3" }), "file"), "a.mp3");
        assert_eq!(text_field(&json!({ "file": null }), "file"), "");
        assert_eq!(text_field(&json!({}), "file"), "");
    }

    #[test]
    fn truthy_is_python_truthiness() {
        assert!(!truthy(&json!(null)));
        assert!(!truthy(&json!(false)));
        assert!(!truthy(&json!(0)));
        assert!(!truthy(&json!("")));
        assert!(truthy(&json!(true)));
        assert!(truthy(&json!("x")));
    }

    #[test]
    fn an_admin_sees_everyones_hearts_and_a_user_only_their_own() {
        let mut user = Principal::public();
        user.user_id = 7;
        assert_eq!(likes_scope(&user), Some(7));

        let mut admin = Principal::public();
        admin.user_id = 1;
        admin.role = ROLE_ADMIN.into();
        assert_eq!(likes_scope(&admin), None);
    }

    // ---- `UP-04`: the emptied liked playlist must not stay listed ----

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-likes-route-{tag}-{}-{:?}",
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

    /// An admin principal (sees every playlist the listing returns).
    fn admin() -> Principal {
        Principal {
            kind: PrincipalKind::Session,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 1,
            username: "admin".into(),
            role: ROLE_ADMIN.into(),
        }
    }

    /// Whether `GET /playlists` lists the liked playlist.
    async fn lists_liked(state: &AppState) -> bool {
        crate::routes::playlists::listing_rows(state, &admin())
            .await
            .unwrap()
            .iter()
            .any(|row| row["name"] == LIKED_PLAYLIST_NAME)
    }

    #[tokio::test]
    async fn unliking_the_last_song_removes_the_liked_playlist_and_its_listing() {
        let (state, dir) = state("up04").await;
        let download_dir = state.paths.download_dir.clone();

        // One liked file, really on disk (the M3U writer skips missing files).
        std::fs::write(download_dir.join("Song.mp3"), b"x").unwrap();
        assert!(
            state
                .stores
                .likes
                .like("Song.mp3", 0, "k", "Song", "Artist", 100.0)
                .await
                .unwrap()
        );
        sync_liked_playlist(&state).await;

        let m3u = m3u::m3u_path_for(&download_dir, LIKED_PLAYLIST_NAME, None);
        assert!(m3u.exists(), "the liked playlist should be written");
        assert!(lists_liked(&state).await, "…and listed");

        // Unliking the last song takes the playlist away *and* drops its
        // listing — the list is read live, so nothing stale is remembered
        // (#777).
        assert!(state.stores.likes.unlike("Song.mp3", None).await.unwrap());
        sync_liked_playlist(&state).await;
        assert!(!m3u.exists(), "the emptied playlist should be taken away");
        assert!(!lists_liked(&state).await, "and no longer listed");

        let _ = std::fs::remove_dir_all(dir);
    }
}
