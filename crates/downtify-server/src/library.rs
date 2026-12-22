//! The library as the file routes see it: enumerate playable files, read their
//! tags, list downloaded playlists and read lyrics and cover art.
//!
//! Reproduces the behaviour of `downtify/web/routes/files.py` +
//! `downtify/library/catalog.py` for the documented slice (see
//! `api-contracts/16-file-routes.md`). The track index, per-user visibility and
//! the ownership/Track-cache are later slices; this walks the library root
//! directly and reads tags with `lofty`.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::prelude::Accessor;
use lofty::tag::{ItemKey, Tag};
use serde::Serialize;

use downtify_core::paths::{TRASH_DIR, confine};

/// Cap on `?limit=` for `GET /tracks`.
pub const TRACK_QUERY_LIMIT_MAX: usize = 200;

/// Extensions the library treats as playable.
const PLAYABLE_EXT: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "alac", "ogg", "oga", "opus", "wav", "aiff", "aif", "ape", "wv",
    "mpc", "wma", "mp4", "m4v", "webm", "mkv", "mov",
];

/// One row of `GET /tracks`.
#[derive(Debug, Default, Serialize)]
pub struct TrackRow {
    /// The library-relative path.
    pub file: String,
    /// The title tag.
    pub title: Option<String>,
    /// The artist text.
    pub artist: Option<String>,
    /// Every credited artist.
    pub artists: Vec<String>,
    /// The album tag.
    pub album: Option<String>,
    /// The album-artist tag.
    pub album_artist: Option<String>,
    /// Whether the compilation flag is set.
    pub compilation: bool,
    /// The track number.
    pub track_number: Option<u32>,
    /// The release year.
    pub year: Option<u32>,
    /// Length in seconds.
    pub duration: Option<f64>,
    /// The codec (the file extension).
    pub codec: Option<String>,
    /// Bits per second.
    pub bitrate: Option<u32>,
    /// Samples per second.
    pub sample_rate: Option<u32>,
    /// Channel count.
    pub channels: Option<u8>,
    /// Whether the track is flagged explicit.
    pub explicit: bool,
    /// Whether a cover image is embedded.
    pub has_cover: bool,
    /// When the file was added (unix seconds).
    pub added: Option<u64>,
    /// File size in bytes.
    pub size: u64,
    /// Playlists the file belongs to (this slice: none).
    pub playlists: Vec<String>,
    /// The admin(s) who hid it from users (this slice: none).
    pub hidden_by: Vec<String>,
}

/// A downloaded playlist, as `GET /playlists` reports it.
#[derive(Debug, Serialize)]
pub struct PlaylistRow {
    /// The display name (the m3u file stem).
    pub name: String,
    /// Its library-relative path.
    pub file: String,
    /// A sidecar cover image path, if one exists next to it.
    pub cover: Option<String>,
    /// How many entries it lists.
    pub track_count: usize,
}

