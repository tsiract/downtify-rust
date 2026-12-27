//! slskd (Soulseek) alternative source (`EXT-16`, `RES-09`).
//!
//! Ports `downtify/sources/slskd.py`: the slskd HTTP client (search, transfer
//! listing, server state), the settings and quality normalization, the
//! peer/file failure bookkeeping, the pure search-query and candidate-matching
//! helpers (text folding, version-word rejection, scoring and ranking), the
//! download-candidate selection, the on-disk file resolution and the whole
//! `download_from_slskd` walk over the quality ladder's steps (search, enqueue,
//! poll for the file, verify, fall through). Verifying a downloaded file's tags
//! against Spotify needs the audio-tag reader (`RG-STEP-06`), so that one step
//! is marked `TODO(RG-STEP-06)` and the file is accepted until then.
//!
//! The original is synchronous (`httpx.Client`, `time.sleep`); here every
//! network and sleep helper is `async` and driven by `reqwest`/`tokio`.
#![allow(dead_code)] // several helpers are kept for parity with the original

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::{Captures, Regex};
use reqwest::Method;
use serde_json::{Map, Value};
use tokio::sync::{Mutex as TokioMutex, Semaphore};
use tracing::info;

use crate::audio_formats::extensions_of;
use crate::deemix::ProgressCallback;
use crate::error::{Result, SourceError};
use crate::http::HttpClient;
use crate::matching::text_or_empty;
use crate::quality_ladder::{
    Ladder, Step, best_band_seen, normalize_ladder, order_for_step, steps,
};

// ── Constants ──────────────────────────────────────────────────────────

/// What a "search harder" search asks slskd for: twice its default search time
/// (15 s) and twice its default number of answering users (100), so slower and
/// rarer peers get in. slskd's file cap (10000) stays.
const HARDER_SEARCH_TIMEOUT_MS: i64 = 30_000;
const HARDER_SEARCH_RESPONSE_LIMIT: i64 = 200;

/// A download that can be cancelled looks this often, while it waits for a slot.
const SLOT_CHECK_SECONDS: f64 = 0.5;

pub const DEFAULT_DOWNLOAD_TIMEOUT_SECONDS: i64 = 600;
pub const DEFAULT_QUEUED_TIMEOUT_SECONDS: i64 = 180;
const TRANSFERS_CACHE_LIMIT: usize = 32;

/// Seconds a file is skipped after slskd says the peer can't serve it.
pub const BAD_FILE_SECONDS: i64 = 24 * 3600;
/// Seconds a file is skipped after it stalled or timed out.
pub const SLOW_FILE_SECONDS: i64 = 3600;
/// Seconds a peer that said it is overwhelmed is tried last.
pub const BUSY_PEER_SECONDS: i64 = 15 * 60;

/// Words in slskd's transfer error that mean this file won't come from this
/// peer however often it is asked.
const BAD_FILE_ERRORS: [&str; 4] = [
    "not shared",
    "does not match expected size",
    "file read error",
    "rejected",
];
const BUSY_PEER_ERRORS: [&str; 2] = ["overwhelmed", "too many"];

pub const SLSKD_UNKNOWN_BITRATE_MODES: [&str; 3] = ["auto", "allow", "reject"];

/// Extensions of files slskd may serve as audio.
const AUDIO_EXTENSIONS: [&str; 5] = ["mp3", "flac", "m4a", "ogg", "opus"];
/// A file the deep scan takes for a transfer may be at most this much bigger
/// than slskd said the transfer is (it is the same file).
const DISK_SCAN_MAX_SIZE_SHARE: f64 = 1.05;
const PATH_PENALTY_KEYWORDS: [&str; 4] = ["unreleased", "bootleg", "mixtape", "discography"];
const AMBIGUOUS_TITLE_ALNUM_LEN: usize = 5;
/// Share of the minimum bitrate a variable-bitrate file's average must reach.
const VBR_FLOOR_SHARE: f64 = 0.85;
const DEFAULT_MATCH_MIN_SCORE: i64 = 5;
const STRICT_DURATION_SECONDS: i64 = 3;

/// Words that carry little meaning in a search, dropped first when a search has
/// to be loosened.
const FILLER_WORDS: [&str; 20] = [
    "a", "an", "and", "at", "by", "for", "from", "in", "is", "it", "me", "my", "of", "on", "or",
    "the", "to", "with", "you", "your",
];
const BLOCKED_PHRASE_TRIES: usize = 3;
const BLOCKED_PAIR_TRIES: usize = 2;

/// Why slskd didn't deliver, in the order a download gets further: when several
/// queries fail differently, the one that got furthest is reported.
pub const MISS_REASONS: [&str; 12] = [
    "not_configured",
    "unreachable",
    "offline",
    "search_failed",
    "search_timeout",
    "no_results",
    "no_match",
    "low_confidence",
    "quality_filtered",
    "timeout",
    "transfer_failed",
    "tag_mismatch",
];

/// Extensions of files that may hold Vorbis or Opus audio.
const OGG_EXTENSIONS: [&str; 2] = [".ogg", ".oga"];
/// Seconds of file-time slack when telling whether a file was written after its
/// transfer was queued (coarse file-system clocks).
const MTIME_SLACK_SECONDS: f64 = 2.0;

const THE_PREFIX_RE_STR: &str = r"(?i)^\s*the\s+";

// ── Local reimplementations of Python dependencies ─────────────────────
// These mirror `downtify/tagging/track_tag_match.py` helpers the crate does not
// expose, so the port stays self-contained inside this module.

const MAX_SONG_SECONDS: i64 = 6 * 3600;
const MAX_WHEN_SPOTIFY_DURATION_UNKNOWN: i64 = 600;
const DEFAULT_DURATION_TOLERANCE_SECONDS: i64 = 10;
const DEFAULT_DURATION_TOLERANCE_PERCENT: i64 = 15;
const DEFAULT_MIX_DURATION_TOLERANCE_PERCENT: i64 = 50;

/// Additions that make a remote text look like an audiobook/podcast (`_WRONG_MATCH_TITLE_KEYWORDS`).
const WRONG_MATCH_TITLE_KEYWORDS: [&str; 23] = [
    "audiobook",
    "audio book",
    "audiolibro",
    "unabridged",
    "abridged",
    "narrated by",
    "read by",
    "full book",
    "ebook",
    "e-book",
    "chapter 1",
    "chapter 2",
    "chapitre",
    "podcast",
    "spoken word",
    "complete book",
    " hour ",
    " hours ",
    " hrs ",
    " part 1 of",
    " part 2 of",
    "1 hour",
    "2 hour",
];

/// Variant modifiers (live, remix, karaoke, …) shared by YouTube and slskd
/// (`_UNWANTED_REMOTE_VARIANT_KEYWORDS`).
const UNWANTED_REMOTE_VARIANT_KEYWORDS: [&str; 27] = [
    "karaoke",
    "instrumental",
    "acapella",
    "a cappella",
    "cover ",
    "cover)",
    "tribute",
    "guitar lesson",
    "sped up",
    "slowed",
    "reverb",
    "nightcore",
    "8d audio",
    "bass boosted",
    " remix",
    "(remix",
    "remix)",
    "extended",
    " clean",
    "clean version",
    " live",
    "- live",
    "(live",
    "live)",
    "live version",
    "live at",
    "live from",
];

/// The mix labels slskd's last-resort pass may still take (`_MIX_VARIANT_MARKERS`).
const MIX_VARIANT_MARKERS: [&str; 5] = [
    "extended mix",
    "radio mix",
    "radio edit",
    "club mix",
    "original mix",
];
const MIX_VARIANT_REMOTE_SKIP_KEYWORDS: [&str; 1] = ["extended"];
const MIX_VARIANT_PHRASES: [&str; 5] = MIX_VARIANT_MARKERS;

/// Words that name another version of a song (`OTHER_VERSION_WORDS`).
const OTHER_VERSION_WORDS: [&str; 18] = [
    "mix",
    "edit",
    "version",
    "dub",
    "rework",
    "bootleg",
    "mashup",
    "vip",
    "flip",
    "live",
    "demo",
    "session",
    "acoustic",
    "unplugged",
    "cover",
    "remix",
    "instrumental",
    "karaoke",
];
/// …except these, which name the song itself, or an album edition whose folder
/// holds the usual recordings (`SAME_VERSION_PHRASES`).
const SAME_VERSION_PHRASES: [&str; 10] = [
    "original mix",
    "album version",
    "original version",
    "deluxe version",
    "expanded version",
    "special version",
    "explicit version",
    "track version",
    "remastered",
    "remaster",
];

// ── Regexes and small helpers ──────────────────────────────────────────

static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));
/// `"['`\u{2019}]"` — straight apostrophe, backtick and the right single quote.
static APOSTROPHE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("['`\u{2019}]").expect("valid regex"));
static NON_WORD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\W_]+").expect("valid regex"));
static WORD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\W_]+").expect("valid regex"));
static THE_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(THE_PREFIX_RE_STR).expect("valid regex"));
static MIX_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*[-\u{2013}\u{2014}]\s*(?:radio\s+(?:mix|edit)|extended\s+mix|club\s+mix|original\s+mix|clean\s+version|explicit\s+version|remix)\s*$",
    )
    .expect("valid regex")
});
static SOULSEEK_CENSOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\S*\p{L}\*+\S*").expect("valid regex"));

/// Whether `c` is a combining mark (Unicode `Mn`) the accent fold drops.
fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

/// Fold a precomposed Latin-1 Supplement / Latin Extended-A letter to its
/// unaccented base (mirrors `unicodedata.normalize('NFKD', …)` + strip marks).
fn fold_latin(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{00C0}'..='\u{00C5}'
        | '\u{00E0}'..='\u{00E5}'
        | '\u{0100}'..='\u{0105}'
        | '\u{00AA}' => "a",
        '\u{00C7}' | '\u{00E7}' | '\u{0106}'..='\u{010D}' => "c",
        '\u{00C8}'..='\u{00CB}' | '\u{00E8}'..='\u{00EB}' | '\u{0112}'..='\u{011B}' => "e",
        '\u{00CC}'..='\u{00CF}' | '\u{00EC}'..='\u{00EF}' | '\u{0128}'..='\u{0130}' => "i",
        '\u{010E}'..='\u{010F}' => "d",
        '\u{011C}'..='\u{0123}' => "g",
        '\u{0124}'..='\u{0125}' => "h",
        '\u{0132}'..='\u{0133}' => "ij",
        '\u{0134}'..='\u{0135}' => "j",
        '\u{0136}'..='\u{0137}' => "k",
        '\u{0139}'..='\u{0140}' => "l",
        '\u{00D1}' | '\u{00F1}' | '\u{0143}'..='\u{0149}' => "n",
        '\u{00D2}'..='\u{00D6}'
        | '\u{00F2}'..='\u{00F6}'
        | '\u{014C}'..='\u{0151}'
        | '\u{00BA}' => "o",
        '\u{0154}'..='\u{0159}' => "r",
        '\u{015A}'..='\u{0161}' | '\u{017F}' => "s",
        '\u{00DF}' => "ss",
        '\u{0162}'..='\u{0165}' => "t",
        '\u{00D9}'..='\u{00DC}' | '\u{00F9}'..='\u{00FC}' | '\u{0168}'..='\u{0173}' => "u",
        '\u{0174}'..='\u{0175}' => "w",
        '\u{00DD}' | '\u{00FD}' | '\u{00FF}' | '\u{0176}'..='\u{0178}' => "y",
        '\u{0179}'..='\u{017E}' => "z",
        _ => return None,
    })
}

/// `fold_accents`: *text* without accents (`Tití Me Preguntó` → `Titi Me Pregunto`).
fn fold_accents(text: &str) -> String {
    if text.is_ascii() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_combining_mark(c) {
            continue;
        }
        match fold_latin(c) {
            Some(replacement) => out.push_str(replacement),
            None => out.push(c),
        }
    }
    out
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_letter(c: char) -> bool {
    c.is_alphabetic()
}

/// One regex pass replacing `target` with `replacement` where letters sit on
/// both sides (emulates a lookbehind/lookahead the `regex` crate lacks).
fn map_between(chars: &mut [char], target: char, replacement: char) {
    let snapshot: Vec<char> = chars.to_vec();
    for (i, ch) in chars.iter_mut().enumerate() {
        if snapshot[i] == target {
            let prev_ok = i > 0 && is_letter(snapshot[i - 1]);
            let next_ok = i + 1 < snapshot.len() && is_letter(snapshot[i + 1]);
            if prev_ok && next_ok {
                *ch = replacement;
            }
        }
    }
}

/// `$(?=[^\W\d_])|(?<=[^\W\d_])\$` → `s` (a `$` next to a letter reads `s`).
fn map_dollar(chars: &mut [char]) {
    let snapshot: Vec<char> = chars.to_vec();
    for (i, ch) in chars.iter_mut().enumerate() {
        if snapshot[i] != '$' {
            continue;
        }
        let prev_ok = i > 0 && is_letter(snapshot[i - 1]);
        let next_ok = i + 1 < snapshot.len() && is_letter(snapshot[i + 1]);
        if next_ok || prev_ok {
            *ch = 's';
        }
    }
}

/// `plain_name`: *text* spelled the way file names usually spell it (`P!nk`
/// → `Pink`, `A$AP Rocky` → `ASAP Rocky`, `AC/DC` → `ACDC`).
fn plain_name(text: &str) -> String {
    let folded = fold_accents(text).replace('-', " ");
    let mut words: Vec<String> = Vec::new();
    for raw in folded.split_whitespace() {
        let mut chars: Vec<char> = raw.chars().collect();
        map_between(&mut chars, '!', 'i');
        map_between(&mut chars, '@', 'a');
        map_dollar(&mut chars);
        let word: String = chars.into_iter().filter(|c| is_word_char(*c)).collect();
        if !word.is_empty() {
            words.push(word);
        }
    }
    words.join(" ")
}

/// `strip_mix_suffix`: drop trailing mix/edit suffixes for broader audio search.
fn strip_mix_suffix(title: &str) -> String {
    MIX_SUFFIX_RE.replace(title.trim(), "").trim().to_string()
}

/// `_spaced_words`: *text* as its words between single spaces, padded.
fn spaced_words(text: &str) -> String {
    let words: Vec<&str> = NON_WORD_RE.split(text).filter(|p| !p.is_empty()).collect();
    format!(" {} ", words.join(" "))
}

/// `_plain_words`: the word tokens of *text* (accent-folded, case-folded).
fn plain_words(value: Option<&Value>) -> Vec<String> {
    WORD_RE
        .find_iter(&fold_accents(&text_or_empty(value)).to_lowercase())
        .map(|m| m.as_str().to_string())
        .collect()
}

/// `_without_phrases`: `words` with every occurrence of a phrase removed.
fn without_phrases(words: &[String], phrases: &[&str]) -> Vec<String> {
    let mut text = format!(" {} ", words.join(" "));
    for phrase in phrases {
        let needle = format!(" {phrase} ");
        while text.contains(&needle) {
            text = text.replace(&needle, " ");
        }
    }
    text.split_whitespace().map(str::to_string).collect()
}

// ── Generic JSON helpers ───────────────────────────────────────────────

/// Python truthiness for a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `int(value)`: integers, floats truncated toward zero, digit strings
/// and bools; anything else is `None` (`int("3.5")` raises in Python too).
fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Some(value)
            } else if let Some(value) = number.as_u64() {
                i64::try_from(value).ok()
            } else {
                number.as_f64().map(|value| value as i64)
            }
        }
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `int(value or 0)`.
fn to_int(value: Option<&Value>) -> i64 {
    value.and_then(py_int).unwrap_or(0)
}

/// `_clamp_int`: `int(value)` clamped, falling back to *default* on failure.
fn clamp_int(value: Option<&Value>, default: i64, minimum: i64, maximum: i64) -> i64 {
    value
        .and_then(py_int)
        .unwrap_or(default)
        .clamp(minimum, maximum)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

/// `str(value or '')` for a scalar JSON value (`text_or_empty`).
fn or_empty(value: Option<&Value>) -> String {
    text_or_empty(value)
}

/// The first truthy of several fields, as `str(... or ... or '')`.
fn first_str(values: &[Option<&Value>]) -> String {
    for value in values {
        if let Some(value) = value
            && truthy(value)
        {
            return text_or_empty(Some(value));
        }
    }
    String::new()
}

/// `[str(a).strip() for a in (value or []) if str(a).strip()]`.
fn strip_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| text_or_empty(Some(item)).trim().to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// `re.split(r'[\W_]+', text)` without empty parts.
fn split_words(text: &str) -> Vec<String> {
    NON_WORD_RE
        .split(text)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

// ── Local reimplementations of `track_tag_match.py` ────────────────────

static TAG_CREDIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*[\(\[]\s*(?:feat\.?|ft\.?|featuring|with|from|official)\b[^\)\]]*[\)\]]|\s+(?:feat\.?|ft\.?|featuring)\s.*$",
    )
    .expect("valid regex")
});
static TAG_PART_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:pt|part|vol|volume)\b\.?\s*([ivx]+|\d+)\b").expect("valid regex")
});
/// Look-behind `(?<=[^\W\d_])\*+` emulated by consuming the letter (`$1`) and
/// re-emitting it around the placeholder.
static CENSORED_RUN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([^\W\d_])(\*+)").expect("valid regex"));
static TITLE_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[^\w\x00]|_)+").expect("valid regex"));
static CENSORED_ALNUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\W\d_]\*").expect("valid regex"));
static NON_WORD_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\w\s]").expect("valid regex"));

/// `_ROMAN` (a roman numeral as its arabic value) or the casefolded token.
fn roman_or(token: &str) -> String {
    let lower = token.to_lowercase();
    match lower.as_str() {
        "i" => "1",
        "ii" => "2",
        "iii" => "3",
        "iv" => "4",
        "v" => "5",
        "vi" => "6",
        "vii" => "7",
        "viii" => "8",
        "ix" => "9",
        "x" => "10",
        _ => return lower,
    }
    .to_string()
}

/// `song_duration_seconds`: *song*'s length in seconds, reading an
/// implausibly long value as milliseconds.
fn song_duration_seconds(song: &Value) -> i64 {
    let target_duration = to_int(song.get("duration"));
    if target_duration > MAX_SONG_SECONDS {
        target_duration / 1000
    } else {
        target_duration
    }
}

/// The duration tolerances `duration_tolerances_from_settings` reads.
///
/// Public so the monitor's release check (`downtify_monitor::release_files`)
/// holds a re-download to the same allowance the download itself used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurationTolerances {
    pub seconds: i64,
    pub percent: i64,
    pub mix_percent: i64,
}

pub fn duration_tolerances_from_settings(settings: Option<&Value>) -> DurationTolerances {
    let raw = settings.filter(|value| value.is_object());
    DurationTolerances {
        seconds: clamp_int(
            raw.and_then(|value| value.get("duration_tolerance_seconds")),
            DEFAULT_DURATION_TOLERANCE_SECONDS,
            1,
            120,
        ),
        percent: clamp_int(
            raw.and_then(|value| value.get("duration_tolerance_percent")),
            DEFAULT_DURATION_TOLERANCE_PERCENT,
            1,
            100,
        ),
        mix_percent: clamp_int(
            raw.and_then(|value| value.get("mix_duration_tolerance_percent")),
            DEFAULT_MIX_DURATION_TOLERANCE_PERCENT,
            1,
            200,
        ),
    }
}

/// `media_duration_matches_song`: reject audiobooks and hour-long matches.
///
/// Public so the monitor's release check can hold a re-download to the same
/// allowance the download itself used.
pub fn media_duration_matches_song(
    song: &Value,
    media_seconds: i64,
    tolerance_seconds: i64,
    tolerance_percent: i64,
) -> bool {
    if media_seconds <= 0 {
        return true;
    }
    let target = song_duration_seconds(song);
    if target == 0 {
        return media_seconds <= MAX_WHEN_SPOTIFY_DURATION_UNKNOWN;
    }
    let delta = (media_seconds - target).abs();
    if delta <= tolerance_seconds {
        return true;
    }
    let cap = 45.max((target as f64 * tolerance_percent as f64 / 100.0) as i64);
    if media_seconds > target + cap {
        return false;
    }
    if media_seconds < 20.max((target as f64 * 0.5) as i64) && target >= 60 {
        return false;
    }
    delta <= cap
}

/// `media_duration_matches_mix_variant`: looser bounds for mix last-resort.
fn media_duration_matches_mix_variant(
    song: &Value,
    media_seconds: i64,
    tolerance_percent: i64,
    normal_tolerance_seconds: i64,
    normal_tolerance_percent: i64,
) -> bool {
    if media_duration_matches_song(
        song,
        media_seconds,
        normal_tolerance_seconds,
        normal_tolerance_percent,
    ) {
        return true;
    }
    if media_seconds <= 0 {
        return true;
    }
    let target = song_duration_seconds(song);
    if target == 0 {
        return media_seconds <= MAX_WHEN_SPOTIFY_DURATION_UNKNOWN;
    }
    if media_seconds > 720.max((target as f64 * 2.5) as i64) {
        return false;
    }
    if media_seconds > (target as f64 * 1.85) as i64 + 30 {
        return false;
    }
    if media_seconds < 20.max((target as f64 * 0.35) as i64) && target >= 60 {
        return false;
    }
    (media_seconds - target).abs()
        <= 90.max((target as f64 * tolerance_percent as f64 / 100.0) as i64)
}

/// `_plain_words` for a raw string (accent-folded, case-folded words).
fn tag_plain_words(text: &str) -> Vec<String> {
    WORD_RE
        .find_iter(&fold_accents(text).to_lowercase())
        .map(|m| m.as_str().to_string())
        .collect()
}

