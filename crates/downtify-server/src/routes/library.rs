//! The library catalogue and visibility routes (`API-07`).
//!
//! Ports the read half of `downtify/web/routes/library.py`:
//!
//! * `GET  /api/library/summary` — Home-page counts and a short recent-album
//!   shelf, narrowed to what the caller may see (`API-07-05`);
//! * `GET  /api/library/albums` — album tiles for the Library grid (`API-07-06`);
//! * `GET  /api/library/artists` — artist tiles for the Library grid and
//!   Discover (`API-07-08`);
//! * `GET  /api/library/visibility` — what admins hid from users (`API-07-09`);
//! * `POST /api/library/visibility` — hide songs, albums or artists from users,
//!   or show them again (`API-07-10`);
//! * `POST /api/library/lookup` — library rows for search/link songs that are
//!   already downloaded (`API-07-11`).
//!
//! The router is mounted behind `library_only` like the Python one (its
//! `dependencies=[library_only_guard]`): every route below has a local answer,
//! so the guard lets them through — it is there for `albums/complete`, which
//! reaches Deezer / YouTube Music, once that slice lands.
//!
//! Deferred, and why (`api-contracts/06-library-catalog-and-tools.md`):
//!
//! * `POST /api/library/reconcile`, `POST|GET /api/library/external/sync`,
//!   `POST /api/library/external/unmap` (`API-07-01`…`04`) — need the extra-root
//!   reconcile engine, the `ExternalSyncJob` runner and the folder mapping in
//!   settings, none of which is ported yet;
//! * `GET /api/library/albums/complete` (`API-07-07`) — needs the album-editions
//!   store and the Deezer / YouTube Music edition lookup
//!   (`album_completion.complete_album`), unported;
//! * `GET /api/library/usage`, `GET /api/library/usage/scan` (`API-07-12`/`13`)
//!   — need `usage.usage_report` and `storage_scan.scan_folders`, unported;
//! * the whole maintenance family (`API-08`: `upgrade/*`, `low-bitrate/*`,
//!   `replace*`) — needs the maintenance job runner.
//!
//! The Python side effects the visibility write performs beyond the rules —
//! `library_sync.touch` per flipped path and `library_events.announce_…` — are
//! Python-only: the sync feed and the event announcer are not ported.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Request, State};
use axum::routing::{get, post};
use serde_json::{Value, json};

use downtify_library::catalog::{Entry, VideoCounts, entry_content_key, home_summary};
use downtify_library::library_context::{
    LOOKUP_SONG_MAX, LibraryContext, library_album_index, library_artist_index,
    listing_for_request, lookup_library_songs, resolve_library_video,
};
use downtify_library::matcher::LibraryMatcher;
use downtify_library::visibility::{
    HiddenRules, KIND_ALBUM, KIND_ARTIST, KIND_TRACK, LibraryVisibility, album_key, artist_key,
};
use downtify_sources::song::Song;

use crate::activity_service;
use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// The number of recent albums the Home summary carries (`library.catalog`).
const RECENT_ALBUMS: usize = 12;
/// Most items one visibility request may carry.
const MAX_VISIBILITY_ITEMS: usize = 2000;

