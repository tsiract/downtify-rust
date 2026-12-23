//! The "explicit" mark of a song, as it is stored in an audio file.
//!
//! Spotify, YouTube Music and Deezer all say whether a song has explicit
//! lyrics. Downtify keeps that in the file itself, the way iTunes does and the
//! media servers that read it (Navidrome among them) expect: the `rtng` atom
//! in MP4 (1 = explicit, 2 = clean) and an `ITUNESADVISORY` text everywhere
//! else - a `TXXX` frame in ID3, a comment in Vorbis, FLAC and Opus.
//!
//! Only the explicit mark is written: a song the service doesn't flag is left
//! as it is, since nobody has said it is clean.
//!
//! Ports `downtify/tagging/content_advisory.py`.

/// The ID3/Vorbis tag name the advisory is stored under.
pub const ADVISORY_TAG: &str = "ITUNESADVISORY";

/// The MP4 atom the advisory is stored under.
pub const MP4_ADVISORY_ATOM: &str = "rtng";

/// What gets written for an explicit song.
pub const ADVISORY_EXPLICIT: &str = "1";

/// What marks one when read: 1, and the older 4. (2 is "clean".)
pub fn is_explicit_value(value: &str) -> bool {
    matches!(value, "1" | "4")
}
