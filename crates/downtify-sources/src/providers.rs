//! Provider-facing browse searches (`RES-01`), the Rust home of the Python
//! `downtify/sources/providers.py` results the Subsonic bridge's online search
//! and the download fallbacks read: [`search_songs`] and the search-row →
//! [`Song`] conversion [`song_from_search_row`] (`_result_to_song`), the album
//! browse search [`search_albums`] with its row mapper [`album_summary`]
//! (`_album_summary`), and the slskd free-text fallback
//! [`song_stub_from_text_query`] (`song_stub_from_text_query`).
//!
//! The rows it works on are the ones [`crate::ytmusic_search`] emits
//! (`videoId`, `title`, `duration_seconds`, `artists`, `cover_url`,
//! `album`), so where Python reads a `thumbnails` array this reads
//! `cover_url`; an album row's `year` and `type` are not exposed by that
//! reader yet, so [`album_summary`] leaves `year`/`release_type` empty (see its
//! doc).

use std::sync::LazyLock;
use std::sync::atomic::{AtomicI64, Ordering};

use regex::Regex;
use serde_json::{Value, json};

use crate::matching::text_or_empty;
use crate::music_video::song_from_row;
use crate::song::Song;
use crate::urls::{parse_text_search_query, spotify_open_url};
use crate::ytmusic::{SearchFilter, YtMusicSearch};
use crate::ytmusic_artists::DEFAULT_COVER_RESOLUTION;

/// The largest size a first request may ask for (`_MAX_FIRST_REQUEST`).
const MAX_FIRST_REQUEST: i64 = 3000;

/// The `Cover size` setting in pixels (`_cover_resolution`).
static COVER_RESOLUTION: AtomicI64 = AtomicI64::new(DEFAULT_COVER_RESOLUTION);

/// The `Minimum cover size` setting (`_cover_minimum`), never below zero.
static COVER_MINIMUM: AtomicI64 = AtomicI64::new(0);

/// Set the requested cover size (`set_cover_resolution`).
pub fn set_cover_resolution(pixels: i64) {
    COVER_RESOLUTION.store(pixels, Ordering::Relaxed);
}

/// Set the minimum acceptable cover size (`set_cover_minimum`); a zero or
/// missing value turns the floor off.
pub fn set_cover_minimum(pixels: i64) {
    COVER_MINIMUM.store(pixels.max(0), Ordering::Relaxed);
}

/// The size a YouTube cover is asked for: the requested size, raised to the
/// minimum when one is set, never above [`MAX_FIRST_REQUEST`]
/// (`cover_resolution`).
pub fn cover_resolution() -> i64 {
    let requested = COVER_RESOLUTION.load(Ordering::Relaxed);
    let minimum = COVER_MINIMUM.load(Ordering::Relaxed);
    requested.max(minimum.min(MAX_FIRST_REQUEST))
}

/// A featuring credit in a title's parenthesised tail (`_TITLE_FEATURING_RE`).
static TITLE_FEATURING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\(\[]\s*(?:feat\.?|ft\.?|featuring)\s+(.+?)\s*[\)\]]\s*$")
        .expect("valid featuring regex")
});

/// Add a featured artist named in the title's `(feat. X)` suffix to `artists`
/// (`_extract_title_featuring_artist`), for the case where YouTube Music's own
/// artists list doesn't credit them at all.
pub fn extract_title_featuring_artist(title: &str, artists: &[String]) -> Vec<String> {
    let Some(captures) = TITLE_FEATURING.captures(title) else {
        return artists.to_vec();
    };
    let featured = captures
        .get(1)
        .map(|group| group.as_str().trim())
        .unwrap_or("");
    if featured.is_empty() {
        return artists.to_vec();
    }
    let lowered = featured.to_lowercase();
    if artists.iter().any(|name| name.to_lowercase() == lowered) {
        return artists.to_vec();
    }
    let mut out = artists.to_vec();
    out.push(featured.to_string());
    out
}

