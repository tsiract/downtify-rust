//! The stores: one module per group of tables, all on the shared [`Db`] handle.
//!
//! - [`auth`] (DATA-03): accounts, web sessions, paired devices and Subsonic app
//!   passwords;
//! - [`album_editions`] (API-07-07): the editions a catalogue lists for each
//!   library album, kept between Doctor checks;
//! - [`compilation_marks`] (API-08): the albums whose compilation status an
//!   admin set by hand, kept for their later downloads;
//! - [`activity`] (DATA-04): the audit log and the per-user traffic counters;
//! - [`downloads`] (DATA-01-3): the download queue, its failed jobs, the queue
//!   switch and the download log;
//! - [`file_providers`] (DATA-01): which provider fetched each library file;
//! - [`usage_snapshots`] (DATA-01): the library's size once a day;
//! - [`music_videos`] (DATA-01-3): which video belongs to which song, and the
//!   videos looked up but not saved yet;
//! - [`playlists`] (DATA-01): Library playlists, their tracks, their shares and
//!   each viewer's own opt-out and favourites;
//! - [`likes`] (DATA-01): the heart on a library file, per account;
//! - [`play_history`] (DATA-01): each account's plays, for the Stats page and
//!   the play counts Subsonic apps show;
//! - [`library_sync`] (DATA-01-10): stable track ids and the change feed clients
//!   sync their library from;
//! - [`library_upgrade`] (DEV-23): a library upgrade's runs, its queued tracks
//!   and the per-track check history;
//! - [`saved_links`] (DATA-01, API-09-10…12): the playlist and album links an
//!   account keeps to stream, per account;
//! - [`slskd_misses`] (API-16): why slskd wasn't used, one row per fall-through;
//! - [`storage_quota`] (API-18): each account's download quota and the default;
//! - [`subsonic`] (DATA-03-5): the Subsonic app-password bridge on top of the
//!   auth store;
//! - [`subsonic_annotations`] (DATA-03-5): what Subsonic apps keep per account —
//!   album/artist stars, ratings and the saved play queue;
//! - [`track_owners`] (DATA-01): who put each library file on the server.
//!
//! [`Stores`] bundles them over one persistence handle so the server wires them
//! up once.

pub mod activity;
pub mod album_editions;
pub mod auth;
pub mod compilation_marks;
pub mod downloads;
pub mod file_providers;
pub mod library_sync;
pub mod library_upgrade;
pub mod likes;
pub mod music_videos;
pub mod play_history;
pub mod playlists;
pub mod saved_links;
pub mod slskd_misses;
pub mod storage_quota;
pub mod subsonic;
pub mod subsonic_annotations;
pub mod track_owners;
pub mod usage_snapshots;

pub use activity::{
    ActivityEntry, ActivityLog, ActivityPage, ActivityRecord, TrafficCounters, TrafficTotals,
};
pub use album_editions::AlbumEditions;
pub use auth::{AuthError, AuthResult, AuthStore, Device, DevicePrincipal, PublicUser};
pub use compilation_marks::{CompilationMarks, CompilationOverride, MarkedAlbum};
pub use downloads::{DownloadJob, DownloadLog, FailedJob, LogEntry, QueueStore};
pub use file_providers::{FOLDER, FileProviders, ProviderDetails, guess_provider};
pub use library_sync::{ChangeSet, LibrarySync, SyncInput, SyncTrack, TOMBSTONE_DAYS};
pub use library_upgrade::{
    JOB_DONE, JOB_FAILED, JOB_QUEUED, JOB_RUNNING, JOB_SKIPPED, JobInput, LibraryUpgradeStore,
    LyricsOutcome, STATE_CANCELLED, STATE_DONE, STATE_PAUSED, STATE_READY, STATE_RUNNING,
    STATE_SCANNING, UpgradeCheck, UpgradeCounts, UpgradeJob, UpgradeRun, check_is_fresh,
    lyrics_outcome,
};
pub use likes::{LIKED_PLAYLIST_NAME, LikeRow, LikedTracks, is_liked_playlist};
pub use music_videos::{MusicVideo, MusicVideos, SavedVideo, VideoFind};
pub use play_history::{FirstPlay, PlayCount, PlayHistory, PlayRow};
pub use playlists::{
    CatalogTrackRow, Playlist, PlaylistRow, PlaylistTrack, Playlists, ROLE_EDITOR, ROLE_VIEWER,
    VISIBILITIES, valid_visibility,
};
pub use saved_links::{
    MAX_SAVED_LINKS, MAX_URL_LENGTH, SOURCE_DEEZER, SOURCE_SPOTIFY, SOURCE_YOUTUBE, SavedLinkRow,
    SavedLinks, SavedLinksFull,
};
pub use slskd_misses::SlskdMisses;
pub use storage_quota::{QuotaError, StorageQuotas};
pub use subsonic::{SubsonicPrincipal, SubsonicStore};
pub use subsonic_annotations::{Note, SavedQueue, SubsonicAnnotations};
pub use track_owners::{OwnedRow, TrackOwners};
pub use usage_snapshots::UsageSnapshots;

