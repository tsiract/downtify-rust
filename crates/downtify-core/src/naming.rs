//! How a name becomes a file or folder name, and which artist an album is
//! filed and tagged under (`CAP-05`).
//!
//! A leaf module with no internal dependencies, so both the source providers
//! (matching an artist against a service's search results) and the tagging /
//! download layers share one rule. Ports `downtify/downloads/naming.py` and
//! `downtify/tagging/album_artist.py`.

use std::sync::LazyLock;

use regex::Regex;
use tracing::info;

static INVALID_FS_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[\\/:*?"<>|\x00-\x1f]"#).expect("valid regex"));
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));
// "Song (Remastered 2011)", "Song [Live]", "Song - Radio Edit": the part a
// title match ignores.
static TITLE_EXTRAS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*(?:[(\[].*?[)\]]|\s-\s.*)$").expect("valid regex"));
// What sits between the members' names in an act's own name: "Henrique &
// Juliano", "Simon + Garfunkel", "Sandy e Junior", "Zé Neto, Cristiano". Not
// "x": "Anitta x Pedro Sampaio" names a collaboration, not an act.
static ACT_NAME_JOINER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*(?:&|\+|,|/|\b(?:e|and|y)\b)\s*").expect("valid regex"));

/// Filler `'unknown'` a file or folder name falls back to.
pub const UNKNOWN_NAME: &str = "unknown";

/// The canonical "Various Artists" album artist.
pub const VARIOUS_ARTISTS: &str = "Various Artists";

/// Song field marking a playlist downloaded as one album (`issue #531`).
pub const PLAYLIST_ALBUM: &str = "playlist_album";

/// The "Various Artists" entity on each service. Deezer localizes its name, so
/// its ids are what count there; the two id spaces can't collide.
const VARIOUS_ARTISTS_IDS: [&str; 3] = [
    "0LyfQWJT6nXafLPZqxe9Of", // Spotify
    "5080",                   // Deezer
    "108420982",              // Deezer, a second "Various Artists" entity
];

/// Names a source may use for "Various Artists", case-insensitive.
const VARIOUS_ARTISTS_NAMES: [&str; 12] = [
    "various artists",
    "various",
    "vários artistas",
    "varios artistas",
    "vários intérpretes",
    "varios intérpretes",
    "varios interpretes",
    "artistes divers",
    "artistes variés",
    "verschiedene interpreten",
    "artisti vari",
    "artisti varie",
];

/// `text` with the characters a file name can't hold dropped and surrounding
/// whitespace and dots trimmed.
fn without_invalid_chars(text: &str) -> String {
    INVALID_FS_CHARS
        .replace_all(text, "")
        .trim()
        .trim_matches('.')
        .to_string()
}

/// `text` as a single file or folder name; [`UNKNOWN_NAME`] when nothing is
/// left.
pub fn sanitize_file_name(text: &str) -> String {
    let cleaned = without_invalid_chars(text);
    if cleaned.is_empty() {
        UNKNOWN_NAME.to_string()
    } else {
        cleaned
    }
}

/// `name` reduced to what the disk keeps of it, for comparing names: `'AC/DC'`
/// and `'ACDC'` give the same key, as do `'*NSYNC'`/`'NSYNC'`. Case and runs of
/// whitespace are ignored too. Empty when nothing is left.
pub fn file_name_key(name: &str) -> String {
    WHITESPACE
        .replace_all(&without_invalid_chars(name), " ")
        .to_lowercase()
}

/// A song or album title as a title match compares it: its [`file_name_key`],
/// without trailing `(…)`/`[…]` parts or a ` - …` suffix.
pub fn title_key(title: &str) -> String {
    let mut text = title.trim().to_string();
    loop {
        let trimmed = TITLE_EXTRAS.replace(&text, "").trim().to_string();
        if trimmed == text || trimmed.is_empty() {
            break;
        }
        text = trimmed;
    }
    file_name_key(&text)
}

/// Whether `name` (or `artist_id`) is the "Various Artists" placeholder rather
/// than a real artist.
pub fn is_various_artists(name: &str, artist_id: &str) -> bool {
    if VARIOUS_ARTISTS_IDS.contains(&artist_id.trim()) {
        return true;
    }
    let text = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if !VARIOUS_ARTISTS_NAMES.contains(&text.as_str()) {
        return false;
    }
    if text != VARIOUS_ARTISTS.to_lowercase() {
        info!(name, "Treating album artist as Various Artists");
    }
    true
}

/// Whether `act` is the name of an act made of exactly `names` (two or more),
/// joined the way an act's name joins its members, in any order:
/// `(["Mateus", "Jorge"], "Jorge & Mateus")` -> true.
pub fn is_act_of(names: &[String], act: &str) -> bool {
    if names.len() < 2 {
        return false;
    }
    let mut members: Vec<String> = ACT_NAME_JOINER
        .split(&act.to_lowercase())
        .filter(|part| !part.trim().is_empty())
        .map(|part| part.trim().to_string())
        .collect();
    let mut wanted: Vec<String> = names
        .iter()
        .map(|name| name.trim().to_lowercase())
        .collect();
    members.sort();
    wanted.sort();
    members == wanted
}

