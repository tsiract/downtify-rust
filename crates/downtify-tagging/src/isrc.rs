//! ISRC codes: the recording's own ID, written into every download.
//!
//! An ISRC (International Standard Recording Code) is the code a label gives
//! a recording — `USCM51600061` is Drake's *Keep The Family Close* — and every
//! streaming catalogue carries it. Two files with the same ISRC hold the same
//! recording whatever their titles say, so the library matches a song it
//! already has by it first, and its name and length only after.
//!
//! Unlike MusicBrainz IDs, an ISRC is not part of how Navidrome tells songs
//! and albums apart, so writing one into a file it already knows changes
//! nothing there.
//!
//! Tags: `TSRC` in MP3s, `ISRC` in FLAC, Ogg and Opus, and the iTunes `ISRC`
//! atom in M4A — what MusicBrainz Picard and players read.
//!
//! Ports the tag half of `downtify/metadata/isrc.py` (`normalize`/`read`/
//! `write`); the Deezer search that finds a *song's* code lives with the
//! download pipeline.

use std::path::Path;
use std::sync::LazyLock;

use lofty::file::TaggedFileExt;
use lofty::prelude::ItemKey;
use lofty::tag::{ItemValue, TagItem};
use regex::Regex;

use crate::error::Result;
use crate::tags::edit_tags;

/// Two catalogues' lengths of one recording differ by a few seconds; the
/// library's own same-song tolerance.
pub const LENGTH_SECONDS: f64 = 3.0;

/// `CCXXXYYYYYYY`: two letters, three alphanumerics, seven digits.
static ISRC_FORM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z]{2}[A-Z0-9]{3}[0-9]{7}$").expect("valid regex"));

/// The MP4 freeform atom the ISRC is stored under.
fn mp4_key() -> ItemKey {
    ItemKey::Unknown("----:com.apple.iTunes:ISRC".to_string())
}

/// `value` as a 12-character ISRC (`US-CM5-16-00061` and `uscm51600061` both
/// read `USCM51600061`), `""` when it isn't one.
pub fn normalize(value: &str) -> String {
    let code: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_uppercase();
    if ISRC_FORM.is_match(&code) {
        code
    } else {
        String::new()
    }
}

/// The ISRC tag of an audio file, `""` without one.
pub fn read(path: &Path) -> String {
    let Ok(tagged) = lofty::read_from_path(path) else {
        return String::new();
    };
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return String::new();
    };
    for key in [ItemKey::Isrc, mp4_key(), ItemKey::Unknown("ISRC".into())] {
        if let Some(value) = tag.get_string(&key) {
            let code = normalize(value);
            if !code.is_empty() {
                return code;
            }
        }
    }
    String::new()
}

/// Write `code` as `path`'s ISRC tag (replacing one there). Whether it was
/// written.
pub fn write(path: &Path, code: &str) -> Result<bool> {
    let code = normalize(code);
    if code.is_empty() || !path.is_file() {
        return Ok(false);
    }
    edit_tags(path, |tag, _container| {
        tag.remove_key(&ItemKey::Isrc);
        tag.remove_key(&mp4_key());
        tag.insert_unchecked(TagItem::new(ItemKey::Isrc, ItemValue::Text(code.clone())));
        Ok(())
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_isrc_is_folded_to_twelve_clean_characters() {
        assert_eq!(normalize("US-CM5-16-00061"), "USCM51600061");
        assert_eq!(normalize("uscm51600061"), "USCM51600061");
        // Wrong shape, wrong length: nothing.
        assert_eq!(normalize("USCM5160006"), "");
        assert_eq!(normalize("not an isrc"), "");
        assert_eq!(normalize(""), "");
    }
}
