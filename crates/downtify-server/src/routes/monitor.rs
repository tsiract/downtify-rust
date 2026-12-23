//! Monitor reads: the watches, their progress, the reconcile log and the
//! "Wanted" list (`API-13`, `RG-STEP-08`).
//!
//! The store-backed half of `downtify/web/routes/monitor.py` and the read half
//! of `downtify/web/routes/wanted.py`. Every route here answers from what the
//! monitor sweeps already kept and from the library as it stands; nothing is
//! fetched, checked or downloaded. The routes that start work — adding or
//! editing a watch, an immediate check, "check what I have", downloading what a
//! watch misses, and the `wanted` job family — belong to the slice that brings
//! the check/download engine and are not mounted yet.
//!
//! Deferred with them and documented inline: the running-check registry
//! (`check_running`) so `checking` is always `false` for now, and the per-release
//! `inventory` state, which no route writes yet.

use std::collections::{HashMap, HashSet};

use axum::extract::{Extension, Path as UrlPath, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use downtify_monitor::watch_progress::{
    add_up, artist_progress, held_by_watch, playlist_progress, progress_row, repeats_by_watch,
};
use downtify_monitor::{
    KIND_ARTIST, KIND_PLAYLIST, KIND_PODCAST, LibrarySongs, MonitoredPlaylist, artist_releases,
    artist_watches, reads, wanted_view,
};

use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::library;
use crate::state::AppState;

/// The monitor read routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/monitor/playlists", get(list_playlists))
        .route(
            "/api/monitor/playlists/{playlist_id}/releases",
            get(watch_releases),
        )
        .route("/api/monitor/progress", get(progress))
        .route("/api/monitor/reconcile", get(reconcile_status))
        .route("/api/monitor/reconcile/clear", post(reconcile_clear))
        .route("/api/monitor/wanted", get(wanted))
}

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The persisted settings as a JSON object (`state.settings`).
fn settings_value(state: &AppState) -> Value {
    Value::Object(state.settings.all())
}

/// The id scope a request may read: every watch for an admin, only their own
/// otherwise (`None` = unrestricted).
fn scope_of(principal: &Principal) -> Option<i64> {
    if principal.is_admin() {
        None
    } else {
        Some(principal.user_id)
    }
}

/// The watch `playlist_id`, when *principal* may touch it: an admin's any, a
/// user's only their own (`_monitor_watch_for_request`).
async fn watch_for(
    state: &AppState,
    principal: &Principal,
    playlist_id: i64,
) -> Result<MonitoredPlaylist, ApiError> {
    let watch = state
        .monitor
        .get_playlist(playlist_id)
        .await
        .map_err(internal)?;
    match watch {
        Some(watch)
            if principal.is_admin()
                || (principal.user_id != 0 && watch.user_id == principal.user_id) =>
        {
            Ok(watch)
        }
        _ => Err(ApiError::NotFound("Monitored playlist not found".into())),
    }
}

/// `GET /api/monitor/playlists` — every watch the request may see, each with
/// its `read_failure` (`None` while it reads fine).
async fn list_playlists(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let watches = state
        .monitor
        .list_playlists(scope_of(&principal))
        .await
        .map_err(internal)?;
    let rows: Vec<Value> = watches
        .iter()
        .map(|watch| {
            let mut row = watch.to_dict();
            if let Some(map) = row.as_object_mut() {
                map.insert(
                    "read_failure".into(),
                    reads().status(watch.id).unwrap_or(Value::Null),
                );
            }
            row
        })
        .collect();
    Ok(Json(Value::Array(rows)))
}

/// `GET /api/monitor/playlists/{id}/releases` — an artist watch's whole
/// catalogue from its last check (`artist_releases`).
async fn watch_releases(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    UrlPath(playlist_id): UrlPath<i64>,
) -> ApiResult<Json<Value>> {
    let watch = watch_for(&state, &principal, playlist_id).await?;
    if watch.kind != KIND_ARTIST {
        return Err(ApiError::BadRequest(
            "Only an artist watch has releases".into(),
        ));
    }
    let songs = library_songs(&state).await;
    let view = artist_releases(
        &state.monitor,
        &state.catalogue,
        &watch,
        &settings_value(&state),
        Some(&songs as &dyn LibrarySongs),
        None,
        false,
    )
    .await
    .map_err(internal)?;
    Ok(Json(view))
}

