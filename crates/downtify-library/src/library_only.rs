//! Library-only recommendations: the deterministic half of
//! `downtify/library/library_only.py` that answers from the local listing with
//! no provider call (`API-04`).
//!
//! When library-only mode is on, the search page, the Albums shelf and the
//! Finder answer from what is already downloaded ([`search`], [`catalog`],
//! [`similar`]). Every row carries a `library:` identity and a `/cover` URL, so
//! the client renders them exactly like a provider row.
//!
//! The policy half of the Python module — `DETAIL`, `enabled`, `remote_route`,
//! `LOCAL_ROUTES`, the [`crate`]-external `Policy` — lives in the server
//! (`crate::routes::search` and `crate::library_only`); only the pure ranking
//! belongs here, next to the catalogue.

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::catalog::{Entry, fold_text};
use crate::metadata::split_artists;
use crate::sync::grouping_keys;

/// Accent- and case-insensitive text shared by local search and similarity
/// (`library_only.text`). Tritted of surrounding whitespace.
pub fn text(value: &str) -> String {
    fold_text(value).trim().to_string()
}

/// `urllib.parse.quote(text, safe='')` — every byte but the unreserved set
/// percent-encoded, `/` included.
fn quote_safe_empty(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A search row with a local identity; no provider URL or preview
/// (`library_only.song`).
pub fn song(entry: &Entry) -> Value {
    let file = entry.file.clone();
    let artists: Vec<String> = entry
        .artist
        .split(';')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    json!({
        "song_id": format!("library:{file}"),
        "name": entry.title,
        "artists": artists,
        "artist": entry.artist,
        "album_name": entry.album,
        "duration": entry.duration,
        "explicit": entry.explicit,
        "has_cover": entry.has_cover,
        "file": file,
        "url": "",
        "cover_url": format!("/cover?file={}", quote_safe_empty(&file)),
        "source": "library",
    })
}

/// The folded `"title artist album"` haystack of a row.
fn search_haystack(entry: &Entry) -> String {
    text(&format!("{} {} {}", entry.title, entry.artist, entry.album))
}

/// All query words must occur in the local tags; stable ordering
/// (`library_only.search`).
pub fn search(entries: &[Entry], query: &str, limit: usize) -> Vec<Value> {
    let words: Vec<String> = text(query).split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut matches: Vec<&Entry> = entries
        .iter()
        .filter(|entry| {
            let haystack = search_haystack(entry);
            words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .collect();
    matches.sort_by(|a, b| {
        text(&a.title)
            .cmp(&text(&b.title))
            .then_with(|| a.file.cmp(&b.file))
    });
    matches.into_iter().take(limit).map(song).collect()
}

/// The folded credited names of a row (`library_only.artist_keys`).
pub fn artist_keys(entry: &Entry) -> HashSet<String> {
    split_artists(&entry.artist, &entry.album_artist)
        .iter()
        .map(|name| text(name))
        .filter(|name| !name.is_empty())
        .collect()
}

/// How alike a row and a seed are: shared artist 4, same album 2, same genre 1
/// (`library_only.similarity_score`).
pub fn similarity_score(entry: &Entry, seed: &Entry) -> i64 {
    let shared_artist = !artist_keys(entry).is_disjoint(&artist_keys(seed));
    let album_artist = text(&entry.album_artist);
    let seed_album_artist = text(&seed.album_artist);
    let same_album_artist = !album_artist.is_empty() && album_artist == seed_album_artist;
    let album = text(&entry.album);
    let same_album =
        !album.is_empty() && album == text(&seed.album) && (shared_artist || same_album_artist);
    let genre = text(&entry.genre);
    let shared_genre = !genre.is_empty() && genre == text(&seed.genre);
    4 * i64::from(shared_artist) + 2 * i64::from(same_album) + i64::from(shared_genre)
}

/// Rank saved tags, never fetch radio; unknown seeds have no suggestions
/// (`library_only.similar`).
pub fn similar(entries: &[Entry], artist: &str, track: &str, limit: usize) -> Value {
    let a = text(artist);
    let t = text(track);
    let seeds: Vec<&Entry> = if a.is_empty() && t.is_empty() {
        Vec::new()
    } else {
        entries
            .iter()
            .filter(|entry| {
                let artist_ok =
                    a.is_empty() || a == text(&entry.artist) || artist_keys(entry).contains(&a);
                let track_ok = t.is_empty() || t == text(&entry.title);
                artist_ok && track_ok
            })
            .collect()
    };
    let seed_files: HashSet<&str> = seeds.iter().map(|entry| entry.file.as_str()).collect();

    let mut ranked: Vec<(i64, &Entry)> = Vec::new();
    for entry in entries {
        if seed_files.contains(entry.file.as_str()) {
            continue;
        }
        let score = seeds
            .iter()
            .map(|seed| similarity_score(entry, seed))
            .max()
            .unwrap_or(0);
        if score != 0 {
            ranked.push((score, entry));
        }
    }
    ranked.sort_by(|(score_a, entry_a), (score_b, entry_b)| {
        score_b
            .cmp(score_a)
            .then_with(|| text(&entry_a.title).cmp(&text(&entry_b.title)))
            .then_with(|| entry_a.file.cmp(&entry_b.file))
    });

    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut tracks: Vec<Value> = Vec::new();
    for (score, entry) in ranked {
        let identity = (text(&entry.artist), text(&entry.title));
        if seen.insert(identity) {
            let mut row = song(entry);
            row["match"] = json!(score);
            tracks.push(row);
        }
        if tracks.len() >= limit {
            break;
        }
    }
    json!({
        "artist": artist,
        "track": track,
        "source": "library",
        "tracks": tracks,
    })
}

/// The existing search/card shapes, populated only from visible files
/// (`library_only.catalog`).
pub fn catalog(entries: &[Entry], query: &str, limit: usize) -> Value {
    // Group by the same keys the sync feed and the Library grid use.
    let mut artist_groups: Vec<(String, Vec<&Entry>)> = Vec::new();
    let mut album_groups: Vec<(String, Vec<&Entry>)> = Vec::new();
    for entry in entries {
        let keys = grouping_keys(
            &entry.artists,
            &entry.artist,
            &entry.album_artist,
            &entry.album,
        );
        if !keys.album_artist.is_empty() {
            push_group(&mut artist_groups, keys.artist_id, entry);
        }
        if !entry.album.trim().is_empty() {
            push_group(&mut album_groups, keys.album_id, entry);
        }
    }

    let words: Vec<String> = text(query).split_whitespace().map(str::to_string).collect();
    let matches = |label: &str| -> bool {
        let haystack = text(label);
        words.iter().all(|word| haystack.contains(word.as_str()))
    };

    let mut artists: Vec<Value> = Vec::new();
    for (identity, group) in &artist_groups {
        let first = group[0];
        let keys = grouping_keys(
            &first.artists,
            &first.artist,
            &first.album_artist,
            &first.album,
        );
        let name = keys.album_artist;
        if matches(&name) {
            let cover = song(first)["cover_url"].clone();
            artists.push(json!({
                "artist_id": format!("library:{identity}"),
                "name": name,
                "artist": name,
                "cover_url": cover,
                "picture_url": cover,
                "source": "library",
                "kind": "artist",
                "url": name,
                "track_count": group.len(),
                "because": [],
            }));
        }
    }

    let mut albums: Vec<Value> = Vec::new();
    for (identity, group) in &album_groups {
        let first = group[0];
        let keys = grouping_keys(
            &first.artists,
            &first.artist,
            &first.album_artist,
            &first.album,
        );
        let artist = keys.album_artist;
        let name = first.album.trim().to_string();
        if matches(&format!("{artist} {name}")) {
            albums.push(json!({
                "album_id": format!("library:{identity}"),
                "name": name,
                "artist": artist,
                "cover_url": song(first)["cover_url"].clone(),
                "year": first.year,
                "source": "library",
                "kind": "album",
                "url": format!("{artist} {name}"),
                "track_count": group.len(),
                "release_type": "Album",
                "reason": "more_from",
                "because": [],
            }));
        }
    }
    artists.sort_by_key(|row| text(row["name"].as_str().unwrap_or("")));
    albums.sort_by(|a, b| {
        let left = (
            text(a["artist"].as_str().unwrap_or("")),
            text(a["name"].as_str().unwrap_or("")),
        );
        let right = (
            text(b["artist"].as_str().unwrap_or("")),
            text(b["name"].as_str().unwrap_or("")),
        );
        left.cmp(&right)
    });
    artists.truncate(limit);
    albums.truncate(limit);

    let tracks: Vec<Value> = if query.trim().is_empty() {
        entries.iter().take(limit).map(song).collect()
    } else {
        search(entries, query, limit)
    };

    json!({
        "source": "library",
        "tracks": tracks,
        "artists": artists,
        "albums": albums,
        "playlists": [],
    })
}

/// Add `entry` to the group keyed by `identity`, creating it when new.
fn push_group<'a>(groups: &mut Vec<(String, Vec<&'a Entry>)>, identity: String, entry: &'a Entry) {
    if let Some(group) = groups.iter_mut().find(|(key, _)| *key == identity) {
        group.1.push(entry);
    } else {
        groups.push((identity, vec![entry]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, artist: &str, album: &str, album_artist: &str) -> Entry {
        Entry {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: album_artist.into(),
            artists: vec![artist.into()],
            file: format!("{album}/{title}.mp3"),
            ..Default::default()
        }
    }

    #[test]
    fn a_song_row_carries_a_local_identity_and_cover() {
        let row = song(&entry("Yellow", "Coldplay", "Parachutes", "Coldplay"));
        assert_eq!(row["song_id"], json!("library:Parachutes/Yellow.mp3"));
        assert_eq!(row["artists"], json!(["Coldplay"]));
        assert_eq!(row["source"], json!("library"));
        assert_eq!(
            row["cover_url"],
            json!("/cover?file=Parachutes%2FYellow.mp3")
        );
    }

    #[test]
    fn search_needs_every_word_and_is_stable() {
        let rows = vec![
            entry("Yellow", "Coldplay", "Parachutes", "Coldplay"),
            entry("Clocks", "Coldplay", "A Rush", "Coldplay"),
        ];
        assert_eq!(search(&rows, "yellow", 20).len(), 1);
        // Every word must occur.
        assert!(search(&rows, "coldplay parachutes", 20).len() == 1);
        assert!(search(&rows, "coldplay nope", 20).is_empty());
        // A blank query matches nothing.
        assert!(search(&rows, "   ", 20).is_empty());
    }

    #[test]
    fn similarity_scores_shared_artist_over_album_and_genre() {
        let mut seed = entry("Yellow", "Coldplay", "Parachutes", "Coldplay");
        seed.genre = "Rock".into();
        let mut same_artist = entry("Clocks", "Coldplay", "A Rush", "Coldplay");
        same_artist.genre = "Rock".into();
        // Shared artist (4) + shared genre (1).
        assert_eq!(similarity_score(&same_artist, &seed), 5);
        let other = entry("Sunburn", "Muse", "Showbiz", "Muse");
        assert_eq!(similarity_score(&other, &seed), 0);
    }

    #[test]
    fn similar_ranks_and_dedupes_non_seed_rows() {
        let rows = vec![
            entry("Yellow", "Coldplay", "Parachutes", "Coldplay"),
            entry("Clocks", "Coldplay", "A Rush", "Coldplay"),
            entry("Sunburn", "Muse", "Showbiz", "Muse"),
        ];
        let out = similar(&rows, "Coldplay", "Yellow", 20);
        assert_eq!(out["source"], json!("library"));
        let tracks = out["tracks"].as_array().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0]["name"], json!("Clocks"));
        assert_eq!(tracks[0]["match"], json!(4));
    }

    #[test]
    fn an_unknown_seed_has_no_suggestions() {
        let rows = vec![entry("Yellow", "Coldplay", "Parachutes", "Coldplay")];
        assert!(
            similar(&rows, "Nobody", "Nothing", 20)["tracks"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn catalog_groups_albums_and_artists_from_the_listing() {
        let rows = vec![
            entry("Yellow", "Coldplay", "Parachutes", "Coldplay"),
            entry("Clocks", "Coldplay", "A Rush", "Coldplay"),
        ];
        let out = catalog(&rows, "", 25);
        assert_eq!(out["source"], json!("library"));
        assert_eq!(out["tracks"].as_array().unwrap().len(), 2);
        let artists = out["artists"].as_array().unwrap();
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0]["name"], json!("Coldplay"));
        assert_eq!(artists[0]["track_count"], json!(2));
        assert_eq!(out["albums"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn catalog_narrows_by_query() {
        let rows = vec![
            entry("Yellow", "Coldplay", "Parachutes", "Coldplay"),
            entry("Sunburn", "Muse", "Showbiz", "Muse"),
        ];
        let out = catalog(&rows, "muse", 25);
        assert_eq!(out["tracks"].as_array().unwrap().len(), 1);
        assert_eq!(out["artists"].as_array().unwrap().len(), 1);
        assert_eq!(out["albums"].as_array().unwrap().len(), 1);
    }
}
