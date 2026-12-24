//! The stores: one module per group of tables, all on the shared [`Db`] handle.
//!
//! - [`auth`] (DATA-03): accounts, web sessions, paired devices and Subsonic app
//!   passwords;
//! - [`activity`] (DATA-04): the audit log and the per-user traffic counters;
//! - [`downloads`] (DATA-01-3): the download queue, its failed jobs, the queue
//!   switch and the download log;
//! - [`music_videos`] (DATA-01-3): which video belongs to which song, and the
//!   videos looked up but not saved yet;
//! - [`subsonic`] (DATA-03-5): the Subsonic app-password bridge on top of the
//!   auth store.
//!
//! [`Stores`] bundles them over one persistence handle so the server wires them
//! up once.

pub mod activity;
pub mod auth;
pub mod downloads;
pub mod music_videos;
pub mod subsonic;

pub use activity::{
    ActivityEntry, ActivityLog, ActivityPage, ActivityRecord, TrafficCounters, TrafficTotals,
};
pub use auth::{AuthError, AuthResult, AuthStore, Device, DevicePrincipal, PublicUser};
pub use downloads::{DownloadJob, DownloadLog, FailedJob, LogEntry, QueueStore};
pub use music_videos::{MusicVideo, MusicVideos, SavedVideo, VideoFind};
pub use subsonic::{SubsonicPrincipal, SubsonicStore};

use crate::error::Result;
use crate::pool::Db;

/// Every store over one persistence handle.
#[derive(Clone)]
pub struct Stores {
    /// Accounts, sessions, devices and Subsonic app passwords.
    pub auth: AuthStore,
    /// The audit log.
    pub activity: ActivityLog,
    /// The per-user traffic counters.
    pub traffic: TrafficCounters,
    /// The download queue and its switch (DATA-01-3).
    pub queue: QueueStore,
    /// The download log (DATA-01-3).
    pub downloads: DownloadLog,
    /// Which video belongs to which song (DATA-01-3).
    pub music_videos: MusicVideos,
    /// The Subsonic app-password bridge.
    pub subsonic: SubsonicStore,
}

impl Stores {
    /// Build every store over `db`.
    pub fn new(db: Db) -> Self {
        Stores {
            auth: AuthStore::new(db.clone()),
            activity: ActivityLog::new(db.clone()),
            traffic: TrafficCounters::new(db.clone()),
            queue: QueueStore::new(db.clone()),
            downloads: DownloadLog::new(db.clone()),
            music_videos: MusicVideos::new(db.clone()),
            subsonic: SubsonicStore::new(db),
        }
    }

    /// Create every file-backend schema. On PostgreSQL the migration runner owns
    /// the schema, so this is a no-op there.
    pub async fn ensure_schemas(&self) -> Result<()> {
        self.auth.ensure_schema().await?;
        self.activity.ensure_schema().await?;
        self.traffic.ensure_schema().await?;
        self.queue.ensure_schema().await?;
        self.downloads.ensure_schema().await?;
        self.music_videos.ensure_schema().await?;
        Ok(())
    }
}
