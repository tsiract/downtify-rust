//! The library listing context: where the library lives and how a stored key
//! resolves to a file (`CAP-06`).
//!
//! Holds the download / slskd / extra roots, the resolved-roots cache and the
//! admin-hidden sets, and walks the trees to produce the playable
//! `(stored key, resolved path)` pairs and the `/tracks` rows the UI reads.
//! Ports the stateful half of `downtify/library/catalog.py` — everything but
//! the RAM snapshot cache, which the serving step (`RG-STEP-07`) adds.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use downtify_core::paths::{
    ResolvedLibraryRoots, TRASH_DIR, extra_dir_id, library_stored_path, locate_library_file,
    resolved,
};
use downtify_sources::song::Song;

use crate::catalog::{
    AlbumRow, ArtistRow, Entry, HomeSummary, VideoCounts, albums_index, artists_index,
    home_summary, song_key,
};
use crate::external::{extra_dirs_from_settings, fold_library_entries};
use crate::metadata::library_entry_for_file;
use crate::metadata_cache::LibraryMetadataCache;
use crate::track_index::TrackIndex;
use crate::visibility::HiddenRules;

/// The audio extensions the library serves.
pub const AUDIO_EXTENSIONS: [&str; 7] = [".mp3", ".m4a", ".flac", ".ogg", ".wav", ".aac", ".opus"];
/// The image extensions a cover may be saved with.
pub const IMAGE_EXTENSIONS: [&str; 4] = [".jpg", ".jpeg", ".png", ".webp"];
/// The video extensions a saved music video uses.
pub const VIDEO_EXTENSIONS: [&str; 3] = [".mp4", ".mkv", ".webm"];
/// Top-level folder podcast episodes live under; excluded from the scan.
pub const PODCASTS_DIRNAME: &str = "Podcasts";
/// Marker in the name of the working copy a library upgrade writes.
pub const UPGRADE_STAGING_MARKER: &str = ".downtify-upgrade";
/// Cap on the songs one `POST /api/library/lookup` may match.
pub const LOOKUP_SONG_MAX: usize = 200;

/// Where the library lives and what to exclude from the listing.
#[derive(Clone)]
pub struct LibraryContext {
    /// The main music folder.
    pub download_dir: PathBuf,
    /// The slskd source folder, when configured.
    pub slskd_dir: Option<PathBuf>,
    /// Extra (already-on-disk) library folders, in settings order.
    pub extra_dirs: Vec<PathBuf>,
    /// The folder id of the primary extra folder, or empty.
    pub primary_extra_id: String,
    /// Stored paths hidden from non-admins.
    pub hidden_files: HashSet<String>,
    /// Resolved paths hidden from non-admins.
    pub hidden_resolved: HashSet<String>,
    /// The Spotify track id → path index, when available.
    pub track_index: Option<TrackIndex>,
    /// The metadata cache, when available.
    pub metadata_cache: Option<LibraryMetadataCache>,
}

impl LibraryContext {
    /// A minimal context over just the download folder.
    pub fn new(download_dir: impl Into<PathBuf>) -> Self {
        LibraryContext {
            download_dir: download_dir.into(),
            slskd_dir: None,
            extra_dirs: Vec::new(),
            primary_extra_id: String::new(),
            hidden_files: HashSet::new(),
            hidden_resolved: HashSet::new(),
            track_index: None,
            metadata_cache: None,
        }
    }
}

