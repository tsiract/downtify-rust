//! A listing [`Entry`] as a sync-feed row (`DATA-01-10`).
//!
//! The stateful half of the sync feed — the `sync_tracks` / `sync_meta`
//! tables, the ids and the change cursor — lives in
//! [`downtify_db::LibrarySync`], which is deliberately tag-blind: the caller
//! hands it the fields it reconciles on. This module is that caller's side —
//! the Rust home of `downtify/library/sync.py`'s `public_row`, `grouping_keys`,
//! `row_hash`, `_content_key` and `_tag_key`, which turn a catalogue row into
//! those fields (the grouping rules belong here, next to the catalogue).
//!
//! Two rows are the same track when they share the content key (basename +
//! size: a move) or, failing that, the tag key (title/artist/album/length: a
//! rename). `album_id` / `artist_id` are the keys the web app and the Subsonic
//! bridge group albums and artists by.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use downtify_db::SyncInput;

use crate::cache_keys::file_content_key_from_name_and_size;
use crate::catalog::Entry;
use crate::metadata::split_artists;

/// The fields of a sync row (besides its `id`), the shape a client stores.
pub const ROW_FIELDS: &[&str] = &[
    "file",
    "title",
    "artist",
    "artists",
    "album",
    "album_artist",
    "album_id",
    "artist_id",
    "track_number",
    "year",
    "release_date",
    "genre",
    "compilation",
    "duration",
    "codec",
    "bitrate",
    "sample_rate",
    "channels",
    "size",
    "added",
    "has_cover",
    "playlists",
];

/// `sha256(text)` in lower-case hex, cut to 16 hex characters (`_short_hash`).
pub fn short_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    digest[..16].to_string()
}

/// Every credited artist of a row: its `ARTISTS` tag when it has one, else its
/// `artist` text split by [`split_artists`] (`row_artists`).
pub fn row_artists(artists: &[String], artist: &str, album_artist: &str) -> Vec<String> {
    let names: Vec<String> = artists
        .iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    if !names.is_empty() {
        return names;
    }
    split_artists(artist, album_artist)
}

/// The grouping keys of a row: the `album_artist` the web app shows (the tag,
/// else the first credited artist) and the ids it groups by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupingKeys {
    /// `album_artist` as shown, `""` when there is none.
    pub album_artist: String,
    /// Album artist + album title, case-insensitive; `""` with no album.
    pub album_id: String,
    /// The album artist, case-insensitive; `""` when there is none.
    pub artist_id: String,
}

/// [`GroupingKeys`] of a row (`grouping_keys`).
pub fn grouping_keys(
    artists: &[String],
    artist: &str,
    album_artist: &str,
    album: &str,
) -> GroupingKeys {
    let credited = row_artists(artists, artist, album_artist);
    let tag = album_artist.trim();
    let album_artist = if tag.is_empty() {
        credited.first().cloned().unwrap_or_default()
    } else {
        tag.to_string()
    };
    let album = album.trim();
    let album_id = if album.is_empty() {
        String::new()
    } else {
        // Sorted keys and no spaces: the same JSON `json.dumps([...])` writes.
        let seed = json!([album_artist.to_lowercase(), album.to_lowercase()]).to_string();
        short_hash(&seed)
    };
    let artist_id = if album_artist.is_empty() {
        String::new()
    } else {
        short_hash(&album_artist.to_lowercase())
    };
    GroupingKeys {
        album_artist,
        album_id,
        artist_id,
    }
}

/// A listing [`Entry`] as a sync row (without its id) — the `public_row` shape.
pub fn public_row(entry: &Entry) -> Value {
    let keys = grouping_keys(
        &entry.artists,
        &entry.artist,
        &entry.album_artist,
        &entry.album,
    );
    let mut playlists = entry.playlists.clone();
    playlists.sort();

    let mut row = Map::new();
    row.insert("file".into(), json!(entry.file));
    row.insert("title".into(), json!(entry.title));
    row.insert("artist".into(), json!(entry.artist));
    row.insert(
        "artists".into(),
        json!(row_artists(
            &entry.artists,
            &entry.artist,
            &entry.album_artist
        )),
    );
    row.insert("album".into(), json!(entry.album));
    row.insert("album_artist".into(), json!(keys.album_artist));
    row.insert("album_id".into(), json!(keys.album_id));
    row.insert("artist_id".into(), json!(keys.artist_id));
    row.insert("track_number".into(), json!(entry.track_number));
    row.insert("year".into(), json!(entry.year));
    row.insert("release_date".into(), json!(entry.release_date));
    row.insert("genre".into(), json!(entry.genre));
    row.insert("compilation".into(), json!(entry.compilation));
    row.insert("duration".into(), json!(entry.duration));
    row.insert("codec".into(), json!(entry.codec));
    row.insert("bitrate".into(), json!(entry.bitrate));
    row.insert("sample_rate".into(), json!(entry.sample_rate));
    row.insert("channels".into(), json!(entry.channels));
    row.insert("size".into(), json!(entry.size));
    row.insert("added".into(), json!(entry.added));
    row.insert("has_cover".into(), json!(entry.has_cover));
    row.insert("playlists".into(), json!(playlists));

    // `explicit` is present (and `true`) only on explicit tracks: a row that
    // doesn't say keeps its hash, so it is never re-emitted for that alone.
    if entry.explicit {
        row.insert("explicit".into(), json!(true));
    }

    // The revision hashes the row without itself, so it stays stable.
    let revision = hash_json(&Value::Object(row.clone()));
    row.insert("revision".into(), json!(revision));
    Value::Object(row)
}

