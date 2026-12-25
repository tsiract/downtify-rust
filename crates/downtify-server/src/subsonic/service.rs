//! The Subsonic API acting for one request (`downtify/services/subsonic.py`).
//!
//! The stateful half the route handlers need, and nothing else: the library
//! index both the catalogue routes and the Subsonic bridge read (built from the
//! sync feed, narrowed by [`crate::access::allowed_entry_keys`]), the account's
//! likes, plays and notes, and a stored path resolved to a file. The pure
//! shaping lives in [`super::index`] and [`super::views`]; the transport, the
//! sign-in and the method dispatch in [`crate::routes::subsonic`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use serde_json::Value;

use downtify_core::naming::{file_name_key, title_key};
use downtify_db::store::play_history::PlayRow;
use downtify_library::catalog::song_key;
use downtify_library::library_context::{
    LibraryContext, listing_for_request, resolve_library_file,
};
use downtify_library::sync::sync_input;
use downtify_sources::song::Song;

use crate::access::allowed_entry_keys;
use crate::auth::Principal;
use crate::clock::monotonic;
use crate::state::AppState;
use crate::subsonic::index::{LibraryIndex, SyncRow, playlist_id_for};
use crate::subsonic::protocol::{self, SubsonicError};
use crate::subsonic::views::Viewer;

/// The setting that turns YouTube Music search on (`subsonic.py:ONLINE_SETTING`).
pub const ONLINE_SEARCH_SETTING: &str = "subsonic_online_search";
/// The library folder scan is looked at again at most this often; a Subsonic
/// app sends many requests in a row (`subsonic.py:REFRESH_SECONDS`).
pub const REFRESH_SECONDS: f64 = 30.0;

/// When the library was last re-scanned, the process-wide throttle. Python
/// keeps this in a module global (`subsonic.py:_last_refresh`); the server is
/// single-process, so a `static` is faithful.
fn last_refresh() -> &'static Mutex<f64> {
    static LAST: OnceLock<Mutex<f64>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(0.0))
}

/// Whether online (YouTube Music) search is on (`online_search_enabled`).
pub fn online_search_enabled(state: &AppState) -> bool {
    state.settings.flag(ONLINE_SEARCH_SETTING, true)
}

/// The request's library context (just the download root, like every other
/// server route).
fn context(state: &AppState) -> LibraryContext {
    LibraryContext::new(state.paths.download_dir.clone())
}

/// Bring the track ids in line with the folder, at most every
/// [`REFRESH_SECONDS`] (or now with `force`); returns the feed's cursor
/// (`refresh`).
pub async fn refresh(state: &AppState, force: bool) -> Result<i64, SubsonicError> {
    let sync = &state.stores.library_sync;
    let now = monotonic();
    let recent = {
        let last = last_refresh().lock().unwrap_or_else(|e| e.into_inner());
        !force && now - *last < REFRESH_SECONDS
    };
    if recent {
        return sync.cursor().await.map_err(store_error);
    }
    let entries = listing_for_request(&context(state), None).await;
    let inputs: Vec<_> = entries.iter().map(sync_input).collect();
    let cursor = sync.refresh(&inputs).await.map_err(store_error)?;
    *last_refresh().lock().unwrap_or_else(|e| e.into_inner()) = now;
    Ok(cursor)
}

/// The library the request's account may browse — what an admin hid left out —
/// built from the sync feed (`library_index`).
///
/// The Python keeps a small LRU of built indexes keyed by the cursor and the
/// account's allowed set; here the index is rebuilt per request, which is
/// correct and cheap enough at this scale.
pub async fn library_index(
    state: &AppState,
    principal: &Principal,
) -> Result<LibraryIndex, SubsonicError> {
    refresh(state, false).await?;
    let ctx = context(state);
    let allowed = allowed_entry_keys(state, &ctx, principal).await;
    let changes = state
        .stores
        .library_sync
        .changes(0, allowed.as_ref())
        .await
        .map_err(store_error)?;
    let rows: Vec<SyncRow> = changes
        .tracks
        .iter()
        .map(|track| parse_row(&track.as_value()))
        .collect();
    Ok(LibraryIndex::new(&rows))
}

