//! The live [`WatchEngine`] the monitor sweep drives (`RG-STEP-08`, `CAP-08`).
//!
//! The sweep ([`downtify_monitor::monitor_loop`]) owns the scheduling and hands
//! each due watch to a [`WatchEngine`]; this is the implementation that does the
//! work — reading the playlist off its public service, downloading every song
//! the watch misses through the queue, and recording what happened. It ports the
//! `check_playlist` half of `downtify/monitor/core.py` over the pieces that
//! already exist.
//!
//! The check reads the playlist ([`fetch_playlist_named`], which also gives the
//! current name so a rename on the source is followed), keeps the songs the
//! watch does not hold yet ([`new_tracks`]), drops the failing ones still waiting
//! for their next try ([`downtify_monitor::retry_backoff`], [`without_waiting`]),
//! downloads the rest one at a time through the queue (`state.queue.run_now`,
//! filing each into the watch's own folder) and records each outcome
//! (`mark_downloaded` / `record_failure`). It finishes by writing the watch's
//! new track count and check time and dropping the failures of songs no longer
//! in the playlist. A check that runs out of its turn
//! ([`downtify_monitor::budget_spent`]) stops early and leaves the watch due, so
//! the sweep picks up where it left off.
//!
//! **Deferred, each its own capability, and documented here so nothing is
//! silently missing.** The playlist path is complete for Spotify and Deezer (the
//! two sources the sources crate serves); every other thing a check does in
//! Python is listed, with the reason:
//!
//! * **Artist and podcast watches** — their own ports (`check_artist`,
//!   `check_podcast_watch`): this engine answers them with a clear error and the
//!   sweep carries on, exactly as `playlists.rs` defers YouTube Music and
//!   ListenBrainz (`RES-01`).
//! * **`_without_hidden`** — the `playlist_hidden` store is not ported, so no
//!   song is skipped for being hidden.
//! * **`spotify_throttle` / `spotify_companion`** — [`WatchEngine::spotify_held`]
//!   and [`WatchEngine::companion_manages`] answer `false`; no watch is held back
//!   and no mix is left to a companion.
//! * **`follow_source_name`'s file move** (`_move_renamed_playlist_files`, the
//!   Navidrome rename) — only the watch's own name is followed and the change
//!   announced; the files on disk are not renamed.
//! * **`_regenerate_m3u`, `_download_cover_for_watch`, `_queue_music_video`,
//!   `_note_discovery`, `_sync_library_playlist`, `_fill_from_spotify_track`** —
//!   each belongs to the playlists / covers / discovery / library-sync
//!   capabilities, none of which this slice brings.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::json;

use downtify_core::paths::locate_library_file;
use downtify_core::settings::Settings;
use downtify_db::DownloadJob;
use downtify_download::DownloadQueue;
use downtify_download::pause::{MemoryLevel, QueuePause};
use downtify_download::progress::STATUS_QUEUED;
use downtify_download::queue::JobOutcome;
use downtify_library::library_context::{
    LibraryContext, library_context_from_state, list_library_entries,
};
use downtify_library::songs::{LibrarySongs, SongRow};
use downtify_library::track_index::{TrackIndex, normalize_spotify_track_id};
use downtify_monitor::monitor_loop::{EngineFuture, WatchEngine};
use downtify_monitor::retry_backoff::{Backoff, Failure};
use downtify_monitor::watch::{KIND_PLAYLIST, MonitoredPlaylist};
use downtify_monitor::watch_history::FailedSong;
use downtify_monitor::{
    MonitorStore, OUTCOME_DOWNLOADED, OUTCOME_LINKED, WatchFailure, WatchUpdate, budget_spent,
    checked_now, fetch_playlist_named, note_failure, note_ok, start_budget,
};
use downtify_sources::song::Song;

use crate::downloads_service::JobRegistry;
use crate::state::AppState;
use crate::ws::Hub;

