//! The library catalog (`RG-STEP-06`, `CAP-06`).
//!
//! The Rust home of the Python `downtify/library/` catalog half (`TA-208`).
//! The catalog is keyed by a content key, not a path, so a move never creates
//! a duplicate row (`DATA-01`); external folders are scanned in place and
//! de-duplicated; admin-hidden items stay invisible to non-admins and survive
//! moves.

pub mod account_stats;
pub mod acoustid;
pub mod album_completion;
pub mod album_covers;
pub mod cache_keys;
pub mod catalog;
pub mod compilation;
pub mod cover_check;
pub mod csv_import;
pub mod error;
pub mod external;
pub mod isrc_lookup;
pub mod library_context;
pub mod library_only;
pub mod low_bitrate;
pub mod matcher;
pub mod metadata;
pub mod metadata_cache;
pub mod music_video;
pub mod reconcile;
pub mod songs;
pub mod storage_forecast;
pub mod storage_scan;
pub mod sync;
pub mod track_index;
pub mod trash;
pub mod upgrade;
pub mod usage;
pub mod video_posters;
pub mod visibility;
pub mod year_recap;

pub use error::{LibraryError, Result};
