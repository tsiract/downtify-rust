//! Reading embedded audio tags for library / player display.
//!
//! One read of a file's tags yields every display field the library needs:
//! `title`, `artist`, `artists`, `album`, `album_artist`, `track_number`,
//! `year`, `release_date`, `genre`, `duration`, the audio format (`codec`,
//! `bitrate`, `sample_rate`, `channels`), the `explicit` mark, the
//! `compilation` flag and the `isrc` — plus, for a listing row, the cover's
//! presence and size and the file's stat.
//!
//! Ports `downtify/library/metadata.py`.

use std::path::Path;

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::prelude::ItemKey;
use lofty::tag::Tag;

use downtify_core::naming::is_act_of;
use downtify_tagging::advisory::{ADVISORY_TAG, MP4_ADVISORY_ATOM, is_explicit_value};
use downtify_tagging::cover_art::extract_cover_art;
use downtify_tagging::image_size::image_short_side;
use downtify_tagging::isrc;

use crate::catalog::Entry;

/// The display tags read from one audio file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioMetadata {
    /// The title.
    pub title: String,
    /// The `artist` tag text (semicolon-joined).
    pub artist: String,
    /// Every credited artist, one entry each.
    pub artists: Vec<String>,
    /// The album title.
    pub album: String,
    /// The album-artist tag.
    pub album_artist: String,
    /// The track's position on its album (0 when unknown).
    pub track_number: i64,
    /// The four-digit year (empty when unknown).
    pub year: String,
    /// The full release date.
    pub release_date: String,
    /// The genre.
    pub genre: String,
    /// The duration in seconds (0 when unknown).
    pub duration: f64,
    /// Whether the track is marked explicit.
    pub explicit: bool,
    /// Whether the album is a various-artists compilation.
    pub compilation: bool,
    /// The recording's ISRC (empty when none).
    pub isrc: String,
    /// The audio codec (`mp3`, `flac`, `aac`, `opus`, `vorbis`).
    pub codec: String,
    /// The bitrate in bits/s.
    pub bitrate: i64,
    /// The sample rate in Hz.
    pub sample_rate: i64,
    /// The channel count.
    pub channels: i64,
}

/// The artists in an `artist` tag's text, for a file with no `ARTISTS` tag:
/// split on the first of `;`, ` / ` or `, ` it contains — the web app's own
/// rule. `AC/DC` stays whole, and so does a text that is the file's
/// *album_artist* too (`Earth, Wind & Fire` on its own album): that is one
/// name. So does a split whose names make up the album artist (an act YouTube
/// Music credited as its members).
pub fn split_artists(artist: &str, album_artist: &str) -> Vec<String> {
    let text = artist.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let album_artist = album_artist.trim();
    if !album_artist.is_empty() && text.to_lowercase() == album_artist.to_lowercase() {
        return vec![text.to_string()];
    }
    for sep in [";", " / ", ", "] {
        if text.contains(sep) {
            let parts: Vec<String> = text
                .split(sep)
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect();
            if is_act_of(&parts, album_artist) {
                return vec![album_artist.to_string()];
            }
            return parts;
        }
    }
    vec![text.to_string()]
}

/// The codec, in the names a client knows. `""` when unknown.
fn codec(file_type: lofty::file::FileType) -> &'static str {
    use lofty::file::FileType;
    match file_type {
        FileType::Mpeg => "mp3",
        FileType::Flac => "flac",
        FileType::Opus => "opus",
        FileType::Vorbis => "vorbis",
        // mutagen reports an M4A's codec as `''` when unknown, which the
        // Python falls back to `aac`; ALAC and the rest read the same here.
        FileType::Mp4 | FileType::Aac => "aac",
        _ => "",
    }
}

/// `3`, `'3'` or `'3/12'` -> 3; anything unreadable -> 0.
fn track_number(value: &str) -> i64 {
    let text = value.split('/').next().unwrap_or("").trim();
    text.parse::<i64>().map(|n| n.max(0)).unwrap_or(0)
}

/// The first four digits of a date text, or `""`.
fn year_of(value: &str) -> String {
    let first: String = value.trim().chars().take(4).collect();
    if first.len() == 4 && first.chars().all(|c| c.is_ascii_digit()) {
        first
    } else {
        String::new()
    }
}

