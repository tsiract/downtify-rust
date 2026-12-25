//! The library the way the Subsonic API sees it: songs, albums, artists and
//! genres, with the ids apps address them by (`API-31`, RG-STEP-09).
//!
//! A Rust port of `downtify/subsonic/index.py`, built from the rows of the
//! library sync feed ([`SyncRow`]) which already carry the keys the web app
//! groups by, so an album or an artist here is the same one the Library page
//! shows:
//!
//! * a **song** is a track id (`t…`), the same one the Downtify apps use;
//! * an **album** is `al-` + the row's `album_id`; songs with no album go into
//!   one `[Unknown album]` per album artist;
//! * an **artist** is `ar-` + a hash of the name (case ignored) — for an album
//!   artist, the row's `artist_id`. Only album artists are listed, but every
//!   credited artist can be opened by id;
//! * a **song found online** is `yt-` + its video id; a **playlist** is `pl-` +
//!   a hash of its name.
//!
//! Nothing here talks to a database or the network.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Deserialize;

use downtify_library::catalog::fold_text;
use downtify_library::sync::{row_artists, short_hash};

/// A song id's prefix (`t…`).
pub const SONG_PREFIX: char = 't';
/// An album id's prefix.
pub const ALBUM_PREFIX: &str = "al-";
/// An artist id's prefix.
pub const ARTIST_PREFIX: &str = "ar-";
/// An online (YouTube Music) song id's prefix.
pub const ONLINE_PREFIX: &str = "yt-";
/// A playlist id's prefix.
pub const PLAYLIST_PREFIX: &str = "pl-";

/// The album every song without one is grouped under.
pub const UNKNOWN_ALBUM: &str = "[Unknown album]";
/// The artist name shown when a row has no album artist.
pub const UNKNOWN_ARTIST: &str = "[Unknown artist]";
/// Articles left out when artists are sorted and indexed by letter.
pub const IGNORED_ARTICLES: &[&str] = &["The", "El", "La", "Las", "Le", "Les", "Los", "Die"];

/// One row of the library sync feed, as [`LibraryIndex`] reads it.
///
/// The JSON shape is the one [`downtify_library::sync::public_row`] writes plus
/// the `id` the sync feed merges in. Every field defaults, so a partial row
/// never fails to parse.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SyncRow {
    /// The stable track id (`t…`).
    #[serde(default)]
    pub id: String,
    /// The stored path of the file.
    #[serde(default)]
    pub file: String,
    /// The track title.
    #[serde(default)]
    pub title: String,
    /// The `artist` tag.
    #[serde(default)]
    pub artist: String,
    /// Every credited artist.
    #[serde(default)]
    pub artists: Vec<String>,
    /// The album title.
    #[serde(default)]
    pub album: String,
    /// The album-artist tag.
    #[serde(default)]
    pub album_artist: String,
    /// The grouping key for albums (album artist + album title).
    #[serde(default)]
    pub album_id: String,
    /// The grouping key for artists (the album artist).
    #[serde(default)]
    pub artist_id: String,
    /// The track's position on its album.
    #[serde(default)]
    pub track_number: i64,
    /// The four-digit year.
    #[serde(default)]
    pub year: String,
    /// The full release date.
    #[serde(default)]
    pub release_date: String,
    /// The genre.
    #[serde(default)]
    pub genre: String,
    /// Whether the album is a compilation.
    #[serde(default)]
    pub compilation: bool,
    /// The duration in seconds.
    #[serde(default)]
    pub duration: f64,
    /// The audio codec.
    #[serde(default)]
    pub codec: String,
    /// The bitrate in bits per second.
    #[serde(default)]
    pub bitrate: i64,
    /// The sample rate in Hz.
    #[serde(default)]
    pub sample_rate: i64,
    /// The channel count.
    #[serde(default)]
    pub channels: i64,
    /// The file size in bytes.
    #[serde(default)]
    pub size: i64,
    /// When the file came in (epoch seconds).
    #[serde(default)]
    pub added: i64,
    /// Whether the file carries cover art.
    #[serde(default)]
    pub has_cover: bool,
    /// The playlists the file is in.
    #[serde(default)]
    pub playlists: Vec<String>,
    /// Whether the track is explicit.
    #[serde(default)]
    pub explicit: bool,
}

