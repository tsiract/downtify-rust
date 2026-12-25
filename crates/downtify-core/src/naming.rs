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

/// The most bytes one file or folder name may hold on the common file systems
/// (`NAME_MAX`). A longer component makes the create fail (`Errno 36 Filename
/// too long`), so every component is cut to this many bytes (`UP-01`).
pub const MAX_COMPONENT_BYTES: usize = 255;

/// Whether `ch` is a Unicode combining mark - a mark that attaches to the
/// preceding base character, so a cut must not leave it dangling. Covers the
/// mark blocks a song or folder name realistically carries.
fn is_combining_mark(ch: char) -> bool {
    matches!(ch as u32,
        0x0300..=0x036F   // Combining Diacritical Marks (the "Zalgo" marks)
        | 0x1AB0..=0x1AFF // Combining Diacritical Marks Extended
        | 0x1DC0..=0x1DFF // Combining Diacritical Marks Supplement
        | 0x20D0..=0x20F0 // Combining Diacritical Marks for Symbols
        | 0xFE20..=0xFE2F // Combining Half Marks
    )
}

/// `name` cut to at most [`MAX_COMPONENT_BYTES`] bytes at a `char` boundary,
/// with any combining mark left without its base character dropped, and any
/// trailing space or dot trimmed (a name may not end in either). Shorter names
/// pass through unchanged.
fn truncate_component(name: &str) -> String {
    if name.len() <= MAX_COMPONENT_BYTES {
        return name.to_string();
    }
    let mut end = MAX_COMPONENT_BYTES;
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = &name[..end];
    while let Some(ch) = cut.chars().last() {
        if is_combining_mark(ch) {
            cut = &cut[..cut.len() - ch.len_utf8()];
        } else {
            break;
        }
    }
    cut.trim().trim_matches('.').to_string()
}

/// `text` as a single file or folder name: the characters a file name can't
/// hold are dropped, the result is cut to [`MAX_COMPONENT_BYTES`] bytes
/// (`UP-01`), and [`UNKNOWN_NAME`] stands in when nothing is left.
pub fn sanitize_file_name(text: &str) -> String {
    let cleaned = truncate_component(&without_invalid_chars(text));
    if cleaned.is_empty() {
        UNKNOWN_NAME.to_string()
    } else {
        cleaned
    }
}

/// `text` case-folded the way Python's `str.casefold` folds it: lowercasing,
/// then the full-fold expansions lowercasing alone misses - the sharp s and its
/// capital, the Latin ligatures, `'ŉ'` and the Greek final sigma. Plain
/// `to_lowercase` leaves `'ß'` and `'SS'` unequal, which a file-name key must
/// not (the German `'Straße'`/`'STRASSE'` are the same folder on disk).
pub fn casefold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.to_lowercase().chars() {
        match ch {
            '\u{df}' => out.push_str("ss"),                // ß
            '\u{149}' => out.push_str("\u{2bc}n"),         // ŉ
            '\u{3c2}' => out.push('\u{3c3}'),              // ς -> σ
            '\u{fb00}' => out.push_str("ff"),              // ﬀ
            '\u{fb01}' => out.push_str("fi"),              // ﬁ
            '\u{fb02}' => out.push_str("fl"),              // ﬂ
            '\u{fb03}' => out.push_str("ffi"),             // ﬃ
            '\u{fb04}' => out.push_str("ffl"),             // ﬄ
            '\u{fb05}' | '\u{fb06}' => out.push_str("st"), // ﬅ ﬆ
            other => out.push(other),
        }
    }
    out
}

