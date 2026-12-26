//! The playlist monitor (`RG-STEP-08`, `CAP-08`, `TA-209`).
//!
//! The Rust home of the Python `downtify/monitor/` package. It owns:
//!
//! * [`retry_backoff`] — how long a failing watch song waits before its next
//!   try: a quarter of the time it has been failing, at least `MIN_WAIT` and at
//!   most `MAX_WAIT`, **never given up on**; the waits start over when Downtify
//!   or yt-dlp changes (`FAIL-205` … `FAIL-208`);
//! * [`reconcile_log`] — the hourly sweep's results, kept across restarts, and
//!   the *held* sweep that waits for an admin when a folder looks away rather
//!   than deleted (`FAIL-209`, `FAIL-210`, `OPS-09`);
//! * [`watch`] — the watch model (`to_dict()` drops the private
//!   `baseline_pending`), its kind/source and the due-time scheduling that snaps
//!   whole-day intervals to `DOWNTIFY_MONITOR_SYNC_TIME` (`RULE-24`, `OPS-08`);
//! * [`check_budget`] — how long one scheduled check may spend starting
//!   downloads before the watch waits for the next sweep (`OPS-08`, `RULE-25`);
//! * [`monitor_loop`] — the 60 s sweep: it lists the watches, checks each one
//!   that is due (skipping the disabled, the settled Spotify watches and the
//!   companion-managed mixes) and suppresses a watch while no downloader is
//!   ready (`RULE-24`, `OPS-08`);
//! * [`reconcile`] — the hourly sweep that forgets a watch's downloaded song
//!   once its file is gone, and the held sweep that waits for an admin when a
//!   folder looks away rather than deleted (`FAIL-209`, `FAIL-210`, `OPS-09`);
//! * [`playlists`] — reading a watched playlist's songs and current name off
//!   its public service, and the names noted in [`playlist_names`] so a check
//!   can notice a playlist was renamed on its source (`RULE-24`);
//! * [`store`] — the `monitor` database: the watches themselves, what each has
//!   downloaded and which releases an artist watch has already dealt with;
//! * [`wanted`] — the "Wanted" list: what the artist watches still miss, across
//!   artists, behind "check all" / "download missing" (`API-13-27`,
//!   `RG-STEP-08`).
//!
//! The crate depends on `downtify-core`, `downtify-db`, `downtify-sources`
//! (the link classifiers a watch's source is read off), `downtify-download` and
//! `downtify-library`, so it stays independently testable.

pub mod artist_catalogue;
pub mod artist_release_store;
pub mod artist_suggestions;
pub mod check_budget;
pub mod discovery_rotation;
pub mod download_policy;
pub mod inventory;
pub mod monitor_loop;
pub mod playlist_names;
pub mod playlists;
pub mod reconcile;
pub mod reconcile_log;
pub mod release_files;
pub mod retry_backoff;
pub mod store;
pub mod wanted;
pub mod watch;
pub mod watch_cover;
pub mod watch_history;
pub mod watch_progress;
pub mod watch_reads;
pub mod watch_stats;

pub use artist_catalogue::{
    ArtistCatalogue, CHOICES, CatalogueRow, CatalogueTrack, LibrarySongs, catalogue_view,
    musicbrainz_kind_names, musicbrainz_kinds_from,
};
pub use artist_release_store::ArtistReleaseStore;
pub use artist_suggestions::{LISTEN_HALF_LIFE_DAYS, artist_candidates, artist_suggestions};
pub use check_budget::{CheckBudget, budget_spent, checked_now, start_budget, with_budget};
// The queue switch the sweeps read, re-exported so a caller of
// [`reconcile_downloaded_tracks`] or [`monitor_loop`] need not depend on
// `downtify-download` directly.
pub use discovery_rotation::{DiscoveryRotation, Navidrome, SongFacts, decide};
pub use download_policy::{
    Attempt, DownloadPolicy, Exclusion, PolicyError, PolicySong, Recording, Suppression,
};
pub use downtify_download::QueuePause;
pub use inventory::{
    ReleaseTracks, TracklistFuture, credited_release, source_tracks, take_inventory,
};
pub use monitor_loop::{EngineFuture, WatchEngine, monitor_loop};
pub use playlists::{
    fetch_playlist, fetch_playlist_named, fetch_playlist_tracks, parse_playlist_url,
};
pub use reconcile::{ReconcileRoots, forgotten_rows, reconcile_downloaded_tracks, reconcile_loop};
pub use reconcile_log::{ReconcileLog, ReconcileStatus};
pub use release_files::matches_release;
pub use retry_backoff::{MAX_WAIT, MIN_WAIT, WAIT_SHARE};
pub use store::{HeldTrack, MissingFile, MonitorStore, WatchUpdate};
pub use wanted::{artist_releases, artist_watches, wanted_view};
pub use watch::{
    KIND_ARTIST, KIND_PLAYLIST, KIND_PODCAST, MONITOR_LOOP_INTERVAL, MonitoredPlaylist,
    RECONCILE_LOOP_INTERVAL, SOURCE_DEEZER, SOURCE_LISTENBRAINZ, SOURCE_MUSICBRAINZ,
    SOURCE_SPOTIFY, SOURCE_YOUTUBE_MUSIC, WATCH_CHECK_BUDGET_SECONDS,
};
pub use watch_cover::{
    cover_file_path, fetch_playlist_cover_url, saved_watch_cover, watch_cover_url,
};
pub use watch_history::{
    EventFilter, Holding, OUTCOME_DOWNLOADED, OUTCOME_LINKED, OUTCOME_UNKNOWN, WatchEvent,
    WatchFailure, WatchHistoryStore,
};
pub use watch_progress::{
    Progress, add_up, artist_progress, held_by_watch, playlist_progress, progress_row,
    repeats_by_watch,
};
pub use watch_reads::{ALERT_AFTER, Emit, WatchReads, note_failure, note_ok, reads};
pub use watch_stats::{
    DEFAULT_DAYS, MAX_DAYS, bucket_days_for, clamp_days, provenance, watch_stats,
};