/// The watches being checked right now, so a manual check and the sweep never
/// run the same watch at once and the artist pages can show a spinner
/// (`monitor/core.py:_checks_running`, deriving `check_running`).
static CHECKS_RUNNING: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Whether watch *playlist_id* is being checked right now (`check_running`).
pub fn check_running(playlist_id: i64) -> bool {
    CHECKS_RUNNING
        .lock()
        .map(|set| set.contains(&playlist_id))
        .unwrap_or(false)
}

/// Claim watch *playlist_id* for a check; `false` when one already holds it
/// (`_checks_running` guarded by membership, as `_check_watch_online` does).
fn begin_check(playlist_id: i64) -> bool {
    match CHECKS_RUNNING.lock() {
        Ok(mut set) => set.insert(playlist_id),
        Err(_) => false,
    }
}

/// Release watch *playlist_id* once its check is done (`_checks_running.discard`).
fn end_check(playlist_id: i64) {
    if let Ok(mut set) = CHECKS_RUNNING.lock() {
        set.remove(&playlist_id);
    }
}

/// Watch checks past their turn and working, not those still lined up
/// (`monitor/core.py:_checks_active`, read by the memory guard).
static CHECKS_ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// How often a check held back by the memory guard looks again
/// (`_MEMORY_CHECK_POLL`), the production value.
pub const MEMORY_CHECK_POLL: f64 = 2.0;

/// Watch checks working right now, for the memory figures (`checks_active`).
pub fn checks_active() -> usize {
    CHECKS_ACTIVE.load(Ordering::SeqCst)
}

/// While memory is high (the guard's `careful`), one check at a time instead of
/// `CHECKS_AT_ONCE` (`_memory_check_room`).
///
/// The caller holds the returned [`MemoryCheckRoom`] for the length of the
/// check; dropping it frees the place. The poll interval is a parameter so the
/// tests need not wait the production two seconds.
pub async fn memory_check_room(pause: &QueuePause, poll_seconds: f64) -> MemoryCheckRoom {
    while pause.memory_level() != MemoryLevel::Normal && checks_active() >= 1 {
        tokio::time::sleep(Duration::from_secs_f64(poll_seconds)).await;
    }
    CHECKS_ACTIVE.fetch_add(1, Ordering::SeqCst);
    MemoryCheckRoom
}

/// A place taken by [`memory_check_room`], freed on drop (`_memory_check_room`'s
/// `finally: _checks_active -= 1`).
pub struct MemoryCheckRoom;