/// Build a context from the settings map, resolving the slskd and extra roots.
pub fn library_context_from_state(
    download_dir: PathBuf,
    settings: &Map<String, Value>,
    track_index: Option<TrackIndex>,
    metadata_cache: Option<LibraryMetadataCache>,
    hidden_files: HashSet<String>,
    hidden_resolved: HashSet<String>,
) -> LibraryContext {
    let slskd_dir = settings
        .get("slskd")
        .and_then(Value::as_object)
        .and_then(|block| block.get("source_dir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|source| !source.is_empty())
        .map(PathBuf::from);
    let extra_dirs = extra_dirs_from_settings(settings, &download_dir, slskd_dir.as_deref());
    let primary = settings
        .get("external_library")
        .and_then(Value::as_object)
        .and_then(|block| block.get("primary_folder"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let primary_extra_id = extra_dirs
        .iter()
        .find(|root| root.to_string_lossy() == primary)
        .map(|root| extra_dir_id(root))
        .unwrap_or_default();
    LibraryContext {
        download_dir,
        slskd_dir,
        extra_dirs,
        primary_extra_id,
        hidden_files,
        hidden_resolved,
        track_index,
        metadata_cache,
    }
}

/// Normalize a stored path the way the catalog does.
fn norm_path(stored: &str) -> String {
    stored.trim().replace('\\', "/")
}

/// Whether a file name carries the upgrade staging marker.
fn is_staged(file_name: &str) -> bool {
    file_name.contains(UPGRADE_STAGING_MARKER)
}

/// Lower-cased extension of a path (with the dot), or `""`.
pub fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default()
}

fn has_ext(path: &Path, extensions: &[&str]) -> bool {
    let ext = ext_lower(path);
    extensions.contains(&ext.as_str())
}

/// Whether `path` is a playable audio file.
fn is_audio(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_staged)
    {
        return false;
    }
    path.is_file() && has_ext(path, &AUDIO_EXTENSIONS)
}

/// Whether `path` is a sidecar image.
fn is_image(path: &Path) -> bool {
    path.is_file() && has_ext(path, &IMAGE_EXTENSIONS)
}

/// Whether `path` is a saved music video.
fn is_video(path: &Path) -> bool {
    path.is_file() && has_ext(path, &VIDEO_EXTENSIONS)
}

/// Whether a resolved path sits under the podcasts folder.
fn under_podcasts(file: &Path, download_dir: &Path) -> bool {
    file.starts_with(resolved(&download_dir.join(PODCASTS_DIRNAME)))
}

/// Resolve a stored path if it points to a file the `accept` test allows.
fn resolve_within_library(
    stored: &str,
    ctx: &LibraryContext,
    accept: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let text = norm_path(stored);
    if ctx.hidden_files.contains(&text) {
        return None;
    }
    if text.is_empty() || text.starts_with('/') || text.contains('\0') {
        return None;
    }
    // Files in the library trash must not be served as normal media.
    if text.split('/').any(|part| part == TRASH_DIR) {
        return None;
    }

    let candidate = locate_library_file(
        &text,
        &ctx.download_dir,
        ctx.slskd_dir.as_deref(),
        &ctx.extra_dirs,
    )?;
    if !accept(&candidate) {
        return None;
    }
    if candidate.components().any(|c| c.as_os_str() == TRASH_DIR)
        || ctx
            .hidden_resolved
            .contains(&resolved(&candidate).to_string_lossy().to_string())
    {
        return None;
    }

    let mut allowed_roots = vec![resolved(&ctx.download_dir)];
    if let Some(slskd) = &ctx.slskd_dir {
        let slskd = resolved(slskd);
        if !allowed_roots.contains(&slskd) {
            allowed_roots.push(slskd);
        }
    }
    for extra in &ctx.extra_dirs {
        let extra = resolved(extra);
        if !allowed_roots.contains(&extra) {
            allowed_roots.push(extra);
        }
    }
    if allowed_roots.iter().any(|root| candidate.starts_with(root)) {
        Some(candidate)
    } else {
        None
    }
}

/// Resolve a stored path if it points to an allowed audio file.
pub fn resolve_library_file(stored: &str, ctx: &LibraryContext) -> Option<PathBuf> {
    resolve_within_library(stored, ctx, is_audio)
}

/// Resolve a stored path if it points to a saved music video.
pub fn resolve_library_video(stored: &str, ctx: &LibraryContext) -> Option<PathBuf> {
    resolve_within_library(stored, ctx, is_video)
}

/// Resolve a stored path if it points to a cover image in the library.
pub fn resolve_library_image(stored: &str, ctx: &LibraryContext) -> Option<PathBuf> {
    resolve_within_library(stored, ctx, is_image)
}

/// Register one audio file into the resolved-key map.
fn register_path(
    file_path: &Path,
    ctx: &LibraryContext,
    by_resolved: &mut HashMap<String, String>,
    roots: &ResolvedLibraryRoots,
) {
    if file_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_staged)
    {
        return;
    }
    if file_path.components().any(|c| c.as_os_str() == TRASH_DIR) {
        return;
    }
    if !has_ext(file_path, &AUDIO_EXTENSIONS) {
        return;
    }
    let resolved_path = resolved(file_path);
    if under_podcasts(&resolved_path, &ctx.download_dir) {
        return;
    }
    let resolved_key = resolved_path.to_string_lossy().to_string();
    if ctx.hidden_resolved.contains(&resolved_key)
        || ctx.hidden_files.contains(&roots.stored_for(&resolved_path))
    {
        return;
    }
    by_resolved
        .entry(resolved_key)
        .or_insert_with(|| roots.stored_for(&resolved_path));
}

/// Every audio file under `root`, pruning the trash (and, at the top, podcasts).
fn walk_audio_files(root: &Path, prune_podcasts: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if !root.is_dir() {
        return out;
    }
    let mut stack = vec![(root.to_path_buf(), true)];
    while let Some((dir, is_root)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            let file_type = entry.file_type().ok();
            if file_type.as_ref().is_some_and(|t| t.is_dir()) {
                if name == TRASH_DIR {
                    continue;
                }
                if prune_podcasts && is_root && name == PODCASTS_DIRNAME {
                    continue;
                }
                stack.push((path, false));
                continue;
            }
            if is_staged(&name) || !has_ext(&path, &AUDIO_EXTENSIONS) {
                continue;
            }
            out.push(path);
        }
    }
    out
}

