//! The library upgrade: repairing a library in place instead of re-downloading
//! it (`DEV-23`, `UP-09`).
//!
//! The Rust home of `downtify/upgrade/runner.py`'s pure core. A library built
//! up over releases carries whatever each Downtify version could do at the
//! time — covers at the smallest size a source offered, no lyrics, tags missing
//! an album or a year. Rather than fetch every file again, an upgrade looks at
//! what is on disk and repairs only what is actually behind.
//!
//! Three categories are handled by default, all of them tag writes:
//! `artwork` (a bigger cover), `lyrics` (fill in missing lyrics) and `metadata`
//! (re-read album, album artist, release date and track number). Several more
//! are opt-in, each a run of its own: `isrc` and `acoustid` (the recording's
//! ISRC), `replaygain` (a ReplayGain track gain) and the two music-video steps.
//!
//! This module holds the parts that need no I/O — the category table, the
//! options a request is clamped into, what counts as a finding, the song a
//! track describes and the scan summary — plus the safe file replacement
//! every write goes through (work on a copy beside the original, verify it,
//! and only then move it into place) and the two pickers that choose the
//! new cover ([`pick_artwork`]) and the new lyrics ([`pick_lyrics`]) — the
//! only work here that talks to the network. The queue itself lives in
//! `downtify-db` (`library_upgrade`); the per-track work and the run loop
//! follow in the runner slice.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value as Json, json};

use lofty::file::AudioFile;

use tracing::{debug, error, info, warn};

use downtify_core::paths::locate_library_file;
use downtify_db::store::{
    JOB_DONE, JOB_FAILED, JOB_SKIPPED, LibraryUpgradeStore, MusicVideos, STATE_CANCELLED,
    STATE_DONE, STATE_PAUSED, STATE_READY, STATE_RUNNING, STATE_SCANNING, UpgradeRun,
    lyrics_outcome,
};
use downtify_db::{JobInput, UpgradeCheck, check_is_fresh};
use downtify_sources::http::HttpClient;
use downtify_sources::song::Song;
use downtify_tagging::cover::{ARTWORK_SOURCES, PREFERENCE_HIGHEST, best_cover, current_cover};
use downtify_tagging::isrc;
use downtify_tagging::lyrics::{
    LrcSettings, Lyrics, LyricsCache, fetch as fetch_lyrics, has_synced_lyrics, lrc_path_for,
    read_track_lyrics, write_to_file,
};
use downtify_tagging::tags::{TagFields, embed_metadata};

use tokio::task::JoinHandle;

use crate::cache_keys::file_content_key;
use crate::catalog::Entry;
use crate::library_context::{LibraryContext, UPGRADE_STAGING_MARKER, list_library_entries};
use crate::music_video::KIND_LYRIC;

// ── Categories ────────────────────────────────────────────────────────
/// Replace a cover smaller than the target with the largest one a source has.
pub const CATEGORY_ARTWORK: &str = "artwork";
/// Fill in lyrics for tracks that have none.
pub const CATEGORY_LYRICS: &str = "lyrics";
/// Re-read the track's album, album artist, release date and track number.
pub const CATEGORY_METADATA: &str = "metadata";
/// Add the recording's ISRC to files without one. Opt-in.
pub const CATEGORY_ISRC: &str = "isrc";
/// Sent with `isrc`: look the ISRCs up and list them, write nothing.
pub const ISRC_LOOKUP_ONLY: &str = "isrc_lookup";
/// Identify files without an ISRC by their sound, and add the confirmed one.
pub const CATEGORY_ACOUSTID: &str = "acoustid";
/// Sent with `acoustid`: list what each file sounds like, write nothing.
pub const ACOUSTID_LOOKUP_ONLY: &str = "acoustid_lookup";
/// Add a ReplayGain track gain to files without one. Opt-in.
pub const CATEGORY_REPLAYGAIN: &str = "replaygain";
/// Music videos for songs that have none: look each one up, download nothing.
pub const CATEGORY_VIDEO_LOOKUP: &str = "music_video_lookup";
/// Save the music videos the look-up step found.
pub const CATEGORY_VIDEO: &str = "music_video";

/// Every category a scan reports on, in the order the UI shows them.
pub const CATEGORIES: [&str; 3] = [CATEGORY_ARTWORK, CATEGORY_LYRICS, CATEGORY_METADATA];

/// Every category the app understands, in request order.
pub const SUPPORTED_CATEGORIES: [&str; 11] = [
    CATEGORY_ARTWORK,
    CATEGORY_LYRICS,
    CATEGORY_METADATA,
    CATEGORY_ISRC,
    ISRC_LOOKUP_ONLY,
    CATEGORY_ACOUSTID,
    ACOUSTID_LOOKUP_ONLY,
    CATEGORY_REPLAYGAIN,
    CATEGORY_VIDEO_LOOKUP,
    CATEGORY_VIDEO,
    "audio",
];

/// The lyrics check made with Time-synced lyrics on, kept apart: a track found
/// to have lyrics before may have only plain ones.
pub const CHECK_LYRICS_SYNCED: &str = "lyrics_synced";
/// Both video steps share one memory: "this song was looked at for a video".
pub const CHECK_VIDEO: &str = "music_video";

/// The default target for a cover's short side, in pixels.
pub const DEFAULT_ARTWORK_MIN_PX: i64 = 1200;
/// How long a check counts as fresh by default.
pub const DEFAULT_RECHECK_DAYS: i64 = 30;

/// The categories whose tally only appears in the summary once a job carries
/// them (the opt-in runs) — see [`summarize`].
const EXTRA_CATEGORIES: [&str; 6] = [
    "audio",
    CATEGORY_ISRC,
    CATEGORY_ACOUSTID,
    CATEGORY_REPLAYGAIN,
    CATEGORY_VIDEO_LOOKUP,
    CATEGORY_VIDEO,
];

/// Name a category's check is remembered under.
pub fn check_key(category: &str, synced_only: bool) -> String {
    if synced_only && category == CATEGORY_LYRICS {
        return CHECK_LYRICS_SYNCED.to_string();
    }
    if category == CATEGORY_VIDEO_LOOKUP || category == CATEGORY_VIDEO {
        return CHECK_VIDEO.to_string();
    }
    category.to_string()
}

// ── Options ───────────────────────────────────────────────────────────
/// What an upgrade run should do, and how picky it should be.
#[derive(Debug, Clone, PartialEq)]
pub struct UpgradeOptions {
    /// The categories to look at.
    pub categories: Vec<String>,
    /// Replace a cover below this size.
    pub artwork_min_px: i64,
    /// Which cover source wins when several offer one ([`PREFERENCE_HIGHEST`]
    /// asks every source and keeps the largest).
    pub artwork_source: String,
    /// How long a check stays fresh, in days.
    pub recheck_days: i64,
    /// Deemix audio replacement mode.
    pub replace_audio_deemix: bool,
    /// Remove only unchanged originals in audio replacement mode.
    pub delete_replaced_audio: bool,
    /// The tracks a look-up or save run was asked to handle by hand.
    pub files: Vec<String>,
    /// Stored path → Deemix recording id, for audio replacement.
    pub deemix_recordings: BTreeMap<String, String>,
    /// Start upgrading the chosen categories as soon as the scan ends.
    pub start_after_scan: bool,
}

impl Default for UpgradeOptions {
    fn default() -> Self {
        UpgradeOptions {
            categories: default_categories(),
            artwork_min_px: DEFAULT_ARTWORK_MIN_PX,
            artwork_source: PREFERENCE_HIGHEST.to_string(),
            recheck_days: DEFAULT_RECHECK_DAYS,
            replace_audio_deemix: false,
            delete_replaced_audio: false,
            files: Vec::new(),
            deemix_recordings: BTreeMap::new(),
            start_after_scan: false,
        }
    }
}

impl UpgradeOptions {
    /// The options as the request body carries them (Python `as_dict`): only
    /// the fields that are set are included, so a stored run reads back the
    /// same way it was created.
    pub fn to_json(&self) -> Json {
        let mut result = Map::new();
        result.insert("categories".into(), json!(self.categories));
        result.insert("artwork_min_px".into(), json!(self.artwork_min_px));
        result.insert("artwork_source".into(), json!(self.artwork_source));
        result.insert("recheck_days".into(), json!(self.recheck_days));
        if self.replace_audio_deemix {
            result.insert("replace_audio_deemix".into(), Json::Bool(true));
            result.insert(
                "delete_replaced_audio".into(),
                Json::Bool(self.delete_replaced_audio),
            );
            if !self.deemix_recordings.is_empty() {
                result.insert("deemix_recordings".into(), json!(self.deemix_recordings));
            }
        }
        if !self.files.is_empty() {
            result.insert("files".into(), json!(self.files));
        }
        if self.start_after_scan {
            result.insert("start_after_scan".into(), Json::Bool(true));
        }
        Json::Object(result)
    }
}

/// The default categories, as a fresh vector.
fn default_categories() -> Vec<String> {
    CATEGORIES.iter().map(|name| name.to_string()).collect()
}

/// Keep the known categories from `raw`, in the canonical order.
///
/// A non-list is the default set. The opt-in runs stand alone: asking for
/// `acoustid`/`isrc`/`replaygain`/a video step never looks at anything else,
/// and asking for both a look-up step and its save step only looks up.
pub fn normalize_categories(raw: Option<&Json>) -> Vec<String> {
    let Some(Json::Array(items)) = raw else {
        return default_categories();
    };
    let wanted: BTreeSet<String> = items.iter().map(json_scalar).collect();
    let has = |name: &str| wanted.contains(name);
    if has(CATEGORY_ACOUSTID) || has(ACOUSTID_LOOKUP_ONLY) {
        return if has(ACOUSTID_LOOKUP_ONLY) {
            vec![
                CATEGORY_ACOUSTID.to_string(),
                ACOUSTID_LOOKUP_ONLY.to_string(),
            ]
        } else {
            vec![CATEGORY_ACOUSTID.to_string()]
        };
    }
    if has(CATEGORY_ISRC) || has(ISRC_LOOKUP_ONLY) {
        return if has(ISRC_LOOKUP_ONLY) {
            vec![CATEGORY_ISRC.to_string(), ISRC_LOOKUP_ONLY.to_string()]
        } else {
            vec![CATEGORY_ISRC.to_string()]
        };
    }
    if has(CATEGORY_REPLAYGAIN) {
        return vec![CATEGORY_REPLAYGAIN.to_string()];
    }
    if has(CATEGORY_VIDEO_LOOKUP) {
        return vec![CATEGORY_VIDEO_LOOKUP.to_string()];
    }
    if has(CATEGORY_VIDEO) {
        return vec![CATEGORY_VIDEO.to_string()];
    }
    let picked: Vec<String> = SUPPORTED_CATEGORIES
        .iter()
        .filter(|name| wanted.contains(**name))
        .map(|name| name.to_string())
        .collect();
    if picked.is_empty() {
        default_categories()
    } else {
        picked
    }
}

/// Build options from a request body, clamped to sane values.
pub fn options_from(payload: &Json) -> UpgradeOptions {
    let mut recordings: BTreeMap<String, String> = BTreeMap::new();
    if let Some(Json::Object(map)) = payload.get("deemix_recordings") {
        for (stored, ident) in map.iter().take(1000) {
            let ident = json_scalar(ident);
            if valid_recording_key(stored) && valid_deemix_id(&ident) {
                recordings.insert(stored.clone(), ident);
            }
        }
    }

    let source = match payload.get("artwork_source") {
        Some(value) if is_truthy(value) => json_scalar(value),
        _ => String::new(),
    };
    let artwork_source = if ARTWORK_SOURCES.contains(&source.as_str()) {
        source
    } else {
        PREFERENCE_HIGHEST.to_string()
    };

    let files = match payload.get("files") {
        Some(Json::Array(items)) => items.iter().take(1000).map(json_scalar).collect(),
        _ => Vec::new(),
    };

    UpgradeOptions {
        categories: normalize_categories(payload.get("categories")),
        artwork_min_px: clamp_int(payload, "artwork_min_px", DEFAULT_ARTWORK_MIN_PX, 100, 3000),
        artwork_source,
        recheck_days: clamp_int(payload, "recheck_days", DEFAULT_RECHECK_DAYS, 0, 3650),
        replace_audio_deemix: is_true(payload.get("replace_audio_deemix")),
        delete_replaced_audio: is_true(payload.get("delete_replaced_audio")),
        deemix_recordings: recordings,
        files,
        start_after_scan: is_true(payload.get("start_after_scan")),
    }
}

/// A stored path a Deemix id may be recorded for: a relative path inside the
/// library that never climbs out of it.
fn valid_recording_key(stored: &str) -> bool {
    if stored.starts_with('/') || stored.starts_with("ext/") || stored.starts_with("slskd/") {
        return false;
    }
    !stored
        .replace('\\', "/")
        .split('/')
        .any(|segment| segment == "..")
}

/// A Deemix recording id: a positive integer written with up to twenty digits.
fn valid_deemix_id(ident: &str) -> bool {
    let bytes = ident.as_bytes();
    if bytes.is_empty() || bytes.len() > 20 {
        return false;
    }
    if !(b'1'..=b'9').contains(&bytes[0]) {
        return false;
    }
    bytes[1..].iter().all(u8::is_ascii_digit)
}

// ── Detection ─────────────────────────────────────────────────────────
/// Tag fields a downloaded track should have but doesn't.
pub fn metadata_gaps(entry: &Entry) -> Vec<String> {
    let mut gaps: Vec<String> = Vec::new();
    if entry.album.trim().is_empty() {
        gaps.push("album".to_string());
    }
    if entry.album_artist.trim().is_empty() {
        gaps.push("album_artist".to_string());
    }
    if entry.year.trim().is_empty() {
        gaps.push("year".to_string());
    }
    if entry.track_number == 0 {
        gaps.push("track_number".to_string());
    }
    gaps
}

/// Whether a track has lyrics: any, or — with `synced_only` — time-synced
/// ones (a `.lrc` sidecar or synced lyrics in its tags). Python `has_lyrics`.
pub fn has_lyrics(path: &Path, settings: &LrcSettings, synced_only: bool) -> bool {
    if synced_only {
        return has_synced_lyrics(path, settings);
    }
    let existing = read_track_lyrics(path, settings, false);
    !existing.synced.is_empty() || !existing.plain.is_empty()
}

/// Which categories this track is behind on (Python `track_findings`).
pub fn track_findings(
    entry: &Entry,
    path: &Path,
    artwork_min_px: i64,
    settings: &LrcSettings,
    synced_only: bool,
) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    if entry.cover_px < artwork_min_px {
        found.push(CATEGORY_ARTWORK.to_string());
    }
    if !has_lyrics(path, settings, synced_only) {
        found.push(CATEGORY_LYRICS.to_string());
    }
    if !metadata_gaps(entry).is_empty() {
        found.push(CATEGORY_METADATA.to_string());
    }
    found
}

// ── The song a track describes ────────────────────────────────────────
/// The file's own tags as a [`Song`] (Python `_song_from_tags`).
pub fn song_from_tags(entry: &Entry) -> Song {
    let artist = entry.artist.clone();
    let artists: Vec<String> = artist
        .split(';')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    // No artist parts at all: the whole (non-empty) artist stands alone.
    let artists = if artists.is_empty() && !artist.is_empty() {
        vec![artist.clone()]
    } else {
        artists
    };
    Song {
        name: entry.title.clone(),
        artists,
        artist,
        album_name: entry.album.clone(),
        album_artist: Some(entry.album_artist.clone()).filter(|value| !value.is_empty()),
        year: entry.year.clone(),
        track_number: Some(entry.track_number),
        duration: entry.duration as i64,
        explicit: entry.explicit,
        ..Song::default()
    }
}

