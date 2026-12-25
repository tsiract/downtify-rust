//! Detect library file moves and refresh the paths that point at them
//! (`CAP-06`, `RULE-21`).
//!
//! A file whose *content key* (name + size) is unchanged keeps its identity
//! across a folder move, so a move only needs the stored paths refreshed — the
//! track index and the playlists point at the new location, no duplicate row.
//! Ports `downtify/library/reconcile.py`: the disk content index, the path
//! refresh (track index + playlist catalog), the prune/backfill pass, the
//! playlist-refresh gate and the M3U rewrite, plus `remap_moved` for the liked
//! files (`downtify/playlists/likes.py`). The Navidrome half of
//! `refresh_playlists_after_moves` is not ported — no Navidrome client exists
//! here yet — and the watch-record refresh (`monitor_db`) is left to the
//! caller, which owns the monitor store.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use downtify_core::paths::{library_stored_path, locate_library_file};
use downtify_db::store::LikedTracks;
use downtify_db::store::playlists::Playlists;
use downtify_tagging::m3u::{self, M3uEntry};
use serde_json::{Map, Value};

use crate::cache_keys::file_content_key;
use crate::error::Result;
use crate::library_context::{AUDIO_EXTENSIONS, LibraryContext, PODCASTS_DIRNAME};
use crate::metadata::library_entry_for_file;
use crate::track_index::TrackIndex;

/// What a reconcile pass changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileOutcome {
    /// How many stored paths moved to a new location.
    pub paths_updated: usize,
    /// The playlists whose paths changed.
    pub affected_playlists: BTreeSet<String>,
    /// The tracks whose index row moved, `(spotify_track_id, new_path)`, for
    /// the caller to point the monitor's watch rows at the new path.
    pub moved: Vec<(String, String)>,
}

/// `settings.get(key, default) is not False`.
fn flag(settings: &Map<String, Value>, key: &str, default: bool) -> bool {
    match settings.get(key) {
        Some(value) => *value != Value::Bool(false),
        None => default,
    }
}

/// `(generate_m3u, sync_navidrome)` from the current settings
/// (`reconcile.py:playlist_refresh_enabled`).
///
/// No Navidrome client is ported yet, so the Navidrome half of the Python gate
/// (`sync_navidrome and _effective_navidrome_settings(settings).enabled`) has no
/// Rust home and stays off; only the M3U half can ever be on.
pub fn playlist_refresh_enabled(settings: &Map<String, Value>) -> (bool, bool) {
    let generate_m3u = flag(settings, "generate_m3u", true);
    (generate_m3u, false)
}

/// Every file under `root` (the Python `rglob('*')` walk).
fn walk_files(root: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => out.push(path),
                _ => {}
            }
        }
    }
    out
}

/// Scan the library trees: `content_key` → current stored relative path.
pub fn build_disk_content_index(ctx: &LibraryContext) -> HashMap<String, String> {
    let mut index: HashMap<String, String> = HashMap::new();
    let podcasts_root = ctx.download_dir.join(PODCASTS_DIRNAME);

    let mut add = |file_path: &Path| {
        if !file_path.is_file() {
            return;
        }
        if !AUDIO_EXTENSIONS.contains(&crate::library_context::ext_lower(file_path).as_str()) {
            return;
        }
        if file_path.starts_with(&podcasts_root) {
            return; // podcast episode: not part of the music library
        }
        let Some(ck) = file_content_key(file_path) else {
            return;
        };
        let stored = library_stored_path(
            file_path,
            &ctx.download_dir,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
        );
        index.insert(ck, stored);
    };

    if ctx.download_dir.is_dir() {
        for path in walk_files(&ctx.download_dir) {
            add(&path);
        }
    }
    if let Some(slskd) = &ctx.slskd_dir
        && slskd.is_dir()
        && downtify_core::paths::resolved(slskd)
            != downtify_core::paths::resolved(&ctx.download_dir)
    {
        for path in walk_files(slskd) {
            add(&path);
        }
    }
    let download_resolved = downtify_core::paths::resolved(&ctx.download_dir);
    for extra in &ctx.extra_dirs {
        if !extra.is_dir() {
            continue;
        }
        if downtify_core::paths::resolved(extra) == download_resolved {
            continue;
        }
        for path in walk_files(extra) {
            add(&path);
        }
    }
    index
}

