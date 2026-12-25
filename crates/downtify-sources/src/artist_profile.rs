//! Artist bio text shaping (`downtify/discovery/artist_profile.py` +
//! `downtify/player/podcasts.py`).
//!
//! The Finder's artist route returns Deezer's bio as HTML; the SPA renders
//! plain text, so the row carries a stripped, paragraph-shaped bio instead.
//! Two functions do it, both ported from Python:
//!
//! * [`strip_html`] — Python's `podcasts.strip_html`: block tags become line
//!   breaks, every other tag is dropped, and character references are decoded.
//!   `html.unescape` and `HTMLParser` are hand-rolled here (no HTML crate is a
//!   dependency), covering the named and numeric references a bio carries.
//! * [`format_bio_text`] — Python's `artist_profile._format_bio_text`:
//!   blank-line-separated paragraphs, each `•` bullet dropped and starting a
//!   paragraph of its own.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

/// Tags that become a line break, Python's `_TextExtractor._BLOCK_TAGS`.
const BLOCK_TAGS: [&str; 11] = [
    "p", "br", "div", "li", "ul", "ol", "h1", "h2", "h3", "h4", "h5",
];

/// A ``•`` bullet that starts a paragraph (Python's `_BULLET_RE`).
static BULLET_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^•\s*").expect("valid bullet regex"));

/// A blank line separating two paragraphs (Python's `re.split(r'\n\s*\n', …)`).
static PARAGRAPH_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n\s*\n").expect("valid paragraph regex"));

/// `html.unescape` for the named references a bio carries plus every numeric
/// one. An unknown reference is left as written.
pub fn html_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        if let Some((end, decoded)) = decode_reference(text, index) {
            out.push_str(&decoded);
            // Skip everything the reference consumed.
            while let Some(&(next, _)) = chars.peek() {
                if next < end {
                    chars.next();
                } else {
                    break;
                }
            }
        } else {
            out.push('&');
        }
    }
    out
}

/// Decode the reference starting at the `&` in `text[amp..]`, returning the
/// byte index just past it and the replacement. `None` when it is not one.
fn decode_reference(text: &str, amp: usize) -> Option<(usize, String)> {
    let rest = &text[amp + 1..];
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if first == '#' {
        let mut hex = false;
        let mut digits = String::new();
        for (offset, ch) in chars {
            if offset == 1 && (ch == 'x' || ch == 'X') {
                hex = true;
                continue;
            }
            if ch.is_ascii_hexdigit() && (hex || ch.is_ascii_digit()) {
                digits.push(ch);
                continue;
            }
            if ch == ';' && !digits.is_empty() {
                return Some((amp + 1 + offset + 1, numeric(&digits, hex)));
            }
            return None;
        }
        if digits.is_empty() {
            return None;
        }
        return Some((text.len(), numeric(&digits, hex)));
    }
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    let mut name = String::new();
    name.push(first);
    for (offset, ch) in chars {
        if ch.is_ascii_alphanumeric() {
            name.push(ch);
            continue;
        }
        if ch == ';' {
            let value = NAMED_ENTITIES.get(name.as_str())?;
            return Some((amp + 1 + offset + 1, (*value).to_string()));
        }
        return None;
    }
    let value = NAMED_ENTITIES.get(name.as_str())?;
    Some((text.len(), (*value).to_string()))
}

/// A numeric character reference as a string; an out-of-range or zero code
/// point becomes U+FFFD like `html.unescape`.
fn numeric(digits: &str, hex: bool) -> String {
    if digits.is_empty() {
        return "&#".to_string();
    }
    let value = u32::from_str_radix(digits, if hex { 16 } else { 10 }).unwrap_or(0xFFFD);
    let valid = value != 0 && value <= 0x10FFFF && !(0xD800..=0xDFFF).contains(&value);
    if !valid {
        return "\u{FFFD}".to_string();
    }
    char::from_u32(value).unwrap_or('\u{FFFD}').to_string()
}

