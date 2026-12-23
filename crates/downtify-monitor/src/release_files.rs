//! Validate an on-disk track against a monitored release, not only its ID.
//!
//! Ports `downtify/monitor/release_files.py`.

use std::collections::HashSet;
use std::path::Path;

use downtify_core::naming::file_name_key;
use downtify_library::metadata::{AudioMetadata, read_audio_metadata};
use downtify_sources::slskd::{duration_tolerances_from_settings, media_duration_matches_song};
use serde_json::Value;

/// Compare *song* against the tags *path* actually carries, without modifying
/// the file.
///
/// The title, album, first artist and track number must agree. The length is
/// held to the same allowance the download itself was (`slskd_settings`'
/// duration tolerance — 10 s / 15 % by default): a catalogue's length is often
/// a few seconds off the audio it lists, and a stricter check here would refuse
/// the very file just downloaded. A file that is missing, is a symlink or has
/// no readable length never matches.
pub fn matches_release(path: &Path, song: &Value, slskd_settings: Option<&Value>) -> bool {
    if !path.is_file() || path.is_symlink() {
        return false;
    }
    release_matches_metadata(&read_audio_metadata(path), song, slskd_settings)
}

/// The tag/length comparison behind [`matches_release`], split out so it can be
/// tested against hand-built metadata.
fn release_matches_metadata(
    actual: &AudioMetadata,
    song: &Value,
    slskd_settings: Option<&Value>,
) -> bool {
    let length = actual.duration;
    if length <= 0.0 {
        return false;
    }
    for (wanted, found) in [
        (song.get("name"), actual.title.as_str()),
        (song.get("album_name"), actual.album.as_str()),
    ] {
        let wanted = text(wanted);
        if wanted.is_empty() || file_name_key(&wanted) != file_name_key(found) {
            return false;
        }
    }
    if let Some(first) = song
        .get("artists")
        .and_then(Value::as_array)
        .and_then(|artists| artists.first())
        .and_then(Value::as_str)
    {
        let found: HashSet<String> = actual.artists.iter().map(|a| file_name_key(a)).collect();
        if !found.contains(&file_name_key(first)) {
            return false;
        }
    }
    let number = as_int(song.get("track_number"));
    if number != 0 && actual.track_number != number {
        return false;
    }
    if !truthy(song.get("duration")) {
        return true;
    }
    let tolerance = duration_tolerances_from_settings(slskd_settings);
    media_duration_matches_song(
        song,
        (length.round() as i64).max(1),
        tolerance.seconds,
        tolerance.percent,
    )
}

/// A scalar JSON value as text (`""` when absent or non-scalar).
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

/// `int(value or 0)`.
fn as_int(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|n| n as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Python truthiness (`None`, `0`, `""`, `[]`, `{}` are falsy).
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn coldplay() -> AudioMetadata {
        AudioMetadata {
            title: "Yellow".into(),
            album: "Parachutes".into(),
            artists: vec!["Coldplay".into()],
            track_number: 5,
            duration: 266.0,
            ..AudioMetadata::default()
        }
    }

    #[test]
    fn agreeing_tags_match() {
        let song = json!({
            "name": "Yellow",
            "album_name": "Parachutes",
            "artists": ["Coldplay"],
            "track_number": 5,
            "duration": 266,
        });
        assert!(release_matches_metadata(&coldplay(), &song, None));
    }

    #[test]
    fn a_different_title_album_artist_or_number_is_refused() {
        let base = json!({
            "name": "Yellow",
            "album_name": "Parachutes",
            "artists": ["Coldplay"],
            "track_number": 5,
            "duration": 266,
        });
        for (key, wrong) in [
            ("name", json!("Trouble")),
            ("album_name", json!("A Rush of Blood to the Head")),
            ("artists", json!(["Radiohead"])),
            ("track_number", json!(9)),
        ] {
            let mut song = base.clone();
            song[key] = wrong;
            assert!(!release_matches_metadata(&coldplay(), &song, None), "{key}");
        }
    }

    #[test]
    fn the_first_artist_is_the_one_that_must_appear() {
        let song = json!({
            "name": "Yellow",
            "album_name": "Parachutes",
            "artists": ["Coldplay", "Someone Else"],
            "duration": 266,
        });
        assert!(release_matches_metadata(&coldplay(), &song, None));

        // The file may credit the act later in its list.
        let mut metadata = coldplay();
        metadata.artists = vec!["Someone Else".into(), "Coldplay".into()];
        assert!(release_matches_metadata(&metadata, &song, None));

        let mut metadata = coldplay();
        metadata.artists = vec!["Radiohead".into()];
        assert!(!release_matches_metadata(&metadata, &song, None));
    }

    #[test]
    fn a_missing_length_or_a_wildly_wrong_one_is_refused() {
        let song = json!({
            "name": "Yellow",
            "album_name": "Parachutes",
            "artists": ["Coldplay"],
            "duration": 266,
        });
        let mut silent = coldplay();
        silent.duration = 0.0;
        assert!(!release_matches_metadata(&silent, &song, None));

        // A catalogue row with no length trusts the tags alone.
        let untimed = json!({
            "name": "Yellow",
            "album_name": "Parachutes",
            "artists": ["Coldplay"],
        });
        assert!(release_matches_metadata(&coldplay(), &untimed, None));

        // A one-minute catalogue entry is not a four-minute file.
        let brief = json!({
            "name": "Yellow",
            "album_name": "Parachutes",
            "artists": ["Coldplay"],
            "duration": 60,
        });
        assert!(!release_matches_metadata(&coldplay(), &brief, None));
    }

    #[test]
    fn a_missing_file_never_matches() {
        let song = json!({ "name": "Yellow", "album_name": "Parachutes" });
        assert!(!matches_release(
            Path::new("/no/such/file.mp3"),
            &song,
            None
        ));
    }
}
