//! The library catalog (`RG-STEP-06`, `CAP-06`).
//!
//! The Rust home of the Python `downtify/library/` catalog half (`TA-208`).
//! The catalog is keyed by a content key, not a path, so a move never creates
//! a duplicate row (`DATA-01`); external folders are scanned in place and
//! de-duplicated; admin-hidden items stay invisible to non-admins and survive
//! moves.

pub mod cache_keys;
pub mod catalog;
pub mod csv_import;
pub mod error;
pub mod external;
pub mod library_context;
pub mod matcher;
pub mod metadata;
pub mod metadata_cache;
pub mod music_video;
pub mod reconcile;
pub mod track_index;
pub mod video_posters;
pub mod visibility;

pub use error::{LibraryError, Result};
