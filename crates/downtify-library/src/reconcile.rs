//! Detect library file moves and refresh the paths that point at them
//! (`CAP-06`, `RULE-21`).
//!
//! A file whose *content key* (name + size) is unchanged keeps its identity
//! across a folder move, so a move only needs the stored paths refreshed — the
//! track index and the playlists point at the new location, no duplicate row.
//! Ports the disk-index half of `downtify/library/reconcile.py` (the playlist /
//! Navidrome refresh follows with those steps).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use downtify_core::paths::{library_stored_path, locate_library_file};

use crate::cache_keys::file_content_key;
use crate::error::Result;
use crate::library_context::{AUDIO_EXTENSIONS, LibraryContext, PODCASTS_DIRNAME};

/// What a reconcile pass changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileOutcome {
    /// How many stored paths moved to a new location.
    pub paths_updated: usize,
    /// The playlists whose paths changed.
    pub affected_playlists: BTreeSet<String>,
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
pub async fn reconcile_library_paths(
    ctx: &LibraryContext,
    track_index: Option<&crate::track_index::TrackIndex>,
) -> Result<ReconcileOutcome> {
    let disk = build_disk_content_index(ctx);
    let mut outcome = ReconcileOutcome::default();
    if disk.is_empty() {
        return Ok(outcome);
    }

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
                outcome.paths_updated += 1;
            }
        }
    }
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

/// Remove index rows for missing files; fill in missing content keys.
pub async fn prune_stale_and_backfill(
    ctx: &LibraryContext,
    track_index: Option<&crate::track_index::TrackIndex>,
) -> Result<PruneOutcome> {
    let mut outcome = PruneOutcome::default();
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

        let outcome = reconcile_library_paths(&ctx, Some(&index)).await.unwrap();
        assert_eq!(outcome.paths_updated, 1);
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

        let outcome = prune_stale_and_backfill(&ctx, Some(&index)).await.unwrap();
        assert_eq!(outcome.pruned, 1);
        assert_eq!(outcome.backfilled, 1);
        assert_eq!(
            index.all_rows().await.unwrap()[0].content_key.as_deref(),
            file_content_key(&present).as_deref()
        );
    }
}