/// `GET /api/monitor/progress` — how far each watch has got: songs in the
/// library, failing and still to try, plus the totals per kind.
async fn progress(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let watches: Vec<MonitoredPlaylist> = state
        .monitor
        .list_playlists(scope_of(&principal))
        .await
        .map_err(internal)?
        .into_iter()
        .filter(|watch| watch.kind != KIND_PODCAST)
        .collect();

    let failing = state
        .monitor
        .history()
        .failure_counts()
        .await
        .map_err(internal)?;
    let keys: HashMap<i64, String> = watches
        .iter()
        .map(|watch| (watch.id, watch.spotify_id.clone()))
        .collect();
    let repeats = repeats_by_watch(
        &state
            .monitor
            .history()
            .repeat_counts()
            .await
            .map_err(internal)?,
        &keys,
    );
    let holdings: Vec<Value> = state
        .monitor
        .list_all_downloaded_tracks()
        .await
        .map_err(internal)?
        .iter()
        .map(|holding| json!({ "playlist_id": holding.playlist_id }))
        .collect();
    let held = held_by_watch(&holdings);

    let settings = settings_value(&state);
    // One read of the library for every artist watch (`_monitor_progress`).
    let mut songs: Option<LibrarySnapshot> = None;
    let mut rows: Vec<Value> = Vec::with_capacity(watches.len());
    for watch in &watches {
        let failing = *failing.get(&watch.id).unwrap_or(&0);
        let part = if watch.kind == KIND_ARTIST {
            if songs.is_none() {
                // One read of the library for every artist watch.
                songs = Some(library_songs(&state).await);
            }
            let songs = songs.as_ref().expect("just filled");
            let view = artist_releases(
                &state.monitor,
                &state.catalogue,
                watch,
                &settings,
                Some(songs as &dyn LibrarySongs),
                None,
                false,
            )
            .await
            .map_err(internal)?;
            let releases = view["releases"].as_array().cloned().unwrap_or_default();
            artist_progress(&releases, failing)
        } else {
            playlist_progress(
                watch.last_track_count,
                *held.get(&watch.id).unwrap_or(&0),
                failing,
            )
        };
        rows.push(progress_row(
            watch.id,
            &watch.kind,
            part,
            *repeats.get(&watch.id).unwrap_or(&0),
        ));
    }

    let mut totals = serde_json::Map::new();
    totals.insert(KIND_ARTIST.to_string(), totals_of(&rows, KIND_ARTIST));
    totals.insert(KIND_PLAYLIST.to_string(), totals_of(&rows, KIND_PLAYLIST));
    Ok(Json(json!({
        "watches": rows,
        "totals": Value::Object(totals),
    })))
}

/// The rings of the rows of *kind*, added up.
fn totals_of(rows: &[Value], kind: &str) -> Value {
    let of_kind: Vec<Value> = rows
        .iter()
        .filter(|row| row["kind"].as_str() == Some(kind))
        .cloned()
        .collect();
    add_up(&of_kind)
}

/// `GET /api/monitor/reconcile` — what the hourly sweep forgot lately, and a
/// sweep it held back.
async fn reconcile_status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(state.reconcile_log.status().to_value()))
}

/// `POST /api/monitor/reconcile/clear` — empty the list of forgotten songs (a
/// held sweep stays).
async fn reconcile_clear(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    state.reconcile_log.clear();
    Ok(Json(state.reconcile_log.status().to_value()))
}

/// `GET /api/monitor/wanted` — the wanted list across the enabled artist
/// watches, plus the (currently always idle) job.
///
/// The `job` key is `null`: the check-all / download-all runner belongs to the
/// slice that brings the check/download engine, so no job is ever running yet.
async fn wanted(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let watches = artist_watches(&state.monitor, principal.is_admin(), principal.user_id)
        .await
        .map_err(internal)?;
    let songs = library_songs(&state).await;
    let mut view = wanted_view(
        &state.monitor,
        &state.catalogue,
        &watches,
        &settings_value(&state),
        Some(&songs as &dyn LibrarySongs),
        &|_| false,
    )
    .await
    .map_err(internal)?;
    if let Some(map) = view.as_object_mut() {
        map.insert("job".into(), Value::Null);
    }
    Ok(Json(view))
}

