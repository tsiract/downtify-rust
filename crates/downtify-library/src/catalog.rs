//! The library catalog: the shared listing of what has been downloaded.
//!
//! This module holds the **pure** half of `downtify/library/catalog.py` — a
//! listing [`Entry`] and the rules derived from it: which artist a track
//! belongs to, which artist an album is listed under, its content key, the
//! credited artists, the loose "same song" key, and the album/artist/home
//! indexes the Library page renders. Everything here works from rows already
//! read off disk, so it is unit-testable without touching the filesystem.
//!
//! The stateful half — the disk walk, the RAM snapshot and the snapshot cache
//! — is wired up at the serving step (`RG-STEP-07`).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::cache_keys::file_content_key_from_name_and_size;
use crate::visibility::HiddenRules;

/// The placeholder names that stand in for "no single album artist",
/// case-folded.
const VARIOUS_ARTISTS: [&str; 2] = ["various artists", "various"];

/// Whether `name` is a "Various Artists" placeholder (case-insensitively).
fn is_various_artists(name: &str) -> bool {
    VARIOUS_ARTISTS.contains(&name.trim().to_lowercase().as_str())
}

/// A library listing row: the tags already read from a file, plus its stat.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// The stored path of the file.
    #[serde(default)]
    pub file: String,
    /// The track title.
    #[serde(default)]
    pub title: String,
    /// The `artist` tag (semicolon-joined, as some sources write it).
    #[serde(default)]
    pub artist: String,
    /// Every credited artist.
    #[serde(default)]
    pub artists: Vec<String>,
    /// The album title.
    #[serde(default)]
    pub album: String,
    /// The album-artist tag.
    #[serde(default)]
    pub album_artist: String,
    /// The track's position on its album (0 when unknown).
    #[serde(default)]
    pub track_number: i64,
    /// The four-digit year (empty when unknown).
    #[serde(default)]
    pub year: String,
    /// The full release date from the tags.
    #[serde(default)]
    pub release_date: String,
    /// The genre.
    #[serde(default)]
    pub genre: String,
    /// The duration in seconds (0 when unknown).
    #[serde(default)]
    pub duration: f64,
    /// The audio codec (`mp3`, `flac`, `aac`, `opus`, `vorbis`).
    #[serde(default)]
    pub codec: String,
    /// The bitrate in bits/s.
    #[serde(default)]
    pub bitrate: i64,
    /// The sample rate in Hz.
    #[serde(default)]
    pub sample_rate: i64,
    /// The channel count.
    #[serde(default)]
    pub channels: i64,
    /// Whether the track is marked explicit.
    #[serde(default)]
    pub explicit: bool,
    /// Whether the album is a various-artists compilation.
    #[serde(default)]
    pub compilation: bool,
    /// The recording's ISRC (empty when none).
    #[serde(default)]
    pub isrc: String,
    /// Whether the file has embedded or folder cover art.
    #[serde(default)]
    pub has_cover: bool,
    /// The cover's short side in pixels (0 when unknown).
    #[serde(default)]
    pub cover_px: i64,
    /// The file's modification time, epoch seconds.
    #[serde(default)]
    pub added: i64,
    /// The file size in bytes.
    #[serde(default)]
    pub size: i64,
    /// The playlists the file belongs to (filled by the listing, else empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub playlists: Vec<String>,
}