/// Whether `name` (lower-cased) is one of the block tags that break a line.
fn is_block_tag(name: &str) -> bool {
    BLOCK_TAGS.contains(&name)
}

/// The tag name inside `<…>`, and whether it is an end tag. `None` when what
/// follows the `<` is not a tag at all (so the `<` is literal text). Comments,
/// doctypes and processing instructions are recognised and treated as tags
/// with no name (dropped, no line break).
fn tag_name(inner: &str) -> Option<(bool, String)> {
    let trimmed = inner.trim_start();
    if trimmed.starts_with("!--") {
        // Not a tag; the caller skipped the whole comment already.
        return Some((false, String::new()));
    }
    if trimmed.starts_with('!') || trimmed.starts_with('?') {
        return Some((false, String::new()));
    }
    let (is_end, rest) = match trimmed.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    let name = rest
        .split(|ch: char| ch.is_whitespace() || ch == '/' || ch == '>')
        .next()
        .unwrap_or("");
    if name.is_empty() || !name.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
        return None;
    }
    Some((is_end, name.to_ascii_lowercase()))
}

/// The plain text of `input`: block tags become line breaks, other tags are
/// dropped, and the data between them is character-reference decoded
/// (Python's `_TextExtractor.text`).
fn extract_text(input: &str) -> String {
    let mut parts = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'<' {
            let start = index;
            while index < bytes.len() && bytes[index] != b'<' {
                index += 1;
            }
            parts.push_str(&input[start..index]);
            continue;
        }
        // A comment can carry a `>` inside it, so close it on `-->`.
        if input[index..].starts_with("<!--") {
            match input[index..].find("-->") {
                Some(end) => {
                    index += end + 3;
                    continue;
                }
                None => {
                    index = bytes.len();
                    continue;
                }
            }
        }
        if let Some(end) = input[index..].find('>') {
            let inner = &input[index + 1..index + end];
            if let Some((_is_end, name)) = tag_name(inner) {
                if is_block_tag(&name) {
                    parts.push('\n');
                    // A self-closing tag (`<br/>`, `<br />`) is both a start
                    // and an end tag to Python's `HTMLParser`, which routes it
                    // through `handle_startendtag` — so it breaks the line
                    // twice.
                    if inner.trim_end().ends_with('/') {
                        parts.push('\n');
                    }
                }
                index += end + 1;
                continue;
            }
        }
        // A lone `<` is data.
        parts.push('<');
        index += 1;
    }
    let joined = html_unescape(&parts);
    // Collapse the blank-line runs the tag-per-line pass tends to produce, and
    // trim trailing spaces on each line (`text()`).
    let mut out: Vec<&str> = Vec::new();
    for line in split_lines(&joined) {
        let line = line.trim();
        if !line.is_empty() || out.last().is_some_and(|last| !last.is_empty()) {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

/// A `str.splitlines()` equivalent, splitting on the line boundaries a bio's
/// whitespace can carry.
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let len = match byte {
            b'\n' | 0x0b | 0x0c | 0x1c | 0x1d | 0x1e => 1,
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => 2,
            b'\r' => 1,
            _ => {
                let ch = text[index..].chars().next().unwrap_or('\0');
                if matches!(ch, '\u{85}' | '\u{2028}' | '\u{2029}') {
                    ch.len_utf8()
                } else {
                    index += ch.len_utf8();
                    continue;
                }
            }
        };
        lines.push(&text[start..index]);
        index += len;
        start = index;
    }
    lines.push(&text[start..]);
    lines
}

/// Plain-text rendering of a (possibly-HTML) description
/// (`podcasts.strip_html`).
pub fn strip_html(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    if !text.contains('<') {
        return html_unescape(text).trim().to_string();
    }
    extract_text(text)
}