/// The Subsonic id of the artist called `name` (case ignored) — the same hash
/// as a sync row's `artist_id` (`artist_id_for`).
pub fn artist_id_for(name: &str) -> String {
    let clean = name.trim();
    let suffix = if clean.is_empty() {
        "unknown".to_string()
    } else {
        short_hash(&clean.to_lowercase())
    };
    format!("{ARTIST_PREFIX}{suffix}")
}

/// The Subsonic id of the playlist called `name` (`playlist_id_for`).
pub fn playlist_id_for(name: &str) -> String {
    format!("{PLAYLIST_PREFIX}{}", short_hash(name))
}

/// The genres in a genre tag (`Pop; Rock` is two), in order, deduplicated.
pub fn genres_of(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.trim().split(';') {
        let genre = part.trim();
        if !genre.is_empty() {
            out.push(genre.to_string());
        }
    }
    out
}

/// `name` to sort by: case and accents folded, a leading article left out
/// (`sort_name`).
pub fn sort_name(name: &str) -> String {
    let folded = fold_text(name);
    let folded = folded.trim();
    for article in IGNORED_ARTICLES {
        let prefix = format!("{} ", article.to_lowercase());
        if folded.starts_with(&prefix) && folded.len() > prefix.len() {
            return folded[prefix.len()..].to_string();
        }
    }
    folded.to_string()
}

/// The letter an artist is listed under (`#` for anything else).
pub fn index_letter(name: &str) -> String {
    let key = sort_name(name);
    match key.chars().next() {
        Some(first) => {
            let upper = first.to_uppercase().next().unwrap_or(first);
            if upper.is_alphabetic() {
                upper.to_string()
            } else {
                "#".to_string()
            }
        }
        None => "#".to_string(),
    }
}

/// The year of a row: the first four digits of its year (or release date), or
/// `0` (`year_of`).
pub fn year_of(row: &SyncRow) -> i64 {
    let text = if row.year.is_empty() {
        &row.release_date
    } else {
        &row.year
    };
    let trimmed = text.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 4 && bytes[..4].iter().all(u8::is_ascii_digit) {
        std::str::from_utf8(&bytes[..4])
            .ok()
            .and_then(|digits| digits.parse().ok())
            .unwrap_or(0)
    } else {
        0
    }
}

/// `(album id, name, album artist)` of a sync row (`_album_key`).
fn album_key(row: &SyncRow) -> (String, String, String) {
    let artist = row.album_artist.trim().to_string();
    if !row.album_id.is_empty() {
        return (
            format!("{ALBUM_PREFIX}{}", row.album_id),
            row.album.clone(),
            artist,
        );
    }
    let unknown = short_hash(&serde_json::json!([artist.to_lowercase(), ""]).to_string());
    (
        format!("{ALBUM_PREFIX}n{unknown}"),
        UNKNOWN_ALBUM.to_string(),
        artist,
    )
}

/// A song's sort key: numbered tracks first, by number, then by title
/// (`_song_sort_key`).
fn song_sort_key(row: &SyncRow) -> (bool, i64, String) {
    (
        row.track_number == 0,
        row.track_number,
        fold_text(&row.title),
    )
}

/// An album: its id, name, artist and songs.
#[derive(Debug, Clone, Default)]
pub struct Album {
    /// `al-` + the row's `album_id`.
    pub id: String,
    /// The album title.
    pub name: String,
    /// The album artist as shown.
    pub artist: String,
    /// The album artist's id.
    pub artist_id: String,
    /// The songs on the album.
    pub songs: Vec<SyncRow>,
}

impl Album {
    /// The total duration in whole seconds.
    pub fn duration(&self) -> i64 {
        self.songs.iter().map(|s| s.duration).sum::<f64>() as i64
    }

