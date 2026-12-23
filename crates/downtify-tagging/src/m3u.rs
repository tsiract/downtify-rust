//! Build and write Jellyfin-compatible `.m3u` playlists (`CAP-05`).
//!
//! The Spotify/YouTube playlist flow gives us the playlist name and an ordered
//! list of tracks; the downloader gives us the final on-disk filename of every
//! track that succeeds. Combining the two produces an `EXTM3U` file that a
//! media server can pick up so the playlist appears as a single unit.
//!
//! Track paths are written **relative to the M3U file's own directory**, so the
//! same file works whether it is read from inside the Downtify container or
//! from another consumer that mounts the same library at a different root.
//!
//! Ports `downtify/playlists/m3u.py`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use downtify_core::paths::{
    EXTERNAL_LIBRARY_PREFIX, ResolvedLibraryRoots, SLSKD_LIBRARY_PREFIX, locate_library_file,
    path_relative_to_anchor, resolved,
};

/// Marks an M3U the user built in the Library, so it can be edited without
/// touching downloaded Spotify/YouTube playlists.
pub const MANUAL_M3U_MARKER: &str = "#EXTDOWNTIFY:manual";

/// A track row an M3U is built from (the `entry` dict `mine` reads).
#[derive(Debug, Clone, Default)]
pub struct M3uEntry {
    /// The library stored path (`Artist/Album/Title.mp3`, `slskd/…`, `ext/…`).
    pub filename: String,
    /// The track title, for the `#EXTINF` label.
    pub title: String,
    /// The artist, for the `#EXTINF` label.
    pub artist: String,
    /// The duration in whole seconds; `None` renders as `-1`.
    pub duration: Option<i64>,
}

