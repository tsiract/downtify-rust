//! The hourly sweep that forgets a watch's downloaded song once its file is
//! gone (`FAIL-209`, `FAIL-210`, `OPS-09`).
//!
//! A watch's check trusts a `downloaded_tracks` row as proof a song is already
//! there without re-checking the filesystem, so a file moved elsewhere on disk
//! is never downloaded twice. This sweep is the other half of that trade-off: a
//! song whose file has genuinely disappeared (deleted, not just moved) is
//! noticed here and forgotten, so the watch fetches it again on its next check.
//!
//! It runs on its own fixed cadence ([`RECONCILE_LOOP_INTERVAL`], an hour),
//! independently of the watch schedule, and only looks at files — Focus mode
//! doesn't hold it. External folder settings are resolved afresh each sweep
//! ([`ReconcileRoots::from_settings`]), so a change needs no restart. The
//! result, held or not, is kept for the Monitor page *before* the sweep moves
//! on ([`ReconcileLog`]).
//!
//! One sweep runs at a time ([`SWEEP_LOCK`]): the hourly one and one an admin
//! starts ([`reconcile_downloaded_tracks`] with `allow_many`) share it. So many
//! songs missing at once that it looks like a folder that is away rather than
//! files deleted ([`should_hold`]) forgets nothing unless an admin said so.
//!
//! This ports `reconcile_downloaded_tracks`, `_reconcile_downloaded_tracks`,
//! `_forgotten_rows` and `reconcile_loop` from `downtify/monitor/core.py`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use downtify_core::paths::locate_library_file;
use downtify_db::Result as DbResult;
use downtify_download::QueuePause;
use downtify_library::external::{extra_dirs_from_settings, slskd_dir_from_settings};
use serde_json::{Map, Value};
use tokio::sync::Mutex;

use crate::reconcile_log::{ReconcileLog, should_hold};
use crate::store::{HeldTrack, MissingFile, MonitorStore};
use crate::watch::MonitoredPlaylist;

/// The head start the hourly sweep gives the downloads a user just resumed
/// (the Python `_RECONCILE_RESUME_DELAY`).
const RECONCILE_RESUME_DELAY: f64 = 15.0;

/// One sweep at a time: the hourly one and one an admin starts.
static SWEEP_LOCK: Mutex<()> = Mutex::const_new(());

/// Where the sweep looks for a song's file.
///
/// Resolved afresh each sweep so a settings change needs no restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileRoots {
    /// The main music folder.
    pub download_dir: PathBuf,
    /// The slskd source folder, when configured.
    pub slskd_dir: Option<PathBuf>,
    /// Extra (already-on-disk) library folders, in settings order.
    pub extra_dirs: Vec<PathBuf>,
}

impl ReconcileRoots {
    /// Resolve the roots from a settings map and the download folder.
    pub fn from_settings(settings: &Map<String, Value>, download_dir: impl Into<PathBuf>) -> Self {
        let download_dir = download_dir.into();
        let slskd_dir = slskd_dir_from_settings(settings);
        let extra_dirs = extra_dirs_from_settings(settings, &download_dir, slskd_dir.as_deref());
        ReconcileRoots {
            download_dir,
            slskd_dir,
            extra_dirs,
        }
    }
}