/// Remote metadata wins, but never blanks something the file has (Python
/// `_merge_remote`).
///
/// The original skips any remote value in `(None, '', [], 0)`, so a remote
/// zero/false/blank is ignored and — because `False == 0` in Python — a
/// remote `false` flag is skipped too. It then guards that the name is never
/// blank; that guard is a no-op here, as [`Song::name`] is a plain string
/// that only a non-empty remote name ever replaces.
pub fn merge_remote(mut local: Song, remote: &Song) -> Song {
    if !remote.song_id.is_empty() {
        local.song_id = remote.song_id.clone();
    }
    if !remote.name.is_empty() {
        local.name = remote.name.clone();
    }
    if !remote.artists.is_empty() {
        local.artists = remote.artists.clone();
    }
    if !remote.artist.is_empty() {
        local.artist = remote.artist.clone();
    }
    if !remote.album_name.is_empty() {
        local.album_name = remote.album_name.clone();
    }
    if !remote.cover_url.is_empty() {
        local.cover_url = remote.cover_url.clone();
    }
    if remote.duration != 0 {
        local.duration = remote.duration;
    }
    if !remote.url.is_empty() {
        local.url = remote.url.clone();
    }
    if remote.explicit {
        local.explicit = true;
    }
    if !remote.release_date.is_empty() {
        local.release_date = remote.release_date.clone();
    }
    if !remote.year.is_empty() {
        local.year = remote.year.clone();
    }
    if !remote.source.is_empty() {
        local.source = remote.source.clone();
    }
    if remote.artists_unverified == Some(true) {
        local.artists_unverified = Some(true);
    }
    if remote.track_number.is_some_and(|number| number != 0) {
        local.track_number = remote.track_number;
    }
    if remote.album_track_total.is_some_and(|total| total != 0) {
        local.album_track_total = remote.album_track_total;
    }
    if let Some(value) = remote
        .album_artist
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        local.album_artist = Some(value.clone());
    }
    if let Some(value) = remote.genre.as_ref().filter(|value| !value.is_empty()) {
        local.genre = Some(value.clone());
    }
    if let Some(value) = remote
        .release_type
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        local.release_type = Some(value.clone());
    }
    if remote.compilation == Some(true) {
        local.compilation = Some(true);
    }
    if remote.playlist_album == Some(true) {
        local.playlist_album = Some(true);
    }
    if remote.downtify_track_order.is_some_and(|order| order != 0) {
        local.downtify_track_order = remote.downtify_track_order;
    }
    if let Some(value) = remote
        .preview_url
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        local.preview_url = Some(value.clone());
    }
    if remote.play_count.is_some_and(|count| count != 0) {
        local.play_count = remote.play_count;
    }
    if remote.match_by_metadata == Some(true) {
        local.match_by_metadata = Some(true);
    }
    if remote.download_by_metadata == Some(true) {
        local.download_by_metadata = Some(true);
    }
    local
}

/// The track as Downtify would describe it when tagging it today (Python
/// `song_for_track`).
///
/// Without `refresh_metadata` this is only what the file's own tags say,
/// which is what an artwork- or lyrics-only upgrade writes back: nothing else
/// about the file then changes. `lookup` is the Spotify track lookup, called
/// only with `refresh_metadata` and a known id; `None` means it failed, and
/// the file's own tags stand.
pub fn song_for_track(
    entry: &Entry,
    spotify_id: &str,
    refresh_metadata: bool,
    lookup: impl FnOnce(&str, bool) -> Option<Song>,
) -> Song {
    let mut song = song_from_tags(entry);
    if !spotify_id.is_empty() {
        song.song_id = spotify_id.to_string();
    }
    if !(refresh_metadata && !spotify_id.is_empty()) {
        return song;
    }
    // The album lookup costs two more requests; only a file with no album
    // tag of its own needs it.
    let remote = lookup(spotify_id, song.album_name.is_empty()).unwrap_or_default();
    merge_remote(song, &remote)
}

// ── Picking what to write ─────────────────────────────────────────────
/// The cover an upgrade decided on, and where it came from
/// (Python `_Artwork`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Artwork {
    /// The image bytes, when a bigger cover was found.
    pub data: Option<Vec<u8>>,
    /// The cover's short side in pixels (`0` when unknown).
    pub px: i64,
    /// Which source produced it (`""` when the file's own cover stands).
    pub source: String,
}

/// A bigger cover than the file has, or the file's own size
/// (Python `_pick_artwork`).
///
/// Nothing is fetched unless the artwork category was asked for and the
/// file's cover is below the target; then each source is asked for at least
/// the size being upgraded to. When nothing beats what the file carries, its
/// own size comes back with no bytes and no source.
pub async fn pick_artwork(
    client: &HttpClient,
    song: &Song,
    full: &Path,
    entry: &Entry,
    options: &UpgradeOptions,
) -> Artwork {
    let have = entry.cover_px;
    if !options
        .categories
        .iter()
        .any(|name| name == CATEGORY_ARTWORK)
    {
        return Artwork {
            px: have,
            ..Artwork::default()
        };
    }
    if have >= options.artwork_min_px {
        return Artwork {
            px: have,
            ..Artwork::default()
        };
    }
    let current = current_cover(full);
    // Asked for at least the size being upgraded to.
    let px = options
        .artwork_min_px
        .max(downtify_sources::providers::cover_resolution());
    match best_cover(client, song, current.as_ref(), &options.artwork_source, px).await {
        None => Artwork {
            px: have,
            ..Artwork::default()
        },
        Some(found) => Artwork {
            data: Some(found.data),
            px: i64::from(found.width),
            source: found.source,
        },
    }
}

/// Lyrics for a track that has none, or `None` to leave it be
/// (Python `_pick_lyrics`).
///
/// Only fetched when the lyrics category was asked for and the file has no
/// lyrics yet (any, or — with `synced_only` — time-synced ones). `cache`,
/// when given, skips providers that recently came back empty.
#[allow(clippy::too_many_arguments)]
pub async fn pick_lyrics(
    client: &HttpClient,
    song: &Song,
    full: &Path,
    options: &UpgradeOptions,
    settings: &LrcSettings,
    synced_only: bool,
    providers: &[String],
    cache: Option<&dyn LyricsCache>,
) -> Option<Lyrics> {
    if !options
        .categories
        .iter()
        .any(|name| name == CATEGORY_LYRICS)
    {
        return None;
    }
    if has_lyrics(full, settings, synced_only) {
        return None;
    }
    if providers.is_empty() {
        return None;
    }
    let found = fetch_lyrics(client.raw(), song, providers, synced_only, cache).await?;
    if !found.usable(synced_only) {
        return None;
    }
    Some(found)
}

/// How many tracks (and bytes) each category accounts for.
///
/// The opt-in categories only show up once a queued track carries them, so an
/// ordinary run's summary lists just the default three plus the categories it
/// was actually asked for.
pub fn summarize(jobs: &[JobInput], recently_checked: i64, plain_lyrics_only: i64) -> Json {
    let mut counts: Map<String, Json> = Map::new();
    let mut sizes: Map<String, Json> = Map::new();
    for name in CATEGORIES {
        counts.insert(name.to_string(), json!(0));
        sizes.insert(name.to_string(), json!(0));
    }
    for extra in EXTRA_CATEGORIES {
        if jobs
            .iter()
            .any(|job| job.categories.iter().any(|c| c == extra))
        {
            counts.insert(extra.to_string(), json!(0));
            sizes.insert(extra.to_string(), json!(0));
        }
    }
    for job in jobs {
        for name in &job.categories {
            if counts.contains_key(name) {
                bump(&mut counts, name, 1);
                bump(&mut sizes, name, job.size);
            }
        }
    }
    json!({
        "categories": Json::Object(counts),
        "category_bytes": Json::Object(sizes),
        "tracks": jobs.len(),
        // Tracks the scan didn't even read, because every category had been
        // looked at recently enough.
        "recently_checked": recently_checked,
        // Of the tracks missing lyrics, those that only have plain (unsynced)
        // ones, with Time-synced lyrics only on.
        "plain_lyrics_only": plain_lyrics_only,
    })
}

/// Add `amount` to a running tally held as JSON.
fn bump(totals: &mut Map<String, Json>, name: &str, amount: i64) {
    let current = totals.get(name).and_then(Json::as_i64).unwrap_or(0);
    totals.insert(name.to_string(), json!(current + amount));
}

// ── Scan helpers ──────────────────────────────────────────────────────
/// `entries` narrowed to `files` (a scan's `files`); all of them when none
/// are named, in library order (Python `_only_files`).
pub fn only_files(entries: Vec<Entry>, files: &[String]) -> Vec<Entry> {
    if files.is_empty() {
        return entries;
    }
    let wanted: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    entries
        .into_iter()
        .filter(|entry| wanted.contains(entry.file.as_str()))
        .collect()
}

/// The categories a track hasn't had looked at recently (Python
/// `_categories_due`).
///
/// Kept per category: repairing a track's artwork says nothing about whether
/// anyone ever went looking for its lyrics, so a later run for another
/// category must still consider it. With `synced_only`, only a lyrics check
/// made that way counts.
pub fn categories_due(
    track_checks: &BTreeMap<String, UpgradeCheck>,
    version: &str,
    recheck_days: i64,
    synced_only: bool,
) -> BTreeSet<String> {
    CATEGORIES
        .iter()
        .filter(|name| {
            !check_is_fresh(
                track_checks.get(&check_key(name, synced_only)),
                version,
                recheck_days,
            )
        })
        .map(|name| (*name).to_string())
        .collect()
}

// ── Safe file replacement ─────────────────────────────────────────────
/// The working copy's path: the original's name with the staging marker
/// inserted before its extension (kept, as the tag writers dispatch on it).
pub fn staging_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let suffix = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    let name = format!("{stem}{UPGRADE_STAGING_MARKER}{suffix}");
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// How far a rewritten file's duration may drift from the original before it
/// is rejected. Tag writes don't touch audio, so this only catches a
/// truncated or corrupted copy.
pub const DURATION_TOLERANCE_SECONDS: f64 = 2.0;

/// The length of the audio in `path`, in seconds, or `0.0` when it can't be
/// read (Python `_audio_length`: a file the tag reader can't open reports no
/// length).
pub fn audio_length(path: &Path) -> f64 {
    match lofty::read_from_path(path) {
        Ok(tagged) => tagged.properties().duration().as_secs_f64(),
        Err(_) => 0.0,
    }
}

/// A rewritten file must still be readable audio of the same length
/// (Python `_verify_replacement`): a missing or empty copy, or one whose
/// length has drifted past [`DURATION_TOLERANCE_SECONDS`], is rejected.
pub fn verify_replacement(staged: &Path, expected_seconds: f64) -> bool {
    match std::fs::metadata(staged) {
        Ok(meta) if meta.len() > 0 => {}
        _ => return false,
    }
    let length = audio_length(staged);
    if length <= 0.0 {
        return false;
    }
    if expected_seconds <= 0.0 {
        return true;
    }
    (length - expected_seconds).abs() <= DURATION_TOLERANCE_SECONDS
}

/// The working copy an upgrade writes into: where it came from, the
/// timestamps to restore on commit, and the original's length to check the
/// copy against (Python `_Staged`).
#[derive(Debug, Clone)]
pub struct Staged {
    /// The library file being upgraded.
    pub original: PathBuf,
    /// The working copy beside it (see [`staging_path`]).
    pub staged: PathBuf,
    /// The original's modification time, restored on commit.
    pub modified: Option<SystemTime>,
    /// The original's access time, restored on commit.
    pub accessed: Option<SystemTime>,
    /// The original's audio length, in seconds, to verify the copy against.
    pub duration: f64,
}

/// Copy `path` beside itself to work on (Python `_stage`): the original stays
/// untouched until [`commit`] verifies the copy and moves it into place.
pub fn stage(path: &Path) -> io::Result<Staged> {
    let staged = staging_path(path);
    std::fs::copy(path, &staged)?;
    let meta = std::fs::metadata(path)?;
    Ok(Staged {
        original: path.to_path_buf(),
        staged,
        modified: meta.modified().ok(),
        accessed: meta.accessed().ok(),
        duration: audio_length(path),
    })
}

/// Swap the working copy in, or throw it away if it doesn't verify
/// (Python `_commit`). The original's timestamp is kept: the Library sorts
/// "recently added" by it, and an upgrade is not a new download.
pub fn commit(staged: &Staged) -> bool {
    if !verify_replacement(&staged.staged, staged.duration) {
        tracing::warn!(
            file = %staged.original.display(),
            "library upgrade: staged copy failed verification"
        );
        discard(staged);
        return false;
    }
    if std::fs::rename(&staged.staged, &staged.original).is_err() {
        discard(staged);
        return false;
    }
    restore_times(&staged.original, staged.accessed, staged.modified);
    true
}

/// Throw the working copy away, leaving the original untouched
/// (Python `_discard`).
pub fn discard(staged: &Staged) {
    let _ = std::fs::remove_file(&staged.staged);
}

/// Put the original timestamps back after the swap; a failure to do so is
/// ignored, as the file itself is already correct.
pub(crate) fn restore_times(
    path: &Path,
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
) {
    let mut times = std::fs::FileTimes::new();
    if let Some(accessed) = accessed {
        times = times.set_accessed(accessed);
    }
    if let Some(modified) = modified {
        times = times.set_modified(modified);
    }
    if let Ok(file) = std::fs::File::options().write(true).open(path) {
        let _ = file.set_times(times);
    }
}

/// Resolve a stored path to the file on disk (Python `resolve_track`).
pub fn resolve_track(stored_path: &str, ctx: &LibraryContext) -> Option<PathBuf> {
    locate_library_file(
        stored_path,
        &ctx.download_dir,
        ctx.slskd_dir.as_deref(),
        &ctx.extra_dirs,
    )
}

// ── Applying one track ────────────────────────────────────────────────
/// The detail an upgrade reports when the file's filesystem is read-only
/// (Python `_READ_ONLY_DETAIL`).
pub const READ_ONLY_DETAIL: &str = "Read-only filesystem; original file left unchanged";

/// The result of working one track (Python `UpgradeOutcome`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeOutcome {
    /// One of the `JOB_*` statuses.
    pub status: String,
    /// A short human description of what happened.
    pub detail: String,
    /// The categories the write changed.
    pub changed: Vec<String>,
    /// The cover's short side after the pass, in pixels.
    pub artwork_px: i64,
    /// Which source the new cover came from (`""` when none).
    pub artwork_source: String,
    /// Whether the categories looked at may be marked as checked. `false` only
    /// when nothing was looked at (a skip before any remote work).
    pub checked: bool,
    /// A failure that says something is wrong beyond this one track (the
    /// search is down, yt-dlp can't download): enough of them in a row pause
    /// the run.
    pub strike: bool,
    /// YouTube Music was asked for this track: the run waits before the next.
    pub asked: bool,
}

impl Default for UpgradeOutcome {
    fn default() -> Self {
        // The original's dataclass defaults: a skip, nothing changed, and the
        // categories considered checked.
        UpgradeOutcome {
            status: JOB_SKIPPED.to_string(),
            detail: String::new(),
            changed: Vec::new(),
            artwork_px: 0,
            artwork_source: String::new(),
            checked: true,
            strike: false,
            asked: false,
        }
    }
}

/// Raised while a track is worked on: stop the run here, keep this track
/// queued, and show the message as the reason. For what no later track would
/// get past either (YouTube's bot check, a full disk) — Python `PauseUpgrade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PauseUpgrade {
    /// Shown as the run's pause reason.
    pub reason: String,
}

impl PauseUpgrade {
    /// A pause that carries `reason` as its message.
    pub fn new(reason: impl Into<String>) -> Self {
        PauseUpgrade {
            reason: reason.into(),
        }
    }
}

impl std::fmt::Display for PauseUpgrade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for PauseUpgrade {}

/// Inspect mount flags, including when the process runs as root
/// (Python `_read_only_filesystem`).
///
/// Windows has no `statvfs`; staging still reports any write failure — and the
/// original returns `False` there too. Permission bits are deliberately not
/// used, so an unexpected access error is not turned into a skip.
#[cfg(unix)]
pub fn read_only_filesystem(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let read_only = libc::ST_RDONLY as libc::c_ulong;
    for target in [Some(path), path.parent()] {
        let Some(target) = target else { continue };
        let Ok(cpath) = std::ffi::CString::new(target.as_os_str().as_bytes()) else {
            continue;
        };
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(cpath.as_ptr(), &mut stats) } == 0
            && stats.f_flag & read_only != 0
        {
            return true;
        }
    }
    false
}

/// Windows has no `statvfs`; the original returns `False` there too.
#[cfg(not(unix))]
pub fn read_only_filesystem(_path: &Path) -> bool {
    false
}