/// The library catalogue and visibility routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/library/summary", get(summary))
        .route("/api/library/albums", get(albums))
        .route("/api/library/artists", get(artists))
        .route(
            "/api/library/visibility",
            get(visibility_list).post(visibility_update),
        )
        .route("/api/library/lookup", post(lookup))
}

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The request's library context (just the download root, like every other
/// server route).
fn context(state: &AppState) -> LibraryContext {
    LibraryContext::new(state.paths.download_dir.clone())
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
fn normalise(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// The current hidden rules; an empty set when the store cannot be read
/// (`access.hidden_rules`).
async fn hidden_rules(state: &AppState) -> HiddenRules {
    match state.visibility.rules().await {
        Ok(rules) => rules,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the hidden library rules");
            HiddenRules::default()
        }
    }
}

/// The hidden rules an admin's own view annotates with — `None` for everyone
/// else, or while nothing is hidden (`access.admin_hidden_rules`).
async fn admin_hidden_rules(state: &AppState, principal: &Principal) -> Option<HiddenRules> {
    if !principal.is_admin() {
        return None;
    }
    let rules = hidden_rules(state).await;
    (!rules.is_empty()).then_some(rules)
}

/// The content keys a non-admin may see, or `None` when the whole library is
/// visible (`access.allowed_entry_keys`).
///
/// An admin sees everything (`None`); an anonymous principal sees nothing
/// (an empty set); a non-admin sees the listing minus what the rules hide
/// (`None` while nothing is hidden, so no request re-walks). The per-user
/// library half of the Python function is not ported — no owner or liked-path
/// store exists yet.
async fn allowed_entry_keys(
    state: &AppState,
    ctx: &LibraryContext,
    principal: &Principal,
) -> Option<HashSet<String>> {
    if principal.is_admin() {
        return None;
    }
    if principal.user_id == 0 {
        return Some(HashSet::new());
    }
    let rules = hidden_rules(state).await;
    if rules.is_empty() {
        return None;
    }
    let entries = listing_for_request(ctx, None).await;
    Some(
        entries
            .iter()
            .filter(|entry| !rules.hides(entry))
            .map(entry_content_key)
            .collect(),
    )
}

/// The saved music videos of the songs a request may see
/// (`usage.music_video_usage` + `music_video.disk_usage`). A hard-linked video
/// counts once, by its `(device, inode)` identity.
async fn music_video_usage(
    state: &AppState,
    ctx: &LibraryContext,
    allowed_files: Option<&HashSet<String>>,
) -> VideoCounts {
    let rows = match state.stores.music_videos.all().await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the saved music videos");
            return VideoCounts::default();
        }
    };
    let wanted: Option<HashSet<String>> =
        allowed_files.map(|files| files.iter().map(|file| normalise(file)).collect());
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut songs = 0i64;
    let mut bytes = 0i64;
    for row in rows {
        if let Some(wanted) = &wanted
            && !wanted.contains(&normalise(&row.file))
        {
            continue;
        }
        let Some(path) = resolve_library_video(&row.video, ctx) else {
            continue;
        };
        let Ok(stat) = std::fs::metadata(&path) else {
            continue;
        };
        songs += 1;
        if seen.insert((stat.dev(), stat.ino())) {
            bytes += stat.len() as i64;
        }
    }
    VideoCounts {
        files: seen.len() as i64,
        songs,
        bytes,
    }
}

/// `GET /api/library/summary` — Home-page counts and a short recent-album
/// shelf. A user's counts leave out what an admin hid from users.
async fn summary(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let entries = listing_for_request(&ctx, allowed.as_ref()).await;
    // Only the videos of the songs this request may see.
    let files: Option<HashSet<String>> = allowed
        .as_ref()
        .map(|_| entries.iter().map(|entry| entry.file.clone()).collect());
    let videos = music_video_usage(&state, &ctx, files.as_ref()).await;
    let summary = home_summary(&entries, RECENT_ALBUMS, videos);
    Ok(Json(serde_json::to_value(summary).map_err(internal)?))
}

/// `GET /api/library/albums` — album tiles for the Library page, without every
/// track row. An admin's tiles note what is hidden from users.
async fn albums(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let hidden = admin_hidden_rules(&state, &principal).await;
    let rows = library_album_index(&ctx, allowed.as_ref(), hidden.as_ref()).await;
    Ok(Json(serde_json::to_value(rows).map_err(internal)?))
}

/// `GET /api/library/artists` — artist tiles for the Library page and
/// Discover. No likes store exists yet, so `liked_paths` is `None`.
async fn artists(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
    let hidden = admin_hidden_rules(&state, &principal).await;
    let rows = library_artist_index(&ctx, None, allowed.as_ref(), hidden.as_ref()).await;
    Ok(Json(serde_json::to_value(rows).map_err(internal)?))
}

/// `GET /api/library/visibility` — what admins hid from users:
/// `{tracks, albums, artists}`. The store is always built (it is not optional
/// here), so the Python `503 "Library visibility is not ready"` has no path.
async fn visibility_list(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let items = state.visibility.items().await.map_err(internal)?;
    Ok(Json(serde_json::to_value(items).map_err(internal)?))
}