/// The track's first credited artist: `artists[0]`, else the first
/// semicolon-separated `artist` tag.
fn first_artist(entry: &Entry) -> String {
    for name in &entry.artists {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    entry
        .artist
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// The artist a track belongs to (album artist, else first artist).
///
/// ``Various Artists`` is treated as missing so a compilation's track belongs
/// to its own first artist. Matches `groupingArtistName` in the web app.
pub fn album_artist_of(entry: &Entry) -> String {
    let album_artist = entry.album_artist.trim();
    if !album_artist.is_empty() && !is_various_artists(album_artist) {
        return album_artist.to_string();
    }
    first_artist(entry)
}

/// The artist an album is listed under: its album-artist tag as it is — so a
/// ``Various Artists`` compilation stays one album — else the track's first
/// artist.
///
/// ``Various Artists`` only counts on a track with the compilation flag, which
/// Downtify writes on a real compilation. Matches `albumOwnerName` in the web
/// app.
pub fn album_owner_of(entry: &Entry) -> String {
    let album_artist = entry.album_artist.trim();
    if is_various_artists(album_artist) && !entry.compilation {
        return album_artist_of(entry);
    }
    if !album_artist.is_empty() {
        album_artist.to_string()
    } else {
        first_artist(entry)
    }
}

/// The ownership key of a listing row — a hash of name and size, no disk
/// access needed. Empty when the row has no usable path.
pub fn entry_content_key(entry: &Entry) -> String {
    file_content_key_from_name_and_size(&entry.file, entry.size).unwrap_or_default()
}

/// Cap on `GET /tracks?limit=` and `POST /api/library/lookup`.
pub const TRACK_QUERY_LIMIT_MAX: usize = 200;

/// Removes an optional tag (`(feat. …)`, `[Remastered]`) from a title.
static SAME_SONG_TAG: LazyLock<Regex> = LazyLock::new(|| {
    // `\x5b`/`\x5d` are the literal `[`/`]` brackets the Python class spells
    // `[([]` and `[^)\]]`.
    Regex::new(r"(?i)[(\x5b](?:(?:feat|ft|with)\b|[^)\x5d]*remaster)[^)\x5d]*[)\x5d]")
        .expect("valid regex")
});
/// Removes a trailing `feat. …`.
static FEAT_TAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s(feat|ft)\.?\s.*$").expect("valid regex"));
/// Removes a trailing `- … remaster …`.
static REMASTER_TAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s-\s[^-]*remaster[^-]*$").expect("valid regex"));
/// The separators between a track's several artists.
static ARTIST_SPLIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r",|;| & ").expect("valid regex"));
/// Combining marks left after NFD decomposition.
static COMBINING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Mn}").expect("valid regex"));

/// Case- and accent-fold a text, matching the Library page's filter.
pub fn fold_text(text: &str) -> String {
    let decomposed: String = text.nfd().collect();
    COMBINING.replace_all(&decomposed, "").to_lowercase()
}

/// A loose "already downloaded" key, kept in sync with `songKey` in the web app.
pub fn song_key(artist: &str, title: &str) -> String {
    let first = ARTIST_SPLIT.splitn(artist, 2).next().unwrap_or("").trim();
    format!("{}|{}", clean_song_key(first), clean_song_key(title))
}

fn clean_song_key(text: &str) -> String {
    let mut folded = fold_text(text);
    folded = SAME_SONG_TAG.replace_all(&folded, " ").into_owned();
    folded = FEAT_TAIL.replace_all(&folded, " ").into_owned();
    folded = REMASTER_TAIL.replace_all(&folded, " ").into_owned();
    let filtered: String = folded
        .chars()
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect();
    filtered.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every artist credited on this track: the one it belongs to
/// ([`album_artist_of`]), then every other credited artist. Never
/// `Various Artists`, and each name only once.
pub fn credited_artists_of(entry: &Entry) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let candidates = std::iter::once(album_artist_of(entry)).chain(entry.artists.iter().cloned());
    for name in candidates {
        let text = name.trim().to_string();
        let key = text.to_lowercase();
        if text.is_empty() || is_various_artists(&text) || seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        names.push(text);
    }
    names
}

/// The case-folded names with a Library page: every artist some track belongs
/// to ([`album_artist_of`]). A guest credit alone makes none.
pub fn artists_with_pages<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> HashSet<String> {
    let mut names: HashSet<String> = HashSet::new();
    for entry in entries {
        let key = album_artist_of(entry).to_lowercase();
        if !key.is_empty() && !is_various_artists(&key) {
            names.insert(key);
        }
    }
    names
}