/// Word a pass's changed categories for the job's detail (Python
/// `_outcome_detail`): the artwork is named with its size and source.
pub fn outcome_detail(changed: &[String], artwork: &Artwork) -> String {
    changed
        .iter()
        .map(|name| {
            if name == CATEGORY_ARTWORK && artwork.px != 0 {
                format!("artwork {}px ({})", artwork.px, artwork.source)
            } else {
                name.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `3:25` for a video's length, empty for an unknown one (Python
/// `_video_length`).
fn video_length(seconds: i64) -> String {
    if seconds > 0 {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    } else {
        String::new()
    }
}

/// `Found, not downloaded: "Title" by Artist (3:25, official)`: what a lookup
/// says of a song, worded so nobody takes the run for one that saved
/// something. A lyric video is named as one (Python `_found_note`).
pub fn found_note(find: &Json) -> String {
    let title = find.get("video_title").map(json_scalar).unwrap_or_default();
    let mut text = format!("Found, not downloaded: \"{title}\"");
    let artist = find
        .get("video_artist")
        .map(json_scalar)
        .unwrap_or_default();
    if !artist.is_empty() {
        text.push_str(&format!(" by {artist}"));
    }
    let mut notes: Vec<String> = Vec::new();
    let length = video_length(
        find.get("seconds")
            .map(|value| py_int(value, 0))
            .unwrap_or(0),
    );
    if !length.is_empty() {
        notes.push(length);
    }
    if find.get("official").map(is_truthy).unwrap_or(false) {
        notes.push("official".to_string());
    }
    if find.get("kind").and_then(Json::as_str) == Some(KIND_LYRIC) {
        notes.push("lyric video".to_string());
    }
    if notes.is_empty() {
        text
    } else {
        format!("{text} ({})", notes.join(", "))
    }
}

/// Publish `source` as `destination` on the destination's filesystem, keeping
/// `source` until the copy is verified (Python `_publish_staged_lrc`).
///
/// Audio and centralized lyrics may be different Docker bind mounts; a plain
/// `rename(source, destination)` would then raise `EXDEV`. So the copy is
/// written beside the destination and only moved once its bytes match.
pub fn publish_staged_lrc(source: &Path, destination: &Path) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let (temporary, mut output) = create_temp_lrc(parent)?;
    match copy_verified(source, destination, &temporary, &mut output) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// A fresh `.downtify-upgrade-lrc-*.tmp` beside the destination (Python's
/// `NamedTemporaryFile(prefix='.downtify-upgrade-lrc-', suffix='.tmp')`).
fn create_temp_lrc(parent: &Path) -> io::Result<(PathBuf, std::fs::File)> {
    for attempt in 0..1000u32 {
        let name = format!(
            ".downtify-upgrade-lrc-{}-{}-{attempt}.tmp",
            std::process::id(),
            temp_marker(),
        );
        let path = parent.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("could not create a temporary lyrics file"))
}

/// A per-call marker, so two calls in the same nanosecond don't collide.
fn temp_marker() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

/// Fill `temporary` from `source`, verify it byte-for-byte, then move it onto
/// `destination` and drop `source` (the body of Python `_publish_staged_lrc`).
fn copy_verified(
    source: &Path,
    destination: &Path,
    temporary: &Path,
    output: &mut std::fs::File,
) -> io::Result<()> {
    let mut incoming = std::fs::File::open(source)?;
    io::copy(&mut incoming, output)?;
    output.set_permissions(std::fs::metadata(source)?.permissions())?;
    output.sync_all()?;
    if std::fs::read(temporary)? != std::fs::read(source)? {
        return Err(io::Error::other("Staged lyrics copy failed verification"));
    }
    std::fs::rename(temporary, destination)?;
    std::fs::remove_file(source)
}

/// Rewrite `full` through a verified working copy (Python `_write_upgrade`):
/// error text, or `None` when the file was replaced.
///
/// `artwork.data` (a new, bigger cover) is embedded, else the file's own cover
/// is written back so a metadata-only pass never strips artwork. `write_tags`
/// false leaves the metadata alone (an artwork- or lyrics-only upgrade).
#[allow(clippy::too_many_arguments)]
pub fn write_upgrade(
    full: &Path,
    song: &Song,
    artwork: &Artwork,
    new_lyrics: Option<&Lyrics>,
    write_tags: bool,
    embed_synced: bool,
    settings: &LrcSettings,
) -> Option<String> {
    let staged = match stage(full) {
        Ok(staged) => staged,
        Err(error) => return Some(stage_error(&error)),
    };

    if write_tags {
        // The existing cover is written back when nothing better was found,
        // so a metadata-only pass never strips artwork.
        let keep = current_cover(full);
        let cover = artwork
            .data
            .clone()
            .or_else(|| keep.map(|candidate| candidate.data));
        let fields = TagFields::from_song(song, cover);
        if let Err(error) = embed_metadata(&staged.staged, &fields) {
            discard(&staged);
            tracing::warn!(file = %full.display(), %error, "library upgrade: tagging failed");
            return Some(truncate_error(&error.to_string()));
        }
    }
    if let Some(lyrics) = new_lyrics {
        let sidecar = staged.staged.with_extension("lrc");
        if let Err(error) = write_to_file(
            &staged.staged,
            lyrics,
            settings,
            Some(&sidecar),
            embed_synced,
        ) {
            discard(&staged);
            tracing::warn!(file = %full.display(), %error, "library upgrade: lyrics failed");
            return Some(truncate_error(&error.to_string()));
        }
    }

    let staged_lrc = staged.staged.with_extension("lrc");
    if !commit(&staged) {
        let _ = std::fs::remove_file(&staged_lrc);
        return Some("The rewritten file did not verify; kept the original".to_string());
    }
    if let Some(data) = &artwork.data {
        // The album folder's cover.jpg follows the bigger cover.
        let folder = full.parent().unwrap_or_else(|| Path::new("."));
        crate::album_covers::follow_song_cover(folder, Some(data));
    }
    if new_lyrics.is_some() && staged_lrc.exists() {
        let dest_lrc = lrc_path_for(full, settings, None);
        // A publication failure leaves the audio already replaced; the
        // original lets the error out, which the run records as a failure.
        if let Err(error) = publish_staged_lrc(&staged_lrc, &dest_lrc) {
            return Some(truncate_error(&error.to_string()));
        }
        let beside = full.with_extension("lrc");
        if dest_lrc != beside {
            let _ = std::fs::remove_file(beside);
        }
    }
    None
}

/// Run `write` (one tag writer, true when it wrote) on a verified working copy
/// of `full`: only that tag changes (Python `_write_staged`). Error text
/// (`failure` when the writer didn't write) or `None`.
pub fn write_staged(
    full: &Path,
    write: impl FnOnce(&Path) -> bool,
    failure: &str,
) -> Option<String> {
    let staged = match stage(full) {
        Ok(staged) => staged,
        Err(error) => return Some(stage_error(&error)),
    };
    if !write(&staged.staged) {
        discard(&staged);
        return Some(failure.to_string());
    }
    if !commit(&staged) {
        return Some("The rewritten file did not verify; kept the original".to_string());
    }
    None
}

/// Add `code` as `full`'s ISRC through a verified working copy (only that tag
/// changes); error text or `None` (Python `_write_isrc`).
pub fn write_isrc(full: &Path, code: &str) -> Option<String> {
    write_staged(
        full,
        |staged| isrc::write(staged, code).unwrap_or(false),
        "Could not write the ISRC tag",
    )
}

/// The message a write layer returns when the working copy can't be made: a
/// read-only mount is reported as such (a skip), anything else as a staging
/// failure.
fn stage_error(error: &io::Error) -> String {
    if is_read_only_error(error) {
        READ_ONLY_DETAIL.to_string()
    } else {
        format!("Could not stage a copy: {error}")
    }
}

/// Whether a staging error is the read-only-filesystem one (Python checks
/// `exc.errno == errno.EROFS`).
#[cfg(unix)]
fn is_read_only_error(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EROFS)
}

#[cfg(not(unix))]
fn is_read_only_error(_error: &io::Error) -> bool {
    false
}

/// `str(exc)[:200]`: the first 200 characters of an error's message.
fn truncate_error(text: &str) -> String {
    text.chars().take(200).collect()
}

// ── Small helpers ─────────────────────────────────────────────────────
/// `payload.get(key)` folded to an int, clamped to `[low, high]` (Python's
/// `_int`: a missing, non-numeric or null value falls back to `default`).
fn clamp_int(payload: &Json, key: &str, default: i64, low: i64, high: i64) -> i64 {
    let value = match payload.get(key) {
        Some(value) => py_int(value, default),
        None => default,
    };
    value.clamp(low, high)
}

/// Python `int(value)`: a number truncates toward zero, a numeric string
/// parses, a bool is `1`/`0`, and anything else is `default`.
fn py_int(value: &Json, default: i64) -> i64 {
    match value {
        Json::Number(number) => {
            if let Some(int) = number.as_i64() {
                int
            } else if let Some(unsigned) = number.as_u64() {
                i64::try_from(unsigned).unwrap_or(i64::MAX)
            } else if let Some(float) = number.as_f64() {
                float.trunc() as i64
            } else {
                default
            }
        }
        Json::String(text) => text.trim().parse::<i64>().unwrap_or(default),
        Json::Bool(flag) => i64::from(*flag),
        _ => default,
    }
}

/// Strict Python `is True`.
fn is_true(value: Option<&Json>) -> bool {
    matches!(value, Some(Json::Bool(true)))
}

/// Python truthiness for a JSON value.
fn is_truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(flag) => *flag,
        Json::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Json::String(text) => !text.is_empty(),
        Json::Array(items) => !items.is_empty(),
        Json::Object(map) => !map.is_empty(),
    }
}

/// `str(item)` for a JSON value: a string as-is, anything else as its JSON
/// text.
fn json_scalar(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        other => other.to_string(),
    }
}

// ── The per-track driver ──────────────────────────────────────────────
/// A boxed future an injected dependency hands back: the driver is async, and
/// the work it doesn't own itself runs elsewhere.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The progress callback an upgrade run reports through (`matching`,
/// `artwork`, `writing`, …); a no-op when the caller gave none.
pub type StageCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// The Spotify track id stored for a path, or empty (Python `spotify_id_for`).
pub type SpotifyIdFor = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The Spotify track lookup [`song_for_track`] uses.
pub type SongLookup = Arc<dyn Fn(&str, bool) -> Option<Song> + Send + Sync>;

/// The ISRC lookup (Python `isrc.lookup`).
pub type IsrcLookup = Arc<dyn Fn(Song) -> BoxFuture<Option<String>> + Send + Sync>;

/// Let a file's owners, likes and the rest follow its moved content key
/// (Python `rekey_owners`).
pub type RekeyOwners = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// What an injected branch is asked to work on (Python passes the same pieces
/// as loose arguments). Owned, so a handler can hold a `'static` future.
#[derive(Clone)]
pub struct BranchRequest {
    /// The library path the run is keyed by.
    pub stored_path: String,
    /// The file on disk.
    pub full: PathBuf,
    /// The song the file describes (its own tags, or the refreshed ones).
    pub song: Song,
    /// The run writes nothing and marks nothing checked (a look-up step).
    pub lookup_only: bool,
    /// Progress callback; a no-op when the caller gave none.
    pub stage: StageCallback,
}

/// A branch the driver dispatches to but doesn't implement here — the
/// ReplayGain, AcoustID and two music-video steps. Each port's own machinery
/// lives in its module and is wired in through [`UpgradeDeps`]; a branch left
/// `None` reports itself unavailable (skipped, not marked checked), exactly as
/// the original does when the piece it needs isn't configured.
pub type Branch = Arc<dyn Fn(BranchRequest) -> BoxFuture<UpgradeOutcome> + Send + Sync>;

/// Everything the per-track driver reads from outside itself (Python
/// `UpgradeDeps`). The pieces that live in other modules — or that aren't
/// ported yet — come in as boxed closures or branches, so the driver can be
/// written and tested on its own.
pub struct UpgradeDeps {
    /// The shared HTTP client the pickers use.
    pub client: HttpClient,
    /// Where the library lives and how to read its metadata.
    pub context: LibraryContext,
    /// The lyrics sidecar placement.
    pub settings: LrcSettings,
    /// `lyrics_synced_only`.
    pub synced_only: bool,
    /// The lyrics providers, in order.
    pub providers: Vec<String>,
    /// The lyrics cache, when available.
    pub lyrics_cache: Option<Arc<dyn LyricsCache>>,
    /// The Spotify track id stored for a path, or empty (Python
    /// `spotify_id_for`).
    pub spotify_id_for: Option<SpotifyIdFor>,
    /// The Spotify track lookup [`song_for_track`] uses.
    pub lookup: Option<SongLookup>,
    /// The ISRC lookup (Python `isrc.lookup`).
    pub isrc_lookup: Option<IsrcLookup>,
    /// Called after a write changes a file's content key, so its owners, likes
    /// and the rest follow it (Python `rekey_owners`).
    pub rekey_owners: Option<RekeyOwners>,
    /// The AcoustID step (Python `_by_sound`), when wired.
    pub by_sound: Option<Branch>,
    /// The ReplayGain step (Python `_add_replaygain`), when wired.
    pub add_replaygain: Option<Branch>,
    /// The music-video look-up step (Python `_look_up_video`), when wired.
    pub look_up_video: Option<Branch>,
    /// The music-video save step (Python `_save_video`), when wired.
    pub save_video: Option<Branch>,
}

impl UpgradeDeps {
    /// The deps the driver always needs. The ISRC lookup is wired to the ported
    /// [`crate::isrc_lookup`] over this deps' own client (the original always
    /// has it); every other optional collaborator is left unset, so its branch
    /// reports itself unavailable.
    pub fn new(client: HttpClient, context: LibraryContext, settings: LrcSettings) -> Self {
        let isrc_client = client.clone();
        UpgradeDeps {
            client,
            context,
            settings,
            synced_only: false,
            providers: Vec::new(),
            lyrics_cache: None,
            spotify_id_for: None,
            lookup: None,
            isrc_lookup: Some(Arc::new(move |song| {
                let client = isrc_client.clone();
                Box::pin(async move { crate::isrc_lookup::lookup(&client, &song).await })
            })),
            rekey_owners: None,
            by_sound: None,
            add_replaygain: None,
            look_up_video: None,
            save_video: None,
        }
    }
}

/// The file on disk plus its library entry, or `None` when the file is gone
/// or there is no metadata cache (Python `_library_entry`).
async fn library_entry(stored_path: &str, ctx: &LibraryContext) -> Option<(PathBuf, Entry)> {
    let full = resolve_track(stored_path, ctx)?;
    let cache = ctx.metadata_cache.as_ref()?;
    let items = [(stored_path.to_string(), full.clone())];
    let entries = cache.get_entries_batch(&items).await.ok()?;
    let entry = entries.into_iter().next()?;
    Some((full, entry))
}

/// Rewrite `full` with `write` (its error text, or `None`) and let the library
/// follow the file (Python `_apply_tag`).
#[allow(clippy::too_many_arguments)]
async fn apply_tag(
    deps: &UpgradeDeps,
    ctx: &LibraryContext,
    stored_path: &str,
    full: &Path,
    category: &str,
    detail: &str,
    write: impl FnOnce() -> Option<String>,
    stage: &StageCallback,
) -> UpgradeOutcome {
    stage("writing");
    let old_key = file_content_key(full).unwrap_or_default();
    match write() {
        Some(error) if error == READ_ONLY_DETAIL => {
            return UpgradeOutcome {
                status: JOB_SKIPPED.to_string(),
                detail: error,
                checked: false,
                ..UpgradeOutcome::default()
            };
        }
        Some(error) => {
            return UpgradeOutcome {
                status: JOB_FAILED.to_string(),
                detail: error,
                ..UpgradeOutcome::default()
            };
        }
        None => {}
    }
    rekey_after_write(deps, full, stored_path, &old_key);
    if let Some(cache) = &ctx.metadata_cache {
        let _ = cache.refresh(stored_path, full).await;
    }
    UpgradeOutcome {
        status: JOB_DONE.to_string(),
        detail: detail.to_string(),
        changed: vec![category.to_string()],
        ..UpgradeOutcome::default()
    }
}

