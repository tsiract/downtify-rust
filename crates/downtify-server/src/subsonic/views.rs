//! Songs, albums and artists as Subsonic objects (`Child`, `AlbumID3`,
//! `ArtistID3`), with what one account knows about them: its stars (a song's is
//! its like), ratings and play counts (`API-31`, RG-STEP-09).
//!
//! A Rust port of `downtify/subsonic/views.py`. The OpenSubsonic fields filled
//! in are the ones Downtify has data for; the others are left out, which is how
//! an app is told they aren't supported. Answers are built as the JSON the
//! Subsonic format has them and handed to [`super::protocol`] to serialise; the
//! `id` scheme and the grouping come from [`super::index`].
//!
//! Nothing here talks to a database or the network: a [`Viewer`] is given the
//! account's likes, plays and notes, and turns rows into objects.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value, json};

use downtify_db::store::subsonic_annotations::Note;
use downtify_library::catalog::song_key;
use downtify_library::sync::row_artists;
use downtify_sources::song::Song;

use super::index::{
    Album, Artist, LibraryIndex, SyncRow, artist_id_for, genres_of, sort_name, year_of,
};

/// The media type of an audio file with *suffix* (`content_type`).
///
/// The explicit table first (`.opus` is `audio/ogg`, not what a guesser would
/// say), then the platform's own table, then a generic fallback.
pub fn content_type(suffix: &str) -> String {
    let suffix = suffix.to_lowercase();
    if let Some(known) = audio_type(&suffix) {
        return known.to_string();
    }
    mime_guess::from_ext(suffix.trim_start_matches('.'))
        .first_raw()
        .map(str::to_string)
        .unwrap_or_else(|| "application/octet-stream".to_string())
}

/// The suffixes whose media type Downtify states itself.
fn audio_type(suffix: &str) -> Option<&'static str> {
    Some(match suffix {
        ".mp3" => "audio/mpeg",
        ".m4a" | ".mp4" => "audio/mp4",
        ".aac" => "audio/aac",
        ".flac" => "audio/flac",
        ".opus" | ".ogg" | ".oga" => "audio/ogg",
        ".wav" => "audio/wav",
        ".aiff" | ".aif" => "audio/aiff",
        ".wma" => "audio/x-ms-wma",
        ".webm" => "audio/webm",
        _ => return None,
    })
}