/// Update stored paths when files moved but the `content_key` is unchanged.
///
/// Repoints the track index rows and the playlist catalog rows whose old path
/// is gone, so a move creates no duplicate. Each repointed track id lands in
/// [`ReconcileOutcome::moved`] for the caller to point the monitor's watch rows
/// at the new path (the monitor store is not passed in here).
pub async fn reconcile_library_paths(
    ctx: &LibraryContext,
    track_index: Option<&TrackIndex>,
    playlist_catalog: Option<&Playlists>,
) -> Result<ReconcileOutcome> {
    let disk = build_disk_content_index(ctx);
    let mut outcome = ReconcileOutcome::default();
    if disk.is_empty() {
        return Ok(outcome);
    }

    let mut updated = 0usize;
    if let Some(index) = track_index {
        for row in index.all_rows().await? {
            let ck = row.content_key.as_deref().unwrap_or("").trim();
            let old_path = row.filename.trim();
            let tid = row.spotify_track_id.trim();
            if ck.is_empty() || tid.is_empty() {
                continue;
            }
            let Some(new_path) = disk.get(ck) else {
                continue;
            };
            if new_path == old_path {
                continue;
            }
            if locate_library_file(
                old_path,
                &ctx.download_dir,
                ctx.slskd_dir.as_deref(),
                &ctx.extra_dirs,
            )
            .is_some()
            {
                continue;
            }
            if index.update_filename(tid, new_path, Some(ck)).await? {
                updated += 1;
                outcome.moved.push((tid.to_string(), new_path.clone()));
            }
        }
    }

    if let Some(catalog) = playlist_catalog {
        for row in catalog.all_track_rows().await? {
            let ck = row.content_key.trim();
            let old_path = row.file.trim();
            if ck.is_empty() {
                continue;
            }
            let Some(new_path) = disk.get(ck) else {
                continue;
            };
            if new_path == old_path {
                continue;
            }
            if locate_library_file(
                old_path,
                &ctx.download_dir,
                ctx.slskd_dir.as_deref(),
                &ctx.extra_dirs,
            )
            .is_some()
            {
                continue;
            }
            let names = catalog.update_filename_by_content_key(ck, new_path).await?;
            if !names.is_empty() {
                updated += 1;
                outcome.affected_playlists.extend(names);
            }
        }
    }

    outcome.paths_updated = updated;
    Ok(outcome)
}

/// What a prune/backfill pass changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneOutcome {
    /// Rows removed for files that are gone.
    pub pruned: usize,
    /// Rows that gained a content key.
    pub backfilled: usize,
    /// The playlists that lost a track.
    pub affected_playlists: BTreeSet<String>,
}