/// One album as the Library grid shows it — its tracks, kept together.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AlbumBucket {
    /// The album title.
    pub title: String,
    /// The artist it is listed under ([`album_owner_of`]).
    pub artist: String,
    /// The album's year (the first non-empty one seen).
    pub year: String,
    /// The newest track's added time.
    pub added: i64,
    /// The album's tracks.
    pub tracks: Vec<Entry>,
}

/// Group rows into albums keyed by owner + title (case-folded).
fn group_albums(entries: &[Entry]) -> Vec<AlbumBucket> {
    let mut albums: Vec<AlbumBucket> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for entry in entries {
        let album = entry.album.trim().to_string();
        if album.is_empty() {
            continue;
        }
        let artist = album_owner_of(entry);
        let key = (artist.to_lowercase(), album.to_lowercase());
        let position = match index.get(&key) {
            Some(&position) => position,
            None => {
                let position = albums.len();
                albums.push(AlbumBucket {
                    title: album,
                    artist,
                    year: entry.year.clone(),
                    added: entry.added,
                    tracks: Vec::new(),
                });
                index.insert(key, position);
                position
            }
        };
        let bucket = &mut albums[position];
        bucket.tracks.push(entry.clone());
        bucket.added = bucket.added.max(entry.added);
        if bucket.year.is_empty() && !entry.year.is_empty() {
            bucket.year = entry.year.clone();
        }
    }
    albums
}

/// The `GET /tracks` query filters.
#[derive(Debug, Clone, Default)]
pub struct EntryFilter {
    /// Keep tracks credited to this artist.
    pub artist: String,
    /// Keep tracks on this album.
    pub album: String,
    /// Keep tracks whose text contains every word.
    pub q: String,
    /// Cap the number of rows (`0` = no cap).
    pub limit: usize,
}

/// The subset of listing rows matching an [`EntryFilter`].
pub fn filter_library_entries(entries: &[Entry], filter: &EntryFilter) -> Vec<Entry> {
    let want_artist = filter.artist.trim().to_lowercase();
    let want_album = filter.album.trim().to_lowercase();
    let words: Vec<String> = fold_text(&filter.q)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let cap = filter.limit.min(TRACK_QUERY_LIMIT_MAX);
    let mut out: Vec<Entry> = Vec::new();
    for entry in entries {
        if !want_artist.is_empty()
            && album_owner_of(entry).to_lowercase() != want_artist
            && !credited_artists_of(entry)
                .iter()
                .any(|name| name.to_lowercase() == want_artist)
        {
            continue;
        }
        if !want_album.is_empty() && entry.album.trim().to_lowercase() != want_album {
            continue;
        }
        if !words.is_empty() {
            let haystack = fold_text(&format!(
                "{} {} {} {}",
                entry.title, entry.artist, entry.album, entry.file
            ));
            if !words.iter().all(|word| haystack.contains(word.as_str())) {
                continue;
            }
        }
        out.push(entry.clone());
        if cap > 0 && out.len() >= cap {
            break;
        }
    }
    out
}

/// One album row for the Library grid.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AlbumRow {
    /// The album title.
    pub title: String,
    /// The album artist.
    pub artist: String,
    /// The album's year.
    pub year: String,
    /// The newest track's added time.
    pub added: i64,
    /// Total playtime in seconds.
    pub duration: f64,
    /// Total size in bytes.
    pub size: i64,
    /// How many tracks the album has.
    pub track_count: usize,
    /// A file to read the cover from (empty when none).
    pub cover_file: String,
    /// Why an admin sees this album hidden from other users.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden_by: Option<&'static str>,
}

