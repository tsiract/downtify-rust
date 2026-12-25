//! Source resolution and the sound-quality model (`RG-STEP-04`).
//!
//! The Rust home of the Python `downtify/sources/` package (TA-205). Two
//! halves live here:
//!
//! * the pure, I/O-free core — the audio format table shared by the "formats to
//!   avoid" setting and the Doctor's conversion ([`audio_formats`]), the slskd
//!   quality ladder the download steps walk ([`quality_ladder`]), the audio
//!   matching core ([`matching`]: title/artist resemblance, version-variant
//!   rejection and the closest-duration pick) and the link classification
//!   helpers ([`urls`]);
//! * the network providers that talk to the metadata and alternative-source
//!   services (`RES-01`, `RES-09`, `RES-17`), one module per provider so a
//!   provider change stays local (TA-103).

pub use error::{Result as SourceResult, SourceError};

pub mod apple_music;
pub mod artist_profile;
pub mod audio_formats;
pub mod buy_links;
pub mod cookie_refresh;
pub mod cookies;
pub mod deemix;
pub mod deezer;
pub mod error;
pub mod http;
pub mod itunes;
pub mod matching;
pub mod music_video;
pub mod musicbrainz;
pub mod providers;
pub mod quality_ladder;
pub mod slskd;
pub mod slskd_outage;
pub mod song;
pub mod soundcloud;
pub mod spotify;
pub mod spotify_hashes;
pub mod urls;
pub mod ytdlp_boot;
pub mod ytdlp_deno;
pub mod ytdlp_runtime;
pub mod ytmusic;
pub mod ytmusic_artists;
pub mod ytmusic_auth;
pub mod ytmusic_search;