    /// The most common song year (ties to the earliest), or `0`.
    pub fn year(&self) -> i64 {
        let mut order: Vec<i64> = Vec::new();
        let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
        for song in &self.songs {
            let year = year_of(song);
            if year == 0 {
                continue;
            }
            if !counts.contains_key(&year) {
                order.push(year);
            }
            *counts.entry(year).or_insert(0) += 1;
        }
        let mut best: Option<(i64, usize)> = None;
        for year in order {
            let count = counts[&year];
            if best
                .map(|(_, best_count)| count > best_count)
                .unwrap_or(true)
            {
                best = Some((year, count));
            }
        }
        best.map(|(year, _)| year).unwrap_or(0)
    }

    /// Every genre on the album, in order of first appearance.
    pub fn genres(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for song in &self.songs {
            for genre in genres_of(&song.genre) {
                if !out.contains(&genre) {
                    out.push(genre);
                }
            }
        }
        out
    }

    /// When the album's first song came in (epoch seconds).
    pub fn created(&self) -> i64 {
        self.songs
            .iter()
            .map(|s| s.added)
            .filter(|added| *added != 0)
            .min()
            .unwrap_or(0)
    }

    /// The first song carrying cover art.
    pub fn cover_song(&self) -> Option<&SyncRow> {
        self.songs.iter().find(|s| s.has_cover)
    }

    /// Whether any song is a compilation.
    pub fn compilation(&self) -> bool {
        self.songs.iter().any(|s| s.compilation)
    }

    /// Whether any song is explicit.
    pub fn explicit(&self) -> bool {
        self.songs.iter().any(|s| s.explicit)
    }
}

/// An artist: its id, name and albums.
#[derive(Debug, Clone, Default)]
pub struct Artist {
    /// `ar-` + a hash of the name.
    pub id: String,
    /// The artist name.
    pub name: String,
    /// The artist's albums.
    pub albums: Vec<Album>,
}

/// `{value, songCount, albumCount}` of one genre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenreCount {
    /// The genre as shown.
    pub value: String,
    /// How many songs carry it.
    pub song_count: i64,
    /// How many albums it appears on.
    pub album_count: i64,
}

/// Songs, albums, artists and genres of one view of the library.
#[derive(Debug, Clone, Default)]
pub struct LibraryIndex {
    /// Song id -> row.
    pub songs: BTreeMap<String, SyncRow>,
    /// Album id -> album.
    pub albums: BTreeMap<String, Album>,
    /// Artist id -> artist (album artists only).
    pub artists: BTreeMap<String, Artist>,
    /// Every credited artist's id -> name (album artists included).
    pub artist_names: BTreeMap<String, String>,
    /// Each song's album id.
    pub album_of: BTreeMap<String, String>,
    /// Song ids in the order the rows arrived.
    song_order: Vec<String>,
    /// Album ids in the order they were first seen.
    album_order: Vec<String>,
}

