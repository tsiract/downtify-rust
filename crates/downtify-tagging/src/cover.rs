//! Find the best cover art available for a track (`RES-05`, `INT-06`).
//!
//! A track's own source often offers a small cover — Spotify's largest is
//! 640px, and a library downloaded by an older Downtify often carries 300px —
//! while the same release is published at 1400px or more elsewhere. This
//! module asks the known sources (Spotify, iTunes, YouTube Music, Deezer) for
//! the release's cover at the configured size, all at once, measures what
//! comes back, and hands back the one the user's preference asks for.
//!
//! iTunes and YouTube Music resize their master image to the size asked for,
//! and send the master itself when it is smaller — never an enlarged copy — so
//! a cover's measured size is its real detail.
//!
//! Nothing here writes to a file; the download and upgrade layers decide
//! whether a candidate is worth embedding. Ports
//! `downtify/tagging/cover_sources.py`.

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use downtify_core::naming::{file_name_key, title_key};
use downtify_sources::http::HttpClient;
use downtify_sources::song::Song;
use downtify_sources::ytmusic::{SearchFilter, YtMusicSearch};
use downtify_sources::ytmusic_search::InnerTubeSearch;
use downtify_sources::{deezer, itunes, matching, spotify};

use crate::cover_art;
use crate::image_size;

/// How long a single cover fetch may take before it's abandoned.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The cover already embedded in (or next to) the file.
pub const SOURCE_FILE: &str = "file";
/// A cover from Spotify's image host.
pub const SOURCE_SPOTIFY: &str = "spotify";
/// A cover from the iTunes / Apple Music store.
pub const SOURCE_ITUNES: &str = "itunes";
/// A cover from YouTube Music.
pub const SOURCE_YOUTUBE: &str = "youtube-music";
/// A cover from Deezer.
pub const SOURCE_DEEZER: &str = "deezer";

/// The "where should artwork come from" setting value that asks every source
/// and keeps the largest image.
pub const PREFERENCE_HIGHEST: &str = "highest";

/// The settings values `artwork_sources` offers.
pub const ARTWORK_SOURCES: [&str; 4] = [
    PREFERENCE_HIGHEST,
    SOURCE_SPOTIFY,
    SOURCE_ITUNES,
    SOURCE_YOUTUBE,
];

/// The remote sources, in the order a preference falls back through them.
const REMOTE_SOURCES: [&str; 4] = [SOURCE_SPOTIFY, SOURCE_ITUNES, SOURCE_YOUTUBE, SOURCE_DEEZER];

/// One cover image, already fetched and measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverCandidate {
    /// Which source produced it ([`SOURCE_SPOTIFY`], [`SOURCE_FILE`], …).
    pub source: String,
    /// The image bytes.
    pub data: Vec<u8>,
    /// The image's short side, in pixels (`0` when unknown).
    pub width: u32,
    /// The URL it came from (`""` for the file's own cover).
    pub url: String,
}

impl CoverCandidate {
    /// A human label like `1400x1400`, or `unknown` when the size is unknown.
    pub fn size_label(&self) -> String {
        if self.width == 0 {
            "unknown".to_string()
        } else {
            format!("{}x{}", self.width, self.width)
        }
    }
}

/// Point a small Spotify image URL at the largest published size (on either of
/// Spotify's image hosts). A library tagged from the 300px variant gets the
/// 640px one without another API call.
pub fn spotify_upgrade_url(url: &str) -> String {
    spotify::largest_cover_url(url)
}

/// Rewrite a YouTube Music thumbnail's size suffix to ask for `size` pixels.
static THUMBNAIL_SIZE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"=w\d+-h\d+.*$").expect("valid regex"));

/// `url` (a YouTube Music cover) asked for at `size` pixels.
pub fn resize_thumbnail(url: &str, size: i64) -> String {
    if url.is_empty() {
        return url.to_string();
    }
    THUMBNAIL_SIZE
        .replace(url, format!("=w{size}-h{size}-l90-rj"))
        .into_owned()
}

/// The first artist and the title of `song`.
fn artist_and_title(song: &Song) -> (String, String) {
    let artist = song
        .artists
        .first()
        .cloned()
        .unwrap_or_else(|| song.artist.clone());
    (artist, song.name.clone())
}