/// An epoch time as the ISO-8601 Subsonic apps expect (`iso_from_epoch`).
pub fn iso_from_epoch(seconds: i64) -> String {
    let value = seconds.max(0);
    chrono::DateTime::from_timestamp(value, 0)
        .map(|moment| moment.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// A stored ISO time (`+00:00`) the way Subsonic apps expect it (`iso`).
pub fn iso(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        text.replace("+00:00", "Z")
    }
}

/// Insert a key into a JSON object.
fn put(map: &mut Map<String, Value>, key: &str, value: impl Into<Value>) {
    map.insert(key.to_string(), value.into());
}

/// `{id, name}` of the artist called `name` (`_ref`).
fn artist_ref(name: &str) -> Value {
    json!({"id": artist_id_for(name), "name": name})
}

/// `{id, name}` of an artist whose id is already known.
fn artist_ref_with_id(id: &str, name: &str) -> Value {
    json!({"id": id, "name": name})
}

/// `[{name: genre}, …]`.
fn genre_list(genres: &[String]) -> Value {
    Value::Array(genres.iter().map(|genre| json!({"name": genre})).collect())
}

/// One account's view: its likes, plays, stars and ratings.
pub struct Viewer {
    /// The library as this account sees it.
    pub index: LibraryIndex,
    /// Liked library files -> when.
    pub liked: HashMap<String, String>,
    /// `song_key` -> (plays, last played).
    pub plays: HashMap<String, (i64, String)>,
    /// `(kind, id)` -> note.
    pub notes: HashMap<(String, String), Note>,
}

impl Viewer {
    /// A viewer of `index` that knows nothing yet.
    pub fn new(index: LibraryIndex) -> Self {
        Viewer {
            index,
            liked: HashMap::new(),
            plays: HashMap::new(),
            notes: HashMap::new(),
        }
    }

    // Plays

    /// How often a song was played and when last. Players report a song under
    /// its album artist or its own first artist, so both are looked up
    /// (`song_plays`).
    pub fn song_plays(&self, row: &SyncRow) -> (i64, String) {
        let title = row.title.as_str();
        if title.is_empty() {
            return (0, String::new());
        }
        let album_key = song_key(&row.album_artist, title);
        let artist_key = song_key(&row.artist, title);
        let mut keys = vec![album_key];
        if keys[0] != artist_key {
            keys.push(artist_key);
        }
        let mut count = 0i64;
        let mut last = String::new();
        for key in &keys {
            if let Some((plays, when)) = self.plays.get(key.as_str()) {
                count += plays;
                if *when > last {
                    last = when.clone();
                }
            }
        }
        (count, last)
    }

    /// The note on an item, when there is one (`_note`).
    fn note(&self, kind: &str, item_id: &str) -> Option<&Note> {
        self.notes.get(&(kind.to_string(), item_id.to_string()))
    }

    /// Fold an item's star and rating into an answer (`_annotate`).
    fn annotate(&self, out: &mut Map<String, Value>, kind: &str, item_id: &str) {
        if let Some(note) = self.note(kind, item_id) {
            if !note.starred.is_empty() {
                put(out, "starred", iso(&note.starred));
            }
            if note.rating != 0 {
                put(out, "userRating", note.rating);
            }
        }
    }

    // Songs

    /// A library song as a `Child` (`song`).
    pub fn song(&self, row: &SyncRow) -> Value {
        let song_id = row.id.clone();
        let album_id = self
            .index
            .album_of
            .get(&song_id)
            .cloned()
            .unwrap_or_default();
        let album = self.index.albums.get(&album_id);
        let path = Path::new(&row.file);
        let suffix = match path.extension().and_then(|ext| ext.to_str()) {
            Some(ext) => format!(".{}", ext.to_lowercase()),
            None => String::new(),
        };
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("")
            .to_string();
        let mut artists = row_artists(&row.artists, &row.artist, &row.album_artist);
        if artists.is_empty() {
            artists = vec![row.artist.clone()];
        }
        let album_artist = album.map(|a| a.artist.clone()).unwrap_or_default();
        let genres = genres_of(&row.genre);
        let (plays, last) = self.song_plays(row);
        let title = if row.title.is_empty() {
            stem
        } else {
            row.title.clone()
        };

        let mut out = Map::new();
        put(&mut out, "id", song_id.clone());
        put(&mut out, "parent", album_id.clone());
        put(&mut out, "isDir", false);
        put(&mut out, "title", title.clone());
        put(
            &mut out,
            "album",
            album
                .map(|a| a.name.clone())
                .unwrap_or_else(|| row.album.clone()),
        );
        put(
            &mut out,
            "artist",
            if row.artist.is_empty() {
                album_artist.clone()
            } else {
                row.artist.clone()
            },
        );
        put(&mut out, "track", row.track_number);
        put(&mut out, "year", year_of(row));
        put(
            &mut out,
            "genre",
            genres.first().cloned().unwrap_or_default(),
        );
        put(
            &mut out,
            "coverArt",
            if row.has_cover {
                song_id.clone()
            } else {
                album_id.clone()
            },
        );
        put(&mut out, "size", row.size);
        put(&mut out, "contentType", content_type(&suffix));
        put(
            &mut out,
            "suffix",
            suffix.trim_start_matches('.').to_lowercase(),
        );
        put(&mut out, "duration", row.duration.round() as i64);
        // The sync row has bits per second, Subsonic kbps.
        put(
            &mut out,
            "bitRate",
            (row.bitrate as f64 / 1000.0).round() as i64,
        );
        put(&mut out, "path", row.file.clone());
        put(&mut out, "isVideo", false);
        put(&mut out, "playCount", plays);
        put(&mut out, "created", iso_from_epoch(row.added));
        put(&mut out, "albumId", album_id);
        put(
            &mut out,
            "artistId",
            album.map(|a| a.artist_id.clone()).unwrap_or_default(),
        );
        put(&mut out, "type", "music");
        put(&mut out, "mediaType", "song");
        put(&mut out, "samplingRate", row.sample_rate);
        put(&mut out, "channelCount", row.channels);
        put(&mut out, "genres", genre_list(&genres));
        put(
            &mut out,
            "artists",
            Value::Array(
                artists
                    .iter()
                    .filter(|artist| !artist.is_empty())
                    .map(|artist| artist_ref(artist))
                    .collect(),
            ),
        );
        put(&mut out, "displayArtist", row.artist.clone());
        put(
            &mut out,
            "albumArtists",
            if album_artist.is_empty() {
                Value::Array(Vec::new())
            } else {
                Value::Array(vec![artist_ref(&album_artist)])
            },
        );
        put(&mut out, "displayAlbumArtist", album_artist);
        put(
            &mut out,
            "explicitStatus",
            if row.explicit { "explicit" } else { "" },
        );
        put(&mut out, "sortName", sort_name(&title));
        put(&mut out, "musicBrainzId", "");
        if !last.is_empty() {
            put(&mut out, "played", iso(&last));
        }
        if let Some(liked) = self.liked.get(&row.file)
            && !liked.is_empty()
        {
            put(&mut out, "starred", iso(liked));
        }
        if let Some(note) = self.note("song", &song_id)
            && note.rating != 0
        {
            put(&mut out, "userRating", note.rating);
        }
        Value::Object(out)
    }

    /// A list of library songs as `Child` objects (`songs`).
    pub fn songs(&self, rows: &[SyncRow]) -> Vec<Value> {
        rows.iter().map(|row| self.song(row)).collect()
    }

    // Albums

    /// How often an album was played and when last (`_album_plays`).
    pub fn album_plays(&self, album: &Album) -> (i64, String) {
        let mut count = 0i64;
        let mut last = String::new();
        for row in &album.songs {
            let (plays, when) = self.song_plays(row);
            count += plays;
            if when > last {
                last = when;
            }
        }
        (count, last)
    }

    /// An album as an `AlbumID3` (with its `song` list when *with_songs*)
    /// (`album`).
    pub fn album(&self, album: &Album, with_songs: bool) -> Value {
        let (plays, last) = self.album_plays(album);
        let genres = album.genres();
        let mut out = Map::new();
        put(&mut out, "id", album.id.clone());
        put(&mut out, "name", album.name.clone());
        put(&mut out, "artist", album.artist.clone());
        put(&mut out, "artistId", album.artist_id.clone());
        put(&mut out, "songCount", album.songs.len() as i64);
        put(&mut out, "duration", album.duration());
        put(&mut out, "created", iso_from_epoch(album.created()));
        put(&mut out, "year", album.year());
        put(
            &mut out,
            "genre",
            genres.first().cloned().unwrap_or_default(),
        );
        put(&mut out, "playCount", plays);
        put(&mut out, "genres", genre_list(&genres));
        put(
            &mut out,
            "artists",
            Value::Array(vec![artist_ref_with_id(&album.artist_id, &album.artist)]),
        );
        put(&mut out, "displayArtist", album.artist.clone());
        put(&mut out, "isCompilation", album.compilation());
        put(
            &mut out,
            "explicitStatus",
            if album.explicit() { "explicit" } else { "" },
        );
        put(&mut out, "sortName", sort_name(&album.name));
        put(&mut out, "mediaType", "album");
        put(&mut out, "musicBrainzId", "");
        if album.cover_song().is_some() {
            put(&mut out, "coverArt", album.id.clone());
        }
        if !last.is_empty() {
            put(&mut out, "played", iso(&last));
        }
        self.annotate(&mut out, "album", &album.id);
        if with_songs {
            put(&mut out, "song", Value::Array(self.songs(&album.songs)));
        }
        Value::Object(out)
    }

    /// An album as a folder `Child` (`getMusicDirectory`, `getAlbumList`)
    /// (`album_dir`).
    pub fn album_dir(&self, album: &Album) -> Value {
        let (plays, _last) = self.album_plays(album);
        let genres = album.genres();
        let mut out = Map::new();
        put(&mut out, "id", album.id.clone());
        put(&mut out, "parent", album.artist_id.clone());
        put(&mut out, "isDir", true);
        put(&mut out, "title", album.name.clone());
        put(&mut out, "album", album.name.clone());
        put(&mut out, "artist", album.artist.clone());
        put(&mut out, "year", album.year());
        put(
            &mut out,
            "genre",
            genres.first().cloned().unwrap_or_default(),
        );
        put(&mut out, "created", iso_from_epoch(album.created()));
        put(&mut out, "playCount", plays);
        put(&mut out, "duration", album.duration());
        put(&mut out, "albumId", album.id.clone());
        put(&mut out, "artistId", album.artist_id.clone());
        put(&mut out, "mediaType", "album");
        if album.cover_song().is_some() {
            put(&mut out, "coverArt", album.id.clone());
        }
        self.annotate(&mut out, "album", &album.id);
        Value::Object(out)
    }

    // Artists

    /// An artist as an `ArtistID3` (with its `album` list when *with_albums*)
    /// (`artist`).
    pub fn artist(&self, artist: &Artist, with_albums: bool) -> Value {
        let mut out = Map::new();
        put(&mut out, "id", artist.id.clone());
        put(&mut out, "name", artist.name.clone());
        put(&mut out, "albumCount", artist.albums.len() as i64);
        put(&mut out, "sortName", sort_name(&artist.name));
        put(&mut out, "mediaType", "artist");
        put(&mut out, "musicBrainzId", "");
        put(
            &mut out,
            "roles",
            Value::Array(vec![Value::String(if artist.albums.is_empty() {
                "artist".to_string()
            } else {
                "albumartist".to_string()
            })]),
        );
        if artist
            .albums
            .iter()
            .any(|album| album.cover_song().is_some())
        {
            put(&mut out, "coverArt", artist.id.clone());
        }
        self.annotate(&mut out, "artist", &artist.id);
        if with_albums {
            put(
                &mut out,
                "album",
                Value::Array(
                    artist
                        .albums
                        .iter()
                        .map(|album| self.album(album, false))
                        .collect(),
                ),
            );
        }
        Value::Object(out)
    }

    /// An artist in a folder index (`getIndexes`) (`artist_entry`).
    pub fn artist_entry(&self, artist: &Artist) -> Value {
        let mut out = Map::new();
        put(&mut out, "id", artist.id.clone());
        put(&mut out, "name", artist.name.clone());
        put(&mut out, "albumCount", artist.albums.len() as i64);
        if artist
            .albums
            .iter()
            .any(|album| album.cover_song().is_some())
        {
            put(&mut out, "coverArt", artist.id.clone());
        }
        self.annotate(&mut out, "artist", &artist.id);
        Value::Object(out)
    }
}

/// A YouTube Music search result (`Song`) as a `Child` that plays straight away
/// from this server (`yt-` + its video id) (`online_song`).
///
/// `None` when the result has no video id or no title, which is when there is
/// nothing to play. `library_artist_ids` links the result to a library artist
/// when the first credited one is known here.
pub fn online_song(song: &Song, library_artist_ids: Option<&HashSet<String>>) -> Option<Value> {
    let video_id = song.song_id.as_str();
    let title = song.name.as_str();
    if video_id.is_empty() || title.is_empty() {
        return None;
    }
    let song_id = format!("{}{}", super::index::ONLINE_PREFIX, video_id);
    let artists: Vec<&str> = song
        .artists
        .iter()
        .map(String::as_str)
        .filter(|name| !name.trim().is_empty())
        .collect();
    let year = if !song.year.is_empty() && song.year.chars().all(|c| c.is_ascii_digit()) {
        song.year.parse::<i64>().unwrap_or(0)
    } else {
        0
    };
    let joined = artists.join(", ");

    let mut out = Map::new();
    put(&mut out, "id", song_id.clone());
    put(&mut out, "isDir", false);
    put(&mut out, "title", title);
    put(&mut out, "album", song.album_name.clone());
    put(&mut out, "artist", joined.clone());
    put(&mut out, "year", year);
    put(&mut out, "coverArt", song_id.clone());
    put(&mut out, "contentType", "audio/mp4");
    put(&mut out, "suffix", "m4a");
    put(&mut out, "duration", song.duration);
    put(&mut out, "isVideo", false);
    put(&mut out, "type", "music");
    put(&mut out, "mediaType", "song");
    put(
        &mut out,
        "artists",
        Value::Array(artists.iter().map(|name| artist_ref(name)).collect()),
    );
    put(&mut out, "displayArtist", joined);
    put(
        &mut out,
        "explicitStatus",
        if song.explicit { "explicit" } else { "" },
    );
    put(&mut out, "comment", "YouTube Music");
    if let (Some(first), Some(known)) = (artists.first(), library_artist_ids) {
        let first_id = artist_id_for(first);
        if known.contains(&first_id) {
            put(&mut out, "artistId", first_id);
        }
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_library::sync::short_hash;

    fn row(id: &str, title: &str, artist: &str, album: &str) -> SyncRow {
        let album_id = if album.is_empty() {
            String::new()
        } else {
            short_hash(
                &serde_json::json!([artist.to_lowercase(), album.to_lowercase()]).to_string(),
            )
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
            bitrate: 320_000,
            sample_rate: 44_100,
            channels: 2,
            size: 8_000_000,
            added: 1_700_000_000,
            has_cover: true,
            ..Default::default()
        }
    }

    #[test]
    fn media_types_come_from_the_table_then_a_guess() {
        assert_eq!(content_type(".mp3"), "audio/mpeg");
        assert_eq!(content_type(".OPUS"), "audio/ogg");
        assert_eq!(content_type(".m4a"), "audio/mp4");
        // Not in the table, no guess either: the generic fallback.
        assert_eq!(content_type(""), "application/octet-stream");
    }

    #[test]
    fn times_are_iso_with_a_z() {
        assert_eq!(iso_from_epoch(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_from_epoch(-5), "1970-01-01T00:00:00Z");
        assert_eq!(iso("2024-01-01T00:00:00+00:00"), "2024-01-01T00:00:00Z");
        assert_eq!(iso(""), "");
    }

    #[test]
    fn a_song_is_a_child() {
        let index = LibraryIndex::new(&[row("t1", "Paranoid Android", "Radiohead", "OK Computer")]);
        let viewer = Viewer::new(index);
        let song = viewer.song(&viewer.index.songs["t1"]);
        assert_eq!(song["id"], "t1");
        assert_eq!(song["title"], "Paranoid Android");
        assert_eq!(song["album"], "OK Computer");
        assert_eq!(song["artist"], "Radiohead");
        assert_eq!(song["suffix"], "mp3");
        assert_eq!(song["contentType"], "audio/mpeg");
        assert_eq!(song["bitRate"], 320);
        assert_eq!(song["samplingRate"], 44_100);
        assert_eq!(song["channelCount"], 2);
        assert_eq!(song["isDir"], false);
        assert_eq!(song["mediaType"], "song");
        assert_eq!(song["explicitStatus"], "");
        // The cover is the song's own (it has one), and the album artist set.
        assert_eq!(song["coverArt"], "t1");
        assert_eq!(song["displayAlbumArtist"], "Radiohead");
        assert_eq!(song["albumArtists"][0]["name"], "Radiohead");
        assert_eq!(song["created"], "2023-11-14T22:13:20Z");
    }

    #[test]
    fn a_title_without_one_falls_back_to_the_file_stem() {
        let mut r = row("t1", "", "Artist", "Album");
        r.file = "01 - unnamed.flac".into();
        let index = LibraryIndex::new(&[r]);
        let viewer = Viewer::new(index);
        let song = viewer.song(&viewer.index.songs["t1"]);
        assert_eq!(song["title"], "01 - unnamed");
        assert_eq!(song["suffix"], "flac");
        assert_eq!(song["contentType"], "audio/flac");
    }

    #[test]
    fn plays_sum_both_artist_keys() {
        let index = LibraryIndex::new(&[row("t1", "A Song", "Radiohead", "OK")]);
        let mut viewer = Viewer::new(index);
        viewer.plays.insert(
            song_key("Radiohead", "A Song"),
            (3, "2024-01-01T00:00:00+00:00".into()),
        );
        // The same key looked up under the album artist and the artist.
        let plays = viewer.song_plays(&viewer.index.songs["t1"]);
        assert_eq!(plays.0, 3);
        let song = viewer.song(&viewer.index.songs["t1"]);
        assert_eq!(song["playCount"], 3);
        assert_eq!(song["played"], "2024-01-01T00:00:00Z");
    }

    #[test]
    fn a_like_and_a_rating_are_shown() {
        let index = LibraryIndex::new(&[row("t1", "A Song", "Artist", "Album")]);
        let mut viewer = Viewer::new(index);
        viewer
            .liked
            .insert("t1.mp3".into(), "2024-02-02T00:00:00+00:00".into());
        viewer.notes.insert(
            ("song".into(), "t1".into()),
            Note {
                starred: String::new(),
                rating: 4,
            },
        );
        let song = viewer.song(&viewer.index.songs["t1"]);
        assert_eq!(song["starred"], "2024-02-02T00:00:00Z");
        assert_eq!(song["userRating"], 4);
    }

    #[test]
    fn an_album_carries_its_songs_and_annotations() {
        let index = LibraryIndex::new(&[
            row("t1", "One", "Artist", "Album"),
            row("t2", "Two", "Artist", "Album"),
        ]);
        let mut viewer = Viewer::new(index);
        viewer.notes.insert(
            ("album".into(), viewer.index.album_of["t1"].clone()),
            Note {
                starred: "2024-03-03T00:00:00+00:00".into(),
                rating: 5,
            },
        );
        let album = &viewer.index.albums[&viewer.index.album_of["t1"]];
        let out = viewer.album(album, true);
        assert_eq!(out["name"], "Album");
        assert_eq!(out["songCount"], 2);
        assert_eq!(out["duration"], 200);
        assert_eq!(out["starred"], "2024-03-03T00:00:00Z");
        assert_eq!(out["userRating"], 5);
        assert_eq!(out["mediaType"], "album");
        assert_eq!(out["song"].as_array().unwrap().len(), 2);

        let dir = viewer.album_dir(album);
        assert_eq!(dir["isDir"], true);
        assert_eq!(dir["albumId"], album.id);
    }

    #[test]
    fn an_artist_carries_its_albums() {
        let index = LibraryIndex::new(&[row("t1", "One", "Artist", "Album")]);
        let viewer = Viewer::new(index);
        let artist = viewer.index.sorted_artists().into_iter().next().unwrap();
        let out = viewer.artist(&artist, true);
        assert_eq!(out["name"], "Artist");
        assert_eq!(out["albumCount"], 1);
        assert_eq!(out["mediaType"], "artist");
        assert_eq!(out["roles"][0], "albumartist");
        assert_eq!(out["album"][0]["name"], "Album");

        let entry = viewer.artist_entry(&artist);
        assert_eq!(entry["name"], "Artist");
        assert!(entry.get("mediaType").is_none());
    }

    #[test]
    fn an_online_song_is_a_yt_child() {
        let song = Song {
            song_id: "vid123".into(),
            name: "Some Track".into(),
            artists: vec!["The Band".into()],
            album_name: "Some Album".into(),
            duration: 210,
            year: "2021".into(),
            explicit: true,
            ..Song::default()
        };
        let out = online_song(&song, None).unwrap();
        assert_eq!(out["id"], "yt-vid123");
        assert_eq!(out["title"], "Some Track");
        assert_eq!(out["suffix"], "m4a");
        assert_eq!(out["contentType"], "audio/mp4");
        assert_eq!(out["duration"], 210);
        assert_eq!(out["year"], 2021);
        assert_eq!(out["displayArtist"], "The Band");
        assert_eq!(out["comment"], "YouTube Music");
        assert_eq!(out["explicitStatus"], "explicit");
        assert!(out.get("artistId").is_none());

        // A result with no id or title is nothing to play.
        let blank = Song::default();
        assert!(online_song(&blank, None).is_none());

        // A known library artist is linked.
        let mut known = HashSet::new();
        known.insert(artist_id_for("The Band"));
        let out = online_song(&song, Some(&known)).unwrap();
        assert_eq!(out["artistId"], artist_id_for("The Band"));
    }
}