/// `other_version_word`: the version word the file adds to *song*, or `""`.
fn other_version_word(song: &Value, filename: &str, also_same: &[&str]) -> String {
    let normalized = filename.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let leaf = parts.last().copied().unwrap_or("");
    let name = if leaf.contains('.') {
        leaf.rsplit_once('.').map(|(head, _)| head).unwrap_or(leaf)
    } else {
        leaf
    };
    let folder = if parts.len() > 1 {
        parts[parts.len() - 2]
    } else {
        ""
    };
    let mut own: HashSet<String> = HashSet::new();
    own.extend(tag_plain_words(&or_empty(song.get("name"))));
    own.extend(tag_plain_words(&or_empty(song.get("album_name"))));
    let artists_joined = strip_list(song.get("artists")).join(" ");
    own.extend(tag_plain_words(&artists_joined));

    let mut same: Vec<&str> = SAME_VERSION_PHRASES.to_vec();
    same.extend_from_slice(also_same);

    let folder_words: Vec<String> = without_phrases(&tag_plain_words(folder), &same)
        .into_iter()
        .filter(|word| word != "version")
        .collect();
    for word in folder_words
        .into_iter()
        .chain(without_phrases(&tag_plain_words(name), &same))
    {
        if OTHER_VERSION_WORDS.contains(&word.as_str()) && !own.contains(&word) {
            return word;
        }
    }
    String::new()
}

/// `_spaced_words` of each variant keyword, worked out once.
static VARIANT_KEYWORD_WORDS: LazyLock<HashMap<&'static str, String>> = LazyLock::new(|| {
    UNWANTED_REMOTE_VARIANT_KEYWORDS
        .iter()
        .map(|kw| (*kw, spaced_words(kw)))
        .collect()
});

/// `remote_adds_unwanted_variant`: *remote_text* adds a variant modifier the
/// Spotify side lacks.
fn remote_adds_unwanted_variant(
    spotify_title: &str,
    remote_text: &str,
    spotify_artists: &[String],
    skip_keywords: &[&str],
) -> bool {
    let artists = spotify_artists
        .iter()
        .map(|a| a.trim())
        .filter(|a| !a.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let spotify_blob = format!("{spotify_title} {artists}").to_lowercase();
    let remote_l = remote_text.to_lowercase();
    let mut spotify_words: Option<String> = None;
    for kw in UNWANTED_REMOTE_VARIANT_KEYWORDS {
        if skip_keywords.contains(&kw) || !remote_l.contains(kw) || spotify_blob.contains(kw) {
            continue;
        }
        let words = spotify_words.get_or_insert_with(|| spaced_words(&spotify_blob));
        if VARIANT_KEYWORD_WORDS[kw] != *words {
            return true;
        }
    }
    false
}

/// `_remote_adds_spam_keyword`.
fn remote_adds_spam_keyword(spotify_title: &str, remote_text: &str) -> bool {
    let remote_l = remote_text.to_lowercase();
    if remote_l.is_empty() {
        return false;
    }
    let title_l = spotify_title.to_lowercase();
    WRONG_MATCH_TITLE_KEYWORDS
        .iter()
        .any(|kw| remote_l.contains(kw) && !title_l.contains(kw))
}

/// `remote_text_unacceptable`: *remote_text* adds spam or variant modifiers.
fn remote_text_unacceptable(
    spotify_title: &str,
    remote_text: &str,
    spotify_artists: &[String],
    skip_variant_keywords: &[&str],
) -> bool {
    if remote_adds_spam_keyword(spotify_title, remote_text) {
        return true;
    }
    remote_adds_unwanted_variant(
        spotify_title,
        remote_text,
        spotify_artists,
        skip_variant_keywords,
    )
}

/// `candidate_adds_mix_variant`: *candidate_title* adds a mix/edit label the
/// Spotify title lacks.
fn candidate_adds_mix_variant(spotify_title: &str, candidate_title: &str) -> bool {
    let spotify_l = spotify_title.to_lowercase();
    let cand_l = candidate_title.to_lowercase();
    MIX_VARIANT_MARKERS
        .iter()
        .any(|marker| cand_l.contains(marker) && !spotify_l.contains(marker))
}

/// `mix_variant_remote_skip_keywords`: allow `extended` in remote titles when
/// probing mix-variant uploads, else no keywords.
fn mix_variant_remote_skip_keywords(spotify_title: &str, remote_text: &str) -> Vec<&'static str> {
    if candidate_adds_mix_variant(spotify_title, remote_text) {
        MIX_VARIANT_REMOTE_SKIP_KEYWORDS.to_vec()
    } else {
        Vec::new()
    }
}

/// `remote_title_unacceptable`: a YouTube/Soulseek title that looks like
/// audiobook/podcast spam the song did not ask for.
fn remote_title_unacceptable(song: &Value, remote_title: &str) -> bool {
    let spotify_title = or_empty(song.get("name"));
    let artists = strip_list(song.get("artists"));
    let skip = mix_variant_remote_skip_keywords(&spotify_title, remote_title);
    remote_text_unacceptable(&spotify_title, remote_title, &artists, &skip)
}

/// `youtube_probe_title_matches`: loose title check for YouTube downloads
/// (probe metadata, not file tags).
fn youtube_probe_title_matches(song: &Value, probe_title: &str) -> bool {
    let text = probe_title.trim();
    if text.is_empty() {
        return true;
    }
    if remote_title_unacceptable(song, text) {
        return false;
    }
    let spotify_title = or_empty(song.get("name")).trim().to_string();
    if spotify_title.is_empty() {
        return true;
    }
    if titles_align(&spotify_title, text) || titles_align(&strip_mix_suffix(&spotify_title), text) {
        return true;
    }
    let probe_n = normalize_tag_loose(text);
    let title_tokens: Vec<String> = normalize_tag_loose(&spotify_title)
        .split_whitespace()
        .filter(|token| token.chars().count() >= 3)
        .map(str::to_string)
        .collect();
    if title_tokens.is_empty() {
        return false;
    }
    let hits = title_tokens
        .iter()
        .filter(|token| probe_n.contains(token.as_str()))
        .count();
    if hits < 1.max(title_tokens.len() / 2) {
        return false;
    }
    let artists = strip_list(song.get("artists"));
    if artists.is_empty() {
        return true;
    }
    artists
        .iter()
        .any(|artist| probe_n.contains(&normalize_tag_loose(artist)))
}

/// `_normalize_tag_loose` (NFC is treated as identity for the ASCII-ish tags).
fn normalize_tag_loose(text: &str) -> String {
    let text = text.trim().to_lowercase();
    let text = text.replace(['\'', '\u{2019}', '\u{201B}'], "");
    let text = NON_WORD_SPACE_RE.replace_all(&text, " ");
    WHITESPACE_RE.replace_all(&text, " ").trim().to_string()
}

/// `_title_words`: *text*'s words for comparing titles.
fn title_words(text: &str, core: bool) -> Vec<String> {
    let mut value = fold_accents(text);
    if core {
        let head = value.split(" - ").next().unwrap_or("").to_string();
        let stripped = TAG_CREDIT_RE.replace_all(&head, "").into_owned();
        value = if stripped.is_empty() { head } else { stripped };
    }
    value = value.to_lowercase().replace(['\'', '\u{2019}'], "");
    value = CENSORED_RUN_RE.replace_all(&value, "$1\u{0}").into_owned();
    value = TAG_PART_RE
        .replace_all(&value, |caps: &Captures| {
            format!(" pt {} ", roman_or(&caps[1]))
        })
        .into_owned();
    TITLE_SPLIT_RE
        .split(&value)
        .filter(|word| !word.is_empty() && *word != "and")
        .map(|word| word.replace('\u{0}', "*"))
        .collect()
}

/// `_words_within`: every word of *words* is among *others*, a censored word
/// (``f*kin``) standing for any word it could be.
fn words_within(words: &[String], others: &[String]) -> bool {
    let pool: HashSet<&String> = others.iter().collect();
    for word in words {
        if word.contains('*') {
            let joined = word
                .split('*')
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(r"\w{0,4}");
            let Ok(pattern) = Regex::new(&format!("^{joined}$")) else {
                return false;
            };
            if !pool.iter().any(|other| pattern.is_match(other)) {
                return false;
            }
        } else if !pool.contains(word) {
            return false;
        }
    }
    true
}

/// `_titles_align`.
fn titles_align(expected: &str, from_file: &str) -> bool {
    let title_n = normalize_tag_loose(expected);
    let file_title_n = normalize_tag_loose(from_file);
    if title_n.is_empty() || file_title_n.is_empty() {
        return true;
    }
    if title_n == file_title_n || file_title_n.contains(&title_n) || title_n.contains(&file_title_n)
    {
        return true;
    }
    let expected_words = title_words(expected, true);
    let file_words = title_words(from_file, true);
    if expected_words.is_empty() || file_words.is_empty() {
        return false;
    }
    words_within(&expected_words, &title_words(from_file, false))
        || words_within(&file_words, &title_words(expected, false))
}

/// `_artist_key` (tag comparison): letters only, symbols spelled out, no
/// leading "the" or `&`/`and`.
fn tag_artist_key(text: &str) -> String {
    let value = plain_name(text).to_lowercase();
    let value = THE_PREFIX_RE.replace(&value, "");
    split_words(&value)
        .into_iter()
        .filter(|word| word != "and")
        .collect::<Vec<_>>()
        .join("")
}

/// `_artist_lists_align`.
fn artist_lists_align(expected: &[String], actual: &[String]) -> bool {
    if expected.is_empty() || actual.is_empty() {
        return true;
    }
    for exp in expected {
        let exp_n = normalize_tag_loose(exp);
        if exp_n.is_empty() {
            continue;
        }
        for act in actual {
            let act_n = normalize_tag_loose(act);
            if act_n.contains(&exp_n) || exp_n.contains(&act_n) {
                return true;
            }
        }
    }
    for exp in expected {
        let exp_k = tag_artist_key(exp);
        let exp_words: HashSet<String> = split_words(&fold_accents(exp).to_lowercase())
            .into_iter()
            .filter(|word| word.chars().count() >= 4)
            .collect();
        for act in actual {
            let act_k = tag_artist_key(act);
            if !exp_k.is_empty()
                && !act_k.is_empty()
                && (exp_k.contains(&act_k) || act_k.contains(&exp_k))
            {
                return true;
            }
            let act_words: HashSet<String> = split_words(&fold_accents(act).to_lowercase())
                .into_iter()
                .filter(|word| word.chars().count() >= 4)
                .collect();
            if !act_words.is_empty()
                && !exp_words.is_empty()
                && (act_words.is_subset(&exp_words) || exp_words.is_subset(&act_words))
            {
                return true;
            }
        }
    }
    false
}

/// `snapshot_spotify_metadata`: preserve the Spotify row before later fields
/// overwrite it.
pub fn snapshot_spotify_metadata(song: &Value) -> Value {
    let mut row = song.clone();
    if let Some(obj) = row.as_object_mut() {
        let has_name = obj.get("spotify_name").is_some_and(truthy);
        if !has_name {
            obj.insert(
                "spotify_name".to_string(),
                Value::String(or_empty(song.get("name")).trim().to_string()),
            );
        }
        let has_artists = obj.get("spotify_artists").is_some_and(truthy);
        if !has_artists {
            obj.insert(
                "spotify_artists".to_string(),
                Value::Array(
                    strip_list(song.get("artists"))
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }
    }
    row
}

/// `spotify_expected`: the snapshot title and artists.
fn spotify_expected(song: &Value) -> (String, Vec<String>) {
    let title = or_empty(song.get("spotify_name")).trim().to_string();
    let artists = strip_list(song.get("spotify_artists"));
    (title, artists)
}

/// `spotify_aligns_with_file_tags`.
fn spotify_aligns_with_file_tags(song: &Value) -> bool {
    if !song.get("library_from_tags").is_some_and(truthy) {
        return true;
    }
    let (spotify_title, spotify_artists) = spotify_expected(song);
    if spotify_title.is_empty() {
        return true;
    }
    let file_title = or_empty(song.get("name")).trim().to_string();
    let file_artists = strip_list(song.get("artists"));
    if file_title.is_empty() {
        return true;
    }
    if !titles_align(&spotify_title, &file_title) {
        return false;
    }
    artist_lists_align(&spotify_artists, &file_artists)
}

/// `spotify_file_tag_mismatch_label`.
fn spotify_file_tag_mismatch_label(song: &Value) -> String {
    let (spotify_title, spotify_artists) = spotify_expected(song);
    let file_title = if song.get("name").is_some_and(truthy) {
        or_empty(song.get("name"))
    } else {
        "unknown".to_string()
    };
    let file_artists = song
        .get("artists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| text_or_empty(Some(item)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let exp = if spotify_title.is_empty() {
        "unknown".to_string()
    } else {
        spotify_title
    };
    let exp = if spotify_artists.is_empty() {
        exp
    } else {
        format!("{} - {}", spotify_artists.join(", "), exp)
    };
    let file = if file_artists.is_empty() {
        file_title
    } else {
        format!("{} - {}", file_artists.join(", "), file_title)
    };
    format!("spotify='{exp}' tags='{file}'")
}

// ── Settings, normalization and deadlines ──────────────────────────────

/// `_int_setting`: `int(settings.get(key) or default)` clamped.
fn int_setting(settings: &Value, key: &str, default: i64, minimum: i64, maximum: i64) -> i64 {
    let value = match settings.get(key) {
        Some(raw) if truthy(raw) => py_int(raw).unwrap_or(default),
        _ => default,
    };
    value.clamp(minimum, maximum)
}

/// `_slskd_parallel_limit`: how many slskd downloads run at once.
pub fn slskd_parallel_limit(settings: &Value) -> i64 {
    int_setting(settings, "max_parallel_downloads", 3, 1, 8)
}

/// `maintenance_slots.dedicated(settings)` (`maintenance_download_slots`).
fn maintenance_dedicated(settings: &Value) -> i64 {
    clamp_int(settings.get("maintenance_download_slots"), 0, 0, 8)
}

/// `queue_pause.focused` has no Rust counterpart; the tick lives here.
static QUEUE_FOCUSED: AtomicBool = AtomicBool::new(false);

/// Whether the queue is in Focus mode.
pub fn queue_pause_focused() -> bool {
    QUEUE_FOCUSED.load(Ordering::SeqCst)
}

/// Set the Focus-mode flag (`queue_pause.focused`).
pub fn set_queue_pause_focused(value: bool) {
    QUEUE_FOCUSED.store(value, Ordering::SeqCst);
}

/// `_maintenance_limit`: how many maintenance downloads slskd takes at once.
pub fn maintenance_limit(settings: &Value) -> i64 {
    let own = maintenance_dedicated(settings);
    if !queue_pause_focused() {
        return own;
    }
    own + slskd_parallel_limit(settings)
}

/// The normal and maintenance parallelism semaphores, keyed by their limit.
type SemaphoreSlot = Mutex<Option<(usize, Arc<Semaphore>)>>;
static SLSKD_SEM: LazyLock<SemaphoreSlot> = LazyLock::new(|| Mutex::new(None));
static MAINTENANCE_SEM: LazyLock<SemaphoreSlot> = LazyLock::new(|| Mutex::new(None));

/// `reset_slskd_parallelism`: apply a new parallel limit after settings change.
pub fn reset_slskd_parallelism(settings: &Value) {
    let limit = slskd_parallel_limit(settings).max(1) as usize;
    let mut guard = SLSKD_SEM.lock().unwrap_or_else(|err| err.into_inner());
    *guard = Some((limit, Arc::new(Semaphore::new(limit))));
}

/// `_slskd_semaphore`: the semaphore a normal or maintenance job waits for.
fn slskd_semaphore(settings: &Value, maintenance: bool) -> Arc<Semaphore> {
    let own = if maintenance {
        maintenance_limit(settings)
    } else {
        0
    };
    if own > 0 {
        let own = own as usize;
        let mut guard = MAINTENANCE_SEM
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.as_ref().map(|(limit, _)| *limit) != Some(own) {
            *guard = Some((own, Arc::new(Semaphore::new(own))));
        }
        return match guard.as_ref() {
            Some((_, sem)) => sem.clone(),
            None => Arc::new(Semaphore::new(1)),
        };
    }
    let limit = slskd_parallel_limit(settings).max(1) as usize;
    let mut guard = SLSKD_SEM.lock().unwrap_or_else(|err| err.into_inner());
    if guard.as_ref().map(|(current, _)| *current) != Some(limit) {
        *guard = Some((limit, Arc::new(Semaphore::new(limit))));
    }
    match guard.as_ref() {
        Some((_, sem)) => sem.clone(),
        None => Arc::new(Semaphore::new(1)),
    }
}

/// `_bitrate_value`: a kbps value clamped to 0–10000; unreadable is 0.
pub fn bitrate_value(value: Option<&Value>) -> i64 {
    value.and_then(py_int).unwrap_or(0).clamp(0, 10000)
}

/// `normalize_slskd_quality`: the fine-tune quality fields, normalized.
pub fn normalize_slskd_quality(raw: &Value) -> Value {
    let mut floors = Map::new();
    if let Some(map) = raw.get("format_min_bitrate").and_then(Value::as_object) {
        for (ext, value) in map {
            let key = ext.trim().to_lowercase();
            let key = key.trim_start_matches('.').to_string();
            if key.is_empty() {
                continue;
            }
            let empty = value.is_null() || matches!(value, Value::String(text) if text.is_empty());
            if empty {
                continue;
            }
            floors.insert(key, Value::Number(bitrate_value(Some(value)).into()));
        }
    }
    let unknown = {
        let text = match raw.get("unknown_bitrate") {
            Some(value) if truthy(value) => text_or_empty(Some(value)),
            _ => "auto".to_string(),
        };
        let text = text.trim().to_lowercase();
        if SLSKD_UNKNOWN_BITRATE_MODES.contains(&text.as_str()) {
            text
        } else {
            "auto".to_string()
        }
    };
    let mut obj = Map::new();
    obj.insert(
        "advanced".to_string(),
        Value::Bool(raw.get("advanced").is_some_and(truthy)),
    );
    obj.insert("unknown_bitrate".to_string(), Value::String(unknown));
    obj.insert("format_min_bitrate".to_string(), Value::Object(floors));
    obj.insert(
        "max_bitrate".to_string(),
        Value::Number(bitrate_value(raw.get("max_bitrate")).into()),
    );
    obj.insert(
        "prefer_bitrate".to_string(),
        Value::Bool(raw.get("prefer_bitrate").is_some_and(truthy)),
    );
    Value::Object(obj)
}

/// A monotonic seconds clock, standing in for `time.monotonic()`.
static CLOCK: LazyLock<Instant> = LazyLock::new(Instant::now);

fn monotonic() -> f64 {
    CLOCK.elapsed().as_secs_f64()
}

/// `_slskd_deadline`: the whole-download budget as an absolute deadline.
pub fn slskd_deadline(settings: &Value) -> f64 {
    let seconds = int_setting(
        settings,
        "download_timeout_seconds",
        DEFAULT_DOWNLOAD_TIMEOUT_SECONDS,
        30,
        3600,
    );
    monotonic() + seconds as f64
}

/// `_past_deadline`.
pub fn past_deadline(deadline: f64) -> bool {
    monotonic() >= deadline
}

// ── Polling ────────────────────────────────────────────────────────────

/// A cancellation probe: `Err` ends the wait, like a raise in the original.
pub type CancelCheck<'a> = Option<&'a (dyn Fn() -> Result<()> + Send + Sync + 'a)>;

/// `_poll_env`: an integer read from the environment, else the settings.
fn poll_env(name: &str, default: i64, minimum: i64, maximum: i64) -> i64 {
    let value = std::env::var(name).unwrap_or_default();
    let settings = serde_json::json!({ (name): value });
    int_setting(&settings, name, default, minimum, maximum)
}

/// `_poll_sleep`: keep cancellation responsive without extra polls.
async fn poll_sleep(seconds: f64, cancel_check: CancelCheck<'_>) -> Result<()> {
    match cancel_check {
        None => {
            if seconds > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            }
            Ok(())
        }
        Some(check) => {
            let mut remaining = seconds;
            while remaining > 0.0 {
                check()?;
                let step = 1.0_f64.min(remaining);
                if step > 0.0 {
                    tokio::time::sleep(Duration::from_secs_f64(step)).await;
                }
                remaining -= step;
            }
            Ok(())
        }
    }
}

/// `_PollSchedule`: bound expensive polls while retaining the wait budget.
struct PollSchedule {
    interval: i64,
    idle_interval: i64,
    deep_scan_every: i64,
    attempts: i64,
    started: f64,
    remaining_sleep: f64,
    last_deep_scan: f64,
}

impl PollSchedule {
    fn new(settings: &Value) -> Self {
        let default_interval = int_setting(settings, "poll_interval_seconds", 5, 1, 30);
        let interval = poll_env("DOWNTIFY_POLL_INTERVAL", default_interval, 1, 30);
        let idle_interval = poll_env("DOWNTIFY_POLL_IDLE_INTERVAL", 60, 1, 60);
        let deep_scan_every = poll_env("DOWNTIFY_POLL_DEEP_SCAN_EVERY", 12, 1, 300);
        let attempts = int_setting(settings, "poll_max_attempts", 60, 1, 300);
        let started = monotonic();
        Self {
            interval,
            idle_interval,
            deep_scan_every,
            attempts,
            started,
            remaining_sleep: (attempts * interval) as f64,
            last_deep_scan: started - 60.0,
        }
    }

    /// `should_scan`: whether a deep disk scan is due this tick.
    fn should_scan(&mut self, attempt: i64, transfer: Option<&Value>) -> bool {
        let now = monotonic();
        let scan = attempt % self.deep_scan_every == 0
            || transfer.is_some_and(|transfer| !transfer_unfinished(transfer))
            || now - self.last_deep_scan >= 60.0;
        if scan {
            self.last_deep_scan = now;
        }
        scan
    }

    /// `sleep`: wait out the next poll interval, honouring the budget.
    async fn sleep(
        &mut self,
        transfer: Option<&Value>,
        last_progress: f64,
        queued_timeout: i64,
        deadline: Option<f64>,
        cancel_check: CancelCheck<'_>,
    ) -> Result<()> {
        let now = monotonic();
        let timeout_at = (if transfer.is_some() {
            last_progress
        } else {
            self.started
        }) + queued_timeout as f64;
        let base = if transfer.is_some() {
            self.interval
        } else {
            self.idle_interval
        } as f64;
        let mut seconds = base
            .min(1.0_f64.max(timeout_at - now))
            .min(self.remaining_sleep);
        if let Some(deadline) = deadline {
            seconds = seconds.min(0.0_f64.max(deadline - now));
        }
        poll_sleep(seconds, cancel_check).await?;
        self.remaining_sleep -= seconds;
        Ok(())
    }
}

// ── Peers and files that just failed ───────────────────────────────────

/// `_transfer_error`: slskd's reason a transfer ended, lower-cased.
fn transfer_error(transfer: Option<&Value>) -> String {
    let Some(transfer) = transfer else {
        return String::new();
    };
    let parts: Vec<String> = ["exception", "state", "stateDescription"]
        .iter()
        .map(|key| or_empty(transfer.get(*key)))
        .filter(|part| !part.is_empty())
        .collect();
    parts.join(" ").to_lowercase()
}

static FAILED_FILES: LazyLock<Mutex<HashMap<(String, String), f64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static BUSY_PEERS: LazyLock<Mutex<HashMap<String, f64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `remember_failure`: remember a candidate that failed; how it failed.
pub fn remember_failure(
    username: &str,
    filename: &str,
    transfer: Option<&Value>,
    now: Option<f64>,
) -> &'static str {
    let now = now.unwrap_or_else(monotonic);
    let error = transfer_error(transfer);
    let key = (username.to_string(), filename.to_string());
    if BUSY_PEER_ERRORS.iter().any(|word| error.contains(word)) {
        BUSY_PEERS
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(username.to_string(), now + BUSY_PEER_SECONDS as f64);
        return "busy_peer";
    }
    if BAD_FILE_ERRORS.iter().any(|word| error.contains(word)) {
        FAILED_FILES
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(key, now + BAD_FILE_SECONDS as f64);
        return "bad_file";
    }
    let mut files = FAILED_FILES.lock().unwrap_or_else(|err| err.into_inner());
    let until = (now + SLOW_FILE_SECONDS as f64).max(files.get(&key).copied().unwrap_or(0.0));
    files.insert(key, until);
    "slow"
}

/// `_recently_failed`.
fn recently_failed(username: &str, filename: &str, now: Option<f64>) -> bool {
    let now = now.unwrap_or_else(monotonic);
    let key = (username.to_string(), filename.to_string());
    let mut files = FAILED_FILES.lock().unwrap_or_else(|err| err.into_inner());
    match files.get(&key).copied() {
        Some(until) if until <= now => {
            files.remove(&key);
            false
        }
        Some(_) => true,
        None => false,
    }
}

/// `_peer_busy`.
fn peer_busy(username: &str, now: Option<f64>) -> bool {
    let now = now.unwrap_or_else(monotonic);
    let mut peers = BUSY_PEERS.lock().unwrap_or_else(|err| err.into_inner());
    match peers.get(username).copied() {
        Some(until) if until <= now => {
            peers.remove(username);
            false
        }
        Some(_) => true,
        None => false,
    }
}

/// `order_by_past_failures`: drop recently failed files, push busy peers last.
pub fn order_by_past_failures(files: Vec<Value>, now: Option<f64>) -> Vec<Value> {
    let mut kept: Vec<Value> = files
        .into_iter()
        .filter(|row| {
            !recently_failed(
                &or_empty(row.get("username")),
                &or_empty(row.get("filename")),
                now,
            )
        })
        .collect();
    kept.sort_by_key(|row| peer_busy(&or_empty(row.get("username")), now));
    kept
}

/// `forget_failures`: forget every remembered failure.
pub fn forget_failures() {
    FAILED_FILES
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clear();
    BUSY_PEERS
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clear();
}

// ── Search-query and matching helpers ──────────────────────────────────

/// `_JOINER` body: `&`/`+`/`and` join names the same way. The look-around of
/// the original (`(?<!\w)…(?!\w)`) is checked by hand.
static JOINER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:and|&|\+)").expect("valid regex"));
/// `_PART_NUMBER`.
static PART_NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:pt|part|vol|volume|chapter)\b\.?\s*([ivx]+|\d+)\b").expect("valid regex")
});
/// `_CREDIT_PART`.
static CREDIT_PART_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*[\(\[]\s*(?:feat\.?|ft\.?|featuring|with|from)\s[^\)\]]*[\)\]]")
        .expect("valid regex")
});
/// `_CREDIT_TAIL`.
static CREDIT_TAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s+(?:feat\.?|ft\.?|featuring)\s.*$").expect("valid regex"));
/// `_BRACKETED`.
static BRACKETED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[\(\[][^\)\]]*[\)\]]").expect("valid regex"));
/// `version|mix|edit` in a bracketed part.
static VERSION_MIX_EDIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)version|mix|edit").expect("valid regex"));
/// `\s*(?:,|&|\+|\band\b)\s*` — a duo/group credit separator.
static DUO_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*(?:,|&|\+|\band\b)\s*").expect("valid regex"));
/// `\*+` — a censored letter run.
static STAR_RUN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*+").expect("valid regex"));
/// `[^a-z0-9]+` — anything left in a lowered extension.
static NON_ALNUM_EXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^a-z0-9]+").expect("valid regex"));

