//! The Subsonic / OpenSubsonic bridge: the wire format and the call model.
//!
//! This is the server-side half of `downtify/subsonic/`. [`protocol`] owns the
//! response envelope, the error codes and the XML/JSON/JSONP output (a Rust port
//! of `downtify/subsonic/protocol.py`); [`params`] owns the request parameters
//! of a `/rest/<method>` call (the query string plus a form POST's body), a Rust
//! port of `Params` in `downtify/web/routes/subsonic.py`; [`index`] owns the id
//! scheme and the library as songs, albums, artists and genres; [`views`]
//! turns those rows into the `Child`/`AlbumID3`/`ArtistID3` objects an app reads
//! (the two halves of `downtify/subsonic/{index,views}.py`); and [`service`] is
//! what acts for one request — the index it may browse and its account's likes,
//! plays and notes (a Rust port of `downtify/services/subsonic.py`).
//!
//! The routes themselves live in [`crate::routes::subsonic`].

pub mod index;
pub mod params;
pub mod protocol;
pub mod service;
pub mod views;
