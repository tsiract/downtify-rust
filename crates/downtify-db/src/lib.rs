//! Downtify persistence abstraction (DATA-00).
//!
//! One data-access layer every store sits on, so no store branches on the
//! backend except through the helpers here:
//!
//! - [`group`] — the six store groups and their SQLite files;
//! - [`backend`] — presence-based backend selection and connection settings;
//! - [`pool`] — the [`Db`] handle, per-group SQLite pools and the shared
//!   PostgreSQL pool;
//! - [`dialect`] — the single placeholder syntax and the dialect helpers;
//! - [`migrate`] — the versioned migration runner for the server backend;
//! - [`batching`] — bounded write batching;
//! - [`time`] — the UTC ISO-8601 timestamp shape every store persists.
//!
//! Embedded SQLite is the default; PostgreSQL is optional behind the same
//! presence-based runtime switch (DATA-00-1).

pub mod backend;
pub mod batching;
pub mod conn;
pub mod crypto;
pub mod dialect;
pub mod error;
pub mod group;
pub mod migrate;
pub mod pool;
pub mod store;
pub mod time;

pub use backend::{Backend, DatabaseSettings, UrlSource};
pub use conn::{AnyRow, Conn, Value};
pub use crypto::{hash_password, verify_password};
pub use error::{DbError, Result};
pub use group::{GROUPS, StoreGroup};
pub use migrate::Migration;
pub use pool::Db;
pub use store::{
    ActivityLog, AuthStore, DownloadJob, DownloadLog, FailedJob, JobInput, LibrarySync,
    LibraryUpgradeStore, LogEntry, LyricsOutcome, QueueStore, SlskdMisses, Stores, SubsonicStore,
    SyncInput, TrafficCounters, UpgradeCheck, UpgradeCounts, UpgradeJob, UpgradeRun,
    check_is_fresh, lyrics_outcome,
};