/// Words that make a recording a different version of the song.
const VERSION_WORDS: [&str; 14] = [
    "remix",
    "live",
    "acoustic",
    "instrumental",
    "demo",
    "unplugged",
    "karaoke",
    "acapella",
    "a cappella",
    "sped up",
    "slowed",
    "nightcore",
    "reprise",
    "orchestral",
];

/// `_normalize_search_text`: apostrophes/backticks/right-single-quotes dropped
/// (NFKC is treated as identity) and whitespace collapsed.
fn normalize_search_text(text: &str) -> String {
    let folded = APOSTROPHE_RE.replace_all(text, "");
    WHITESPACE_RE.replace_all(&folded, " ").trim().to_string()
}

/// `_JOINER.sub(' ', …)`: replace `&`/`+`/`and` standing as their own word.
fn joiners_to_space(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for m in JOINER_RE.find_iter(text) {
        let prev_ok = text[..m.start()]
            .chars()
            .last()
            .is_none_or(|c| !is_word_char(c));
        let next_ok = text[m.end()..]
            .chars()
            .next()
            .is_none_or(|c| !is_word_char(c));
        if prev_ok && next_ok {
            out.push_str(&text[last..m.start()]);
            out.push(' ');
            last = m.end();
        }
    }
    out.push_str(&text[last..]);
    out
}

/// `_part_number`: the matched number as `" pt N "`.
fn part_number_repl(caps: &Captures) -> String {
    format!(" pt {} ", roman_or(&caps[1]))
}

/// `_alnum_only`: letters and digits only, no accents, no case, without
/// `&`/`+`/`and`, and `Part II` spelled `pt 2`.
fn alnum_only(text: &str) -> String {
    let folded = fold_accents(&normalize_search_text(text)).to_lowercase();
    let joined = joiners_to_space(&folded);
    let numbered = PART_NUMBER_RE.replace_all(&joined, part_number_repl);
    NON_WORD_RE.replace_all(&numbered, "").into_owned()
}

/// `_primary_title`: the title up to a `" - "` mix/version tail.
fn primary_title(title: &str) -> String {
    let text = strip_mix_suffix(title.trim());
    if let Some((head, _)) = text.split_once(" - ") {
        let head = head.trim();
        if !head.is_empty() {
            return head.to_string();
        }
    }
    text
}

/// `_core_title`: the song's own name, without credits or `"(from …)"`.
fn core_title(title: &str) -> String {
    let primary = primary_title(title);
    let head = CREDIT_PART_RE.replace_all(&primary, "");
    let core = CREDIT_TAIL_RE.replace_all(&head, "").trim().to_string();
    if core.is_empty() { primary } else { core }
}

/// `_version_words`: which version words *text* names.
fn version_words(text: &str) -> Vec<&'static str> {
    let folded = format!(
        " {} ",
        split_words(&fold_accents(text).to_lowercase()).join(" ")
    );
    VERSION_WORDS
        .into_iter()
        .filter(|word| folded.contains(&format!(" {word} ")))
        .collect()
}

/// `_missing_version_word`: the file's path lacks a version word the Spotify
/// row names.
fn missing_version_word(song: &Value, filename: &str) -> bool {
    let title = or_empty(song.get("name"));
    let album = or_empty(song.get("album_name"));
    let title_words = version_words(&title);
    let album_words = version_words(&album);
    let wanted: Vec<&str> = title_words
        .iter()
        .filter(|word| !album_words.contains(word))
        .copied()
        .chain(
            album_words
                .iter()
                .filter(|word| title_words.contains(word))
                .copied(),
        )
        .collect();
    if wanted.is_empty() {
        return false;
    }
    let path = split_words(&fold_accents(filename).to_lowercase()).join(" ");
    wanted.iter().any(|word| !path.contains(word))
}

/// `_bare_title`: `_core_title` without bracketed extras that don't change the
/// version, or `""` when it names a version.
fn bare_title(title: &str) -> String {
    let core = core_title(title);
    let parts: Vec<&str> = BRACKETED_RE.find_iter(&core).map(|m| m.as_str()).collect();
    if parts.is_empty() {
        return String::new();
    }
    if parts
        .iter()
        .any(|part| !version_words(part).is_empty() || VERSION_MIX_EDIT_RE.is_match(part))
    {
        return String::new();
    }
    BRACKETED_RE.replace_all(&core, "").trim().to_string()
}

/// `_duo_surnames_in`: the first surname of a full-name duo/group credit when
/// every member's surname is in *path_alnum*.
fn duo_surnames_in(artist: &str, path_alnum: &str) -> String {
    let parts: Vec<&str> = DUO_SPLIT_RE
        .split(artist)
        .filter(|p| !p.trim().is_empty())
        .collect();
    if parts.len() < 2 {
        return String::new();
    }
    let surnames: Vec<String> = parts
        .iter()
        .map(|part| alnum_only(part.split_whitespace().last().unwrap_or("")))
        .collect();
    if surnames
        .iter()
        .all(|name| name.chars().count() >= 3 && path_alnum.contains(name.as_str()))
    {
        return surnames[0].clone();
    }
    String::new()
}

/// `_artist_key`: `_alnum_only` without a leading "The".
fn artist_key(artist: &str) -> String {
    let name = THE_PREFIX_RE.replace(artist, "");
    let key = alnum_only(&name);
    if key.is_empty() {
        alnum_only(artist)
    } else {
        key
    }
}

/// `_soulseek_words`: *text* as Soulseek search words (censored words dropped,
/// apostrophes joined or spaced).
fn soulseek_words(text: &str, join_apostrophes: bool) -> String {
    let folded = SOULSEEK_CENSOR_RE.replace_all(text, " ");
    let folded = APOSTROPHE_RE.replace_all(&folded, if join_apostrophes { "" } else { " " });
    NON_WORD_RE.replace_all(&folded, " ").trim().to_string()
}

/// `_censored_title_in`: whether a Spotify-censored *title* is in *base_alnum*.
fn censored_title_in(title: &str, base_alnum: &str) -> bool {
    if !CENSORED_ALNUM_RE.is_match(title) {
        return false;
    }
    let pieces: Vec<String> = STAR_RUN_RE.split(title).map(alnum_only).collect();
    if !pieces.iter().any(|piece| !piece.is_empty()) {
        return false;
    }
    let pattern = pieces
        .iter()
        .map(|piece| regex::escape(piece))
        .collect::<Vec<_>>()
        .join(r"\w{0,4}");
    Regex::new(&pattern).is_ok_and(|re| re.is_match(base_alnum))
}

/// `_file_basename`: the leaf name of a Soulseek path.
fn file_basename(filename: &str) -> String {
    let normalized = filename.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.rsplit('/').next().unwrap_or("").to_string()
}

/// `_title_in_basename`: title present as a basename token (or whole).
fn title_in_basename(filename: &str, title_alnum: &str) -> bool {
    if title_alnum.is_empty() {
        return true;
    }
    let base = file_basename(filename);
    let base_alnum = alnum_only(&base);
    if title_alnum == base_alnum {
        return true;
    }
    let folded = fold_accents(&normalize_search_text(&base)).to_lowercase();
    let tokens: Vec<String> = NON_WORD_RE
        .split(&folded)
        .map(alnum_only)
        .filter(|part| !part.is_empty())
        .collect();
    if tokens.iter().any(|token| token == title_alnum) {
        return true;
    }
    if title_alnum.chars().count() >= 6 && base_alnum.contains(title_alnum) {
        return true;
    }
    let joined: Vec<char> = tokens.iter().flat_map(|token| token.chars()).collect();
    let mut starts: HashSet<usize> = HashSet::new();
    let mut ends: HashSet<usize> = HashSet::new();
    let mut position = 0usize;
    for token in &tokens {
        starts.insert(position);
        position += token.chars().count();
        ends.insert(position);
    }
    let needle: Vec<char> = title_alnum.chars().collect();
    if needle.is_empty() || needle.len() > joined.len() {
        return false;
    }
    let mut at = 0usize;
    while at + needle.len() <= joined.len() {
        if joined[at..at + needle.len()] == needle[..]
            && starts.contains(&at)
            && ends.contains(&(at + needle.len()))
        {
            return true;
        }
        at += 1;
    }
    false
}

/// `_add` inside `_slskd_search_queries`.
fn add_query(
    queries: &mut Vec<String>,
    seen: &mut HashSet<String>,
    q: &str,
    join_apostrophes: bool,
) {
    let words = soulseek_words(q, join_apostrophes);
    if !words.is_empty() && seen.insert(words.to_lowercase()) {
        queries.push(words);
    }
}

/// `_slskd_search_queries`: what to search Soulseek for, most likely first.
pub fn slskd_search_queries(song: &Value) -> Vec<String> {
    let artists: Vec<String> = strip_list(song.get("artists"))
        .into_iter()
        .take(2)
        .collect();
    let artist = artists.first().cloned().unwrap_or_default();
    let title = or_empty(song.get("name")).trim().to_string();
    let core = core_title(&title);
    let short_title = primary_title(&title);
    let mut queries: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if !artist.is_empty() && !core.is_empty() {
        let joined = format!("{artist} {core}");
        add_query(&mut queries, &mut seen, &joined, false);
        add_query(&mut queries, &mut seen, &joined, true);
    }
    if !artist.is_empty() && !title.is_empty() {
        let without_credit = CREDIT_PART_RE.replace_all(&title, "").into_owned();
        add_query(
            &mut queries,
            &mut seen,
            &format!("{artist} {without_credit}"),
            false,
        );
        if short_title != core {
            add_query(
                &mut queries,
                &mut seen,
                &format!("{artist} {short_title}"),
                false,
            );
        }
    }
    let plain_artist = plain_name(&artist);
    if !artist.is_empty() && !core.is_empty() && plain_artist != soulseek_words(&artist, false) {
        add_query(
            &mut queries,
            &mut seen,
            &format!("{plain_artist} {core}"),
            false,
        );
    }
    let bare = bare_title(&title);
    if !artist.is_empty() && !bare.is_empty() {
        add_query(&mut queries, &mut seen, &format!("{artist} {bare}"), false);
    }
    if !core.is_empty() {
        add_query(&mut queries, &mut seen, &core, false);
    }
    if !artist.is_empty() && !core.is_empty() {
        add_query(
            &mut queries,
            &mut seen,
            &fold_accents(&format!("{artist} {core}")),
            false,
        );
    }
    queries
}

/// `add` inside `_blocked_phrase_queries`.
fn add_blocked(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    words: &[&str],
    dropped: &HashSet<usize>,
    limit: usize,
) {
    let query = words
        .iter()
        .enumerate()
        .filter(|(index, _)| !dropped.contains(index))
        .map(|(_, word)| *word)
        .collect::<Vec<_>>()
        .join(" ");
    let lowered = query.to_lowercase();
    if out.len() < limit
        && words.len().saturating_sub(dropped.len()) >= 2
        && !seen.contains(&lowered)
    {
        seen.insert(lowered);
        out.push(query);
    }
}

/// `_blocked_phrase_queries`: looser searches leaving words out.
fn blocked_phrase_queries(song: &Value, tried: &[String]) -> Vec<String> {
    let queries = slskd_search_queries(song);
    let Some(first) = queries.first() else {
        return Vec::new();
    };
    let words: Vec<&str> = first.split_whitespace().collect();
    if words.len() < 3 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..words.len()).collect();
    order.sort_by_key(|&index| {
        (
            !FILLER_WORDS.contains(&words[index]),
            words[index].chars().count(),
        )
    });
    let mut seen: HashSet<String> = tried.iter().map(|q| q.to_lowercase()).collect();
    let mut out: Vec<String> = Vec::new();

    for &index in &order {
        let dropped: HashSet<usize> = std::iter::once(index).collect();
        add_blocked(&mut out, &mut seen, &words, &dropped, BLOCKED_PHRASE_TRIES);
    }
    if words.len() >= 4 {
        for (a, b) in [(order[0], order[1]), (order[0], order[2])] {
            let dropped: HashSet<usize> = [a, b].into_iter().collect();
            add_blocked(
                &mut out,
                &mut seen,
                &words,
                &dropped,
                BLOCKED_PHRASE_TRIES + BLOCKED_PAIR_TRIES,
            );
        }
    }
    out
}

/// The `Path.suffix` of a `/`-separated path (including the dot).
fn path_suffix(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or("");
    let Some(index) = name.rfind('.') else {
        return String::new();
    };
    if index > 0 && index < name.len() - 1 {
        name[index..].to_string()
    } else {
        String::new()
    }
}

/// `_file_extension`: the normalized extension of a Soulseek file name.
fn file_extension(filename: &str) -> String {
    let normalized = filename.replace('\\', "/");
    let ext = path_suffix(&normalized)
        .trim_start_matches('.')
        .to_lowercase();
    NON_ALNUM_EXT_RE.replace_all(&ext, "").into_owned()
}

/// `_path_segments`: the parent folders of a Soulseek path.
fn path_segments(filename: &str) -> Vec<String> {
    let normalized = filename.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let parent: &[&str] = if parts.is_empty() {
        &[]
    } else {
        &parts[..parts.len() - 1]
    };
    parent
        .iter()
        .filter(|part| !part.is_empty() && **part != "." && **part != "/")
        .map(|part| (*part).to_string())
        .collect()
}