/// Drop `downloaded_tracks` rows whose file is gone, returning how many were
/// forgotten.
///
/// So many missing at once that a folder looks away rather than files deleted
/// ([`should_hold`]) forgets nothing unless *allow_many* (an admin said so on
/// the Monitor page). The result, held or not, is kept for that page
/// ([`ReconcileLog::held`] / [`ReconcileLog::swept`]).
pub async fn reconcile_downloaded_tracks(
    store: &MonitorStore,
    pause: &QueuePause,
    log: &ReconcileLog,
    roots: &ReconcileRoots,
    allow_many: bool,
) -> DbResult<usize> {
    let _guard = SWEEP_LOCK.lock().await;
    // The hourly sweep only looks at files, so Focus doesn't hold it, and it
    // comes back last after a Resume. One an admin asked for runs at once.
    if !allow_many {
        pause.wait(true, RECONCILE_RESUME_DELAY).await;
    }

    let through = store.last_downloaded_track_id().await?;
    let mut gone: Vec<HeldTrack> = Vec::new();
    let mut after = 0i64;
    let mut checked = 0usize;
    while after < through {
        if !allow_many {
            pause.wait(true, RECONCILE_RESUME_DELAY).await;
        }
        let page = store.reconcile_page(after, through).await?;
        checked += page.len();
        after = page.last().map_or(through, |row| row.id);
        for row in page {
            if locate_library_file(
                &row.filename,
                &roots.download_dir,
                roots.slskd_dir.as_deref(),
                &roots.extra_dirs,
            )
            .is_none()
            {
                gone.push(row);
            }
        }
    }

    let listed = forgotten_rows(store, &gone).await?;
    if !gone.is_empty() && !allow_many && should_hold(gone.len(), checked) {
        tracing::warn!(
            "{} of {} downloaded songs are missing from the library folders. Not forgetting them: \
             a folder may be away (not mounted). Monitor page: Forget them, once the folder is back \
             or they really are gone.",
            gone.len(),
            checked,
        );
        log.held(checked, &listed);
        return Ok(0);
    }

    let mut removed = 0usize;
    if !gone.is_empty() {
        let missing: Vec<MissingFile> = gone.iter().map(HeldTrack::as_missing).collect();
        removed = store.forget_missing_files(&missing).await? as usize;
    }
    log.swept(checked, &listed);
    Ok(removed)
}

/// *rows* (the sweep's missing [`HeldTrack`]s) as the Monitor page lists them:
/// with the watch's name and kind.
pub async fn forgotten_rows(store: &MonitorStore, rows: &[HeldTrack]) -> DbResult<Vec<Value>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let watches: HashMap<i64, MonitoredPlaylist> = store
        .list_playlists(None)
        .await?
        .into_iter()
        .map(|watch| (watch.id, watch))
        .collect();
    Ok(rows
        .iter()
        .map(|row| {
            let watch = watches.get(&row.playlist_id);
            let mut out = Map::new();
            out.insert("watch_id".into(), Value::from(row.playlist_id));
            out.insert(
                "watch".into(),
                Value::from(watch.map(|w| w.name.clone()).unwrap_or_default()),
            );
            out.insert(
                "kind".into(),
                Value::from(watch.map(|w| w.kind.clone()).unwrap_or_default()),
            );
            out.insert("track_id".into(), Value::from(row.track_id.clone()));
            out.insert("filename".into(), Value::from(row.filename.clone()));
            Value::Object(out)
        })
        .collect())
}