impl LibraryIndex {
    /// Build the index from the sync feed's rows.
    pub fn new(rows: &[SyncRow]) -> Self {
        let mut index = LibraryIndex::default();
        for row in rows {
            if row.id.is_empty() {
                continue;
            }
            if !index.songs.contains_key(&row.id) {
                index.song_order.push(row.id.clone());
            }
            index.songs.insert(row.id.clone(), row.clone());

            let (album_id, name, album_artist) = album_key(row);
            if !index.albums.contains_key(&album_id) {
                let artist_id = if row.artist_id.is_empty() {
                    artist_id_for(&album_artist)
                } else {
                    format!("{ARTIST_PREFIX}{}", row.artist_id)
                };
                index.album_order.push(album_id.clone());
                index.albums.insert(
                    album_id.clone(),
                    Album {
                        id: album_id.clone(),
                        name,
                        artist: if album_artist.is_empty() {
                            UNKNOWN_ARTIST.to_string()
                        } else {
                            album_artist.clone()
                        },
                        artist_id,
                        songs: Vec::new(),
                    },
                );
            }
            if let Some(album) = index.albums.get_mut(&album_id) {
                album.songs.push(row.clone());
            }
            index.album_of.insert(row.id.clone(), album_id);

            for artist in row_artists(&row.artists, &row.artist, &row.album_artist) {
                index
                    .artist_names
                    .entry(artist_id_for(&artist))
                    .or_insert(artist);
            }
        }

        for id in &index.album_order {
            if let Some(album) = index.albums.get_mut(id) {
                album.songs.sort_by_key(song_sort_key);
            }
        }

        let albums: Vec<Album> = index
            .album_order
            .iter()
            .filter_map(|id| index.albums.get(id).cloned())
            .collect();
        for album in &albums {
            if !index.artists.contains_key(&album.artist_id) {
                index.artists.insert(
                    album.artist_id.clone(),
                    Artist {
                        id: album.artist_id.clone(),
                        name: album.artist.clone(),
                        albums: Vec::new(),
                    },
                );
                index
                    .artist_names
                    .entry(album.artist_id.clone())
                    .or_insert_with(|| album.artist.clone());
            }
            if let Some(artist) = index.artists.get_mut(&album.artist_id) {
                artist.albums.push(album.clone());
            }
        }

        for artist in index.artists.values_mut() {
            artist.albums.sort_by_key(|album| {
                (
                    if album.year() == 0 {
                        9999
                    } else {
                        album.year()
                    },
                    sort_name(&album.name),
                )
            });
        }
        index
    }

    /// An artist by id: an album artist with their albums, or someone credited
    /// on songs with the albums those songs are on.
    pub fn artist(&self, artist_id: &str) -> Option<Artist> {
        if let Some(found) = self.artists.get(artist_id) {
            return Some(found.clone());
        }
        let name = self.artist_names.get(artist_id)?;
        let mut albums: BTreeMap<String, Album> = BTreeMap::new();
        for album in self.albums.values() {
            let credited = album.songs.iter().any(|song| {
                row_artists(&song.artists, &song.artist, &song.album_artist)
                    .iter()
                    .any(|a| artist_id_for(a) == artist_id)
            });
            if credited {
                albums.insert(album.id.clone(), album.clone());
            }
        }
        Some(Artist {
            id: artist_id.to_string(),
            name: name.clone(),
            albums: albums.into_values().collect(),
        })
    }

    /// Every song `artist_id` is credited on or is the album artist of.
    pub fn songs_of_artist(&self, artist_id: &str) -> Vec<SyncRow> {
        let mut out: Vec<SyncRow> = Vec::new();
        for song_id in &self.song_order {
            let Some(row) = self.songs.get(song_id) else {
                continue;
            };
            let is_album_artist = self
                .album_of
                .get(song_id)
                .and_then(|id| self.albums.get(id))
                .map(|album| album.artist_id == artist_id)
                .unwrap_or(false);
            let credited = row_artists(&row.artists, &row.artist, &row.album_artist)
                .iter()
                .any(|a| artist_id_for(a) == artist_id);
            if is_album_artist || credited {
                out.push(row.clone());
            }
        }
        out
    }

    /// Every album artist, sorted by [`sort_name`].
    pub fn sorted_artists(&self) -> Vec<Artist> {
        let mut artists: Vec<Artist> = self.artists.values().cloned().collect();
        artists.sort_by_key(|a| sort_name(&a.name));
        artists
    }