/// One YouTube Music search row as a [`Song`], `None` when it names no video
/// (`_result_to_song`).
pub fn song_from_search_row(row: &Value) -> Option<Song> {
    if text_or_empty(row.get("videoId")).is_empty() {
        return None;
    }
    let mut song = song_from_row(row);
    let artists = extract_title_featuring_artist(&song.name.clone(), &song.artists);
    if artists != song.artists {
        song.set_artists(artists);
    }
    Some(song)
}

/// YouTube Music's `songs` search results as songs (`search_songs`). A search
/// that fails yields no songs.
pub async fn search_songs<S>(ytm: &S, query: &str, limit: usize) -> Vec<Song>
where
    S: YtMusicSearch + Sync,
{
    if query.trim().is_empty() {
        return Vec::new();
    }
    let rows = ytm
        .search(query, Some(SearchFilter::Songs), limit)
        .await
        .unwrap_or_default();
    rows.iter().filter_map(song_from_search_row).collect()
}

/// YouTube Music's `albums` search results as album summaries
/// (`search_albums`). A search that fails yields no albums.
pub async fn search_albums<S>(ytm: &S, query: &str, limit: usize) -> Vec<Value>
where
    S: YtMusicSearch + Sync,
{
    if query.trim().is_empty() {
        return Vec::new();
    }
    let rows = ytm
        .search(query, Some(SearchFilter::Albums), limit)
        .await
        .unwrap_or_default();
    rows.iter().filter_map(album_summary).collect()
}

/// One YouTube Music album search row as a summary (`_album_summary`), `None`
/// when it names no album.
///
/// Its `album_id` is the row's `browseId` (`MPREb_…`), or its `playlistId`
/// (`OLAK5uy_…`) when the row is an audio playlist instead — the Rust reader
/// exposes either. Python reads `year` and `type` off the row; the Rust reader
/// does not carry them yet, so `year` and `release_type` come back empty and
/// `explicit` false.
pub fn album_summary(result: &Value) -> Option<Value> {
    let browse_id = text_or_empty(result.get("browseId")).trim().to_string();
    let playlist_id = text_or_empty(result.get("playlistId")).trim().to_string();
    let album_id = if browse_id.is_empty() {
        playlist_id.clone()
    } else {
        browse_id.clone()
    };
    if album_id.is_empty() {
        return None;
    }
    let artists: Vec<String> = result
        .get("artists")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|entry| text_or_empty(entry.get("name")).trim().to_string())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let cover = text_or_empty(result.get("cover_url")).to_string();
    let url = if browse_id.is_empty() {
        format!("https://music.youtube.com/playlist?list={playlist_id}")
    } else {
        format!("https://music.youtube.com/browse/{browse_id}")
    };
    Some(json!({
        "album_id": album_id,
        "name": text_or_empty(result.get("title")),
        "artists": artists,
        "artist": artists.join(", "),
        "cover_url": cover,
        "year": "",
        "explicit": false,
        "url": url,
        "source": "youtube",
        "release_type": "",
    }))
}

/// Build a minimal song row for slskd matching when browse search has no hits
/// (`song_stub_from_text_query`). `None` for a blank query.
pub fn song_stub_from_text_query(query: &str) -> Option<Value> {
    let (artists, title) = parse_text_search_query(query);
    let text = query.trim();
    if text.is_empty() {
        return None;
    }
    let song_id = format!("search-{:08x}", crc32(text.as_bytes()));
    let mut row = json!({
        "song_id": song_id,
        "name": title,
        "artists": artists,
        "album_name": "",
        "cover_url": "",
        "duration": 0,
        "url": format!("downtify-search:{song_id}"),
        "explicit": false,
        "year": "",
        "release_date": "",
        "source": "text_search",
    });
    let spotify = spotify_open_url(&row);
    if let Value::Object(map) = &mut row {
        map.insert("spotify_url".to_string(), Value::String(spotify));
    }
    Some(row)
}

