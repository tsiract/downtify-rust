//! Source resolution and the sound-quality model (`RG-STEP-04`).
//!
//! The pure, I/O-free half of the Python `downtify/sources/` package: the audio
//! format table shared by the "formats to avoid" setting and the Doctor's
//! conversion, and the slskd quality ladder the download steps walk. The link
//! resolution and metadata providers that do network I/O live in
//! `downtify-sources`/`downtify-db`-style modules as later slices land.

pub mod audio_formats;
pub mod quality_ladder;
