//! Marking a library album as a various-artists compilation by hand, and
//! remembering the mark for the album's later downloads (`API-08`).
//!
//! The Rust home of `downtify/tagging/compilation.py`. Whether an album is a
//! compilation comes from its source (see `album_artist`): only an album the
//! source credits to "Various Artists" is one. A source can be wrong for a
//! given release — a single credited to its first artist though four share it
//! equally — so an admin can mark the album from its page, or unmark one the
//! source got wrong the other way.
//!
//! Marking rewrites every track's album-artist tag to "Various Artists" and
//! adds the compilation flag (`TCMP` / `COMPILATION` / `cpil`); unmarking puts
//! the album artist back and removes the flag. Only those two tags change. The
//! files stay where they are: media servers group albums by the tags. Each file
//! is rewritten through a working copy that must still read as the same audio
//! before it replaces the original, and keeps its modification time — the same
//! safe replacement the library upgrade uses ([`crate::upgrade::stage`] /
//! [`crate::upgrade::commit`]).
//!
//! The mark is kept in [`downtify_db::store::CompilationMarks`], keyed by the
//! album's title and the album artist it was downloaded with, so a track of the
//! same album downloaded later gets the same tags (`override_for`, applied by
//! the downloader).
//!
//! **Deviations from the Python original**
//!
//! * The Python `retag_file` rejects a rewritten file whose length drifts past
//!   its own `_DURATION_TOLERANCE_SECONDS = 1.0`; here the shared
//!   [`crate::upgrade::verify_replacement`] is reused, whose tolerance is
//!   `DURATION_TOLERANCE_SECONDS = 2.0`. Both only catch a truncated or
//!   corrupted copy (a tag write never touches audio), so the outcome matches
//!   for every real failure.
//! * The Python `write_album_artist_tags` raises `CompilationError('Unsupported
//!   format: …')` for a file no writer handles; the ported
//!   [`downtify_tagging::tags::write_album_artist_tags`] leaves such a file
//!   unchanged instead, so the track is reported as changed rather than failed.
//!   No such file is ever a library audio file.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use downtify_core::naming::{VARIOUS_ARTISTS, file_name_key, is_various_artists};
use downtify_db::store::CompilationMarks;
use downtify_tagging::tags::write_album_artist_tags;

use crate::metadata::read_audio_metadata;
use crate::upgrade::{commit, discard, stage};

/// The request can't be applied (no tracks, several albums, …)
/// (`CompilationError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompilationError {
    /// `No tracks given`.
    NoTracks,
    /// `The tracks must all be from one album`.
    MultipleAlbums,
    /// `No artist to give the album back`.
    NoArtist,
    /// `The rewritten file did not verify`.
    DidNotVerify,
}

impl fmt::Display for CompilationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompilationError::NoTracks => write!(f, "No tracks given"),
            CompilationError::MultipleAlbums => {
                write!(f, "The tracks must all be from one album")
            }
            CompilationError::NoArtist => write!(f, "No artist to give the album back"),
            CompilationError::DidNotVerify => write!(f, "The rewritten file did not verify"),
        }
    }
}

impl std::error::Error for CompilationError {}

/// One track whose rewrite failed, with the reason (`CompilationResult.failed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailedTrack {
    /// The stored path of the file that couldn't be rewritten.
    pub file: String,
    /// The failure text, truncated to 200 characters as the original does.
    pub error: String,
}

/// The album as the files say it is after a mark or unmark (`CompilationResult`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompilationResult {
    /// The album title.
    pub album: String,
    /// The album artist the album now carries.
    pub album_artist: String,
    /// Whether the album is now a compilation.
    pub compilation: bool,
    /// The stored paths of the files actually rewritten.
    pub changed: Vec<String>,
    /// The files that couldn't be rewritten, with the reason.
    pub failed: Vec<FailedTrack>,
}

/// Why [`set_album_compilation`] returned without a plain result.
#[derive(Debug, Clone)]
pub enum CompilationFailure {
    /// The request can't be applied (`CompilationError`; reported as `400`).
    Rejected(CompilationError),
    /// The files' tags are already what was asked, so nothing was rewritten
    /// (`AlreadyInStateError`). The album is as the files say it is, so a
    /// caller whose own view of them is stale (the Library's listing) can catch
    /// up with it.
    Already(CompilationResult),
    /// The marks store failed (reported as `500`).
    Store(String),
}