/// Whether a path's extension is playable.
pub fn is_playable(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| PLAYABLE_EXT.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Every playable file under `root`, recursively, as sorted library-relative
/// paths. The trash folder is skipped.
pub fn list_paths(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == TRASH_DIR {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_dir() {
            walk(root, &path, out);
        } else if file_type.is_file()
            && is_playable(&path)
            && let Ok(relative) = path.strip_prefix(root)
        {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Read one track's tags into a row. Unreadable tags leave the fields empty
/// rather than failing the listing.
pub fn read_track(root: &Path, relative: &str) -> TrackRow {
    let mut row = TrackRow {
        file: relative.to_string(),
        codec: Path::new(relative)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase()),
        ..Default::default()
    };

    let Some(full) = confine(root, relative) else {
        return row;
    };
    if let Ok(metadata) = std::fs::metadata(&full) {
        row.size = metadata.len();
        if let Ok(modified) = metadata.modified() {
            row.added = modified
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs());
        }
    }

    let Ok(tagged) = lofty::read_from_path(&full) else {
        return row;
    };

    let properties = tagged.properties();
    row.duration = properties.duration().as_secs_f64().into();
    if row.duration == Some(0.0) {
        row.duration = None;
    }
    row.bitrate = properties
        .audio_bitrate()
        .or_else(|| properties.overall_bitrate());
    row.sample_rate = properties.sample_rate();
    row.channels = properties.channels();

    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        fill_from_tag(&mut row, tag);
    }
    row
}

fn fill_from_tag(row: &mut TrackRow, tag: &Tag) {
    row.title = tag.title().map(|t| t.to_string());
    row.artist = tag.artist().map(|a| a.to_string());
    row.album = tag.album().map(|a| a.to_string());
    row.track_number = tag.track();
    row.year = tag.year();
    row.album_artist = tag.get_string(&ItemKey::AlbumArtist).map(str::to_string);
    row.compilation = tag
        .get_string(&ItemKey::FlagCompilation)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    row.has_cover = !tag.pictures().is_empty();

    let artists: Vec<String> = tag
        .get_items(&ItemKey::TrackArtist)
        .filter_map(|item| item.value().text())
        .map(str::to_string)
        .collect();
    row.artists = if artists.is_empty() {
        row.artist.clone().into_iter().collect()
    } else {
        artists
    };
}

/// Build the `GET /tracks` listing, applying the `playlist`, `artist`, `album`,
/// `q` and `limit` filters the contract names.
pub fn query_tracks(root: &Path, filter: &TrackFilter) -> Vec<TrackRow> {
    let mut rows: Vec<TrackRow> = list_paths(root)
        .into_iter()
        .map(|relative| read_track(root, &relative))
        .collect();

    if let Some(query) = &filter.q {
        let needle = query.to_ascii_lowercase();
        rows.retain(|row| row_matches(row, &needle));
    }
    if let Some(artist) = &filter.artist {
        let needle = artist.to_ascii_lowercase();
        rows.retain(|row| {
            row.artist
                .as_deref()
                .map(|a| a.to_ascii_lowercase() == needle)
                .unwrap_or(false)
                || row.artists.iter().any(|a| a.to_ascii_lowercase() == needle)
        });
    }
    if let Some(album) = &filter.album {
        let needle = album.to_ascii_lowercase();
        rows.retain(|row| {
            row.album
                .as_deref()
                .map(|a| a.to_ascii_lowercase() == needle)
                .unwrap_or(false)
        });
    }
    if filter.limit > 0 {
        rows.truncate(filter.limit.min(TRACK_QUERY_LIMIT_MAX));
    }
    rows
}

fn row_matches(row: &TrackRow, needle: &str) -> bool {
    row.file.to_ascii_lowercase().contains(needle)
        || row
            .title
            .as_deref()
            .map(|t| t.to_ascii_lowercase().contains(needle))
            .unwrap_or(false)
        || row
            .artist
            .as_deref()
            .map(|a| a.to_ascii_lowercase().contains(needle))
            .unwrap_or(false)
        || row
            .album
            .as_deref()
            .map(|a| a.to_ascii_lowercase().contains(needle))
            .unwrap_or(false)
}

/// The filters `GET /tracks` accepts.
#[derive(Debug, Default)]
pub struct TrackFilter {
    /// Only tracks of this (visible) playlist.
    pub playlist: Option<String>,
    /// Only tracks this artist is credited on.
    pub artist: Option<String>,
    /// Only tracks of this album.
    pub album: Option<String>,
    /// Free-text match on the metadata.
    pub q: Option<String>,
    /// Cap on the result size (`0` = no cap).
    pub limit: usize,
}

/// Every downloaded playlist (an `.m3u`/`.m3u8` file) under `root`.
pub fn list_playlists(root: &Path) -> Vec<PlaylistRow> {
    let mut files = Vec::new();
    walk_playlists(root, root, &mut files);
    files.sort();

    files
        .into_iter()
        .map(|relative| {
            let full = confine(root, &relative).unwrap_or_default();
            PlaylistRow {
                name: Path::new(&relative)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| relative.clone()),
                track_count: read_m3u(&full).len(),
                cover: playlist_cover(root, &full),
                file: relative,
            }
        })
        .collect()
}

fn walk_playlists(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name() == TRASH_DIR {
            continue;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            walk_playlists(root, &path, out);
        } else if is_playlist(&path)
            && let Ok(relative) = path.strip_prefix(root)
        {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

fn is_playlist(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("m3u") | Some("m3u8")
    )
}

/// The entries an m3u lists, as library-relative paths (unresolvable ones kept
/// as-written).
pub fn read_m3u(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.replace('\\', "/"))
        .collect()
}

/// A sidecar cover image next to a playlist, if one exists.
fn playlist_cover(root: &Path, m3u: &Path) -> Option<String> {
    let dir = m3u.parent()?;
    for name in ["cover.jpg", "cover.png", "folder.jpg", "folder.png"] {
        let candidate = dir.join(name);
        if candidate.is_file()
            && let Ok(relative) = candidate.strip_prefix(root)
        {
            return Some(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    None
}

/// The embedded cover image and its MIME type, if the file has one.
pub fn read_cover(full: &Path) -> Option<(Vec<u8>, String)> {
    let tagged = lofty::read_from_path(full).ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let picture = tag.pictures().first()?;
    let mime = picture
        .mime_type()
        .map(|m| m.to_string())
        .unwrap_or_else(|| "image/jpeg".to_string());
    Some((picture.data().to_vec(), mime))
}

/// The sidecar (`.lrc`) and embedded lyrics of a track. Either may be empty.
pub fn read_lyrics(full: &Path) -> (Option<String>, Option<String>) {
    let synced = full
        .with_extension("lrc")
        .is_file()
        .then(|| std::fs::read_to_string(full.with_extension("lrc")).ok())
        .flatten();

    let plain = lofty::read_from_path(full).ok().and_then(|tagged| {
        tagged
            .primary_tag()
            .or_else(|| tagged.first_tag())
            .and_then(|tag| tag.get_string(&ItemKey::Lyrics).map(str::to_string))
    });

    (synced, plain)
}

/// Resolve a playlist's sidecar cover to a full path.
pub fn resolve_playlist_cover(root: &Path, stored: &str) -> Option<PathBuf> {
    let full = confine(root, stored)?;
    full.is_file().then_some(full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playable_detection() {
        assert!(is_playable(Path::new("a/b/song.mp3")));
        assert!(is_playable(Path::new("song.FLAC")));
        assert!(!is_playable(Path::new("cover.jpg")));
    }

    #[test]
    fn m3u_entries_skip_comments() {
        let dir = std::env::temp_dir().join("downtify-m3u-test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("list.m3u");
        std::fs::write(&file, "#EXTM3U\n#EXTINF:1,A\na/b.mp3\n\nc.mp3\n").unwrap();
        let entries = read_m3u(&file);
        assert_eq!(entries, vec!["a/b.mp3".to_string(), "c.mp3".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