/// `_contains_keyword`: whether the file name names another version of the song.
fn contains_keyword(song: &Value, filename: &str, allow_mix_variants: bool) -> bool {
    let title = format!(
        "{} {}",
        or_empty(song.get("name")),
        or_empty(song.get("album_name"))
    );
    let artists: Vec<String> = song
        .get("artists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| text_or_empty(Some(item)))
                .filter(|item| !item.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    let basename = file_basename(filename);
    let mut haystacks = vec![basename];
    let segments = path_segments(filename);
    if let Some(last) = segments.last() {
        haystacks.push(last.clone());
    }
    let skip: Vec<&str> = if allow_mix_variants {
        MIX_VARIANT_REMOTE_SKIP_KEYWORDS.to_vec()
    } else {
        Vec::new()
    };
    let also_same: Vec<&str> = if allow_mix_variants {
        MIX_VARIANT_PHRASES.to_vec()
    } else {
        Vec::new()
    };
    if !other_version_word(song, filename, &also_same).is_empty() {
        return true;
    }
    haystacks
        .iter()
        .any(|haystack| remote_text_unacceptable(&title, haystack, &artists, &skip))
}

/// `_parse_duration_seconds`: a length as seconds (int, digit string, or `m:ss`).
pub fn parse_duration_seconds(value: Option<&Value>) -> i64 {
    if let Some(Value::Number(number)) = value
        && (number.is_i64() || number.is_u64())
    {
        return number
            .as_i64()
            .or_else(|| number.as_u64().map(|v| v as i64))
            .unwrap_or(0);
    }
    let text = or_empty(value).trim().to_string();
    if text.is_empty() {
        return 0;
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        return text.parse().unwrap_or(0);
    }
    let mut nums: Vec<i64> = Vec::new();
    for part in text.split(':') {
        match part.trim().parse::<i64>() {
            Ok(number) => nums.push(number),
            Err(_) => return 0,
        }
    }
    match nums.len() {
        2 => nums[0] * 60 + nums[1],
        3 => nums[0] * 3600 + nums[1] * 60 + nums[2],
        _ => 0,
    }
}

/// `_response_has_free_slot`.
pub fn response_has_free_slot(resp: &Value) -> bool {
    matches!(resp.get("hasFreeUploadSlot"), Some(Value::Bool(true)))
}

/// `_file_is_locked`.
fn file_is_locked(file_row: &Value) -> bool {
    matches!(file_row.get("isLocked"), Some(Value::Bool(true)))
        || matches!(file_row.get("IsLocked"), Some(Value::Bool(true)))
}

/// `_locked_filenames`: the lower-cased locked file names a response lists.
fn locked_filenames(resp: &Value) -> HashSet<String> {
    let mut names: HashSet<String> = HashSet::new();
    if let Some(items) = resp.get("lockedFiles").and_then(Value::as_array) {
        for file_row in items {
            if !file_row.is_object() {
                continue;
            }
            let filename = first_str(&[
                file_row.get("filename"),
                file_row.get("fileName"),
                file_row.get("path"),
            ])
            .trim()
            .to_string();
            if !filename.is_empty() {
                names.insert(filename.to_lowercase());
            }
        }
    }
    names
}

/// `_filter_slskd_responses`: peers with a free upload slot.
fn filter_slskd_responses(responses: &[Value]) -> Vec<Value> {
    responses
        .iter()
        .filter(|resp| response_has_free_slot(resp))
        .cloned()
        .collect()
}

/// `_busy_responses`: peers whose slots are all taken but have files.
fn busy_responses(responses: &[Value]) -> Vec<Value> {
    responses
        .iter()
        .filter(|resp| !response_has_free_slot(resp) && to_int(resp.get("fileCount")) > 0)
        .cloned()
        .collect()
}

/// `_title_is_ambiguous`.
fn title_is_ambiguous(title_alnum: &str) -> bool {
    title_alnum.chars().count() < AMBIGUOUS_TITLE_ALNUM_LEN
}

/// `_match_min_score`.
pub fn match_min_score(settings: &Value) -> i64 {
    settings
        .get("match_min_score")
        .filter(|value| truthy(value))
        .and_then(py_int)
        .unwrap_or(DEFAULT_MATCH_MIN_SCORE)
        .max(0)
}

/// The bitrate of a search-result row, `bitRate` then `bitrate`, else 0.
fn row_bitrate(file_row: &Value) -> i64 {
    file_row
        .get("bitRate")
        .filter(|value| truthy(value))
        .or_else(|| file_row.get("bitrate").filter(|value| truthy(value)))
        .and_then(py_int)
        .unwrap_or(0)
}

/// `_score_slskd_candidate`: `(score, reasons)`, or `None` when a hard
/// requirement fails.
fn score_slskd_candidate(
    song: &Value,
    filename: &str,
    file_row: &Value,
    target_duration: i64,
    mix_variant_duration: bool,
    settings: Option<&Value>,
) -> Option<(i64, Vec<String>)> {
    let tol = duration_tolerances_from_settings(settings);
    let album = alnum_only(&or_empty(song.get("album_name")));
    let raw_name = or_empty(song.get("name"));
    let mut title = alnum_only(&core_title(&raw_name));
    let full_title = alnum_only(&raw_name);
    let sanitized_name = alnum_only(filename);
    let basename = file_basename(filename);
    let base_alnum = alnum_only(&basename);
    let path_segments = path_segments(filename);
    let artists: Vec<Value> = song
        .get("artists")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // The first credited artist, or another one when only that one is in
    // the path ("Metro Boomin - …" for a Yung Lean song featuring him).
    let mut artist_keys: Vec<String> = Vec::new();
    for a in artists.iter().take(3) {
        let text = text_or_empty(Some(a));
        let first = artist_key(&text);
        let second = artist_key(&plain_name(&text));
        if !first.is_empty() {
            artist_keys.push(first.clone());
        }
        if second != first && !second.is_empty() {
            artist_keys.push(second);
        }
    }
    let artist = artist_keys
        .iter()
        .find(|key| sanitized_name.contains(key.as_str()))
        .cloned()
        .or_else(|| {
            artists
                .iter()
                .take(3)
                .map(|a| duo_surnames_in(&text_or_empty(Some(a)), &sanitized_name))
                .find(|key| !key.is_empty())
        })
        .unwrap_or_else(|| artist_keys.first().cloned().unwrap_or_default());

    if artist.is_empty() && title.is_empty() && full_title.is_empty() {
        return None;
    }

    // Soulseek paths often include the requested album/title in folders while
    // the leaf file is a different track — require title on the filename itself.
    let mut title_ok = false;
    let bare = alnum_only(&bare_title(&raw_name));
    if (!title.is_empty() && title_in_basename(filename, &title))
        || (!full_title.is_empty()
            && full_title != title
            && title_in_basename(filename, &full_title))
    {
        title_ok = true;
    } else if !bare.is_empty() && title_in_basename(filename, &bare) {
        title_ok = true;
        title = bare;
    } else if censored_title_in(&core_title(&raw_name), &base_alnum) {
        title_ok = true;
        title = String::new();
    }
    if (!title.is_empty() || !full_title.is_empty()) && !title_ok {
        return None;
    }
    if missing_version_word(song, filename) {
        return None;
    }

    let artist_in_leaf = !artist.is_empty() && base_alnum.contains(&artist);
    let artist_in_path = !artist.is_empty()
        && path_segments
            .iter()
            .any(|seg| alnum_only(seg).contains(&artist));
    if !artist.is_empty() && !(artist_in_leaf || artist_in_path) {
        return None;
    }

    let length =
        parse_duration_seconds(file_row.get("length").or_else(|| file_row.get("duration")));
    if title_is_ambiguous(&title) {
        if !(target_duration != 0 && length != 0) {
            return None;
        }
        if (target_duration - length).abs() > STRICT_DURATION_SECONDS {
            return None;
        }
    } else if target_duration != 0 && length != 0 {
        let duration_ok = if mix_variant_duration {
            media_duration_matches_mix_variant(
                song,
                length,
                tol.mix_percent,
                tol.seconds,
                tol.percent,
            )
        } else {
            media_duration_matches_song(song, length, tol.seconds, tol.percent)
        };
        if !duration_ok {
            return None;
        }
    }

    let mut score: i64 = 0;
    let mut reasons: Vec<String> = Vec::new();

    if !artist.is_empty()
        && (base_alnum.starts_with(&artist) || base_alnum.starts_with(&format!("the{artist}")))
    {
        score += 3;
        reasons.push("artist_prefix".to_string());
    } else if !artist.is_empty() && base_alnum.contains(&artist) {
        score += 1;
        reasons.push("artist".to_string());
    } else if !artist.is_empty() && sanitized_name.contains(&artist) {
        score += 2;
        reasons.push("artist_in_path".to_string());
    }

    if !title.is_empty() && title_in_basename(filename, &title) {
        score += 2;
        reasons.push("title".to_string());
        let artist_pos = if artist.is_empty() {
            None
        } else {
            base_alnum.find(&artist)
        };
        let title_pos = base_alnum.find(&title);
        if let (Some(artist_pos), Some(title_pos)) = (artist_pos, title_pos)
            && artist_pos < title_pos
        {
            score += 2;
            reasons.push("artist_before_title".to_string());
        }
    } else if !full_title.is_empty()
        && full_title != title
        && title_in_basename(filename, &full_title)
    {
        score += 2;
        reasons.push("title_full".to_string());
    } else if !title.is_empty() && sanitized_name.contains(&title) {
        score += 2;
        reasons.push("title_in_path".to_string());
    }

    for segment in &path_segments {
        let segment_alnum = alnum_only(segment);
        if segment_alnum.is_empty() {
            continue;
        }
        if !artist.is_empty()
            && !title.is_empty()
            && segment_alnum.contains(&artist)
            && segment_alnum.contains(&title)
        {
            score += 2;
            reasons.push("folder_segment".to_string());
            break;
        }
        if !album.is_empty() && segment_alnum.contains(&album) {
            score += 1;
            reasons.push("album_folder".to_string());
            break;
        }
    }

    if target_duration != 0 && length != 0 {
        let delta = (target_duration - length).abs();
        if delta <= STRICT_DURATION_SECONDS.min(tol.seconds) {
            score += 3;
            reasons.push("duration_3s".to_string());
        } else if delta <= tol.seconds {
            score += 1;
            reasons.push("duration_10s".to_string());
        }
    }

    if !album.is_empty() && sanitized_name.contains(&album) {
        score += 1;
        reasons.push("album".to_string());
    }

    // Soft penalty only when the leaf file name lacks title (dump folders).
    let path_folded = filename.to_lowercase();
    if !title.is_empty()
        && !base_alnum.contains(&title)
        && PATH_PENALTY_KEYWORDS
            .iter()
            .any(|keyword| path_folded.contains(keyword))
    {
        score -= 1;
        reasons.push("path_penalty".to_string());
    }

    let bitrate = row_bitrate(file_row);
    if bitrate >= 320 {
        score += 1;
        reasons.push("bitrate_320".to_string());
    } else if bitrate >= 192 {
        score += 1;
        reasons.push("bitrate_192".to_string());
    }

    Some((score, reasons))
}

/// `_rank_slskd_candidates`: score and sort all viable files (highest
/// confidence first); peers without a free upload slot only with
/// *include_busy*.
pub fn rank_slskd_candidates(
    song: &Value,
    responses: &[Value],
    settings: Option<&Value>,
    allow_mix_variants: bool,
    include_busy: bool,
) -> Vec<Value> {
    let target_duration = song_duration_seconds(song);
    let source: Vec<Value> = if include_busy {
        responses.to_vec()
    } else {
        filter_slskd_responses(responses)
    };
    let mut ranked: Vec<Value> = Vec::new();

    for resp in &source {
        if to_int(resp.get("fileCount")) <= 0 {
            continue;
        }
        let username = or_empty(resp.get("username")).trim().to_string();
        let locked_names = locked_filenames(resp);
        let files = resp
            .get("files")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for file_row in &files {
            if !file_row.is_object() {
                continue;
            }
            if file_is_locked(file_row) {
                continue;
            }
            let filename = first_str(&[
                file_row.get("filename"),
                file_row.get("fileName"),
                file_row.get("path"),
            ])
            .trim()
            .to_string();
            if filename.is_empty() {
                continue;
            }
            if locked_names.contains(&filename.to_lowercase()) {
                continue;
            }
            let ext = file_extension(&filename);
            if !ext.is_empty() && !AUDIO_EXTENSIONS.contains(&ext.as_str()) {
                continue;
            }
            if contains_keyword(song, &filename, allow_mix_variants) {
                continue;
            }

            let Some((score, reasons)) = score_slskd_candidate(
                song,
                &filename,
                file_row,
                target_duration,
                allow_mix_variants,
                settings,
            ) else {
                continue;
            };
            let mut row = file_row.clone();
            if let Value::Object(map) = &mut row {
                map.insert("username".to_string(), Value::String(username.clone()));
                map.insert("filename".to_string(), Value::String(filename.clone()));
                map.insert("match_score".to_string(), Value::Number(score.into()));
                map.insert(
                    "match_reasons".to_string(),
                    Value::Array(reasons.into_iter().map(Value::String).collect()),
                );
            }
            ranked.push(row);
        }
    }

    ranked.sort_by(|left, right| {
        let left_score = left.get("match_score").and_then(py_int).unwrap_or(0);
        let right_score = right.get("match_score").and_then(py_int).unwrap_or(0);
        (-left_score, -row_bitrate(left)).cmp(&(-right_score, -row_bitrate(right)))
    });
    ranked
}

/// `_collect_matching_files`: ranked candidates without the minimum score gate.
fn collect_matching_files(song: &Value, responses: &[Value]) -> Vec<Value> {
    rank_slskd_candidates(song, responses, None, false, false)
}

/// `_select_download_candidates`: by score, or in ordered format tiers when
/// enabled.
fn select_download_candidates(ranked: &[Value], settings: &Value) -> Vec<Value> {
    let raw_ext: Vec<String> = match settings.get("extensions") {
        Some(Value::Array(items)) if !items.is_empty() => {
            items.iter().map(|v| text_or_empty(Some(v))).collect()
        }
        Some(Value::String(text)) if !text.is_empty() => vec![text.clone()],
        _ => vec!["mp3".to_string(), "flac".to_string()],
    };
    let mut extensions: Vec<String> = Vec::new();
    for item in &raw_ext {
        let cleaned = item
            .trim()
            .to_lowercase()
            .trim_start_matches('.')
            .to_string();
        if !cleaned.is_empty() && !extensions.contains(&cleaned) {
            extensions.push(cleaned);
        }
    }
    if extensions.is_empty() {
        extensions = vec!["mp3".to_string(), "flac".to_string()];
    }
    let min_bitrate = settings
        .get("min_bitrate")
        .filter(|value| truthy(value))
        .and_then(py_int)
        .unwrap_or(0);
    let max_files = settings
        .get("download_attempts")
        .filter(|value| truthy(value))
        .and_then(py_int)
        .unwrap_or(5)
        .max(0) as usize;
    let strict_priority = settings.get("strict_format_priority").is_some_and(truthy);
    let whitelist = settings.get("extensions_whitelist").is_some_and(truthy);
    let mut quality = normalize_slskd_quality(settings);
    if !quality.get("advanced").is_some_and(truthy) {
        quality = normalize_slskd_quality(&serde_json::json!({}));
    }
    let prefer_bitrate = quality.get("prefer_bitrate").is_some_and(truthy);
    let max_bitrate = quality.get("max_bitrate").and_then(py_int).unwrap_or(0);
    let unknown_mode = quality
        .get("unknown_bitrate")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();
    let floors = quality.get("format_min_bitrate").cloned();

    let rank_key = |file_row: &Value| -> (i64, i64) {
        let score = file_row.get("match_score").and_then(py_int).unwrap_or(0);
        if prefer_bitrate {
            (-row_bitrate(file_row), -score)
        } else {
            (-score, -row_bitrate(file_row))
        }
    };

    let avoid_raw: Vec<String> = match settings.get("avoid_formats") {
        Some(Value::Array(items)) => items.iter().map(|v| text_or_empty(Some(v))).collect(),
        _ => Vec::new(),
    };
    let avoid = extensions_of(&avoid_raw);

    // Formats to avoid are out whatever the list and the whitelist say.
    let extensions: Vec<String> = extensions
        .into_iter()
        .filter(|ext| !avoid.contains(ext))
        .collect();
    let ext_of = |row: &Value| file_extension(&or_empty(row.get("filename")));
    let candidates: Vec<&Value> = ranked
        .iter()
        .filter(|row| {
            let ext = ext_of(row);
            !avoid.contains(&ext) && (!whitelist || extensions.contains(&ext))
        })
        .collect();

    let passes_bitrate = |file_row: &Value| -> bool {
        let bitrate = row_bitrate(file_row);
        let ext = ext_of(file_row);
        if max_bitrate != 0 && bitrate > max_bitrate {
            return false;
        }
        if strict_priority && ext == "flac" {
            return true;
        }
        let floor = floors
            .as_ref()
            .and_then(|map| map.get(&ext))
            .and_then(py_int)
            .unwrap_or(min_bitrate);
        if bitrate == 0 {
            if unknown_mode == "allow" {
                return true;
            }
            if unknown_mode == "reject" {
                return false;
            }
            return !(strict_priority && floor != 0);
        }
        if file_row.get("isVariableBitRate").is_some_and(truthy) && floor != 0 {
            // A VBR file reports its average: LAME V0, as good as 320 CBR,
            // averages ~220-260 kbps, so it passes at 85 % of the floor.
            return (bitrate as f64) >= (floor as f64) * VBR_FLOOR_SHARE;
        }
        bitrate >= floor
    };

    if strict_priority {
        let mut selected: Vec<Value> = Vec::new();
        let mut tiers: Vec<Vec<&Value>> = extensions
            .iter()
            .map(|ext| {
                candidates
                    .iter()
                    .copied()
                    .filter(|row| ext_of(row) == *ext)
                    .collect()
            })
            .collect();
        if !whitelist {
            tiers.push(
                candidates
                    .iter()
                    .copied()
                    .filter(|row| !extensions.contains(&ext_of(row)))
                    .collect(),
            );
        }

        for tier in tiers {
            let mut accepted: Vec<&Value> =
                tier.into_iter().filter(|row| passes_bitrate(row)).collect();
            accepted.sort_by_key(|row| rank_key(row));
            selected.extend(accepted.into_iter().take(max_files).cloned());
        }
        return selected;
    }

    // Grouped by match score, so the format order breaks ties; with
    // ``prefer_bitrate`` grouped by bitrate instead (best match first).
    let mut sorted: Vec<&Value> = candidates.clone();
    sorted.sort_by_key(|row| rank_key(row));
    let mut by_group: BTreeMap<i64, Vec<&Value>> = BTreeMap::new();
    for row in sorted {
        by_group.entry(rank_key(row).0).or_default().push(row);
    }

    let mut selected: Vec<Value> = Vec::new();
    for bucket in by_group.values() {
        for ext in &extensions {
            for row in bucket {
                if ext_of(row) != *ext {
                    continue;
                }
                if !passes_bitrate(row) {
                    continue;
                }
                selected.push((**row).clone());
                if selected.len() >= max_files {
                    return selected;
                }
            }
        }
        for row in bucket {
            if selected.iter().any(|chosen| chosen == *row) {
                continue;
            }
            if !passes_bitrate(row) {
                continue;
            }
            selected.push((**row).clone());
            if selected.len() >= max_files {
                return selected;
            }
        }
    }
    selected
}

/// Python `float(value)`: numbers and numeric strings, else `0.0`.
fn py_float(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0.0),
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        _ => 0.0,
    }
}

/// `_paths_match`: identical paths, or the same leaf name (case-folded).
fn paths_match(left: &str, right: &str) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    file_basename(left).to_lowercase() == file_basename(right).to_lowercase()
}

/// `_extract_directory_paths`: every `directories.{downloads,incomplete,download}`
/// value in a slskd payload, deduplicated, in first-seen order.
fn extract_directory_paths(data: &Value) -> Vec<String> {
    fn walk(node: &Value, paths: &mut Vec<String>) {
        match node {
            Value::Object(map) => {
                if let Some(Value::Object(dirs)) = map.get("directories") {
                    for key in ["downloads", "incomplete", "download"] {
                        if let Some(Value::String(raw)) = dirs.get(key)
                            && !raw.trim().is_empty()
                        {
                            paths.push(raw.trim().to_string());
                        }
                    }
                }
                for value in map.values() {
                    walk(value, paths);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, paths);
                }
            }
            _ => {}
        }
    }

    let mut paths: Vec<String> = Vec::new();
    walk(data, &mut paths);
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in paths {
        if seen.insert(raw.clone()) {
            out.push(raw);
        }
    }
    out
}

/// Every regular file under *dir*, recursively.
fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// `_search_roots`: the settings' folders plus slskd's own download/incomplete
/// directories, deduplicated.
pub fn search_roots(settings: &Value, remote_dirs: &[String]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut candidates: Vec<String> = vec![
        or_empty(settings.get("source_dir")),
        or_empty(settings.get("output_dir")),
        or_empty(settings.get("download_dir")),
    ];
    candidates.extend(remote_dirs.iter().cloned());
    for raw in candidates {
        let text = raw.trim().to_string();
        if text.is_empty() || !seen.insert(text.clone()) {
            continue;
        }
        roots.push(PathBuf::from(text));
    }
    roots
}

/// `_parse_soulseek_path`: `(leaf name, parent folder name)`, `''` when the
/// parent is `.` or `/`.
fn parse_soulseek_path(filename: &str) -> (String, String) {
    let normalized = filename.replace('\\', "/");
    let path = Path::new(&normalized);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let parent_name = match path.parent() {
        None => String::new(),
        Some(parent) => {
            let text = parent.to_string_lossy().to_string();
            if text == "." || text == "/" || text.is_empty() {
                String::new()
            } else {
                parent
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default()
            }
        }
    };
    (name, parent_name)
}

/// `_transfer_failed`: slskd's state says the transfer won't come.
fn transfer_failed(status: &Value) -> bool {
    let state = or_empty(status.get("state"));
    ["Errored", "Cancelled", "Aborted", "Rejected", "TimedOut"]
        .iter()
        .any(|failure| state.contains(failure))
}

/// `_transfer_succeeded`: slskd's record says the file is complete.
fn transfer_succeeded(status: &Value) -> bool {
    let state = or_empty(status.get("state"));
    let remaining = to_int(status.get("bytesRemaining"));
    let percent = py_float(status.get("percentComplete"));
    remaining == 0 || percent >= 100.0 || state.contains("Succeeded") || state.contains("Completed")
}

/// `_transfer_unfinished`: true only when slskd's record shows the file can't be
/// complete: a known size with less than 95% of it arrived. Anything unclear
/// (no size, a finished or failed state, unreadable numbers) is false.
fn transfer_unfinished(status: &Value) -> bool {
    let state = or_empty(status.get("state"));
    if transfer_failed(status) || state.contains("Succeeded") || state.contains("Completed") {
        return false;
    }
    let size = to_int(status.get("size"));
    let transferred = to_int(status.get("bytesTransferred"));
    size > 0 && (transferred as f64) < (size as f64) * 0.95
}

/// `_slskd_transfer_progress_pct`: an active slskd transfer mapped to overall
/// job progress (40–92 %).
fn slskd_transfer_progress_pct(
    transfer: Option<&Value>,
    on_disk_bytes: i64,
    expected_size: i64,
    poll_attempt: i64,
) -> (f64, String) {
    let (lo, hi) = (40.0_f64, 92.0_f64);
    let span = hi - lo;
    if let Some(transfer) = transfer {
        let pct_complete = py_float(transfer.get("percentComplete"));
        if pct_complete > 0.0 && pct_complete <= 100.0 {
            return (
                lo + span * (pct_complete / 100.0),
                "Downloading".to_string(),
            );
        }
        let transferred = to_int(transfer.get("bytesTransferred"));
        let transfer_size = to_int(transfer.get("size"));
        let size = if transfer_size != 0 {
            transfer_size
        } else {
            expected_size
        };
        if size > 0 && transferred >= 0 {
            let ratio = (transferred as f64 / size as f64).min(1.0);
            return (lo + span * ratio, "Downloading".to_string());
        }
    }
    if expected_size > 0 && on_disk_bytes > 0 {
        let ratio = (on_disk_bytes as f64 / expected_size as f64).min(1.0);
        return (lo + span * ratio, "Downloading".to_string());
    }
    let fallback = lo + (span * 0.12).min(0.0_f64.max(poll_attempt as f64) * 0.4);
    ((hi - 4.0).min(fallback), "Waiting for slskd".to_string())
}