/// Albums for the Library grid: counts and a cover file, newest first.
pub fn albums_index(entries: &[Entry], hidden: Option<&HiddenRules>) -> Vec<AlbumRow> {
    let mut rows: Vec<AlbumRow> = Vec::new();
    for bucket in group_albums(entries) {
        let mut duration = 0.0;
        let mut size = 0i64;
        let mut cover_file = String::new();
        for track in &bucket.tracks {
            duration += track.duration;
            size += track.size;
            if cover_file.is_empty() && track.has_cover {
                cover_file = track.file.clone();
            }
        }
        let hidden_by = hidden.and_then(|rules| rules.album_reason(&bucket.artist, &bucket.title));
        rows.push(AlbumRow {
            title: bucket.title,
            artist: bucket.artist,
            year: bucket.year,
            added: bucket.added,
            duration,
            size,
            track_count: bucket.tracks.len(),
            cover_file,
            hidden_by,
        });
    }
    rows.sort_by(|a, b| {
        b.added
            .cmp(&a.added)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    rows
}

/// One artist row for the Library grid and Discover.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ArtistRow {
    /// The artist name.
    pub name: String,
    /// The newest track's added time.
    pub added: i64,
    /// Total playtime in seconds.
    pub duration: f64,
    /// How many tracks the artist is credited on.
    pub track_count: i64,
    /// How many of those tracks are liked.
    pub liked_count: i64,
    /// How many albums the artist owns.
    pub album_count: usize,
    /// A file to read a cover from (empty when none).
    pub cover_file: String,
    /// Why an admin sees this artist hidden from other users.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden_by: Option<&'static str>,
}

/// Artists for the Library grid, by name. `liked` is the set of liked stored
/// paths.
pub fn artists_index(
    entries: &[Entry],
    liked: &HashSet<String>,
    hidden: Option<&HiddenRules>,
) -> Vec<ArtistRow> {
    let with_pages = artists_with_pages(entries);
    let mut buckets: HashMap<String, ArtistRow> = HashMap::new();
    let mut albums: HashMap<String, HashSet<String>> = HashMap::new();
    for entry in entries {
        let stored = entry.file.replace('\\', "/");
        let album = entry.album.trim().to_lowercase();
        let owner = album_owner_of(entry).to_lowercase();
        for name in credited_artists_of(entry) {
            let key = name.to_lowercase();
            if !with_pages.contains(&key) {
                continue;
            }
            let row = buckets.entry(key.clone()).or_insert_with(|| ArtistRow {
                name: name.clone(),
                added: 0,
                duration: 0.0,
                track_count: 0,
                liked_count: 0,
                album_count: 0,
                cover_file: String::new(),
                hidden_by: None,
            });
            row.track_count += 1;
            row.duration += entry.duration;
            row.added = row.added.max(entry.added);
            if liked.contains(&stored) {
                row.liked_count += 1;
            }
            if row.cover_file.is_empty() && entry.has_cover {
                row.cover_file = stored.clone();
            }
            if !album.is_empty() && key == owner {
                albums.entry(key).or_default().insert(album.clone());
            }
        }
    }
    let mut rows: Vec<ArtistRow> = Vec::new();
    for (key, mut row) in buckets {
        row.album_count = albums.get(&key).map(HashSet::len).unwrap_or(0);
        if hidden.is_some_and(|rules| rules.artist_hidden(&row.name)) {
            row.hidden_by = Some("artist");
        }
        rows.push(row);
    }
    rows.sort_by_key(|a| a.name.to_lowercase());
    rows
}

/// The saved music videos of the songs a request may see.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct VideoCounts {
    /// How many video files.
    pub files: i64,
    /// How many distinct songs.
    pub songs: i64,
    /// Total size in bytes.
    pub bytes: i64,
}

/// Counts and a short recent-album shelf for the Home page.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HomeSummary {
    /// How many tracks the request may see.
    pub track_count: usize,
    /// How many albums.
    pub album_count: usize,
    /// How many artists with a page.
    pub artist_count: usize,
    /// Total size in bytes.
    pub size: i64,
    /// How many music-video files.
    pub music_video_count: i64,
    /// How many songs have a music video.
    pub music_video_songs: i64,
    /// Total music-video size in bytes.
    pub music_video_bytes: i64,
    /// The newest albums.
    pub recent_albums: Vec<AlbumBucket>,
}