/// Let a file's owners, likes and the rest follow its moved content key: a tag
/// changes the file's size, so its content key moves (Python's rekey step
/// after any write). `old_key` empty skips it, as does no `rekey_owners`.
fn rekey_after_write(deps: &UpgradeDeps, full: &Path, stored_path: &str, old_key: &str) {
    if old_key.is_empty() {
        return;
    }
    let Some(rekey) = &deps.rekey_owners else {
        return;
    };
    let new_key = file_content_key(full).unwrap_or_default();
    if !new_key.is_empty() {
        rekey(old_key, &new_key, stored_path);
    }
}

/// The ISRC run for one track: confident or nothing (Python `_add_isrc`).
///
/// The same rules as for a new download (`isrc.lookup`: same first artist and
/// title, length within 3 s, every match agreeing). An unmatched file is left
/// exactly as it is. `lookup_only` writes nothing and doesn't mark the track
/// as checked, so the real run looks it up again.
async fn add_isrc(
    deps: &UpgradeDeps,
    ctx: &LibraryContext,
    stored_path: &str,
    full: &Path,
    song: &Song,
    lookup_only: bool,
    stage: &StageCallback,
) -> UpgradeOutcome {
    if !isrc::read(full).is_empty() {
        return UpgradeOutcome {
            status: JOB_SKIPPED.to_string(),
            detail: "Already has an ISRC".to_string(),
            ..UpgradeOutcome::default()
        };
    }
    stage("isrc");
    let code = match &deps.isrc_lookup {
        Some(lookup) => lookup(song.clone()).await.unwrap_or_default(),
        None => String::new(),
    };
    if lookup_only {
        return if code.is_empty() {
            UpgradeOutcome {
                status: JOB_SKIPPED.to_string(),
                detail: "No ISRC found for sure; would be left as it is".to_string(),
                checked: false,
                ..UpgradeOutcome::default()
            }
        } else {
            UpgradeOutcome {
                status: JOB_DONE.to_string(),
                detail: format!("Would add ISRC {code}"),
                checked: false,
                ..UpgradeOutcome::default()
            }
        };
    }
    if code.is_empty() {
        return UpgradeOutcome {
            status: JOB_SKIPPED.to_string(),
            detail: "No ISRC found for sure; left as it is".to_string(),
            ..UpgradeOutcome::default()
        };
    }
    apply_tag(
        deps,
        ctx,
        stored_path,
        full,
        CATEGORY_ISRC,
        &format!("ISRC {code}"),
        || write_isrc(full, &code),
        stage,
    )
    .await
}

/// Hand one track to an injected branch, or — when the branch isn't wired —
/// report it unavailable, skipped and not marked checked.
async fn run_branch(
    branch: &Option<Branch>,
    stored_path: &str,
    full: &Path,
    song: Song,
    lookup_only: bool,
    stage: &StageCallback,
    unavailable: &str,
) -> UpgradeOutcome {
    let Some(branch) = branch else {
        return UpgradeOutcome {
            status: JOB_SKIPPED.to_string(),
            detail: unavailable.to_string(),
            checked: false,
            ..UpgradeOutcome::default()
        };
    };
    branch(BranchRequest {
        stored_path: stored_path.to_string(),
        full: full.to_path_buf(),
        song,
        lookup_only,
        stage: stage.clone(),
    })
    .await
}

/// Apply the requested categories to one library track (Python
/// `upgrade_track`).
///
/// The run is keyed by `stored_path`; `on_stage` names what the track is doing
/// as it goes (`matching`, `artwork`, `writing`, …), so the UI can say so.
pub async fn upgrade_track(
    stored_path: &str,
    deps: &UpgradeDeps,
    options: &UpgradeOptions,
    on_stage: Option<StageCallback>,
) -> UpgradeOutcome {
    let stage: StageCallback = on_stage.unwrap_or_else(|| Arc::new(|_| {}));
    let has = |name: &str| options.categories.iter().any(|category| category == name);

    let ctx = &deps.context;
    let Some((full, entry)) = library_entry(stored_path, ctx).await else {
        return UpgradeOutcome {
            status: JOB_SKIPPED.to_string(),
            detail: "File is no longer in the library".to_string(),
            ..UpgradeOutcome::default()
        };
    };
    if read_only_filesystem(&full) {
        return UpgradeOutcome {
            status: JOB_SKIPPED.to_string(),
            detail: READ_ONLY_DETAIL.to_string(),
            checked: false,
            ..UpgradeOutcome::default()
        };
    }
    if has(CATEGORY_REPLAYGAIN) {
        // Only the sound matters: no song to match.
        return run_branch(
            &deps.add_replaygain,
            stored_path,
            &full,
            song_from_tags(&entry),
            false,
            &stage,
            "ReplayGain is not available",
        )
        .await;
    }
    if has(CATEGORY_VIDEO) {
        return run_branch(
            &deps.save_video,
            stored_path,
            &full,
            song_from_tags(&entry),
            false,
            &stage,
            "Music videos are not available",
        )
        .await;
    }
    if has(CATEGORY_VIDEO_LOOKUP) {
        // By the file's own tags, like a new download's video.
        return run_branch(
            &deps.look_up_video,
            stored_path,
            &full,
            song_from_tags(&entry),
            false,
            &stage,
            "Music videos are not available",
        )
        .await;
    }

    let spotify_id = deps
        .spotify_id_for
        .as_ref()
        .map(|spotify_id_for| spotify_id_for(stored_path))
        .unwrap_or_default();
    stage("matching");
    let refresh_metadata = has(CATEGORY_METADATA);
    let lookup = |id: &str, want_album: bool| {
        deps.lookup
            .as_ref()
            .and_then(|lookup| lookup(id, want_album))
    };
    let song = song_for_track(&entry, &spotify_id, refresh_metadata, lookup);
    if has(CATEGORY_ACOUSTID) {
        return run_branch(
            &deps.by_sound,
            stored_path,
            &full,
            song,
            has(ACOUSTID_LOOKUP_ONLY),
            &stage,
            "AcoustID is not available",
        )
        .await;
    }
    if has(CATEGORY_ISRC) {
        return add_isrc(
            deps,
            ctx,
            stored_path,
            &full,
            &song,
            has(ISRC_LOOKUP_ONLY),
            &stage,
        )
        .await;
    }

    stage("artwork");
    let artwork = pick_artwork(&deps.client, &song, &full, &entry, options).await;
    stage("lyrics");
    let new_lyrics = pick_lyrics(
        &deps.client,
        &song,
        &full,
        options,
        &deps.settings,
        deps.synced_only,
        &deps.providers,
        deps.lyrics_cache.as_deref(),
    )
    .await;

    let mut changed: Vec<String> = Vec::new();
    if artwork.data.is_some() {
        changed.push(CATEGORY_ARTWORK.to_string());
    }
    if has(CATEGORY_METADATA) && !spotify_id.is_empty() && !metadata_gaps(&entry).is_empty() {
        changed.push(CATEGORY_METADATA.to_string());
    }
    if changed.is_empty() && new_lyrics.is_none() {
        return UpgradeOutcome {
            status: JOB_SKIPPED.to_string(),
            detail: "Already up to date".to_string(),
            artwork_px: artwork.px,
            artwork_source: artwork.source.clone(),
            ..UpgradeOutcome::default()
        };
    }

    stage("writing");
    let old_key = file_content_key(&full).unwrap_or_default();
    let error = write_upgrade(
        &full,
        &song,
        &artwork,
        new_lyrics.as_ref(),
        !changed.is_empty(),
        deps.synced_only,
        &deps.settings,
    );
    if let Some(error) = error {
        if error == READ_ONLY_DETAIL {
            return UpgradeOutcome {
                status: JOB_SKIPPED.to_string(),
                detail: error,
                checked: false,
                ..UpgradeOutcome::default()
            };
        }
        return UpgradeOutcome {
            status: JOB_FAILED.to_string(),
            detail: error,
            ..UpgradeOutcome::default()
        };
    }
    rekey_after_write(deps, &full, stored_path, &old_key);
    if new_lyrics.is_some() {
        changed.push(CATEGORY_LYRICS.to_string());
    }
    if let Some(cache) = &ctx.metadata_cache {
        let _ = cache.refresh(stored_path, &full).await;
    }
    UpgradeOutcome {
        status: JOB_DONE.to_string(),
        detail: outcome_detail(&changed, &artwork),
        changed,
        artwork_px: artwork.px,
        artwork_source: artwork.source,
        ..UpgradeOutcome::default()
    }
}

// ── The run loop ──────────────────────────────────────────────────────
/// Music video failures in a row before the run pauses itself (Python
/// `VIDEO_MAX_STRIKES`).
const VIDEO_MAX_STRIKES: u32 = 3;
/// Seconds between two music video searches (Python `VIDEO_LOOKUP_GAP`).
const VIDEO_LOOKUP_GAP: f64 = 1.0;
/// At most one progress broadcast a second while grinding (Python
/// `_PUBLISH_INTERVAL_SECONDS`).
const _PUBLISH_INTERVAL_SECONDS: f64 = 1.0;
/// The "look up only" markers, which ride along on a run's options but are no
/// job's category (Python `_LOOKUP_ONLY`).
const LOOKUP_ONLY: [&str; 2] = [ISRC_LOOKUP_ONLY, ACOUSTID_LOOKUP_ONLY];
/// The two music-video categories (Python `_VIDEO_CATEGORIES`).
const VIDEO_CATEGORIES: [&str; 2] = [CATEGORY_VIDEO_LOOKUP, CATEGORY_VIDEO];

/// The per-track, per-category checks a scan reads once (Python the `checks`
/// dict from `checks_for`).
type CheckMap = HashMap<String, HashMap<String, UpgradeCheck>>;
/// A music-video scan's read-once state: the songs that have a video, the
/// songs one was found for, and the artists a lookup is limited to.
type VideoState = (HashSet<String>, HashSet<String>, Vec<String>);

/// `text` cut to at most `max` characters (Python `text[:max]`).
fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Why a run couldn't be started (Python raises `RuntimeError` for each).
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// A run is already draining its queue.
    #[error("A library upgrade is already running")]
    AlreadyRunning,
    /// Audio replacement was asked for but no Deemix replacement is wired.
    #[error("Deemix replacement is unavailable")]
    DeemixUnavailable,
    /// The global download queue is paused.
    #[error("Resume the global queue before upgrading")]
    QueuePaused,
    /// No finished scan is ready to run.
    #[error("Scan the library before upgrading it")]
    ScanFirst,
    /// The latest run isn't paused.
    #[error("Nothing to resume")]
    NothingToResume,
    /// A video run was asked for but no music-video store is wired.
    #[error("Music videos are not available")]
    VideosUnavailable,
    /// A persisted read or write failed.
    #[error(transparent)]
    Db(#[from] downtify_db::DbError),
}

/// The settings a run reads fresh each time (Python `self.deps.settings()`).
pub type SettingsSource = Arc<dyn Fn() -> Json + Send + Sync>;
/// Where progress messages go (Python `self.deps.publish`); none means silent.
pub type ProgressSink = Arc<dyn Fn(Json) + Send + Sync>;
/// Whether the global download queue is paused (Python `queue_pause.paused`).
pub type QueuePaused = Arc<dyn Fn() -> bool + Send + Sync>;
/// A predicate over a library file (Python `replaygain.supported` /
/// `replaygain.has_track_gain`).
pub type PathPredicate = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// A file whose audio was replaced by hand (Python `hand_replaced`): it must
/// never be swapped for a downloaded match.
pub trait HandReplaced: Send + Sync {
    /// Whether `stored_path`'s audio was replaced by hand.
    fn protected(&self, stored_path: &str) -> bool;
    /// Remember `stored_path` as replaced by hand, from `source`.
    fn mark(&self, stored_path: &str, source: &str);
}

/// The download sources a run checks against (Python `download_sources`):
/// whether a file was swapped on disk since Downtify wrote it.
pub trait DownloadSources: Send + Sync {
    /// Whether the file at `full` differs from what the provider wrote.
    fn replaced_on_disk(&self, stored_path: &str, full: &Path) -> bool;
    /// Forget the provider that fetched `stored_path`.
    fn reject_file_source(&self, stored_path: &str);
}

/// What an audio-replacement run reports when it finishes: the path whose old
/// copy was dealt with, and whether that copy was removed.
pub struct AudioReceipt {
    /// The stored path of the replaced track.
    pub old_file: String,
    /// Whether the old copy was removed (else kept).
    pub source_deleted: bool,
}

/// The Deemix audio-replacement seam (Python `self.deps.audio_replacement`),
/// not ported yet.
pub trait AudioReplacement: Send + Sync {
    /// The replacement tally the status payload carries.
    fn summary(&self, run_id: i64) -> Json;
    /// Work one track's replacement, reporting progress through `on_stage`.
    fn prepare(
        &self,
        stored_path: &str,
        options: &UpgradeOptions,
        run_id: i64,
        on_stage: StageCallback,
    ) -> BoxFuture<UpgradeOutcome>;
    /// Finish the run once its queue is drained; `stopped` is set to stop
    /// early. `Err` carries the reason the run is paused instead of finished.
    fn finalize(
        &self,
        run_id: i64,
        stopped: Arc<AtomicBool>,
    ) -> BoxFuture<Result<Vec<AudioReceipt>, String>>;
}

/// Everything the run loop reads from outside itself (Python `RunnerDeps`).
pub struct RunnerDeps {
    /// The per-track driver and its context.
    pub driver: UpgradeDeps,
    /// The running Downtify version, which keys the check freshness.
    pub version: String,
    /// The saved settings, read fresh each time.
    pub settings: SettingsSource,
    /// Where progress messages go; `None` means silent.
    pub publish: Option<ProgressSink>,
    /// The Deemix replacement, when wired.
    pub audio_replacement: Option<Arc<dyn AudioReplacement>>,
    /// The hand-replaced protection, when wired.
    pub hand_replaced: Option<Arc<dyn HandReplaced>>,
    /// The download sources, when wired.
    pub download_sources: Option<Arc<dyn DownloadSources>>,
    /// The music-video store, when wired.
    pub music_videos: Option<MusicVideos>,
    /// Whether the global download queue is paused.
    pub queue_paused: QueuePaused,
    /// Whether a file's format can hold a ReplayGain tag (Python
    /// `replaygain.supported`), when wired.
    pub replaygain_supported: Option<PathPredicate>,
    /// Whether a file already has a ReplayGain track gain (Python
    /// `replaygain.has_track_gain`), when wired.
    pub replaygain_has_gain: Option<PathPredicate>,
}

/// The run's progress counters and its worker handle, behind one lock. The
/// guard is never held across an `.await`.
struct RunnerShared {
    scanned: i64,
    scan_total: i64,
    last_publish: Instant,
    finalization_error: String,
    scan_error: Option<(i64, String)>,
    pause_reason: String,
    strikes: u32,
    cancelled: bool,
    worker: Option<JoinHandle<()>>,
    /// Seconds between two music video searches (Python `self.video_lookup_gap`).
    video_lookup_gap: f64,
}

/// The scan counters a scan keeps while it walks the library (Python the
/// `tally` dict).
#[derive(Default)]
struct ScanTally {
    skipped: i64,
    plain_only: i64,
}

/// Owns the scan and the worker that drains the queue (Python
/// `LibraryUpgradeRunner`).
#[derive(Clone)]
pub struct LibraryUpgradeRunner {
    db: LibraryUpgradeStore,
    deps: Arc<RunnerDeps>,
    shared: Arc<Mutex<RunnerShared>>,
    stop: Arc<AtomicBool>,
}