/// `_normalize_token`: accent-folded, whitespace-collapsed, lower-cased.
fn normalize_token(text: &str) -> String {
    fold_accents(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// `_disk_complete`: enough of the file arrived on disk.
fn disk_complete(path: &Path, expected_size: i64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let size = meta.len() as i64;
    if expected_size > 0 {
        return size >= (expected_size as f64 * 0.95) as i64;
    }
    size > 50_000
}

/// `_renamed_pattern`: the name slskd gives a download when *basename* already
/// exists in its folder: `<stem>_<digits><ext>`.
fn renamed_pattern(basename: &str) -> Regex {
    let path = Path::new(basename);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_default();
    let suffix = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    Regex::new(&format!(
        "^{}_{}{}$",
        regex::escape(&stem),
        r"\d+",
        regex::escape(&suffix)
    ))
    .expect("a base name always forms a valid pattern")
}

/// The newest file of *paths* at least *min_size* bytes, skipping *skip*.
fn newest(
    paths: &[PathBuf],
    min_size: i64,
    skip: Option<&(dyn Fn(&Path) -> bool + Send + Sync)>,
) -> Option<PathBuf> {
    let mut best: Option<PathBuf> = None;
    let mut best_mtime = 0.0_f64;
    for candidate in paths {
        let Ok(meta) = std::fs::metadata(candidate) else {
            continue;
        };
        if !meta.is_file() || (meta.len() as i64) < min_size {
            continue;
        }
        if skip.is_some_and(|check| check(candidate)) {
            continue;
        }
        let mtime = modified_seconds(&meta);
        if mtime >= best_mtime {
            best = Some(candidate.clone());
            best_mtime = mtime;
        }
    }
    best
}

/// The file's modification time in seconds since the Unix epoch, `0.0` if
/// unavailable.
fn modified_seconds(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// `_find_on_disk`: the transfer's file on disk, by exact name then (with a
/// *skip*) slskd's renamed copy, newest first, then a deep scan.
fn find_on_disk(
    roots: &[PathBuf],
    soulseek_filename: &str,
    username: &str,
    min_size: i64,
    deep_scan: bool,
    skip: Option<&(dyn Fn(&Path) -> bool + Send + Sync)>,
) -> Option<PathBuf> {
    let (basename, parent) = parse_soulseek_path(soulseek_filename);
    if basename.is_empty() {
        return None;
    }
    let mut relative: Vec<PathBuf> = vec![PathBuf::from(&basename)];
    if !parent.is_empty() {
        relative.push(PathBuf::from(&parent).join(&basename));
    }
    if !username.is_empty() {
        relative.push(PathBuf::from(username).join(&basename));
        if !parent.is_empty() {
            relative.push(PathBuf::from(username).join(&parent).join(&basename));
        }
    }

    for root in roots {
        if !root.exists() {
            continue;
        }
        for rel in &relative {
            let candidate = root.join(rel);
            if candidate.is_file()
                && std::fs::metadata(&candidate).is_ok_and(|meta| meta.len() as i64 >= min_size)
                && !skip.is_some_and(|check| check(&candidate))
            {
                return Some(candidate);
            }
        }
    }

    let renamed = skip.map(|_| renamed_pattern(&basename));
    if let Some(renamed) = &renamed {
        let mut beside: Vec<PathBuf> = Vec::new();
        for root in roots {
            for rel in &relative {
                let folder = root
                    .join(rel)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                if let Ok(entries) = std::fs::read_dir(&folder) {
                    for entry in entries.flatten() {
                        if renamed.is_match(&entry.file_name().to_string_lossy()) {
                            beside.push(entry.path());
                        }
                    }
                }
            }
        }
        if let Some(found) = newest(&beside, min_size, skip) {
            return Some(found);
        }
    }

    if !deep_scan {
        return None;
    }
    if let Some(renamed) = &renamed {
        let mut anywhere: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !root.exists() {
                continue;
            }
            let mut files: Vec<PathBuf> = Vec::new();
            walk_files(root, &mut files);
            for path in files {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                if name == basename || renamed.is_match(&name) {
                    anywhere.push(path);
                }
            }
        }
        return newest(&anywhere, min_size, skip);
    }

    let mut best: Option<PathBuf> = None;
    let mut best_mtime = 0.0_f64;
    for root in roots {
        if !root.exists() {
            continue;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        walk_files(root, &mut files);
        for candidate in files {
            let name = candidate
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            if name != basename {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            if !meta.is_file() || (meta.len() as i64) < min_size {
                continue;
            }
            if skip.is_some_and(|check| check(&candidate)) {
                continue;
            }
            let mtime = modified_seconds(&meta);
            if mtime >= best_mtime {
                best = Some(candidate.clone());
                best_mtime = mtime;
            }
        }
    }
    best
}

/// `_find_on_disk_for_song`: the transfer, then (deep scan) the requested
/// recording saved under another name.
#[allow(clippy::too_many_arguments)]
fn find_on_disk_for_song(
    roots: &[PathBuf],
    song: &Value,
    soulseek_filename: &str,
    username: &str,
    expected_size: i64,
    extensions: Option<&HashSet<String>>,
    deep_scan: bool,
    skip: Option<&(dyn Fn(&Path) -> bool + Send + Sync)>,
) -> Option<PathBuf> {
    let min_size = if expected_size != 0 {
        (expected_size as f64 * 0.95) as i64
    } else {
        1
    }
    .max(1);
    if let Some(found) = find_on_disk(
        roots,
        soulseek_filename,
        username,
        min_size,
        deep_scan,
        skip,
    ) {
        return Some(found);
    }
    if !deep_scan {
        return None;
    }

    // With *skip* (an upgrade), "Artist_-_Title.mp3" names the title too:
    // underscores read as spaces.
    let words = |text: &str| -> String {
        let text = if skip.is_some() {
            text.replace('_', " ")
        } else {
            text.to_string()
        };
        normalize_token(&text)
    };

    let title = words(&or_empty(song.get("name")));
    if title.chars().count() < 3 {
        return None;
    }
    let requested_ext = file_extension(soulseek_filename);
    let default_exts: HashSet<String> = AUDIO_EXTENSIONS
        .iter()
        .map(|ext| (*ext).to_string())
        .collect();
    let mut exts: HashSet<String> = extensions.cloned().unwrap_or(default_exts);
    if !requested_ext.is_empty() {
        let allowed: HashSet<String> = exts
            .iter()
            .map(|ext| ext.to_lowercase().trim_start_matches('.').to_string())
            .collect();
        exts = if allowed.contains(&requested_ext) {
            HashSet::from([requested_ext.clone()])
        } else {
            HashSet::new()
        };
    }
    let max_size = if expected_size != 0 {
        (expected_size as f64 * DISK_SCAN_MAX_SIZE_SHARE) as i64
    } else {
        0
    };

    let mut best: Option<PathBuf> = None;
    let mut best_mtime = 0.0_f64;
    for root in roots {
        if !root.exists() {
            continue;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        walk_files(root, &mut files);
        for candidate in files {
            let name = candidate
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let matches_ext = exts.iter().any(|ext| {
                let pattern = if ext.starts_with('.') {
                    ext.clone()
                } else {
                    format!(".{ext}")
                };
                name.ends_with(&pattern)
            });
            if !matches_ext {
                continue;
            }
            if !words(&name).contains(&title) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let size = meta.len() as i64;
            if size < min_size || (max_size != 0 && size > max_size) {
                continue;
            }
            if skip.is_some_and(|check| check(&candidate)) {
                continue;
            }
            let mtime = modified_seconds(&meta);
            if mtime >= best_mtime {
                best = Some(candidate.clone());
                best_mtime = mtime;
            }
        }
    }
    best
}

/// `_resolve_downloaded_file`.
pub fn resolve_downloaded_file(
    roots: &[PathBuf],
    song: &Value,
    soulseek_filename: &str,
    username: &str,
    expected_size: i64,
    skip: Option<&(dyn Fn(&Path) -> bool + Send + Sync)>,
) -> Option<PathBuf> {
    find_on_disk_for_song(
        roots,
        song,
        soulseek_filename,
        username,
        expected_size,
        None,
        true,
        skip,
    )
}

/// `_finalize_slskd_path`: return the original transfer; the Downloader owns
/// import and cleanup.
pub fn finalize_slskd_path(found: PathBuf) -> PathBuf {
    found
}

// ── Why slskd didn't deliver ───────────────────────────────────────────

/// `take_miss`'s record: why the last download on this thread found nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Miss {
    pub reason: &'static str,
    pub detail: String,
}

/// The position of `reason` in [`MISS_REASONS`]; later got further along.
fn miss_index(reason: &str) -> usize {
    MISS_REASONS
        .iter()
        .position(|candidate| *candidate == reason)
        .unwrap_or(MISS_REASONS.len())
}

/// `_missed`: remember why slskd found nothing, unless an earlier query of the
/// same download already got further.
fn missed(slot: &mut Option<Miss>, reason: &'static str, detail: impl Into<String>) {
    let further = slot
        .as_ref()
        .is_none_or(|current| miss_index(reason) >= miss_index(current.reason));
    if further {
        *slot = Some(Miss {
            reason,
            detail: detail.into().chars().take(200).collect(),
        });
    }
}

/// `take_miss`: the miss once, clearing it.
pub fn take_miss(slot: &mut Option<Miss>) -> Option<Miss> {
    slot.take()
}

// ── Holding one of slskd's parallel slots ──────────────────────────────

/// A held slskd slot permit; released when dropped.
pub struct DownloadSlot {
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// Hold one of slskd's slots. *cancel* raising ends the wait for it.
async fn hold_slot(slots: Arc<Semaphore>, cancel: CancelCheck<'_>) -> Result<DownloadSlot> {
    if cancel.is_none() {
        let permit = slots
            .acquire_owned()
            .await
            .map_err(|_| SourceError::Message("slskd slot semaphore closed".to_string()))?;
        return Ok(DownloadSlot { _permit: permit });
    }
    loop {
        match tokio::time::timeout(
            Duration::from_secs_f64(SLOT_CHECK_SECONDS),
            slots.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => return Ok(DownloadSlot { _permit: permit }),
            Ok(Err(_)) => {
                return Err(SourceError::Message(
                    "slskd slot semaphore closed".to_string(),
                ));
            }
            Err(_) => {
                if let Some(check) = cancel {
                    check()?;
                }
            }
        }
    }
}

/// `_download_slot`: hold one of slskd's parallel download slots.
async fn download_slot(settings: &Value, cancel: CancelCheck<'_>) -> Result<DownloadSlot> {
    hold_slot(slskd_semaphore(settings, false), cancel).await
}

/// `maintenance_slot`: hold one of slskd's slots for a maintenance search or
/// download (the Low-bitrate report, the YouTube upgrade). With "Slots for
/// maintenance" or "Focus on it" it waits only for those slots, never for the
/// ones normal downloads hold. *cancel* raising ends the wait for it.
pub async fn maintenance_slot(settings: &Value, cancel: CancelCheck<'_>) -> Result<DownloadSlot> {
    hold_slot(slskd_semaphore(settings, true), cancel).await
}

// ── The pool of one song's qualified rows ──────────────────────────────

/// `SlskdPool`: every qualified search row of one song, kept across the steps
/// of the quality ladder. `slow_peers` are peers that kept this song queued or
/// stalled earlier; later steps skip them. `tried` holds the files (user, file
/// name) already tried for this song.
#[derive(Debug, Default, Clone)]
pub struct SlskdPool {
    pub rows: Vec<Value>,
    pub slow_peers: HashSet<String>,
    pub tried: HashSet<(String, String)>,
    keys: HashSet<(String, String)>,
}

impl SlskdPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// `add`: add *rows*, skipping any already in (same user and file).
    pub fn add(&mut self, rows: Vec<Value>) {
        for row in rows {
            let key = (or_empty(row.get("username")), or_empty(row.get("filename")));
            if self.keys.insert(key) {
                self.rows.push(row);
            }
        }
    }

    /// `usable`: *rows* without files already tried and without slow peers.
    pub fn usable(&self, rows: Vec<Value>) -> Vec<Value> {
        rows.into_iter()
            .filter(|row| {
                let username = or_empty(row.get("username"));
                let filename = or_empty(row.get("filename"));
                !self.tried.contains(&(username.clone(), filename))
                    && !self.slow_peers.contains(&username)
            })
            .collect()
    }

    /// `candidates`: files of *step* still worth trying, in ladder order.
    pub fn candidates(&self, ladder: &Ladder, step: Step, avoid: &HashSet<String>) -> Vec<Value> {
        let ordered: Vec<Value> = order_for_step(&self.rows, ladder, step, avoid)
            .into_iter()
            .cloned()
            .collect();
        self.usable(ordered)
    }
}

/// `_qualified_rows`: the ranked files of one search's answers and those that
/// match well enough (`match_score` >= *min_score*). Both are empty when
/// nothing matched; the reason is remembered with [`missed`].
fn qualified_rows(
    slot: &mut Option<Miss>,
    song: &Value,
    query: &str,
    raw_responses: &[Value],
    settings: &Value,
    min_score: i64,
) -> (Vec<Value>, Vec<Value>) {
    let responses = filter_slskd_responses(raw_responses);
    let busy = busy_responses(raw_responses);
    if responses.is_empty() && busy.is_empty() {
        let detail = if raw_responses.is_empty() {
            "nobody had it".to_string()
        } else {
            format!(
                "{} users answered, none with a free slot and an unlocked file",
                raw_responses.len()
            )
        };
        missed(slot, "no_results", detail);
        return (Vec::new(), Vec::new());
    }

    let mut ranked = rank_slskd_candidates(song, &responses, Some(settings), false, false);
    if ranked.is_empty() && !busy.is_empty() {
        ranked = rank_slskd_candidates(song, &busy, Some(settings), false, true);
        if !ranked.is_empty() {
            info!(
                "slskd: only busy peers have {:?}; queueing",
                or_empty(song.get("name"))
            );
        }
    }
    if ranked.is_empty() {
        ranked = rank_slskd_candidates(song, &responses, Some(settings), true, false);
        if !ranked.is_empty() {
            info!(
                "slskd: using extended-mix last resort for query={:?} title={:?}",
                truncate(query, 120),
                or_empty(song.get("name"))
            );
        }
    }
    if ranked.is_empty() {
        info!(
            "slskd: no matching audio for query={:?} title={:?} responses={}",
            truncate(query, 120),
            or_empty(song.get("name")),
            responses.len()
        );
        missed(
            slot,
            "no_match",
            format!("{} users answered", raw_responses.len()),
        );
        return (Vec::new(), Vec::new());
    }

    let qualified: Vec<Value> = ranked
        .iter()
        .filter(|row| to_int(row.get("match_score")) >= min_score)
        .cloned()
        .collect();
    if qualified.is_empty() {
        let top = &ranked[0];
        let top_file = file_basename(&or_empty(top.get("filename")));
        info!(
            "slskd: low confidence for query={:?} title={:?} top_score={} top_file={:?} min_score={}",
            truncate(query, 120),
            or_empty(song.get("name")),
            to_int(top.get("match_score")),
            truncate(&top_file, 120),
            min_score
        );
        missed(
            slot,
            "low_confidence",
            format!(
                "best match {}, needs {}: {}",
                to_int(top.get("match_score")),
                min_score,
                top_file
            ),
        );
    }
    (ranked, qualified)
}

/// A string cut to `limit` characters, standing in for a `[:limit]` slice.
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// `_plain_query`: one query without accents or punctuation that *queries*
/// lacks, as a one-item list (empty when every such spelling is already there).
fn plain_query(queries: &[String]) -> Vec<String> {
    let seen: HashSet<String> = queries.iter().map(|query| query.to_lowercase()).collect();
    for query in queries {
        let plain = soulseek_words(&fold_accents(query), false);
        if !plain.is_empty() && !seen.contains(&plain.to_lowercase()) {
            return vec![plain];
        }
    }
    Vec::new()
}

// ── Files that may not be wanted, and files safe to delete ─────────────

/// `_opus_in_ogg_unwanted`: whether *path* is an `.ogg` that holds Opus audio
/// while Opus is avoided or not one of the ladder's formats. The original's
/// audio probe is replaced by the Ogg identification header's `OpusHead` magic
/// (the full probe belongs to the tagging step, `RG-STEP-06`).
fn opus_in_ogg_unwanted(path: &Path, ladder: &Ladder, avoid: &HashSet<String>) -> bool {
    let suffix = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if !OGG_EXTENSIONS.contains(&suffix.as_str()) {
        return false;
    }
    if !avoid.contains("opus") && ladder.formats.iter().any(|format| format == "opus") {
        return false;
    }
    ogg_holds_opus(path)
}

/// Whether the head of *path* carries the Opus identification header.
fn ogg_holds_opus(path: &Path) -> bool {
    use std::io::Read;

    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0_u8; 128];
    let Ok(read) = file.read(&mut head) else {
        return false;
    };
    head[..read].windows(8).any(|window| window == b"OpusHead")
}

/// `_safe_to_delete`: whether *path* is surely this transfer's own file:
/// outside the *library* folder and written since *queued_at* (`time.time()`).
fn safe_to_delete(path: &Path, library: &Path, queued_at: f64) -> bool {
    let (Ok(resolved), Ok(library)) = (path.canonicalize(), library.canonicalize()) else {
        return false;
    };
    if resolved.starts_with(&library) {
        return false;
    }
    match std::fs::metadata(path) {
        Ok(meta) => modified_seconds(&meta) >= queued_at - MTIME_SLACK_SECONDS,
        Err(_) => false,
    }
}

/// `_ladder_miss`: remember that slskd only found files below the ticked bands.
fn ladder_miss(
    slot: &mut Option<Miss>,
    pool: &SlskdPool,
    ladder: &Ladder,
    avoid: &HashSet<String>,
) {
    let detail = match best_band_seen(&pool.rows, ladder, avoid) {
        Some(band) => {
            let name = band.as_str();
            let mut chars = name.chars();
            let capitalized = match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            };
            format!("found only {capitalized}")
        }
        None => format!(
            "{} matching files, none passed the format and bitrate rules",
            pool.rows.len()
        ),
    };
    missed(slot, "quality_filtered", detail);
}

// ── The slskd HTTP client ──────────────────────────────────────────────

/// The safe set of `urllib.parse.quote`'s default (``/`` is not put in a
/// user name or a transfer id, so it is left encoded here).
const QUOTE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// `quote`: percent-encode one path segment.
fn quote(text: &str) -> String {
    utf8_percent_encode(text, QUOTE_SET).to_string()
}

/// `time.time()`: wall-clock seconds since the Unix epoch.
fn now_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// A little-used, insertion-ordered cache of `/transfers/downloads` answers,
/// keyed like the original's ``(base_url, api_key)`` (the original hashes the
/// key with SHA-256; the raw key keeps the crypto dependency out of this crate).
type TransfersCache = TokioMutex<Vec<((String, String), (f64, Vec<Value>))>>;
static TRANSFERS_CACHE: LazyLock<TransfersCache> = LazyLock::new(|| TokioMutex::new(Vec::new()));

fn transfers_cache_key(base_url: &str, api_key: &str) -> (String, String) {
    (base_url.to_string(), api_key.to_string())
}

/// Drop the cached snapshot of one endpoint's credentials.
async fn transfers_cache_remove(base_url: &str, api_key: &str) {
    let key = transfers_cache_key(base_url, api_key);
    let mut cache = TRANSFERS_CACHE.lock().await;
    cache.retain(|(candidate, _)| *candidate != key);
}

/// `SlskdClient`: slskd's HTTP API, from searching to transfer bookkeeping.
pub struct SlskdClient {
    pub base_url: String,
    api_key: String,
    timeout: i64,
    pub search_retries: i64,
    search_poll_seconds: i64,
    pub download_attempts: i64,
    /// Set by [`SlskdClient::wait_search_complete`]: the last search finished
    /// with no free files (rather than timing out).
    pub last_search_empty: bool,
    http: HttpClient,
}

impl SlskdClient {
    /// Build the client from one song's slskd settings.
    pub fn new(settings: &Value) -> Self {
        let base_url = or_empty(settings.get("base_url"))
            .trim()
            .trim_end_matches('/')
            .to_string();
        let api_key = or_empty(settings.get("api_key")).trim().to_string();
        let timeout = py_int(settings.get("timeout_seconds").unwrap_or(&Value::Null)).unwrap_or(20);
        let search_retries =
            py_int(settings.get("search_retries").unwrap_or(&Value::Null)).unwrap_or(5);
        let search_poll_seconds =
            py_int(settings.get("search_poll_seconds").unwrap_or(&Value::Null)).unwrap_or(15);
        let download_attempts =
            py_int(settings.get("download_attempts").unwrap_or(&Value::Null)).unwrap_or(5);
        Self {
            base_url,
            api_key,
            timeout,
            search_retries,
            search_poll_seconds,
            download_attempts,
            last_search_empty: false,
            http: HttpClient::new(),
        }
    }

    /// `configured`: whether slskd's base URL and API key are both set.
    pub fn configured(&self) -> bool {
        !self.base_url.is_empty() && !self.api_key.is_empty()
    }

    /// `can_connect`: whether any one of slskd's cheap endpoints answers.
    pub async fn can_connect(&self) -> bool {
        for endpoint in [
            "/api/v0/application",
            "/api/v0/options",
            "/api/v0/transfers/downloads",
        ] {
            if self.request(Method::GET, endpoint, None).await.is_ok() {
                return true;
            }
        }
        false
    }

    /// `server_state`: slskd's link to the Soulseek server, or `None`.
    pub async fn server_state(&self) -> Option<Value> {
        let data = self
            .request(Method::GET, "/api/v0/application", None)
            .await
            .ok()?;
        let server = data.get("server")?;
        if server.is_object() {
            Some(server.clone())
        } else {
            None
        }
    }

    /// `logged_in`: whether slskd is logged in to Soulseek; `None` when it
    /// can't be told (an older slskd, or slskd unreachable).
    pub async fn logged_in(&self) -> Option<bool> {
        let server = self.server_state().await?;
        let flag = server.get("isLoggedIn")?;
        Some(flag == &Value::Bool(true))
    }

    /// `_request`: one slskd call, `{}` when the answer has no body.
    async fn request(
        &self,
        method: Method,
        path: &str,
        json_body: Option<&Value>,
    ) -> Result<Value> {
        let url = format!("{}{}", self.base_url, path);
        let mut builder = self
            .http
            .raw()
            .request(method, &url)
            .timeout(Duration::from_secs(self.timeout.max(0) as u64));
        if !self.api_key.is_empty() {
            builder = builder.header("X-API-Key", self.api_key.clone());
        }
        if let Some(body) = json_body {
            builder = builder.json(body);
        }
        let response = builder
            .send()
            .await
            .map_err(|source| SourceError::http(&url, source))?;
        let response = response
            .error_for_status()
            .map_err(|source| SourceError::http(&url, source))?;
        let bytes = response
            .bytes()
            .await
            .map_err(|source| SourceError::http(&url, source))?;
        if bytes.is_empty() {
            return Ok(Value::Object(Map::new()));
        }
        serde_json::from_slice(&bytes)
            .map_err(|source| SourceError::shape("slskd", source.to_string()))
    }

    /// `start_search`: start a search for *query*; its id, or `None`. A
    /// *harder* search runs longer and accepts more answers.
    pub async fn start_search(&self, query: &str, harder: bool) -> Option<String> {
        let mut body = Map::new();
        body.insert("searchText".to_string(), Value::String(query.to_string()));
        body.insert("filterResponses".to_string(), Value::Bool(true));
        body.insert("minimumResponseFileCount".to_string(), Value::from(1));
        body.insert("minimumPeerUploadSpeed".to_string(), Value::from(1));
        if harder {
            body.insert(
                "searchTimeout".to_string(),
                Value::from(HARDER_SEARCH_TIMEOUT_MS),
            );
            body.insert(
                "responseLimit".to_string(),
                Value::from(HARDER_SEARCH_RESPONSE_LIMIT),
            );
        }
        let data = match self
            .request(Method::POST, "/api/v0/searches", Some(&Value::Object(body)))
            .await
        {
            Ok(data) => data,
            Err(err) => {
                info!(
                    "slskd: search POST failed q={:?} err={}",
                    truncate(query, 120),
                    err
                );
                return None;
            }
        };
        for key in ["id", "searchId"] {
            let text = match data.get(key) {
                Some(Value::String(text)) => text.trim().to_string(),
                Some(Value::Number(number)) => number.to_string(),
                _ => continue,
            };
            if !text.is_empty() {
                return Some(text);
            }
        }
        None
    }

    /// `wait_search_complete`: whether the search finished with free files.
    /// False also on a timeout or error; [`SlskdClient::last_search_empty`]
    /// then tells the two apart.
    #[allow(clippy::too_many_arguments)]
    pub async fn wait_search_complete(
        &mut self,
        search_id: &str,
        label: &str,
        on_poll: Option<&(dyn Fn(f64) + Send + Sync)>,
        deadline: Option<f64>,
        cancel: CancelCheck<'_>,
        poll_seconds: Option<i64>,
        retries: Option<i64>,
    ) -> Result<bool> {
        self.last_search_empty = false;
        let max_attempts = retries.unwrap_or(self.search_retries).max(1);
        for attempt in 0..max_attempts {
            if let Some(check) = cancel {
                check()?;
            }
            if let Some(deadline) = deadline
                && past_deadline(deadline)
            {
                return Ok(false);
            }
            if let Some(on_poll) = on_poll {
                on_poll(5.0 + (attempt as f64 / max_attempts as f64) * 30.0);
            }
            let status = match self
                .request(Method::GET, &format!("/api/v0/searches/{search_id}"), None)
                .await
            {
                Ok(status) => status,
                Err(err) => {
                    info!("slskd: search status failed id={} err={}", search_id, err);
                    return Ok(false);
                }
            };
            if !status.is_object() {
                return Ok(false);
            }
            let file_count = to_int(status.get("fileCount"));
            let locked = to_int(status.get("lockedFileCount"));
            if status.get("isComplete").map(truthy).unwrap_or(false) {
                if file_count > 0 && file_count != locked {
                    return Ok(true);
                }
                info!(
                    "slskd: search complete but no free files label={:?} fileCount={} locked={}",
                    truncate(label, 120),
                    file_count,
                    locked
                );
                self.last_search_empty = true;
                return Ok(false);
            }
            if attempt + 1 < max_attempts {
                let mut pause = poll_seconds.unwrap_or(self.search_poll_seconds).max(1) as f64;
                if let Some(deadline) = deadline {
                    pause = pause.min(0.0_f64.max(deadline - monotonic()));
                }
                poll_sleep(pause, cancel).await?;
            }
        }
        info!(
            "slskd: search timed out label={:?} retries={}",
            truncate(label, 120),
            max_attempts
        );
        Ok(false)
    }

    /// `search_responses`: one search's answering users' files.
    pub async fn search_responses(&self, search_id: &str) -> Vec<Value> {
        let data = match self
            .request(
                Method::GET,
                &format!("/api/v0/searches/{search_id}/responses"),
                None,
            )
            .await
        {
            Ok(data) => data,
            Err(_) => return Vec::new(),
        };
        match data {
            Value::Array(items) => items.into_iter().filter(|item| item.is_object()).collect(),
            _ => Vec::new(),
        }
    }

    /// `delete_search`: forget a search slskd no longer needs.
    pub async fn delete_search(&self, search_id: &str) {
        if search_id.is_empty() {
            return;
        }
        let _ = self
            .request(
                Method::DELETE,
                &format!("/api/v0/searches/{search_id}"),
                None,
            )
            .await;
    }

    /// `enqueue_download`: ask slskd to fetch one search row.
    pub async fn enqueue_download(&self, row: &Value) -> bool {
        let username = first_str(&[row.get("username"), row.get("userName"), row.get("user")]);
        let filename = first_str(&[
            row.get("filename"),
            row.get("fileName"),
            row.get("path"),
            row.get("fullPath"),
        ]);
        if username.is_empty() || filename.is_empty() {
            return false;
        }
        let size = row
            .get("size")
            .filter(|value| truthy(value))
            .and_then(py_int)
            .unwrap_or(0)
            .max(0);
        let endpoint = format!("/api/v0/transfers/downloads/{}", quote(&username));
        let mut item = Map::new();
        item.insert("filename".to_string(), Value::String(filename.clone()));
        item.insert("size".to_string(), Value::from(size));
        let body = Value::Array(vec![Value::Object(item)]);
        match self.request(Method::POST, &endpoint, Some(&body)).await {
            Ok(_) => {
                transfers_cache_remove(&self.base_url, &self.api_key).await;
                true
            }
            Err(err) => {
                info!(
                    "slskd: enqueue failed user={:?} file={:?} err={}",
                    username,
                    truncate(&filename, 120),
                    err
                );
                false
            }
        }
    }

    /// `cancel_download`: cancel a download Downtify gave up on.
    pub async fn cancel_download(&self, username: &str, transfer_id: &str) -> bool {
        if username.is_empty() || transfer_id.is_empty() {
            return false;
        }
        let endpoint = format!(
            "/api/v0/transfers/downloads/{}/{}",
            quote(username),
            quote(transfer_id)
        );
        match self.request(Method::DELETE, &endpoint, None).await {
            Ok(_) => {
                transfers_cache_remove(&self.base_url, &self.api_key).await;
                true
            }
            Err(err) => {
                info!(
                    "slskd: cancel failed user={:?} id={} err={}",
                    username, transfer_id, err
                );
                false
            }
        }
    }

    /// `list_download_transfers`: slskd's transfer list, briefly cached.
    pub async fn list_download_transfers(&self) -> Vec<Value> {
        let ttl = poll_env("DOWNTIFY_TRANSFERS_TTL", 3, 0, 60);
        if ttl == 0 {
            return self.fetch_download_transfers().await.unwrap_or_default();
        }
        let key = transfers_cache_key(&self.base_url, &self.api_key);
        let mut cache = TRANSFERS_CACHE.lock().await;
        let hit = cache.iter().position(|(candidate, (at, _))| {
            let age = monotonic() - *at;
            *candidate == key && age >= 0.0 && age < ttl as f64
        });
        if let Some(position) = hit {
            let entry = cache.remove(position);
            let data = entry.1.1.clone();
            cache.push(entry);
            return data;
        }
        let data = match self.fetch_download_transfers().await {
            Some(data) => data,
            None => return Vec::new(),
        };
        if let Some(position) = cache.iter().position(|(candidate, _)| *candidate == key) {
            cache.remove(position);
        }
        cache.push((key, (monotonic(), data.clone())));
        while cache.len() > TRANSFERS_CACHE_LIMIT {
            cache.remove(0);
        }
        data
    }

    /// `_fetch_download_transfers`.
    async fn fetch_download_transfers(&self) -> Option<Vec<Value>> {
        let data = self
            .request(Method::GET, "/api/v0/transfers/downloads", None)
            .await
            .ok()?;
        match data {
            Value::Array(items) => {
                Some(items.into_iter().filter(|item| item.is_object()).collect())
            }
            _ => Some(Vec::new()),
        }
    }

    /// `find_transfer`: one transfer file, by peer then by name alone.
    pub async fn find_transfer(&self, username: &str, filename: &str) -> Option<Value> {
        let transfers = self.list_download_transfers().await;
        for peer_filter in [username, ""] {
            for peer in &transfers {
                if !peer_filter.is_empty() && or_empty(peer.get("username")) != peer_filter {
                    continue;
                }
                let Some(Value::Array(directories)) = peer.get("directories") else {
                    continue;
                };
                for directory in directories {
                    if !directory.is_object() {
                        continue;
                    }
                    let Some(Value::Array(files)) = directory.get("files") else {
                        continue;
                    };
                    for file_row in files {
                        if !file_row.is_object() {
                            continue;
                        }
                        let name = first_str(&[file_row.get("filename"), file_row.get("fileName")]);
                        if paths_match(&name, filename) {
                            return Some(file_row.clone());
                        }
                    }
                }
            }
        }
        None
    }

    /// `remote_download_directories`: slskd's own download/incomplete dirs.
    pub async fn remote_download_directories(&self) -> Vec<String> {
        for endpoint in ["/api/v0/options", "/api/v0/application"] {
            let data = match self.request(Method::GET, endpoint, None).await {
                Ok(data) => data,
                Err(_) => continue,
            };
            let paths = extract_directory_paths(&data);
            if !paths.is_empty() {
                return paths;
            }
        }
        Vec::new()
    }
}

/// `_flatten_slskd_responses`: every answering file as a row, each tagged with
/// its peer's user name.
fn flatten_slskd_responses(data: &Value) -> Vec<Value> {
    let Value::Array(responses) = data else {
        return Vec::new();
    };
    let mut rows: Vec<Value> = Vec::new();
    for response in responses {
        let Some(response) = response.as_object() else {
            continue;
        };
        let username = first_str(&[
            response.get("username"),
            response.get("userName"),
            response.get("user"),
        ]);
        let Some(Value::Array(files)) = response.get("files") else {
            continue;
        };
        for file_row in files {
            let Some(file_row) = file_row.as_object() else {
                continue;
            };
            let filename = first_str(&[
                file_row.get("filename"),
                file_row.get("fileName"),
                file_row.get("path"),
            ]);
            if filename.is_empty() {
                continue;
            }
            let mut merged = file_row.clone();
            merged.insert("username".to_string(), Value::String(username.clone()));
            rows.push(Value::Object(merged));
        }
    }
    rows
}

// ── Waiting for one transfer, and the walk over a song's candidates ────

/// An integer setting read the way the original's `X or default` does:
/// absent or falsy keeps the default.
fn setting_pos_int(settings: &Value, key: &str, default: i64) -> i64 {
    settings
        .get(key)
        .filter(|value| truthy(value))
        .and_then(py_int)
        .unwrap_or(default)
}

/// One setting among *keys* whose value is truthy, as text.
fn first_truthy(settings: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = settings.get(*key)
            && truthy(value)
        {
            return Some(or_empty(Some(value)));
        }
    }
    None
}

/// The result of [`wait_for_slskd_file`]: the file when it arrived complete,
/// and whether the peer kept it queued or stalled (a slow peer).
pub struct WaitOutcome {
    pub found: Option<PathBuf>,
    pub slow_peer: bool,
}

/// The original's `report`: a progress callback with the `slskd · ` prefix
/// unless the message already names slskd.
fn slskd_report(progress: Option<ProgressCallback<'_>>, pct: f64, message: &str) {
    let Some(callback) = progress else {
        return;
    };
    let text = if message.to_lowercase().starts_with("slskd") {
        message.to_string()
    } else {
        format!("slskd · {message}")
    };
    callback(pct, &text, "slskd");
}

/// `roots()`: the folders a transfer's file may land in, resolved once.
async fn slskd_roots(
    client: &SlskdClient,
    settings: &Value,
    source_dir: &Path,
    output_dir: &Path,
    cache: &mut Vec<PathBuf>,
) {
    if !cache.is_empty() {
        return;
    }
    let remote = client.remote_download_directories().await;
    let mut found = search_roots(settings, &remote);
    let key = |path: &Path| -> String {
        path.canonicalize()
            .map(|resolved| resolved.to_string_lossy().to_string())
            .unwrap_or_else(|_| path.to_string_lossy().to_string())
    };
    let keys: HashSet<String> = found.iter().map(|path| key(path)).collect();
    if !keys.contains(&key(source_dir)) {
        found.insert(0, source_dir.to_path_buf());
    }
    if !keys.contains(&key(output_dir)) {
        found.push(output_dir.to_path_buf());
    }
    cache.extend(found);
}

/// `_wait_for_slskd_file`: wait for slskd to finish, then return the file path
/// on disk (if found). A slow peer is reported through the outcome instead of
/// a callback (the original's `on_slow_peer`). A file *skip* says yes to is
/// never taken for it (slskd's search roots can include the library).
#[allow(clippy::too_many_arguments)]
pub async fn wait_for_slskd_file(
    client: &SlskdClient,
    song: &Value,
    username: &str,
    filename: &str,
    settings: &Value,
    roots: &[PathBuf],
    expected_size: i64,
    progress: Option<ProgressCallback<'_>>,
    deadline: Option<f64>,
    cancel: CancelCheck<'_>,
    skip: Option<&(dyn Fn(&Path) -> bool + Send + Sync)>,
) -> Result<WaitOutcome> {
    let mut poll = PollSchedule::new(settings);
    let queued_timeout = int_setting(
        settings,
        "queued_timeout_seconds",
        DEFAULT_QUEUED_TIMEOUT_SECONDS,
        15,
        3600,
    );
    let mut last_bytes: i64 = -1;
    let mut last_progress = poll.started;
    let mut last_reported_pct = -1.0_f64;
    let mut expected_size = expected_size;

    for attempt in 0..poll.attempts {
        if let Some(check) = cancel {
            check()?;
        }
        if let Some(deadline) = deadline
            && past_deadline(deadline)
        {
            info!(
                "slskd: download timeout while waiting for file title={:?} user={:?} file={:?}",
                or_empty(song.get("name")),
                username,
                truncate(&file_basename(filename), 120)
            );
            return Ok(WaitOutcome {
                found: None,
                slow_peer: false,
            });
        }
        if attempt > 0 && poll.remaining_sleep <= 0.0 {
            break;
        }
        let transfer = client.find_transfer(username, filename).await;
        let found = find_on_disk_for_song(
            roots,
            song,
            filename,
            username,
            expected_size,
            None,
            poll.should_scan(attempt, transfer.as_ref()),
            skip,
        );
        let mut on_disk_bytes: i64 = 0;
        if let Some(path) = &found {
            on_disk_bytes = std::fs::metadata(path)
                .map(|meta| meta.len() as i64)
                .unwrap_or(0);
            if disk_complete(path, expected_size) {
                if let Some(callback) = progress {
                    callback(92.0, "slskd · downloading", "slskd");
                }
                return Ok(WaitOutcome {
                    found: Some(path.clone()),
                    slow_peer: false,
                });
            }
        }

        if let Some(transfer) = &transfer {
            expected_size = expected_size
                .max(py_int(transfer.get("size").unwrap_or(&Value::Null)).unwrap_or(0));
            if transfer_failed(transfer) {
                return Ok(WaitOutcome {
                    found: None,
                    slow_peer: false,
                });
            }
            let transferred = to_int(transfer.get("bytesTransferred"));
            if transferred > last_bytes {
                last_bytes = transferred;
                last_progress = monotonic();
            } else if monotonic() - last_progress > queued_timeout as f64 {
                info!(
                    "slskd: stalled (no progress) title={:?} user={:?} bytes={} state={:?}",
                    or_empty(song.get("name")),
                    username,
                    transferred,
                    or_empty(transfer.get("state"))
                );
                return Ok(WaitOutcome {
                    found: None,
                    slow_peer: true,
                });
            }
        } else if monotonic() - poll.started > queued_timeout as f64 {
            info!(
                "slskd: queued timeout (transfer not started) title={:?} user={:?} file={:?}",
                or_empty(song.get("name")),
                username,
                truncate(&file_basename(filename), 120)
            );
            return Ok(WaitOutcome {
                found: None,
                slow_peer: true,
            });
        }

        if let Some(callback) = progress {
            let (pct, message) = slskd_transfer_progress_pct(
                transfer.as_ref(),
                on_disk_bytes,
                expected_size,
                attempt,
            );
            if pct > last_reported_pct || attempt == 0 {
                last_reported_pct = pct;
                callback(pct, &message, "slskd");
            }
        }

        poll.sleep(
            transfer.as_ref(),
            last_progress,
            queued_timeout,
            deadline,
            cancel,
        )
        .await?;
    }

    Ok(WaitOutcome {
        found: find_on_disk_for_song(
            roots,
            song,
            filename,
            username,
            expected_size,
            None,
            true,
            skip,
        ),
        slow_peer: false,
    })
}

/// `_give_up_on`: a candidate didn't arrive — remember why, and cancel its
/// transfer if slskd is still waiting on it.
pub async fn give_up_on(client: &SlskdClient, username: &str, filename: &str) {
    let transfer = client.find_transfer(username, filename).await;
    let how = remember_failure(username, filename, transfer.as_ref(), None);
    if let Some(transfer) = &transfer {
        let state = or_empty(transfer.get("state"));
        if !state.contains("Completed") {
            client
                .cancel_download(username, &or_empty(transfer.get("id")))
                .await;
        }
    }
    info!(
        "slskd: remembered failure ({}) user={:?} file={:?} error={:?}",
        how,
        username,
        truncate(&file_basename(filename), 120),
        truncate(&transfer_error(transfer.as_ref()), 160)
    );
}

/// `try_files`: download the first of *files* that arrives complete and checks
/// out, within *deadline*; `None` (with the miss remembered) when none does.
#[allow(clippy::too_many_arguments)]
async fn slskd_try_files(
    client: &SlskdClient,
    song: &Value,
    settings: &Value,
    source_dir: &Path,
    output_dir: &Path,
    ladder: Option<&Ladder>,
    avoid: &HashSet<String>,
    progress: Option<ProgressCallback<'_>>,
    cancel: CancelCheck<'_>,
    roots: &mut Vec<PathBuf>,
    pool: &mut SlskdPool,
    files: Vec<Value>,
    deadline: f64,
    offered: &mut bool,
    slot: &mut Option<Miss>,
) -> Result<Option<PathBuf>> {
    *offered = *offered || !files.is_empty();
    let before = files.len();
    let files = order_by_past_failures(files, None);
    if files.len() < before {
        info!(
            "slskd: skipping {} file(s) that failed recently title={:?}",
            before - files.len(),
            or_empty(song.get("name"))
        );
    }
    let total = files.len();
    for (index, file_row) in files.iter().enumerate() {
        let attempt_idx = index + 1;
        if let Some(check) = cancel {
            check()?;
        }
        if past_deadline(deadline) {
            info!(
                "slskd: download timeout before trying candidate {} title={:?}",
                attempt_idx,
                or_empty(song.get("name"))
            );
            break;
        }

        let username = or_empty(file_row.get("username"));
        let filename = or_empty(file_row.get("filename"));
        pool.tried.insert((username.clone(), filename.clone()));
        let queued_at = now_seconds();
        if !client.enqueue_download(file_row).await {
            info!(
                "slskd: enqueue failed candidate={}/{} title={:?} user={:?} file={:?}",
                attempt_idx,
                total,
                or_empty(song.get("name")),
                username,
                truncate(&file_basename(&filename), 120)
            );
            continue;
        }

        let queued_size = py_int(file_row.get("size").unwrap_or(&Value::Null)).unwrap_or(0);
        slskd_report(progress, 36.0, &format!("queued ({attempt_idx}/{total})"));

        slskd_roots(client, settings, source_dir, output_dir, roots).await;
        let outcome = wait_for_slskd_file(
            client,
            song,
            &username,
            &filename,
            settings,
            roots,
            queued_size,
            progress,
            Some(deadline),
            cancel,
            None,
        )
        .await?;
        if outcome.slow_peer {
            pool.slow_peers.insert(username.clone());
        }
        let mut found = outcome.found;
        if found.is_none() {
            found = resolve_downloaded_file(roots, song, &filename, &username, queued_size, None);
        }

        if let Some(path) = &found
            && let Some(ladder) = ladder
            && opus_in_ogg_unwanted(path, ladder, avoid)
        {
            let delete = safe_to_delete(path, output_dir, queued_at);
            info!(
                "slskd: .ogg holds Opus audio, which is avoided; {} it and trying the next candidate file={:?}",
                if delete {
                    "deleting"
                } else {
                    "skipping (not deleting)"
                },
                truncate(&file_basename(&filename), 120)
            );
            missed(
                slot,
                "quality_filtered",
                format!("Opus inside .ogg: {}", file_basename(&filename)),
            );
            if delete {
                let _ = std::fs::remove_file(path);
            }
            found = None;
        }

        if let Some(path) = &found {
            // TODO(RG-STEP-06): verify the file's tags against Spotify
            // (`verify_downloaded_file_matches_spotify`), remember
            // `tag_mismatch` on a disagreement and try the next candidate.
            // The audio-tag reader lands with the tagging step, so the file
            // is accepted until then.
            let _ = path;
        }

        if let Some(path) = found {
            return Ok(Some(finalize_slskd_path(path)));
        }

        give_up_on(client, &username, &filename).await;
        info!(
            "slskd: candidate failed candidate={}/{} title={:?} user={:?} file={:?}",
            attempt_idx,
            total,
            or_empty(song.get("name")),
            username,
            truncate(&file_basename(&filename), 120)
        );
    }

    info!(
        "slskd: all candidates failed title={:?} tried={}",
        or_empty(song.get("name")),
        files.len()
    );
    if past_deadline(deadline) {
        missed(slot, "timeout", format!("{} files tried", files.len()));
    } else {
        missed(
            slot,
            "transfer_failed",
            format!("{} files tried: none arrived complete", files.len()),
        );
    }
    Ok(None)
}

/// `_search_harder`: more searches for a song the normal step found nothing
/// good for. Their files join *pool*.
#[allow(clippy::too_many_arguments)]
async fn slskd_search_harder(
    client: &mut SlskdClient,
    song: &Value,
    settings: &Value,
    ladder: &Ladder,
    avoid: &HashSet<String>,
    pool: &mut SlskdPool,
    queries: &[String],
    silent: &[String],
    label: &str,
    min_score: i64,
    deadline: f64,
    progress: Option<ProgressCallback<'_>>,
    cancel: CancelCheck<'_>,
    slot: &mut Option<Miss>,
) -> Result<()> {
    let retries = client.search_retries.max(1) * 2;
    let mut plans: Vec<String> = queries.iter().take(2).cloned().collect();
    for query in silent {
        if !plans.contains(query) {
            plans.push(query.clone());
        }
    }
    plans.extend(plain_query(queries));
    info!(
        "slskd: searching harder title={:?} searches={}",
        or_empty(song.get("name")),
        plans.len()
    );

    for query in plans {
        if let Some(check) = cancel {
            check()?;
        }
        if past_deadline(deadline) {
            info!(
                "slskd: search harder ran out of time title={:?}",
                or_empty(song.get("name"))
            );
            missed(slot, "search_timeout", String::new());
            return Ok(());
        }
        slskd_report(progress, 8.0, "searching harder");
        let search_id = client.start_search(&query, true).await.unwrap_or_default();
        if search_id.is_empty() {
            missed(slot, "search_failed", String::new());
            continue;
        }
        let result: Result<()> = async {
            let on_poll = |pct: f64| slskd_report(progress, pct, "searching harder");
            if client
                .wait_search_complete(
                    &search_id,
                    label,
                    Some(&on_poll),
                    Some(deadline),
                    cancel,
                    None,
                    Some(retries),
                )
                .await?
            {
                let raw_responses = client.search_responses(&search_id).await;
                let (_, qualified) =
                    qualified_rows(slot, song, &query, &raw_responses, settings, min_score);
                pool.add(qualified);
            } else {
                missed(slot, "search_timeout", String::new());
            }
            Ok(())
        }
        .await;
        client.delete_search(&search_id).await;
        result?;
        if !pool.candidates(ladder, Step::Normal, avoid).is_empty() {
            return Ok(());
        }
    }
    Ok(())
}

/// `harder_steps`: search harder (when on), then the last-resort bands, with
/// their own time limit.
#[allow(clippy::too_many_arguments)]
async fn slskd_harder_steps(
    client: &mut SlskdClient,
    song: &Value,
    settings: &Value,
    source_dir: &Path,
    output_dir: &Path,
    ladder: &Ladder,
    avoid: &HashSet<String>,
    attempts: i64,
    progress: Option<ProgressCallback<'_>>,
    cancel: CancelCheck<'_>,
    roots: &mut Vec<PathBuf>,
    pool: &mut SlskdPool,
    files: Vec<Value>,
    queries: &[String],
    ran: &[String],
    responded: &HashSet<String>,
    label: &str,
    min_score: i64,
    offered: &mut bool,
    slot: &mut Option<Miss>,
) -> Result<Option<PathBuf>> {
    let budget = ladder.harder_timeout_seconds as f64;
    let deadline = monotonic() + budget;

    let left = pool.usable(files.clone());
    if !left.is_empty()
        && let Some(found) = slskd_try_files(
            client,
            song,
            settings,
            source_dir,
            output_dir,
            Some(ladder),
            avoid,
            progress,
            cancel,
            roots,
            pool,
            left,
            deadline,
            offered,
            slot,
        )
        .await?
    {
        return Ok(Some(found));
    }

    let mut files = files;
    if files.is_empty() && ladder.search_harder {
        let silent: Vec<String> = ran
            .iter()
            .filter(|query| !responded.contains(*query))
            .cloned()
            .collect();
        slskd_search_harder(
            client,
            song,
            settings,
            ladder,
            avoid,
            pool,
            queries,
            &silent,
            label,
            min_score,
            deadline - budget / 2.0,
            progress,
            cancel,
            slot,
        )
        .await?;
        files = pool
            .candidates(ladder, Step::Normal, avoid)
            .into_iter()
            .take(attempts.max(0) as usize)
            .collect();
        if !files.is_empty()
            && let Some(found) = slskd_try_files(
                client,
                song,
                settings,
                source_dir,
                output_dir,
                Some(ladder),
                avoid,
                progress,
                cancel,
                roots,
                pool,
                files.clone(),
                deadline,
                offered,
                slot,
            )
            .await?
        {
            return Ok(Some(found));
        }
    }

    let last_resort: Vec<Value> = pool
        .candidates(ladder, Step::LastResort, avoid)
        .into_iter()
        .take(attempts.max(0) as usize)
        .collect();
    if !last_resort.is_empty() {
        slskd_report(progress, 30.0, "trying lower quality");
        return slskd_try_files(
            client,
            song,
            settings,
            source_dir,
            output_dir,
            Some(ladder),
            avoid,
            progress,
            cancel,
            roots,
            pool,
            last_resort,
            deadline,
            offered,
            slot,
        )
        .await;
    }
    Ok(None)
}

/// `download_from_slskd`: download *song* from slskd.
///
/// With a quality ladder in the settings the main step walks the normal bands,
/// then searches harder (when on) and tries the last-resort bands, each step
/// with its own time limit; with `later_sources=false` (slskd is the last
/// source) it then also tries the backup bands. `Step::Backup` starts no
/// search: it tries the backup bands of *pool*, which a main step filled.
/// Without a ladder the old picker and its rules apply.
///
/// The original keeps the miss in a thread-local; here it is the caller's
/// *slot* (pass the same one across a song's steps).
#[allow(clippy::too_many_arguments)]
pub async fn download_from_slskd(
    song: &Value,
    settings: &Value,
    progress: Option<ProgressCallback<'_>>,
    step: Step,
    pool: Option<&mut SlskdPool>,
    later_sources: bool,
    slot: &mut Option<Miss>,
    cancel: CancelCheck<'_>,
) -> Result<Option<PathBuf>> {
    *slot = None;
    if let Some(check) = cancel {
        check()?;
    }
    if !settings.get("enabled").map(truthy).unwrap_or(false) {
        return Ok(None);
    }
    let ladder = match settings.get("ladder") {
        Some(value) if value.is_object() => normalize_ladder(value).ok(),
        _ => None,
    };
    if step == Step::Backup && (ladder.is_none() || pool.is_none()) {
        return Ok(None);
    }

    let mut client = SlskdClient::new(settings);
    if !client.configured() {
        info!(
            "slskd: missing configuration title={:?}",
            or_empty(song.get("name"))
        );
        missed(slot, "not_configured", String::new());
        return Ok(None);
    }
    if !client.can_connect().await {
        info!(
            "slskd: connectivity check failed base_url={:?}",
            client.base_url
        );
        missed(slot, "unreachable", String::new());
        return Ok(None);
    }
    let server = client.server_state().await;
    if let Some(server) = &server
        && server.get("isLoggedIn") == Some(&Value::Bool(false))
    {
        info!(
            "slskd: not logged in to the Soulseek network state={:?} title={:?}",
            or_empty(server.get("state")),
            or_empty(song.get("name"))
        );
        missed(slot, "offline", or_empty(server.get("state")));
        return Ok(None);
    }

    let output_dir = PathBuf::from(
        first_truthy(settings, &["output_dir", "download_dir"])
            .unwrap_or_else(|| "/downloads".to_string()),
    );
    let source_dir = PathBuf::from(
        first_truthy(settings, &["source_dir", "download_dir"])
            .unwrap_or_else(|| output_dir.to_string_lossy().to_string()),
    );

    let spotify_row = snapshot_spotify_metadata(song);
    let mut queries: Vec<String> = if step == Step::Backup {
        Vec::new()
    } else {
        slskd_search_queries(&spotify_row)
    };
    if step != Step::Backup && queries.is_empty() {
        missed(slot, "no_match", "no title or artist to search for");
        return Ok(None);
    }

    let label = format!(
        "{} - {}",
        or_empty(song.get("name")),
        strip_list(song.get("artists")).join(", ")
    );
    let attempts = setting_pos_int(settings, "download_attempts", 5);
    let avoid = extensions_of(&strip_list(settings.get("avoid_formats")));

    let mut owned_pool;
    let pool: &mut SlskdPool = match pool {
        Some(pool) => pool,
        None => {
            owned_pool = SlskdPool::new();
            &mut owned_pool
        }
    };
    let mut offered = false;
    let mut roots: Vec<PathBuf> = Vec::new();

    if step == Step::Backup {
        let ladder = ladder.as_ref().expect("the backup step needs a ladder");
        let _guard = download_slot(settings, cancel).await?;
        let deadline = monotonic() + ladder.backup_timeout_seconds as f64;
        let files: Vec<Value> = pool
            .candidates(ladder, Step::Backup, &avoid)
            .into_iter()
            .take(attempts.max(0) as usize)
            .collect();
        if files.is_empty() {
            if pool.rows.is_empty() {
                missed(slot, "no_results", "the earlier search found nothing");
            } else {
                ladder_miss(slot, pool, ladder, &avoid);
            }
            return Ok(None);
        }
        slskd_report(progress, 30.0, "trying lower quality");
        return slskd_try_files(
            &client,
            song,
            settings,
            &source_dir,
            &output_dir,
            Some(ladder),
            &avoid,
            progress,
            cancel,
            &mut roots,
            pool,
            files,
            deadline,
            &mut offered,
            slot,
        )
        .await;
    }

    slskd_report(progress, 2.0, "searching");

    let mut search_id = String::new();
    let _guard = download_slot(settings, cancel).await?;

    let result: Result<Option<PathBuf>> = async {
        let deadline = slskd_deadline(settings);
        let min_score = match_min_score(settings);
        let mut used_query = String::new();
        let mut candidates: Vec<Value> = Vec::new();
        let mut files: Vec<Value> = Vec::new();
        let mut ran: Vec<String> = Vec::new();
        let mut responded: HashSet<String> = HashSet::new();
        let mut answered = false;
        let mut loosened_from: Option<usize> = None;

        let mut index = 0;
        while index < queries.len() {
            if loosened_from.is_some_and(|from| index >= from) && answered {
                break;
            }
            if loosened_from.is_none() && index == queries.len() - 1 && !answered {
                loosened_from = Some(queries.len());
                let extra = blocked_phrase_queries(&spotify_row, &queries);
                queries.extend(extra);
            }
            let query = queries[index].clone();
            index += 1;

            if let Some(check) = cancel {
                check()?;
            }
            if past_deadline(deadline) {
                info!(
                    "slskd: download timeout during search title={:?}",
                    or_empty(song.get("name"))
                );
                if ladder.is_none() {
                    missed(slot, "search_timeout", String::new());
                    return Ok(None);
                }
                missed(slot, "search_timeout", String::new());
                break;
            }
            slskd_report(progress, 8.0, "searching");
            ran.push(query.clone());
            search_id = client.start_search(&query, false).await.unwrap_or_default();
            if search_id.is_empty() {
                missed(slot, "search_failed", String::new());
                continue;
            }
            let on_poll = |pct: f64| slskd_report(progress, pct, "searching");
            if !client
                .wait_search_complete(
                    &search_id,
                    &label,
                    Some(&on_poll),
                    Some(deadline),
                    cancel,
                    None,
                    None,
                )
                .await?
            {
                missed(slot, "search_timeout", String::new());
                client.delete_search(&search_id).await;
                search_id.clear();
                continue;
            }
            let raw_responses = client.search_responses(&search_id).await;
            if !raw_responses.is_empty() {
                answered = true;
                responded.insert(query.clone());
            }
            let (ranked, qualified) =
                qualified_rows(slot, song, &query, &raw_responses, settings, min_score);
            let qualified_len = qualified.len();
            if qualified.is_empty() {
                client.delete_search(&search_id).await;
                search_id.clear();
                continue;
            }

            let selected: Vec<Value> = match ladder.as_ref() {
                None => select_download_candidates(&qualified, settings),
                Some(ladder) => {
                    pool.add(qualified);
                    pool.candidates(ladder, Step::Normal, &avoid)
                        .into_iter()
                        .take(attempts.max(0) as usize)
                        .collect()
                }
            };
            if selected.is_empty() {
                match ladder.as_ref() {
                    Some(ladder) => ladder_miss(slot, pool, ladder, &avoid),
                    None => missed(
                        slot,
                        "quality_filtered",
                        format!(
                            "{qualified_len} matching files, none passed the format and bitrate rules"
                        ),
                    ),
                }
                info!(
                    "slskd: no files passed quality filters for query={:?} title={:?}",
                    truncate(&query, 120),
                    or_empty(song.get("name"))
                );
                client.delete_search(&search_id).await;
                search_id.clear();
                continue;
            }

            used_query = query.clone();
            candidates = ranked;
            files = selected;
            break;
        }

        if files.is_empty() {
            info!(
                "slskd: no matching audio files title={:?} queries={:?}",
                or_empty(song.get("name")),
                &queries[..queries.len().min(6)]
            );
            if ladder.is_none() {
                return Ok(None);
            }
        } else {
            let pick_row = &files[0];
            info!(
                "slskd: picked score={} reasons={} file={:?} user={:?} query={:?} ranked={} selected={} (download_attempts={})",
                to_int(pick_row.get("match_score")),
                strip_list(pick_row.get("match_reasons")).join(","),
                file_basename(&or_empty(pick_row.get("filename"))),
                or_empty(pick_row.get("username")),
                truncate(&used_query, 120),
                candidates.len(),
                files.len(),
                attempts
            );

            if past_deadline(deadline) {
                info!(
                    "slskd: download timeout before transfer title={:?}",
                    or_empty(song.get("name"))
                );
                missed(slot, "timeout", String::new());
                if ladder.is_none() {
                    return Ok(None);
                }
                offered = true;
            } else {
                let found = slskd_try_files(
                    &client,
                    song,
                    settings,
                    &source_dir,
                    &output_dir,
                    ladder.as_ref(),
                    &avoid,
                    progress,
                    cancel,
                    &mut roots,
                    pool,
                    files.clone(),
                    deadline,
                    &mut offered,
                    slot,
                )
                .await?;
                if found.is_some() || ladder.is_none() {
                    return Ok(found);
                }
            }
        }

        let ladder = ladder.as_ref().expect("the main step needs a ladder");
        if !steps(ladder).last_resort.is_empty() || ladder.search_harder {
            let found = slskd_harder_steps(
                &mut client,
                song,
                settings,
                &source_dir,
                &output_dir,
                ladder,
                &avoid,
                attempts,
                progress,
                cancel,
                &mut roots,
                pool,
                files.clone(),
                &queries,
                &ran,
                &responded,
                &label,
                min_score,
                &mut offered,
                slot,
            )
            .await?;
            if found.is_some() {
                return Ok(found);
            }
        }

        if !later_sources {
            let deadline = monotonic() + ladder.backup_timeout_seconds as f64;
            let backup: Vec<Value> = pool
                .candidates(ladder, Step::Backup, &avoid)
                .into_iter()
                .take(attempts.max(0) as usize)
                .collect();
            if !backup.is_empty() {
                slskd_report(progress, 30.0, "trying lower quality");
                let found = slskd_try_files(
                    &client,
                    song,
                    settings,
                    &source_dir,
                    &output_dir,
                    Some(ladder),
                    &avoid,
                    progress,
                    cancel,
                    &mut roots,
                    pool,
                    backup,
                    deadline,
                    &mut offered,
                    slot,
                )
                .await?;
                if found.is_some() {
                    return Ok(found);
                }
            }
        }

        if !offered && !pool.rows.is_empty() {
            ladder_miss(slot, pool, ladder, &avoid);
        }
        Ok(None)
    }
    .await;

    if !search_id.is_empty() {
        client.delete_search(&search_id).await;
    }
    result
}

// __SLSKD_APPEND_MARKER__

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality_ladder::default_ladder;
    use serde_json::json;

    #[test]
    fn quote_keeps_only_unreserved_characters() {
        assert_eq!(quote("a b"), "a%20b");
        assert_eq!(quote("a/b"), "a%2Fb");
        assert_eq!(quote("a-b_c.d~e"), "a-b_c.d~e");
    }

    #[test]
    fn truthy_matches_python_truthiness() {
        assert!(!truthy(&json!(null)));
        assert!(!truthy(&json!(false)));
        assert!(truthy(&json!(true)));
        assert!(!truthy(&json!(0)));
        assert!(truthy(&json!(1)));
        assert!(!truthy(&json!("")));
        assert!(truthy(&json!("x")));
        assert!(!truthy(&json!([])));
        assert!(!truthy(&json!({})));
        assert!(truthy(&json!([1])));
    }

    #[test]
    fn py_int_coerces_like_python_int() {
        assert_eq!(py_int(&json!(3.9)), Some(3));
        assert_eq!(py_int(&json!(-2)), Some(-2));
        assert_eq!(py_int(&json!("7")), Some(7));
        assert_eq!(py_int(&json!(" 12 ")), Some(12));
        assert_eq!(py_int(&json!("3.5")), None);
        assert_eq!(py_int(&json!(true)), Some(1));
        assert_eq!(py_int(&json!(false)), Some(0));
        assert_eq!(py_int(&json!(null)), None);
        assert_eq!(to_int(None), 0);
    }

    #[test]
    fn clamp_int_falls_back_and_clamps() {
        assert_eq!(clamp_int(Some(&json!(99)), 10, 0, 50), 50);
        assert_eq!(clamp_int(Some(&json!(-5)), 10, 0, 50), 0);
        assert_eq!(clamp_int(Some(&json!("x")), 10, 0, 50), 10);
    }

    #[test]
    fn folds_accents_and_plain_names() {
        assert_eq!(fold_accents("Tití Me Preguntó"), "Titi Me Pregunto");
        assert_eq!(plain_name("P!nk"), "Pink");
        assert_eq!(plain_name("AC/DC"), "ACDC");
        assert_eq!(plain_name("Jay-Z"), "Jay Z");
    }

    #[test]
    fn strip_and_core_titles_drop_credits_and_mix_suffixes() {
        assert_eq!(strip_mix_suffix("Song - Radio Mix"), "Song");
        assert_eq!(strip_mix_suffix("Song"), "Song");
        assert_eq!(core_title("Song (feat. X)"), "Song");
        assert_eq!(core_title("Song - Radio Mix"), "Song");
        assert_eq!(primary_title("Song - Radio Mix"), "Song");
        assert_eq!(alnum_only("Don't Stop"), "dontstop");
    }

    #[test]
    fn soulseek_words_join_or_space_apostrophes() {
        assert_eq!(soulseek_words("Don't Stop", false), "Don t Stop");
        assert_eq!(soulseek_words("Don't Stop", true), "Dont Stop");
    }

    #[test]
    fn artist_key_drops_a_leading_the() {
        assert_eq!(artist_key("The Beatles"), "beatles");
        assert_eq!(artist_key("The"), "the");
    }

    #[test]
    fn parse_duration_reads_ints_and_clock_text() {
        assert_eq!(parse_duration_seconds(Some(&json!(90))), 90);
        assert_eq!(parse_duration_seconds(Some(&json!("90"))), 90);
        assert_eq!(parse_duration_seconds(Some(&json!("3:45"))), 225);
        assert_eq!(parse_duration_seconds(Some(&json!("1:02:03"))), 3723);
        assert_eq!(parse_duration_seconds(Some(&json!("abc"))), 0);
        assert_eq!(parse_duration_seconds(None), 0);
    }

    #[test]
    fn song_duration_treats_huge_values_as_milliseconds() {
        assert_eq!(song_duration_seconds(&json!({"duration": 200})), 200);
        assert_eq!(
            song_duration_seconds(&json!({"duration": MAX_SONG_SECONDS + 1})),
            (MAX_SONG_SECONDS + 1) / 1000
        );
    }

    #[test]
    fn file_extension_normalizes_separators_and_case() {
        assert_eq!(file_extension("/a/b/Song.FLAC"), "flac");
        assert_eq!(file_extension("C:\\x\\Song.Mp3"), "mp3");
        assert_eq!(file_extension("noext"), "");
        assert_eq!(path_suffix("a/b/song.mp3"), ".mp3");
        assert_eq!(path_suffix("a/b/.hidden"), "");
    }

    #[test]
    fn parse_soulseek_path_splits_leaf_and_folder() {
        assert_eq!(
            parse_soulseek_path("Music\\Album\\Track.mp3"),
            ("Track.mp3".to_string(), "Album".to_string())
        );
        assert_eq!(
            parse_soulseek_path("Track.mp3"),
            ("Track.mp3".to_string(), String::new())
        );
    }

    #[test]
    fn paths_match_compares_leaf_names() {
        assert!(paths_match("a/b/x.mp3", "c/d/x.mp3"));
        assert!(paths_match("same.mp3", "same.mp3"));
        assert!(!paths_match("a/x.mp3", "a/y.mp3"));
        assert!(!paths_match("", "x.mp3"));
    }

    #[test]
    fn transfer_state_helpers_read_slskd_records() {
        assert!(transfer_failed(&json!({"state": "Completed, Errored"})));
        assert!(!transfer_failed(&json!({"state": "Completed, Succeeded"})));

        assert!(transfer_succeeded(
            &json!({"state": "Queued", "bytesRemaining": 0})
        ));
        assert!(transfer_succeeded(
            &json!({"state": "Completed, Succeeded"})
        ));
        assert!(transfer_succeeded(&json!({"percentComplete": 100})));
        assert!(!transfer_succeeded(
            &json!({"state": "Queued", "bytesRemaining": 100, "percentComplete": 50})
        ));

        assert!(transfer_unfinished(
            &json!({"state": "Queued", "size": 1000, "bytesTransferred": 100})
        ));
        assert!(!transfer_unfinished(
            &json!({"state": "Queued", "size": 1000, "bytesTransferred": 1000})
        ));
        assert!(!transfer_unfinished(
            &json!({"state": "Completed, Succeeded", "size": 1000, "bytesTransferred": 0})
        ));
    }

    #[test]
    fn py_float_reads_numbers_strings_and_bools() {
        assert_eq!(py_float(Some(&json!(3))), 3.0);
        assert_eq!(py_float(Some(&json!("2.5"))), 2.5);
        assert_eq!(py_float(Some(&json!(true))), 1.0);
        assert_eq!(py_float(Some(&json!(false))), 0.0);
        assert_eq!(py_float(Some(&json!("x"))), 0.0);
        assert_eq!(py_float(None), 0.0);
    }

    #[test]
    fn bitrate_value_clamps_and_defaults() {
        assert_eq!(bitrate_value(Some(&json!(320))), 320);
        assert_eq!(bitrate_value(Some(&json!("128"))), 128);
        assert_eq!(bitrate_value(Some(&json!(99_999))), 10_000);
        assert_eq!(bitrate_value(Some(&json!(-5))), 0);
        assert_eq!(bitrate_value(None), 0);
    }

    #[test]
    fn row_bitrate_prefers_lowercase_then_camel_case_field() {
        assert_eq!(row_bitrate(&json!({"bitRate": 320})), 320);
        assert_eq!(row_bitrate(&json!({"bitrate": "192"})), 192);
        assert_eq!(row_bitrate(&json!({})), 0);
    }

    #[test]
    fn normalize_quality_keeps_known_fields_and_drops_empty_floors() {
        let normalized = normalize_slskd_quality(&json!({
            "advanced": true,
            "format_min_bitrate": {".FLAC": 900, "": 500, "mp3": null},
            "unknown_bitrate": "REJECT",
            "max_bitrate": "700",
            "prefer_bitrate": true,
        }));
        assert_eq!(normalized["advanced"], json!(true));
        assert_eq!(normalized["prefer_bitrate"], json!(true));
        assert_eq!(normalized["unknown_bitrate"], json!("reject"));
        assert_eq!(normalized["max_bitrate"], json!(700));
        assert_eq!(normalized["format_min_bitrate"]["flac"], json!(900));
        assert!(normalized["format_min_bitrate"].get("mp3").is_none());

        let fallback = normalize_slskd_quality(&json!({"unknown_bitrate": "bogus"}));
        assert_eq!(fallback["unknown_bitrate"], json!("auto"));
        assert_eq!(fallback["advanced"], json!(false));
    }

    #[test]
    fn match_min_score_honours_an_explicit_score() {
        assert_eq!(match_min_score(&json!({})), DEFAULT_MATCH_MIN_SCORE);
        assert_eq!(
            match_min_score(&json!({"match_min_score": 0})),
            DEFAULT_MATCH_MIN_SCORE
        );
        assert_eq!(match_min_score(&json!({"match_min_score": 8})), 8);
        assert_eq!(match_min_score(&json!({"match_min_score": -3})), 0);
    }

    #[test]
    fn title_is_ambiguous_only_for_short_titles() {
        assert!(title_is_ambiguous("abcd"));
        assert!(!title_is_ambiguous("abcde"));
    }

    #[test]
    fn response_has_free_slot_reads_the_flag() {
        assert!(response_has_free_slot(&json!({"hasFreeUploadSlot": true})));
        assert!(!response_has_free_slot(
            &json!({"hasFreeUploadSlot": false})
        ));
        assert!(!response_has_free_slot(&json!({})));
    }

    #[test]
    fn normalize_token_folds_and_collapses() {
        assert_eq!(normalize_token("  Títí   Me "), "titi me");
    }

    #[test]
    fn truncate_counts_characters() {
        assert_eq!(truncate("abcdef", 3), "abc");
        assert_eq!(truncate("abc", 5), "abc");
    }

    #[test]
    fn plain_query_only_adds_a_new_spelling() {
        assert_eq!(plain_query(&["Café".to_string()]), vec!["Cafe".to_string()]);
        assert!(plain_query(&["Cafe".to_string()]).is_empty());
    }

    #[test]
    fn search_roots_dedups_and_keeps_first_seen_order() {
        let roots = search_roots(
            &json!({"source_dir": "/a", "output_dir": "/b", "download_dir": "/b"}),
            &["/c".to_string(), "/a".to_string()],
        );
        assert_eq!(
            roots,
            vec![
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/c"),
            ]
        );
        assert!(search_roots(&json!({}), &[]).is_empty());
    }

    #[test]
    fn search_queries_put_the_plain_artist_title_first() {
        let queries = slskd_search_queries(&json!({
            "name": "Song (feat. X)",
            "artists": ["Artist"],
        }));
        assert_eq!(queries.first(), Some(&"Artist Song".to_string()));
        assert!(queries.contains(&"Song".to_string()));
    }

    #[test]
    fn missed_keeps_the_reason_that_got_furthest() {
        let mut slot: Option<Miss> = None;
        missed(&mut slot, "no_results", "first");
        missed(&mut slot, "search_timeout", "earlier");
        assert_eq!(slot.as_ref().unwrap().reason, "no_results");
        missed(&mut slot, "timeout", "later");
        assert_eq!(slot.as_ref().unwrap().reason, "timeout");
        assert_eq!(slot.as_ref().unwrap().detail, "later");
        assert_eq!(
            take_miss(&mut slot),
            Some(Miss {
                reason: "timeout",
                detail: "later".to_string(),
            })
        );
        assert!(slot.is_none());
    }

    #[test]
    fn missed_truncates_a_long_detail() {
        let mut slot: Option<Miss> = None;
        missed(&mut slot, "timeout", "x".repeat(500));
        assert_eq!(slot.unwrap().detail.chars().count(), 200);
    }

    #[test]
    fn flatten_responses_merges_username_into_each_file() {
        let rows = flatten_slskd_responses(&json!([
            {"username": "u1", "files": [{"filename": "a/b.mp3"}, {"fileName": "c.mp3"}, {"nope": 1}]},
            {"userName": "u2", "files": [{"path": "d.mp3"}]},
            {"no": "files"},
        ]));
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["username"], json!("u1"));
        assert_eq!(rows[0]["filename"], json!("a/b.mp3"));
        assert_eq!(rows[1]["username"], json!("u1"));
        assert_eq!(rows[1]["fileName"], json!("c.mp3"));
        assert_eq!(rows[2]["username"], json!("u2"));
        assert_eq!(rows[2]["path"], json!("d.mp3"));

        assert!(flatten_slskd_responses(&json!({})).is_empty());
    }

    #[test]
    fn client_reads_configuration_and_reports_unconfigured() {
        let unset = SlskdClient::new(&json!({}));
        assert!(!unset.configured());

        let client = SlskdClient::new(&json!({
            "base_url": "  http://slskd.local:5030/  ",
            "api_key": " secret ",
            "timeout_seconds": 45,
            "search_retries": 3,
            "download_attempts": 7,
        }));
        assert!(client.configured());
        assert_eq!(client.base_url, "http://slskd.local:5030");
        assert_eq!(client.timeout, 45);
        assert_eq!(client.search_retries, 3);
        assert_eq!(client.download_attempts, 7);

        let defaults = SlskdClient::new(&json!({"base_url": "http://x", "api_key": "k"}));
        assert_eq!(defaults.timeout, 20);
        assert_eq!(defaults.search_retries, 5);
        assert_eq!(defaults.download_attempts, 5);
    }

    #[test]
    fn opus_in_ogg_is_not_flagged_for_non_ogg_paths() {
        let ladder = default_ladder();
        let avoid = HashSet::new();
        assert!(!opus_in_ogg_unwanted(Path::new("x.mp3"), &ladder, &avoid));
        // The default ladder lists opus, so an .ogg is fine even when avoided.
        let avoid_opus: HashSet<String> = ["opus".to_string()].into_iter().collect();
        assert!(!opus_in_ogg_unwanted(
            Path::new("x.ogg"),
            &ladder,
            &avoid_opus
        ));
    }

    // ---- `tests/test_track_tag_match.py` (mirror) ----

    #[test]
    fn snapshot_preserves_spotify_before_tag_overwrite() {
        let mut row = snapshot_spotify_metadata(&json!({
            "name": "Light",
            "artists": ["Tom Jung"],
        }));
        row["name"] = json!("Wrong Title");
        row["artists"] = json!(["Other"]);
        assert_eq!(row["spotify_name"], json!("Light"));
        assert_eq!(row["spotify_artists"], json!(["Tom Jung"]));
    }

    #[test]
    fn spotify_aligns_rejects_mismatched_tags() {
        let song = json!({
            "spotify_name": "Don't",
            "spotify_artists": ["Bryson Tiller"],
            "name": "Don't You Fear",
            "artists": ["Kraam", "Santirini"],
            "library_from_tags": true,
        });
        assert!(!spotify_aligns_with_file_tags(&song));
    }

    #[test]
    fn media_duration_rejects_hour_long_audiobook() {
        let song = json!({"duration": 210});
        let (secs, pct) = (
            DEFAULT_DURATION_TOLERANCE_SECONDS,
            DEFAULT_DURATION_TOLERANCE_PERCENT,
        );
        assert!(media_duration_matches_song(&song, 211, secs, pct));
        assert!(!media_duration_matches_song(&song, 3517, secs, pct));
    }

    #[test]
    fn media_duration_takes_long_songs_in_seconds() {
        let song = json!({"duration": 1082});
        let (secs, pct) = (
            DEFAULT_DURATION_TOLERANCE_SECONDS,
            DEFAULT_DURATION_TOLERANCE_PERCENT,
        );
        assert!(media_duration_matches_song(&song, 1082, secs, pct));
        assert!(media_duration_matches_song(&song, 1075, secs, pct));
        assert!(!media_duration_matches_song(&song, 240, secs, pct));
        assert_eq!(song_duration_seconds(&json!({"duration": 1215})), 1215);
        assert_eq!(
            song_duration_seconds(&json!({"duration": 3 * 3600})),
            3 * 3600
        );
    }

    #[test]
    fn media_duration_still_reads_milliseconds() {
        assert_eq!(song_duration_seconds(&json!({"duration": 1_082_000})), 1082);
        assert!(media_duration_matches_song(
            &json!({"duration": 1_082_000}),
            1082,
            DEFAULT_DURATION_TOLERANCE_SECONDS,
            DEFAULT_DURATION_TOLERANCE_PERCENT
        ));
    }

    #[test]
    fn media_duration_accepts_youtube_rip_drift() {
        let song = json!({"duration": 257_000});
        assert!(media_duration_matches_song(
            &song,
            226,
            DEFAULT_DURATION_TOLERANCE_SECONDS,
            DEFAULT_DURATION_TOLERANCE_PERCENT
        ));
    }

    #[test]
    fn media_duration_accepts_short_track_youtube_padding() {
        let song = json!({"duration": 130});
        let (secs, pct) = (
            DEFAULT_DURATION_TOLERANCE_SECONDS,
            DEFAULT_DURATION_TOLERANCE_PERCENT,
        );
        assert!(media_duration_matches_song(&song, 164, secs, pct));
        assert!(!media_duration_matches_song(&song, 176, secs, pct));
    }

    #[test]
    fn media_duration_accepts_mix_variant_last_resort_drift() {
        let song = json!({"duration": 210});
        let (secs, pct, mix) = (
            DEFAULT_DURATION_TOLERANCE_SECONDS,
            DEFAULT_DURATION_TOLERANCE_PERCENT,
            DEFAULT_MIX_DURATION_TOLERANCE_PERCENT,
        );
        assert!(!media_duration_matches_song(&song, 260, secs, pct));
        assert!(media_duration_matches_mix_variant(
            &song, 260, mix, secs, pct
        ));
        assert!(!media_duration_matches_mix_variant(
            &song, 380, mix, secs, pct
        ));
    }

    #[test]
    fn media_duration_respects_custom_tolerance_percent() {
        let song = json!({"duration": 200});
        assert!(!media_duration_matches_song(&song, 250, 5, 15));
        assert!(media_duration_matches_song(&song, 235, 5, 20));
        assert!(media_duration_matches_mix_variant(&song, 260, 35, 5, 15));
    }

    #[test]
    fn duration_tolerances_read_slskd_settings() {
        let defaults = duration_tolerances_from_settings(Some(&json!({})));
        assert_eq!(defaults.seconds, 10);
        assert_eq!(defaults.percent, 15);
        assert_eq!(defaults.mix_percent, 50);
        let tol = duration_tolerances_from_settings(Some(&json!({
            "duration_tolerance_seconds": 12,
            "duration_tolerance_percent": 25,
            "mix_duration_tolerance_percent": 60,
        })));
        assert_eq!(tol.seconds, 12);
        assert_eq!(tol.percent, 25);
        assert_eq!(tol.mix_percent, 60);
    }

    #[test]
    fn strip_mix_suffix_drops_the_trailing_label() {
        assert_eq!(strip_mix_suffix("Loud Enough - Radio Mix"), "Loud Enough");
        assert_eq!(strip_mix_suffix("Heat - Extended Mix"), "Heat");
    }

    #[test]
    fn candidate_adds_mix_variant_last_resort_only() {
        assert!(candidate_adds_mix_variant("Heat", "Heat (Extended Mix)"));
        assert!(!candidate_adds_mix_variant(
            "Heat - Extended Mix",
            "Heat (Extended Mix)"
        ));
        assert!(candidate_adds_mix_variant(
            "Loud Enough - Radio Mix",
            "Loud Enough (Extended Mix)"
        ));
    }

    #[test]
    fn youtube_probe_title_matches_artist_and_title() {
        let song = json!({
            "name": "Flor da Imperatriz",
            "artists": ["Suspectless"],
        });
        assert!(youtube_probe_title_matches(
            &song,
            "Suspectless - Flor da Imperatriz (Official Audio)"
        ));
        assert!(!youtube_probe_title_matches(
            &song,
            "DJ Set #1 2026 | 1 Hour Mix | Back to the Decks"
        ));
    }

    #[test]
    fn remote_title_rejects_audiobook_label() {
        let song = json!({"name": "Temptation Island"});
        assert!(remote_title_unacceptable(
            &song,
            "Temptation Island - Full Audiobook Part 1"
        ));
        assert!(!remote_title_unacceptable(
            &song,
            "Temptation Island (Official Video)"
        ));
    }

    #[test]
    fn remote_text_unacceptable_unifies_spam_and_variants() {
        assert!(remote_text_unacceptable(
            "Old Man River",
            "Old Man River - Live",
            &[],
            &[]
        ));
        assert!(remote_text_unacceptable(
            "Temptation Island",
            "Temptation Island - Full Audiobook Part 1",
            &[],
            &[]
        ));
        assert!(!remote_text_unacceptable(
            "Old Man River - Live",
            "Old Man River - Live",
            &[],
            &[]
        ));
        assert!(remote_adds_unwanted_variant(
            "Old Man River",
            "Old Man River - Live",
            &[],
            &[]
        ));
        assert!(!remote_adds_unwanted_variant(
            "Old Man River - Live",
            "Old Man River - Live",
            &[],
            &[]
        ));
    }

    #[test]
    fn remote_adds_unwanted_variant_does_not_match_live_inside_oliver() {
        assert!(!remote_adds_unwanted_variant(
            "Song",
            "Oliver - Song.mp3",
            &["Oliver".to_string()],
            &[]
        ));
    }

    #[test]
    fn remote_adds_unwanted_variant_skips_extended_when_allowed() {
        assert!(remote_adds_unwanted_variant(
            "Track",
            "Track (Extended Mix).mp3",
            &[],
            &[]
        ));
        assert!(!remote_adds_unwanted_variant(
            "Track",
            "Track (Extended Mix).mp3",
            &[],
            &MIX_VARIANT_REMOTE_SKIP_KEYWORDS
        ));
    }

    #[test]
    fn remote_title_allows_extended_mix_when_spotify_is_plain_title() {
        let song = json!({
            "name": "Don't Touch",
            "artists": ["Berin"],
        });
        let probe_title = "Berin - Don't Touch (Extended Mix) - #afrohouse #thesacredtribe";
        assert!(!remote_title_unacceptable(&song, probe_title));
        assert!(youtube_probe_title_matches(&song, probe_title));
    }

    #[test]
    fn remote_title_still_rejects_live_when_spotify_is_studio() {
        let song = json!({"name": "Don't Touch", "artists": ["Berin"]});
        assert!(remote_title_unacceptable(
            &song,
            "Berin - Don't Touch (Live at Warehouse)"
        ));
    }

    // ---- `tests/test_quality_ladder.py` migration (mirror) ----

    /// Mirrors `test_migrated_ladder_accepts_same_files`: the ladder migrated
    /// from any legacy quality block accepts exactly the files the old selector
    /// `_select_download_candidates` picked, so a user who never touches the
    /// ladder sees no change.
    #[test]
    fn a_migrated_ladder_accepts_the_files_the_old_selector_picked() {
        use crate::quality_ladder::{Band, classify, ladder_from_legacy, steps};

        fn pool_row(name: &str, bitrate: i64, vbr: bool) -> Value {
            json!({
                "filename": format!("Artist\\Album\\{name}"),
                "bitRate": bitrate,
                "isVariableBitRate": vbr,
                "match_score": 5,
                "username": "peer",
            })
        }
        let pool = vec![
            pool_row("a.mp3", 320, false),
            pool_row("b.mp3", 256, false),
            pool_row("c.mp3", 200, false),
            pool_row("d.mp3", 128, false),
            pool_row("e.mp3", 0, false),
            pool_row("f.mp3", 245, true),
            pool_row("g.flac", 900, false),
            pool_row("h.m4a", 256, false),
            pool_row("i.m4a", 900, false),
            pool_row("j.m4a", 140, false),
            pool_row("k.opus", 192, false),
            pool_row("l.opus", 160, false),
            pool_row("m.ogg", 192, false),
        ];
        let legacy_blocks = [
            json!({ "extensions": ["mp3"], "strict_format_priority": true, "extensions_whitelist": true, "min_bitrate": 320 }),
            json!({ "extensions": ["mp3", "flac"], "min_bitrate": 256 }),
            json!({ "extensions": ["mp3", "flac"], "min_bitrate": 256, "advanced": true, "unknown_bitrate": "reject" }),
            json!({ "extensions": ["mp3", "m4a", "opus"], "min_bitrate": 256, "advanced": true, "format_min_bitrate": { "m4a": 128, "opus": 160 } }),
            json!({ "extensions": ["mp3", "flac", "m4a"], "min_bitrate": 192, "advanced": true, "max_bitrate": 320 }),
            json!({ "extensions": [], "min_bitrate": 0 }),
            json!({ "extensions": ["wma", "mp3"], "min_bitrate": 192 }),
        ];

        for legacy in legacy_blocks {
            let mut settings = legacy.clone();
            settings["download_attempts"] = json!(100);
            let mut old: Vec<String> = select_download_candidates(&pool, &settings)
                .iter()
                .filter_map(|row| row["filename"].as_str().map(str::to_string))
                .collect();
            old.sort();

            let ladder = ladder_from_legacy(&legacy);
            let split = steps(&ladder);
            let wanted: Vec<Band> = split
                .normal
                .iter()
                .chain(&split.last_resort)
                .copied()
                .collect();
            let mut new: Vec<String> = pool
                .iter()
                .filter(|row| classify(row, &ladder).is_some_and(|band| wanted.contains(&band)))
                .filter_map(|row| row["filename"].as_str().map(str::to_string))
                .collect();
            new.sort();

            assert_eq!(new, old, "legacy block {legacy}");
        }
    }

    // ---- `tests/test_avoid_formats.py` (mirror) ----

    /// The `FLAC_FIRST` fixture the Python selector tests use.
    fn flac_first() -> Vec<Value> {
        vec![
            json!({ "filename": "Artist - Track.flac", "match_score": 10, "bitRate": 0 }),
            json!({ "filename": "Artist - Track.mp3", "match_score": 8, "bitRate": 320 }),
        ]
    }

    /// The picked filenames, in order.
    fn picked(rows: &[Value]) -> Vec<String> {
        rows.iter()
            .filter_map(|row| row["filename"].as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn no_download_picks_an_avoided_format_with_the_default_list() {
        // Mirrors `test_slskd_never_picks_an_avoided_format_with_the_default_
        // list`: the default list ("mp3, flac") with no whitelist once allowed
        // FLAC, but the avoid list takes it out.
        let settings = json!({ "extensions": ["mp3", "flac"], "avoid_formats": ["flac"] });
        assert_eq!(
            picked(&select_download_candidates(&flac_first(), &settings)),
            vec!["Artist - Track.mp3"]
        );
    }

    #[test]
    fn without_formats_to_avoid_nothing_changes() {
        // Mirrors `test_without_formats_to_avoid_nothing_changes`: both files
        // stay, best match first.
        let settings = json!({ "extensions": ["mp3", "flac"] });
        assert_eq!(
            picked(&select_download_candidates(&flac_first(), &settings)),
            vec!["Artist - Track.flac", "Artist - Track.mp3"]
        );
    }

    #[test]
    fn strict_format_priority_drops_the_avoided_tier_too() {
        // Mirrors `test_strict_format_priority_drops_the_avoided_tier_too`:
        // the avoided format is out of the tier order as well.
        let settings = json!({
            "extensions": ["flac", "mp3"],
            "strict_format_priority": true,
            "avoid_formats": ["flac"],
        });
        assert_eq!(
            picked(&select_download_candidates(&flac_first(), &settings)),
            vec!["Artist - Track.mp3"]
        );
    }
}
