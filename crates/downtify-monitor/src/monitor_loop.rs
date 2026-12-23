//! The 60 s sweep that checks every watched playlist, artist and podcast that
//! is due (`RULE-24`, `OPS-08`).
//!
//! Every [`MONITOR_LOOP_INTERVAL`][crate::watch::MONITOR_LOOP_INTERVAL] seconds
//! it lists the watches and, for each one that is due ([`is_due`], snapped to
//! `DOWNTIFY_MONITOR_SYNC_TIME` for whole-day intervals), runs its check. A
//! watch is left alone while:
//!
//! * it is disabled;
//! * it is a Spotify watch and Spotify asked every watch to wait
//!   ([`WatchEngine::spotify_held`]) — its due watches are read once it allows;
//! * the Spotify companion manages that mix ([`companion_reads`]): the
//!   companion reads it in its own time slots and starts the check itself;
//! * it is not due and it is not an artist watch whose announced release came
//!   out today ([`ArtistCatalogue::release_day_arrived`]).
//!
//! Each check runs under a [`CheckBudget`] of [`WATCH_CHECK_BUDGET_SECONDS`]:
//! one slow watch must not hold up every other one. A watch whose check runs
//! out stays due and carries on at the next sweep. The check itself is a
//! [`WatchEngine`] — the sources, downloads and web halves live elsewhere, so
//! this crate stays free of them.
//!
//! This ports `monitor_loop`, `companion_reads` and `_is_due`'s role from
//! `downtify/monitor/core.py`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use downtify_db::Result as DbResult;
use downtify_download::QueuePause;

use crate::artist_catalogue::ArtistCatalogue;
use crate::check_budget::{CheckBudget, with_budget};
use crate::store::MonitorStore;
use crate::watch::{
    KIND_ARTIST, KIND_PLAYLIST, MonitoredPlaylist, SOURCE_SPOTIFY, WATCH_CHECK_BUDGET_SECONDS,
    is_due,
};
use crate::watch_reads::Emit;

/// The head start the sweep gives the downloads a user just resumed, so a watch
/// doesn't fight the queue it was paused behind (the Python
/// `_WATCH_RESUME_DELAY`).
const WATCH_RESUME_DELAY: f64 = 8.0;

/// A [`WatchEngine::check`] in flight (boxed to keep the trait free of
/// `async fn`).
pub type EngineFuture<'a> = Pin<Box<dyn Future<Output = Result<usize, String>> + Send + 'a>>;

/// Runs one watch check. The sweep owns the scheduling; the engine owns the
/// work — reading the playlist or artist, downloading through the queue — so
/// this crate stays free of the sources, downloads and web halves.
pub trait WatchEngine: Send + Sync {
    /// Whether a downloader is ready at all (`get_downloader() is not None`);
    /// no watch is checked without one.
    fn ready(&self) -> bool;
    /// Whether Spotify asked every watch to wait
    /// (`spotify_throttle.held_for() > 0`).
    fn spotify_held(&self) -> bool;
    /// Whether the Spotify companion decides when the mix keyed *watch_key* is
    /// read.
    fn companion_manages(&self, watch_key: &str) -> bool;
    /// Run *watch*'s check; returns how many songs it downloaded.
    fn check(&self, watch: &MonitoredPlaylist) -> EngineFuture<'_>;
}

/// Whether the Spotify companion, not the sweep, decides when *watch* is
/// checked: a personal Spotify mix with the companion on.
fn companion_reads<E: WatchEngine>(engine: &E, watch: &MonitoredPlaylist) -> bool {
    watch.kind == KIND_PLAYLIST
        && watch.source() == SOURCE_SPOTIFY
        && engine.companion_manages(&watch.spotify_id)
}

/// Background task: sweep every enabled watch that is due, forever.
pub async fn monitor_loop<E: WatchEngine>(
    store: &MonitorStore,
    catalogue: &ArtistCatalogue,
    pause: &QueuePause,
    engine: &E,
    emit: &Emit,
    interval_seconds: u64,
) {
    loop {
        if let Err(error) = sweep(store, catalogue, pause, engine, emit).await {
            tracing::warn!("Unexpected error in monitor loop: {error}");
        }
        tokio::time::sleep(Duration::from_secs(interval_seconds)).await;
    }
}

