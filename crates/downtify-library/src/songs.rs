//! The library's files by song, so a watch never downloads a song the library
//! already holds under another name.
//!
//! Ports `downtify/library/songs.py`. An artist watch lists its releases on
//! YouTube Music, while a playlist download is named from Spotify's metadata —
//! and the two spell the same song differently (`Way 2 Sexy (with Future &
//! Young Thug)` on Spotify is `Way 2 Sexy (feat. Future & Young Thug)` on
//! YouTube Music), so the name-based "already downloaded" check misses it and
//! the song is fetched a second time. The same happens inside one artist's
//! catalogue (a single that is also on the album, an album and its deluxe
//! edition).
//!
//! A song here is a *song key* (the first artist and the title, with
//! `(feat. …)` / `(with …)` / remaster tags folded away, plus the album/
//! explicit/`from` tags) together with its length: two files of one key whose
//! lengths differ by more than [`SAME_SONG_SECONDS`] are different recordings
//! (a live version, an extended mix) and are never taken for each other. A
//! file or a track whose length is unknown never matches. Two files sharing an
//! ISRC are the same recording with a wider length tolerance
//! ([`ISRC_SECONDS`]).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use downtify_core::paths::SLSKD_LIBRARY_PREFIX;
use downtify_tagging::isrc;

use crate::catalog::song_key;
use crate::metadata::read_audio_metadata;

/// Lengths (seconds) of one song in two sources differ by a second or two
/// (encoder padding, rounding); a different recording by far more.
pub const SAME_SONG_SECONDS: f64 = 3.0;

/// Two files with one ISRC are the same recording; a length further off than
/// this is a mislabelled one (an extended mix tagged with the single's code).
pub const ISRC_SECONDS: f64 = 10.0;

/// Title tags that name no other recording: the album's (explicit) version, or
/// the film a song is from, as one catalogue spells it and another leaves out.
static SAME_RECORDING_TAG: LazyLock<Regex> = LazyLock::new(|| {
    // One line on purpose: a raw string keeps `\` and the newline literal.
    Regex::new(
        r"(?i)\s*(?:[(\[]\s*(?:album|explicit|original|lp)(?:\s+(?:version|mix))?\s*[)\]]|\s-\s(?:album|explicit|original|lp)\s+(?:version|mix)\s*$|[(\[]\s*from\s[^)\]]*[)\]])",
    )
    .expect("valid regex")
});

/// A non-negative length (0 when missing).
fn length(value: f64) -> f64 {
    if value.is_nan() { 0.0 } else { value.max(0.0) }
}

/// The song identity here: the first artist and the title (the album/explicit/
/// `from` tags stripped), `''` when either half is missing (`_key`).
///
/// Both halves are needed — a title alone matches too much.
fn key_of(artists: &[String], title: &str) -> String {
    let first = artists.first().map(String::as_str).unwrap_or("");
    let cleaned = SAME_RECORDING_TAG.replace_all(title, "");
    let key = song_key(first, &cleaned);
    if key.starts_with('|') || key.ends_with('|') {
        String::new()
    } else {
        key
    }
}

/// *song*'s key here (first artist and title), `''` when either is missing
/// (`song_identity`).
pub fn song_identity(artists: &[String], title: &str) -> String {
    key_of(artists, title)
}

/// Whether the file at *path* holds *song*: the same ISRC (a length within
/// [`ISRC_SECONDS`]), else the same song key and a length within
/// [`SAME_SONG_SECONDS`], from the file's own tags (`same_recording`).
pub fn same_recording(
    path: &Path,
    artists: &[String],
    title: &str,
    duration: f64,
    isrc_code: &str,
) -> bool {
    let key = key_of(artists, title);
    let wanted = length(duration);
    let code = isrc::normalize(isrc_code);
    if code.is_empty() && (key.is_empty() || wanted <= 0.0) {
        return false;
    }
    let meta = read_audio_metadata(path);
    let found = length(meta.duration);
    if !code.is_empty() && isrc::normalize(&meta.isrc) == code {
        return !(found > 0.0 && wanted > 0.0) || (found - wanted).abs() <= ISRC_SECONDS;
    }
    if key.is_empty() || wanted <= 0.0 {
        return false;
    }
    let tag_artists = if meta.artists.is_empty() {
        vec![meta.artist.clone()]
    } else {
        meta.artists.clone()
    };
    found > 0.0
        && (found - wanted).abs() <= SAME_SONG_SECONDS
        && key_of(&tag_artists, &meta.title) == key
}