/// `index` with the account's likes, plays, stars and ratings (`viewer`).
pub async fn viewer(
    state: &AppState,
    principal: &Principal,
    index: LibraryIndex,
) -> Result<Viewer, SubsonicError> {
    let mut viewer = Viewer::new(index);
    let user_id = principal.user_id;
    if user_id == 0 {
        return Ok(viewer);
    }
    match state.stores.likes.rows(Some(user_id)).await {
        Ok(rows) => {
            for row in rows {
                viewer.liked.insert(row.stored_path, row.liked_at);
            }
        }
        Err(err) => tracing::warn!(error = %err, "could not read the account's likes"),
    }
    match state.stores.play_history.song_plays(user_id).await {
        Ok(plays) => {
            for play in plays {
                viewer.plays.insert(play.track_key, (play.plays, play.last));
            }
        }
        Err(err) => tracing::warn!(error = %err, "could not read the account's plays"),
    }
    match state.stores.subsonic_annotations.annotations(user_id).await {
        Ok(notes) => viewer.notes = notes,
        Err(err) => tracing::warn!(error = %err, "could not read the account's annotations"),
    }
    Ok(viewer)
}

/// A song's stored path resolved to a file, or the Subsonic `not_found`
/// (`song_file`).
pub fn song_file(state: &AppState, row: &SyncRow) -> Result<PathBuf, SubsonicError> {
    resolve_library_file(&row.file, &context(state)).ok_or_else(|| protocol::not_found("File"))
}

// ── Playlists ─────────────────────────────────────────────────────────────

/// One playlist an account may open, with the ids of the songs in it it may
/// see, in order (`playlists`).
pub struct FoundPlaylist {
    /// The Subsonic id (`pl-…`).
    pub id: String,
    /// The listing row (`access.playlists_for_request`).
    pub entry: Value,
    /// The ids of the songs in it that this account may see.
    pub song_ids: Vec<String>,
}

/// The playlists the request's account may open (`playlists`).
///
/// The listing rows come from the native playlist surface
/// ([`crate::routes::playlists::listing_rows`], `DEV-16`/`DEV-17`); a row's
/// `files` are mapped to the sync feed's song ids, keeping only the ones in
/// this account's index.
pub async fn playlists(
    state: &AppState,
    principal: &Principal,
    index: &LibraryIndex,
) -> Result<Vec<FoundPlaylist>, SubsonicError> {
    let entries = crate::routes::playlists::listing_rows(state, principal)
        .await
        .map_err(|err| SubsonicError::new(protocol::GENERIC, err.to_string()))?;
    let all_files: Vec<String> = entries.iter().flat_map(entry_files).collect();
    let ids = state
        .stores
        .library_sync
        .ids_for_paths(&all_files)
        .await
        .map_err(store_error)?;
    let mut out = Vec::new();
    for entry in entries {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        let song_ids: Vec<String> = entry_files(&entry)
            .into_iter()
            .filter_map(|file| ids.get(&file).cloned())
            .filter(|id| index.songs.contains_key(id))
            .collect();
        out.push(FoundPlaylist {
            id: playlist_id_for(name),
            entry,
            song_ids,
        });
    }
    Ok(out)
}

/// The playlist called *playlist_id*, or the Subsonic `not_found`
/// (`find_playlist`).
pub async fn find_playlist(
    state: &AppState,
    principal: &Principal,
    index: &LibraryIndex,
    playlist_id: &str,
) -> Result<FoundPlaylist, SubsonicError> {
    for found in playlists(state, principal, index).await? {
        if found.id == playlist_id {
            return Ok(found);
        }
    }
    Err(protocol::not_found("Playlist"))
}

/// A listing row's `files` as strings (`[]` for anything else).
fn entry_files(entry: &Value) -> Vec<String> {
    entry
        .get("files")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// ── Recording plays (the Stats page) ──────────────────────────────────────

/// Longest title, artist, album or genre kept (`play_history.MAX_TEXT_LENGTH`).
const MAX_TEXT_LENGTH: usize = 300;

/// One play a Subsonic app reports (`scrobble`).
pub struct PlayRequest<'a> {
    /// The song title.
    pub title: &'a str,
    /// The credited artist.
    pub artist: &'a str,
    /// The album title.
    pub album: &'a str,
    /// The genre tag.
    pub genre: &'a str,
    /// The song length in seconds.
    pub duration: f64,
    /// When it was played (the app's `time`, or now).
    pub when: Option<DateTime<Utc>>,
    /// The report's idempotency key (`subsonic:<id>:<epoch>`).
    pub play_id: &'a str,
}

/// `value` on one line and cut to [`MAX_TEXT_LENGTH`] (`play_history.clean_text`).
fn clean_text(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TEXT_LENGTH)
        .collect()
}