/// Build the Home page summary from listing rows.
pub fn home_summary(
    entries: &[Entry],
    recent_albums: usize,
    music_videos: VideoCounts,
) -> HomeSummary {
    let albums = group_albums(entries);
    let artists = artists_with_pages(entries);
    let size: i64 = entries.iter().map(|entry| entry.size).sum();
    let mut recent = albums.clone();
    recent.sort_by_key(|a| std::cmp::Reverse(a.added));
    recent.truncate(recent_albums);
    HomeSummary {
        track_count: entries.len(),
        album_count: albums.len(),
        artist_count: artists.len(),
        size,
        music_video_count: music_videos.files,
        music_video_songs: music_videos.songs,
        music_video_bytes: music_videos.bytes,
        recent_albums: recent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(album_artist: &str, artists: &[&str], artist: &str, compilation: bool) -> Entry {
        Entry {
            album_artist: album_artist.into(),
            artists: artists.iter().map(|s| s.to_string()).collect(),
            artist: artist.into(),
            compilation,
            ..Default::default()
        }
    }

    #[test]
    fn album_artist_prefers_the_album_artist_tag() {
        let e = entry("Coldplay", &["Coldplay"], "", false);
        assert_eq!(album_artist_of(&e), "Coldplay");
    }

    #[test]
    fn a_various_artists_track_falls_back_to_its_first_artist() {
        let e = entry("Various Artists", &["Zé Neto & Cristiano"], "", false);
        assert_eq!(album_artist_of(&e), "Zé Neto & Cristiano");
    }

    #[test]
    fn the_owner_keeps_a_flagged_compilation_whole() {
        let flagged = entry("Various Artists", &["A", "B"], "", true);
        assert_eq!(album_owner_of(&flagged), "Various Artists");
        // Without the flag it stays with its first artist's album.
        let unflagged = entry("Various Artists", &["A", "B"], "", false);
        assert_eq!(album_owner_of(&unflagged), "A");
    }

    #[test]
    fn a_missing_album_artist_falls_through_to_the_artist_tag() {
        let e = entry("", &[], "Henrique; Juliano", false);
        assert_eq!(album_artist_of(&e), "Henrique");
        assert_eq!(album_owner_of(&e), "Henrique");
    }

    #[test]
    fn the_content_key_needs_a_path_and_matches_by_name_and_size() {
        let mut e = Entry {
            size: 42,
            ..Default::default()
        };
        assert_eq!(entry_content_key(&e), "");
        e.file = "C:\\Music\\Song.MP3".into();
        let key = entry_content_key(&e);
        let other = file_content_key_from_name_and_size("song.mp3", 42).unwrap();
        assert_eq!(key, other);
    }

    #[test]
    fn accent_and_case_folding_matches_the_filter() {
        assert_eq!(fold_text("Café"), "cafe");
        assert_eq!(fold_text("ZÉ NETO"), "ze neto");
        assert_eq!(fold_text("  ÄÖÜ  "), "  aou  ");
    }

    #[test]
    fn the_same_song_key_drops_tags_and_features() {
        assert_eq!(song_key("Alice", "Song"), "alice|song");
        // A feat. credit and a remaster tag fall away on both sides.
        assert_eq!(
            song_key("Alice feat. Bob", "Song (Remastered)"),
            song_key("Alice", "Song")
        );
        // Only the first of several artists counts.
        assert_eq!(song_key("Alice; Bob", "Song"), "alice|song");
    }

    #[test]
    fn credited_artists_skip_various_artists_and_duplicates() {
        let e = entry("Various Artists", &["Alice", "Bob"], "", false);
        assert_eq!(credited_artists_of(&e), vec!["Alice", "Bob"]);
        let e = entry("Alice", &["Alice", "Bob"], "", false);
        assert_eq!(credited_artists_of(&e), vec!["Alice", "Bob"]);
    }

    #[test]
    fn only_artists_some_track_belongs_to_get_a_page() {
        let rows = vec![
            entry("Alice", &["Alice", "Bob"], "", false),
            entry("Carol", &["Carol"], "", false),
        ];
        let pages = artists_with_pages(&rows);
        assert!(pages.contains("alice"));
        assert!(pages.contains("carol"));
        // A guest credit alone (Bob) makes no page.
        assert!(!pages.contains("bob"));
    }

    #[test]
    fn albums_group_by_owner_and_keep_a_compilation_whole() {
        let rows = vec![
            Entry {
                album: "Hits".into(),
                album_artist: "Various Artists".into(),
                artists: vec!["A".into()],
                compilation: true,
                ..Default::default()
            },
            Entry {
                album: "Hits".into(),
                album_artist: "Various Artists".into(),
                artists: vec!["B".into()],
                compilation: true,
                ..Default::default()
            },
        ];
        let albums = group_albums(&rows);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].artist, "Various Artists");
        assert_eq!(albums[0].tracks.len(), 2);
    }

    #[test]
    fn the_track_filter_narrows_by_artist_album_and_words() {
        let rows = vec![
            Entry {
                title: "Yellow".into(),
                artist: "Coldplay".into(),
                album: "Parachutes".into(),
                album_artist: "Coldplay".into(),
                artists: vec!["Coldplay".into()],
                ..Default::default()
            },
            Entry {
                title: "Sunburn".into(),
                artist: "Muse".into(),
                album: "Showbiz".into(),
                album_artist: "Muse".into(),
                artists: vec!["Muse".into()],
                ..Default::default()
            },
        ];
        assert_eq!(
            filter_library_entries(
                &rows,
                &EntryFilter {
                    artist: "Coldplay".into(),
                    ..Default::default()
                }
            )
            .len(),
            1
        );
        assert_eq!(
            filter_library_entries(
                &rows,
                &EntryFilter {
                    q: "showbiz".into(),
                    ..Default::default()
                }
            )[0]
            .title,
            "Sunburn"
        );
        assert_eq!(
            filter_library_entries(
                &rows,
                &EntryFilter {
                    limit: 1,
                    ..Default::default()
                }
            )
            .len(),
            1
        );
    }

    #[test]
    fn the_album_index_counts_tracks_and_picks_a_cover() {
        let rows = vec![
            Entry {
                title: "A".into(),
                album: "Parachutes".into(),
                album_artist: "Coldplay".into(),
                artists: vec!["Coldplay".into()],
                duration: 10.0,
                size: 100,
                added: 5,
                has_cover: false,
                ..Default::default()
            },
            Entry {
                title: "B".into(),
                album: "Parachutes".into(),
                album_artist: "Coldplay".into(),
                artists: vec!["Coldplay".into()],
                duration: 20.0,
                size: 200,
                added: 7,
                has_cover: true,
                file: "Coldplay/B.mp3".into(),
                ..Default::default()
            },
        ];
        let albums = albums_index(&rows, None);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].track_count, 2);
        assert_eq!(albums[0].size, 300);
        assert_eq!(albums[0].duration, 30.0);
        assert_eq!(albums[0].added, 7);
        assert_eq!(albums[0].cover_file, "Coldplay/B.mp3");
    }

    #[test]
    fn the_artist_index_counts_albums_and_likes() {
        let rows = vec![
            Entry {
                title: "Yellow".into(),
                album: "Parachutes".into(),
                album_artist: "Coldplay".into(),
                artists: vec!["Coldplay".into()],
                file: "Coldplay/Parachutes/Yellow.mp3".into(),
                ..Default::default()
            },
            Entry {
                title: "Clocks".into(),
                album: "A Rush of Blood".into(),
                album_artist: "Coldplay".into(),
                artists: vec!["Coldplay".into()],
                file: "Coldplay/A Rush/Clocks.mp3".into(),
                ..Default::default()
            },
        ];
        let liked: HashSet<String> = ["Coldplay/Parachutes/Yellow.mp3".to_string()]
            .into_iter()
            .collect();
        let artists = artists_index(&rows, &liked, None);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].name, "Coldplay");
        assert_eq!(artists[0].track_count, 2);
        assert_eq!(artists[0].album_count, 2);
        assert_eq!(artists[0].liked_count, 1);
    }
}