/// Whether a search result by `artists` called `title` is `song`.
///
/// The titles match (ignoring `(Deluxe)`/` - Live` style suffixes, see
/// [`title_key`]) and `song`'s first artist is among `artists` — so another
/// song's or another artist's cover is never taken.
pub fn same_song(song: &Song, artists: &[String], title: &str) -> bool {
    let (artist, wanted) = artist_and_title(song);
    let wanted_title = title_key(&wanted);
    let wanted_artist = file_name_key(&artist);
    if wanted_title.is_empty() || wanted_artist.is_empty() {
        return false;
    }
    if title_key(title) != wanted_title {
        return false;
    }
    artists.iter().any(|a| file_name_key(a) == wanted_artist)
}

/// GET `url`, following redirects, or `None` on any failure or empty body.
async fn fetch(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    if url.is_empty() {
        return None;
    }
    let response = http.get(url).timeout(TIMEOUT).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let data = response.bytes().await.ok()?;
    if data.is_empty() {
        None
    } else {
        Some(data.to_vec())
    }
}

/// Fetch `url` and measure it, or `None` when it can't be read as an image.
async fn candidate(http: &reqwest::Client, source: &str, url: &str) -> Option<CoverCandidate> {
    let data = fetch(http, url).await?;
    let width = image_size::image_short_side(&data);
    if width == 0 {
        return None;
    }
    Some(CoverCandidate {
        source: source.to_string(),
        data,
        width,
        url: url.to_string(),
    })
}

/// The cover of `song`'s YouTube Music release, `px` wide.
async fn youtube_cover_url(client: &HttpClient, song: &Song, px: i64) -> String {
    let (artist, title) = artist_and_title(song);
    if title.is_empty() {
        return String::new();
    }
    let ytm = InnerTubeSearch::with_client(client.clone());
    let query = format!("{artist} {title}");
    let Ok(results) = ytm.search(query.trim(), Some(SearchFilter::Songs), 5).await else {
        return String::new();
    };
    for result in results {
        let url = result
            .get("cover_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        if url.is_empty() {
            continue;
        }
        let names = matching::artist_names(&result);
        let name = result.get("title").and_then(Value::as_str).unwrap_or("");
        if same_song(song, &names, name) {
            return resize_thumbnail(url, px);
        }
    }
    String::new()
}

/// The cover of the release Deezer has `song` on, `px` wide.
async fn deezer_cover_url(client: &HttpClient, song: &Song, px: i64) -> String {
    let (artist, title) = artist_and_title(song);
    if title.is_empty() {
        return String::new();
    }
    deezer::find_track_cover(client, &artist, &title, px)
        .await
        .unwrap_or_default()
}

/// The cover of `song`'s iTunes / Apple Music release, `px` wide.
async fn itunes_cover_url(client: &HttpClient, song: &Song, px: i64) -> String {
    let Ok(value) = serde_json::to_value(song) else {
        return String::new();
    };
    itunes::fetch_artwork_url(client, &value, px.max(0) as u32)
        .await
        .unwrap_or_default()
}

/// The Spotify cover for `song`, upgraded to the largest size Spotify keeps.
///
/// Uses the song's own cover URL when it has one; else fetches the track by its
/// 22-character id and upgrades that cover.
async fn spotify_cover_url(client: &HttpClient, song: &Song) -> String {
    let url = spotify_upgrade_url(&song.cover_url);
    if !url.is_empty() {
        return url;
    }
    let track_id = song.song_id.trim();
    if track_id.len() != 22 || !track_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return String::new();
    }
    match spotify::SpotifyClient::with_http(client.clone())
        .track_from_id(track_id, false)
        .await
    {
        Ok(fetched) => spotify_upgrade_url(&fetched.cover_url),
        Err(_) => String::new(),
    }
}

/// The URL `source` would fetch for `song` at `px`,
/// or `""` when that source has nothing.
async fn source_url(client: &HttpClient, source: &str, song: &Song, px: i64) -> String {
    match source {
        SOURCE_SPOTIFY => spotify_cover_url(client, song).await,
        SOURCE_ITUNES => itunes_cover_url(client, song, px).await,
        SOURCE_YOUTUBE => youtube_cover_url(client, song, px).await,
        SOURCE_DEEZER => deezer_cover_url(client, song, px).await,
        _ => String::new(),
    }
}

/// Fetch and measure the cover `source` offers for `song`, or `None`.
async fn candidate_from(
    client: &HttpClient,
    http: &reqwest::Client,
    source: &str,
    song: &Song,
    px: i64,
) -> Option<CoverCandidate> {
    let url = source_url(client, source, song, px).await;
    candidate(http, source, &url).await
}

