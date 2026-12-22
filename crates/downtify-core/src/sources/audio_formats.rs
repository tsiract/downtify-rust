//! The audio formats a user can keep out of the library.
//!
//! Port of `downtify/upgrade/audio_formats.py`: shared by the "formats to
//! avoid" setting (downloads never bring an avoided format into the library)
//! and the Doctor's "formats to convert". No other module is imported, so the
//! download code can depend on it freely.

use std::collections::HashSet;

use serde_json::Value;

/// Formats a user can avoid or convert, lossless first. MP3 is the format the
/// conversion writes, so it is never one of them.
pub const FORMATS: [&str; 8] = ["flac", "wav", "aiff", "ape", "wv", "m4a", "ogg", "opus"];

/// Extensions that count as each format.
const EXTENSIONS: [(&str, &[&str]); 8] = [
    ("flac", &["flac"]),
    ("wav", &["wav"]),
    ("aiff", &["aiff", "aif"]),
    ("ape", &["ape"]),
    ("wv", &["wv"]),
    ("m4a", &["m4a", "mp4", "aac"]),
    ("ogg", &["ogg", "oga"]),
    ("opus", &["opus"]),
];

/// The format an extension belongs to, or `""` when it is unknown.
///
/// `format_of_extension("FLAC")`, `format_of_extension(".flac")` and
/// `format_of_extension("aac")` all resolve to their format.
pub fn format_of_extension(ext: &str) -> &'static str {
    let ext = ext.to_ascii_lowercase();
    let ext = ext.trim_start_matches('.');
    for (format, extensions) in EXTENSIONS {
        if extensions.contains(&ext) {
            return format;
        }
    }
    ""
}

/// Every file extension that belongs to one of `formats`.
pub fn extensions_of(formats: &[String]) -> HashSet<String> {
    let mut out = HashSet::new();
    for format in formats {
        if let Some((_, extensions)) = EXTENSIONS.iter().find(|(name, _)| name == format) {
            for ext in *extensions {
                out.insert((*ext).to_string());
            }
        }
    }
    out
}

/// `raw` as a list of known formats, in [`FORMATS`] order, with `exclude` (the
/// Downloads format, which can't be avoided) left out.
pub fn normalize_formats(raw: &Value, exclude: &[String]) -> Vec<String> {
    let items: Vec<String> = match raw {
        Value::String(text) => text.split(',').map(str::to_string).collect(),
        Value::Array(values) => values.iter().map(value_text).collect(),
        _ => return Vec::new(),
    };

    let mut wanted: HashSet<String> = HashSet::new();
    for item in items {
        let clean = item.trim().to_ascii_lowercase();
        wanted.insert(resolve(clean.trim_start_matches('.')));
    }

    let mut skip: HashSet<String> = HashSet::new();
    for item in exclude {
        skip.insert(resolve(&item.to_ascii_lowercase()));
    }

    FORMATS
        .iter()
        .filter(|format| wanted.contains(**format) && !skip.contains(**format))
        .map(|format| (*format).to_string())
        .collect()
}

/// `format_of_extension(item) or item`.
fn resolve(item: &str) -> String {
    let format = format_of_extension(item);
    if format.is_empty() {
        item.to_string()
    } else {
        format.to_string()
    }
}

/// `str(value)` for the scalar JSON values a settings list holds.
fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => if *flag { "True" } else { "False" }.to_string(),
        _ => String::new(),
    }
}

/// Whether a file is in one of the avoided `formats` (by extension).
pub fn avoided(path_or_name: &str, formats: &[String]) -> bool {
    let ext = std::path::Path::new(path_or_name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    !ext.is_empty() && extensions_of(formats).contains(&ext)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_resolve_from_extensions() {
        assert_eq!(format_of_extension("FLAC"), "flac");
        assert_eq!(format_of_extension(".flac"), "flac");
        assert_eq!(format_of_extension("aac"), "m4a");
        assert_eq!(format_of_extension("oga"), "ogg");
        assert_eq!(format_of_extension("mp3"), "");
    }

    #[test]
    fn normalize_formats_keeps_known_and_drops_excluded() {
        let raw = json!(["FLAC", ".ogg", "mp3", "flac"]);
        assert_eq!(
            normalize_formats(&raw, &[]),
            vec!["flac".to_string(), "ogg".to_string()]
        );
        assert_eq!(
            normalize_formats(&json!("flac,ogg"), &["ogg".to_string()]),
            vec!["flac".to_string()]
        );
        assert!(normalize_formats(&json!(5), &[]).is_empty());
    }

    #[test]
    fn avoided_matches_by_extension() {
        let formats = vec!["flac".to_string(), "m4a".to_string()];
        assert!(avoided("song.FLAC", &formats));
        assert!(avoided("song.m4a", &formats));
        assert!(!avoided("song.mp3", &formats));
        assert!(!avoided("song", &formats));
    }
}