/// The song fields for an album credited to `name`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumArtistFields {
    /// The album artist, already canonicalised; empty when `name` was blank.
    pub album_artist: String,
    /// Set when the album is a various-artists compilation.
    pub compilation: bool,
}

impl AlbumArtistFields {
    /// Whether any field was produced (`{}` in the Python original).
    pub fn is_empty(&self) -> bool {
        self.album_artist.is_empty()
    }
}

/// The song fields for an album credited to `name`: `album_artist`, plus
/// `compilation: true` (and the canonical "Various Artists") when it is a
/// various-artists compilation. Empty when `name` is blank.
pub fn album_artist_fields(name: &str, artist_id: &str) -> AlbumArtistFields {
    if is_various_artists(name, artist_id) {
        return AlbumArtistFields {
            album_artist: VARIOUS_ARTISTS.to_string(),
            compilation: true,
        };
    }
    let text = name.trim();
    AlbumArtistFields {
        album_artist: text.to_string(),
        compilation: false,
    }
}

/// The artist a downloaded song is filed under ("Organize by artist") and
/// whose profile it seeds: its album artist, so every track of an album lands
/// together - except for a various-artists compilation, whose tracks go to
/// their own first artist instead of a "Various Artists" folder (the tags
/// still say "Various Artists", which is what keeps the album whole in a media
/// server). Empty when there is no artist.
pub fn filing_artist(
    album_artist: &str,
    playlist_album: bool,
    compilation: bool,
    artists: &[String],
) -> String {
    let album_artist = album_artist.trim();
    if !album_artist.is_empty() && playlist_album {
        // A playlist downloaded as one album stays in one folder.
        return album_artist.to_string();
    }
    if !album_artist.is_empty() && !compilation && !is_various_artists(album_artist, "") {
        return album_artist.to_string();
    }
    artists
        .first()
        .map(|name| name.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_key_drops_invalid_chars_and_case() {
        assert_eq!(file_name_key("AC/DC"), "acdc");
        assert_eq!(file_name_key("*NSYNC"), "nsync");
        assert_eq!(file_name_key("M.I.A."), "m.i.a");
        assert_eq!(file_name_key("  The   Beatles  "), "the beatles");
        assert_eq!(file_name_key("???"), "");
    }

    #[test]
    fn sanitize_falls_back_to_unknown() {
        assert_eq!(sanitize_file_name("AC/DC"), "ACDC");
        assert_eq!(sanitize_file_name("???"), "unknown");
    }

    #[test]
    fn title_key_strips_edition_tags() {
        assert_eq!(title_key("Dummy (Deluxe Edition)"), "dummy");
        assert_eq!(title_key("Roads - Live"), "roads");
        assert_eq!(title_key("Glory Box [Remastered]"), "glory box");
        assert_eq!(title_key("Yellow"), "yellow");
    }

    #[test]
    fn various_artists_matches_ids_and_names() {
        assert!(is_various_artists("Various Artists", ""));
        assert!(is_various_artists("vários intérpretes", ""));
        assert!(is_various_artists("", "5080"));
        assert!(!is_various_artists("Coldplay", ""));
    }

    #[test]
    fn album_artist_fields_canonicalises_compilations() {
        assert_eq!(
            album_artist_fields("Coldplay", ""),
            AlbumArtistFields {
                album_artist: "Coldplay".to_string(),
                compilation: false,
            }
        );
        assert_eq!(
            album_artist_fields("Various Artists", ""),
            AlbumArtistFields {
                album_artist: "Various Artists".to_string(),
                compilation: true,
            }
        );
        assert!(album_artist_fields("", "").is_empty());
    }

    #[test]
    fn is_act_of_matches_member_sets() {
        assert!(is_act_of(
            &["Mateus".to_string(), "Jorge".to_string()],
            "Jorge & Mateus"
        ));
        assert!(is_act_of(
            &["Simon".to_string(), "Garfunkel".to_string()],
            "Simon + Garfunkel"
        ));
        assert!(!is_act_of(&["Mateus".to_string()], "Jorge & Mateus"));
        assert!(!is_act_of(
            &["Anitta".to_string(), "Pedro Sampaio".to_string()],
            "Anitta x Pedro Sampaio"
        ));
    }

    #[test]
    fn filing_artist_prefers_the_album_artist() {
        let artists = vec!["Alice".to_string(), "Bob".to_string()];
        // A single-artist album with a guest still files under the album artist.
        assert_eq!(filing_artist("Alice", false, false, &artists), "Alice");
        // A playlist downloaded as one album stays together.
        assert_eq!(filing_artist("Alice", true, false, &artists), "Alice");
        // A various-artists compilation files each track under its first artist.
        assert_eq!(
            filing_artist("Various Artists", false, true, &artists),
            "Alice"
        );
        // No album artist: the first credited artist.
        assert_eq!(filing_artist("", false, false, &artists), "Alice");
        assert_eq!(filing_artist("", false, false, &[]), "");
    }
}