/// The first genre in a `Pop; Rock` tag (`play_history.first_genre`).
fn first_genre(value: &str) -> String {
    clean_text(value)
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Record one Subsonic play into the account's play history (`record_play`).
///
/// The row's keys are the ones the web app groups by: [`song_key`] for the
/// track, [`file_name_key`]/[`title_key`] for its artist and album. Discover's
/// listen counter (`play_history.discover`) is not ported yet, so only the play
/// history row is written.
pub async fn record_play(
    state: &AppState,
    user_id: i64,
    play: PlayRequest<'_>,
) -> Result<(), SubsonicError> {
    if user_id == 0 {
        return Ok(());
    }
    let title = clean_text(play.title);
    let artist = clean_text(play.artist);
    if artist.is_empty() {
        return Ok(());
    }
    let album = clean_text(play.album);
    let track_key = if title.is_empty() {
        String::new()
    } else {
        let key = song_key(&artist, &title);
        if key.starts_with('|') {
            String::new()
        } else {
            key
        }
    };
    let album_key = if album.is_empty() {
        String::new()
    } else {
        format!("{}|{}", file_name_key(&artist), title_key(&album))
    };
    let row = PlayRow {
        title,
        artist: artist.clone(),
        album,
        genre: first_genre(play.genre),
        seconds: play.duration.max(0.0).round() as i64,
        track_key,
        artist_key: file_name_key(&artist),
        album_key,
    };
    state
        .stores
        .play_history
        .record(user_id, &row, play.when, play.play_id)
        .await
        .map_err(store_error)?;
    Ok(())
}

// ── Online songs (YouTube Music) ──────────────────────────────────────────

/// Online search results remembered (`_ONLINE_CACHE_SIZE`), so `getSong`,
/// `getCoverArt` and `star` know a `yt-` id an app found with `search3`.
pub const ONLINE_CACHE_SIZE: usize = 1000;

/// The remembered online results, keyed by video id, each with the sequence
/// number it was remembered at (the least recent is dropped first).
fn online_cache() -> &'static Mutex<HashMap<String, (u64, Song)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (u64, Song)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The next sequence number a remembered result gets.
fn next_online_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Remember the results of an online search (`remember_online`).
pub fn remember_online(songs: &[Song]) {
    let mut cache = online_cache().lock().unwrap_or_else(|e| e.into_inner());
    for song in songs {
        let video_id = song.song_id.trim();
        if video_id.is_empty() {
            continue;
        }
        let seq = next_online_seq();
        cache.insert(video_id.to_string(), (seq, song.clone()));
    }
    while cache.len() > ONLINE_CACHE_SIZE {
        let oldest = cache
            .iter()
            .min_by_key(|(_, (seq, _))| *seq)
            .map(|(id, _)| id.clone());
        match oldest {
            Some(id) => {
                cache.remove(&id);
            }
            None => break,
        }
    }
}

/// A song an app found online, by its YouTube Music video id (`online_song`).
pub fn online_song(video_id: &str) -> Option<Song> {
    online_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(video_id)
        .map(|(_, song)| song.clone())
}

// ── What is playing ───────────────────────────────────────────────────────

/// The fallback length of a report when a song doesn't say
/// (`_NOW_PLAYING_FALLBACK`).
pub const NOW_PLAYING_FALLBACK: f64 = 15.0 * 60.0;

/// What a Subsonic app last reported playing (`now_playing`).
#[derive(Debug, Clone)]
pub struct SubsonicNowPlaying {
    /// The song id the app reported (`t…` / `yt-…`).
    pub song_id: String,
    /// Who is playing it.
    pub username: String,
    /// The client name it reported (`c`).
    pub client: String,
    /// When it started (epoch seconds).
    pub since: f64,
}

/// One live report, kept until *until* (`(user_id, client)` -> entry).
#[derive(Debug, Clone)]
struct NowPlayingEntry {
    song_id: String,
    username: String,
    client: String,
    since: f64,
    until: f64,
}

/// The process-wide now-playing registry, keyed by `(user_id, client)`.
fn now_playing_registry() -> &'static Mutex<HashMap<(i64, String), NowPlayingEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<(i64, String), NowPlayingEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Seconds since the epoch from the monotonic-anchored server clock.
fn epoch_now() -> f64 {
    crate::clock::server_ms() / 1000.0
}

/// Note that an app is playing a song, for its length plus a minute
/// (`note_now_playing`).
pub fn note_now_playing(user_id: i64, username: &str, song_id: &str, client: &str, duration: f64) {
    if user_id == 0 {
        return;
    }
    let now = epoch_now();
    let length = if duration > 0.0 {
        duration
    } else {
        NOW_PLAYING_FALLBACK
    };
    let mut registry = now_playing_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    registry.retain(|_, item| item.until >= now);
    registry.insert(
        (user_id, client.to_string()),
        NowPlayingEntry {
            song_id: song_id.to_string(),
            username: username.to_string(),
            client: client.to_string(),
            since: now,
            until: now + length + 60.0,
        },
    );
}

/// What Subsonic apps reported playing, latest first (`now_playing`).
pub fn now_playing() -> Vec<SubsonicNowPlaying> {
    let now = epoch_now();
    let registry = now_playing_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut live: Vec<SubsonicNowPlaying> = registry
        .values()
        .filter(|item| item.until >= now)
        .map(|item| SubsonicNowPlaying {
            song_id: item.song_id.clone(),
            username: item.username.clone(),
            client: item.client.clone(),
            since: item.since,
        })
        .collect();
    live.sort_by(|a, b| {
        b.since
            .partial_cmp(&a.since)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    live
}

/// Parse one sync-feed row into the shape [`LibraryIndex`] reads.
fn parse_row(value: &Value) -> SyncRow {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

/// A store failure is logged and answered as the Subsonic `GENERIC` error.
fn store_error(error: impl std::fmt::Display) -> SubsonicError {
    tracing::error!(error = %error, "subsonic store call failed");
    SubsonicError::new(protocol::GENERIC, "Server error")
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::{PrincipalKind, ROLE_ADMIN};

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> AppState {
        let dir =
            std::env::temp_dir().join(format!("downtify-subsonic-{tag}-{}", std::process::id()));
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
        state
    }

    fn admin() -> Principal {
        Principal {
            kind: PrincipalKind::Device,
            scope: Scope::Admin,
            device_id: String::new(),
            user_id: 1,
            username: "admin".into(),
            role: ROLE_ADMIN.into(),
        }
    }

    #[tokio::test]
    async fn a_scan_puts_the_folder_in_the_index() {
        let state = state("scan").await;
        // A file loft can't parse still lists: it falls back to `Artist - Title`.
        std::fs::write(
            state
                .paths
                .download_dir
                .join("Radiohead - Paranoid Android.mp3"),
            b"not really audio",
        )
        .unwrap();

        // Forced, so the process-wide throttle never skips this scan.
        refresh(&state, true).await.unwrap();
        let index = library_index(&state, &admin()).await.unwrap();
        assert_eq!(index.songs.len(), 1);
        assert_eq!(index.albums.len(), 1);
        assert_eq!(index.artists.len(), 1);

        let row = index.songs.values().next().unwrap();
        assert_eq!(row.title, "Paranoid Android");
        assert_eq!(row.artist, "Radiohead");
        assert!(row.id.starts_with('t'));

        let _ = std::fs::remove_dir_all(state.paths.database_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn a_second_scan_is_throttled_and_the_feed_is_reused() {
        let state = state("throttle").await;
        std::fs::write(
            state.paths.download_dir.join("A - One.mp3"),
            b"not really audio",
        )
        .unwrap();
        // The first scan is forced (the process throttle is shared).
        let first = refresh(&state, true).await.unwrap();
        assert!(first > 0);
        // A throttled refresh reports the same cursor without re-walking.
        let again = refresh(&state, false).await.unwrap();
        assert_eq!(again, first);

        let index = library_index(&state, &admin()).await.unwrap();
        assert_eq!(index.songs.len(), 1);

        let _ = std::fs::remove_dir_all(state.paths.database_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn a_viewer_carries_the_accounts_like_and_play() {
        let state = state("viewer").await;
        std::fs::write(
            state.paths.download_dir.join("Artist - A Song.mp3"),
            b"not really audio",
        )
        .unwrap();
        refresh(&state, true).await.unwrap();
        let index = library_index(&state, &admin()).await.unwrap();
        let stored = index.songs.values().next().unwrap().file.clone();

        state
            .stores
            .likes
            .like(&stored, 1, "k1", "A Song", "Artist", 100.0)
            .await
            .unwrap();
        state
            .stores
            .play_history
            .record(
                1,
                &downtify_db::store::play_history::PlayRow {
                    title: "A Song".into(),
                    artist: "Artist".into(),
                    album: String::new(),
                    genre: String::new(),
                    seconds: 100,
                    track_key: downtify_library::catalog::song_key("Artist", "A Song"),
                    artist_key: downtify_library::catalog::song_key("Artist", ""),
                    album_key: String::new(),
                },
                None,
                "",
            )
            .await
            .unwrap();

        let viewer = viewer(&state, &admin(), index).await.unwrap();
        assert!(viewer.liked.contains_key(&stored));
        let row = viewer.index.songs.values().next().unwrap();
        let song = viewer.song(row);
        assert_eq!(song["playCount"], 1);
        assert!(song["starred"].as_str().is_some_and(|s| !s.is_empty()));

        // The stored path resolves to the file on disk.
        let path = song_file(&state, row).unwrap();
        assert!(path.is_file());

        let _ = std::fs::remove_dir_all(state.paths.database_dir.parent().unwrap());
    }
}