impl LibraryUpgradeRunner {
    /// Build a runner over the upgrade store and its deps.
    pub fn new(db: LibraryUpgradeStore, deps: RunnerDeps) -> Self {
        LibraryUpgradeRunner {
            db,
            deps: Arc::new(deps),
            shared: Arc::new(Mutex::new(RunnerShared {
                scanned: 0,
                scan_total: 0,
                last_publish: Instant::now(),
                finalization_error: String::new(),
                scan_error: None,
                pause_reason: String::new(),
                strikes: 0,
                cancelled: false,
                worker: None,
                video_lookup_gap: VIDEO_LOOKUP_GAP,
            })),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    // ── Helpers ────────────────────────────────────────────────────────

    /// Whether a worker is still running (Python `busy`).
    pub fn busy(&self) -> bool {
        let shared = self.shared.lock().unwrap();
        shared
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }

    /// Broadcast progress, at most once a second while grinding (Python
    /// `_publish`).
    async fn publish(&self, extra: Option<Json>, throttle: bool) {
        let Some(sink) = &self.deps.publish else {
            return;
        };
        {
            let mut shared = self.shared.lock().unwrap();
            if throttle && shared.last_publish.elapsed().as_secs_f64() < _PUBLISH_INTERVAL_SECONDS {
                return;
            }
            shared.last_publish = Instant::now();
        }
        match self.status(extra).await {
            Ok(payload) => sink(payload),
            Err(_) => debug!("Library upgrade: progress broadcast failed"),
        }
    }

    /// The state a client renders: the latest run, its counts, the lyrics
    /// tally, the scan summary and where the scan is (Python `status`).
    pub async fn status(&self, extra: Option<Json>) -> Result<Json, RunnerError> {
        let run = self.db.latest_run().await?;
        let (scanned, scan_total, finalization_error, pause_reason, scan_error) = {
            let shared = self.shared.lock().unwrap();
            (
                shared.scanned,
                shared.scan_total,
                shared.finalization_error.clone(),
                shared.pause_reason.clone(),
                shared.scan_error.clone(),
            )
        };
        let Some(run) = run else {
            let idle = json!({
                "state": "idle",
                "run": Json::Null,
                "counts": {},
                "scan": {},
            });
            return self.with_found_videos(idle).await;
        };
        let run_id = run.id;
        let state = run.state.clone();
        let summary = self.summary_for(&run);
        let counts = self.db.counts(run_id).await?;
        let lyrics = lyrics_outcome(&self.db, run_id).await?;
        let mut payload = Map::new();
        payload.insert("state".to_string(), json!(state));
        payload.insert("run".to_string(), json!(run));
        payload.insert("counts".to_string(), json!(counts));
        payload.insert("lyrics".to_string(), json!(lyrics));
        payload.insert("summary".to_string(), summary);
        payload.insert(
            "scan".to_string(),
            json!({"scanned": scanned, "total": scan_total}),
        );
        if let Some(Json::Object(extra)) = extra {
            for (key, value) in extra {
                payload.insert(key, value);
            }
        }
        if !finalization_error.is_empty() {
            payload.insert("finalization_error".to_string(), json!(finalization_error));
        }
        if !pause_reason.is_empty() && state == STATE_PAUSED {
            payload.insert("pause_reason".to_string(), json!(pause_reason));
        }
        if let Some((error_run, error_message)) = &scan_error
            && *error_run == run_id
        {
            payload.insert("scan_error".to_string(), json!(error_message));
        }
        if let Some(replacement) = &self.deps.audio_replacement {
            payload.insert("replacements".to_string(), replacement.summary(run_id));
        }
        self.with_found_videos(Json::Object(payload)).await
    }

    /// `payload` with `music_videos_found` and `music_video_artists` added,
    /// whatever the latest run was (Python `_with_found_videos`).
    async fn with_found_videos(&self, mut payload: Json) -> Result<Json, RunnerError> {
        if let Some(videos) = &self.deps.music_videos {
            let found = videos.count_finds().await?;
            let artists = crate::music_video::clean_artists(
                (self.deps.settings)().get("music_video_artists"),
            )
            .len();
            if let Json::Object(map) = &mut payload {
                map.insert("music_videos_found".to_string(), json!(found));
                map.insert("music_video_artists".to_string(), json!(artists));
            }
        }
        Ok(payload)
    }

    /// Per-category counts for the finished scan of the latest run (Python
    /// `scan_summary`).
    pub async fn scan_summary(&self) -> Result<Json, RunnerError> {
        let run = self.db.latest_run().await?;
        match run {
            Some(run) => Ok(self.summary_for(&run)),
            None => Ok(json!({"categories": {}, "category_bytes": {}, "tracks": 0})),
        }
    }

    /// The stored summary of `run`, with its totals (Python `_summary_for`).
    fn summary_for(&self, run: &UpgradeRun) -> Json {
        let stored = &run.summary;
        let section = |key: &str| {
            stored
                .get(key)
                .filter(|value| is_truthy(value))
                .cloned()
                .unwrap_or_else(|| Json::Object(Map::new()))
        };
        let count = |key: &str| py_int(stored.get(key).unwrap_or(&Json::Null), 0);
        json!({
            "categories": section("categories"),
            "category_bytes": section("category_bytes"),
            "tracks": count("tracks"),
            "recently_checked": count("recently_checked"),
            "plain_lyrics_only": count("plain_lyrics_only"),
            "library_tracks": run.total_tracks,
            "library_bytes": run.total_bytes,
        })
    }

    // ── Scanning ───────────────────────────────────────────────────────

    /// Create a run and start scanning the library (Python `start_scan`).
    pub async fn start_scan(&self, options: UpgradeOptions) -> Result<Json, RunnerError> {
        if self.busy() {
            return Err(RunnerError::AlreadyRunning);
        }
        if options.replace_audio_deemix && self.deps.audio_replacement.is_none() {
            return Err(RunnerError::DeemixUnavailable);
        }
        let options_json = options.to_json();
        let run_id = self
            .db
            .create_run(&default_categories(), &options_json)
            .await?;
        {
            let mut shared = self.shared.lock().unwrap();
            shared.cancelled = false;
            self.stop.store(false, Ordering::SeqCst);
            shared.scanned = 0;
            shared.scan_total = 0;
            let runner = self.clone();
            let scan_options = options.clone();
            shared.worker = Some(tokio::spawn(async move {
                runner.scan(run_id, scan_options).await;
            }));
        }
        self.status(None).await
    }

    /// The scan worker (Python `_scan`).
    async fn scan(&self, run_id: i64, options: UpgradeOptions) {
        match self.scan_body(run_id, &options).await {
            Ok(true) => self.publish(None, false).await,
            Ok(false) => {}
            Err(error) => {
                error!("Library upgrade scan failed");
                let message = truncate(&error.to_string(), 200);
                {
                    let mut shared = self.shared.lock().unwrap();
                    shared.scan_error = Some((run_id, message));
                }
                let _ = self.db.set_state(run_id, STATE_CANCELLED).await;
                self.publish(None, false).await;
            }
        }
    }

    /// The scan proper; `Ok(true)` asks the caller to broadcast one last time,
    /// `Ok(false)` when it already ended the run (Python `_scan`'s returns).
    async fn scan_body(&self, run_id: i64, options: &UpgradeOptions) -> Result<bool, RunnerError> {
        let ctx = &self.deps.driver.context;
        let fold_extra = !options.replace_audio_deemix;
        let mut entries = list_library_entries(ctx, fold_extra, None).await;
        if options.replace_audio_deemix {
            entries.retain(|entry| {
                !(entry.file.starts_with("ext/") || entry.file.starts_with("slskd/"))
            });
        }
        // Before the songs picked by hand narrow the list: a lookup tidies the
        // found videos against the whole library.
        let videos = self.video_state(&entries, options).await?;
        entries = only_files(entries, &options.files);
        {
            let mut shared = self.shared.lock().unwrap();
            shared.scan_total = entries.len() as i64;
        }
        let synced_only = (self.deps.settings)()
            .get("lyrics_synced_only")
            .is_some_and(is_truthy);
        let files: Vec<String> = entries.iter().map(|entry| entry.file.clone()).collect();
        let checks = self.db.checks_for(&files).await?;
        let mut jobs: Vec<JobInput> = Vec::new();
        let mut checked: Vec<(String, Vec<String>)> = Vec::new();
        let mut total_bytes: i64 = 0;
        let mut tally = ScanTally::default();

        for (index, entry) in entries.iter().enumerate() {
            if self.stop.load(Ordering::SeqCst) {
                self.db.set_state(run_id, STATE_CANCELLED).await?;
                self.publish(None, false).await;
                return Ok(false);
            }
            let stored = entry.file.clone();
            total_bytes += entry.size;
            {
                let mut shared = self.shared.lock().unwrap();
                shared.scanned = (index + 1) as i64;
            }
            self.publish(None, true).await;
            if options.replace_audio_deemix {
                jobs.push(JobInput {
                    file: stored,
                    categories: vec!["audio".to_string()],
                    size: entry.size,
                    title: entry.title.clone(),
                    artist: entry.artist.clone(),
                });
                continue;
            }
            if options.categories.iter().any(|name| name == CATEGORY_ISRC) {
                jobs.extend(self.isrc_jobs(entry, &checks, options, &mut tally, CATEGORY_ISRC));
                continue;
            }
            if options
                .categories
                .iter()
                .any(|name| name == CATEGORY_ACOUSTID)
            {
                jobs.extend(self.isrc_jobs(entry, &checks, options, &mut tally, CATEGORY_ACOUSTID));
                continue;
            }
            if options
                .categories
                .iter()
                .any(|name| name == CATEGORY_REPLAYGAIN)
            {
                jobs.extend(self.replaygain_jobs(
                    entry,
                    ctx,
                    &checks,
                    options,
                    &mut tally,
                    &mut checked,
                ));
                continue;
            }
            if let Some(videos) = &videos {
                jobs.extend(self.video_jobs(entry, &checks, options, &mut tally, videos));
                continue;
            }
            let track_checks: BTreeMap<String, UpgradeCheck> = checks
                .get(&stored)
                .map(|marks| {
                    marks
                        .iter()
                        .map(|(name, mark)| (name.clone(), mark.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let due = categories_due(
                &track_checks,
                &self.deps.version,
                options.recheck_days,
                synced_only,
            );
            if due.is_empty() {
                // Every category was looked at recently: don't even read the
                // file.
                tally.skipped += 1;
                continue;
            }
            let Some(full) = resolve_track(&stored, ctx) else {
                continue;
            };
            let behind: BTreeSet<String> = track_findings(
                entry,
                &full,
                options.artwork_min_px,
                &self.deps.driver.settings,
                synced_only,
            )
            .into_iter()
            .collect();
            let found: Vec<String> = CATEGORIES
                .iter()
                .filter(|name| due.contains(**name) && behind.contains(**name))
                .map(|name| (*name).to_string())
                .collect();
            // Looking and finding nothing counts as a check, so the next scan
            // doesn't read this file again for those.
            let clean: BTreeSet<String> = due.difference(&behind).cloned().collect();
            if !clean.is_empty() {
                checked.push((
                    stored.clone(),
                    clean
                        .iter()
                        .map(|name| check_key(name, synced_only))
                        .collect(),
                ));
            }
            if synced_only
                && found.iter().any(|name| name == CATEGORY_LYRICS)
                && !read_track_lyrics(&full, &self.deps.driver.settings, true)
                    .plain
                    .is_empty()
            {
                tally.plain_only += 1;
            }
            if !found.is_empty() {
                jobs.push(JobInput {
                    file: stored,
                    categories: found,
                    size: entry.size,
                    title: entry.title.clone(),
                    artist: entry.artist.clone(),
                });
            }
        }
        self.db.record_checks(&checked, &self.deps.version).await?;
        self.db.add_jobs(run_id, &jobs).await?;
        self.db
            .set_totals(run_id, entries.len() as i64, total_bytes)
            .await?;
        self.db
            .set_summary(run_id, &summarize(&jobs, tally.skipped, tally.plain_only))
            .await?;
        self.db.set_state(run_id, STATE_READY).await?;
        if options.start_after_scan && !jobs.is_empty() && !(self.deps.queue_paused)() {
            // "Scan, then upgrade": the chosen categories, at once.
            self.db.set_categories(run_id, &options.categories).await?;
            self.begin(run_id, options.clone()).await?;
            return Ok(false);
        }
        Ok(true)
    }

    /// An ISRC (or AcoustID) scan's job for `entry`, none or one (Python
    /// `_isrc_jobs`).
    fn isrc_jobs(
        &self,
        entry: &Entry,
        checks: &CheckMap,
        options: &UpgradeOptions,
        tally: &mut ScanTally,
        category: &str,
    ) -> Vec<JobInput> {
        if !isrc::normalize(&entry.isrc).is_empty() {
            return Vec::new();
        }
        let stored = entry.file.clone();
        if check_is_fresh(
            checks.get(&stored).and_then(|marks| marks.get(category)),
            &self.deps.version,
            options.recheck_days,
        ) {
            // Looked up recently and nothing sure was found.
            tally.skipped += 1;
            return Vec::new();
        }
        vec![JobInput {
            file: stored,
            categories: vec![category.to_string()],
            size: entry.size,
            title: entry.title.clone(),
            artist: entry.artist.clone(),
        }]
    }

    /// A ReplayGain scan's job for `entry`, none or one (Python
    /// `_replaygain_jobs`).
    #[allow(clippy::too_many_arguments)]
    fn replaygain_jobs(
        &self,
        entry: &Entry,
        ctx: &LibraryContext,
        checks: &CheckMap,
        options: &UpgradeOptions,
        tally: &mut ScanTally,
        checked: &mut Vec<(String, Vec<String>)>,
    ) -> Vec<JobInput> {
        let stored = entry.file.clone();
        if check_is_fresh(
            checks
                .get(&stored)
                .and_then(|marks| marks.get(CATEGORY_REPLAYGAIN)),
            &self.deps.version,
            options.recheck_days,
        ) {
            tally.skipped += 1;
            return Vec::new();
        }
        let Some(supported) = &self.deps.replaygain_supported else {
            return Vec::new();
        };
        let Some(full) = resolve_track(&stored, ctx) else {
            return Vec::new();
        };
        if !supported(&full) {
            return Vec::new();
        }
        let has_gain = self
            .deps
            .replaygain_has_gain
            .as_ref()
            .is_some_and(|has_gain| has_gain(&full));
        if has_gain {
            // Looking and finding it tagged is a check like any other.
            checked.push((stored, vec![CATEGORY_REPLAYGAIN.to_string()]));
            return Vec::new();
        }
        vec![JobInput {
            file: stored,
            categories: vec![CATEGORY_REPLAYGAIN.to_string()],
            size: entry.size,
            title: entry.title.clone(),
            artist: entry.artist.clone(),
        }]
    }

    /// For a music video scan, the songs that have a video, the songs one was
    /// found for, and the artists a lookup is limited to; `None` for any other
    /// scan (Python `_video_state`).
    async fn video_state(
        &self,
        entries: &[Entry],
        options: &UpgradeOptions,
    ) -> Result<Option<VideoState>, RunnerError> {
        if !options
            .categories
            .iter()
            .any(|name| VIDEO_CATEGORIES.contains(&name.as_str()))
        {
            return Ok(None);
        }
        let Some(store) = &self.deps.music_videos else {
            return Err(RunnerError::VideosUnavailable);
        };
        if options
            .categories
            .iter()
            .any(|name| name == CATEGORY_VIDEO_LOOKUP)
        {
            let keep: HashSet<String> = entries.iter().map(|entry| entry.file.clone()).collect();
            store.prune_finds(&keep).await?;
        }
        let have: HashSet<String> = store.all().await?.into_iter().map(|row| row.file).collect();
        let found: HashSet<String> = store
            .finds()
            .await?
            .into_iter()
            .map(|row| row.file)
            .collect();
        let only =
            crate::music_video::clean_artists((self.deps.settings)().get("music_video_artists"));
        Ok(Some((have, found, only)))
    }

    /// A music video scan's job for `entry`, none or one (Python `_video_jobs`).
    fn video_jobs(
        &self,
        entry: &Entry,
        checks: &CheckMap,
        options: &UpgradeOptions,
        tally: &mut ScanTally,
        videos: &VideoState,
    ) -> Vec<JobInput> {
        let stored = entry.file.clone();
        let (have, found, _only) = videos;
        if have.contains(&stored) {
            return Vec::new();
        }
        let category = if options
            .categories
            .iter()
            .any(|name| name == CATEGORY_VIDEO_LOOKUP)
        {
            if found.contains(&stored) {
                // On the list already, waiting to be picked.
                return Vec::new();
            }
            let names =
                crate::music_video::names_of(&entry.artists, &entry.album_artist, &entry.artist);
            if !crate::music_video::artist_wanted(
                (self.deps.settings)().get("music_video_artists"),
                &names,
            ) {
                return Vec::new();
            }
            if check_is_fresh(
                checks.get(&stored).and_then(|marks| marks.get(CHECK_VIDEO)),
                &self.deps.version,
                options.recheck_days,
            ) {
                // Asked recently: no video, or one YouTube won't give.
                tally.skipped += 1;
                return Vec::new();
            }
            CATEGORY_VIDEO_LOOKUP.to_string()
        } else if found.contains(&stored) {
            CATEGORY_VIDEO.to_string()
        } else {
            return Vec::new();
        };
        vec![JobInput {
            file: stored,
            categories: vec![category],
            size: entry.size,
            title: entry.title.clone(),
            artist: entry.artist.clone(),
        }]
    }

    // ── Running ────────────────────────────────────────────────────────

    /// Start the run for `categories` off the latest finished scan (Python
    /// `start`).
    pub async fn start(&self, categories: &[String]) -> Result<Json, RunnerError> {
        if (self.deps.queue_paused)() {
            return Err(RunnerError::QueuePaused);
        }
        if self.busy() {
            return Err(RunnerError::AlreadyRunning);
        }
        let Some(run) = self.db.latest_run().await? else {
            return Err(RunnerError::ScanFirst);
        };
        if run.state != STATE_READY && run.state != STATE_PAUSED {
            return Err(RunnerError::ScanFirst);
        }
        let run_id = run.id;
        let scanned = options_from(&run.options);
        let mut categories = categories.to_vec();
        if scanned
            .categories
            .iter()
            .any(|name| name == ISRC_LOOKUP_ONLY)
            && categories.iter().any(|name| name == CATEGORY_ISRC)
        {
            // A "look up only" scan never turns into a writing run.
            categories = vec![CATEGORY_ISRC.to_string(), ISRC_LOOKUP_ONLY.to_string()];
        }
        if scanned
            .categories
            .iter()
            .any(|name| name == ACOUSTID_LOOKUP_ONLY)
            && categories.iter().any(|name| name == CATEGORY_ACOUSTID)
        {
            categories = vec![
                CATEGORY_ACOUSTID.to_string(),
                ACOUSTID_LOOKUP_ONLY.to_string(),
            ];
        }
        // Remembered so a resume after a restart runs the same categories the
        // user picked, not everything the scan found.
        self.db.set_categories(run_id, &categories).await?;
        let options = UpgradeOptions {
            categories,
            ..scanned
        };
        self.begin(run_id, options).await?;
        self.status(None).await
    }

    /// Point the runner at `run_id` and start draining its queue (Python
    /// `_begin`).
    async fn begin(&self, run_id: i64, options: UpgradeOptions) -> Result<(), RunnerError> {
        {
            let mut shared = self.shared.lock().unwrap();
            shared.cancelled = false;
            shared.finalization_error = String::new();
            shared.pause_reason = String::new();
            shared.strikes = 0;
        }
        self.stop.store(false, Ordering::SeqCst);
        self.db.requeue_running(run_id).await?;
        self.db.set_state(run_id, STATE_RUNNING).await?;
        let runner = self.clone();
        let run_options = options.clone();
        // A background task plays the part of the legacy worker thread.
        let worker = tokio::spawn(async move { runner.run(run_id, run_options).await });
        let mut shared = self.shared.lock().unwrap();
        shared.worker = Some(worker);
        Ok(())
    }

    /// The run worker: drain the queue, then finish (Python `_run`).
    async fn run(&self, run_id: i64, options: UpgradeOptions) {
        let wanted: HashSet<String> = options.categories.iter().cloned().collect();
        while !self.stop.load(Ordering::SeqCst) {
            match self.db.take_next(run_id).await {
                Ok(Some(job)) => {
                    let stored = job.file.clone();
                    let todo: Vec<String> = job
                        .categories
                        .into_iter()
                        .filter(|name| wanted.contains(name))
                        .collect();
                    if todo.is_empty() {
                        let _ = self
                            .db
                            .finish_job(run_id, &stored, JOB_SKIPPED, "Not selected", &[])
                            .await;
                        continue;
                    }
                    self.process(run_id, &stored, &options, &todo).await;
                    self.publish(None, true).await;
                }
                Ok(None) => {
                    self.finalize_audio(run_id, &options, &wanted).await;
                    self.publish(None, false).await;
                    return;
                }
                Err(error) => {
                    warn!("Library upgrade: queue read failed: {error}");
                    return;
                }
            }
        }
        let cancelled = { self.shared.lock().unwrap().cancelled };
        let state = if cancelled {
            STATE_CANCELLED
        } else {
            STATE_PAUSED
        };
        let _ = self.db.requeue_running(run_id).await;
        let _ = self.db.set_state(run_id, state).await;
        self.publish(None, false).await;
    }

    /// Once the queue is drained, finalize an audio-replacement run and set the
    /// run's final state (Python `_run`'s tail). Returns `true` when a failure
    /// paused the run instead (its state is already set).
    async fn finalize_audio(
        &self,
        run_id: i64,
        options: &UpgradeOptions,
        wanted: &HashSet<String>,
    ) -> bool {
        if options.replace_audio_deemix && wanted.contains("audio") {
            let receipts = match &self.deps.audio_replacement {
                Some(replacement) => replacement.finalize(run_id, self.stop.clone()).await,
                // The original would raise here; the seam is simply absent.
                None => Err("Deemix replacement is unavailable".to_string()),
            };
            match receipts {
                Ok(receipts) => {
                    for receipt in receipts {
                        let detail = if receipt.source_deleted {
                            "Deemix imported; old copy removed"
                        } else {
                            "Deemix imported; original kept"
                        };
                        let _ = self
                            .db
                            .finish_job(
                                run_id,
                                &receipt.old_file,
                                JOB_DONE,
                                detail,
                                &["audio".to_string()],
                            )
                            .await;
                    }
                }
                Err(error) => {
                    let cancelled = { self.shared.lock().unwrap().cancelled };
                    self.shared.lock().unwrap().finalization_error = truncate(&error, 200);
                    let state = if cancelled {
                        STATE_CANCELLED
                    } else {
                        STATE_PAUSED
                    };
                    let _ = self.db.set_state(run_id, state).await;
                    return true;
                }
            }
        }
        let _ = self.db.set_state(run_id, STATE_DONE).await;
        false
    }

    /// Whether `stored`'s audio was replaced by hand (Python `_kept_by_hand`).
    fn kept_by_hand(&self, stored: &str) -> bool {
        if let Some(hand) = &self.deps.hand_replaced
            && hand.protected(stored)
        {
            return true;
        }
        let Some(sources) = &self.deps.download_sources else {
            return false;
        };
        let Some(full) = resolve_track(stored, &self.deps.driver.context) else {
            return false;
        };
        if !sources.replaced_on_disk(stored, &full) {
            return false;
        }
        if let Some(hand) = &self.deps.hand_replaced {
            hand.mark(stored, "disk");
        }
        sources.reject_file_source(stored);
        true
    }

    /// Work one queued track (Python `_process`).
    async fn process(&self, run_id: i64, stored: &str, options: &UpgradeOptions, todo: &[String]) {
        let on_stage: StageCallback = {
            let db = self.db.clone();
            let stored = stored.to_string();
            Arc::new(move |stage: &str| {
                let db = db.clone();
                let stored = stored.clone();
                let stage = stage.to_string();
                tokio::spawn(async move {
                    let _ = db.set_stage(run_id, &stored, &stage).await;
                });
            })
        };

        let mut todo: Vec<String> = todo.to_vec();
        if todo.iter().any(|name| name == "audio") && self.kept_by_hand(stored) {
            // Audio an admin picked by hand isn't swapped for a match.
            todo.retain(|name| name != "audio");
            if todo.is_empty() {
                let _ = self
                    .db
                    .finish_job(
                        run_id,
                        stored,
                        JOB_SKIPPED,
                        "Audio replaced by hand; kept",
                        &[],
                    )
                    .await;
                return;
            }
        }

        let outcome = if todo.iter().any(|name| name == "audio") {
            match &self.deps.audio_replacement {
                Some(replacement) if options.replace_audio_deemix => {
                    replacement.prepare(stored, options, run_id, on_stage).await
                }
                _ => UpgradeOutcome {
                    status: JOB_FAILED.to_string(),
                    detail: "Audio replacement was not enabled for this scan".to_string(),
                    ..UpgradeOutcome::default()
                },
            }
        } else {
            let mut categories = todo.clone();
            // The look-up-only marker rides along: it is no job's category, so
            // `todo` never has it.
            for name in &options.categories {
                if LOOKUP_ONLY.contains(&name.as_str()) {
                    categories.push(name.clone());
                }
            }
            let driver_options = UpgradeOptions {
                categories,
                artwork_min_px: options.artwork_min_px,
                artwork_source: options.artwork_source.clone(),
                recheck_days: options.recheck_days,
                ..UpgradeOptions::default()
            };
            upgrade_track(stored, &self.deps.driver, &driver_options, Some(on_stage)).await
        };

        let _ = self
            .db
            .finish_job(
                run_id,
                stored,
                &outcome.status,
                &outcome.detail,
                &outcome.changed,
            )
            .await;
        let strikes = {
            let mut shared = self.shared.lock().unwrap();
            shared.strikes = if outcome.strike {
                shared.strikes.saturating_add(1)
            } else {
                0
            };
            shared.strikes
        };
        if strikes >= VIDEO_MAX_STRIKES {
            self.pause_with(format!(
                "Paused after {strikes} failures in a row: {}",
                outcome.detail
            ));
        }
        if outcome.status != JOB_FAILED && outcome.checked {
            // Only the categories this run actually looked at: the rest stay
            // due, so a later run for them still considers the track.
            let synced_only = (self.deps.settings)()
                .get("lyrics_synced_only")
                .is_some_and(is_truthy);
            let marks: Vec<String> = todo
                .iter()
                .map(|name| check_key(name, synced_only))
                .collect();
            let _ = self
                .db
                .record_check(
                    stored,
                    &marks,
                    &self.deps.version,
                    outcome.artwork_px,
                    &outcome.artwork_source,
                )
                .await;
        }
        let gap = { self.shared.lock().unwrap().video_lookup_gap };
        if outcome.asked && gap > 0.0 {
            // Cut short by a pause or a stop.
            self.wait_gap(gap).await;
        }
    }

    /// Wait `gap` seconds for the next music video search, cut short by a stop
    /// (Python `self._stop.wait(gap)`).
    async fn wait_gap(&self, gap: f64) {
        let deadline = Instant::now() + Duration::from_secs_f64(gap);
        while !self.stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Pause the run from the inside, and say why (Python `_pause_with`).
    fn pause_with(&self, reason: String) {
        warn!("Library upgrade paused: {reason}");
        let mut shared = self.shared.lock().unwrap();
        shared.pause_reason = truncate(&reason, 300);
        shared.cancelled = false;
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Ask the run to pause (Python `pause`).
    pub async fn pause(&self) -> Result<Json, RunnerError> {
        {
            let mut shared = self.shared.lock().unwrap();
            shared.cancelled = false;
        }
        self.stop.store(true, Ordering::SeqCst);
        self.status(None).await
    }

    /// Ask the run to stop; a worker already gone is cancelled outright
    /// (Python `cancel`).
    pub async fn cancel(&self) -> Result<Json, RunnerError> {
        let run = self.db.latest_run().await?;
        {
            let mut shared = self.shared.lock().unwrap();
            shared.cancelled = true;
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(run) = run
            && !self.busy()
        {
            self.db.set_state(run.id, STATE_CANCELLED).await?;
        }
        self.status(None).await
    }

    /// Resume the latest paused run (Python `resume`).
    pub async fn resume(&self) -> Result<Json, RunnerError> {
        let run = self.db.latest_run().await?;
        match run {
            Some(run) if run.state == STATE_PAUSED => {
                let categories = normalize_categories(Some(&json!(run.categories)));
                self.start(&categories).await
            }
            _ => Err(RunnerError::NothingToResume),
        }
    }

    /// Pick a run back up when the process died mid-upgrade (Python
    /// `resume_after_restart`).
    pub async fn resume_after_restart(&self) -> Result<(), RunnerError> {
        let Some(run) = self.db.latest_run().await? else {
            return Ok(());
        };
        let run_id = run.id;
        if run.state == STATE_SCANNING {
            // A half-finished scan can't be trusted; drop it.
            self.db.delete_run_jobs(run_id).await?;
            self.db.set_state(run_id, STATE_CANCELLED).await?;
            return Ok(());
        }
        if run.state != STATE_RUNNING {
            return Ok(());
        }
        let requeued = self.db.requeue_running(run_id).await?;
        if (self.deps.queue_paused)() {
            self.db.set_state(run_id, STATE_PAUSED).await?;
            return Ok(());
        }
        let options = UpgradeOptions {
            categories: normalize_categories(Some(&json!(run.categories))),
            ..options_from(&run.options)
        };
        info!("Library upgrade: resuming run {run_id} ({requeued} track(s) re-queued)");
        self.begin(run_id, options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use downtify_core::paths::ResolvedLibraryRoots;

    fn entry() -> Entry {
        Entry {
            title: "Track".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            album_artist: "Artist".into(),
            year: "1999".into(),
            track_number: 3,
            ..Default::default()
        }
    }

    #[test]
    fn check_key_keeps_synced_lyrics_apart_and_merges_the_video_steps() {
        assert_eq!(check_key(CATEGORY_LYRICS, false), "lyrics");
        assert_eq!(check_key(CATEGORY_LYRICS, true), CHECK_LYRICS_SYNCED);
        assert_eq!(check_key(CATEGORY_ARTWORK, true), "artwork");
        assert_eq!(check_key(CATEGORY_VIDEO_LOOKUP, false), CHECK_VIDEO);
        assert_eq!(check_key(CATEGORY_VIDEO, false), CHECK_VIDEO);
    }

    // ── test_library_upgrade:test_categories_from_a_request_... ────────
    #[test]
    fn categories_from_a_request_are_filtered_and_ordered() {
        let raw = json!(["lyrics", "artwork"]);
        assert_eq!(
            normalize_categories(Some(&raw)),
            vec![CATEGORY_ARTWORK.to_string(), CATEGORY_LYRICS.to_string()]
        );
        let nonsense = json!(["nonsense"]);
        assert_eq!(normalize_categories(Some(&nonsense)), default_categories());
        assert_eq!(normalize_categories(None), default_categories());
    }

    #[test]
    fn an_opt_in_category_runs_alone() {
        let isrc = json!(["isrc", "artwork"]);
        assert_eq!(
            normalize_categories(Some(&isrc)),
            vec![CATEGORY_ISRC.to_string()]
        );
        let isrc_lookup = json!(["isrc", "isrc_lookup"]);
        assert_eq!(
            normalize_categories(Some(&isrc_lookup)),
            vec![CATEGORY_ISRC.to_string(), ISRC_LOOKUP_ONLY.to_string()]
        );
        // Asking for both video steps only looks up.
        let video = json!(["music_video", "music_video_lookup"]);
        assert_eq!(
            normalize_categories(Some(&video)),
            vec![CATEGORY_VIDEO_LOOKUP.to_string()]
        );
    }

    // ── test_library_upgrade:test_options_are_clamped ──────────────────
    #[test]
    fn options_are_clamped() {
        let payload = json!({
            "artwork_min_px": 99999,
            "artwork_source": "not-a-source",
            "recheck_days": -5,
        });
        let options = options_from(&payload);
        assert_eq!(options.artwork_min_px, 3000);
        assert_eq!(options.artwork_source, PREFERENCE_HIGHEST);
        assert_eq!(options.recheck_days, 0);
    }

    #[test]
    fn a_missing_or_odd_value_falls_back_to_the_default() {
        let options = options_from(&Json::Object(Map::new()));
        assert_eq!(options.artwork_min_px, DEFAULT_ARTWORK_MIN_PX);
        assert_eq!(options.recheck_days, DEFAULT_RECHECK_DAYS);
        assert_eq!(options.categories, default_categories());
        assert!(!options.start_after_scan);

        // A numeric string parses; a graph of nonsense does not.
        let payload = json!({"artwork_min_px": "1500", "recheck_days": "soon"});
        let options = options_from(&payload);
        assert_eq!(options.artwork_min_px, 1500);
        assert_eq!(options.recheck_days, DEFAULT_RECHECK_DAYS);
    }

    #[test]
    fn options_round_trip_through_their_json() {
        let payload = json!({"files": ["a.mp3"], "start_after_scan": true});
        let options = options_from(&payload);
        assert!(options.start_after_scan);
        assert_eq!(options.files, vec!["a.mp3".to_string()]);
        let stored = options.to_json();
        assert_eq!(stored["start_after_scan"], json!(true));
        assert_eq!(stored["files"], json!(["a.mp3"]));
        // An ordinary run keeps its JSON to the four core fields.
        let plain = UpgradeOptions::default().to_json();
        assert!(plain.get("files").is_none());
        assert!(plain.get("start_after_scan").is_none());
        assert_eq!(plain["artwork_min_px"], json!(DEFAULT_ARTWORK_MIN_PX));
    }

    #[test]
    fn a_deemix_recording_only_keeps_a_plain_id_and_a_library_path() {
        let payload = json!({
            "replace_audio_deemix": true,
            "delete_replaced_audio": true,
            "deemix_recordings": {
                "Artist/Album/a.mp3": 12345,
                "/etc/passwd": 1,
                "ext/x/a.mp3": 2,
                "slskd/a.mp3": 3,
                "Artist/../a.mp3": 4,
                "Artist/b.mp3": "abc",
                "Artist/c.mp3": 0,
            },
        });
        let options = options_from(&payload);
        assert!(options.replace_audio_deemix);
        assert!(options.delete_replaced_audio);
        assert_eq!(options.deemix_recordings.len(), 1);
        assert_eq!(
            options.deemix_recordings.get("Artist/Album/a.mp3"),
            Some(&"12345".to_string())
        );
    }

    #[test]
    fn missing_tag_fields_are_a_metadata_finding() {
        assert!(metadata_gaps(&entry()).is_empty());

        let mut missing = entry();
        missing.album = "  ".into();
        missing.year = String::new();
        missing.track_number = 0;
        assert_eq!(
            metadata_gaps(&missing),
            vec![
                "album".to_string(),
                "year".to_string(),
                "track_number".to_string()
            ]
        );
    }

    // ── test_library_upgrade: what counts as behind ────────────────────
    /// The LRC placement settings a `track_findings` / `has_lyrics` call
    /// uses, with sidecars kept beside the audio.
    fn lrc_beside(dir: &Path) -> LrcSettings {
        LrcSettings {
            beside: true,
            dir: dir.join("lyrics"),
            roots: ResolvedLibraryRoots::from_dirs(dir, None, &[]),
        }
    }

    #[test]
    fn a_small_cover_and_missing_lyrics_are_findings() {
        let temp = TempDir::new("findings");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let settings = lrc_beside(&temp.0);
        let mut source = entry();
        source.cover_px = 300;

        let found = track_findings(&source, &track, 600, &settings, false);
        assert_eq!(
            found,
            vec![CATEGORY_ARTWORK.to_string(), CATEGORY_LYRICS.to_string()]
        );
    }

    #[test]
    fn a_large_cover_is_not_a_finding() {
        let temp = TempDir::new("large-cover");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let settings = lrc_beside(&temp.0);
        let mut source = entry();
        source.cover_px = 1200;

        let found = track_findings(&source, &track, 600, &settings, false);
        assert!(!found.contains(&CATEGORY_ARTWORK.to_string()));
    }

    #[test]
    fn a_cover_exactly_at_the_target_is_left_alone() {
        let temp = TempDir::new("at-target");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let settings = lrc_beside(&temp.0);
        let mut source = entry();
        source.cover_px = 600;

        let found = track_findings(&source, &track, 600, &settings, false);
        assert!(!found.contains(&CATEGORY_ARTWORK.to_string()));
    }

    #[test]
    fn an_lrc_sidecar_counts_as_having_lyrics() {
        let temp = TempDir::new("sidecar");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        std::fs::write(temp.0.join("a.lrc"), "[00:01.00] line").unwrap();
        let settings = lrc_beside(&temp.0);
        let mut source = entry();
        source.cover_px = 1200;

        // Complete tags, a big cover and a sidecar: nothing is behind.
        assert!(track_findings(&source, &track, 600, &settings, false).is_empty());
    }

    #[test]
    fn synced_only_wants_a_timed_sidecar() {
        let temp = TempDir::new("synced");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let settings = lrc_beside(&temp.0);

        // No lyrics at all: neither reading finds any.
        assert!(!has_lyrics(&track, &settings, false));
        assert!(!has_lyrics(&track, &settings, true));

        // A timed sidecar counts for both the plain and the synced-only read.
        std::fs::write(temp.0.join("a.lrc"), "[00:01.00] line").unwrap();
        assert!(has_lyrics(&track, &settings, false));
        assert!(has_lyrics(&track, &settings, true));
    }

    // ── test_library_upgrade: describing the track ─────────────────────
    #[test]
    fn song_from_tags_splits_the_artists_on_the_semicolon() {
        let mut source = entry();
        source.artist = "A ; B".into();
        let song = song_from_tags(&source);

        assert_eq!(song.artists, vec!["A".to_string(), "B".to_string()]);
        assert_eq!(song.artist, "A ; B");
        assert_eq!(song.name, "Track");
        assert_eq!(song.album_name, "Album");
        assert_eq!(song.album_artist.as_deref(), Some("Artist"));
        assert_eq!(song.year, "1999");
        assert_eq!(song.track_number, Some(3));
        assert!(song.song_id.is_empty());
    }

    #[test]
    fn song_without_a_spotify_id_is_only_the_files_own_tags() {
        let song = song_for_track(&entry(), "", false, |_, _| None);

        assert_eq!(song.name, "Track");
        assert_eq!(song.artists, vec!["Artist".to_string()]);
        assert_eq!(song.album_name, "Album");
        // The original guards `'song_id' not in song`; here it stays empty.
        assert!(song.song_id.is_empty());
    }

    #[test]
    fn refreshed_metadata_never_blanks_what_the_file_has() {
        let id = "1".repeat(22);
        let song = song_for_track(&entry(), &id, true, |_id, _with_album| {
            Some(Song {
                album_name: String::new(),
                year: "1999".to_string(),
                track_number: Some(7),
                ..Song::default()
            })
        });

        assert_eq!(song.album_name, "Album"); // kept, the remote had none
        assert_eq!(song.year, "1999");
        assert_eq!(song.track_number, Some(7));
    }

    #[test]
    fn a_failing_spotify_lookup_falls_back_to_the_tags() {
        let id = "1".repeat(22);
        let song = song_for_track(&entry(), &id, true, |_id, _with_album| None);

        assert_eq!(song.album_name, "Album");
        assert_eq!(song.song_id, id);
    }

    #[test]
    fn the_album_is_only_looked_up_when_the_file_has_none() {
        use std::cell::Cell;

        let id = "1".repeat(22);
        let asked = Cell::new(None);
        let _ = song_for_track(&entry(), &id, true, |_, with_album| {
            asked.set(Some(with_album));
            None
        });
        // The file already has an album, so the extra lookup is skipped.
        assert_eq!(asked.get(), Some(false));

        let mut bare = entry();
        bare.album = String::new();
        let asked = Cell::new(None);
        let _ = song_for_track(&bare, &id, true, |_, with_album| {
            asked.set(Some(with_album));
            None
        });
        assert_eq!(asked.get(), Some(true));
    }

    #[test]
    fn merge_remote_keeps_local_values_the_remote_leaves_empty() {
        let local = song_from_tags(&entry());
        // Everything empty/false/zero, plus one real value.
        let remote = Song {
            year: "2001".to_string(),
            track_number: Some(0),
            explicit: false,
            ..Song::default()
        };

        let merged = merge_remote(local, &remote);
        assert_eq!(merged.name, "Track"); // remote had none
        assert_eq!(merged.album_name, "Album"); // remote had none
        assert_eq!(merged.year, "2001"); // remote filled it
        // A remote zero is ignored, like the original's `0 in (None, '', [], 0)`.
        assert_eq!(merged.track_number, Some(3));
    }

    #[test]
    fn the_summary_tallies_each_category() {
        let jobs = vec![
            JobInput {
                file: "a.mp3".into(),
                categories: vec![CATEGORY_ARTWORK.into(), CATEGORY_LYRICS.into()],
                size: 10,
                ..Default::default()
            },
            JobInput {
                file: "b.mp3".into(),
                categories: vec![CATEGORY_ARTWORK.into()],
                size: 20,
                ..Default::default()
            },
        ];
        let summary = summarize(&jobs, 5, 2);
        assert_eq!(summary["tracks"], json!(2));
        assert_eq!(summary["recently_checked"], json!(5));
        assert_eq!(summary["plain_lyrics_only"], json!(2));
        assert_eq!(summary["categories"]["artwork"], json!(2));
        assert_eq!(summary["category_bytes"]["artwork"], json!(30));
        assert_eq!(summary["categories"]["lyrics"], json!(1));
        // An ordinary run lists only the default three.
        assert!(summary["categories"].get("isrc").is_none());
    }

    #[test]
    fn an_opt_in_category_appears_in_the_summary_once_queued() {
        let jobs = vec![JobInput {
            file: "a.mp3".into(),
            categories: vec![CATEGORY_ISRC.into()],
            size: 7,
            ..Default::default()
        }];
        let summary = summarize(&jobs, 0, 0);
        assert_eq!(summary["categories"]["isrc"], json!(1));
        assert_eq!(summary["category_bytes"]["isrc"], json!(7));
    }

    #[test]
    fn the_staging_path_keeps_the_extension() {
        let staged = staging_path(Path::new("/music/Artist/Album/a.mp3"));
        assert_eq!(
            staged,
            PathBuf::from(format!("/music/Artist/Album/a{UPGRADE_STAGING_MARKER}.mp3"))
        );
        assert_eq!(
            staged.file_name().unwrap().to_string_lossy().to_string(),
            format!("a{UPGRADE_STAGING_MARKER}.mp3")
        );
    }

    // ── Scan helpers ───────────────────────────────────────────────────
    fn entry_named(file: &str) -> Entry {
        Entry {
            file: file.into(),
            ..Default::default()
        }
    }

    /// A check made a day ago by `version`, so [`check_is_fresh`] sees it as
    /// recent for a thirty-day window.
    fn recent_check(version: &str) -> UpgradeCheck {
        UpgradeCheck {
            checked_at: (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339(),
            app_version: version.into(),
            artwork_px: 1200,
            artwork_source: PREFERENCE_HIGHEST.into(),
        }
    }

    #[test]
    fn only_files_narrows_to_the_named_tracks() {
        let entries = vec![
            entry_named("a.mp3"),
            entry_named("b.mp3"),
            entry_named("c.mp3"),
        ];
        let all = only_files(entries.clone(), &[]);
        assert_eq!(all.len(), 3);

        let named = vec!["c.mp3".to_string(), "a.mp3".to_string()];
        let narrowed = only_files(entries, &named);
        let files: Vec<String> = narrowed.into_iter().map(|entry| entry.file).collect();
        // Library order is kept; the request's order does not matter.
        assert_eq!(files, vec!["a.mp3".to_string(), "c.mp3".to_string()]);
    }

    #[test]
    fn a_check_leaves_only_its_own_category_fresh() {
        let mut checks: BTreeMap<String, UpgradeCheck> = BTreeMap::new();
        checks.insert(CATEGORY_ARTWORK.to_string(), recent_check("3.0.0"));

        let due = categories_due(&checks, "3.0.0", 30, false);
        // Artwork was looked at, so it is not due...
        assert!(!due.contains(CATEGORY_ARTWORK));
        // ...but lyrics and metadata never were.
        assert!(due.contains(CATEGORY_LYRICS));
        assert!(due.contains(CATEGORY_METADATA));
    }

    #[test]
    fn a_check_is_only_fresh_for_the_version_that_made_it() {
        let mut checks: BTreeMap<String, UpgradeCheck> = BTreeMap::new();
        checks.insert(CATEGORY_ARTWORK.to_string(), recent_check("3.0.0"));

        // A newer Downtify may do better, so its checks start over.
        assert!(categories_due(&checks, "3.1.0", 30, false).contains(CATEGORY_ARTWORK));
        // A zero recheck window expires everything.
        assert!(categories_due(&checks, "3.0.0", 0, false).contains(CATEGORY_ARTWORK));
        // A track with no checks at all has every category due.
        let empty: BTreeMap<String, UpgradeCheck> = BTreeMap::new();
        assert_eq!(
            categories_due(&empty, "3.0.0", 30, false).len(),
            CATEGORIES.len()
        );
    }

    #[test]
    fn synced_lyrics_are_remembered_apart() {
        let mut checks: BTreeMap<String, UpgradeCheck> = BTreeMap::new();
        checks.insert(CHECK_LYRICS_SYNCED.to_string(), recent_check("3.0.0"));

        // Looked at with Time-synced lyrics only on: with it on, lyrics are
        // fresh...
        assert!(!categories_due(&checks, "3.0.0", 30, true).contains(CATEGORY_LYRICS));
        // ...but an ordinary run still wants to look at them.
        assert!(categories_due(&checks, "3.0.0", 30, false).contains(CATEGORY_LYRICS));
    }

    // ── Safe file replacement ──────────────────────────────────────────
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-upgrade-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A PCM WAV of `seconds` of silence the tag reader can measure.
    fn write_wav(path: &Path, seconds: f64) {
        let sample_rate: u32 = 44_100;
        let channels: u16 = 2;
        let bits: u16 = 16;
        let byte_rate = sample_rate * u32::from(channels) * u32::from(bits) / 8;
        let block_align = channels * bits / 8;
        let data_len = (byte_rate as f64 * seconds).round() as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &bytes).unwrap();
    }

    fn set_mtime(path: &Path, stamp: SystemTime) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(stamp))
            .unwrap();
    }

    #[test]
    fn a_missing_or_empty_copy_is_rejected() {
        let temp = TempDir::new("verify");
        let missing = temp.0.join("missing.wav");
        assert_eq!(audio_length(&missing), 0.0);
        assert!(!verify_replacement(&missing, 0.0));

        let empty = temp.0.join("empty.wav");
        std::fs::write(&empty, b"").unwrap();
        assert!(!verify_replacement(&empty, 0.0));
    }

    #[test]
    fn a_copy_of_the_same_length_is_accepted_within_tolerance() {
        let temp = TempDir::new("tolerance");
        let track = temp.0.join("a.wav");
        write_wav(&track, 3.0);
        let length = audio_length(&track);
        assert!(length > 0.0, "the tag reader measures the file");
        // No expected length: any readable audio passes.
        assert!(verify_replacement(&track, 0.0));
        // Within the tolerance passes; a truncated copy does not.
        assert!(verify_replacement(&track, length + 1.0));
        assert!(!verify_replacement(&track, length + 5.0));
    }

    #[test]
    fn staging_copies_the_file_and_commit_keeps_the_timestamp() {
        let temp = TempDir::new("commit");
        let track = temp.0.join("a.wav");
        write_wav(&track, 3.0);
        // A stable timestamp the Library's "recently added" order depends on.
        let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        set_mtime(&track, stamp);

        let staged = stage(&track).unwrap();
        assert_eq!(staged.staged, staging_path(&track));
        assert!(staged.staged.is_file());
        assert!((staged.duration - 3.0).abs() < 0.1);

        // The tag writer rewrites the working copy; commit swaps it in.
        write_wav(&staged.staged, 3.0);
        assert!(commit(&staged));
        assert!(!staged.staged.exists());
        assert!(track.is_file());
        assert_eq!(
            std::fs::metadata(&track).unwrap().modified().unwrap(),
            stamp
        );
    }

    #[test]
    fn a_truncated_copy_is_thrown_away_and_the_original_kept() {
        let temp = TempDir::new("truncate");
        let track = temp.0.join("a.wav");
        write_wav(&track, 3.0);
        let original = std::fs::read(&track).unwrap();

        let staged = stage(&track).unwrap();
        // The tag writer blew up and left the copy empty.
        std::fs::write(&staged.staged, b"").unwrap();

        assert!(!commit(&staged));
        assert!(!staged.staged.exists());
        assert_eq!(std::fs::read(&track).unwrap(), original);
    }

    #[test]
    fn discard_removes_the_working_copy() {
        let temp = TempDir::new("discard");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);

        let staged = stage(&track).unwrap();
        assert!(staged.staged.is_file());
        discard(&staged);
        assert!(!staged.staged.exists());
        assert!(track.is_file());
    }

    #[test]
    fn resolve_track_finds_a_stored_path() {
        let temp = TempDir::new("resolve");
        let track = temp.0.join("Artist/Album/a.wav");
        write_wav(&track, 1.0);
        let ctx = LibraryContext::new(temp.0.clone());
        assert_eq!(
            resolve_track("Artist/Album/a.wav", &ctx),
            Some(std::fs::canonicalize(&track).unwrap())
        );
        assert_eq!(resolve_track("Artist/Album/gone.wav", &ctx), None);
    }

    // ── Picking what to write ──────────────────────────────────────────
    /// The artwork category on its own, at the given target size.
    fn artwork_only(min_px: i64) -> UpgradeOptions {
        UpgradeOptions {
            categories: vec![CATEGORY_ARTWORK.to_string()],
            artwork_min_px: min_px,
            ..UpgradeOptions::default()
        }
    }

    /// The lyrics category on its own.
    fn lyrics_only() -> UpgradeOptions {
        UpgradeOptions {
            categories: vec![CATEGORY_LYRICS.to_string()],
            ..UpgradeOptions::default()
        }
    }

    #[tokio::test]
    async fn a_right_sized_cover_is_left_alone() {
        // The `have >= artwork_min_px` short-circuit of
        // `test_artwork_upgrade_is_skipped_when_no_source_has_anything_bigger`
        // (`tests/test_library_upgrade.py`): a cover already at the target is
        // never fetched for.
        let temp = TempDir::new("pick-artwork-big");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let mut source = entry();
        source.cover_px = 1200;

        let picked = pick_artwork(
            &HttpClient::new(),
            &song_from_tags(&source),
            &track,
            &source,
            &artwork_only(600),
        )
        .await;
        assert_eq!(picked.px, 1200);
        assert!(picked.data.is_none());
        assert!(picked.source.is_empty());
    }

    #[tokio::test]
    async fn artwork_is_not_fetched_when_the_category_was_not_asked_for() {
        let temp = TempDir::new("pick-artwork-off");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let mut source = entry();
        source.cover_px = 300;
        let options = UpgradeOptions {
            categories: vec![CATEGORY_LYRICS.to_string()],
            artwork_min_px: 600,
            ..UpgradeOptions::default()
        };

        let picked = pick_artwork(
            &HttpClient::new(),
            &song_from_tags(&source),
            &track,
            &source,
            &options,
        )
        .await;
        assert_eq!(picked.px, 300);
        assert!(picked.data.is_none());
        assert!(picked.source.is_empty());
    }

    #[tokio::test]
    async fn a_track_that_already_has_lyrics_is_not_asked_about_again() {
        // Mirrors `test_a_track_that_has_lyrics_is_not_asked_about_again`
        // (`tests/test_library_upgrade.py`): with a sidecar present no
        // provider is asked.
        let temp = TempDir::new("pick-lyrics-have");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        std::fs::write(temp.0.join("a.lrc"), "[00:01.00] line").unwrap();
        let settings = lrc_beside(&temp.0);

        let found = pick_lyrics(
            &HttpClient::new(),
            &song_from_tags(&entry()),
            &track,
            &lyrics_only(),
            &settings,
            false,
            &["lrclib".to_string()],
            None,
        )
        .await;
        assert!(found.is_none());
    }

    #[tokio::test]
    async fn lyrics_are_not_fetched_when_the_category_was_not_asked_for() {
        let temp = TempDir::new("pick-lyrics-off");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let settings = lrc_beside(&temp.0);

        let found = pick_lyrics(
            &HttpClient::new(),
            &song_from_tags(&entry()),
            &track,
            &artwork_only(600), // lyrics not among the categories
            &settings,
            false,
            &["lrclib".to_string()],
            None,
        )
        .await;
        assert!(found.is_none());
    }

    #[tokio::test]
    async fn lyrics_are_not_fetched_without_a_provider() {
        let temp = TempDir::new("pick-lyrics-no-provider");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let settings = lrc_beside(&temp.0);

        let found = pick_lyrics(
            &HttpClient::new(),
            &song_from_tags(&entry()),
            &track,
            &lyrics_only(),
            &settings,
            false,
            &[],
            None,
        )
        .await;
        assert!(found.is_none());
    }

    // ── Applying one track ─────────────────────────────────────────────
    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_outcome_defaults_to_a_skip_that_was_checked() {
        let outcome = UpgradeOutcome::default();
        assert_eq!(outcome.status, JOB_SKIPPED);
        assert_eq!(outcome.detail, "");
        assert!(outcome.changed.is_empty());
        assert!(outcome.checked);
        assert!(!outcome.strike);
        assert!(!outcome.asked);
    }

    #[test]
    fn a_writable_directory_is_not_read_only() {
        let temp = TempDir::new("rw");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        assert!(!read_only_filesystem(&track));
        // A path with no parent still gets a straight answer.
        assert!(!read_only_filesystem(Path::new(".")));
    }

    #[test]
    fn the_outcome_detail_names_artwork_with_its_size_and_source() {
        let changed = vec![CATEGORY_ARTWORK.to_string(), CATEGORY_LYRICS.to_string()];
        let artwork = Artwork {
            data: None,
            px: 1200,
            source: "deezer".to_string(),
        };
        assert_eq!(
            outcome_detail(&changed, &artwork),
            "artwork 1200px (deezer), lyrics"
        );
        // With no pixel size the category name stands on its own.
        assert_eq!(
            outcome_detail(&[CATEGORY_ARTWORK.to_string()], &Artwork::default()),
            "artwork"
        );
        assert_eq!(outcome_detail(&[], &Artwork::default()), "");
    }

    #[test]
    fn a_lookup_note_reads_as_found_but_not_downloaded() {
        let find = json!({
            "video_title": "Song",
            "video_artist": "Artist",
            "seconds": 205,
            "official": true,
            "kind": "lyric",
        });
        assert_eq!(
            found_note(&find),
            "Found, not downloaded: \"Song\" by Artist (3:25, official, lyric video)"
        );
        // Nothing worth a parenthetical: it is left off entirely.
        let bare = json!({
            "video_title": "Song",
            "video_artist": "",
            "seconds": 0,
            "official": false,
        });
        assert_eq!(found_note(&bare), "Found, not downloaded: \"Song\"");
    }

    #[test]
    fn published_lyrics_reach_the_destination_keeping_their_mode() {
        let temp = TempDir::new("publish");
        let source_dir = temp.0.join("audio");
        let dest_dir = temp.0.join("lyrics/sub");
        std::fs::create_dir_all(&source_dir).unwrap();
        let source = source_dir.join("a.downtify-upgrade.lrc");
        std::fs::write(&source, "[00:01.00] line").unwrap();
        set_mode(&source, 0o640);
        let destination = dest_dir.join("a.lrc");

        publish_staged_lrc(&source, &destination).unwrap();

        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "[00:01.00] line"
        );
        assert_eq!(mode_of(&destination), 0o640);
        assert!(!source.exists());
        // Only the published file is left in the destination directory.
        let names: Vec<String> = std::fs::read_dir(&dest_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.lrc".to_string()]);
    }

    #[test]
    fn a_failed_publication_keeps_the_source_and_leaves_no_temporary() {
        let temp = TempDir::new("publish-fail");
        let source = temp.0.join("a.downtify-upgrade.lrc");
        std::fs::write(&source, "words").unwrap();
        // Renaming a file onto an existing directory fails.
        let destination = temp.0.join("occupied");
        std::fs::create_dir_all(&destination).unwrap();

        assert!(publish_staged_lrc(&source, &destination).is_err());

        assert_eq!(std::fs::read_to_string(&source).unwrap(), "words");
        assert!(destination.is_dir());
        let temporaries = std::fs::read_dir(&temp.0)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".downtify-upgrade-lrc-")
            })
            .count();
        assert_eq!(temporaries, 0);
    }

    #[test]
    fn a_writer_that_left_a_bad_copy_is_thrown_away() {
        let temp = TempDir::new("write-verify");
        let track = temp.0.join("a.wav");
        write_wav(&track, 3.0);
        let original = std::fs::read(&track).unwrap();

        let error = write_staged(
            &track,
            |staged| {
                // The tag writer blew up and left an empty copy.
                std::fs::write(staged, b"").unwrap();
                true
            },
            "unused",
        );
        assert_eq!(
            error.as_deref(),
            Some("The rewritten file did not verify; kept the original")
        );
        assert_eq!(std::fs::read(&track).unwrap(), original);
        assert!(!staging_path(&track).exists());
    }

    #[test]
    fn a_writer_that_wrote_nothing_reports_its_failure() {
        let temp = TempDir::new("write-noop");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);

        let error = write_staged(&track, |_| false, "Could not write the ISRC tag");
        assert_eq!(error.as_deref(), Some("Could not write the ISRC tag"));
        assert!(track.is_file());
        assert!(!staging_path(&track).exists());
    }

    #[test]
    fn write_isrc_reports_a_code_the_writer_declines() {
        let temp = TempDir::new("isrc");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        // Not a twelve-character ISRC: the writer declines to write.
        assert_eq!(
            write_isrc(&track, "not an isrc").as_deref(),
            Some("Could not write the ISRC tag")
        );
        assert!(!staging_path(&track).exists());
    }

    #[test]
    fn an_upgrade_rewrites_through_a_verified_copy() {
        let temp = TempDir::new("upgrade-none");
        let track = temp.0.join("a.wav");
        write_wav(&track, 3.0);
        let settings = lrc_beside(&temp.0);

        let error = write_upgrade(
            &track,
            &song_from_tags(&entry()),
            &Artwork::default(),
            None,
            true,
            false,
            &settings,
        );
        assert_eq!(error, None);
        assert!(track.is_file());
        assert!(!staging_path(&track).exists());
        assert!(!temp.0.join("a.lrc").exists());
    }

    #[test]
    fn an_upgrade_publishes_the_lrc_beside_the_audio() {
        let temp = TempDir::new("upgrade-lrc");
        let track = temp.0.join("a.wav");
        write_wav(&track, 3.0);
        let settings = lrc_beside(&temp.0);
        let lyrics = Lyrics {
            plain: Some("words".to_string()),
            synced: Some("[00:01.00] words".to_string()),
        };

        let error = write_upgrade(
            &track,
            &song_from_tags(&entry()),
            &Artwork::default(),
            Some(&lyrics),
            false,
            false,
            &settings,
        );
        assert_eq!(error, None);
        // `lrc_beside` keeps the sidecar next to the audio.
        assert_eq!(
            std::fs::read_to_string(temp.0.join("a.lrc")).unwrap(),
            "[00:01.00] words"
        );
        // Neither the staged audio nor its staged sidecar is left behind.
        assert!(!staging_path(&track).exists());
        assert!(!staging_path(&track).with_extension("lrc").exists());
    }

    #[test]
    fn an_upgrade_reports_a_file_it_cannot_stage() {
        let temp = TempDir::new("upgrade-missing");
        let missing = temp.0.join("gone.wav");
        let settings = lrc_beside(&temp.0);

        let error = write_upgrade(
            &missing,
            &song_from_tags(&entry()),
            &Artwork::default(),
            None,
            true,
            false,
            &settings,
        );
        assert!(
            error
                .as_deref()
                .unwrap_or_default()
                .starts_with("Could not stage a copy"),
            "{error:?}"
        );
    }

    // ── The per-track driver ───────────────────────────────────────────
    /// Upgrade deps over a temp library: the ISRC lookup wired, every other
    /// optional collaborator (the branches) unset.
    fn driver_deps(dir: &Path) -> UpgradeDeps {
        UpgradeDeps::new(
            HttpClient::new(),
            LibraryContext::new(dir.to_path_buf()),
            lrc_beside(dir),
        )
    }

    #[tokio::test]
    async fn a_track_that_is_gone_is_skipped() {
        let temp = TempDir::new("driver-gone");
        let deps = driver_deps(&temp.0);
        let options = UpgradeOptions::default();

        let outcome = upgrade_track("Artist/Album/gone.wav", &deps, &options, None).await;

        assert_eq!(outcome.status, JOB_SKIPPED);
        assert_eq!(outcome.detail, "File is no longer in the library");
    }

    #[tokio::test]
    async fn an_unwired_branch_reports_itself_unavailable() {
        let stage: StageCallback = Arc::new(|_| {});
        let outcome = run_branch(
            &None,
            "x.wav",
            Path::new("/tmp/x.wav"),
            Song::default(),
            false,
            &stage,
            "AcoustID is not available",
        )
        .await;

        assert_eq!(outcome.status, JOB_SKIPPED);
        assert_eq!(outcome.detail, "AcoustID is not available");
        assert!(!outcome.checked);
    }

    #[tokio::test]
    async fn a_wired_branch_works_the_track_it_was_handed() {
        let branch: Branch = Arc::new(|request| {
            Box::pin(async move {
                assert_eq!(request.stored_path, "Artist/Album/a.wav");
                UpgradeOutcome {
                    status: JOB_DONE.to_string(),
                    detail: "Found, not downloaded".to_string(),
                    ..UpgradeOutcome::default()
                }
            })
        });
        let stage: StageCallback = Arc::new(|_| {});
        let outcome = run_branch(
            &Some(branch),
            "Artist/Album/a.wav",
            Path::new("/tmp/a.wav"),
            Song::default(),
            false,
            &stage,
            "unused",
        )
        .await;

        assert_eq!(outcome.status, JOB_DONE);
        assert_eq!(outcome.detail, "Found, not downloaded");
    }

    #[test]
    fn a_write_that_moves_the_content_key_rekeys_owners() {
        let temp = TempDir::new("driver-rekey");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let seen: Arc<std::sync::Mutex<Vec<(String, String, String)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = seen.clone();
        let mut deps = driver_deps(&temp.0);
        deps.rekey_owners = Some(Arc::new(move |old, new, stored| {
            captured
                .lock()
                .unwrap()
                .push((old.to_string(), new.to_string(), stored.to_string()));
        }));

        let old_key = file_content_key(&track).unwrap();
        rekey_after_write(&deps, &track, "Artist/a.wav", &old_key);

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, old_key);
        assert_eq!(seen[0].1, old_key);
        assert_eq!(seen[0].2, "Artist/a.wav");
    }

    #[test]
    fn a_write_without_a_key_or_hook_does_not_rekey() {
        let temp = TempDir::new("driver-norekey");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let mut deps = driver_deps(&temp.0);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        deps.rekey_owners = Some(Arc::new(move |_, _, _| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));

        // No remembered old key: nothing to follow.
        rekey_after_write(&deps, &track, "a.wav", "");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    // ── The ISRC branch over its wired lookup ──────────────────────────
    #[test]
    fn the_driver_wires_the_isrc_lookup_by_default() {
        let temp = TempDir::new("isrc-wired");
        let deps = driver_deps(&temp.0);
        assert!(deps.isrc_lookup.is_some());
    }

    /// Deps whose ISRC lookup answers with a fixed code (or nothing), so the
    /// ISRC branch can be driven without a network.
    fn isrc_deps(dir: &Path, code: Option<&str>) -> UpgradeDeps {
        let mut deps = driver_deps(dir);
        let found = code.map(str::to_string);
        deps.isrc_lookup = Some(Arc::new(move |_song| {
            let found = found.clone();
            Box::pin(async move { found })
        }));
        deps
    }

    #[tokio::test]
    async fn a_lookup_only_isrc_run_lists_the_code_without_writing_it() {
        let temp = TempDir::new("isrc-lookup-only");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let deps = isrc_deps(&temp.0, Some("USCM51600061"));

        let outcome = add_isrc(
            &deps,
            &deps.context,
            "Artist/a.wav",
            &track,
            &Song::default(),
            true,
            &(Arc::new(|_: &str| {}) as StageCallback),
        )
        .await;

        assert_eq!(outcome.status, JOB_DONE);
        assert_eq!(outcome.detail, "Would add ISRC USCM51600061");
        // A look-up step marks nothing checked, so the real run looks again.
        assert!(!outcome.checked);
        assert_eq!(isrc::read(&track), "");
    }

    #[tokio::test]
    async fn an_isrc_run_without_a_lookup_leaves_the_file() {
        let temp = TempDir::new("isrc-no-lookup");
        let track = temp.0.join("a.wav");
        write_wav(&track, 1.0);
        let mut deps = driver_deps(&temp.0);
        deps.isrc_lookup = None;

        let outcome = add_isrc(
            &deps,
            &deps.context,
            "Artist/a.wav",
            &track,
            &Song::default(),
            false,
            &(Arc::new(|_: &str| {}) as StageCallback),
        )
        .await;

        assert_eq!(outcome.status, JOB_SKIPPED);
        assert_eq!(outcome.detail, "No ISRC found for sure; left as it is");
        assert_eq!(isrc::read(&track), "");
    }
}
