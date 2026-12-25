//! Music-video search: YouTube Music's video results as search-page cards, and
//! the song a music video belongs to (`API-05-07`, `API-05-08`).
//!
//! Ports the search half of `downtify/downloads/music_video.py`: `search_videos`
//! (with `video_result`, `song_title_of`, `song_credit_of`), `pick_song` and
//! `find_song`. The rows it works on are the ones [`crate::ytmusic_search`]
//! emits (`videoId`, `title`, `duration_seconds`, `resultType`, `videoType`,
//! `artists`, `cover_url`), so where Python reads a `thumbnails` array or a
//! `views`/`duration` text, this reads `cover_url`/`duration_seconds` instead.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::matching::{artists_overlap, text_or_empty, titles_match};
use crate::song::Song;
use crate::ytmusic::{SearchFilter, YtMusicSearch};
use crate::ytmusic_search::InnerTubeSearch;

/// Extensions a saved video can have, most wanted first (`VIDEO_EXTENSIONS`).
pub const VIDEO_EXTENSIONS: [&str; 3] = [".mp4", ".mkv", ".webm"];

/// YouTube Music's type for an artist's official music video (`OFFICIAL_TYPE`).
pub const OFFICIAL_VIDEO_TYPE: &str = "MUSIC_VIDEO_TYPE_OMV";

/// What a YouTube video id looks like (`_VIDEO_ID_RE`, anchored).
static VIDEO_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").expect("valid id regex"));

/// Bracketed decorations of a video title: "(Official Music Video)",
/// "[4K Remaster]", "(Clip officiel)" (`_DECORATION_RE`).
static DECORATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*[\(\[][^\)\]]*\b(official|oficial|officiel|video|vídeo|clip|mv|hd|4k|hq|remaster(?:ed)?)\b[^\)\]]*[\)\]]",
    )
    .expect("valid decoration regex")
});

/// A YouTube watch URL for `video_id` (`watch_url`).
pub fn watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

/// `value` when it is shaped like a YouTube video id, else `''`
/// (`valid_video_id`).
pub fn valid_video_id(value: &str) -> String {
    let text = value.trim();
    if VIDEO_ID_RE.is_match(text) {
        text.to_string()
    } else {
        String::new()
    }
}