/// Scan disk for playable `(stored key, resolved path)` pairs.
async fn scan_library_path_pairs(ctx: &LibraryContext) -> Vec<(String, String)> {
    let mut by_resolved: HashMap<String, String> = HashMap::new();
    let roots = ResolvedLibraryRoots::from_dirs(
        &ctx.download_dir,
        ctx.slskd_dir.as_deref(),
        &ctx.extra_dirs,
    );

    for path in walk_audio_files(&ctx.download_dir, true) {
        register_path(&path, ctx, &mut by_resolved, &roots);
    }

    if let Some(slskd) = &ctx.slskd_dir
        && roots.slskd.as_deref() != Some(roots.download.as_path())
        && roots.slskd.is_some()
    {
        for path in walk_audio_files(slskd, false) {
            register_path(&path, ctx, &mut by_resolved, &roots);
        }
    }

    for (extra_resolved, _folder_id) in &roots.extras {
        if *extra_resolved == roots.download {
            continue;
        }
        if roots.slskd.as_ref() == Some(extra_resolved) {
            continue;
        }
        for path in walk_audio_files(extra_resolved, false) {
            register_path(&path, ctx, &mut by_resolved, &roots);
        }
    }

    if let Some(index) = &ctx.track_index
        && let Ok(stored_paths) = index.list_filenames().await
    {
        for stored in stored_paths {
            if let Some(full) = resolve_library_file(&stored, ctx) {
                let stored_key = library_stored_path(
                    &full,
                    &ctx.download_dir,
                    ctx.slskd_dir.as_deref(),
                    &ctx.extra_dirs,
                );
                by_resolved.insert(resolved(&full).to_string_lossy().to_string(), stored_key);
            }
        }
    }

    let mut pairs: Vec<(String, String)> = by_resolved
        .into_iter()
        .map(|(resolved_path, stored)| (stored, resolved_path))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

/// Playable library entries as `(stored key, resolved path)`.
pub async fn list_library_path_pairs(ctx: &LibraryContext) -> Vec<(String, String)> {
    scan_library_path_pairs(ctx).await
}

/// All playable library keys (downloads, slskd, extra folders).
pub async fn list_library_paths(ctx: &LibraryContext) -> Vec<String> {
    list_library_path_pairs(ctx)
        .await
        .into_iter()
        .map(|(stored, _resolved)| stored)
        .collect()
}

/// Read one `/tracks` row per pair, from the cache when available.
async fn entries_for_pairs(ctx: &LibraryContext, pairs: &[(String, PathBuf)]) -> Vec<Entry> {
    match &ctx.metadata_cache {
        Some(cache) => cache.get_entries_batch(pairs).await.unwrap_or_default(),
        None => pairs
            .iter()
            .map(|(stored, full)| library_entry_for_file(stored, full))
            .collect(),
    }
}

/// Keep only the rows a request may see: not hidden, and (when narrowed by
/// content key) owned by the caller.
fn filter_entries(
    entries: Vec<Entry>,
    allowed_keys: Option<&HashSet<String>>,
    hidden_files: &HashSet<String>,
) -> Vec<Entry> {
    let mut rows = entries;
    if !hidden_files.is_empty() {
        rows.retain(|entry| !hidden_files.contains(&entry.file));
    }
    if let Some(allowed) = allowed_keys {
        rows.retain(|entry| allowed.contains(&crate::catalog::entry_content_key(entry)));
    }
    rows
}

/// Playable library rows with title/artist from embedded tags.
///
/// `fold_extra` (the default for UI routes) drops extra-folder duplicates and
/// remaps artist names; a sync pass turns it off so it can log those skips
/// itself — an unfolded listing is returned as read, without narrowing.
/// `allowed_keys` keeps only rows whose content key is in it (a non-admin's
/// library).
pub async fn list_library_entries(
    ctx: &LibraryContext,
    fold_extra: bool,
    allowed_keys: Option<&HashSet<String>>,
) -> Vec<Entry> {
    let path_rows = list_library_path_pairs(ctx).await;
    let pairs: Vec<(String, PathBuf)> = path_rows
        .iter()
        .map(|(stored, resolved_path)| (stored.clone(), PathBuf::from(resolved_path)))
        .collect();
    let entries = entries_for_pairs(ctx, &pairs).await;
    if !fold_extra {
        return entries;
    }
    let folded = fold_library_entries(entries, &ctx.primary_extra_id);
    filter_entries(folded, allowed_keys, &ctx.hidden_files)
}

/// The last listing a UI request sees: folded and narrowed by `allowed_keys`.
pub async fn listing_for_request(
    ctx: &LibraryContext,
    allowed_keys: Option<&HashSet<String>>,
) -> Vec<Entry> {
    list_library_entries(ctx, true, allowed_keys).await
}

/// `POST /api/library/lookup`: the rows matching already-downloaded songs,
/// first match per song, in listing order.
pub async fn lookup_library_songs(
    ctx: &LibraryContext,
    songs: &[Song],
    allowed_keys: Option<&HashSet<String>>,
) -> Vec<Entry> {
    let entries = listing_for_request(ctx, allowed_keys).await;
    match_library_songs(&entries, songs)
}

/// Albums for the Library grid, read from the listing.
pub async fn library_album_index(
    ctx: &LibraryContext,
    allowed_keys: Option<&HashSet<String>>,
    hidden: Option<&HiddenRules>,
) -> Vec<AlbumRow> {
    let entries = listing_for_request(ctx, allowed_keys).await;
    albums_index(&entries, hidden)
}

/// Artists for the Library grid and Discover, read from the listing.
/// `liked_paths` is the set of liked stored paths.
pub async fn library_artist_index(
    ctx: &LibraryContext,
    liked_paths: Option<&HashSet<String>>,
    allowed_keys: Option<&HashSet<String>>,
    hidden: Option<&HiddenRules>,
) -> Vec<ArtistRow> {
    let entries = listing_for_request(ctx, allowed_keys).await;
    let liked = liked_paths.cloned().unwrap_or_default();
    artists_index(&entries, &liked, hidden)
}

/// Counts and a short recent-album shelf for the Home page. `music_videos`
/// is the video counts of the songs this request may see.
pub async fn library_home_summary(
    ctx: &LibraryContext,
    recent_albums: usize,
    allowed_keys: Option<&HashSet<String>>,
    music_videos: VideoCounts,
) -> HomeSummary {
    let entries = listing_for_request(ctx, allowed_keys).await;
    home_summary(&entries, recent_albums, music_videos)
}

/// The loose lookup keys of the songs to match, in order, deduplicated and
/// capped at [`LOOKUP_SONG_MAX`].
fn song_lookup_keys(songs: &[Song]) -> Vec<String> {
    let mut wanted: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for song in songs.iter().take(LOOKUP_SONG_MAX) {
        let artist = if song.artist.trim().is_empty() {
            song.artists.first().map(|name| name.trim()).unwrap_or("")
        } else {
            song.artist.trim()
        };
        let title = song.name.trim();
        let key = song_key(artist, title);
        if key == "|" || !seen.insert(key.clone()) {
            continue;
        }
        wanted.push(key);
    }
    wanted
}

/// The listing rows matching the songs, first match per song wins.
fn match_library_songs(entries: &[Entry], songs: &[Song]) -> Vec<Entry> {
    let wanted = song_lookup_keys(songs);
    if wanted.is_empty() {
        return Vec::new();
    }
    let pending: HashSet<&str> = wanted.iter().map(String::as_str).collect();
    let mut found: Vec<Entry> = Vec::new();
    let mut found_keys: HashSet<String> = HashSet::new();
    for entry in entries {
        let key = song_key(&entry.artist, &entry.title);
        if !pending.contains(key.as_str()) || !found_keys.insert(key) {
            continue;
        }
        found.push(entry.clone());
        if found_keys.len() == pending.len() {
            break;
        }
    }
    found
}

/// `/tracks` rows for an explicit list of library keys, in that order.
pub async fn list_entries_for_stored_paths(
    ctx: &LibraryContext,
    stored_paths: &[String],
) -> Vec<Entry> {
    let mut pairs: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for stored in stored_paths {
        let name = norm_path(stored);
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        if let Some(full) = resolve_library_file(&name, ctx) {
            pairs.push((name, full));
        }
    }
    match &ctx.metadata_cache {
        Some(cache) => {
            let rows = cache.get_entries_batch(&pairs).await.unwrap_or_default();
            let by_file: HashMap<String, Entry> = rows
                .into_iter()
                .map(|row| (row.file.clone(), row))
                .collect();
            pairs
                .iter()
                .filter_map(|(name, _)| by_file.get(name).cloned())
                .collect()
        }
        None => pairs
            .iter()
            .map(|(stored, full)| library_entry_for_file(stored, full))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-ctx-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_audio(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_stored_path_outside_the_roots_is_refused() {
        let temp = TempDir::new("confine");
        let ctx = LibraryContext::new(&temp.0);
        write_audio(&temp.0.join("Coldplay/Yellow.mp3"), b"x");
        assert!(resolve_library_file("Coldplay/Yellow.mp3", &ctx).is_some());
        // Traversal out of the library never resolves.
        assert!(resolve_library_file("../etc/passwd", &ctx).is_none());
        assert!(resolve_library_file(".downtify-trash/x.mp3", &ctx).is_none());
    }

    #[test]
    fn staging_and_podcast_files_never_join_the_listing() {
        let temp = TempDir::new("walk");
        write_audio(&temp.0.join("Coldplay/Yellow.mp3"), b"x");
        write_audio(&temp.0.join("Coldplay/.downtify-upgrade-Yellow.mp3"), b"x");
        write_audio(&temp.0.join("Podcasts/episode.mp3"), b"x");
        write_audio(&temp.0.join(".downtify-trash/gone.mp3"), b"x");
        let walked = walk_audio_files(&temp.0, true);
        let names: Vec<String> = walked
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["Yellow.mp3".to_string()]);
    }

    #[tokio::test]
    async fn the_listing_pairs_resolve_to_forward_slash_keys() {
        let temp = TempDir::new("pairs");
        let ctx = LibraryContext::new(&temp.0);
        write_audio(&temp.0.join("Coldplay/Parachutes/Yellow.mp3"), b"data");
        let pairs = list_library_path_pairs(&ctx).await;
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "Coldplay/Parachutes/Yellow.mp3");
        assert!(Path::new(&pairs[0].1).is_file());
    }

    #[test]
    fn a_lookup_matches_downloaded_songs_by_loose_key() {
        let rows = vec![
            Entry {
                title: "Yellow".into(),
                artist: "Coldplay".into(),
                file: "Coldplay/Yellow.mp3".into(),
                ..Default::default()
            },
            Entry {
                title: "Clocks".into(),
                artist: "Coldplay".into(),
                file: "Coldplay/Clocks.mp3".into(),
                ..Default::default()
            },
        ];
        let songs = vec![
            Song {
                name: "Yellow (Remastered)".into(),
                artist: "Coldplay".into(),
                ..Default::default()
            },
            Song {
                name: "Nope".into(),
                artist: "Nobody".into(),
                ..Default::default()
            },
        ];
        let found = match_library_songs(&rows, &songs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Yellow");
        // A song with no artist falls back to its first credited artist.
        let fallback = vec![Song {
            name: "Clocks".into(),
            artists: vec!["Coldplay".into()],
            ..Default::default()
        }];
        assert_eq!(match_library_songs(&rows, &fallback).len(), 1);
    }

    #[test]
    fn the_context_reads_slskd_and_extra_roots_from_settings() {
        let temp = TempDir::new("state");
        let settings = serde_json::json!({
            "slskd": {"source_dir": "/slskd"},
            "external_library": {"folders": ["/extra/music"], "primary_folder": "/extra/music"}
        });
        let map = settings.as_object().unwrap().clone();
        let ctx = library_context_from_state(
            temp.0.clone(),
            &map,
            None,
            None,
            Default::default(),
            Default::default(),
        );
        assert_eq!(ctx.slskd_dir.as_deref(), Some(Path::new("/slskd")));
        assert_eq!(ctx.extra_dirs, vec![PathBuf::from("/extra/music")]);
        assert_eq!(
            ctx.primary_extra_id,
            extra_dir_id(Path::new("/extra/music"))
        );
    }
}