/// Remove DB rows for missing files; fill in missing content keys.
///
/// The playlist catalog is walked before the track index, like the Python one.
/// The Navidrome `forget_filename` side effect has no Rust home (no Navidrome
/// client), so it is skipped.
///
/// A row whose stored path is gone but whose *content key* is still on disk is
/// **kept**: the file moved, so [`reconcile_library_paths`] repoints the row
/// instead. (The Python catalog keys a row by its Spotify track id, so its
/// prune drops a moved row and rebuilds it from Spotify afterwards; this store
/// keys rows by path, so keeping the row for the repoint pass is how the same
/// user-visible result — refreshed playlists, no lost track — is reached.)
pub async fn prune_stale_and_backfill(
    ctx: &LibraryContext,
    track_index: Option<&TrackIndex>,
    playlist_catalog: Option<&Playlists>,
) -> Result<PruneOutcome> {
    let mut outcome = PruneOutcome::default();
    // The moved-file guard: a row is stale only when its content is gone too.
    let disk = build_disk_content_index(ctx);

    if let Some(catalog) = playlist_catalog {
        for row in catalog.all_track_rows().await? {
            let old_path = row.file.trim();
            let pl_name = row.playlist_name.trim();
            if old_path.is_empty() || pl_name.is_empty() {
                continue;
            }
            let full = locate_library_file(
                old_path,
                &ctx.download_dir,
                ctx.slskd_dir.as_deref(),
                &ctx.extra_dirs,
            );
            let Some(full) = full else {
                let ck = row.content_key.trim();
                if !ck.is_empty() && disk.contains_key(ck) {
                    continue; // moved: the repoint pass owns this row
                }
                if catalog.remove_track(row.playlist_id, old_path).await? {
                    outcome.pruned += 1;
                    outcome.affected_playlists.insert(pl_name.to_string());
                }
                continue;
            };
            let ck = row.content_key.trim();
            if ck.is_empty()
                && let Some(new_ck) = file_content_key(&full)
                && catalog
                    .set_content_key(row.playlist_id, old_path, &new_ck)
                    .await?
            {
                outcome.backfilled += 1;
            }
        }
    }

    if let Some(index) = track_index {
        for row in index.all_rows().await? {
            let old_path = row.filename.trim();
            let tid = row.spotify_track_id.trim();
            if old_path.is_empty() || tid.is_empty() {
                continue;
            }
            let full = locate_library_file(
                old_path,
                &ctx.download_dir,
                ctx.slskd_dir.as_deref(),
                &ctx.extra_dirs,
            );
            let Some(full) = full else {
                let ck = row.content_key.as_deref().unwrap_or("").trim();
                if !ck.is_empty() && disk.contains_key(ck) {
                    continue; // moved: the repoint pass owns this row
                }
                if index.remove_by_filename(old_path).await? {
                    outcome.pruned += 1;
                }
                continue;
            };
            let ck = row.content_key.as_deref().unwrap_or("").trim();
            if ck.is_empty()
                && let Some(new_ck) = file_content_key(&full)
                && index.set_content_key(tid, &new_ck).await?
            {
                outcome.backfilled += 1;
            }
        }
    }
    Ok(outcome)
}

/// Regenerate the local M3U for each named playlist
/// (`reconcile.py:refresh_playlists_after_moves`).
///
/// The Navidrome half of the Python function is not ported (no Navidrome
/// client), and the Spotify-track enrichment it does only ever improves an
/// `#EXTINF` label: the entries are built from the library files' own tags here,
/// through [`library_entry_for_file`], which already falls back to the file
/// name. A playlist with no surviving track is left alone.
pub async fn refresh_playlists_after_moves(
    names: &BTreeSet<String>,
    ctx: &LibraryContext,
    settings: &Map<String, Value>,
    catalog: &Playlists,
) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let (generate_m3u, sync_navidrome) = playlist_refresh_enabled(settings);
    if !generate_m3u && !sync_navidrome {
        return Ok(());
    }
    let organize =
        flag(settings, "organize_by_artist", false) || flag(settings, "organize_by_album", false);

    for name in names {
        let rows = catalog.tracks_for_name(name).await?;
        if rows.is_empty() {
            continue; // nothing to list (the Navidrome removal is skipped)
        }

        let mut entries: Vec<M3uEntry> = Vec::new();
        for row in &rows {
            let stored = row.file.trim();
            let Some(full) = locate_library_file(
                stored,
                &ctx.download_dir,
                ctx.slskd_dir.as_deref(),
                &ctx.extra_dirs,
            ) else {
                continue;
            };
            let entry = library_entry_for_file(stored, &full);
            let artist = if entry.artists.is_empty() {
                entry.artist.clone()
            } else {
                entry.artists.join(", ")
            };
            entries.push(M3uEntry {
                filename: stored.to_string(),
                title: entry.title,
                artist,
                duration: Some(entry.duration.round() as i64),
            });
        }

        if generate_m3u && !entries.is_empty() {
            let subdir = if organize {
                None
            } else {
                Some(m3u::sanitize_playlist_name(name))
            };
            if let Err(err) = m3u::write_m3u(
                &ctx.download_dir,
                name,
                &entries,
                subdir.as_deref(),
                ctx.slskd_dir.as_deref(),
                &ctx.extra_dirs,
                false,
                false,
            ) {
                tracing::warn!(%err, playlist = %name, "library reconcile: M3U failed");
            }
        }
    }
    Ok(())
}

