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
    /// Set when the album is a various-artists compilation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compilation: Option<bool>,
    /// The 30 s preview clip URL the embed player plays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    /// The track's play count, when the provider reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_count: Option<i64>,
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
}