/// One library listing row: a stored file with the tags used to match it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SongRow {
    /// The library-relative path (forward slashes).
    pub file: String,
    /// The `artist` tag text as stored.
    pub artist: String,
    /// The title.
    pub title: String,
    /// The length in seconds (0 when unknown).
    pub duration: f64,
    /// The recording's ISRC (empty when none).
    pub isrc: String,
}

/// Library files by song (see the module docstring).
///
/// Built from library listing rows (`file`, `artist`, `title`, `duration`,
/// `isrc`); [`add`](LibrarySongs::add) records a file downloaded meanwhile, so
/// a later release of the same sweep finds it too.
#[derive(Debug, Clone, Default)]
pub struct LibrarySongs {
    songs: HashMap<String, Vec<(String, f64)>>,
    isrcs: HashMap<String, Vec<(String, f64)>>,
    files: HashSet<String>,
}

impl LibrarySongs {
    /// An empty set.
    pub fn new() -> Self {
        LibrarySongs::default()
    }

    /// Build from library listing *rows*.
    pub fn from_rows(rows: &[SongRow]) -> Self {
        let mut songs = LibrarySongs::new();
        for row in rows {
            songs.put(
                &row.file,
                key_of(std::slice::from_ref(&row.artist), &row.title),
                length(row.duration),
                &row.isrc,
            );
        }
        songs
    }

    /// Record one file under *key* and *isrc*.
    fn put(&mut self, name: &str, key: String, length: f64, isrc_code: &str) {
        let name = name.trim().replace('\\', "/");
        if name.is_empty() {
            return;
        }
        self.files.insert(name.clone());
        if !key.is_empty() && length > 0.0 {
            self.songs
                .entry(key)
                .or_default()
                .push((name.clone(), length));
        }
        let code = isrc::normalize(isrc_code);
        if !code.is_empty() {
            self.isrcs.entry(code).or_default().push((name, length));
        }
    }

    /// Whether the library lists *filename* (a library path).
    pub fn holds(&self, filename: &str) -> bool {
        self.files.contains(&filename.trim().replace('\\', "/"))
    }

    /// Remember *filename* as holding a song by these tags.
    pub fn add(
        &mut self,
        filename: &str,
        artists: &[String],
        title: &str,
        duration: f64,
        isrc: &str,
    ) {
        self.put(filename, key_of(artists, title), length(duration), isrc);
    }