    /// `{value, songCount, albumCount}` of each genre, by name.
    pub fn genres(&self) -> Vec<GenreCount> {
        let mut songs: HashMap<String, i64> = HashMap::new();
        let mut albums: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        for song_id in &self.song_order {
            let Some(row) = self.songs.get(song_id) else {
                continue;
            };
            for genre in genres_of(&row.genre) {
                let key = genre.to_lowercase();
                names.entry(key.clone()).or_insert(genre);
                *songs.entry(key.clone()).or_insert(0) += 1;
                if let Some(album_id) = self.album_of.get(song_id) {
                    albums.entry(key).or_default().insert(album_id.clone());
                }
            }
        }
        let mut keys: Vec<String> = names.keys().cloned().collect();
        keys.sort_by_key(|key| fold_text(&names[key]));
        keys.into_iter()
            .map(|key| GenreCount {
                value: names[&key].clone(),
                song_count: songs.get(&key).copied().unwrap_or(0),
                album_count: albums.get(&key).map(|set| set.len() as i64).unwrap_or(0),
            })
            .collect()
    }

    /// Every song in `genre` (case ignored).
    pub fn songs_in_genre(&self, genre: &str) -> Vec<SyncRow> {
        let wanted = genre.trim().to_lowercase();
        self.song_order
            .iter()
            .filter_map(|id| self.songs.get(id))
            .filter(|row| {
                genres_of(&row.genre)
                    .iter()
                    .any(|g| g.to_lowercase() == wanted)
            })
            .cloned()
            .collect()
    }