/// The `POST /api/library/reconcile` result (`API-07-01`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileResult {
    /// How many stored paths were repointed.
    pub paths_updated: usize,
    /// How many rows were removed for missing files.
    pub pruned_stale: usize,
    /// How many rows gained a content key.
    pub content_keys_backfilled: usize,
    /// The playlists whose paths changed, sorted.
    pub playlists_affected: Vec<String>,
    /// Whether the M3U files were rewritten.
    pub refresh_m3u: bool,
    /// Whether Navidrome was synced (always `false` here).
    pub refresh_navidrome: bool,
    /// The moved `(spotify_track_id, new_path)` pairs, for the caller only —
    /// not part of the HTTP response.
    pub moved: Vec<(String, String)>,
}

/// Run path reconciliation and the optional playlist refresh
/// (`reconcile.py:reconcile_and_refresh`).
///
/// The monitor-record refresh is left to the caller (read
/// [`ReconcileResult::moved`]); Navidrome is not ported.
pub async fn reconcile_and_refresh(
    ctx: &LibraryContext,
    settings: &Map<String, Value>,
    track_index: Option<&TrackIndex>,
    playlist_catalog: Option<&Playlists>,
) -> Result<ReconcileResult> {
    let prune = prune_stale_and_backfill(ctx, track_index, playlist_catalog).await?;
    let paths = reconcile_library_paths(ctx, track_index, playlist_catalog).await?;

    let mut affected = prune.affected_playlists.clone();
    affected.extend(paths.affected_playlists.iter().cloned());

    let (generate_m3u, sync_navidrome) = playlist_refresh_enabled(settings);
    let mut did_refresh = false;
    if !affected.is_empty()
        && (generate_m3u || sync_navidrome)
        && let Some(catalog) = playlist_catalog
    {
        refresh_playlists_after_moves(&affected, ctx, settings, catalog).await?;
        did_refresh = true;
    }

    Ok(ReconcileResult {
        paths_updated: paths.paths_updated,
        pruned_stale: prune.pruned,
        content_keys_backfilled: prune.backfilled,
        playlists_affected: affected.into_iter().collect(),
        refresh_m3u: did_refresh && generate_m3u,
        refresh_navidrome: did_refresh && sync_navidrome,
        moved: paths.moved,
    })
}