/// The `ARTISTS` tag — one artist per value — or `[]` when the file has none.
fn multi_value_artists(tag: &Tag) -> Vec<String> {
    let keys = [
        ItemKey::TrackArtists,
        ItemKey::Unknown("ARTISTS".to_string()),
        ItemKey::Unknown("----:com.apple.iTunes:ARTISTS".to_string()),
    ];
    for key in keys {
        let values: Vec<String> = tag
            .get_strings(&key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
        if !values.is_empty() {
            return values;
        }
    }
    Vec::new()
}

/// Whether the file is marked explicit: an `ITUNESADVISORY` text or an MP4
/// `rtng` atom.
fn read_explicit(tag: &Tag) -> bool {
    let keys = [
        ItemKey::ParentalAdvisory,
        ItemKey::Unknown(ADVISORY_TAG.to_string()),
        ItemKey::Unknown(MP4_ADVISORY_ATOM.to_string()),
    ];
    keys.iter().any(|key| {
        tag.get_string(key)
            .map(|value| is_explicit_value(value.trim()))
            .unwrap_or(false)
    })
}

/// Whether the file carries the compilation flag: ID3 `TCMP`, MP4 `cpil` or a
/// Vorbis `COMPILATION` comment.
fn read_compilation(tag: &Tag) -> bool {
    let keys = [
        ItemKey::FlagCompilation,
        ItemKey::Unknown("COMPILATION".to_string()),
    ];
    keys.iter().any(|key| {
        tag.get_string(key)
            .map(|value| {
                let value = value.trim();
                value == "1" || value.eq_ignore_ascii_case("true")
            })
            .unwrap_or(false)
    })
}

/// Return the display tags read from `path`. Every field is empty/zero when
/// the file isn't there or its tags can't be read.
pub fn read_audio_metadata(path: &Path) -> AudioMetadata {
    if !path.is_file() {
        return AudioMetadata::default();
    }
    let Ok(tagged) = lofty::read_from_path(path) else {
        return AudioMetadata::default();
    };
    let properties = tagged.properties();
    let format = AudioMetadata {
        codec: codec(tagged.file_type()).to_string(),
        bitrate: properties.overall_bitrate().map(i64::from).unwrap_or(0),
        sample_rate: properties.sample_rate().map(i64::from).unwrap_or(0),
        channels: properties.channels().map(i64::from).unwrap_or(0),
        duration: {
            let seconds = properties.duration().as_secs_f64();
            if seconds > 0.0 {
                (seconds * 100.0).round() / 100.0
            } else {
                0.0
            }
        },
        ..AudioMetadata::default()
    };
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return format;
    };

    let get = |key: &ItemKey| tag.get_string(key).unwrap_or("").to_string();
    let artist = tag
        .get_strings(&ItemKey::TrackArtist)
        .map(str::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    let album_artist = get(&ItemKey::AlbumArtist);
    let release_date = get(&ItemKey::RecordingDate);
    let mut artists = multi_value_artists(tag);
    if artists.is_empty() {
        artists = split_artists(&artist, &album_artist);
    }

    AudioMetadata {
        title: get(&ItemKey::TrackTitle),
        artist,
        artists,
        album: get(&ItemKey::AlbumTitle),
        album_artist,
        track_number: track_number(&get(&ItemKey::TrackNumber)),
        year: year_of(&release_date),
        release_date,
        genre: get(&ItemKey::Genre),
        explicit: read_explicit(tag),
        compilation: read_compilation(tag),
        isrc: isrc::read(path),
        ..format
    }
}

/// `(added, size)`: the file's modification time in epoch seconds and its size
/// in bytes, or `(0, 0)` when the stat fails.
pub fn file_stat_fields(full_path: &Path) -> (i64, i64) {
    let Ok(metadata) = std::fs::metadata(full_path) else {
        return (0, 0);
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_secs() as i64)
        .unwrap_or(0);
    (modified, metadata.len() as i64)
}

/// Parse `Artist - Title` from the basename when tags are missing.
fn fallback_title_from_filename(path: &Path) -> (String, String) {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if let Some(index) = stem.find(" - ")
        && index > 0
    {
        let title = stem[index + 3..].trim().to_string();
        let artist = stem[..index].trim().to_string();
        return (title, artist);
    }
    (stem, String::new())
}

/// Build one `/tracks` row using tags, then filename fallbacks.
pub fn library_entry_for_file(stored_path: &str, full_path: &Path) -> Entry {
    let meta = read_audio_metadata(full_path);
    let (fallback_title, fallback_artist) = fallback_title_from_filename(full_path);
    let title = non_empty(&meta.title).unwrap_or(fallback_title);
    let artist = non_empty(&meta.artist).unwrap_or(fallback_artist);
    let artists: Vec<String> = meta
        .artists
        .iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let artists = if artists.is_empty() {
        split_artists(&artist, &meta.album_artist)
    } else {
        artists
    };
    let (cover_data, _mime) = if full_path.is_file() {
        extract_cover_art(full_path)
    } else {
        (None, None)
    };
    let cover_bytes = cover_data.as_deref().unwrap_or(&[]);
    let (added, size) = file_stat_fields(full_path);
    Entry {
        file: stored_path.to_string(),
        title,
        artist,
        artists,
        album: meta.album.trim().to_string(),
        album_artist: meta.album_artist.trim().to_string(),
        track_number: meta.track_number,
        year: meta.year,
        release_date: meta.release_date,
        genre: meta.genre,
        duration: meta.duration,
        codec: meta.codec,
        bitrate: meta.bitrate,
        sample_rate: meta.sample_rate,
        channels: meta.channels,
        explicit: meta.explicit,
        compilation: meta.compilation,
        isrc: meta.isrc,
        has_cover: !cover_bytes.is_empty(),
        cover_px: image_short_side(cover_bytes) as i64,
        added,
        size,
        playlists: Vec::new(),
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artists_split_only_on_the_first_separator_and_keep_an_act_whole() {
        assert_eq!(split_artists("Alice", ""), vec!["Alice"]);
        assert_eq!(
            split_artists("Alice; Bob", ""),
            vec!["Alice".to_string(), "Bob".to_string()]
        );
        // AC/DC is one name (no ` / ` separator with spaces).
        assert_eq!(split_artists("AC/DC", ""), vec!["AC/DC"]);
        // A text that is the album artist too stays whole.
        assert_eq!(
            split_artists("Earth, Wind & Fire", "Earth, Wind & Fire"),
            vec!["Earth, Wind & Fire"]
        );
        // A split whose names make up the album artist is one act.
        assert_eq!(
            split_artists("Henrique; Juliano", "Henrique, Juliano"),
            vec!["Henrique, Juliano"]
        );
        assert!(split_artists("", "").is_empty());
    }

    #[test]
    fn the_track_number_and_year_are_read_leniently() {
        assert_eq!(track_number("3/12"), 3);
        assert_eq!(track_number("7"), 7);
        assert_eq!(track_number("x"), 0);
        assert_eq!(year_of("2021-05-04"), "2021");
        assert_eq!(year_of("2021"), "2021");
        assert_eq!(year_of("nope"), "");
    }

    #[test]
    fn a_filename_fallback_reads_artist_and_title() {
        let (title, artist) = fallback_title_from_filename(Path::new("/m/Coldplay - Yellow.mp3"));
        assert_eq!(title, "Yellow");
        assert_eq!(artist, "Coldplay");
        let (title, artist) = fallback_title_from_filename(Path::new("/m/NoArtist.mp3"));
        assert_eq!(title, "NoArtist");
        assert_eq!(artist, "");
    }

    #[test]
    fn a_row_for_a_missing_file_still_carries_the_stored_path() {
        let entry = library_entry_for_file("a/b.mp3", Path::new("/no/such/file.mp3"));
        assert_eq!(entry.file, "a/b.mp3");
        assert!(entry.artists.is_empty());
        assert_eq!(entry.added, 0);
        assert_eq!(entry.size, 0);
        assert!(!entry.has_cover);
    }

    // ---- `tests/test_explicit.py` (mirror) ----

    fn tag_with(key: ItemKey, value: &str) -> Tag {
        use lofty::tag::{ItemValue, TagItem, TagType};
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_unchecked(TagItem::new(key, ItemValue::Text(value.to_string())));
        tag
    }

    #[test]
    fn only_explicit_values_count_when_read_back() {
        // Mirrors `test_only_explicit_values_count`: `1` and the older `4`
        // mark the file; `2` is "clean" and `0` says nothing.
        let advisory = |value: &str| {
            read_explicit(&tag_with(ItemKey::Unknown(ADVISORY_TAG.to_string()), value))
        };
        assert!(advisory("1"));
        assert!(advisory("4"));
        assert!(!advisory("2"));
        assert!(!advisory("0"));
        // A different key leaves the file unmarked.
        assert!(!read_explicit(&tag_with(
            ItemKey::Unknown("SOMETHING ELSE".to_string()),
            "1"
        )));
    }

    #[test]
    fn the_advisory_is_read_from_the_itunes_key_and_the_mp4_atom() {
        // `read_explicit` reads the iTunes advisory text (the ID3
        // `TXXX:ITUNESADVISORY` frame, loftily `ParentalAdvisory`) and the MP4
        // `rtng` atom alike.
        assert!(read_explicit(&tag_with(ItemKey::ParentalAdvisory, "1")));
        assert!(read_explicit(&tag_with(
            ItemKey::Unknown(MP4_ADVISORY_ATOM.to_string()),
            "1"
        )));
        assert!(!read_explicit(&tag_with(ItemKey::ParentalAdvisory, "2")));
    }

    #[test]
    fn a_missing_or_unreadable_file_is_not_explicit() {
        // Mirrors `test_a_missing_or_unreadable_file_is_not_explicit`.
        assert!(!read_audio_metadata(Path::new("/no/such/file.mp3")).explicit);

        let broken =
            std::env::temp_dir().join(format!("downtify-broken-{}.flac", std::process::id()));
        std::fs::write(&broken, b"not audio").expect("write the broken file");
        let explicit = read_audio_metadata(&broken).explicit;
        let _ = std::fs::remove_file(&broken);
        assert!(!explicit);
    }
}
