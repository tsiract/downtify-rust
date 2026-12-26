//! Conversion and tagging (`RG-STEP-06`, `RES-03` … `RES-06`).
//!
//! The Rust home of the Python `downtify/tagging/` package and the tagging /
//! naming half of `downtify/downloads/downloader.py` plus
//! `downtify/playlists/m3u.py` (`TA-207`). It owns:
//!
//! * [`naming`] — the output template, the artist/album placement and the
//!   case-matching that keeps a case-sensitive disk tidy (`RULE-16`/`RULE-17`);
//! * [`tags`] — writing the metadata frames per container (ID3 / Vorbis / MP4)
//!   with `lofty`, and embedding the cover and lyrics (`RULE-15`);
//! * [`lyrics`] — the keyless provider chain lrclib → NetEase → Kugou
//!   (`RES-04`, `INT-05`);
//! * [`cover`] — the cover-art sources and the "largest wins" selection
//!   (`RES-05`, `INT-06`);
//! * [`cover_variants`] — the bigger copies of a playlist picture its
//!   service doesn't list (`RES-05`);
//! * [`cover_upgrade`] — the saved-pictures records and the "replace vs keep"
//!   rule for a saved playlist picture (`RES-05`);
//! * [`metadata_edit`] — the checked field list of a manual Edit (`RES-03`);
//! * [`identity`] — the recording identity, ISRC (`RES-06`, `INT-07`);
//! * [`replaygain`] / [`loudness`] — the EBU R128 measurement and the
//!   ReplayGain 2.0 tags written from it;
//! * [`true_quality`] — a file's real quality from its frequency cutoff and
//!   encoder signature, not its header (`UP-09`);
//! * [`m3u`] — the per-playlist M3U writer (`CAP-05`).
//!
//! **No MusicBrainz id is ever written** — only the release type, under the
//! MusicBrainz Album Type name the taggers use.

pub mod advisory;
pub mod cover;
pub mod cover_art;
pub mod cover_upgrade;
pub mod cover_variants;
pub mod error;
pub mod image_size;
pub mod isrc;
pub mod lyrics;
pub mod m3u;
pub mod metadata_edit;
pub mod naming;
pub mod tags;
pub mod true_quality;

pub use error::{Result, TaggingError};
