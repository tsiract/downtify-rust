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
//! * [`identity`] — the recording identity, ISRC (`RES-06`, `INT-07`);
//! * [`replaygain`] / [`loudness`] — the EBU R128 measurement and the
//!   ReplayGain 2.0 tags written from it;
//! * [`m3u`] — the per-playlist M3U writer (`CAP-05`).
//!
//! **No MusicBrainz id is ever written** — only the release type, under the
//! MusicBrainz Album Type name the taggers use.

pub mod advisory;
pub mod cover;
pub mod cover_art;
pub mod error;
pub mod image_size;
pub mod isrc;
pub mod lyrics;
pub mod m3u;
pub mod naming;
pub mod tags;

pub use error::{Result, TaggingError};
