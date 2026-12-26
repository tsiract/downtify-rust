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

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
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
use crate::cover_variants;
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

/// Fetches one URL's bytes (`None`/empty on any failure). A seam so a
/// download's size order is checked without the network — Python's suite
/// monkeypatches the same `_fetch_cover`.
pub type ByteFetcher =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + Send>> + Send + Sync>;

/// The picture at `url` at the biggest size its service lists
/// (`downloader._download_cover`).
///
/// The page often lists a smaller size than the service keeps, so the bigger
/// variants [`larger_variants`](crate::cover_variants::larger_variants) gives
/// are asked first (each one must read as an image), then Spotify's largest
/// address when it differs from `url`, else `url` itself.
pub async fn download_cover(client: &HttpClient, url: &str) -> Option<Vec<u8>> {
    let http = client.raw().clone();
    let bytes: ByteFetcher = Arc::new(move |url| {
        let http = http.clone();
        Box::pin(async move { fetch(&http, &url).await })
    });
    download_cover_via(url, &bytes).await
}

/// `download_cover`'s size order, with the byte fetch supplied (the seam
/// `a_download_tries_the_bigger_size_first` swaps).
async fn download_cover_via(url: &str, bytes: &ByteFetcher) -> Option<Vec<u8>> {
    if url.is_empty() {
        return None;
    }
    for bigger in cover_variants::larger_variants(url) {
        if let Some(data) = bytes(bigger).await
            && image_size::image_short_side(&data) != 0
        {
            return Some(data);
        }
    }
    let largest = spotify::largest_cover_url(url);
    if largest != url
        && let Some(data) = bytes(largest).await
    {
        return Some(data);
    }
    bytes(url.to_string()).await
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

    pick_best(candidates, have)
}