/// CRC-32 (IEEE, what `zlib.crc32` computes).
fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_featuring_credit_in_the_title_is_added() {
        let artists = vec!["KNEECAP".to_string()];
        let out =
            extract_title_featuring_artist("Better Way To Live (feat. Grian Chatten)", &artists);
        assert_eq!(
            out,
            vec!["KNEECAP".to_string(), "Grian Chatten".to_string()]
        );
    }

    #[test]
    fn an_already_credited_featured_artist_is_not_duplicated() {
        let artists = vec!["A".to_string(), "B".to_string()];
        let out = extract_title_featuring_artist("Song (ft. B)", &artists);
        assert_eq!(out, artists);
    }

    #[test]
    fn a_title_without_a_featuring_credit_is_unchanged() {
        let artists = vec!["Adele".to_string()];
        assert_eq!(extract_title_featuring_artist("Hello", &artists), artists);
    }

    #[test]
    fn a_row_without_a_video_id_is_dropped() {
        assert!(song_from_search_row(&json!({"title": "Hello"})).is_none());
    }

    #[test]
    fn a_search_row_becomes_a_song() {
        let song = song_from_search_row(&json!({
            "videoId": "abcdefghijk",
            "title": "Hello",
            "duration_seconds": 295,
            "artists": [{"name": "Adele"}],
            "album": {"name": "25"},
            "cover_url": "https://img.example/hello.jpg",
        }))
        .unwrap();
        assert_eq!(song.song_id, "abcdefghijk");
        assert_eq!(song.name, "Hello");
        assert_eq!(song.artists, vec!["Adele".to_string()]);
        assert_eq!(song.album_name, "25");
        assert_eq!(song.duration, 295);
        assert_eq!(song.source, "youtube");
    }

    /// A search that returns rows yields the songs they name.
    struct Rows(Vec<Value>);

    impl YtMusicSearch for Rows {
        async fn search(
            &self,
            _query: &str,
            _filter: Option<SearchFilter>,
            _limit: usize,
        ) -> crate::error::Result<Vec<Value>> {
            Ok(self.0.clone())
        }

        async fn album_tracks(&self, _browse_id: &str) -> crate::error::Result<Vec<Value>> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn search_songs_keeps_the_rows_with_a_video() {
        let client = Rows(vec![
            json!({"videoId": "abcdefghijk", "title": "Hello", "artists": [{"name": "Adele"}]}),
            json!({"title": "No video"}),
        ]);
        let songs = search_songs(&client, "hello", 10).await;
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].song_id, "abcdefghijk");
    }

    #[tokio::test]
    async fn a_blank_query_searches_nothing() {
        let client = Rows(vec![json!({"videoId": "abcdefghijk", "title": "Hello"})]);
        assert!(search_songs(&client, "   ", 10).await.is_empty());
    }

    #[test]
    fn crc32_matches_zlib_for_a_known_string() {
        // `zlib.crc32(b"hello")` == 0x3610a686.
        assert_eq!(crc32(b"hello"), 0x3610_a686);
    }

    #[test]
    fn a_text_query_stub_carries_its_search_id_and_spotify_link() {
        let row = song_stub_from_text_query("Coldplay - Yellow").unwrap();
        assert_eq!(row["source"], json!("text_search"));
        assert_eq!(row["name"], json!("Yellow"));
        assert_eq!(row["artists"], json!(["Coldplay"]));
        assert_eq!(row["duration"], json!(0));
        let id = row["song_id"].as_str().unwrap();
        assert!(id.starts_with("search-"));
        assert_eq!(id.len(), "search-".len() + 8);
        assert_eq!(row["url"], json!(format!("downtify-search:{id}")));
        assert_eq!(
            row["spotify_url"],
            json!("https://open.spotify.com/search/Coldplay%20Yellow")
        );
    }

    #[test]
    fn a_blank_text_query_has_no_stub() {
        assert!(song_stub_from_text_query("   ").is_none());
    }

    // ---- `tests/test_text_search_stub.py` (mirror) ----

    /// Mirrors `test_parse_artist_dash_title`.
    #[test]
    fn parse_artist_dash_title() {
        let (artists, title) = parse_text_search_query("Daft Punk - One More Time");
        assert_eq!(artists, vec!["Daft Punk".to_string()]);
        assert_eq!(title, "One More Time");
    }

    /// Mirrors `test_song_stub_from_text_query`: the id keys the download
    /// queue, so it must not change between runs (`crc32` of the full query).
    #[test]
    fn song_stub_from_text_query_pins_a_stable_search_id() {
        let stub = song_stub_from_text_query("Daft Punk - One More Time").unwrap();
        assert_eq!(stub["name"], json!("One More Time"));
        assert_eq!(stub["artists"], json!(["Daft Punk"]));
        assert_eq!(stub["source"], json!("text_search"));
        assert_eq!(stub["song_id"], json!("search-20026982"));
        assert_eq!(
            stub["song_id"],
            json!(format!(
                "search-{:08x}",
                crc32(b"Daft Punk - One More Time")
            ))
        );
        assert_eq!(
            stub["spotify_url"],
            json!("https://open.spotify.com/search/Daft%20Punk%20One%20More%20Time")
        );
    }

    /// Mirrors `test_spotify_open_url_uses_existing_spotify_link`.
    #[test]
    fn spotify_open_url_uses_existing_spotify_link() {
        let song = json!({
            "name": "Track",
            "artists": ["A"],
            "url": "https://open.spotify.com/track/abc123",
        });
        assert_eq!(
            spotify_open_url(&song),
            "https://open.spotify.com/track/abc123"
        );
    }

    /// Mirrors `test_spotify_open_url_builds_search_for_youtube_rows`.
    #[test]
    fn spotify_open_url_builds_search_for_youtube_rows() {
        let song = json!({
            "name": "One More Time",
            "artists": ["Daft Punk"],
            "url": "https://music.youtube.com/watch?v=xyz",
        });
        assert_eq!(
            spotify_open_url(&song),
            "https://open.spotify.com/search/Daft%20Punk%20One%20More%20Time"
        );
    }

    #[test]
    fn an_album_row_becomes_a_summary() {
        let album = album_summary(&json!({
            "browseId": "MPREb_parachutes",
            "title": "Parachutes",
            "artists": [{"name": "Coldplay"}],
            "cover_url": "https://img.example/parachutes.jpg",
        }))
        .unwrap();
        assert_eq!(album["album_id"], json!("MPREb_parachutes"));
        assert_eq!(album["name"], json!("Parachutes"));
        assert_eq!(album["artist"], json!("Coldplay"));
        assert_eq!(
            album["url"],
            json!("https://music.youtube.com/browse/MPREb_parachutes")
        );
        assert_eq!(album["source"], json!("youtube"));
        assert_eq!(album["year"], json!(""));
        assert_eq!(album["release_type"], json!(""));
    }

    #[test]
    fn an_album_row_without_an_id_is_dropped() {
        assert!(album_summary(&json!({"title": "No id"})).is_none());
    }

    #[tokio::test]
    async fn search_albums_maps_the_rows_it_gets() {
        let client = Rows(vec![
            json!({"browseId": "MPREb_a", "title": "A", "artists": [{"name": "X"}]}),
            json!({"title": "no id"}),
        ]);
        let albums = search_albums(&client, "a", 10).await;
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0]["album_id"], json!("MPREb_a"));
    }

    #[tokio::test]
    async fn a_blank_album_query_searches_nothing() {
        let client = Rows(vec![json!({"browseId": "MPREb_a", "title": "A"})]);
        assert!(search_albums(&client, "  ", 10).await.is_empty());
    }
}
