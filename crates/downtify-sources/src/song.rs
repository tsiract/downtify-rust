//! The resolved-song model every provider produces (`RES-01`).
//!
//! Mirrors the Python `song` dict that `downtify/metadata/*` and
//! `downtify/sources/*` return and that the download, tagging and library
//! layers consume. Fields are serialized under the same names, and the
//! optional ones are omitted when absent, so the JSON matches the original
//! one-for-one.

use serde::{Deserialize, Serialize};

/// A resolved song, ready to be matched, downloaded and tagged.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Song {
    /// The provider's song id (the Spotify/Deezer track id).
    pub song_id: String,
    /// The track title.
    pub name: String,
    /// The credited artists, in order.
    pub artists: Vec<String>,
    /// `artists` joined with `", "`, kept as its own field by the original.
    pub artist: String,
    /// The album name, when known.
    pub album_name: String,
    /// The cover art URL, when known.
    pub cover_url: String,
    /// The duration in whole seconds (0 when unknown).
    pub duration: i64,
    /// The canonical web URL for the track.
    pub url: String,
    /// Whether the track is flagged explicit.
    pub explicit: bool,
    /// The release date, `YYYY-MM-DD` / `YYYY-MM` / `YYYY` (empty when unknown).
    pub release_date: String,
    /// The four-digit release year (empty when unknown).
    pub year: String,
    /// The provider that resolved the song (`"spotify"`, `"deezer"`, …).
    pub source: String,

    /// Set when the artists had to be read from an ambiguous subtitle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artists_unverified: Option<bool>,
    /// The track's position on its album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<i64>,
    /// The album's total track count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_track_total: Option<i64>,
    /// The album artist, when the source declares one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    /// The track's genre, when the source declares one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// YouTube Music's release classification (`"album"`/`"single"`/`"ep"`),
    /// written as the release type and never a MusicBrainz id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_type: Option<String>,
    /// Set when the album is a various-artists compilation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compilation: Option<bool>,
    /// Set when the track is part of a playlist downloaded as one album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist_album: Option<bool>,
    /// The track's position in the playlist that requested it, when the client
    /// supplied one. Numbers the tracks of an album-form playlist.
    #[serde(
        default,
        rename = "downtify_track_order",
        skip_serializing_if = "Option::is_none"
    )]
    pub downtify_track_order: Option<i64>,
    /// The 30 s preview clip URL the embed player plays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    /// The track's play count, when the provider reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_count: Option<i64>,
    /// Set when the track shares its listed video with another and the search
    /// could not give it one of its own, so the downloader must match it by
    /// title/artist instead of trusting `song_id` (`_match_by_metadata`,
    /// issue #662).
    #[serde(
        default,
        rename = "_match_by_metadata",
        skip_serializing_if = "Option::is_none"
    )]
    pub match_by_metadata: Option<bool>,
    /// The client-facing twin of [`Song::match_by_metadata`]: `true` tells the
    /// download request to resolve the track by its metadata rather than a
    /// fixed video id (`download_by_metadata`, issue #662).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_by_metadata: Option<bool>,
}

impl Song {
    /// Replace the artists and keep the joined `artist` field in step.
    pub fn set_artists(&mut self, names: Vec<String>) {
        self.artist = names.join(", ");
        self.artists = names;
    }

    /// Apply the album-owner fields (`album_artist`, `compilation`).
    pub fn set_album_artist_fields(&mut self, fields: &downtify_core::naming::AlbumArtistFields) {
        if !fields.album_artist.is_empty() {
            self.album_artist = Some(fields.album_artist.clone());
        }
        if fields.compilation {
            self.compilation = Some(true);
        }
    }

    /// The artist this song is filed under ("Organize by artist") and whose
    /// profile it seeds (`CAP-05`). See [`downtify_core::naming::filing_artist`].
    pub fn filing_artist(&self) -> String {
        downtify_core::naming::filing_artist(
            self.album_artist.as_deref().unwrap_or(""),
            self.playlist_album.unwrap_or(false),
            self.compilation.unwrap_or(false),
            &self.artists,
        )
    }

    /// The playlist position to order by: the client's `downtify_track_order`
    /// when given, else the song's own index.
    fn track_order(&self, index: usize) -> i64 {
        self.downtify_track_order.unwrap_or(index as i64)
    }
}

/// Make `songs`, a playlist's tracks, one album called `name`, in place.
///
/// Each becomes a track of a various-artists compilation (album artist
/// "Various Artists" and the compilation flag), numbered in playlist order;
/// `cover_url`, the playlist's own picture, becomes every track's cover. The
/// tracks keep their own artists, titles and years. Ports
/// `downtify/tagging/album_artist.py:as_playlist_album`.
pub fn as_playlist_album(songs: &mut [Song], name: &str, cover_url: &str) {
    let album = name.trim();
    if album.is_empty() {
        return;
    }
    let mut positions: Vec<(i64, usize)> = (0..songs.len())
        .map(|index| (songs[index].track_order(index), index))
        .collect();
    positions.sort();
    let total = songs.len() as i64;
    for (offset, (_order, index)) in positions.into_iter().enumerate() {
        let song = &mut songs[index];
        song.album_name = album.to_string();
        song.album_artist = Some(downtify_core::naming::VARIOUS_ARTISTS.to_string());
        song.compilation = Some(true);
        song.playlist_album = Some(true);
        song.track_number = Some(offset as i64 + 1);
        song.album_track_total = Some(total);
        if !cover_url.is_empty() {
            song.cover_url = cover_url.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_playlist_album_numbers_in_playlist_order() {
        let mut songs = vec![
            Song {
                name: "Third".to_string(),
                artists: vec!["C".to_string()],
                downtify_track_order: Some(7),
                ..Song::default()
            },
            Song {
                name: "First".to_string(),
                artists: vec!["A".to_string()],
                downtify_track_order: Some(0),
                ..Song::default()
            },
            Song {
                name: "Second".to_string(),
                artists: vec!["B".to_string()],
                downtify_track_order: Some(3),
                ..Song::default()
            },
        ];
        as_playlist_album(&mut songs, "My Playlist", "https://cover/x.jpg");
        // Ordered by downtify_track_order: First, Second, Third.
        let numbered: Vec<(&str, i64)> = songs
            .iter()
            .map(|s| (s.name.as_str(), s.track_number.unwrap()))
            .collect();
        assert!(numbered.contains(&("First", 1)));
        assert!(numbered.contains(&("Second", 2)));
        assert!(numbered.contains(&("Third", 3)));
        for song in &songs {
            assert_eq!(song.album_name, "My Playlist");
            assert_eq!(song.album_artist.as_deref(), Some("Various Artists"));
            assert_eq!(song.compilation, Some(true));
            assert_eq!(song.playlist_album, Some(true));
            assert_eq!(song.album_track_total, Some(3));
            assert_eq!(song.cover_url, "https://cover/x.jpg");
        }
    }

    #[test]
    fn as_playlist_album_ignores_a_blank_name() {
        let mut songs = vec![Song {
            name: "A".to_string(),
            ..Song::default()
        }];
        as_playlist_album(&mut songs, "   ", "");
        assert!(songs[0].album_artist.is_none());
        assert!(songs[0].compilation.is_none());
    }
}