/// `name` reduced to what the disk keeps of it, for comparing names: `'AC/DC'`
/// and `'ACDC'` give the same key, as do `'*NSYNC'`/`'NSYNC'`. Case and runs of
/// whitespace are ignored too. Empty when nothing is left.
pub fn file_name_key(name: &str) -> String {
    casefold(&WHITESPACE.replace_all(&without_invalid_chars(name), " "))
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
    fn a_short_name_is_untouched() {
        assert_eq!(
            sanitize_file_name("Portishead - Glory Box"),
            "Portishead - Glory Box"
        );
    }

    #[test]
    fn a_long_component_is_cut_to_the_byte_cap() {
        let name = sanitize_file_name(&"a".repeat(300));
        assert_eq!(name.len(), MAX_COMPONENT_BYTES);
        assert_eq!(name, "a".repeat(MAX_COMPONENT_BYTES));
    }

    #[test]
    fn the_cut_lands_on_a_char_boundary() {
        // Two bytes per "é", so byte 255 is mid-character and the cut backs
        // off to 254 (127 characters), never splitting one.
        let name = sanitize_file_name(&"é".repeat(200));
        assert!(name.len() <= MAX_COMPONENT_BYTES);
        assert!(name.is_char_boundary(name.len()));
        assert_eq!(name.chars().count(), 127);
    }

    #[test]
    fn a_dangling_combining_mark_is_dropped() {
        // A base character followed by 300 combining marks ("Zalgo"): the cut
        // must not leave a mark without its base, and must not end in one.
        let text = format!("x{}", "\u{0301}".repeat(300));
        let name = sanitize_file_name(&text);
        assert!(name.len() <= MAX_COMPONENT_BYTES);
        assert!(!name.chars().last().map(is_combining_mark).unwrap_or(false));
        assert_eq!(name, "x");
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

    // ---- `tests/test_sanitize.py` (mirror) ----

    #[test]
    fn sanitize_removes_filesystem_unsafe_chars() {
        for ch in ['\\', '/', ':', '*', '?', '"', '<', '>', '|'] {
            let cleaned = sanitize_file_name(&format!("name{ch}test"));
            assert!(!cleaned.contains(ch), "{cleaned:?} still holds {ch:?}");
        }
    }

    #[test]
    fn sanitize_normal_string_unchanged() {
        assert_eq!(sanitize_file_name("The Night Owls"), "The Night Owls");
    }

    #[test]
    fn sanitize_empty_string_returns_unknown() {
        // Python's `_sanitize(None)` is the same call: `text or ''`.
        assert_eq!(sanitize_file_name(""), "unknown");
    }

    #[test]
    fn sanitize_strips_leading_trailing_whitespace() {
        assert_eq!(sanitize_file_name("  hello  "), "hello");
    }

    #[test]
    fn sanitize_strips_leading_dot() {
        assert_eq!(sanitize_file_name(".hidden"), "hidden");
    }

    #[test]
    fn sanitize_strips_trailing_dot() {
        assert_eq!(sanitize_file_name("file."), "file");
    }

    #[test]
    fn sanitize_control_chars_removed() {
        assert_eq!(sanitize_file_name("title\u{0}\u{1f}"), "title");
    }

    #[test]
    fn sanitize_unicode_letters_kept() {
        assert_eq!(sanitize_file_name("Sólfar"), "Sólfar");
    }

    #[test]
    fn sanitize_numbers_kept() {
        assert_eq!(sanitize_file_name("7Signal"), "7Signal");
    }

    #[test]
    fn sanitize_hyphen_kept() {
        assert_eq!(sanitize_file_name("Echo-Static"), "Echo-Static");
    }

    // ---- `tests/test_file_naming.py` (mirror) ----

    #[test]
    fn sanitize_file_name_drops_what_a_file_name_cant_hold() {
        for (name, expected) in [
            ("AC/DC", "ACDC"),
            ("*NSYNC", "NSYNC"),
            ("M.I.A.", "M.I.A"),
            ("T.I.", "T.I"),
            ("?uestlove", "uestlove"),
            ("Guns N' Roses", "Guns N' Roses"),
            ("  padded  ", "padded"),
            (".hidden", "hidden"),
            ("title\u{0}\u{1f}", "title"),
            ("Sólfar", "Sólfar"),
        ] {
            assert_eq!(sanitize_file_name(name), expected, "{name:?}");
        }
    }

    #[test]
    fn sanitize_file_name_falls_back_to_unknown() {
        // The downloader's `_sanitize` is the same rule; `None` has no Rust
        // equivalent, the empty string stands for it.
        for name in ["", "???", "...", "  "] {
            assert_eq!(sanitize_file_name(name), "unknown", "{name:?}");
        }
    }

    #[test]
    fn names_that_are_the_same_on_disk_share_a_key() {
        for (a, b) in [
            ("AC/DC", "ACDC"),
            ("AC/DC", "ac/dc"),
            ("*NSYNC", "NSYNC"),
            ("M.I.A.", "M.I.A"),
            ("Paramore", " paramore "),
            ("Simple   Plan", "simple plan"),
            ("Sunn O)))", "SUNN O)))"),
        ] {
            assert_eq!(file_name_key(a), file_name_key(b), "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn different_names_keep_different_keys() {
        // Only what the disk itself drops is forgiven: a different name - or
        // a dot inside it, which the disk keeps - is still a different name.
        for (a, b) in [
            ("Paramore", "Paramore Tribute"),
            ("AC/DC", "ACD"),
            ("Linkin Park", "Linkin Park Band"),
            ("Blink", "Blink-182"),
            ("MIA", "M.I.A."),
        ] {
            assert_ne!(file_name_key(a), file_name_key(b), "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn the_key_of_an_unusable_name_is_empty_not_unknown() {
        for name in ["", "???", "///", "  ", "..."] {
            assert!(file_name_key(name).is_empty(), "{name:?}");
        }
        assert_eq!(file_name_key("unknown"), "unknown");
        assert_ne!(file_name_key("???"), file_name_key("unknown"));
    }

    #[test]
    fn the_key_ignores_case_with_casefold() {
        assert_eq!(file_name_key("STRASSE"), file_name_key("straße"));
    }
}