/// *raw* turned into plain text: paragraphs separated by one blank line, and no
/// HTML left (`artist_profile._format_bio_text`). Every `•` bullet is dropped
/// and starts a paragraph of its own; a single line break anywhere else is
/// kept as it is.
pub fn format_bio_text(raw: &str) -> String {
    let text = strip_html(raw);
    if text.is_empty() {
        return String::new();
    }
    let mut paragraphs: Vec<Vec<String>> = Vec::new();
    for block in PARAGRAPH_SPLIT_RE.split(&text) {
        let mut current: Vec<String> = Vec::new();
        for raw_line in block.split('\n') {
            let mut line = raw_line.trim().to_string();
            if line.is_empty() {
                continue;
            }
            if BULLET_RE.is_match(&line) {
                if !current.is_empty() {
                    paragraphs.push(std::mem::take(&mut current));
                }
                line = BULLET_RE.replace(&line, "").to_string();
            }
            if !line.is_empty() {
                current.push(line);
            }
        }
        if !current.is_empty() {
            paragraphs.push(current);
        }
    }
    paragraphs
        .iter()
        .map(|lines| lines.join("\n"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The named character references a bio carries. Sorted for readability, not
/// required to be.
static NAMED_ENTITIES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for (name, value) in [
        ("amp", "&"),
        ("lt", "<"),
        ("gt", ">"),
        ("quot", "\""),
        ("apos", "'"),
        ("nbsp", "\u{a0}"),
        ("copy", "©"),
        ("reg", "®"),
        ("trade", "™"),
        ("hellip", "…"),
        ("mdash", "—"),
        ("ndash", "–"),
        ("lsquo", "‘"),
        ("rsquo", "’"),
        ("ldquo", "“"),
        ("rdquo", "”"),
        ("laquo", "«"),
        ("raquo", "»"),
        ("middot", "·"),
        ("bull", "•"),
        ("deg", "°"),
        ("times", "×"),
        ("divide", "÷"),
        ("minus", "−"),
        ("plusmn", "±"),
        ("frac12", "½"),
        ("frac14", "¼"),
        ("frac34", "¾"),
        ("sup2", "²"),
        ("sup3", "³"),
        ("sect", "§"),
        ("para", "¶"),
        ("dagger", "†"),
        ("Dagger", "‡"),
        ("permil", "‰"),
        ("prime", "′"),
        ("Prime", "″"),
        ("euro", "€"),
        ("pound", "£"),
        ("yen", "¥"),
        ("cent", "¢"),
        ("curren", "¤"),
        ("Agrave", "À"),
        ("Aacute", "Á"),
        ("Acirc", "Â"),
        ("Atilde", "Ã"),
        ("Auml", "Ä"),
        ("Aring", "Å"),
        ("AElig", "Æ"),
        ("Ccedil", "Ç"),
        ("Egrave", "È"),
        ("Eacute", "É"),
        ("Ecirc", "Ê"),
        ("Euml", "Ë"),
        ("Igrave", "Ì"),
        ("Iacute", "Í"),
        ("Icirc", "Î"),
        ("Iuml", "Ï"),
        ("ETH", "Ð"),
        ("Ntilde", "Ñ"),
        ("Ograve", "Ò"),
        ("Oacute", "Ó"),
        ("Ocirc", "Ô"),
        ("Otilde", "Õ"),
        ("Ouml", "Ö"),
        ("Oslash", "Ø"),
        ("Ugrave", "Ù"),
        ("Uacute", "Ú"),
        ("Ucirc", "Û"),
        ("Uuml", "Ü"),
        ("Yacute", "Ý"),
        ("THORN", "Þ"),
        ("szlig", "ß"),
        ("agrave", "à"),
        ("aacute", "á"),
        ("acirc", "â"),
        ("atilde", "ã"),
        ("auml", "ä"),
        ("aring", "å"),
        ("aelig", "æ"),
        ("ccedil", "ç"),
        ("egrave", "è"),
        ("eacute", "é"),
        ("ecirc", "ê"),
        ("euml", "ë"),
        ("igrave", "ì"),
        ("iacute", "í"),
        ("icirc", "î"),
        ("iuml", "ï"),
        ("eth", "ð"),
        ("ntilde", "ñ"),
        ("ograve", "ò"),
        ("oacute", "ó"),
        ("ocirc", "ô"),
        ("otilde", "õ"),
        ("ouml", "ö"),
        ("oslash", "ø"),
        ("ugrave", "ù"),
        ("uacute", "ú"),
        ("ucirc", "û"),
        ("uuml", "ü"),
        ("yacute", "ý"),
        ("thorn", "þ"),
        ("yuml", "ÿ"),
        ("iexcl", "¡"),
        ("iquest", "¿"),
        ("ordf", "ª"),
        ("ordm", "º"),
        ("not", "¬"),
        ("shy", "\u{ad}"),
        ("macr", "¯"),
        ("acute", "´"),
        ("cedil", "¸"),
        ("uml", "¨"),
        ("sup1", "¹"),
        ("frac13", "⅓"),
    ] {
        map.insert(name, value);
    }
    map
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_string_is_only_decoded_and_trimmed() {
        assert_eq!(strip_html("  Tom &amp; Jerry  "), "Tom & Jerry");
        assert_eq!(strip_html("Beyoncé"), "Beyoncé");
        assert_eq!(strip_html(""), "");
    }

    #[test]
    fn block_tags_become_line_breaks_and_other_tags_are_dropped() {
        // Each block tag breaks the line, and adjacent breaks leave one blank
        // line, exactly like Python's `_TextExtractor.text`.
        assert_eq!(strip_html("<p>One</p><p>Two</p>"), "One\n\nTwo");
        assert_eq!(strip_html("A <b>bold</b> word"), "A bold word");
        // A self-closing block tag breaks the line twice (`handle_startendtag`).
        assert_eq!(strip_html("<div>Line<br/>Break</div>"), "Line\n\nBreak");
    }

    #[test]
    fn blank_line_runs_are_collapsed() {
        // Three breaks between the lines collapse to a single blank line.
        assert_eq!(strip_html("<p>One</p><p></p><p>Two</p>"), "One\n\nTwo");
    }

    #[test]
    fn numeric_references_decode() {
        assert_eq!(html_unescape("It&#39;s"), "It's");
        assert_eq!(html_unescape("&#x41;&#66;"), "AB");
        assert_eq!(html_unescape("&unknown;"), "&unknown;");
    }

    #[test]
    fn a_comment_is_dropped_whole() {
        assert_eq!(strip_html("Before<!-- a > b -->After"), "BeforeAfter");
    }

    #[test]
    fn a_lone_less_than_is_text() {
        assert_eq!(strip_html("a < b"), "a < b");
    }

    #[test]
    fn format_bio_splits_paragraphs_and_bullets() {
        let raw = "<p>First para</p><p>Second para</p>";
        assert_eq!(format_bio_text(raw), "First para\n\nSecond para");
    }

    /// Mirrors `test_finder_artist_endpoint_returns_plain_text_bio`: the
    /// Finder's artist bio loses its HTML and character references, one blank
    /// line between paragraphs (the endpoint just swaps `bio_html` for `bio`).
    #[test]
    fn format_bio_decodes_entities() {
        let raw = "<p>First.</p><p>Second &amp; last.</p>";
        assert_eq!(format_bio_text(raw), "First.\n\nSecond & last.");
    }

    #[test]
    fn each_bullet_starts_a_paragraph() {
        let raw = "Intro line\n• One\n• Two";
        assert_eq!(format_bio_text(raw), "Intro line\n\nOne\n\nTwo");
    }

    #[test]
    fn format_bio_is_idempotent() {
        let raw = "<p>One</p><p>• A</p><p>• B</p>";
        let once = format_bio_text(raw);
        assert_eq!(format_bio_text(&once), once);
    }

    #[test]
    fn empty_input_yields_empty() {
        assert_eq!(format_bio_text(""), "");
        assert_eq!(format_bio_text("<p></p>"), "");
    }
}