/// `POST /api/library/visibility` — hide songs, albums or artists from users
/// (or show them again). Body: `{"action": "hide"|"show", "items": [...]}`.
/// Admins keep seeing everything either way.
async fn visibility_update(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    // Read what the activity log needs off the request before its body is taken.
    let headers = request.headers().clone();
    let ip = auth::request_ip(&state, &request);
    let body = read_json(request).await;

    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let Some(items) = body.get("items").and_then(Value::as_array) else {
        return Err(needs_action_and_items());
    };
    if action != "hide" && action != "show" {
        return Err(needs_action_and_items());
    }
    if items.len() > MAX_VISIBILITY_ITEMS {
        return Err(ApiError::PayloadTooLarge("Too many items".into()));
    }
    let hide = action == "hide";

    // Every apply runs against the library as a user sees it.
    let ctx = context(&state);
    let by_path: HashMap<String, Entry> = listing_for_request(&ctx, None)
        .await
        .into_iter()
        .map(|entry| (normalise(&entry.file), entry))
        .collect();

    let store = &state.visibility;
    let mut labels: Vec<String> = Vec::new();
    for item in items {
        let label = apply_item(store, hide, item, &by_path).await?;
        if !label.is_empty() {
            labels.push(label);
        }
    }
    let changed = labels.len();

    if !labels.is_empty() {
        let shown = labels
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let shown = if labels.len() > 3 {
            format!("{shown} …")
        } else {
            shown
        };
        activity_service::log_activity(
            &state.stores,
            &headers,
            Some(&principal),
            &ip,
            if hide {
                "library_hidden"
            } else {
                "library_shown"
            },
            &shown,
            Some(json!({ "count": labels.len() })),
        )
        .await;
    }

    let items = store.items().await.map_err(internal)?;
    Ok(Json(json!({
        "changed": changed,
        "tracks": items.tracks,
        "albums": items.albums,
        "artists": items.artists,
    })))
}

/// `400` for a missing action or item list (`_update_visibility`'s guard).
fn needs_action_and_items() -> ApiError {
    ApiError::BadRequest("Needs an action and a list of items".into())
}

/// Hide or show one item (`_apply_visibility_item`). The label when the rules
/// changed, else `''`.
async fn apply_item(
    store: &LibraryVisibility,
    hide: bool,
    item: &Value,
    by_path: &HashMap<String, Entry>,
) -> ApiResult<String> {
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind == KIND_TRACK {
        let file = normalise(item.get("file").and_then(Value::as_str).unwrap_or(""));
        let entry = by_path.get(&file);
        let title = match entry.and_then(|entry| non_empty(&entry.title)) {
            Some(title) => title.to_string(),
            None => file.clone(),
        };
        let artist = entry
            .map(|entry| entry.artist.trim().to_string())
            .unwrap_or_default();
        let label = if artist.is_empty() {
            title.clone()
        } else {
            format!("{artist} - {title}")
        };
        if !hide {
            let key = match entry {
                Some(entry) => entry_content_key(entry),
                None => item
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            };
            let changed = if key.is_empty() {
                false
            } else {
                store.show(KIND_TRACK, &key).await.map_err(internal)?
            };
            let removed = store.show_track_by_path(&file).await.map_err(internal)?;
            return Ok(if removed > 0 || changed {
                label
            } else {
                String::new()
            });
        }
        let Some(entry) = entry else {
            return Err(ApiError::NotFound("No such track".into()));
        };
        let added = store
            .hide(
                KIND_TRACK,
                &entry_content_key(entry),
                &label,
                entry.album.trim(),
                &file,
            )
            .await
            .map_err(internal)?;
        return Ok(if added { label } else { String::new() });
    }
    if kind == KIND_ALBUM {
        let artist = item
            .get("artist")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            return Err(ApiError::BadRequest("Album needs a title".into()));
        }
        let key = album_key(&artist, &title);
        let changed = if hide {
            store
                .hide(KIND_ALBUM, &key, &title, &artist, "")
                .await
                .map_err(internal)?
        } else {
            store.show(KIND_ALBUM, &key).await.map_err(internal)?
        };
        return Ok(if changed { title } else { String::new() });
    }
    if kind == KIND_ARTIST {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() {
            return Err(ApiError::BadRequest("Artist needs a name".into()));
        }
        let key = artist_key(&name);
        let changed = if hide {
            store
                .hide(KIND_ARTIST, &key, &name, "", "")
                .await
                .map_err(internal)?
        } else {
            store.show(KIND_ARTIST, &key).await.map_err(internal)?
        };
        return Ok(if changed { name } else { String::new() });
    }
    Err(ApiError::BadRequest("Unknown item kind".into()))
}

