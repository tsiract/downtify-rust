//! A watched playlist's picture (`API-13-04`, `RG-STEP-08`).
//!
//! Ports the cover half of `downtify/monitor/core.py`: `_watch_cover_file`,
//! `saved_watch_cover`, `fetch_playlist_cover_url`, `_remembered_cover_url` and
//! `watch_cover_url`. The Monitor page asks for a watch's cover; it is served
//! from the file saved beside the watch's M3U when it is there (the downloader
//! writes it there — see `download_playlist_cover`), otherwise the route
//! redirects to the picture the playlist's own service shows, looked up once
//! and remembered.
//!
//! Two lookups at a time: a page of covers opening at once must not send a
//! burst of requests to Spotify (`_watch_cover_lookups`).
//!
//! **Deferred (`RES-01`).** The YouTube Music branch of
//! [`fetch_playlist_cover_url`] needs the playlist-cover browse call
//! (`ytmusicapi`'s `get_playlist(limit=0)` → the header thumbnails), which the
//! sources crate does not have yet; it answers `''` for now, so a YouTube Music
//! watch without a saved cover keeps the page's initials rather than
//! redirecting. Spotify and Deezer — the two the sources crate already serves —
//! are covered.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use downtify_sources::http::HttpClient;
use downtify_sources::{deezer, spotify};
use downtify_tagging::m3u::{m3u_path_for, sanitize_playlist_name};

use crate::watch::{
    DEEZER_PLAYLIST_PREFIX, KIND_PLAYLIST, MonitoredPlaylist, SOURCE_DEEZER, SOURCE_LISTENBRAINZ,
    SOURCE_YOUTUBE_MUSIC,
};

/// How long a found cover address is remembered (a day: Spotify's mixes get a
/// new picture now and then).
const WATCH_COVER_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a miss is remembered (an hour).
const WATCH_COVER_MISS_TTL: Duration = Duration::from_secs(60 * 60);

/// The one outbound client every lookup shares (the proxy policy is applied to
/// it once).
static HTTP: LazyLock<HttpClient> = LazyLock::new(HttpClient::new);

/// A watch the cover cache is keyed by: `(source, spotify_id)`.
type CoverKey = (String, String);

/// A remembered lookup: when it happened and the address found (`''` = a miss).
type Remembered = (Instant, String);

/// The remembered cover addresses, keyed by [`CoverKey`].
static COVERS: LazyLock<Mutex<HashMap<CoverKey, Remembered>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// At most two lookups run at a time.
static LOOKUPS: LazyLock<tokio::sync::Semaphore> = LazyLock::new(|| tokio::sync::Semaphore::new(2));

/// Where a watched playlist's cover is saved, relative to the music root's
/// layout: beside its M3U, which is under `Playlists/` when tracks are
/// organized into artist/album folders and under its own folder when they are
/// not (`_watch_cover_file`).
pub fn cover_file_path(download_dir: &Path, organize: bool, name: &str) -> PathBuf {
    let subdir = if organize {
        None
    } else {
        Some(sanitize_playlist_name(name))
    };
    m3u_path_for(download_dir, name, subdir.as_deref()).with_extension("jpg")
}

/// The cover saved beside a watched playlist's M3U, when it is there;
/// `None` for an artist or when the file is missing (`saved_watch_cover`).
///
/// The resolved file must stay inside the music root, so a watch name that
/// walks out of it is refused.
pub fn saved_watch_cover(
    download_dir: &Path,
    organize: bool,
    watch: &MonitoredPlaylist,
) -> Option<PathBuf> {
    if watch.kind != KIND_PLAYLIST {
        return None;
    }
    let path = cover_file_path(download_dir, organize, &watch.name);
    if !path.is_file() {
        return None;
    }
    let root = download_dir.canonicalize().ok()?;
    let resolved = path.canonicalize().ok()?;
    resolved.starts_with(&root).then_some(path)
}

/// Whether the remembered `(found_at, url)` is still good at `now`: a found
/// address lasts [`WATCH_COVER_TTL`], a miss [`WATCH_COVER_MISS_TTL`].
fn is_fresh(found_at: Instant, url: &str, now: Instant) -> bool {
    let ttl = if url.is_empty() {
        WATCH_COVER_MISS_TTL
    } else {
        WATCH_COVER_TTL
    };
    now.duration_since(found_at) < ttl
}

/// The remembered cover address for `key`, when it is still good.
fn remembered(key: &CoverKey) -> Option<String> {
    let cache = COVERS.lock().ok()?;
    let (found_at, url) = cache.get(key)?;
    is_fresh(*found_at, url, Instant::now()).then(|| url.clone())
}