/// The cover already embedded in (or sitting next to) `path`, or `None`.
pub fn current_cover(path: &Path) -> Option<CoverCandidate> {
    let (data, _mime) = cover_art::extract_cover_art(path);
    let data = data?;
    let width = image_size::image_short_side(&data);
    Some(CoverCandidate {
        source: SOURCE_FILE.to_string(),
        data,
        width,
        url: String::new(),
    })
}

/// Fetch and measure one cover per requested source, all at once, each asked
/// for `px` pixels; returned in `sources`' order.
pub async fn collect_candidates(
    client: &HttpClient,
    song: &Song,
    sources: &[&str],
    px: i64,
) -> Vec<CoverCandidate> {
    if sources.is_empty() {
        return Vec::new();
    }
    let http = client.raw().clone();
    let futures = sources
        .iter()
        .map(|source| candidate_from(client, &http, source, song, px));
    futures_util::future::join_all(futures)
        .await
        .into_iter()
        .flatten()
        .collect()
}

/// The remote sources in the order a preference asks them: the preferred one
/// first, then the rest; with no named preference, the default order.
pub fn preferred_order(preference: &str) -> Vec<&'static str> {
    match REMOTE_SOURCES.iter().copied().find(|s| *s == preference) {
        Some(preferred) => {
            let mut order = vec![preferred];
            order.extend(REMOTE_SOURCES.iter().copied().filter(|s| *s != preferred));
            order
        }
        None => REMOTE_SOURCES.to_vec(),
    }
}

/// The cover worth embedding, or `None` to leave the file alone.
///
/// With a named preference, that source wins as long as it beats what the file
/// already has; the others are only tried when it has nothing. With
/// [`PREFERENCE_HIGHEST`] every source is asked and the largest image wins. A
/// candidate has to be strictly larger than the current cover, so a re-run
/// never rewrites a file for nothing. Each source is asked for `px` pixels.
pub async fn best_cover(
    client: &HttpClient,
    song: &Song,
    current: Option<&CoverCandidate>,
    preference: &str,
    px: i64,
) -> Option<CoverCandidate> {
    let have = current.map(|c| c.width).unwrap_or(0);
    let order = preferred_order(preference);

    let candidates = if preference == PREFERENCE_HIGHEST {
        collect_candidates(client, song, &order, px).await
    } else {
        let mut found = Vec::new();
        for source in &order {
            found = collect_candidates(client, song, &[*source], px).await;
            if !found.is_empty() {
                // The preferred source answered; the rest are a fallback for
                // when it has nothing at all, not a size contest.
                break;
            }
        }
        found
    };

    let mut best: Option<CoverCandidate> = None;
    for candidate in candidates {
        if best.as_ref().is_none_or(|b| candidate.width > b.width) {
            best = Some(candidate);
        }
    }
    best.filter(|b| b.width > have)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Song {
        Song {
            name: "Fix You".to_string(),
            artists: vec!["Coldplay".to_string()],
            artist: "Coldplay".to_string(),
            ..Song::default()
        }
    }

    #[test]
    fn a_named_preference_is_asked_first_then_the_rest() {
        assert_eq!(
            preferred_order(SOURCE_ITUNES),
            vec![SOURCE_ITUNES, SOURCE_SPOTIFY, SOURCE_YOUTUBE, SOURCE_DEEZER]
        );
        assert_eq!(preferred_order(PREFERENCE_HIGHEST), REMOTE_SOURCES.to_vec());
    }

    #[test]
    fn same_song_matches_title_and_first_artist() {
        let song = song();
        assert!(same_song(
            &song,
            &["Coldplay".to_string()],
            "Fix You (Live)"
        ));
        assert!(!same_song(&song, &["Someone Else".to_string()], "Fix You"));
        assert!(!same_song(&song, &["Coldplay".to_string()], "Yellow"));
    }

    #[test]
    fn the_size_label_reads_in_squares_or_unknown() {
        let candidate = CoverCandidate {
            source: SOURCE_FILE.to_string(),
            data: Vec::new(),
            width: 1400,
            url: String::new(),
        };
        assert_eq!(candidate.size_label(), "1400x1400");
        let unknown = CoverCandidate {
            width: 0,
            ..candidate
        };
        assert_eq!(unknown.size_label(), "unknown");
    }

    #[test]
    fn resize_thumbnail_rewrites_the_size_suffix() {
        assert_eq!(
            resize_thumbnail("https://x/cover=w60-h60-l90-rj", 1400),
            "https://x/cover=w1400-h1400-l90-rj"
        );
        assert_eq!(resize_thumbnail("", 1400), "");
    }
}