impl fmt::Display for CompilationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompilationFailure::Rejected(err) => write!(f, "{err}"),
            CompilationFailure::Already(result) => {
                write!(f, "already in the asked state: {}", result.album)
            }
            CompilationFailure::Store(message) => write!(f, "{message}"),
        }
    }
}

/// The marks store failure as a [`CompilationFailure`].
fn store_error(err: impl fmt::Display) -> CompilationFailure {
    CompilationFailure::Store(err.to_string())
}

/// One track of the album being marked, as its tags describe it.
struct Track {
    /// The stored path the request named.
    stored_path: String,
    /// The file on disk.
    full: PathBuf,
    /// The album title tag.
    album: String,
    /// The album-artist tag.
    album_artist: String,
    /// Every credited artist.
    artists: Vec<String>,
    /// Whether the file is already flagged a compilation.
    compilation: bool,
}

impl Track {
    /// The album artist the Library shows it under: the tag, else its first
    /// artist — and "Various Artists" only with the compilation flag
    /// (`library_catalog.album_owner_of`).
    fn credited_as(&self) -> String {
        let first = self.artists.first().cloned().unwrap_or_default();
        if is_various_artists(&self.album_artist, "") && !self.compilation {
            return first;
        }
        if self.album_artist.is_empty() {
            first
        } else {
            self.album_artist.clone()
        }
    }
}

/// The most common non-empty name, ties going to the first seen
/// (`compilation._most_common`, a `Counter`).
fn most_common(names: &[String]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in names {
        if name.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(seen, _)| *seen == name.as_str()) {
            Some((_, count)) => *count += 1,
            None => counts.push((name.as_str(), 1)),
        }
    }
    let mut best: Option<(&str, usize)> = None;
    for (name, count) in counts {
        // Strictly greater keeps the first seen on a tie, as `Counter` does.
        if best.is_none_or(|(_, seen)| count > seen) {
            best = Some((name, count));
        }
    }
    best.map(|(name, _)| name.to_string()).unwrap_or_default()
}

/// Read every requested file's tags into a [`Track`] (`compilation._read_tracks`).
fn read_tracks(files: &[(String, PathBuf)]) -> Vec<Track> {
    files
        .iter()
        .map(|(stored_path, full)| {
            let meta = read_audio_metadata(full);
            Track {
                stored_path: stored_path.clone(),
                full: full.clone(),
                album: meta.album.trim().to_string(),
                album_artist: meta.album_artist.trim().to_string(),
                artists: meta
                    .artists
                    .iter()
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .collect(),
                compilation: meta.compilation,
            }
        })
        .collect()
}

/// The album artist to put back, and the marked artist to forget, when
/// unmarking (`compilation._restored_album_artist`): the album artist the album
/// had when it was marked by hand, else — a compilation by its source — the
/// artist most of its tracks list first.
async fn restored_album_artist(
    tracks: &[Track],
    album: &str,
    marks: &CompilationMarks,
) -> Result<(String, Option<String>), CompilationFailure> {
    let credited: HashSet<String> = tracks
        .iter()
        .flat_map(|track| track.artists.iter())
        .map(|name| file_name_key(name))
        .collect();
    for mark in marks.marked_albums(album).await.map_err(store_error)? {
        if credited.contains(&file_name_key(&mark.artist)) {
            return Ok((mark.artist.clone(), Some(mark.artist)));
        }
    }
    let first_artists: Vec<String> = tracks
        .iter()
        .filter_map(|track| track.artists.first().cloned())
        .collect();
    Ok((most_common(&first_artists), None))
}

/// Rewrite `path`'s album-artist tag and compilation flag through a working
/// copy that must still read as the same audio before it replaces the original;
/// keeps the original modification time (`compilation.retag_file`). The error
/// text is what a failed track reports.
fn retag_file(path: &Path, album_artist: &str, compilation: bool) -> Result<(), String> {
    let staged = stage(path).map_err(|err| err.to_string())?;
    if let Err(err) = write_album_artist_tags(&staged.staged, album_artist, compilation) {
        discard(&staged);
        return Err(err.to_string());
    }
    if !commit(&staged) {
        return Err(CompilationError::DidNotVerify.to_string());
    }
    Ok(())
}