/// Background task: hourly, forget the records of files gone from every
/// registered library folder (`OPS-09`).
///
/// Runs independently of the watch schedule — this sweep always looks at every
/// known downloaded song, across every watch, on its own fixed cadence.
/// `get_roots` answers `None` while the roots aren't ready (nothing runs then).
pub async fn reconcile_loop<F>(
    store: &MonitorStore,
    pause: &QueuePause,
    log: &ReconcileLog,
    get_roots: F,
    interval_seconds: u64,
) where
    F: Fn() -> Option<ReconcileRoots>,
{
    loop {
        // It only looks at files, so Focus doesn't hold it.
        pause.wait(true, 0.0).await;
        if let Some(roots) = get_roots() {
            match reconcile_downloaded_tracks(store, pause, log, &roots, false).await {
                Ok(removed) if removed > 0 => tracing::info!(
                    "{removed} downloaded-track record(s) removed: file no longer found in the \
                     registered library folders"
                ),
                Ok(_) => {}
                Err(error) => tracing::warn!("reconcile sweep failed: {error}"),
            }
        }
        tokio::time::sleep(Duration::from_secs(interval_seconds)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::{DatabaseSettings, Db};
    use serde_json::json;

    struct Harness {
        dir: PathBuf,
        music: PathBuf,
        store: MonitorStore,
        log: ReconcileLog,
    }

    impl Harness {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-monitor-reconcile-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let music = dir.join("music");
            std::fs::create_dir_all(&music).unwrap();
            let db = Db::new(DatabaseSettings::resolve(dir.join("db"), |_| None).unwrap());
            let store = MonitorStore::new(db);
            store.ensure_schema().await.unwrap();
            Harness {
                dir,
                music,
                store,
                log: ReconcileLog::new(),
            }
        }

        fn roots(&self) -> ReconcileRoots {
            ReconcileRoots {
                download_dir: self.music.clone(),
                slskd_dir: None,
                extra_dirs: Vec::new(),
            }
        }

        fn write(&self, name: &str) {
            let path = self.music.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"data").unwrap();
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn watch(store: &MonitorStore, key: &str) -> i64 {
        store
            .add_playlist(
                key,
                "Chill",
                "https://open.spotify.com/playlist/xyz",
                60,
                crate::watch::KIND_PLAYLIST,
                crate::watch::ALL_RELEASE_TYPES,
                false,
                0,
            )
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn a_missing_file_is_forgotten_and_a_present_one_is_kept() {
        let harness = Harness::new("missing").await;
        let id = watch(&harness.store, "pl").await;
        harness.write("kept.mp3");
        harness
            .store
            .mark_downloaded(id, "t-kept", Some("kept.mp3"), None, "", false)
            .await
            .unwrap();
        harness
            .store
            .mark_downloaded(id, "t-gone", Some("gone.mp3"), None, "", false)
            .await
            .unwrap();

        let pause = QueuePause::new();
        let removed = reconcile_downloaded_tracks(
            &harness.store,
            &pause,
            &harness.log,
            &harness.roots(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(removed, 1);
        // The kept row survives; the missing one is gone.
        assert_eq!(
            harness
                .store
                .list_all_downloaded_tracks()
                .await
                .unwrap()
                .len(),
            1
        );
        // The log kept the result for the Monitor page.
        let status = harness.log.status();
        assert_eq!(status.last.as_ref().unwrap()["removed"], json!(1));
        assert_eq!(status.removed.len(), 1);
        assert_eq!(status.removed[0]["track_id"], json!("t-gone"));
        assert_eq!(status.removed[0]["watch"], json!("Chill"));
        assert_eq!(
            status.removed[0]["kind"],
            json!(crate::watch::KIND_PLAYLIST)
        );
    }

    #[tokio::test]
    async fn a_folder_that_looks_away_holds_a_whole_sweep() {
        let harness = Harness::new("held").await;
        let id = watch(&harness.store, "pl").await;
        for index in 0..60 {
            harness
                .store
                .mark_downloaded(
                    id,
                    &format!("t-{index}"),
                    Some(&format!("gone-{index}.mp3")),
                    None,
                    "",
                    false,
                )
                .await
                .unwrap();
        }

        let pause = QueuePause::new();
        let removed = reconcile_downloaded_tracks(
            &harness.store,
            &pause,
            &harness.log,
            &harness.roots(),
            false,
        )
        .await
        .unwrap();
        // Nothing forgotten; every row is still there.
        assert_eq!(removed, 0);
        assert_eq!(
            harness
                .store
                .list_all_downloaded_tracks()
                .await
                .unwrap()
                .len(),
            60
        );
        let status = harness.log.status();
        assert!(status.removed.is_empty());
        assert_eq!(status.held.as_ref().unwrap()["count"], json!(60));
        assert_eq!(status.last.as_ref().unwrap()["held"], json!(60));
    }

    #[tokio::test]
    async fn an_admin_forgets_even_a_whole_folder() {
        let harness = Harness::new("admin").await;
        let id = watch(&harness.store, "pl").await;
        for index in 0..60 {
            harness
                .store
                .mark_downloaded(
                    id,
                    &format!("t-{index}"),
                    Some(&format!("gone-{index}.mp3")),
                    None,
                    "",
                    false,
                )
                .await
                .unwrap();
        }

        let pause = QueuePause::new();
        let removed = reconcile_downloaded_tracks(
            &harness.store,
            &pause,
            &harness.log,
            &harness.roots(),
            true,
        )
        .await
        .unwrap();
        assert_eq!(removed, 60);
        assert!(
            harness
                .store
                .list_all_downloaded_tracks()
                .await
                .unwrap()
                .is_empty()
        );
        assert!(harness.log.status().held.is_none());
    }

    #[tokio::test]
    async fn roots_resolve_the_slskd_and_extra_folders_from_settings() {
        let settings = json!({
            "slskd": {"source_dir": " /srv/slskd "},
            "external_library": {"folders": ["/srv/music", "/srv/slskd/skip"]},
        });
        let roots = ReconcileRoots::from_settings(
            settings.as_object().unwrap(),
            PathBuf::from("/data/downloads"),
        );
        assert_eq!(roots.download_dir, PathBuf::from("/data/downloads"));
        assert_eq!(roots.slskd_dir, Some(PathBuf::from("/srv/slskd")));
        // The slskd folder is skipped from the extra folders.
        assert_eq!(roots.extra_dirs, vec![PathBuf::from("/srv/music")]);
    }
}
