//! Reading a watched playlist's songs and name (`RG-STEP-08`, `API-13`).
//!
//! Ports `parse_playlist_url`, `fetch_playlist`, `fetch_playlist_tracks` and
//! `fetch_playlist_named` from `downtify/monitor/core.py`. The fetchers accept
//! a watch's stored key (its `spotify_id` column), which namespaces a Deezer
//! playlist's bare numeric id and a ListenBrainz playlist's id.
//!
//! [`fetch_playlist_named`] reads a playlist's current name with no more
//! requests than [`fetch_playlist_tracks`]: the name comes with the songs, kept
//! in [`crate::playlist_names`] so a later check can notice a rename.
//!
//! **Deferred (`RES-01`).** The YouTube Music and ListenBrainz branches need the
//! playlist browse (the header for the name, the shelf for the songs —
//! `ytmusicapi`'s `get_playlist`) and the ListenBrainz playlist reader, which
//! the sources crate does not have yet; both answer an error for now, so a
//! watch of either kind is skipped with a clear reason. Spotify and Deezer —
//! the two the sources crate already serves — are covered.

use std::sync::LazyLock;

use downtify_sources::http::HttpClient;
use downtify_sources::song::Song;
use downtify_sources::{SourceError, SourceResult, deezer, spotify, urls};

use crate::playlist_names;
use crate::watch::{
    DEEZER_PLAYLIST_PREFIX, SOURCE_DEEZER, SOURCE_LISTENBRAINZ, SOURCE_SPOTIFY,
    SOURCE_YOUTUBE_MUSIC,
};

/// The one outbound client every read shares (the proxy policy is applied to it
/// once), like [`crate::watch_cover`].
static HTTP: LazyLock<HttpClient> = LazyLock::new(HttpClient::new);

/// `(source, playlist_id)` for a supported public playlist URL.
///
/// The source is the same value [`crate::watch_source`] reads off the URL; the
/// id is the playlist's own (a Deezer id arrives bare here and is namespaced
/// later by [`crate::watch::playlist_watch_key`]).
pub fn parse_playlist_url(url: &str) -> Option<(&'static str, String)> {
    if let Some((kind, id)) = spotify::parse_spotify_url(url)
        && kind == "playlist"
    {
        return Some((SOURCE_SPOTIFY, id));
    }
    if let Some(urls::YouTubeRef::Playlist(id)) = urls::parse_youtube_url(url) {
        return Some((SOURCE_YOUTUBE_MUSIC, id));
    }
    if let Some((kind, id)) = deezer::parse_deezer_url(url)
        && kind == "playlist"
    {
        return Some((SOURCE_DEEZER, id));
    }
    None
}

/// `(name, tracks)` of a public playlist.
pub async fn fetch_playlist(source: &str, playlist_id: &str) -> SourceResult<(String, Vec<Song>)> {
    match source {
        SOURCE_DEEZER => deezer::playlist_info_and_tracks(&HTTP, deezer_id(playlist_id)).await,
        SOURCE_YOUTUBE_MUSIC => Err(deferred("YouTube Music")),
        SOURCE_LISTENBRAINZ => Err(deferred("ListenBrainz")),
        _ => {
            spotify::SpotifyClient::with_http(HTTP.clone())
                .playlist_info_and_tracks(playlist_id)
                .await
        }
    }
}

/// Every track of a public playlist.
pub async fn fetch_playlist_tracks(source: &str, playlist_id: &str) -> SourceResult<Vec<Song>> {
    match source {
        SOURCE_SPOTIFY => {
            let (name, tracks) = spotify::SpotifyClient::with_http(HTTP.clone())
                .playlist_info_and_tracks(playlist_id)
                .await?;
            // Note the playlist's current name for a later check's rename
            // comparison (`fetch_playlist_named`).
            playlist_names::remember(service_of(source), playlist_id, &name);
            Ok(tracks)
        }
        SOURCE_DEEZER | SOURCE_LISTENBRAINZ => Ok(fetch_playlist(source, playlist_id).await?.1),
        _ => Err(deferred("YouTube Music")),
    }
}

/// `(name, tracks)` of a watched playlist, with no more requests than
/// [`fetch_playlist_tracks`]: the name comes with the songs. `''` when the
/// service gave none.
pub async fn fetch_playlist_named(
    source: &str,
    playlist_id: &str,
) -> SourceResult<(String, Vec<Song>)> {
    match source {
        SOURCE_DEEZER => {
            let (name, tracks) = fetch_playlist(source, playlist_id).await?;
            // Deezer's own fallback name is the bare numeric id; never a name
            // worth following a rename to.
            Ok((blank_if_id(name, playlist_id), tracks))
        }
        SOURCE_LISTENBRAINZ | SOURCE_YOUTUBE_MUSIC => Err(deferred(match source {
            SOURCE_LISTENBRAINZ => "ListenBrainz",
            _ => "YouTube Music",
        })),
        _ => {
            let tracks = fetch_playlist_tracks(source, playlist_id).await?;
            // `fetch_playlist_tracks` just noted the name; read it back.
            Ok((
                playlist_names::seen(service_of(source), playlist_id),
                tracks,
            ))
        }
    }
}