/// Mark (`compilation` true) or unmark the album whose tracks are `files`
/// (`(stored path, full path)` pairs), rewrite their tags and remember it
/// (`compilation.set_album_compilation`).
///
/// Returns [`CompilationFailure::Rejected`] when `files` is empty, isn't one
/// album, or has no artist to give it back, and
/// [`CompilationFailure::Already`] when the files are already in the asked
/// state.
pub async fn set_album_compilation(
    files: &[(String, PathBuf)],
    compilation: bool,
    marks: &CompilationMarks,
) -> Result<CompilationResult, CompilationFailure> {
    if files.is_empty() {
        return Err(CompilationFailure::Rejected(CompilationError::NoTracks));
    }
    let tracks = read_tracks(files);
    let mut albums: Vec<String> = tracks
        .iter()
        .map(|track| file_name_key(&track.album))
        .collect();
    albums.sort();
    albums.dedup();
    if albums.len() != 1 || albums[0].is_empty() {
        return Err(CompilationFailure::Rejected(
            CompilationError::MultipleAlbums,
        ));
    }
    let album = most_common(&tracks.iter().map(|t| t.album.clone()).collect::<Vec<_>>());
    let credited: Vec<String> = tracks.iter().map(|track| track.credited_as()).collect();
    let current = most_common(&credited);
    let is_compilation = is_various_artists(&current, "");
    if compilation == is_compilation {
        return Err(CompilationFailure::Already(CompilationResult {
            album,
            album_artist: current,
            compilation,
            changed: Vec::new(),
            failed: Vec::new(),
        }));
    }

    let mut marked_artist: Option<String> = None;
    let album_artist = if compilation {
        VARIOUS_ARTISTS.to_string()
    } else {
        let (artist, marked) = restored_album_artist(&tracks, &album, marks).await?;
        marked_artist = marked;
        if artist.is_empty() {
            return Err(CompilationFailure::Rejected(CompilationError::NoArtist));
        }
        artist
    };

    let mut result = CompilationResult {
        album,
        album_artist: album_artist.clone(),
        compilation,
        changed: Vec::new(),
        failed: Vec::new(),
    };
    for track in &tracks {
        match retag_file(&track.full, &album_artist, compilation) {
            Ok(()) => result.changed.push(track.stored_path.clone()),
            Err(error) => {
                tracing::warn!(
                    file = %track.stored_path,
                    %error,
                    "could not retag as a compilation"
                );
                result.failed.push(FailedTrack {
                    file: track.stored_path.clone(),
                    error: error.chars().take(200).collect(),
                });
            }
        }
    }

    if result.changed.is_empty() {
        return Ok(result);
    }
    // Remembered only once a file actually changed.
    if compilation {
        marks
            .set(&current, &result.album, true, &album_artist)
            .await
            .map_err(store_error)?;
    } else if let Some(marked_artist) = &marked_artist {
        marks
            .remove(marked_artist, &result.album)
            .await
            .map_err(store_error)?;
    } else {
        // A compilation by its source: the next download of it must not be
        // marked as one again.
        marks
            .set(VARIOUS_ARTISTS, &result.album, false, &album_artist)
            .await
            .map_err(store_error)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_common_keeps_the_first_seen_on_a_tie() {
        let names = vec![
            "B".to_string(),
            "A".to_string(),
            "A".to_string(),
            "B".to_string(),
        ];
        assert_eq!(most_common(&names), "B");
        assert_eq!(most_common(&[]), "");
        assert_eq!(most_common(&["".to_string(), "".to_string()]), "");
    }

    #[test]
    fn a_track_credited_as_uses_the_tag_unless_it_lies_about_a_compilation() {
        let track = |album_artist: &str, compilation: bool| Track {
            stored_path: "s".to_string(),
            full: PathBuf::from("/x.mp3"),
            album: "Album".to_string(),
            album_artist: album_artist.to_string(),
            artists: vec!["First".to_string()],
            compilation,
        };
        // The tag stands when it isn't a bare "Various Artists".
        assert_eq!(track("Solo", false).credited_as(), "Solo");
        // "Various Artists" without the flag is really the first artist.
        assert_eq!(track(VARIOUS_ARTISTS, false).credited_as(), "First");
        assert_eq!(track(VARIOUS_ARTISTS, true).credited_as(), VARIOUS_ARTISTS);
        // A blank tag falls back to the first artist.
        assert_eq!(track("", false).credited_as(), "First");
    }

    #[tokio::test]
    async fn no_tracks_is_rejected() {
        let dir = std::env::temp_dir().join(format!("downtify-compilation-{}", std::process::id()));
        let db = downtify_db::Db::new(downtify_db::DatabaseSettings::sqlite_default(dir));
        let marks = CompilationMarks::new(db);
        let err = set_album_compilation(&[], true, &marks).await.unwrap_err();
        assert!(matches!(
            err,
            CompilationFailure::Rejected(CompilationError::NoTracks)
        ));
    }
}