    /// The library file already holding this song, else `None` (`find`).
    ///
    /// The closest length wins; a file outside slskd's folder is preferred
    /// over one in it.
    pub fn find(
        &self,
        artists: &[String],
        title: &str,
        duration: f64,
        isrc: &str,
    ) -> Option<String> {
        let wanted = length(duration);
        // The recording's own code first: the same recording whatever the
        // titles say (a length far off is another edit sharing a code).
        let mut by_code: Vec<(bool, f64, String)> = Vec::new();
        if let Some(entries) = self.isrcs.get(&isrc::normalize(isrc)) {
            for (name, other) in entries {
                if !(wanted > 0.0 && *other > 0.0) || (*other - wanted).abs() <= ISRC_SECONDS {
                    by_code.push((
                        name.starts_with(SLSKD_LIBRARY_PREFIX),
                        (*other - wanted).abs(),
                        name.clone(),
                    ));
                }
            }
        }
        if !by_code.is_empty() {
            by_code.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            return Some(by_code[0].2.clone());
        }
        let key = key_of(artists, title);
        if key.is_empty() || wanted <= 0.0 {
            return None;
        }
        let mut close: Vec<(bool, f64, String)> = Vec::new();
        if let Some(entries) = self.songs.get(&key) {
            for (name, other) in entries {
                if (*other - wanted).abs() <= SAME_SONG_SECONDS {
                    close.push((
                        name.starts_with(SLSKD_LIBRARY_PREFIX),
                        (*other - wanted).abs(),
                        name.clone(),
                    ));
                }
            }
        }
        if close.is_empty() {
            return None;
        }
        close.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        Some(close[0].2.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(file: &str, artist: &str, title: &str, duration: f64) -> SongRow {
        SongRow {
            file: file.to_string(),
            artist: artist.to_string(),
            title: title.to_string(),
            duration,
            isrc: String::new(),
        }
    }

    #[test]
    fn a_song_key_needs_both_halves() {
        assert_eq!(key_of(&["A".into()], "Song"), song_key("A", "Song"));
        // A missing title or artist makes no key.
        assert_eq!(key_of(&[], "Song"), "");
        assert_eq!(key_of(&["A".into()], ""), "");
    }

    #[test]
    fn the_album_and_from_tags_are_folded_away() {
        let plain = song_identity(&["A".into()], "Tum Hi Ho");
        assert_eq!(
            song_identity(&["A".into()], "Tum Hi Ho (Album Version)"),
            plain
        );
        assert_eq!(song_identity(&["A".into()], "Tum Hi Ho (Explicit)"), plain);
        assert_eq!(
            song_identity(&["A".into()], "Tum Hi Ho (From \"Aashiqui 2\")"),
            plain
        );
        // A tag that names another recording is kept.
        assert_ne!(song_identity(&["A".into()], "Tum Hi Ho (Live)"), plain);
    }

    #[test]
    fn the_first_artist_is_used() {
        let names: Vec<String> = vec!["Future".into(), "Young Thug".into()];
        assert_eq!(
            song_identity(&names, "Way 2 Sexy"),
            song_key("Future", "Way 2 Sexy")
        );
    }

    #[test]
    fn holds_normalizes_a_backslash_path() {
        let songs = LibrarySongs::from_rows(&[row("Artist\\Song.mp3", "A", "S", 200.0)]);
        assert!(songs.holds("Artist/Song.mp3"));
        assert!(!songs.holds("Other.mp3"));
    }

    #[test]
    fn a_same_titled_song_released_under_a_new_tag_is_found() {
        let songs =
            LibrarySongs::from_rows(&[row("A/Tum Hi Ho.mp3", "A. R. Rahman", "Tum Hi Ho", 262.0)]);
        // Spotify's re-release spells the title with the film tag.
        let found = songs.find(
            &["A. R. Rahman".into()],
            "Tum Hi Ho (From \"Aashiqui 2\")",
            263.0,
            "",
        );
        assert_eq!(found.as_deref(), Some("A/Tum Hi Ho.mp3"));
    }

    #[test]
    fn a_length_far_off_is_a_different_recording() {
        let songs = LibrarySongs::from_rows(&[row("A/Live.mp3", "A", "Song", 300.0)]);
        assert_eq!(songs.find(&["A".into()], "Song", 200.0, ""), None);
    }

    #[test]
    fn an_unknown_length_never_matches() {
        let songs = LibrarySongs::from_rows(&[row("A/Song.mp3", "A", "Song", 0.0)]);
        assert_eq!(songs.find(&["A".into()], "Song", 200.0, ""), None);
        // And a song whose length is unknown finds nothing.
        let songs = LibrarySongs::from_rows(&[row("A/Song.mp3", "A", "Song", 200.0)]);
        assert_eq!(songs.find(&["A".into()], "Song", 0.0, ""), None);
    }

    #[test]
    fn a_file_outside_slskd_is_preferred() {
        let songs = LibrarySongs::from_rows(&[
            row("slskd/A/Song.mp3", "A", "Song", 200.0),
            row("A/Song.mp3", "A", "Song", 200.0),
        ]);
        assert_eq!(
            songs.find(&["A".into()], "Song", 200.0, "").as_deref(),
            Some("A/Song.mp3")
        );
    }

    #[test]
    fn an_added_file_is_found_too() {
        let mut songs = LibrarySongs::new();
        songs.add("A/Song.mp3", &["A".into()], "Song", 200.0, "");
        assert!(songs.holds("A/Song.mp3"));
        assert_eq!(
            songs.find(&["A".into()], "Song", 201.0, "").as_deref(),
            Some("A/Song.mp3")
        );
    }

    #[test]
    fn same_recording_gives_up_with_nothing_to_go_on() {
        // No usable ISRC, no key and no length: it answers before touching the
        // file, so a path that does not exist is fine.
        let missing = std::path::Path::new("/nonexistent/downtify/song.mp3");
        assert!(!same_recording(missing, &[], "", 0.0, ""));
    }
}