/// Point liked files at their new location after a move
/// (`likes.py:remap_moved`).
///
/// A like keeps a content key, so it can follow a moved file. Returns how many
/// likes moved; `0` when nothing is liked or the disk index is empty.
pub async fn remap_moved(likes: &LikedTracks, ctx: &LibraryContext) -> Result<usize> {
    let rows = likes.rows(None).await?;
    if rows.iter().all(|row| row.content_key.trim().is_empty()) {
        return Ok(0);
    }
    let disk = build_disk_content_index(ctx);
    if disk.is_empty() {
        return Ok(0);
    }

    let mut moved = 0usize;
    for row in &rows {
        let ck = row.content_key.trim();
        if ck.is_empty() {
            continue;
        }
        let old_path = row.stored_path.trim();
        let Some(new_path) = disk.get(ck) else {
            continue;
        };
        if new_path == old_path {
            continue;
        }
        if locate_library_file(
            old_path,
            &ctx.download_dir,
            ctx.slskd_dir.as_deref(),
            &ctx.extra_dirs,
        )
        .is_some()
        {
            continue;
        }
        if likes.update_path(old_path, new_path, None).await? {
            moved += 1;
        }
    }
    if moved > 0 {
        tracing::info!("liked songs: followed {moved} moved file(s)");
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::{DatabaseSettings, Db};

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-reconcile-{tag}-{}-{:?}",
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

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn the_disk_index_skips_podcasts_and_keys_by_content() {
        let temp = TempDir::new("index");
        let ctx = LibraryContext::new(&temp.0);
        write(&temp.0.join("Coldplay/Yellow.mp3"), b"data");
        write(&temp.0.join("Podcasts/ep1.mp3"), b"data");
        write(&temp.0.join("notes.txt"), b"x");
        let index = build_disk_content_index(&ctx);
        assert_eq!(index.len(), 1);
        let (key, stored) = index.iter().next().unwrap();
        assert_eq!(stored, "Coldplay/Yellow.mp3");
        assert_eq!(
            key,
            &file_content_key(&temp.0.join("Coldplay/Yellow.mp3")).unwrap()
        );
    }

    #[tokio::test]
    async fn a_move_refreshes_the_track_index_path() {
        let temp = TempDir::new("move");
        let dir = temp.0.join("db");
        let db = Db::new(DatabaseSettings::resolve(dir, |_| None).unwrap());
        let index = crate::track_index::TrackIndex::new(db);
        index.ensure_schema().await.unwrap();
        let ctx = LibraryContext {
            track_index: Some(index.clone()),
            ..LibraryContext::new(&temp.0)
        };

        let original = temp.0.join("Coldplay/Yellow.mp3");
        write(&original, b"data");
        let ck = file_content_key(&original).unwrap();
        index
            .register(
                "4uLU6hMCjMI75M1A2tKUQC",
                "Coldplay/Yellow.mp3",
                Some(&original),
            )
            .await
            .unwrap();

        // The file moves (same content key) with the old path gone.
        let moved = temp.0.join("Coldplay/Parachutes/Yellow.mp3");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&original, &moved).unwrap();

        let outcome = reconcile_library_paths(&ctx, Some(&index), None)
            .await
            .unwrap();
        assert_eq!(outcome.paths_updated, 1);
        assert_eq!(
            outcome.moved,
            vec![(
                "4uLU6hMCjMI75M1A2tKUQC".to_string(),
                "Coldplay/Parachutes/Yellow.mp3".to_string()
            )]
        );
        assert_eq!(
            index
                .lookup("4uLU6hMCjMI75M1A2tKUQC")
                .await
                .unwrap()
                .as_deref(),
            Some("Coldplay/Parachutes/Yellow.mp3")
        );
        assert_eq!(
            index.all_rows().await.unwrap()[0].content_key.as_deref(),
            Some(ck.as_str())
        );
    }

    #[tokio::test]
    async fn a_missing_file_is_pruned_and_a_missing_key_backfilled() {
        let temp = TempDir::new("prune");
        let dir = temp.0.join("db");
        let db = Db::new(DatabaseSettings::resolve(dir, |_| None).unwrap());
        let index = crate::track_index::TrackIndex::new(db);
        index.ensure_schema().await.unwrap();
        let ctx = LibraryContext {
            track_index: Some(index.clone()),
            ..LibraryContext::new(&temp.0)
        };

        let present = temp.0.join("Coldplay/Yellow.mp3");
        write(&present, b"data");
        // One row with no content key (needs a backfill); one pointing at a
        // file that is gone (needs a prune).
        index
            .register("4uLU6hMCjMI75M1A2tKUQC", "Coldplay/Yellow.mp3", None)
            .await
            .unwrap();
        index
            .register("0000000000000000000000", "Gone/song.mp3", None)
            .await
            .unwrap();

        let outcome = prune_stale_and_backfill(&ctx, Some(&index), None)
            .await
            .unwrap();
        assert_eq!(outcome.pruned, 1);
        assert_eq!(outcome.backfilled, 1);
        assert_eq!(
            index.all_rows().await.unwrap()[0].content_key.as_deref(),
            file_content_key(&present).as_deref()
        );
    }

    #[test]
    fn the_playlist_refresh_gate_reads_the_settings() {
        let mut settings = Map::new();
        // Unset: the M3U half defaults on; Navidrome is never on (not ported).
        assert_eq!(playlist_refresh_enabled(&settings), (true, false));
        settings.insert("generate_m3u".to_string(), Value::Bool(false));
        assert_eq!(playlist_refresh_enabled(&settings), (false, false));
        settings.insert("generate_m3u".to_string(), Value::Bool(true));
        assert_eq!(playlist_refresh_enabled(&settings), (true, false));
    }

    #[tokio::test]
    async fn a_move_refreshes_the_playlist_catalog_path() {
        let temp = TempDir::new("catalog");
        let dir = temp.0.join("db");
        let db = Db::new(DatabaseSettings::resolve(dir, |_| None).unwrap());
        let catalog = Playlists::new(db);
        catalog.ensure_schema().await.unwrap();
        let list = catalog
            .create(1, "My List", true, "")
            .await
            .unwrap()
            .unwrap();

        let original = temp.0.join("Coldplay/Yellow.mp3");
        write(&original, b"data");
        let ck = file_content_key(&original).unwrap();
        catalog
            .set_tracks(
                list.id,
                &[downtify_db::store::PlaylistTrack {
                    file: "Coldplay/Yellow.mp3".to_string(),
                    content_key: ck.clone(),
                }],
            )
            .await
            .unwrap();

        // The file moves with the same content key; the old path is gone.
        let moved = temp.0.join("Coldplay/Parachutes/Yellow.mp3");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&original, &moved).unwrap();

        let ctx = LibraryContext::new(&temp.0);
        let outcome = reconcile_library_paths(&ctx, None, Some(&catalog))
            .await
            .unwrap();
        assert_eq!(outcome.paths_updated, 1);
        assert!(outcome.affected_playlists.contains("My List"));
        assert_eq!(
            catalog.tracks_for_name("My List").await.unwrap()[0].file,
            "Coldplay/Parachutes/Yellow.mp3"
        );
    }

    #[tokio::test]
    async fn a_liked_file_follows_its_move() {
        let temp = TempDir::new("likes");
        let dir = temp.0.join("db");
        let db = Db::new(DatabaseSettings::resolve(dir, |_| None).unwrap());
        let likes = downtify_db::store::LikedTracks::new(db);
        likes.ensure_schema().await.unwrap();

        let original = temp.0.join("Coldplay/Yellow.mp3");
        write(&original, b"data");
        let ck = file_content_key(&original).unwrap();
        likes
            .like("Coldplay/Yellow.mp3", 0, &ck, "Yellow", "Coldplay", 267.0)
            .await
            .unwrap();

        let moved = temp.0.join("Coldplay/Parachutes/Yellow.mp3");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&original, &moved).unwrap();

        let ctx = LibraryContext::new(&temp.0);
        assert_eq!(remap_moved(&likes, &ctx).await.unwrap(), 1);
        assert_eq!(
            likes.paths(None).await.unwrap(),
            vec!["Coldplay/Parachutes/Yellow.mp3".to_string()]
        );
    }

    #[tokio::test]
    async fn a_moved_playlist_track_rewrites_its_m3u() {
        let temp = TempDir::new("m3u");
        let dir = temp.0.join("db");
        let db = Db::new(DatabaseSettings::resolve(dir, |_| None).unwrap());
        let catalog = Playlists::new(db);
        catalog.ensure_schema().await.unwrap();
        let list = catalog.create(1, "Chill", true, "").await.unwrap().unwrap();

        let original = temp.0.join("Artist/Artist - Song.mp3");
        write(&original, b"data");
        let ck = file_content_key(&original).unwrap();
        catalog
            .set_tracks(
                list.id,
                &[downtify_db::store::PlaylistTrack {
                    file: "Artist/Artist - Song.mp3".to_string(),
                    content_key: ck,
                }],
            )
            .await
            .unwrap();

        let moved = temp.0.join("Artist/Album/Artist - Song.mp3");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&original, &moved).unwrap();

        let ctx = LibraryContext::new(&temp.0);
        let settings = Map::new();
        let result = reconcile_and_refresh(&ctx, &settings, None, Some(&catalog))
            .await
            .unwrap();
        assert_eq!(result.paths_updated, 1);
        assert_eq!(result.playlists_affected, vec!["Chill".to_string()]);
        assert!(result.refresh_m3u);
        assert!(!result.refresh_navidrome);

        let m3u_path = m3u::m3u_path_for(
            &temp.0,
            "Chill",
            Some(&m3u::sanitize_playlist_name("Chill")),
        );
        let text = std::fs::read_to_string(m3u_path).unwrap();
        assert!(text.contains("Artist/Album/Artist - Song.mp3"));
    }
}
