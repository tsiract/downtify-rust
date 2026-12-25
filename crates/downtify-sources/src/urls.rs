//! Link classification (`RG-STEP-04`, CAP-01).
//!
//! Pure helpers that decide what a pasted URL points to before any network
//! call: the YouTube/YouTube Music reference parser, the radio-mix guard, the
//! Spotify "open in app" URL builder and the `"artist - title"` free-text
//! split. The SoundCloud parser lands with the network providers, which add the
//! URL-parsing dependency.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::matching::text_or_empty;

/// Hosts recognised as YouTube links.
pub const YOUTUBE_URL_HOSTS: [&str; 3] = ["youtube.com", "youtu.be", "music.youtube.com"];

/// What a YouTube link points to (`parse_youtube_url`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YouTubeRef {
    /// A watchable videoId.
    Track(String),
    /// An `MPREb_` browse id or an `OLAK5uy_` audio-playlist id.
    Album(String),
    /// A user or curated playlist id.
    Playlist(String),
    /// A `UC`-prefixed channel id, or an `@handle`.
    Artist(String),
}

impl YouTubeRef {
    /// The Python tuple tag (`'track'`, `'album'`, `'playlist'`, `'artist'`).
    pub fn kind(&self) -> &'static str {
        match self {
            YouTubeRef::Track(_) => "track",
            YouTubeRef::Album(_) => "album",
            YouTubeRef::Playlist(_) => "playlist",
            YouTubeRef::Artist(_) => "artist",
        }
    }

    /// The id or handle the reference carries.
    pub fn id(&self) -> &str {
        match self {
            YouTubeRef::Track(id)
            | YouTubeRef::Album(id)
            | YouTubeRef::Playlist(id)
            | YouTubeRef::Artist(id) => id,
        }
    }
}

