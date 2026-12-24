//! Whether a song a request names is already in the library (`API-05-08`).
//!
//! The music-video search page has to tell, for each YouTube Music video, which
//! library song it belongs to, so the front end can offer to save it there. The
//! match is the same rule the rest of the library uses: the lead artist and the
//! title folded together ([`crate::catalog::song_key`]), so a remaster or
//! another release of an owned song counts while a live or acoustic version
//! stays apart. Ports `downtify/library/match.py: build_matcher`'s song-key
//! half; the catalog-id half (a recorded download source, an ISRC) lands when
//! the download-source index is ported.

use std::collections::HashMap;

use crate::catalog::{Entry, song_key};

/// The library, indexed for a title-and-artist lookup, built once per request.
#[derive(Debug, Default)]
pub struct LibraryMatcher {
    rows: HashMap<String, Entry>,
    by_key: HashMap<String, String>,
}

impl LibraryMatcher {
    /// Index `entries` (the listing the request may see).
    pub fn build(entries: Vec<Entry>) -> Self {
        let mut matcher = LibraryMatcher::default();
        for entry in entries {
            let file = entry.file.replace('\\', "/");
            if file.is_empty() {
                continue;
            }
            let key = song_key(&entry.artist, &entry.title);
            if key != "|" {
                matcher.by_key.entry(key).or_insert_with(|| file.clone());
            }
            matcher.rows.insert(file, entry);
        }
        matcher
    }

    /// The library row for a song with `title` and `artist` (`match`), if any.
    pub fn match_song(&self, title: &str, artist: &str) -> Option<&Entry> {
        let key = song_key(artist.trim(), title.trim());
        if key == "|" {
            return None;
        }
        self.by_key.get(&key).and_then(|file| self.rows.get(file))
    }

    /// The library row for a stored `file`, if the request may see it.
    pub fn row(&self, file: &str) -> Option<&Entry> {
        self.rows.get(&file.replace('\\', "/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(file: &str, title: &str, artist: &str) -> Entry {
        Entry {
            file: file.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            ..Entry::default()
        }
    }

    #[test]
    fn a_song_is_matched_by_its_folded_key() {
        let matcher = LibraryMatcher::build(vec![
            entry("Coldplay/Fix You.mp3", "Fix You", "Coldplay"),
            entry("Adele/Hello.mp3", "Hello", "Adele"),
        ]);
        assert_eq!(
            matcher
                .match_song("Fix You", "Coldplay")
                .map(|row| row.file.as_str()),
            Some("Coldplay/Fix You.mp3")
        );
        // A remaster folds onto the same key.
        assert_eq!(
            matcher
                .match_song("Fix You (Remastered)", "Coldplay")
                .map(|row| row.file.as_str()),
            Some("Coldplay/Fix You.mp3")
        );
        // A different artist does not.
        assert!(matcher.match_song("Fix You", "Someone Else").is_none());
        assert!(matcher.match_song("", "").is_none());
    }
}