/// The bare Deezer playlist id, the `deezer:playlist:` namespace stripped.
fn deezer_id(playlist_id: &str) -> &str {
    playlist_id
        .strip_prefix(DEEZER_PLAYLIST_PREFIX)
        .unwrap_or(playlist_id)
}

/// The service name a playlist's name is noted under — the fetchers' own label,
/// matching `playlist_names.remember('spotify'|'youtube_music', …)`.
fn service_of(source: &str) -> &'static str {
    if source == SOURCE_SPOTIFY {
        "spotify"
    } else {
        "youtube_music"
    }
}

/// *name* unless it is just the playlist's id (what a fetcher falls back to
/// when the service gave no name), in which case `''`.
fn blank_if_id(name: String, playlist_id: &str) -> String {
    if name == playlist_id {
        String::new()
    } else {
        name
    }
}

/// The error a not-yet-built source answers.
fn deferred(source: &str) -> SourceError {
    SourceError::Message(format!(
        "Reading a {source} playlist is not built yet (RES-01)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playlist_link_names_its_service_and_id() {
        assert_eq!(
            parse_playlist_url("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M"),
            Some((SOURCE_SPOTIFY, "37i9dQZF1DXcBWIGoYBM5M".to_string())),
        );
        assert_eq!(
            parse_playlist_url("https://music.youtube.com/playlist?list=PLabc123"),
            Some((SOURCE_YOUTUBE_MUSIC, "PLabc123".to_string())),
        );
        assert_eq!(
            parse_playlist_url("https://www.deezer.com/en/playlist/908622995"),
            Some((SOURCE_DEEZER, "908622995".to_string())),
        );
    }

    #[test]
    fn a_non_playlist_link_is_not_a_playlist() {
        // A Spotify track, album or artist is not a playlist.
        assert!(parse_playlist_url("https://open.spotify.com/track/abc").is_none());
        assert!(parse_playlist_url("https://open.spotify.com/album/abc").is_none());
        // A YouTube video or channel is not a playlist.
        assert!(parse_playlist_url("https://www.youtube.com/watch?v=abc123").is_none());
        assert!(parse_playlist_url("https://music.youtube.com/channel/UCabc").is_none());
        // A Deezer album is not a playlist.
        assert!(parse_playlist_url("https://www.deezer.com/en/album/123").is_none());
        assert!(parse_playlist_url("").is_none());
    }

    /// Mirrors `tests/test_youtube_music_sources.py::test_parse_playlist_url_covers_both_services`.
    #[test]
    fn a_youtube_music_playlist_url_carries_its_id_and_a_handle_is_not_one() {
        // The suite's URL carries a share `si=` param.
        assert_eq!(
            parse_playlist_url(
                "https://music.youtube.com/playlist?list=PLx6XKQDAhfWZ4vxtvdmpkDKUnR2omdAdr&si=icIkqaRdB2014lcl"
            ),
            Some((
                SOURCE_YOUTUBE_MUSIC,
                "PLx6XKQDAhfWZ4vxtvdmpkDKUnR2omdAdr".to_string(),
            )),
        );
        // A YouTube Music artist handle is not a playlist.
        assert!(parse_playlist_url("https://music.youtube.com/@x").is_none());
    }

    #[test]
    fn a_deezer_key_is_unwrapped_for_the_read() {
        assert_eq!(deezer_id("deezer:playlist:908622995"), "908622995");
        assert_eq!(deezer_id("908622995"), "908622995");
    }

    #[test]
    fn a_name_that_is_just_the_id_reads_as_blank() {
        assert_eq!(blank_if_id("My Mix".to_string(), "pl-1"), "My Mix");
        assert_eq!(blank_if_id("pl-1".to_string(), "pl-1"), "");
        // Deezer's fallback name is the bare id, compared to the stored key.
        assert_eq!(
            blank_if_id("908622995".to_string(), "deezer:playlist:908622995"),
            "908622995"
        );
    }

    #[test]
    fn the_service_label_matches_the_fetchers() {
        assert_eq!(service_of(SOURCE_SPOTIFY), "spotify");
        assert_eq!(service_of(SOURCE_YOUTUBE_MUSIC), "youtube_music");
    }

    #[tokio::test]
    async fn a_not_yet_built_source_answers_a_clear_error() {
        for source in [SOURCE_YOUTUBE_MUSIC, SOURCE_LISTENBRAINZ] {
            let error = fetch_playlist(source, "some-id").await.unwrap_err();
            assert!(error.to_string().contains("not built yet"));
            let error = fetch_playlist_tracks(source, "some-id").await.unwrap_err();
            assert!(error.to_string().contains("not built yet"));
            let error = fetch_playlist_named(source, "some-id").await.unwrap_err();
            assert!(error.to_string().contains("not built yet"));
        }
    }
}