    /// Artists, albums and songs whose names hold every word of `query` (case
    /// and accents ignored). An empty query matches all.
    pub fn search(&self, query: &str) -> (Vec<Artist>, Vec<Album>, Vec<SyncRow>) {
        let words: Vec<String> = fold_text(query.trim().trim_matches('"'))
            .split_whitespace()
            .map(str::to_string)
            .collect();

        let albums_sorted = |filter: &dyn Fn(&Album) -> bool| {
            let mut albums: Vec<Album> = self
                .album_order
                .iter()
                .filter_map(|id| self.albums.get(id))
                .filter(|album| filter(album))
                .cloned()
                .collect();
            albums.sort_by_key(|a| sort_name(&a.name));
            albums
        };
        let songs_sorted = |filter: &dyn Fn(&SyncRow) -> bool| {
            let mut songs: Vec<SyncRow> = self
                .song_order
                .iter()
                .filter_map(|id| self.songs.get(id))
                .filter(|row| filter(row))
                .cloned()
                .collect();
            songs.sort_by_key(|a| fold_text(&a.title));
            songs
        };

        if words.is_empty() {
            return (
                self.sorted_artists(),
                albums_sorted(&|_| true),
                songs_sorted(&|_| true),
            );
        }

        let hit = |texts: &[&str]| -> bool {
            let joined = texts
                .iter()
                .map(|text| (*text).to_string())
                .collect::<Vec<_>>()
                .join(" ");
            let haystack = fold_text(&joined);
            words.iter().all(|word| haystack.contains(word.as_str()))
        };

        let artists: Vec<Artist> = self
            .sorted_artists()
            .into_iter()
            .filter(|artist| hit(&[&artist.name]))
            .collect();
        let albums = albums_sorted(&|album| hit(&[&album.name, &album.artist]));
        let songs = songs_sorted(&|row| hit(&[&row.title, &row.artist, &row.album]));
        (artists, albums, songs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: &str, title: &str, artist: &str, album: &str) -> SyncRow {
        let album_id = if album.is_empty() {
            String::new()
        } else {
            short_hash(&json!([artist.to_lowercase(), album.to_lowercase()]).to_string())
        };
        SyncRow {
            id: id.into(),
            file: format!("{id}.mp3"),
            title: title.into(),
            artist: artist.into(),
            artists: vec![artist.into()],
            album: album.into(),
            album_artist: artist.into(),
            album_id,
            artist_id: short_hash(&artist.to_lowercase()),
            duration: 100.0,
            added: 1_700_000_000,
            has_cover: true,
            ..Default::default()
        }
    }

    #[test]
    fn ids_follow_the_naming_scheme() {
        assert_eq!(
            artist_id_for(" Radiohead "),
            format!("ar-{}", short_hash("radiohead"))
        );
        assert_eq!(artist_id_for(""), "ar-unknown");
        assert_eq!(
            playlist_id_for("Chill"),
            format!("pl-{}", short_hash("Chill"))
        );
    }

    #[test]
    fn genres_split_and_trim() {
        assert_eq!(genres_of("Pop; Rock"), vec!["Pop", "Rock"]);
        assert_eq!(genres_of(" Pop ;  Rock "), vec!["Pop", "Rock"]);
        assert_eq!(genres_of(""), Vec::<String>::new());
    }

    #[test]
    fn sort_name_drops_a_leading_article() {
        assert_eq!(sort_name("The Beatles"), "beatles");
        assert_eq!(sort_name("Radiohead"), "radiohead");
        assert_eq!(index_letter("The Cure"), "C");
        assert_eq!(index_letter("123"), "#");
    }

    #[test]
    fn a_year_is_the_first_four_digits() {
        let mut r = row("t1", "Song", "Artist", "Album");
        r.year = "1998-05-01".into();
        assert_eq!(year_of(&r), 1998);
        r.year = String::new();
        r.release_date = "  2001".into();
        assert_eq!(year_of(&r), 2001);
        r.release_date = "unknown".into();
        assert_eq!(year_of(&r), 0);
    }

    #[test]
    fn albums_and_artists_group_by_the_row_keys() {
        let index = LibraryIndex::new(&[
            row("t1", "A", "Artist", "Album"),
            row("t2", "B", "Artist", "Album"),
            row("t3", "C", "Other", "Other Album"),
        ]);
        assert_eq!(index.songs.len(), 3);
        assert_eq!(index.albums.len(), 2);
        assert_eq!(index.artists.len(), 2);

        let album_id = &index.album_of["t1"];
        let album = &index.albums[album_id];
        assert_eq!(album.name, "Album");
        assert_eq!(album.artist, "Artist");
        assert_eq!(album.songs.len(), 2);
        assert_eq!(album.duration(), 200);

        let artist = &index.artists[&format!("{ARTIST_PREFIX}{}", short_hash("artist"))];
        assert_eq!(artist.name, "Artist");
        assert_eq!(artist.albums.len(), 1);
    }

    #[test]
    fn songs_without_an_album_go_to_one_unknown_per_artist() {
        let index =
            LibraryIndex::new(&[row("t1", "A", "Artist", ""), row("t2", "B", "Artist", "")]);
        assert_eq!(index.albums.len(), 1);
        let album = index.albums.values().next().unwrap();
        assert_eq!(album.name, UNKNOWN_ALBUM);
        assert_eq!(album.songs.len(), 2);
    }

    #[test]
    fn search_matches_every_word() {
        let index = LibraryIndex::new(&[
            row("t1", "Paranoid Android", "Radiohead", "OK Computer"),
            row("t2", "Karma Police", "Radiohead", "OK Computer"),
            row("t3", "Wonderwall", "Oasis", "Morning Glory"),
        ]);
        let (artists, albums, songs) = index.search("radiohead");
        assert_eq!(artists.len(), 1);
        assert_eq!(albums.len(), 1);
        assert_eq!(songs.len(), 2);

        let (_, _, songs) = index.search("paranoid");
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].title, "Paranoid Android");

        // An empty query matches everything.
        let (artists, albums, songs) = index.search("");
        assert_eq!(artists.len(), 2);
        assert_eq!(albums.len(), 2);
        assert_eq!(songs.len(), 3);
    }

    #[test]
    fn genres_count_songs_and_albums() {
        let mut a = row("t1", "A", "Artist", "Album");
        a.genre = "Rock; Pop".into();
        let mut b = row("t2", "B", "Artist", "Album");
        b.genre = "Rock".into();
        let index = LibraryIndex::new(&[a, b]);
        let genres = index.genres();
        assert_eq!(
            genres,
            vec![
                GenreCount {
                    value: "Pop".into(),
                    song_count: 1,
                    album_count: 1,
                },
                GenreCount {
                    value: "Rock".into(),
                    song_count: 2,
                    album_count: 1,
                },
            ]
        );
        assert_eq!(index.songs_in_genre("rock").len(), 2);
    }
}