impl Drop for MemoryCheckRoom {
    fn drop(&mut self) {
        CHECKS_ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The live monitor engine: everything a watch check needs.
#[derive(Clone)]
pub struct MonitorEngine {
    store: Arc<MonitorStore>,
    downloads: Arc<JobRegistry>,
    queue: Arc<DownloadQueue>,
    pause: Arc<QueuePause>,
    hub: Hub,
    backoff: Arc<Backoff>,
    settings: Arc<Settings>,
    track_index: TrackIndex,
    download_dir: PathBuf,
}

impl MonitorEngine {
    /// Build the engine over the running application's state.
    pub fn new(state: &AppState) -> Self {
        MonitorEngine {
            store: Arc::clone(&state.monitor),
            downloads: Arc::clone(&state.downloads),
            queue: Arc::clone(&state.queue),
            pause: Arc::clone(&state.queue_pause),
            hub: state.hub.clone(),
            backoff: Arc::clone(&state.backoff),
            settings: Arc::clone(&state.settings),
            track_index: state.track_index.clone(),
            download_dir: state.paths.download_dir.clone(),
        }
    }

    /// Check *watch* now, whatever the sweep's schedule says — an initial or an
    /// immediate check the routes start, and the sweep's own turn
    /// (`_check_watch_online`). One check per watch at a time: a second call
    /// answers `Ok(0)` at once rather than checking the watch twice. While
    /// memory is high the check waits for its turn, so at most one runs at once
    /// (`_memory_check_room`).
    pub async fn check_now(&self, watch: MonitoredPlaylist) -> Result<usize, String> {
        if !begin_check(watch.id) {
            return Ok(0);
        }
        let id = watch.id;
        let room = memory_check_room(&self.pause, MEMORY_CHECK_POLL).await;
        let outcome = self.check_watch_owned(watch).await;
        drop(room);
        end_check(id);
        outcome
    }

    /// Run *watch*'s check, dispatching on its kind. It takes the watch by
    /// value so the returned future borrows only the engine.
    async fn check_watch_owned(&self, watch: MonitoredPlaylist) -> Result<usize, String> {
        if watch.kind == KIND_PLAYLIST {
            return self.check_playlist(&watch).await;
        }
        Err(format!(
            "Checking a {} watch is not built yet (RES-01)",
            watch.kind
        ))
    }

    /// Check a playlist watch: read it, download what it misses, record it.
    async fn check_playlist(&self, watch: &MonitoredPlaylist) -> Result<usize, String> {
        // The clock restarts now: the wait for this watch's turn is not its own.
        start_budget();
        let initial = watch.last_checked.is_none();

        // 1. Read the playlist's songs (and its current name).
        let (source_name, tracks) =
            match fetch_playlist_named(watch.source(), &watch.spotify_id).await {
                Ok(found) => found,
                Err(error) => {
                    let message = error.to_string();
                    // A read that failed still counts as a check: mark it so the
                    // watch waits its interval, and note the failure so a watch
                    // that cannot be read shows as such (watch_reads).
                    let _ = self
                        .store
                        .update_playlist(
                            watch.id,
                            &WatchUpdate {
                                last_checked: Some(Some(downtify_db::time::now_iso())),
                                ..WatchUpdate::default()
                            },
                        )
                        .await;
                    note_failure(watch, &message);
                    return Err(message);
                }
            };
        note_ok(watch);

        // 2. Follow a rename on the source, so the watch keeps the playlist's
        //    own name (the files on disk are left alone — see the module doc).
        let renamed = !source_name.is_empty() && source_name != watch.name;
        if renamed {
            self.hub.send_all(&crate::ws::playlists_changed_frame());
        }

        // 3. Keep the songs the watch does not hold yet. With *Overwrite
        //    existing files* off, a new track the library already holds is
        //    linked to the watch instead of downloaded (`_split_new_tracks`).
        let known = self
            .store
            .get_track_filenames(watch.id)
            .await
            .map_err(|error| error.to_string())?;
        let new_tracks = self
            .split_new_tracks(watch, &tracks, &known, initial)
            .await?;

        // 4. Drop the failing ones still waiting for their next try.
        let failures = self
            .store
            .history()
            .failures(watch.id)
            .await
            .map_err(|error| error.to_string())?;
        let failures: Vec<Failure> = failures.iter().map(WatchFailure::as_failure).collect();
        let waiting = self.backoff.waiting(&failures, Utc::now());
        let todo = without_waiting(new_tracks, &waiting);

        // 5. Download the rest, one at a time, filing each into the watch's
        //    own folder. A check stops early once its turn is spent, leaving the
        //    watch due for the next sweep.
        let name = if renamed { &source_name } else { &watch.name };
        let subdir = downtify_tagging::m3u::sanitize_playlist_name(name);
        let mut downloaded = 0usize;
        for track in &todo {
            if budget_spent() {
                break;
            }
            match self.download_track(watch, track, &subdir, initial).await {
                Ok(()) => downloaded += 1,
                Err(message) => {
                    self.store
                        .history()
                        .record_failure(
                            watch.id,
                            &FailedSong {
                                song_id: track.song_id.clone(),
                                name: track.name.clone(),
                                artists: track.artists.clone(),
                            },
                            &message,
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                }
            }
        }

        // 6. Drop the failures of songs no longer in the playlist.
        let ids: HashSet<String> = tracks.iter().map(|track| track.song_id.clone()).collect();
        self.store
            .history()
            .forget_failures_except(watch.id, &ids)
            .await
            .map_err(|error| error.to_string())?;

        // 7. Record where the watch now stands. When the check ran out of time
        //    `checked_now` leaves `last_checked` out, so the watch stays due.
        let mut update = WatchUpdate {
            last_track_count: Some(tracks.len() as i64),
            ..WatchUpdate::default()
        };
        if renamed {
            update.name = Some(source_name);
        }
        if let Some(serde_json::Value::String(moment)) = checked_now().get("last_checked") {
            update.last_checked = Some(Some(moment.clone()));
        }
        self.store
            .update_playlist(watch.id, &update)
            .await
            .map_err(|error| error.to_string())?;

        Ok(downloaded)
    }

    /// Download one song of *watch* and record how it went. `Err` carries the
    /// failure reason for the caller to record.
    async fn download_track(
        &self,
        watch: &MonitoredPlaylist,
        track: &Song,
        subdir: &str,
        initial: bool,
    ) -> Result<(), String> {
        let song = serde_json::to_value(track).map_err(|error| error.to_string())?;
        let song_id = self.downloads.register(&song, STATUS_QUEUED, watch.user_id);
        let mut job = DownloadJob::new(song_id, song);
        job.options = json!({ "subdir": subdir });
        if watch.user_id != 0 {
            job.user_ids = vec![watch.user_id];
        }
        match self.queue.run_now(job, false).await {
            Ok(JobOutcome::Completed {
                filename, provider, ..
            })
            | Ok(JobOutcome::Skipped {
                filename, provider, ..
            }) => {
                self.store
                    .mark_downloaded(
                        watch.id,
                        &track.song_id,
                        Some(&filename),
                        Some(OUTCOME_DOWNLOADED),
                        &provider,
                        initial,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(())
            }
            Ok(JobOutcome::Failed { message }) => Err(message),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The tracks of *tracks* the watch does not already hold, linking a new
    /// track the library already holds instead of downloading it
    /// (`monitor/core.py:_split_new_tracks`).
    ///
    /// With *Overwrite existing files* off, a new track the library already
    /// holds is recorded for the watch as [`OUTCOME_LINKED`] (`_library_file_for`)
    /// by its Spotify id in the track index, else as the same song under another
    /// id (`_same_song_in_library`). Any remaining track is returned to download.
    async fn split_new_tracks(
        &self,
        watch: &MonitoredPlaylist,
        tracks: &[Song],
        known: &HashMap<String, Option<String>>,
        initial: bool,
    ) -> Result<Vec<Song>, String> {
        let link_existing = !self.settings.flag("overwrite_existing_files", true);
        let ctx = self.library_context();
        let mut new_tracks: Vec<Song> = Vec::new();
        let mut linked = 0usize;
        // The library by song, read once per check and only when needed.
        let mut songs: Option<LibrarySongs> = None;
        for track in tracks {
            if track.song_id.trim().is_empty() || known.contains_key(&track.song_id) {
                continue;
            }
            let mut existing = if link_existing {
                library_file_for(&self.track_index, &ctx, track).await?
            } else {
                None
            };
            if existing.is_none() && link_existing {
                if songs.is_none() {
                    songs = Some(self.library_songs(&ctx).await);
                }
                if let Some(songs) = &songs {
                    existing = same_song_in_library(&self.track_index, &ctx, track, songs).await?;
                }
            }
            let Some(existing) = existing else {
                new_tracks.push(track.clone());
                continue;
            };
            self.store
                .mark_downloaded(
                    watch.id,
                    &track.song_id,
                    Some(&existing),
                    Some(OUTCOME_LINKED),
                    "",
                    initial,
                )
                .await
                .map_err(|error| error.to_string())?;
            linked += 1;
        }
        if linked > 0 {
            tracing::info!(
                watch = %watch.name,
                count = linked,
                "linked tracks already in the library"
            );
        }
        Ok(new_tracks)
    }

    /// The library context a check links against: the download, slskd and extra
    /// roots and the track index (`monitor/core.py:_locate`).
    fn library_context(&self) -> LibraryContext {
        let settings = self.settings.all();
        library_context_from_state(
            self.download_dir.clone(),
            &settings,
            Some(self.track_index.clone()),
            None,
            HashSet::new(),
            HashSet::new(),
        )
    }

    /// The library's files by song, read off the listing
    /// (`monitor/core.py:_library_songs`).
    async fn library_songs(&self, ctx: &LibraryContext) -> LibrarySongs {
        let rows: Vec<SongRow> = list_library_entries(ctx, true, None)
            .await
            .into_iter()
            .map(|entry| SongRow {
                file: entry.file,
                artist: entry.artist,
                title: entry.title,
                duration: entry.duration,
                isrc: entry.isrc,
            })
            .collect();
        LibrarySongs::from_rows(&rows)
    }
}

/// Resolve a stored library key to an on-disk file (`monitor/core.py:_locate`).
fn locate_in(ctx: &LibraryContext, stored: &str) -> Option<PathBuf> {
    locate_library_file(
        stored,
        &ctx.download_dir,
        ctx.slskd_dir.as_deref(),
        &ctx.extra_dirs,
    )
}

/// The library file already holding *track* per the track index, or `None` —
/// forgetting an entry whose file is gone everywhere
/// (`monitor/core.py:_library_file_for`). The configured external folders count
/// (an `ext/…` entry is found there, not forgotten as missing).
async fn library_file_for(
    track_index: &TrackIndex,
    ctx: &LibraryContext,
    track: &Song,
) -> Result<Option<String>, String> {
    let Some(tid) = normalize_spotify_track_id(track) else {
        return Ok(None);
    };
    let stored = track_index
        .lookup(&tid)
        .await
        .map_err(|error| error.to_string())?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    if locate_in(ctx, &stored).is_some() {
        return Ok(Some(stored));
    }
    let _ = track_index.forget(&tid).await;
    Ok(None)
}

/// The library file holding *track* under another id: the same song key and
/// length, else the same ISRC (`monitor/core.py:_same_song_in_library`). The
/// file is then indexed under *track*'s Spotify id too, so the next sweep (and
/// the playlist catalog) finds it straight away.
async fn same_song_in_library(
    track_index: &TrackIndex,
    ctx: &LibraryContext,
    track: &Song,
    songs: &LibrarySongs,
) -> Result<Option<String>, String> {
    let artists: Vec<String> = if track.artists.is_empty() {
        vec![track.artist.clone()]
    } else {
        track.artists.clone()
    };
    let Some(found) = songs.find(&artists, &track.name, track.duration as f64, "") else {
        return Ok(None);
    };
    let Some(full) = locate_in(ctx, &found) else {
        return Ok(None);
    };
    let _ = track_index.register_song(track, &found, Some(&full)).await;
    Ok(Some(found))
}

impl WatchEngine for MonitorEngine {
    /// A downloader is always ready: `AppState::new` builds the queue and its
    /// runner before the server serves (`get_downloader() is not None`).
    fn ready(&self) -> bool {
        true
    }

    /// The Spotify throttle is not ported: no watch is ever held back
    /// (`spotify_throttle.held_for() > 0`).
    fn spotify_held(&self) -> bool {
        false
    }

    /// The Spotify companion is not ported: no mix is left to it.
    fn companion_manages(&self, _watch_key: &str) -> bool {
        false
    }

    fn check(&self, watch: &MonitoredPlaylist) -> EngineFuture<'_> {
        // The future borrows `self` only: the watch is taken by value so the
        // returned future lives as long as the engine, as the trait requires.
        // `check_now` guards against a manual check already running.
        let watch = watch.clone();
        Box::pin(self.check_now(watch))
    }
}

/// The tracks of *tracks* that are not waiting for their next try
/// (`_without_waiting_failures`).
fn without_waiting(tracks: Vec<Song>, waiting: &HashMap<String, DateTime<Utc>>) -> Vec<Song> {
    if waiting.is_empty() {
        return tracks;
    }
    tracks
        .into_iter()
        .filter(|track| !waiting.contains_key(&track.song_id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::backend::DatabaseSettings;
    use downtify_db::pool::Db;

    fn song(id: &str) -> Song {
        serde_json::from_value(json!({
            "song_id": id,
            "name": format!("Song {id}"),
            "artists": ["Artist"],
            "artist": "Artist",
            "album_name": "Album",
            "cover_url": "",
            "duration": 200,
            "url": "",
            "explicit": false,
            "release_date": "",
            "year": "",
            "source": "spotify",
        }))
        .unwrap()
    }

    fn spotify_song(id: &str, name: &str, artist: &str) -> Song {
        Song {
            song_id: id.to_string(),
            name: name.to_string(),
            artists: vec![artist.to_string()],
            artist: artist.to_string(),
            duration: 200,
            ..Song::default()
        }
    }

    /// A fresh track index and a temp library directory to resolve against.
    async fn temp_index(tag: &str) -> (TrackIndex, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-monitor-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let index = TrackIndex::new(db);
        index.ensure_schema().await.unwrap();
        (index, dir)
    }

    #[tokio::test]
    async fn an_index_hit_on_an_existing_file_is_linked() {
        let (index, dir) = temp_index("linked").await;
        let file = dir.join("Coldplay").join("Fix You.mp3");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        let ctx = LibraryContext::new(&dir);
        let id = "4uLU6hMCjMI75M1A2tKUQC";
        index
            .register(id, "Coldplay/Fix You.mp3", None)
            .await
            .unwrap();
        let track = spotify_song(id, "Fix You", "Coldplay");
        assert_eq!(
            library_file_for(&index, &ctx, &track)
                .await
                .unwrap()
                .as_deref(),
            Some("Coldplay/Fix You.mp3")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_index_hit_whose_file_is_gone_is_forgotten() {
        let (index, dir) = temp_index("forgotten").await;
        let ctx = LibraryContext::new(&dir);
        let id = "4uLU6hMCjMI75M1A2tKUQC";
        index.register(id, "Coldplay/Gone.mp3", None).await.unwrap();
        let track = spotify_song(id, "Gone", "Coldplay");
        assert!(
            library_file_for(&index, &ctx, &track)
                .await
                .unwrap()
                .is_none()
        );
        // The dead entry was dropped from the index.
        assert!(index.lookup(id).await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_same_song_under_another_id_is_linked_and_indexed() {
        let (index, dir) = temp_index("same-song").await;
        let file = dir.join("Coldplay").join("Fix You.mp3");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        let ctx = LibraryContext::new(&dir);
        let songs = LibrarySongs::from_rows(&[SongRow {
            file: "Coldplay/Fix You.mp3".into(),
            artist: "Coldplay".into(),
            title: "Fix You".into(),
            duration: 200.0,
            isrc: String::new(),
        }]);
        let id = "4uLU6hMCjMI75M1A2tKUQC";
        let track = spotify_song(id, "Fix You (Remastered)", "Coldplay");
        let found = same_song_in_library(&index, &ctx, &track, &songs)
            .await
            .unwrap();
        assert_eq!(found.as_deref(), Some("Coldplay/Fix You.mp3"));
        // Indexed under the new id, so the next sweep finds it by id.
        assert_eq!(
            index.lookup(id).await.unwrap().as_deref(),
            Some("Coldplay/Fix You.mp3")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_same_song_whose_file_is_gone_is_not_linked() {
        let (index, dir) = temp_index("same-gone").await;
        let ctx = LibraryContext::new(&dir);
        let songs = LibrarySongs::from_rows(&[SongRow {
            file: "Coldplay/Gone.mp3".into(),
            artist: "Coldplay".into(),
            title: "Fix You".into(),
            duration: 200.0,
            isrc: String::new(),
        }]);
        let track = spotify_song("4uLU6hMCjMI75M1A2tKUQC", "Fix You", "Coldplay");
        assert!(
            same_song_in_library(&index, &ctx, &track, &songs)
                .await
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failing_track_still_waiting_is_skipped() {
        let future = Utc::now() + chrono::TimeDelta::hours(1);
        let waiting: HashMap<String, DateTime<Utc>> =
            [("b".to_string(), future)].into_iter().collect();
        let kept = without_waiting(vec![song("a"), song("b")], &waiting);
        assert_eq!(
            kept.iter().map(|t| t.song_id.as_str()).collect::<Vec<_>>(),
            ["a"]
        );
    }

    #[test]
    fn nothing_waits_when_no_track_is_failing() {
        let tracks = vec![song("a"), song("b")];
        let kept = without_waiting(tracks.clone(), &HashMap::new());
        assert_eq!(kept, tracks);
    }
}