/// `sha256` of a value's JSON, keys sorted (`serde_json`'s map is sorted).
pub fn hash_json(value: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.to_string().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// The row digest that tells a change from a no-op (`_row_hash`).
pub fn row_hash(row: &Value) -> String {
    hash_json(row)
}

/// The content key of a row (basename + size), `""` when unknown
/// (`_content_key`).
pub fn content_key(row: &Value) -> String {
    let file = row.get("file").and_then(Value::as_str).unwrap_or("");
    let size = row.get("size").and_then(Value::as_i64).unwrap_or(0);
    file_content_key_from_name_and_size(file, size).unwrap_or_default()
}

/// Title, artist, album and length: what recognises a song whose file was
/// renamed (`_tag_key`). `""` when the row has no title.
pub fn tag_key(row: &Value) -> String {
    let title = row.get("title").and_then(Value::as_str).unwrap_or("");
    if title.is_empty() {
        return String::new();
    }
    let artist = row.get("artist").and_then(Value::as_str).unwrap_or("");
    let album = row.get("album").and_then(Value::as_str).unwrap_or("");
    let duration = row.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    format!(
        "{}\n{}\n{}\n{}",
        title.to_lowercase(),
        artist.to_lowercase(),
        album.to_lowercase(),
        duration.round() as i64,
    )
}

/// A listing [`Entry`] as the store's [`SyncInput`]: the row, its digest and
/// the two keys the store matches on.
pub fn sync_input(entry: &Entry) -> SyncInput {
    if entry.file.is_empty() {
        return SyncInput {
            file: String::new(),
            content_key: String::new(),
            tag_key: String::new(),
            row_hash: String::new(),
            row_json: String::new(),
        };
    }
    let row = public_row(entry);
    SyncInput {
        file: entry.file.clone(),
        content_key: content_key(&row),
        tag_key: tag_key(&row),
        row_hash: row_hash(&row),
        row_json: row.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(file: &str, title: &str, artist: &str, album: &str) -> Entry {
        Entry {
            file: file.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: artist.into(),
            duration: 123.0,
            size: 1000,
            ..Default::default()
        }
    }

    #[test]
    fn a_row_carries_the_row_fields_and_grouping_keys() {
        let row = public_row(&entry("a.mp3", "Song", "Artist", "Album"));
        assert_eq!(row["file"], "a.mp3");
        assert_eq!(row["title"], "Song");
        assert_eq!(row["album_artist"], "Artist");
        assert_eq!(row["artists"], json!(["Artist"]));
        assert!(!row["album_id"].as_str().unwrap().is_empty());
        assert!(!row["artist_id"].as_str().unwrap().is_empty());
        // The revision is a 64-char hex digest.
        assert_eq!(row["revision"].as_str().unwrap().len(), 64);
        // No `explicit` key when the track is not explicit.
        assert!(row.get("explicit").is_none());
    }

    #[test]
    fn explicit_is_added_only_when_true() {
        let mut track = entry("a.mp3", "Song", "Artist", "Album");
        let plain = public_row(&track);
        track.explicit = true;
        let marked = public_row(&track);
        assert_eq!(marked["explicit"], json!(true));
        assert_ne!(plain["revision"], marked["revision"]);
    }

    #[test]
    fn no_album_means_no_album_id() {
        let keys = grouping_keys(&[], "Artist", "Artist", "");
        assert_eq!(keys.album_id, "");
        assert_eq!(keys.artist_id, short_hash("artist"));
        // No album artist and no credited artists: both ids are empty.
        let keys = grouping_keys(&[], "", "", "");
        assert_eq!(keys.artist_id, "");
        assert_eq!(keys.album_artist, "");
    }

    #[test]
    fn the_album_artist_falls_back_to_the_first_credited_artist() {
        let keys = grouping_keys(&[], "A; B", "", "Album");
        assert_eq!(keys.album_artist, "A");
    }

    #[test]
    fn keys_recognise_a_move_and_a_rename() {
        let a = public_row(&entry("one/a.mp3", "Song", "Artist", "Album"));
        // A folder move keeps the basename and size: same content key.
        let moved = public_row(&entry("two/a.mp3", "Song", "Artist", "Album"));
        assert_eq!(content_key(&a), content_key(&moved));
        // A rename changes the name and the title: the tag key differs.
        let renamed = public_row(&entry("b.mp3", "Other", "Artist", "Album"));
        assert_ne!(content_key(&a), content_key(&renamed));
        assert_ne!(tag_key(&a), tag_key(&renamed));
        assert_eq!(tag_key(&a), tag_key(&moved));
    }

    #[test]
    fn sync_input_has_the_digest_and_keys() {
        let input = sync_input(&entry("a.mp3", "Song", "Artist", "Album"));
        assert_eq!(input.file, "a.mp3");
        assert!(!input.content_key.is_empty());
        assert!(!input.tag_key.is_empty());
        assert_eq!(input.row_hash.len(), 64);
        assert!(input.row_json.contains("\"title\":\"Song\""));
        // A blank file yields an all-empty input (skipped by `refresh`).
        let blank = sync_input(&entry("", "Song", "Artist", "Album"));
        assert!(blank.file.is_empty() && blank.row_hash.is_empty());
    }
}