/// A row's credited artists as plain names (`_row_artists`).
pub fn row_artists(row: &Value) -> Vec<String> {
    row.get("artists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| text_or_empty(item.get("name")).trim().to_string())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// A video's title without "(Official Video)"-style decorations
/// (`clean_video_title`).
pub fn clean_video_title(title: &str) -> String {
    DECORATION_RE.replace_all(title, "").trim().to_string()
}

/// A row's length in seconds (`_seconds`): `duration_seconds` first, else a
/// `mm:ss`/`hh:mm:ss` `duration` text; `None` when unknown or zero.
fn seconds(row: &Value) -> Option<f64> {
    if let Some(value) = row.get("duration_seconds").and_then(Value::as_f64)
        && value > 0.0
    {
        return Some(value);
    }
    let text = text_or_empty(row.get("duration"));
    if text.is_empty() {
        return None;
    }
    let mut total: i64 = 0;
    for part in text.split(':') {
        let Ok(value) = part.trim().parse::<i64>() else {
            return None;
        };
        total = total * 60 + value;
    }
    if total > 0 { Some(total as f64) } else { None }
}

/// A length as `m:ss` / `h:mm:ss`, for a card's `duration` text.
fn clock(total: i64) -> String {
    let (hours, minutes, secs) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// The song a video's title names: decorations dropped, and an "Artist - "
/// prefix too when it is one of `artists` (`song_title_of`).
pub fn song_title_of(video_title: &str, artists: &[String]) -> String {
    let title = clean_video_title(video_title);
    if let Some((head, rest)) = title.split_once(" - ")
        && !rest.trim().is_empty()
    {
        let wanted: HashSet<String> = artists.iter().map(|a| a.to_lowercase()).collect();
        if wanted.contains(&head.trim().to_lowercase()) {
            return rest.trim().to_string();
        }
    }
    title
}

/// `(title, artists)` of the song a video is of (`song_credit_of`). An upload
/// by someone else (a fan's channel) names the song in its title the usual way,
/// "Artist - Title | extra": then that artist and title, not the uploader's
/// name. An official video is its own artist's.
pub fn song_credit_of(
    video_title: &str,
    artists: &[String],
    official: bool,
) -> (String, Vec<String>) {
    let title = song_title_of(video_title, artists);
    if official || title != clean_video_title(video_title) {
        return (title, artists.to_vec());
    }
    if let Some((head, rest)) = title.split_once(" - ") {
        let rest = rest.split(" | ").next().unwrap_or("").trim().to_string();
        let head = head.trim().to_string();
        if !head.is_empty() && !rest.is_empty() {
            return (rest, vec![head]);
        }
    }
    (title, artists.to_vec())
}

/// A row's thumbnail URL (`_thumbnail`): its `cover_url`, else YouTube's own
/// hqdefault for the id.
fn thumbnail(row: &Value, video_id: &str) -> String {
    let cover = text_or_empty(row.get("cover_url"));
    if !cover.is_empty() {
        return cover;
    }
    format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")
}

/// A music-video search result as the search page's card (`video_result`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoCard {
    /// The video's YouTube id.
    pub video_id: String,
    /// The video's own title.
    pub title: String,
    /// The song the video is of.
    pub song_title: String,
    /// Who uploaded it (YouTube Music's credit).
    pub artists: Vec<String>,
    /// Whose song it is (the same, unless a fan's upload names someone else's).
    pub song_artists: Vec<String>,
    /// Its length as text (`m:ss`), `''` when unknown.
    pub duration: String,
    /// Its length in seconds, `null` when unknown.
    pub duration_seconds: Option<i64>,
    /// Its cover.
    pub thumbnail_url: String,
    /// Whether YouTube Music types it as the artist's official music video.
    pub official: bool,
    /// Its view count as text (`''` — not carried by the YT Music search rows).
    pub views: String,
    /// Its watch URL.
    pub url: String,
}

/// A YouTube Music video search row as a search page card, `None` when it
/// names no video (`video_result`).
pub fn video_result(row: &Value) -> Option<VideoCard> {
    if !row.is_object() {
        return None;
    }
    let video_id = valid_video_id(&text_or_empty(row.get("videoId")));
    if video_id.is_empty() {
        return None;
    }
    let title = text_or_empty(row.get("title")).trim().to_string();
    let artists = row_artists(row);
    let secs = seconds(row);
    let official = text_or_empty(row.get("videoType")) == OFFICIAL_VIDEO_TYPE;
    let (song_title, song_artists) = song_credit_of(&title, &artists, official);
    Some(VideoCard {
        video_id: video_id.clone(),
        title,
        song_title,
        artists,
        song_artists,
        duration: secs.map(|s| clock(s as i64)).unwrap_or_default(),
        duration_seconds: secs.map(|s| s as i64),
        thumbnail_url: thumbnail(row, &video_id),
        official,
        views: text_or_empty(row.get("views")),
        url: watch_url(&video_id),
    })
}

/// YouTube Music's video results for `query`, as search page cards
/// (`search_videos`). Each video once, in YouTube Music's order.
pub async fn search_videos(client: &InnerTubeSearch, query: &str, limit: usize) -> Vec<VideoCard> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let rows = client
        .search(query, Some(SearchFilter::Videos), limit.max(10))
        .await
        .unwrap_or_default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut found: Vec<VideoCard> = Vec::new();
    for row in &rows {
        let Some(card) = video_result(row) else {
            continue;
        };
        if !seen.insert(card.video_id.clone()) {
            continue;
        }
        found.push(card);
        if found.len() >= limit {
            break;
        }
    }
    found
}

/// The song search row that is the video's song: same title and artist, the
/// closest length first (`pick_song`).
pub fn pick_song(
    rows: &[Value],
    title: &str,
    artists: &[String],
    duration: Option<f64>,
) -> Option<Value> {
    let title_value = Value::String(title.to_string());
    let mut best: Option<(f64, usize, &Value)> = None;
    for (index, row) in rows.iter().enumerate() {
        if text_or_empty(row.get("videoId")).is_empty() {
            continue;
        }
        if !titles_match(Some(&title_value), row.get("title")) {
            continue;
        }
        if !artists_overlap(Some(artists), row) {
            continue;
        }
        let length = seconds(row);
        let gap = match (length, duration) {
            (Some(length), Some(duration)) if length > 0.0 && duration > 0.0 => {
                (length - duration).abs()
            }
            _ => 0.0,
        };
        let better = match &best {
            None => true,
            Some((best_gap, best_index, _)) => {
                gap < *best_gap || (gap == *best_gap && index < *best_index)
            }
        };
        if better {
            best = Some((gap, index, row));
        }
    }
    best.map(|(_, _, row)| row.clone())
}

/// One YT Music song row as a [`Song`], the shape `/api/download/url` accepts
/// as a metadata row (`_result_to_song`).
pub fn song_from_row(row: &Value) -> Song {
    let artists = row_artists(row);
    let album_name = row
        .get("album")
        .and_then(|album| album.get("name"))
        .map(|name| text_or_empty(Some(name)))
        .unwrap_or_default();
    let video_id = text_or_empty(row.get("videoId"));
    Song {
        song_id: video_id.clone(),
        name: text_or_empty(row.get("title")),
        artist: artists.join(", "),
        artists,
        album_name,
        cover_url: text_or_empty(row.get("cover_url")),
        duration: seconds(row).unwrap_or(0.0) as i64,
        url: format!("https://music.youtube.com/watch?v={video_id}"),
        source: "youtube".to_string(),
        ..Song::default()
    }
}

/// The song a music video belongs to, on YouTube Music (`find_song`).
pub async fn find_song(
    client: &InnerTubeSearch,
    title: &str,
    artists: &[String],
    duration: Option<f64>,
) -> Option<Song> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let first = artists.first().map(String::as_str).unwrap_or("");
    let query = format!("{first} {title}").trim().to_string();
    let rows = client
        .search(&query, Some(SearchFilter::Songs), 10)
        .await
        .unwrap_or_default();
    pick_song(&rows, title, artists, duration).map(|row| song_from_row(&row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn video_ids_are_validated() {
        assert_eq!(valid_video_id("abcdefghijk"), "abcdefghijk");
        assert_eq!(valid_video_id("  abcdefghijk  "), "abcdefghijk");
        assert_eq!(valid_video_id("short"), "");
        assert_eq!(valid_video_id("toolongvideoid"), "");
        assert_eq!(valid_video_id("bad id here!"), "");
    }

    #[test]
    fn decorations_are_stripped_from_a_title() {
        assert_eq!(
            clean_video_title("Adele - Hello (Official Music Video)"),
            "Adele - Hello"
        );
        assert_eq!(clean_video_title("Song [4K Remaster]"), "Song");
        assert_eq!(clean_video_title("Song (Clip officiel)"), "Song");
        assert_eq!(clean_video_title("Just a Song"), "Just a Song");
    }

    #[test]
    fn a_song_title_drops_an_artist_prefix() {
        let artists = vec!["Adele".to_string()];
        assert_eq!(
            song_title_of("Adele - Hello (Official Music Video)", &artists),
            "Hello"
        );
        // The head isn't a credited artist: keep it.
        assert_eq!(
            song_title_of("Some Fan - Hello", &artists),
            "Some Fan - Hello"
        );
    }

    #[test]
    fn an_official_video_keeps_its_own_artists() {
        let artists = vec!["Adele".to_string()];
        let (title, credited) = song_credit_of("Adele - Hello", &artists, true);
        assert_eq!(title, "Hello");
        assert_eq!(credited, vec!["Adele".to_string()]);
    }

    #[test]
    fn a_fan_upload_credit_names_the_songs_artist() {
        let artists = vec!["Some Fan Channel".to_string()];
        let (title, credited) = song_credit_of("Adele - Hello | lyric video", &artists, false);
        assert_eq!(title, "Hello");
        assert_eq!(credited, vec!["Adele".to_string()]);
    }

    #[test]
    fn a_video_row_becomes_a_card() {
        let artists = vec!["Adele".to_string()];
        let row = json!({
            "videoId": "abcdefghijk",
            "title": "Adele - Hello (Official Music Video)",
            "duration_seconds": 295,
            "resultType": "video",
            "videoType": "MUSIC_VIDEO_TYPE_OMV",
            "artists": [{"name": "Adele"}],
            "cover_url": "https://img.example/hello.jpg",
        });
        let card = video_result(&row).unwrap();
        assert_eq!(card.video_id, "abcdefghijk");
        assert_eq!(card.song_title, "Hello");
        assert_eq!(card.artists, artists);
        assert_eq!(card.song_artists, artists);
        assert_eq!(card.duration, "4:55");
        assert_eq!(card.duration_seconds, Some(295));
        assert_eq!(card.thumbnail_url, "https://img.example/hello.jpg");
        assert!(card.official);
        assert_eq!(card.url, "https://www.youtube.com/watch?v=abcdefghijk");
    }

    #[test]
    fn a_row_without_an_id_is_no_card() {
        assert!(video_result(&json!({"title": "No id"})).is_none());
        // A missing cover falls back to YouTube's own thumbnail.
        let card = video_result(&json!({"videoId": "abcdefghijk", "title": "X"})).unwrap();
        assert_eq!(
            card.thumbnail_url,
            "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg"
        );
        assert_eq!(card.duration, "");
        assert_eq!(card.duration_seconds, None);
    }

    #[test]
    fn pick_song_keeps_the_closest_length() {
        let artists = vec!["Adele".to_string()];
        let rows = vec![
            json!({"videoId": "aaaaaaaaaaa", "title": "Hello", "duration_seconds": 200,
                   "artists": [{"name": "Adele"}]}),
            json!({"videoId": "bbbbbbbbbbb", "title": "Hello", "duration_seconds": 295,
                   "artists": [{"name": "Adele"}]}),
        ];
        let picked = pick_song(&rows, "Hello", &artists, Some(293.0)).unwrap();
        assert_eq!(picked["videoId"], json!("bbbbbbbbbbb"));
    }

    #[test]
    fn pick_song_rejects_a_foreign_artist() {
        let artists = vec!["Adele".to_string()];
        let rows = vec![json!({"videoId": "ccccccccccc", "title": "Hello",
                               "artists": [{"name": "Someone Else"}]})];
        assert!(pick_song(&rows, "Hello", &artists, None).is_none());
    }

    #[test]
    fn a_picked_row_becomes_a_song() {
        let row = json!({
            "videoId": "abcdefghijk",
            "title": "Hello",
            "duration_seconds": 295,
            "artists": [{"name": "Adele"}],
            "album": {"name": "25"},
            "cover_url": "https://img.example/hello.jpg",
        });
        let song = song_from_row(&row);
        assert_eq!(song.song_id, "abcdefghijk");
        assert_eq!(song.name, "Hello");
        assert_eq!(song.artists, vec!["Adele".to_string()]);
        assert_eq!(song.album_name, "25");
        assert_eq!(song.duration, 295);
        assert_eq!(song.source, "youtube");
    }
}
