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
//! * **The library-hit branch of `_split_new_tracks`** (a new track the library
//!   already holds is recorded as `OUTCOME_LINKED` instead of downloaded) — it
//!   needs the track index and a library snapshot keyed by file, which
//!   `AppState` carries no handle to yet; every new track is downloaded instead.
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
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::json;

use downtify_db::DownloadJob;
use downtify_download::DownloadQueue;
use downtify_download::progress::STATUS_QUEUED;
use downtify_download::queue::JobOutcome;
use downtify_monitor::monitor_loop::{EngineFuture, WatchEngine};
use downtify_monitor::retry_backoff::{Backoff, Failure};
use downtify_monitor::watch::{KIND_PLAYLIST, MonitoredPlaylist};
use downtify_monitor::watch_history::FailedSong;
use downtify_monitor::{
    MonitorStore, OUTCOME_DOWNLOADED, WatchFailure, WatchUpdate, budget_spent, checked_now,
    fetch_playlist_named, note_failure, note_ok, start_budget,
};
use downtify_sources::song::Song;

use crate::downloads_service::JobRegistry;
use crate::state::AppState;
use crate::ws::Hub;

/// The live monitor engine: everything a watch check needs.
#[derive(Clone)]
pub struct MonitorEngine {
    store: Arc<MonitorStore>,
    downloads: Arc<JobRegistry>,
    queue: Arc<DownloadQueue>,
    hub: Hub,
    backoff: Arc<Backoff>,
}

impl MonitorEngine {
    /// Build the engine over the running application's state.
    pub fn new(state: &AppState) -> Self {
        MonitorEngine {
            store: Arc::clone(&state.monitor),
            downloads: Arc::clone(&state.downloads),
            queue: Arc::clone(&state.queue),
            hub: state.hub.clone(),
            backoff: Arc::clone(&state.backoff),
        }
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

        // 3. Keep the songs the watch does not hold yet.
        let known = self
            .store
            .get_track_filenames(watch.id)
            .await
            .map_err(|error| error.to_string())?;
        let new_tracks = new_tracks(&tracks, &known);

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
        let watch = watch.clone();
        Box::pin(self.check_watch_owned(watch))
    }
}

/// The tracks of *tracks* the watch does not already hold: a track with no id is
/// dropped, one the watch recorded is skipped (`_split_new_tracks`).
fn new_tracks(tracks: &[Song], known: &HashMap<String, Option<String>>) -> Vec<Song> {
    tracks
        .iter()
        .filter(|track| !track.song_id.is_empty() && !known.contains_key(&track.song_id))
        .cloned()
        .collect()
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

    fn known(pairs: &[(&str, Option<&str>)]) -> HashMap<String, Option<String>> {
        pairs
            .iter()
            .map(|(id, file)| (id.to_string(), file.map(str::to_string)))
            .collect()
    }

    #[test]
    fn a_track_the_watch_already_holds_is_not_new() {
        let tracks = vec![song("a"), song("b"), song("c")];
        let found = new_tracks(&tracks, &known(&[("b", Some("Artist - Song b.mp3"))]));
        assert_eq!(
            found.iter().map(|t| t.song_id.as_str()).collect::<Vec<_>>(),
            ["a", "c"]
        );
    }

    #[test]
    fn a_track_without_an_id_is_left_out() {
        let tracks = vec![song("a"), song("")];
        let found = new_tracks(&tracks, &HashMap::new());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].song_id, "a");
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