/// The cover a watched playlist has on its service (Spotify, YouTube Music or
/// Deezer), for the Monitor page to show; `''` for an artist or when there is
/// none. Remembered for a while (`watch_cover_url`).
pub async fn watch_cover_url(watch: &MonitoredPlaylist) -> String {
    if watch.kind != KIND_PLAYLIST || watch.spotify_id.is_empty() {
        return String::new();
    }
    let key = (watch.source().to_string(), watch.spotify_id.clone());
    if let Some(url) = remembered(&key) {
        return url;
    }
    // Wait for a slot, then re-check: a page of covers opening at once shares
    // the work rather than all hitting the service.
    let Ok(_permit) = LOOKUPS.acquire().await else {
        return String::new();
    };
    if let Some(url) = remembered(&key) {
        return url;
    }
    let mut url = fetch_playlist_cover_url(watch.source(), &watch.spotify_id).await;
    if !url.starts_with("https://") {
        url = String::new();
    }
    if let Ok(mut cache) = COVERS.lock() {
        cache.insert(key, (Instant::now(), url.clone()));
    }
    url
}

/// The largest playlist cover art available on `source`, looked up live
/// (`fetch_playlist_cover_url`). `''` when the service has none or is unknown.
pub async fn fetch_playlist_cover_url(source: &str, playlist_id: &str) -> String {
    match source {
        // ListenBrainz playlists have no picture of their own.
        SOURCE_LISTENBRAINZ => String::new(),
        // Deferred: the sources crate has no playlist-cover browse yet.
        SOURCE_YOUTUBE_MUSIC => String::new(),
        SOURCE_DEEZER => deezer::playlist_cover_url_from_id(
            &HTTP,
            playlist_id
                .strip_prefix(DEEZER_PLAYLIST_PREFIX)
                .unwrap_or(playlist_id),
        )
        .await
        .unwrap_or_default(),
        _ => spotify::SpotifyClient::with_http(HTTP.clone())
            .playlist_cover_url_from_id(playlist_id)
            .await
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(kind: &str, name: &str) -> MonitoredPlaylist {
        MonitoredPlaylist {
            id: 1,
            spotify_id: "PLabc".into(),
            name: name.into(),
            url: "https://open.spotify.com/playlist/PLabc".into(),
            interval_minutes: 60,
            enabled: true,
            last_checked: None,
            last_track_count: 0,
            created_at: "2024-01-01T00:00:00Z".into(),
            user_id: 1,
            kind: kind.into(),
            release_types: String::new(),
            new_only: false,
            baseline_pending: false,
            deezer_id: String::new(),
            musicbrainz_id: String::new(),
            musicbrainz_kinds: None,
        }
    }

    #[test]
    fn an_organized_watch_keeps_its_cover_under_playlists() {
        assert_eq!(
            cover_file_path(Path::new("/music"), true, "My Mix"),
            PathBuf::from("/music/Playlists/My Mix.jpg"),
        );
    }

    #[test]
    fn an_unorganized_watch_keeps_its_cover_in_its_own_folder() {
        assert_eq!(
            cover_file_path(Path::new("/music"), false, "My Mix"),
            PathBuf::from("/music/My Mix/My Mix.jpg"),
        );
    }

    #[test]
    fn a_saved_cover_is_found_beside_the_m3u() {
        let root =
            std::env::temp_dir().join(format!("downtify-watch-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cover = cover_file_path(&root, true, "My Mix");
        std::fs::create_dir_all(cover.parent().unwrap()).unwrap();
        std::fs::write(&cover, b"jpeg").unwrap();

        let found = saved_watch_cover(&root, true, &watch(KIND_PLAYLIST, "My Mix"));
        assert_eq!(found.as_deref(), Some(cover.as_path()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_artist_has_no_saved_cover() {
        assert!(
            saved_watch_cover(Path::new("/music"), true, &watch("artist", "Someone")).is_none()
        );
    }

    #[test]
    fn a_missing_cover_is_not_reported() {
        let root = std::env::temp_dir().join(format!("downtify-watch-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(saved_watch_cover(&root, true, &watch(KIND_PLAYLIST, "Absent")).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_miss_expires_sooner_than_a_hit() {
        let now = Instant::now();
        let long_ago = now - Duration::from_secs(2 * 60 * 60);
        // An hour-old miss is stale; an hour-old hit is still good.
        assert!(!is_fresh(long_ago, "", now));
        assert!(is_fresh(long_ago, "https://x/cover.jpg", now));
    }

    #[tokio::test]
    async fn an_artist_watch_is_never_looked_up() {
        assert_eq!(
            watch_cover_url(&watch("artist", "Someone")).await,
            String::new()
        );
    }
}