/// One sweep over every watch; the body of [`monitor_loop`].
async fn sweep<E: WatchEngine>(
    store: &MonitorStore,
    catalogue: &ArtistCatalogue,
    pause: &QueuePause,
    engine: &E,
    emit: &Emit,
) -> DbResult<()> {
    // A resume just happened: give the downloads it restarted a head start.
    pause.wait(false, WATCH_RESUME_DELAY).await;
    for watch in store.list_playlists(None).await? {
        pause.wait(false, WATCH_RESUME_DELAY).await;
        if !watch.enabled {
            continue;
        }
        if watch.source() == SOURCE_SPOTIFY && engine.spotify_held() {
            continue;
        }
        if companion_reads(engine, &watch) {
            continue;
        }
        if !is_due(watch.last_checked.as_deref(), watch.interval_minutes) {
            let release_day = watch.kind == KIND_ARTIST
                && catalogue
                    .release_day_arrived(watch.id, watch.last_checked.as_deref())
                    .await?;
            if !release_day {
                continue;
            }
        }
        if !engine.ready() {
            continue;
        }
        let budget = Arc::new(CheckBudget::new(WATCH_CHECK_BUDGET_SECONDS as f64));
        match with_budget(Arc::clone(&budget), engine.check(&watch)).await {
            Ok(count) => {
                if budget.ran_out() {
                    tracing::info!(
                        "Watch \"{}\" used its {} minutes; the rest of its songs download at \
                         the next sweep, after the other watches",
                        watch.name,
                        WATCH_CHECK_BUDGET_SECONDS / 60,
                    );
                }
                if count > 0 {
                    tracing::info!(
                        "Auto-downloaded {count} new track(s) from \"{}\"",
                        watch.name
                    );
                    (emit)("watch_done", &watch.name, &format!("{count} new song(s)"));
                }
            }
            Err(error) => {
                tracing::warn!("Error while checking watch \"{}\": {error}", watch.name);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use chrono::{Local, TimeDelta, Utc};
    use downtify_db::{DatabaseSettings, Db};
    use serde_json::json;

    struct Harness {
        dir: std::path::PathBuf,
        store: MonitorStore,
        catalogue: ArtistCatalogue,
    }

    impl Harness {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-monitor-loop-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.join("db"), |_| None).unwrap());
            let store = MonitorStore::new(db.clone());
            store.ensure_schema().await.unwrap();
            let catalogue = ArtistCatalogue::new(db);
            catalogue.ensure_schema().await.unwrap();
            Harness {
                dir,
                store,
                catalogue,
            }
        }

        async fn add(&self, key: &str, kind: &str, url: &str) -> i64 {
            self.store
                .add_playlist(
                    key,
                    "Watch",
                    url,
                    60,
                    kind,
                    crate::watch::ALL_RELEASE_TYPES,
                    false,
                    0,
                )
                .await
                .unwrap()
                .id
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// An engine that records the watches it was asked to check.
    struct FakeEngine {
        checked: Mutex<Vec<i64>>,
        count: usize,
        fail: bool,
        held: bool,
        ready: bool,
        companion: Vec<String>,
    }

    impl FakeEngine {
        fn new() -> Self {
            FakeEngine {
                checked: Mutex::new(Vec::new()),
                count: 1,
                fail: false,
                held: false,
                ready: true,
                companion: Vec::new(),
            }
        }

        fn checked(&self) -> Vec<i64> {
            self.checked.lock().unwrap().clone()
        }
    }

    impl WatchEngine for FakeEngine {
        fn ready(&self) -> bool {
            self.ready
        }
        fn spotify_held(&self) -> bool {
            self.held
        }
        fn companion_manages(&self, watch_key: &str) -> bool {
            self.companion.iter().any(|key| key == watch_key)
        }
        fn check(&self, watch: &MonitoredPlaylist) -> EngineFuture<'_> {
            let id = watch.id;
            let count = self.count;
            let fail = self.fail;
            let checked = &self.checked;
            Box::pin(async move {
                checked.lock().unwrap().push(id);
                if fail {
                    return Err("boom".to_string());
                }
                Ok(count)
            })
        }
    }

    fn collecting_emit(calls: Arc<Mutex<Vec<(String, String, String)>>>) -> Emit {
        Arc::new(move |event, title, body| {
            calls
                .lock()
                .unwrap()
                .push((event.to_string(), title.to_string(), body.to_string()));
        })
    }

    async fn sweep_once(harness: &Harness, engine: &FakeEngine, emit: &Emit) {
        let pause = QueuePause::new();
        sweep(&harness.store, &harness.catalogue, &pause, engine, emit)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn every_due_watch_is_checked_once() {
        let harness = Harness::new("due").await;
        let one = harness
            .add("pl-1", KIND_PLAYLIST, "https://open.spotify.com/playlist/1")
            .await;
        let two = harness
            .add("pl-2", KIND_PLAYLIST, "https://open.spotify.com/playlist/2")
            .await;
        let engine = FakeEngine::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        sweep_once(&harness, &engine, &collecting_emit(Arc::clone(&events))).await;

        let mut checked = engine.checked();
        checked.sort_unstable();
        assert_eq!(checked, vec![one, two]);
        // A download was reported once per watch.
        assert_eq!(events.lock().unwrap().len(), 2);
        assert_eq!(events.lock().unwrap()[0].0, "watch_done");
        assert_eq!(events.lock().unwrap()[0].2, "1 new song(s)");
    }

    #[tokio::test]
    async fn a_disabled_watch_is_skipped() {
        let harness = Harness::new("disabled").await;
        let id = harness
            .add("pl", KIND_PLAYLIST, "https://open.spotify.com/playlist/1")
            .await;
        harness
            .store
            .update_playlist(
                id,
                &crate::store::WatchUpdate {
                    enabled: Some(false),
                    ..crate::store::WatchUpdate::default()
                },
            )
            .await
            .unwrap();
        let engine = FakeEngine::new();
        sweep_once(
            &harness,
            &engine,
            &collecting_emit(Arc::new(Mutex::new(Vec::new()))),
        )
        .await;
        assert!(engine.checked().is_empty());
    }

    #[tokio::test]
    async fn a_spotify_watch_waits_while_spotify_holds_but_others_do_not() {
        let harness = Harness::new("held").await;
        harness
            .add("sp", KIND_PLAYLIST, "https://open.spotify.com/playlist/1")
            .await;
        let deezer = harness
            .add("dz", KIND_PLAYLIST, "https://www.deezer.com/en/playlist/42")
            .await;
        let mut engine = FakeEngine::new();
        engine.held = true;
        sweep_once(
            &harness,
            &engine,
            &collecting_emit(Arc::new(Mutex::new(Vec::new()))),
        )
        .await;
        assert_eq!(engine.checked(), vec![deezer]);
    }

    #[tokio::test]
    async fn a_companion_mix_is_left_to_the_companion() {
        let harness = Harness::new("companion").await;
        harness
            .add(
                "mix",
                KIND_PLAYLIST,
                "https://open.spotify.com/playlist/mix",
            )
            .await;
        let plain = harness
            .add(
                "plain",
                KIND_PLAYLIST,
                "https://open.spotify.com/playlist/plain",
            )
            .await;
        let mut engine = FakeEngine::new();
        engine.companion = vec!["mix".to_string()];
        sweep_once(
            &harness,
            &engine,
            &collecting_emit(Arc::new(Mutex::new(Vec::new()))),
        )
        .await;
        assert_eq!(engine.checked(), vec![plain]);
    }

    #[tokio::test]
    async fn a_watch_that_is_not_due_is_skipped() {
        let harness = Harness::new("notdue").await;
        let id = harness
            .add("pl", KIND_PLAYLIST, "https://open.spotify.com/playlist/1")
            .await;
        let recent = Utc::now().to_rfc3339();
        harness
            .store
            .update_playlist(
                id,
                &crate::store::WatchUpdate {
                    interval_minutes: Some(crate::watch::MINUTES_PER_DAY),
                    last_checked: Some(Some(recent)),
                    ..crate::store::WatchUpdate::default()
                },
            )
            .await
            .unwrap();
        let engine = FakeEngine::new();
        sweep_once(
            &harness,
            &engine,
            &collecting_emit(Arc::new(Mutex::new(Vec::new()))),
        )
        .await;
        assert!(engine.checked().is_empty());
    }

    #[tokio::test]
    async fn an_artist_watch_is_checked_again_on_a_release_day() {
        let harness = Harness::new("releaseday").await;
        let id = harness
            .add(
                "artist",
                KIND_ARTIST,
                "https://music.youtube.com/channel/UCabc",
            )
            .await;
        // Not due (a week between checks, checked yesterday) …
        let yesterday = (Utc::now() - TimeDelta::days(1)).to_rfc3339();
        harness
            .store
            .update_playlist(
                id,
                &crate::store::WatchUpdate {
                    interval_minutes: Some(7 * crate::watch::MINUTES_PER_DAY),
                    last_checked: Some(Some(yesterday)),
                    ..crate::store::WatchUpdate::default()
                },
            )
            .await
            .unwrap();
        // … but a release is due out today.
        let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
        harness
            .catalogue
            .record(
                id,
                &[json!({"album_id": "album-1", "name": "New", "release_date": today})],
            )
            .await
            .unwrap();

        let engine = FakeEngine::new();
        sweep_once(
            &harness,
            &engine,
            &collecting_emit(Arc::new(Mutex::new(Vec::new()))),
        )
        .await;
        assert_eq!(engine.checked(), vec![id]);
    }

    #[tokio::test]
    async fn a_failed_check_does_not_stop_the_sweep() {
        let harness = Harness::new("fails").await;
        let one = harness
            .add("pl-1", KIND_PLAYLIST, "https://open.spotify.com/playlist/1")
            .await;
        let two = harness
            .add("pl-2", KIND_PLAYLIST, "https://open.spotify.com/playlist/2")
            .await;
        let mut engine = FakeEngine::new();
        engine.fail = true;
        let events = Arc::new(Mutex::new(Vec::new()));
        sweep_once(&harness, &engine, &collecting_emit(Arc::clone(&events))).await;
        // Both were attempted; a failure reports no download.
        let mut checked = engine.checked();
        checked.sort_unstable();
        assert_eq!(checked, vec![one, two]);
        assert!(events.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn no_watch_is_checked_without_a_downloader() {
        let harness = Harness::new("nodownloader").await;
        harness
            .add("pl", KIND_PLAYLIST, "https://open.spotify.com/playlist/1")
            .await;
        let mut engine = FakeEngine::new();
        engine.ready = false;
        sweep_once(
            &harness,
            &engine,
            &collecting_emit(Arc::new(Mutex::new(Vec::new()))),
        )
        .await;
        assert!(engine.checked().is_empty());
    }

    #[tokio::test]
    async fn a_mix_is_the_companions_only_when_it_is_a_spotify_playlist() {
        let engine = FakeEngine {
            companion: vec!["mix".to_string()],
            ..FakeEngine::new()
        };
        let mut watch = MonitoredPlaylist {
            id: 1,
            spotify_id: "mix".to_string(),
            name: "Mix".to_string(),
            url: "https://open.spotify.com/playlist/mix".to_string(),
            interval_minutes: 60,
            enabled: true,
            last_checked: None,
            last_track_count: 0,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            user_id: 0,
            kind: KIND_PLAYLIST.to_string(),
            release_types: crate::watch::ALL_RELEASE_TYPES.to_string(),
            new_only: false,
            baseline_pending: false,
            deezer_id: String::new(),
            musicbrainz_id: String::new(),
            musicbrainz_kinds: None,
        };
        assert!(companion_reads(&engine, &watch));
        // An artist watch with the same key is never the companion's.
        watch.kind = KIND_ARTIST.to_string();
        assert!(!companion_reads(&engine, &watch));
        watch.kind = KIND_PLAYLIST.to_string();
        // A Deezer playlist is not a Spotify mix.
        watch.url = "https://www.deezer.com/en/playlist/42".to_string();
        assert!(!companion_reads(&engine, &watch));
    }

    #[test]
    fn the_interval_default_is_the_60_second_sweep() {
        assert_eq!(crate::watch::MONITOR_LOOP_INTERVAL, 60);
    }
}