/// `Some(text)` when `text` has non-whitespace content.
fn non_empty(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// `POST /api/library/lookup` — library rows for search/link songs already
/// downloaded, up to 200 (`API-07-11`).
///
/// With `detailed: true`: `{matches: [{input_index, id?, match, row}]}`, one
/// per requested song the library has, matched by song key. The Python matcher
/// tries a catalog id first (`match.py`'s other half); that index is not ported,
/// so every match here reports `"song_key"`.
async fn lookup(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let body = read_json(request).await;
    let raw = body
        .get("songs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ctx = context(&state);
    let allowed = allowed_entry_keys(&state, &ctx, &principal).await;

    if body.get("detailed").and_then(Value::as_bool) == Some(true) {
        let songs: Vec<Song> = raw
            .iter()
            .take(LOOKUP_SONG_MAX)
            .map(song_from_value)
            .collect();
        let matcher = LibraryMatcher::build(listing_for_request(&ctx, allowed.as_ref()).await);
        let mut matches: Vec<Value> = Vec::new();
        for (index, (song, source)) in songs.iter().zip(raw.iter()).enumerate() {
            let artist = lookup_artist(song);
            let Some(row) = matcher.match_song(&song.name, &artist) else {
                continue;
            };
            let mut item = json!({
                "input_index": index,
                "match": "song_key",
                "row": row,
            });
            if let Some(id) = source.get("id")
                && !id.is_null()
            {
                item["id"] = id.clone();
            }
            matches.push(item);
        }
        return Ok(Json(json!({ "matches": matches })));
    }

    let songs: Vec<Song> = raw.iter().map(song_from_value).collect();
    let rows = lookup_library_songs(&ctx, &songs, allowed.as_ref()).await;
    Ok(Json(serde_json::to_value(rows).map_err(internal)?))
}

/// Parse one `songs[]` row (`song_lookup_keys`: `title or name` for the title,
/// `artist or artists[0]` for the artist). The row is often just
/// `{"artist", "name"}` — the full [`Song`] shape is not required — and extra
/// keys (`id`, `isrc`, …) are ignored.
fn song_from_value(raw: &Value) -> Song {
    let artist = raw
        .get("artist")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let artists: Vec<String> = raw
        .get("artists")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(|name| name.trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    let name = raw
        .get("title")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .or_else(|| raw.get("name").and_then(Value::as_str).and_then(non_empty))
        .unwrap_or("")
        .to_string();
    Song {
        name,
        artist,
        artists,
        ..Default::default()
    }
}

/// The artist to match a lookup song by: its `artist`, else its first credited
/// artist.
fn lookup_artist(song: &Song) -> String {
    let artist = song.artist.trim();
    if !artist.is_empty() {
        return artist.to_string();
    }
    song.artists
        .first()
        .map(|name| name.trim().to_string())
        .unwrap_or_default()
}

/// The request body as JSON (`{}` for anything else).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return json!({}),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lookup_row_reads_the_title_or_the_name() {
        let named = song_from_value(&json!({ "artist": "Coldplay", "name": "Fix You" }));
        assert_eq!(named.name, "Fix You");
        // `title` wins over `name`, like the Python reader.
        let titled =
            song_from_value(&json!({ "artist": "Coldplay", "name": "n", "title": "Fix You" }));
        assert_eq!(titled.name, "Fix You");
        // Unknown keys are ignored, not an error.
        let noisy =
            song_from_value(&json!({ "id": "abc", "isrc": "X", "artist": "A", "name": "T" }));
        assert_eq!(noisy.name, "T");
        assert_eq!(noisy.artist, "A");
    }

    #[test]
    fn a_lookup_artist_falls_back_to_the_first_credited_name() {
        let mut song = Song {
            artists: vec!["First".into(), "Second".into()],
            ..Default::default()
        };
        assert_eq!(lookup_artist(&song), "First");
        song.artist = "Joined".into();
        assert_eq!(lookup_artist(&song), "Joined");
    }

    #[test]
    fn a_path_is_normalised_like_python() {
        assert_eq!(normalise("  Album\\Song.mp3 "), "Album/Song.mp3");
        assert_eq!(normalise("already/fine.mp3"), "already/fine.mp3");
    }

    #[test]
    fn only_non_blank_text_counts() {
        assert_eq!(non_empty("  x "), Some("x"));
        assert_eq!(non_empty("   "), None);
    }
}