use crate::error::Result;
use crate::pool::Db;

/// Every store over one persistence handle.
#[derive(Clone)]
pub struct Stores {
    /// Accounts, sessions, devices and Subsonic app passwords.
    pub auth: AuthStore,
    /// The editions a catalogue lists for each library album (API-07-07).
    pub album_editions: AlbumEditions,
    /// The albums whose compilation status an admin set by hand (API-08).
    pub compilation_marks: CompilationMarks,
    /// The audit log.
    pub activity: ActivityLog,
    /// The per-user traffic counters.
    pub traffic: TrafficCounters,
    /// The download queue and its switch (DATA-01-3).
    pub queue: QueueStore,
    /// The download log (DATA-01-3).
    pub downloads: DownloadLog,
    /// Which provider fetched each library file (DATA-01).
    pub file_providers: FileProviders,
    /// The library's size once a day (DATA-01).
    pub usage_snapshots: UsageSnapshots,
    /// Which video belongs to which song (DATA-01-3).
    pub music_videos: MusicVideos,
    /// Library playlists, their tracks and their sharing (DATA-01).
    pub playlists: Playlists,
    /// The liked library files, per account (DATA-01).
    pub likes: LikedTracks,
    /// Each account's play history (DATA-01).
    pub play_history: PlayHistory,
    /// Stable track ids and the change feed clients sync from (DATA-01-10).
    pub library_sync: LibrarySync,
    /// A library upgrade's runs, its queued tracks and the per-track checks
    /// (DEV-23).
    pub library_upgrade: LibraryUpgradeStore,
    /// The saved playlist/album links, per account (DATA-01).
    pub saved_links: SavedLinks,
    /// Why slskd wasn't used: the fall-through reasons, per download (API-16).
    pub slskd_misses: SlskdMisses,
    /// Each account's download quota and the default (API-18).
    pub storage_quotas: StorageQuotas,
    /// The Subsonic app-password bridge.
    pub subsonic: SubsonicStore,
    /// What Subsonic apps keep per account: stars, ratings and the play queue.
    pub subsonic_annotations: SubsonicAnnotations,
    /// Who put each library file on the server (DATA-01).
    pub track_owners: TrackOwners,
}

impl Stores {
    /// Build every store over `db`.
    pub fn new(db: Db) -> Self {
        Stores {
            auth: AuthStore::new(db.clone()),
            album_editions: AlbumEditions::new(db.clone()),
            compilation_marks: CompilationMarks::new(db.clone()),
            activity: ActivityLog::new(db.clone()),
            traffic: TrafficCounters::new(db.clone()),
            queue: QueueStore::new(db.clone()),
            downloads: DownloadLog::new(db.clone()),
            file_providers: FileProviders::new(db.clone()),
            usage_snapshots: UsageSnapshots::new(db.clone()),
            music_videos: MusicVideos::new(db.clone()),
            playlists: Playlists::new(db.clone()),
            likes: LikedTracks::new(db.clone()),
            play_history: PlayHistory::new(db.clone()),
            library_sync: LibrarySync::new(db.clone()),
            library_upgrade: LibraryUpgradeStore::new(db.clone()),
            saved_links: SavedLinks::new(db.clone()),
            slskd_misses: SlskdMisses::new(db.clone()),
            storage_quotas: StorageQuotas::new(db.clone()),
            subsonic: SubsonicStore::new(db.clone()),
            subsonic_annotations: SubsonicAnnotations::new(db.clone()),
            track_owners: TrackOwners::new(db),
        }
    }

    /// Create every file-backend schema. On PostgreSQL the migration runner owns
    /// the schema, so this is a no-op there.
    pub async fn ensure_schemas(&self) -> Result<()> {
        self.auth.ensure_schema().await?;
        self.album_editions.ensure_schema().await?;
        self.compilation_marks.ensure_schema().await?;
        self.activity.ensure_schema().await?;
        self.traffic.ensure_schema().await?;
        self.queue.ensure_schema().await?;
        self.downloads.ensure_schema().await?;
        self.file_providers.ensure_schema().await?;
        self.usage_snapshots.ensure_schema().await?;
        self.music_videos.ensure_schema().await?;
        self.playlists.ensure_schema().await?;
        self.likes.ensure_schema().await?;
        self.play_history.ensure_schema().await?;
        self.library_sync.ensure_schema().await?;
        self.library_upgrade.ensure_schema().await?;
        self.saved_links.ensure_schema().await?;
        self.slskd_misses.ensure_schema().await?;
        self.storage_quotas.ensure_schema().await?;
        self.subsonic_annotations.ensure_schema().await?;
        self.track_owners.ensure_schema().await?;
        Ok(())
    }
}