/// The largest of `candidates`, but only when it is strictly wider than what
/// the file already has (`have`) — so a re-run never rewrites for nothing.
fn pick_best(candidates: Vec<CoverCandidate>, have: u32) -> Option<CoverCandidate> {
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

    /// A minimal PNG the header reader can size (as the Python suite builds).
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        data.extend_from_slice(&13u32.to_be_bytes());
        data.extend_from_slice(b"IHDR");
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&[0x08, 0x06, 0, 0, 0]);
        data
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
    fn same_song_mirrors_the_python_parametrization() {
        // Mirrors `test_same_song` (`tests/test_cover_goal.py`): the title's
        // bracketed / ` - Live` tail is ignored, and the song's first artist
        // has to be among the search hit's.
        let song = Song {
            name: "Last Thing You Need (from GTAVI: The Album)".to_string(),
            artists: vec![
                "Morgan Wallen".to_string(),
                "Grand Theft Auto VI".to_string(),
            ],
            ..Song::default()
        };
        let title = "Last Thing You Need (from GTAVI: The Album)";
        assert!(same_song(&song, &["Morgan Wallen".to_string()], title));
        assert!(same_song(
            &song,
            &["Morgan Wallen".to_string(), "Other".to_string()],
            "Last Thing You Need"
        ));
        assert!(same_song(
            &song,
            &["Morgan Wallen".to_string()],
            "Last Thing You Need - Live"
        ));
        assert!(!same_song(
            &song,
            &["Morgan Wallen".to_string()],
            "Been By Now"
        ));
        assert!(!same_song(&song, &["Somebody Else".to_string()], title));
        assert!(!same_song(&song, &[], title));
    }

    #[test]
    fn current_cover_reads_a_folder_image() {
        // Mirrors `test_current_cover_measures_a_folder_image` and
        // `test_current_cover_is_none_without_artwork` (`test_cover_sources.py`).
        let dir = std::env::temp_dir().join(format!(
            "downtify-cover-current-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let track = dir.join("track.mp3");
        std::fs::write(&track, vec![0u8; 32]).unwrap();
        assert!(current_cover(&track).is_none());

        std::fs::write(dir.join("cover.jpg"), png(300, 300)).unwrap();
        let found = current_cover(&track).expect("the folder cover is read");
        assert_eq!(found.width, 300);
        assert_eq!(found.source, SOURCE_FILE);
        let _ = std::fs::remove_dir_all(&dir);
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

    /// A Spotify mix cover, at the size the page lists (`MADE`).
    const MADE: &str = "https://pickasso.spotifycdn.com/image/ab67c0de0000{size}\
                        /dt/v1/img/topic/chill/06HL4z0CvFAxyc27GXpf02/en";
    /// An editorial playlist cover (`EDITORIAL`).
    const EDITORIAL: &str = "https://image-cdn-fa.spotifycdn.com/image/ab67706f00000003{h}";

    /// The URLs a download asked for, in order (Python's `asked`).
    type Asked = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    #[tokio::test]
    async fn a_download_tries_the_bigger_size_first() {
        // Mirrors `test_a_download_tries_the_bigger_size_first`
        // (`tests/test_cover_upgrade.py`): the mix's page lists `deef`, but the
        // download asks for `bada` — its biggest size — and stops there.
        let asked: Asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let big = png(1280, 1280);
        let bytes: ByteFetcher = {
            let asked = asked.clone();
            let big = big.clone();
            std::sync::Arc::new(move |url: String| {
                asked.lock().unwrap().push(url.clone());
                let data = if url.contains("bada") {
                    big.clone()
                } else {
                    png(320, 320)
                };
                Box::pin(async move { Some(data) })
            })
        };
        let url = MADE.replace("{size}", "deef");
        assert_eq!(download_cover_via(&url, &bytes).await, Some(big));
        assert_eq!(*asked.lock().unwrap(), vec![MADE.replace("{size}", "bada")]);
    }

    #[tokio::test]
    async fn a_download_falls_back_when_the_bigger_size_is_missing() {
        // Mirrors `test_a_download_falls_back_when_the_bigger_size_is_missing`:
        // the bigger size 404s, so the listed address is asked last and kept.
        let asked: Asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let bytes: ByteFetcher = {
            let asked = asked.clone();
            std::sync::Arc::new(move |url: String| {
                asked.lock().unwrap().push(url.clone());
                let data = if url.contains("00000004") {
                    None
                } else {
                    Some(png(640, 640))
                };
                Box::pin(async move { data })
            })
        };
        let url = EDITORIAL.replace("{h}", "abc");
        let data = download_cover_via(&url, &bytes)
            .await
            .expect("the listed size is kept");
        assert_eq!(image_size::image_short_side(&data), 640);
        assert_eq!(asked.lock().unwrap().last().unwrap(), &url);
    }

    /// A candidate with just a source and a measured size, as the Python
    /// suite builds one.
    fn candidate(source: &str, width: u32) -> CoverCandidate {
        CoverCandidate {
            source: source.to_string(),
            data: Vec::new(),
            width,
            url: String::new(),
        }
    }

    #[test]
    fn best_cover_picks_the_largest_that_beats_the_current() {
        // Mirrors the selection half of `test_highest_wins_across_every_source`,
        // `test_a_named_preference_wins_even_when_it_is_smaller`,
        // `test_a_named_preference_falls_back_when_it_has_nothing`,
        // `test_a_file_without_artwork_takes_whatever_is_found`,
        // `test_nothing_is_returned_when_the_file_already_has_the_best` and
        // `test_an_equal_size_is_not_worth_rewriting_the_file_for`
        // (`tests/test_cover_sources.py`). Picking which sources to ask needs
        // the network seam the Python tests stub; this covers the choice.
        let best = pick_best(
            vec![
                candidate(SOURCE_SPOTIFY, 640),
                candidate(SOURCE_ITUNES, 1400),
                candidate(SOURCE_YOUTUBE, 1200),
            ],
            300,
        )
        .expect("iTunes wins");
        assert_eq!((best.source.as_str(), best.width), (SOURCE_ITUNES, 1400));

        // A file with no artwork at all takes whatever was found.
        let found = pick_best(vec![candidate(SOURCE_YOUTUBE, 544)], 0).unwrap();
        assert_eq!(found.width, 544);

        // The file already has the best, an equal size, or nothing was found.
        assert!(pick_best(vec![candidate(SOURCE_SPOTIFY, 640)], 1200).is_none());
        assert!(pick_best(vec![candidate(SOURCE_ITUNES, 600)], 600).is_none());
        assert!(pick_best(Vec::new(), 0).is_none());
    }

    #[test]
    fn spotify_upgrade_url_points_small_covers_at_640() {
        // Mirrors the `cover_sources.spotify_upgrade_url` half of
        // `test_small_cover_on_any_spotify_host_is_pointed_at_640`
        // (`tests/test_spotify_cover_size.py`): the same 640 px rewrite on
        // either of Spotify's image hosts.
        let id = "322b8ded39dc108536090089";
        for host in [
            "https://i.scdn.co/image/",
            "https://image-cdn-fa.spotifycdn.com/image/",
        ] {
            for prefix in ["ab67616d00001e02", "ab67616d00004851"] {
                let small = format!("{host}{prefix}{id}");
                let largest = format!("{host}ab67616d0000b273{id}");
                assert_eq!(spotify_upgrade_url(&small), largest, "{small}");
            }
        }
    }
}