static YOUTUBE_VIDEO_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:[?&]v=|youtu\.be/|/shorts/)([A-Za-z0-9_-]{6,})").expect("valid regex")
});
static YOUTUBE_ALBUM_BROWSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/browse/(MPREb_[A-Za-z0-9_-]+)").expect("valid regex"));
static YOUTUBE_ALBUM_PLAYLIST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[?&]list=(OLAK5uy_[A-Za-z0-9_-]+)").expect("valid regex"));
static YOUTUBE_ARTIST_CHANNEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/channel/(UC[A-Za-z0-9_-]+)").expect("valid regex"));
static YOUTUBE_ARTIST_HANDLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.com/(@[^/?#&]+)").expect("valid regex"));
static YOUTUBE_PLAYLIST_BROWSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/browse/VL([A-Za-z0-9_-]+)").expect("valid regex"));
static YOUTUBE_PLAYLIST_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[?&]list=([A-Za-z0-9_-]+)").expect("valid regex"));

/// `RD…` ids are endless auto-generated radio mixes; `RDCLAK5uy_…` ones are
/// YouTube Music's curated playlists.
pub fn is_radio_mix(playlist_id: &str) -> bool {
    playlist_id.starts_with("RD") && !playlist_id.starts_with("RDCLAK5uy_")
}

/// Parse a YouTube/YouTube Music URL, or `None` when it is not a recognised
/// YouTube link. A `watch?v=…&list=…` URL stays a [`YouTubeRef::Track`].
pub fn parse_youtube_url(url: &str) -> Option<YouTubeRef> {
    if url.is_empty() || !YOUTUBE_URL_HOSTS.iter().any(|host| url.contains(host)) {
        return None;
    }
    if let Some(captures) = YOUTUBE_ALBUM_BROWSE_RE.captures(url) {
        return Some(YouTubeRef::Album(captures[1].to_string()));
    }
    if let Some(captures) = YOUTUBE_ALBUM_PLAYLIST_RE.captures(url) {
        return Some(YouTubeRef::Album(captures[1].to_string()));
    }
    if let Some(captures) = YOUTUBE_ARTIST_CHANNEL_RE.captures(url) {
        return Some(YouTubeRef::Artist(captures[1].to_string()));
    }
    if let Some(captures) = YOUTUBE_ARTIST_HANDLE_RE.captures(url) {
        return Some(YouTubeRef::Artist(percent_decode(&captures[1])));
    }
    if let Some(captures) = YOUTUBE_PLAYLIST_BROWSE_RE.captures(url) {
        return Some(YouTubeRef::Playlist(captures[1].to_string()));
    }
    if let Some(captures) = YOUTUBE_VIDEO_ID_RE.captures(url) {
        return Some(YouTubeRef::Track(captures[1].to_string()));
    }
    if let Some(captures) = YOUTUBE_PLAYLIST_ID_RE.captures(url)
        && !is_radio_mix(&captures[1])
    {
        return Some(YouTubeRef::Playlist(captures[1].to_string()));
    }
    None
}

/// Web URL to open a song on Spotify (its own track link, or a search
/// fallback).
pub fn spotify_open_url(song: &Value) -> String {
    let raw = text_or_empty(song.get("url"));
    let raw = raw.trim();
    if raw.contains("open.spotify.com") {
        return raw.to_string();
    }
    let artists = song.get("artists").and_then(Value::as_array);
    let artist = artists
        .map(|list| {
            list.iter()
                .take(3)
                .map(|entry| text_or_empty(Some(entry)).trim().to_string())
                .filter(|name| !name.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let title = text_or_empty(song.get("name")).trim().to_string();
    let term = if artist.is_empty() {
        title
    } else {
        format!("{artist} {title}").trim().to_string()
    };
    if term.is_empty() {
        return String::new();
    }
    format!("https://open.spotify.com/search/{}", quote(&term))
}

/// Split `"<artist> - <title>"`, else the whole text as a title.
pub fn parse_text_search_query(query: &str) -> (Vec<String>, String) {
    let text = query.trim();
    if text.is_empty() {
        return (Vec::new(), String::new());
    }
    if let Some((left, right)) = text.split_once(" - ") {
        let artist = left.trim();
        let title = right.trim();
        if !artist.is_empty() && !title.is_empty() {
            return (vec![artist.to_string()], title.to_string());
        }
    }
    (Vec::new(), text.to_string())
}

/// `urllib.parse.quote` with its default `safe='/'`.
fn quote(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' | b'/' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `urllib.parse.unquote`, byte-wise.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn youtube_urls_classify_by_shape() {
        assert_eq!(
            parse_youtube_url("https://music.youtube.com/watch?v=abc123XYZ_-"),
            Some(YouTubeRef::Track("abc123XYZ_-".to_string()))
        );
        assert_eq!(
            parse_youtube_url("https://youtu.be/abc123"),
            Some(YouTubeRef::Track("abc123".to_string()))
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/playlist?list=OLAK5uy_kAbC"),
            Some(YouTubeRef::Album("OLAK5uy_kAbC".to_string()))
        );
        assert_eq!(
            parse_youtube_url("https://music.youtube.com/browse/MPREb_xyz"),
            Some(YouTubeRef::Album("MPREb_xyz".to_string()))
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/channel/UCabcDEF"),
            Some(YouTubeRef::Artist("UCabcDEF".to_string()))
        );
        assert_eq!(
            parse_youtube_url("https://music.youtube.com/@SomeArtist"),
            Some(YouTubeRef::Artist("@SomeArtist".to_string()))
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/playlist?list=PL123"),
            Some(YouTubeRef::Playlist("PL123".to_string()))
        );
        assert_eq!(
            parse_youtube_url("https://example.com/watch?v=abc123"),
            None
        );
    }

    #[test]
    fn watch_within_a_playlist_stays_a_track() {
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/watch?v=abc123&list=PL456"),
            Some(YouTubeRef::Track("abc123".to_string()))
        );
    }

    #[test]
    fn radio_mixes_are_not_playlists() {
        assert!(is_radio_mix("RDAMVMabc"));
        assert!(!is_radio_mix("RDCLAK5uy_abc"));
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/playlist?list=RDAMVMabc"),
            None
        );
    }

    // ---- `tests/test_youtube_music_sources.py` (mirror) ----

    /// The suite's pinned playlist (a share `si=` param rides along).
    const YTM_PLAYLIST_ID: &str = "PLx6XKQDAhfWZ4vxtvdmpkDKUnR2omdAdr";
    const YTM_PLAYLIST_URL: &str = "https://music.youtube.com/playlist?list=PLx6XKQDAhfWZ4vxtvdmpkDKUnR2omdAdr&si=icIkqaRdB2014lcl";

    /// Mirrors `test_parse_playlist_url_with_share_param`,
    /// `test_parse_playlist_browse_url` and
    /// `test_parse_curated_youtube_music_playlist`.
    #[test]
    fn a_youtube_music_playlist_url_stays_a_playlist() {
        // A share `si=` param does not confuse the parser.
        assert_eq!(
            parse_youtube_url(YTM_PLAYLIST_URL),
            Some(YouTubeRef::Playlist(YTM_PLAYLIST_ID.to_string()))
        );
        // The `/browse/VL…` short form.
        assert_eq!(
            parse_youtube_url(&format!(
                "https://music.youtube.com/browse/VL{YTM_PLAYLIST_ID}"
            )),
            Some(YouTubeRef::Playlist(YTM_PLAYLIST_ID.to_string()))
        );
        // A `RDCLAK5uy_…` curated playlist is a playlist, not a radio mix.
        assert_eq!(
            parse_youtube_url(
                "https://music.youtube.com/playlist?list=RDCLAK5uy_kmPRjHDECIcuVwnKsx"
            ),
            Some(YouTubeRef::Playlist(
                "RDCLAK5uy_kmPRjHDECIcuVwnKsx".to_string()
            ))
        );
    }

    /// Mirrors `test_parse_artist_handle_url` and
    /// `test_parse_artist_handle_on_youtube_com_and_encoded`.
    #[test]
    fn a_youtube_handle_is_an_artist_and_is_percent_decoded() {
        assert_eq!(
            parse_youtube_url("https://music.youtube.com/@HenriqueeJuliano"),
            Some(YouTubeRef::Artist("@HenriqueeJuliano".to_string()))
        );
        // The plain `youtube.com` host and a percent-encoded handle.
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/@Jo%C3%A3oGomes/videos?si=x"),
            Some(YouTubeRef::Artist("@JoãoGomes".to_string()))
        );
    }

    /// Mirrors `test_parse_album_audio_playlist_is_still_an_album`.
    #[test]
    fn an_olak_audio_playlist_is_an_album() {
        assert_eq!(
            parse_youtube_url("https://music.youtube.com/playlist?list=OLAK5uy_abc123"),
            Some(YouTubeRef::Album("OLAK5uy_abc123".to_string()))
        );
    }

    #[test]
    fn spotify_url_prefers_a_track_link_then_a_search() {
        assert_eq!(
            spotify_open_url(&json!({ "url": "https://open.spotify.com/track/xyz" })),
            "https://open.spotify.com/track/xyz"
        );
        assert_eq!(
            spotify_open_url(&json!({ "name": "Yellow", "artists": ["Coldplay"] })),
            "https://open.spotify.com/search/Coldplay%20Yellow"
        );
        assert_eq!(spotify_open_url(&json!({ "name": "" })), "");
    }

    #[test]
    fn text_query_splits_on_a_single_dash() {
        assert_eq!(
            parse_text_search_query(" Coldplay - Yellow "),
            (vec!["Coldplay".to_string()], "Yellow".to_string())
        );
        assert_eq!(
            parse_text_search_query("Just a title"),
            (vec![], "Just a title".to_string())
        );
        assert_eq!(parse_text_search_query("   "), (vec![], String::new()));
    }
}
