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
//! options a request is clamped into, what counts as a finding and the scan
//! summary — so they can be reasoned about and tested on their own. The queue
//! itself lives in `downtify-db` (`library_upgrade`); the file work and the
//! run loop follow in the runner slice.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json, json};

use downtify_db::JobInput;
use downtify_tagging::cover::{ARTWORK_SOURCES, PREFERENCE_HIGHEST};

use crate::catalog::Entry;
use crate::library_context::UPGRADE_STAGING_MARKER;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