// ── The library listing the release states are counted against ───────────

/// The library as [`LibrarySongs`] sees it, read once for a whole request.
struct LibrarySnapshot {
    /// `(title folded, credited artists folded, stored file)` per library row.
    rows: Vec<(String, Vec<String>, String)>,
    /// Every stored file, for `holds`.
    files: HashSet<String>,
}

impl LibrarySongs for LibrarySnapshot {
    /// The file holding *track*: the first row whose title matches and whose
    /// credited artists include one of the track's (a track with no credited
    /// artists falls back to its title alone).
    fn find(&self, track: &downtify_monitor::CatalogueTrack) -> Option<String> {
        let title = fold(&track.name);
        let artists: Vec<String> = track.artists.iter().map(|a| fold(a)).collect();
        self.rows
            .iter()
            .find(|(row_title, row_artists, _)| {
                *row_title == title
                    && (artists.is_empty() || row_artists.iter().any(|row| artists.contains(row)))
            })
            .map(|(_, _, file)| file.clone())
    }

    fn holds(&self, filename: &str) -> bool {
        self.files.contains(filename)
    }
}

/// The current library, read off the download folder (tags via `lofty`).
async fn library_songs(state: &AppState) -> LibrarySnapshot {
    let root = state.paths.download_dir.clone();
    tokio::task::spawn_blocking(move || snapshot(&root))
        .await
        .unwrap_or_else(|_| LibrarySnapshot {
            rows: Vec::new(),
            files: HashSet::new(),
        })
}

/// Walk the library once, reading each row's title and credited artists.
fn snapshot(root: &std::path::Path) -> LibrarySnapshot {
    let mut rows = Vec::new();
    let mut files = HashSet::new();
    for relative in library::list_paths(root) {
        let row = library::read_track(root, &relative);
        let artists = if row.artists.is_empty() {
            row.artist.clone().into_iter().collect()
        } else {
            row.artists.clone()
        };
        rows.push((
            fold(row.title.as_deref().unwrap_or("")),
            artists.iter().map(|a| fold(a)).collect(),
            relative.clone(),
        ));
        files.insert(relative);
    }
    LibrarySnapshot { rows, files }
}

/// Casefolded, trimmed text, for matching a track to a library row.
fn fold(text: &str) -> String {
    text.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_monitor::CatalogueTrack;

    fn track(name: &str, artists: &[&str]) -> CatalogueTrack {
        CatalogueTrack {
            position: 1,
            name: name.to_string(),
            artists: artists.iter().map(|a| a.to_string()).collect(),
            duration: 0.0,
        }
    }

    #[test]
    fn a_snapshot_matches_a_track_by_title_and_artist() {
        let snapshot = LibrarySnapshot {
            rows: vec![
                (
                    "one".into(),
                    vec!["boards".into(), "guest".into()],
                    "a.mp3".into(),
                ),
                ("two".into(), vec!["other".into()], "b.mp3".into()),
            ],
            files: ["a.mp3".to_string(), "b.mp3".to_string()]
                .into_iter()
                .collect(),
        };
        assert_eq!(
            snapshot.find(&track("One", &["Boards"])),
            Some("a.mp3".into())
        );
        assert_eq!(
            snapshot.find(&track("One", &["Guest"])),
            Some("a.mp3".into())
        );
        assert_eq!(snapshot.find(&track("One", &["Nobody"])), None);
        assert_eq!(
            snapshot.find(&track("Two", &["Other"])),
            Some("b.mp3".into())
        );
    }

    #[test]
    fn a_track_with_no_artist_matches_by_title_alone() {
        let snapshot = LibrarySnapshot {
            rows: vec![("one".into(), Vec::new(), "a.mp3".into())],
            files: HashSet::new(),
        };
        assert_eq!(snapshot.find(&track("One", &[])), Some("a.mp3".into()));
    }

    #[test]
    fn holds_only_what_the_library_lists() {
        let snapshot = LibrarySnapshot {
            rows: Vec::new(),
            files: ["a.mp3".to_string()].into_iter().collect(),
        };
        assert!(snapshot.holds("a.mp3"));
        assert!(!snapshot.holds("gone.mp3"));
    }

    #[test]
    fn matching_folds_case_and_whitespace() {
        assert_eq!(fold("  Boards of Canada "), "boards of canada");
    }
}