/// Strip filesystem-unsafe characters from a playlist name. Unicode letters are
/// kept; runs of whitespace collapse and leading/trailing dots/spaces trim.
/// Falls back to `playlist` so a name is never empty.
pub fn sanitize_playlist_name(name: &str) -> String {
    if name.is_empty() {
        return "playlist".to_string();
    }
    let cleaned: String = name
        .chars()
        .filter(|c| !is_invalid_playlist_char(*c))
        .collect();
    let collapsed: String = {
        let mut out = String::new();
        let mut in_space = false;
        for c in collapsed_whitespace(&cleaned).chars() {
            if c.is_whitespace() {
                if !in_space {
                    out.push(' ');
                }
                in_space = true;
            } else {
                in_space = false;
                out.push(c);
            }
        }
        out
    };
    let trimmed = collapsed.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "playlist".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Read a playlist without modifying it. Prefers strict UTF-8 (with an optional
/// BOM); a legacy `.m3u` falls back to strict Windows-1252. `None` on a read
/// failure, undecodable text, or an embedded NUL.
pub fn read_m3u_text(m3u_path: &Path) -> Option<String> {
    let data = std::fs::read(m3u_path).ok()?;
    let text = decode_playlist(&data, m3u_path.extension().and_then(|e| e.to_str()));
    match text {
        Some(text) if !text.contains('\u{0}') => Some(text),
        _ => None,
    }
}

/// Whether `m3u_path` was written as a Library-created (manual) playlist.
pub fn is_manual_m3u(m3u_path: &Path) -> bool {
    match read_m3u_text(m3u_path) {
        None => false,
        Some(text) => text
            .lines()
            .take(12)
            .any(|line| line.trim() == MANUAL_M3U_MARKER),
    }
}

/// Every `.m3u` / `.m3u8` under `download_dir`, sorted by path.
pub fn iter_m3u_files(download_dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    collect_m3u(download_dir, &mut found);
    found.sort();
    found
}

/// The M3U whose stem matches `playlist_name` (case-insensitive).
pub fn find_m3u_for_name(download_dir: &Path, playlist_name: &str) -> Option<PathBuf> {
    let want = playlist_name.trim().to_lowercase();
    if want.is_empty() {
        return None;
    }
    iter_m3u_files(download_dir).into_iter().find(|path| {
        path.file_stem()
            .and_then(|s| s.to_str())
            .map(|stem| stem.to_lowercase() == want)
            .unwrap_or(false)
    })
}

/// Render the body of an `.m3u` file. Entries whose file does not exist are
/// skipped. Returns `(content, kept_count)`.
pub fn build_m3u_content(
    entries: &[M3uEntry],
    download_dir: &Path,
    m3u_dir: Option<&Path>,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> (String, usize) {
    let default_dir = download_dir.join("Playlists");
    let m3u_dir = m3u_dir.unwrap_or(&default_dir);
    let mut lines: Vec<String> = vec!["#EXTM3U".to_string()];
    let mut kept = 0;
    for entry in entries {
        let filename = entry.filename.trim();
        if filename.is_empty() {
            continue;
        }
        let Some(path) = locate_library_file(filename, download_dir, slskd_dir, extra_dirs) else {
            tracing::warn!(filename, "Skipping missing track in M3U");
            continue;
        };
        let title = collapse_newlines(&entry.title);
        let artist = collapse_newlines(&entry.artist);
        let duration = entry.duration.unwrap_or(-1);
        if !title.is_empty() || !artist.is_empty() {
            let label = join_non_empty(&[artist.as_str(), title.as_str()], " - ");
            lines.push(format!("#EXTINF:{duration},{label}"));
        }
        lines.push(path_relative_to_anchor(&path, m3u_dir));
        kept += 1;
    }
    (format!("{}\n", lines.join("\n")), kept)
}

/// The tracks listed in `m3u_path` as library stored paths, in file order.
/// Lines that don't resolve to an existing file under any root are skipped.
pub fn read_m3u_tracks(
    m3u_path: &Path,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> Vec<String> {
    read_m3u_tracks_with(m3u_path, download_dir, slskd_dir, extra_dirs, false)
}

/// As [`read_m3u_tracks`], but keeping lines that resolve inside the library
/// even when the file is missing.
pub fn read_m3u_tracks_with(
    m3u_path: &Path,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
    keep_missing: bool,
) -> Vec<String> {
    let resolver = LineResolver::new(m3u_path, download_dir, slskd_dir, extra_dirs);
    let Some(text) = read_m3u_text(m3u_path) else {
        return Vec::new();
    };
    let mut tracks: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((stored, resolved)) = resolver.resolve(line)
            && (keep_missing || resolved.is_file())
        {
            tracks.push(stored);
        }
    }
    tracks
}

/// `Artist - Title` from an `#EXTINF:<seconds>,<label>` line.
pub fn extinf_label(extinf: &str) -> String {
    let text = extinf.trim();
    if !text.starts_with("#EXTINF") {
        return String::new();
    }
    match text.split_once(',') {
        Some((_duration, label)) => label.trim().to_string(),
        None => String::new(),
    }
}

/// `(stored path, #EXTINF line or '')` for every track of `m3u_path` that is in
/// the library, present or not, in file order.
pub fn read_m3u_entries(
    m3u_path: &Path,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> Vec<(String, String)> {
    let resolver = LineResolver::new(m3u_path, download_dir, slskd_dir, extra_dirs);
    let Some(text) = read_m3u_text(m3u_path) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut extinf = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("#EXTINF") {
            extinf = line.to_string();
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((stored, _)) = resolver.resolve(line) {
            entries.push((stored, extinf.clone()));
        }
        extinf.clear();
    }
    entries
}

/// Take the tracks at `stored_paths` out of `m3u_path`, with their `#EXTINF`
/// lines. Every other line is kept as written. Returns how many lines went.
pub fn remove_m3u_tracks(
    m3u_path: &Path,
    stored_paths: &[String],
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> usize {
    let drop: HashSet<String> = stored_paths
        .iter()
        .map(|item| item.trim().replace('\\', "/"))
        .filter(|item| !item.is_empty())
        .collect();
    if drop.is_empty() {
        return 0;
    }
    let resolver = LineResolver::new(m3u_path, download_dir, slskd_dir, extra_dirs);
    let Some(text) = read_m3u_text(m3u_path) else {
        return 0;
    };
    let mut kept: Vec<String> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut removed = 0;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            pending.push(raw.to_string());
            continue;
        }
        match resolver.resolve(line) {
            Some((stored, _)) if drop.contains(&stored) => {
                kept.extend(
                    pending
                        .iter()
                        .filter(|p| !p.trim().starts_with("#EXTINF"))
                        .cloned(),
                );
                removed += 1;
            }
            _ => {
                kept.extend(pending.iter().cloned());
                kept.push(raw.to_string());
            }
        }
        pending.clear();
    }
    kept.extend(pending);
    if removed > 0
        && let Err(err) = write_playlist_text(m3u_path, &format!("{}\n", kept.join("\n")))
    {
        tracing::warn!(path = %m3u_path.display(), %err, "Could not rewrite M3U");
    }
    removed
}

/// Put the library file `stored_path` back into `m3u_path` as its `position`-th
/// track (at the end when the list is shorter), with its `#EXTINF` line.
/// `false` when the file isn't in the library.
pub fn insert_m3u_track(
    m3u_path: &Path,
    stored_path: &str,
    position: usize,
    extinf: &str,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> bool {
    let Some(full) = locate_library_file(stored_path, download_dir, slskd_dir, extra_dirs) else {
        return false;
    };
    let Some(text) = read_m3u_text(m3u_path) else {
        return false;
    };
    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    let m3u_dir = m3u_path.parent().unwrap_or(Path::new("."));
    let mut block: Vec<String> = Vec::new();
    if extinf.trim().starts_with("#EXTINF") {
        block.push(extinf.to_string());
    }
    block.push(path_relative_to_anchor(&full, m3u_dir));
    let mut at = lines.len();
    let mut seen = 0;
    let mut start: Option<usize> = None;
    for (index, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if line.starts_with("#EXTINF") {
            if start.is_none() {
                start = Some(index);
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if seen == position {
            at = start.unwrap_or(index);
            break;
        }
        seen += 1;
        start = None;
    }
    let rest = lines.split_off(at);
    lines.extend(block);
    lines.extend(rest);
    if let Err(err) = write_playlist_text(m3u_path, &format!("{}\n", lines.join("\n"))) {
        tracing::warn!(path = %m3u_path.display(), %err, "Could not rewrite M3U");
        return false;
    }
    true
}

/// Where [`write_m3u`] would put this playlist's M3U.
pub fn m3u_path_for(
    download_dir: &Path,
    playlist_name: &str,
    playlist_subdir: Option<&str>,
) -> PathBuf {
    let target_dir = match playlist_subdir {
        Some(subdir) => download_dir.join(subdir),
        None => download_dir.join("Playlists"),
    };
    target_dir.join(format!("{}.m3u", sanitize_playlist_name(playlist_name)))
}

/// Write `content` to `target` through a temporary file in the same folder and
/// a rename, so a reader never sees an empty or half-written playlist. UTF-8
/// without a BOM, LF line endings.
pub fn write_playlist_text(target: &Path, content: &str) -> std::io::Result<()> {
    let mut temporary = target.to_path_buf();
    let unique = format!(
        ".{}.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("playlist"),
        temp_suffix()
    );
    temporary.set_file_name(unique);
    std::fs::write(&temporary, content)?;
    if let Ok(meta) = std::fs::metadata(target) {
        let _ = std::fs::set_permissions(&temporary, meta.permissions());
    }
    std::fs::rename(&temporary, target).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// Write an M3U for `playlist_name`. Returns `(path, kept)`; `path` is `None`
/// and `kept` is `0` when no track survived the existence check.
#[allow(clippy::too_many_arguments)]
pub fn write_m3u(
    download_dir: &Path,
    playlist_name: &str,
    entries: &[M3uEntry],
    playlist_subdir: Option<&str>,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
    manual: bool,
    allow_empty: bool,
) -> std::io::Result<(Option<PathBuf>, usize)> {
    let target = m3u_path_for(download_dir, playlist_name, playlist_subdir);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let target_dir = target.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let (mut content, kept) = build_m3u_content(
        entries,
        download_dir,
        Some(&target_dir),
        slskd_dir,
        extra_dirs,
    );
    if manual {
        let mut lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();
        let already = lines.iter().take(4).any(|l| l == MANUAL_M3U_MARKER);
        if lines.first().map(String::as_str) == Some("#EXTM3U") && !already {
            lines.insert(1, MANUAL_M3U_MARKER.to_string());
            content = format!("{}\n", lines.join("\n"));
        }
    }
    if kept == 0 && !allow_empty {
        tracing::warn!(playlist_name, "Refusing to write empty M3U");
        return Ok((None, 0));
    }
    write_playlist_text(&target, &content)?;
    tracing::info!(path = %target.display(), kept, "Wrote M3U");
    Ok((Some(target), kept))
}

/// A `line -> (stored path, resolved path)` resolver for an M3U's track lines,
/// `None` for a line outside the library.
struct LineResolver {
    m3u_dir: PathBuf,
    roots: ResolvedLibraryRoots,
}

impl LineResolver {
    fn new(
        m3u_path: &Path,
        download_dir: &Path,
        slskd_dir: Option<&Path>,
        extra_dirs: &[PathBuf],
    ) -> Self {
        let m3u_dir = resolved(m3u_path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        LineResolver {
            m3u_dir,
            roots: ResolvedLibraryRoots::from_dirs(download_dir, slskd_dir, extra_dirs),
        }
    }

    fn resolve(&self, line: &str) -> Option<(String, PathBuf)> {
        let resolved = resolved(&self.m3u_dir.join(line));
        let stored = self.stored_path(&resolved)?;
        Some((stored, resolved))
    }

    /// The stored library key for an already-resolved path, or `None` when it
    /// lies outside every root (no `..` fallback, unlike `stored_for`).
    fn stored_path(&self, file: &Path) -> Option<String> {
        if let Ok(rel) = file.strip_prefix(&self.roots.download) {
            return Some(posix(rel));
        }
        if let Some(slskd) = &self.roots.slskd
            && let Ok(rel) = file.strip_prefix(slskd)
        {
            return Some(format!("{SLSKD_LIBRARY_PREFIX}{}", posix(rel)));
        }
        for (root, folder_id) in &self.roots.extras {
            if let Ok(rel) = file.strip_prefix(root) {
                return Some(format!(
                    "{EXTERNAL_LIBRARY_PREFIX}{folder_id}/{}",
                    posix(rel)
                ));
            }
        }
        None
    }
}

fn posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Whether a character is illegal in an M3U/playlist file name.
fn is_invalid_playlist_char(c: char) -> bool {
    matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 0x20
}

fn collapsed_whitespace(text: &str) -> String {
    text.to_string()
}

/// Replace runs of CR/LF with a space, then trim (the `#EXTINF` label rule).
fn collapse_newlines(text: &str) -> String {
    let mut out = String::new();
    let mut in_break = false;
    for c in text.chars() {
        if c == '\r' || c == '\n' {
            if !in_break {
                out.push(' ');
            }
            in_break = true;
        } else {
            in_break = false;
            out.push(c);
        }
    }
    out.trim().to_string()
}

fn join_non_empty(parts: &[&str], sep: &str) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(sep)
}

/// Recursive, non-symlink-following walk collecting `.m3u`/`.m3u8` files.
fn collect_m3u(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_m3u(&path, out);
        } else if file_type.is_file() && has_m3u_extension(&path) {
            out.push(path);
        }
    }
}

fn has_m3u_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_lowercase();
            lower == "m3u" || lower == "m3u8"
        })
        .unwrap_or(false)
}

/// Decode playlist bytes: strict UTF-8 (optional BOM) first; a legacy `.m3u`
/// falls back to strict Windows-1252.
fn decode_playlist(data: &[u8], extension: Option<&str>) -> Option<String> {
    if let Ok(text) = std::str::from_utf8(data) {
        return Some(text.strip_prefix('\u{feff}').unwrap_or(text).to_string());
    }
    if !extension
        .map(|e| e.eq_ignore_ascii_case("m3u"))
        .unwrap_or(false)
    {
        return None;
    }
    decode_cp1252(data)
}

/// Strict Windows-1252: bytes 0x80–0x9F use the C1 table; the five undefined
/// positions are rejected.
fn decode_cp1252(data: &[u8]) -> Option<String> {
    let mut out = String::with_capacity(data.len());
    for &byte in data {
        if (0x80..=0x9f).contains(&byte) {
            out.push(CP1252_HIGH[(byte - 0x80) as usize]?);
        } else {
            out.push(byte as char);
        }
    }
    Some(out)
}

/// The 0x80–0x9F Windows-1252 mapping; `None` where the position is undefined.
const CP1252_HIGH: [Option<char>; 32] = [
    Some('\u{20ac}'),
    None,
    Some('\u{201a}'),
    Some('\u{0192}'),
    Some('\u{201e}'),
    Some('\u{2026}'),
    Some('\u{2020}'),
    Some('\u{2021}'),
    Some('\u{02c6}'),
    Some('\u{2030}'),
    Some('\u{0160}'),
    Some('\u{2039}'),
    Some('\u{0152}'),
    None,
    Some('\u{017d}'),
    None,
    None,
    Some('\u{2018}'),
    Some('\u{2019}'),
    Some('\u{201c}'),
    Some('\u{201d}'),
    Some('\u{2022}'),
    Some('\u{2013}'),
    Some('\u{2014}'),
    Some('\u{02dc}'),
    Some('\u{2122}'),
    Some('\u{0161}'),
    Some('\u{203a}'),
    Some('\u{0153}'),
    None,
    Some('\u{017e}'),
    Some('\u{0178}'),
];

/// A short unique suffix for a temporary file name (no `uuid` dependency).
fn temp_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_playlist_name_drops_unsafe_chars() {
        assert_eq!(sanitize_playlist_name("My/Playlist"), "MyPlaylist");
        assert_eq!(sanitize_playlist_name("  Sólrún  "), "Sólrún");
        assert_eq!(sanitize_playlist_name("..."), "playlist");
        assert_eq!(sanitize_playlist_name(""), "playlist");
    }

    #[test]
    fn extinf_label_extracts_the_label() {
        assert_eq!(extinf_label("#EXTINF:180,Artist - Title"), "Artist - Title");
        assert_eq!(extinf_label("#EXTM3U"), "");
        assert_eq!(extinf_label("#EXTINF:180"), "");
    }

    #[test]
    fn build_content_skips_missing_tracks() {
        let dir = std::env::temp_dir().join(format!("downtify-m3u-{}", temp_suffix()));
        std::fs::create_dir_all(dir.join("Playlists")).unwrap();
        std::fs::write(dir.join("a.mp3"), b"x").unwrap();
        let entries = vec![
            M3uEntry {
                filename: "a.mp3".to_string(),
                artist: "Artist".to_string(),
                title: "Title".to_string(),
                duration: Some(180),
            },
            M3uEntry {
                filename: "missing.mp3".to_string(),
                ..Default::default()
            },
        ];
        let (content, kept) = build_m3u_content(&entries, &dir, None, None, &[]);
        assert_eq!(kept, 1);
        assert!(content.starts_with("#EXTM3U\n"));
        assert!(content.contains("#EXTINF:180,Artist - Title"));
        assert!(content.contains("../a.mp3"));
        assert!(!content.contains("missing"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn write_m3u_round_trips_through_read() {
        let dir = std::env::temp_dir().join(format!("downtify-m3u-rw-{}", temp_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.mp3"), b"x").unwrap();
        std::fs::write(dir.join("b.mp3"), b"y").unwrap();
        let entries = vec![
            M3uEntry {
                filename: "a.mp3".to_string(),
                artist: "A".to_string(),
                title: "One".to_string(),
                duration: Some(1),
            },
            M3uEntry {
                filename: "b.mp3".to_string(),
                artist: "B".to_string(),
                title: "Two".to_string(),
                duration: Some(2),
            },
        ];
        let (path, kept) =
            write_m3u(&dir, "My List", &entries, None, None, &[], false, false).unwrap();
        assert_eq!(kept, 2);
        let path = path.unwrap();
        assert!(path.exists());
        let tracks = read_m3u_tracks(&path, &dir, None, &[]);
        assert_eq!(tracks, vec!["a.mp3".to_string(), "b.mp3".to_string()]);
        let entries_back = read_m3u_entries(&path, &dir, None, &[]);
        assert_eq!(entries_back.len(), 2);
        assert!(entries_back[0].1.contains("A - One"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn remove_then_insert_a_track() {
        let dir = std::env::temp_dir().join(format!("downtify-m3u-rm-{}", temp_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.mp3"), b"x").unwrap();
        std::fs::write(dir.join("b.mp3"), b"y").unwrap();
        let entries = vec![
            M3uEntry {
                filename: "a.mp3".to_string(),
                artist: "A".to_string(),
                title: "One".to_string(),
                duration: Some(1),
            },
            M3uEntry {
                filename: "b.mp3".to_string(),
                artist: "B".to_string(),
                title: "Two".to_string(),
                duration: Some(2),
            },
        ];
        let (path, _) = write_m3u(&dir, "List", &entries, None, None, &[], false, false).unwrap();
        let path = path.unwrap();
        let removed = remove_m3u_tracks(&path, &["a.mp3".to_string()], &dir, None, &[]);
        assert_eq!(removed, 1);
        assert_eq!(
            read_m3u_tracks(&path, &dir, None, &[]),
            vec!["b.mp3".to_string()]
        );
        assert!(insert_m3u_track(
            &path,
            "a.mp3",
            0,
            "#EXTINF:1,A - One",
            &dir,
            None,
            &[]
        ));
        let restored = read_m3u_tracks(&path, &dir, None, &[]);
        assert_eq!(restored, vec!["a.mp3".to_string(), "b.mp3".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn manual_marker_is_detected() {
        let dir = std::env::temp_dir().join(format!("downtify-m3u-manual-{}", temp_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.mp3"), b"x").unwrap();
        let entries = vec![M3uEntry {
            filename: "a.mp3".to_string(),
            artist: "A".to_string(),
            title: "One".to_string(),
            duration: Some(1),
        }];
        let (path, _) = write_m3u(&dir, "Manual", &entries, None, None, &[], true, false).unwrap();
        let path = path.unwrap();
        assert!(is_manual_m3u(&path));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cp1252_decodes_and_rejects_undefined_bytes() {
        assert_eq!(decode_cp1252(b"CAF\xc9").unwrap(), "CAFÉ");
        assert!(decode_cp1252(b"\x81").is_none());
    }
}
