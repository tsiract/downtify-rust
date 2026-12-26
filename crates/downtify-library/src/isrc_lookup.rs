//! Finding a song's ISRC (`downtify/metadata/isrc.py`: `for_song`/`lookup`).
//!
//! The tag half of that module is `downtify_tagging::isrc`; the half that goes
//! and finds a code lives here, because it matches a Deezer result against the
//! library's own same-song key ([`song_identity`]) and so needs both the Deezer
//! metadata port and the library.
//!
//! Where a code comes from (see the original's module notes):
//! * the song itself, when its catalogue already gave one;
//! * Deezer's track, for a song from Deezer (its album and playlist rows leave
//!   the code out; the track itself has it);
//! * otherwise a Deezer search: only a result with the same first artist and
//!   title and a length within [`LENGTH_SECONDS`], and only when every such
//!   result agrees on the code. Anything less certain writes nothing.

use serde_json::Value;

use downtify_sources::deezer;
use downtify_sources::http::HttpClient;
use downtify_sources::song::Song;
use downtify_tagging::isrc;

use crate::songs::song_identity;

/// Two catalogues' lengths of one recording differ by a few seconds (the
/// library's own same-song tolerance).
pub const LENGTH_SECONDS: f64 = 3.0;

/// The raw text of a Deezer row's `id` (a number in Deezer's JSON).
fn row_id(row: &Value) -> String {
    match row.get("id") {
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// Whether *row* is *song*: the same first artist and title, and a length
/// within [`LENGTH_SECONDS`] (`_same_song`).
fn same_song(song: &Song, row: &Value) -> bool {
    let artists = if song.artists.is_empty() {
        vec![song.artist.clone()]
    } else {
        song.artists.clone()
    };
    let wanted = song_identity(&artists, &song.name);
    let row_artist = row
        .get("artist")
        .and_then(|artist| artist.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let row_title = row.get("title").and_then(Value::as_str).unwrap_or("");
    let found = song_identity(&[row_artist.to_string()], row_title);
    if wanted.is_empty() || wanted != found {
        return false;
    }
    let length = song.duration as f64;
    let other = row.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    length > 0.0 && other > 0.0 && (length - other).abs() <= LENGTH_SECONDS
}

/// The ISRC of *song* on Deezer, when the search finds it beyond doubt
/// (`find_on_deezer`); `""` otherwise, including when Deezer doesn't answer.
pub async fn find_on_deezer(client: &HttpClient, song: &Song) -> String {
    let first = song
        .artists
        .first()
        .map(String::as_str)
        .unwrap_or(&song.artist)
        .trim();
    let title = song.name.trim();
    if first.is_empty() || title.is_empty() || song.duration <= 0 {
        return String::new();
    }
    let rows = deezer::search_track_rows(client, &format!("{first} {title}"), 10).await;
    let mut codes: Vec<String> = Vec::new();
    let matches = rows.iter().filter(|row| same_song(song, row));
    for row in matches.take(3) {
        let code = isrc::normalize(&deezer::track_isrc(client, &row_id(row)).await);
        if !code.is_empty() && !codes.contains(&code) {
            codes.push(code);
        }
    }
    if codes.len() == 1 {
        codes.pop().unwrap_or_default()
    } else {
        String::new()
    }
}

/// The ISRC to write into *song*'s file (`for_song`), or `""`.
///
/// The original reads `song['isrc']` first — a code its MusicBrainz tagger or
/// a backup import already put on the song. The Rust [`Song`] model carries no
/// `isrc` field, so that source never fires here and the lookup falls through
/// to Deezer, exactly as the original does for a song without a code.
pub async fn for_song(client: &HttpClient, song: &Song) -> String {
    let song_id = song.song_id.trim();
    if let Some(digits) = song_id.strip_prefix("deezer-")
        && !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        let found = isrc::normalize(&deezer::track_isrc(client, digits).await);
        if !found.is_empty() {
            return found;
        }
    }
    find_on_deezer(client, song).await
}

/// `for_song` that never fails (a download's side lookup).
///
/// The original wraps `for_song` in a catch-all and returns `None` on any
/// error; every path here answers with `""` instead of failing, so a missing
/// code and a failed lookup both read as `None`.
pub async fn lookup(client: &HttpClient, song: &Song) -> Option<String> {
    let code = for_song(client, song).await;
    if code.is_empty() { None } else { Some(code) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn song(artists: &[&str], title: &str, duration: i64) -> Song {
        Song {
            name: title.to_string(),
            artists: artists.iter().map(|name| name.to_string()).collect(),
            artist: artists.join(", "),
            duration,
            ..Song::default()
        }
    }

    #[test]
    fn a_deezer_row_matches_on_the_same_key_and_length() {
        // Spotify's re-release spells the title with the film tag; the key
        // folds it away, and the two lengths are within tolerance.
        let s = song(&["A. R. Rahman"], "Tum Hi Ho", 262);
        let row = json!({
            "artist": {"name": "A. R. Rahman"},
            "title": "Tum Hi Ho (From \"Aashiqui 2\")",
            "duration": 263,
        });
        assert!(same_song(&s, &row));
    }

    #[test]
    fn a_different_artist_title_or_length_is_not_the_same_song() {
        let s = song(&["A"], "Song", 200);
        assert!(!same_song(
            &s,
            &json!({"artist": {"name": "B"}, "title": "Song", "duration": 200})
        ));
        // A tag that names another recording is kept by the key.
        assert!(!same_song(
            &s,
            &json!({"artist": {"name": "A"}, "title": "Song (Live)", "duration": 200})
        ));
        // A length far off is another edit.
        assert!(!same_song(
            &s,
            &json!({"artist": {"name": "A"}, "title": "Song", "duration": 230})
        ));
        // A row without a length never matches.
        assert!(!same_song(
            &s,
            &json!({"artist": {"name": "A"}, "title": "Song"})
        ));
    }

    #[test]
    fn a_song_with_no_artist_or_title_finds_nothing() {
        let blank = song(&[], "", 200);
        assert!(!same_song(
            &blank,
            &json!({"artist": {"name": "A"}, "title": "Song", "duration": 200})
        ));
    }
}
