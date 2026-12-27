//! The low-bitrate report: library files under a bitrate, and the better
//! copies worth offering to replace them with (`downtify/upgrade/low_bitrate.py`).
//!
//! A library built over years carries whatever each source gave at the time:
//! 128 kbps rips, 160 kbps YouTube audio, a 192 kbps file a friend sent. This
//! module lists them and picks the better copy to offer — **nothing changes
//! until the admin approves a copy for a file**.
//!
//! This ports the whole engine (`downtify/upgrade/low_bitrate.py`):
//!
//! 1. **Report** ([`report_rows`]): every library file whose bitrate is under
//!    the threshold (256 kbps by default), with its format, size and where it
//!    came from. Lossless files are never listed. Reading writes nothing.
//! 2. **Search** ([`search_candidates`]): the same slskd search and matching a
//!    download uses, in the shared maintenance slot, then the report's own
//!    preferences ([`pick_candidates`]). Writes nothing.
//! 3. **Replace** ([`fetch_candidate`] + [`place_upgrade`]): the chosen copy is
//!    downloaded, checked ([`check_quality`]) and placed beside the old file
//!    with the old file's tags, cover and lyrics.
//!
//! **Deviation (DEV-40):** the original also checks that the downloaded file
//! really is the song's audio (`slskd.verify_downloaded_file_matches_spotify`)
//! and refuses it as `tag_mismatch` otherwise. Rust has no such check yet, so a
//! mismatched file is accepted as slskd delivered it — see [`fetch_candidate`].
//! The HTTP surface (`downtify/web/routes/low_bitrate.py`) follows with the
//! route module.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use downtify_sources::audio_formats;
use downtify_sources::deemix::ProgressCallback;
use downtify_sources::error::SourceError;
use downtify_sources::slskd::{self, CancelCheck, SlskdClient};
use downtify_sources::song::Song;
use downtify_tagging::lyrics::{self, LrcSettings, Lyrics};
use downtify_tagging::tags::TagFields;
use downtify_tagging::{cover_art, isrc, tags as tagging_tags};

use crate::catalog::Entry;
use crate::library_context::UPGRADE_STAGING_MARKER;
use crate::metadata::{AudioMetadata, read_audio_metadata};
use crate::upgrade::restore_times;

/// Files under this bitrate (kbps) are listed, unless the request says.
pub const DEFAULT_THRESHOLD_KBPS: i64 = 256;
pub const MIN_THRESHOLD_KBPS: i64 = 64;
pub const MAX_THRESHOLD_KBPS: i64 = 320;
/// The lowest bitrate a replacement may list (kbps): 256 is acceptable.
pub const ACCEPTED_KBPS: i64 = 256;
/// What counts as "320": a CBR 320 lists 320, some peers list 319.
pub const BEST_KBPS: i64 = 315;
/// A VBR file lists its average: LAME V0 (as good as 320 CBR) averages
/// ~220-260 kbps, so it passes at the same share slskd's rules use.
pub const VBR_SHARE: f64 = 0.85;
/// Codecs that are never "low bitrate": the report leaves them out.
pub const LOSSLESS_CODECS: [&str; 6] = ["flac", "alac", "wav", "aiff", "ape", "wv"];
pub const LOSSY_EXTENSIONS: [&str; 4] = ["mp3", "m4a", "ogg", "opus"];
pub const LOSSLESS_EXTENSIONS: [&str; 1] = ["flac"];
/// Candidates offered per file.
pub const CANDIDATE_LIMIT: usize = 8;
/// How far the new copy's length may be from the old file's (seconds).
pub const DURATION_TOLERANCE_SECONDS: f64 = 5.0;
/// The suffix of a new copy that would otherwise take the old name.
pub const HQ_SUFFIX: &str = " (HQ)";

/// Why a search found nothing, from the least to the furthest it got: when
/// several queries ran, the furthest one is the reason
/// (`SEARCH_MISS_REASONS`).
pub const SEARCH_MISS_REASONS: [&str; 6] = [
    "search_failed",
    "no_results",
    "no_match",
    "low_confidence",
    "quality_filtered",
    "not_better",
];

/// The replacement stopped before the library changed; `code` is a stable
/// name for the page (`lowBitrate.errors.<code>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeError {
    pub code: String,
    pub detail: String,
}

impl UpgradeError {
    /// The Python `UpgradeError(code, detail)`; the message is `detail` when
    /// given, else `code`.
    pub fn new(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: detail.into(),
        }
    }

    /// The Python `UpgradeError(code)`.
    pub fn code(code: impl Into<String>) -> Self {
        Self::new(code, "")
    }
}

impl std::fmt::Display for UpgradeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.detail.is_empty() {
            f.write_str(&self.code)
        } else {
            f.write_str(&self.detail)
        }
    }
}

impl std::error::Error for UpgradeError {}

// ── The report ──────────────────────────────────────────────────────────

/// `clamp_threshold`: a whole number clamped to `MIN..=MAX`; the default when
/// `value` isn't a number.
pub fn clamp_threshold(value: Option<&Value>) -> i64 {
    match as_int(value) {
        Some(number) => number.clamp(MIN_THRESHOLD_KBPS, MAX_THRESHOLD_KBPS),
        None => DEFAULT_THRESHOLD_KBPS,
    }
}

/// `_kbps`: bits/s as whole kbps, never negative.
pub fn kbps(bits_per_second: i64) -> i64 {
    (bits_per_second.max(0) as f64 / 1000.0)
        .round_ties_even()
        .max(0.0) as i64
}

/// `_extension`: `name`'s extension, lower-cased, without the dot.
pub fn extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// `is_low_bitrate`: whether a library row is lossy audio under
/// `threshold_kbps`. A file whose bitrate can't be read isn't listed: nobody
/// knows it is low.
pub fn is_low_bitrate(entry: &Entry, threshold_kbps: i64) -> bool {
    let codec = entry.codec.to_lowercase();
    if LOSSLESS_CODECS.contains(&codec.as_str()) || extension(&entry.file) == "flac" {
        return false;
    }
    let bitrate = kbps(entry.bitrate);
    bitrate > 0 && bitrate < threshold_kbps
}

/// `report_rows`: the report's rows, lowest bitrate first —
/// `{file, title, artist, album, duration, bitrate, format, codec, size,
/// source}` (`source` is the provider that fetched the file, `""` when
/// unknown).
pub fn report_rows(
    entries: &[Entry],
    threshold_kbps: i64,
    providers: &std::collections::HashMap<String, String>,
) -> Vec<Value> {
    let mut rows: Vec<Value> = entries
        .iter()
        .filter(|entry| is_low_bitrate(entry, threshold_kbps))
        .map(|entry| {
            let file = entry.file.clone();
            json!({
                "file": file,
                "title": entry.title,
                "artist": entry.artist.replace(';', ", "),
                "album": entry.album,
                "duration": round1(entry.duration),
                "bitrate": kbps(entry.bitrate),
                "format": extension(&entry.file),
                "codec": entry.codec,
                "size": entry.size,
                "source": providers.get(&file).cloned().unwrap_or_default(),
            })
        })
        .collect();
    rows.sort_by_key(sort_key);
    rows
}

/// The `report_rows` sort key: bitrate, then artist, then title.
fn sort_key(row: &Value) -> (i64, String, String) {
    (
        as_int(row.get("bitrate")).unwrap_or(0),
        row_text(row, "artist"),
        row_text(row, "title"),
    )
}

/// `song_for_entry`: the song slskd is searched for — the file's own tags.
pub fn song_for_entry(entry: &Entry) -> Value {
    let artist = entry.artist.clone();
    let mut artists: Vec<String> = artist
        .split(';')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    if artists.is_empty() {
        artists = artist
            .split(',')
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect();
    }
    json!({
        "name": entry.title,
        "artists": artists,
        "album_name": entry.album,
        "duration": entry.duration.round_ties_even() as i64,
    })
}

// ── Candidates ──────────────────────────────────────────────────────────

/// `candidate_id`: a stable id for one peer's file (the page sends it back).
pub fn candidate_id(row: &Value) -> String {
    let raw = format!(
        "{}\0{}",
        row_text(row, "username"),
        row_text(row, "filename")
    );
    let mut hasher = Sha1::new();
    hasher.update(raw.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex[..16].to_string()
}

/// `_row_kbps`: the bitrate a peer's row lists (`bitRate`, else `bitrate`).
pub fn row_kbps(row: &Value) -> i64 {
    let listed = row
        .get("bitRate")
        .filter(|value| truthy(value))
        .or_else(|| row.get("bitrate").filter(|value| truthy(value)));
    as_int(listed).unwrap_or(0)
}

/// `_tier`: 0 MP3 320, 1 MP3 256+, 2 other lossy 256+, 3 no bitrate listed,
/// 4 lossless (only offered when asked for).
fn tier(row: &Value) -> i64 {
    let ext = extension(&row_text(row, "filename"));
    if LOSSLESS_EXTENSIONS.contains(&ext.as_str()) {
        return 4;
    }
    let bitrate = row_kbps(row);
    if bitrate == 0 {
        return 3;
    }
    if ext == "mp3" {
        // A VBR file that passes the floor is V0-class: as good as 320.
        if truthy(row.get("isVariableBitRate").unwrap_or(&Value::Null)) || bitrate >= BEST_KBPS {
            return 0;
        }
        return 1;
    }
    2
}

/// `_acceptable`: whether a peer's row is a copy worth offering for a file at
/// `old_kbps`.
fn acceptable(row: &Value, old_kbps: i64, include_lossless: bool, avoid: &HashSet<String>) -> bool {
    let ext = extension(&row_text(row, "filename"));
    if avoid.contains(&ext) {
        return false;
    }
    if LOSSLESS_EXTENSIONS.contains(&ext.as_str()) {
        return include_lossless;
    }
    if !LOSSY_EXTENSIONS.contains(&ext.as_str()) {
        return false;
    }
    let bitrate = row_kbps(row);
    if bitrate == 0 {
        return true;
    }
    let floor = if truthy(row.get("isVariableBitRate").unwrap_or(&Value::Null)) {
        ACCEPTED_KBPS as f64 * VBR_SHARE
    } else {
        ACCEPTED_KBPS as f64
    };
    bitrate as f64 >= floor && bitrate > old_kbps
}

/// `pick_candidates`: the copies worth offering for a file at `old_kbps`,
/// best first — MP3 320, then 256 and up, then files that list no bitrate;
/// each a good enough match (`min_score`). One per peer and name, so a peer
/// sharing the album twice is listed once. Formats in `avoid` are never
/// offered.
pub fn pick_candidates(
    ranked: &[Value],
    old_kbps: i64,
    include_lossless: bool,
    min_score: i64,
    limit: usize,
    avoid: &HashSet<String>,
) -> Vec<Value> {
    let mut rows: Vec<&Value> = ranked
        .iter()
        .filter(|row| row_int(row, "match_score") >= min_score)
        .filter(|row| acceptable(row, old_kbps, include_lossless, avoid))
        .collect();
    rows.sort_by_key(|row| candidate_key(row));

    let mut picked: Vec<Value> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for row in rows {
        let name = Path::new(&row_text(row, "filename").replace('\\', "/"))
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let key = (row_text(row, "username"), name);
        if !seen.insert(key) {
            continue;
        }
        picked.push(row.clone());
        if picked.len() >= limit {
            break;
        }
    }
    picked
}

/// The `pick_candidates` sort key (Python's tuple, negations included).
fn candidate_key(row: &Value) -> (i64, i64, i64, i64, i64) {
    (
        tier(row),
        -row_int(row, "match_score"),
        if truthy(row.get("hasFreeUploadSlot").unwrap_or(&Value::Bool(true))) {
            0
        } else {
            1
        },
        row_int(row, "queueLength"),
        -row_kbps(row),
    )
}

/// `public_candidate`: what the page shows of a candidate (the peer's own
/// fields kept server-side for the download).
pub fn public_candidate(row: &Value, old_duration: f64) -> Value {
    let filename = row_text(row, "filename").replace('\\', "/");
    let path = Path::new(&filename);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let duration = slskd::parse_duration_seconds(row.get("length"));
    let duration_diff = if duration != 0 && old_duration != 0.0 {
        Some((duration as f64 - old_duration).round_ties_even() as i64)
    } else {
        None
    };
    json!({
        "id": candidate_id(row),
        "username": row_text(row, "username"),
        "name": name,
        "folder": folder,
        "format": extension(&filename),
        "bitrate": row_kbps(row),
        "vbr": truthy(row.get("isVariableBitRate").unwrap_or(&Value::Null)),
        "size": as_int(row.get("size")).unwrap_or(0),
        "duration": duration,
        "duration_diff": duration_diff,
        "score": row_int(row, "match_score"),
        "free_slot": truthy(row.get("hasFreeUploadSlot").unwrap_or(&Value::Bool(true))),
        "queue": row_int(row, "queueLength"),
        "best": tier(row) == 0,
    })
}

/// `_responses_with_slots`: every response, each file marked with its peer's
/// slot and queue (a busy peer is offered too, behind the free ones).
pub fn responses_with_slots(responses: &[Value]) -> Vec<Value> {
    responses
        .iter()
        .map(|resp| {
            let free = slskd::response_has_free_slot(resp);
            let queue = row_int(resp, "queueLength");
            let files: Vec<Value> = resp
                .get("files")
                .and_then(Value::as_array)
                .map(|files| {
                    files
                        .iter()
                        .filter(|row| row.is_object())
                        .map(|row| {
                            let mut row = row.clone();
                            if let Some(map) = row.as_object_mut() {
                                map.insert("hasFreeUploadSlot".into(), Value::Bool(free));
                                map.insert("queueLength".into(), Value::from(queue));
                            }
                            row
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut marked = resp.clone();
            if let Some(map) = marked.as_object_mut() {
                map.insert("files".into(), Value::Array(files));
            }
            marked
        })
        .collect()
}

/// `_note_miss`: remember the furthest reason a search got, in
/// [`SEARCH_MISS_REASONS`] order.
pub fn note_miss(why: Option<&mut Value>, reason: &str, detail: &str) {
    let Some(why) = why else {
        return;
    };
    let current = why
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    let new_rank = miss_rank(reason).unwrap_or(0);
    let keep = match current.as_deref().and_then(miss_rank) {
        None => true,
        Some(current_rank) => new_rank >= current_rank,
    };
    if keep && let Some(map) = why.as_object_mut() {
        map.insert("reason".into(), Value::from(reason));
        map.insert("detail".into(), Value::from(truncate_chars(detail, 200)));
    }
}

/// Where `reason` sits in [`SEARCH_MISS_REASONS`].
fn miss_rank(reason: &str) -> Option<usize> {
    SEARCH_MISS_REASONS
        .iter()
        .position(|known| *known == reason)
}

/// `_reject_rows`: `ranked` without the rows `reject` names a reason for, and
/// those reasons (of rows that matched well enough, each once, in order).
pub fn reject_rows(
    ranked: &[Value],
    reject: Option<&(dyn Fn(&Value) -> String + Send + Sync)>,
    min_score: i64,
) -> (Vec<Value>, Vec<String>) {
    let Some(reject) = reject else {
        return (ranked.to_vec(), Vec::new());
    };
    let mut kept = Vec::new();
    let mut reasons: Vec<String> = Vec::new();
    for row in ranked {
        let reason = reject(row);
        if reason.is_empty() {
            kept.push(row.clone());
        } else if row_int(row, "match_score") >= min_score && !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    (kept, reasons)
}

/// `_why_not_picked`: why [`pick_candidates`] offered nothing from `ranked`.
pub fn why_not_picked(
    ranked: &[Value],
    old_kbps: i64,
    include_lossless: bool,
    min_score: i64,
    avoid: &HashSet<String>,
) -> (String, String) {
    if ranked.is_empty() {
        return ("no_match".to_string(), String::new());
    }
    let good: Vec<&Value> = ranked
        .iter()
        .filter(|row| row_int(row, "match_score") >= min_score)
        .collect();
    if good.is_empty() {
        return (
            "low_confidence".to_string(),
            format!(
                "best match {}, needs {min_score}",
                row_int(&ranked[0], "match_score")
            ),
        );
    }
    if good
        .iter()
        .any(|row| acceptable(row, 0, include_lossless, avoid))
    {
        return (
            "not_better".to_string(),
            format!("none better than {old_kbps} kbps"),
        );
    }
    (
        "quality_filtered".to_string(),
        format!("{} matching files", good.len()),
    )
}

// ── The download ────────────────────────────────────────────────────────

/// A cancel raised through slskd's seams (`CancelCheck`, the slot wait) as the
/// engine's own error. The original lets the probe's exception propagate;
/// here it becomes a `cancelled` [`UpgradeError`] so the route can tell a
/// cancelled job from a failed one.
fn cancel_error(error: SourceError) -> UpgradeError {
    UpgradeError::new("cancelled", error.to_string())
}

/// `search_candidates`: search slskd for `song` and return the raw candidate
/// rows worth offering (see [`pick_candidates`]). `[]` when nobody has a better
/// copy; `why` (when given) then gets `reason` and `detail`: the furthest any
/// query got, one of [`SEARCH_MISS_REASONS`]. `reject` (optional) names why a
/// ranked row is left out before picking (`""` keeps it), so the next-best row
/// can still win.
pub async fn search_candidates(
    song: &Value,
    settings: &Value,
    old_kbps: i64,
    include_lossless: bool,
    cancel: CancelCheck<'_>,
    mut why: Option<&mut Value>,
    reject: Option<&(dyn Fn(&Value) -> String + Send + Sync)>,
) -> Result<Vec<Value>, UpgradeError> {
    if !truthy(settings.get("enabled").unwrap_or(&Value::Null)) {
        return Err(UpgradeError::code("slskd_off"));
    }
    let mut client = SlskdClient::new(settings);
    if !client.configured() {
        return Err(UpgradeError::code("slskd_off"));
    }
    if !client.can_connect().await {
        return Err(UpgradeError::code("slskd_unreachable"));
    }
    let row = slskd::snapshot_spotify_metadata(song);
    let queries = slskd::slskd_search_queries(&row);
    if queries.is_empty() {
        return Err(UpgradeError::code("no_tags"));
    }
    let min_score = slskd::match_min_score(settings);
    let avoid = audio_formats::extensions_of(&string_list(settings.get("avoid_formats")));
    let artists: Vec<String> = song
        .get("artists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(value_text)
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let label = format!("{} - {}", row_text(song, "name"), artists.join(", "));

    // A search holds one of slskd's parallel slots, as a download does (one
    // kept for maintenance when "Slots for maintenance" is on). Its time
    // starts once it has one.
    let _slot = slskd::maintenance_slot(settings, cancel)
        .await
        .map_err(cancel_error)?;
    let deadline = slskd::slskd_deadline(settings);
    for query in &queries {
        if let Some(check) = cancel {
            check().map_err(cancel_error)?;
        }
        if slskd::past_deadline(deadline) {
            break;
        }
        let search_id = client.start_search(query, false).await.unwrap_or_default();
        if search_id.is_empty() {
            note_miss(why.as_deref_mut(), "search_failed", "");
            continue;
        }
        let completed = match client
            .wait_search_complete(&search_id, &label, None, Some(deadline), cancel, None, None)
            .await
        {
            Ok(completed) => completed,
            Err(error) => {
                client.delete_search(&search_id).await;
                return Err(cancel_error(error));
            }
        };
        if !completed {
            if client.last_search_empty {
                // slskd finished: nobody had a free copy.
                note_miss(why.as_deref_mut(), "no_results", "nobody had it");
            } else {
                note_miss(why.as_deref_mut(), "search_failed", "timed out");
            }
            client.delete_search(&search_id).await;
            continue;
        }
        let responses = responses_with_slots(&client.search_responses(&search_id).await);
        client.delete_search(&search_id).await;
        if !responses
            .iter()
            .any(|resp| truthy(resp.get("files").unwrap_or(&Value::Null)))
        {
            note_miss(why.as_deref_mut(), "no_results", "nobody had it");
            continue;
        }
        let ranked = slskd::rank_slskd_candidates(song, &responses, Some(settings), false, true);
        let (ranked, rejected) = reject_rows(&ranked, reject, min_score);
        let picked = pick_candidates(
            &ranked,
            old_kbps,
            include_lossless,
            min_score,
            CANDIDATE_LIMIT,
            &avoid,
        );
        if !picked.is_empty() {
            if let Some(why) = why.as_deref_mut() {
                *why = json!({});
            }
            return Ok(picked);
        }
        if !rejected.is_empty()
            && !ranked
                .iter()
                .any(|row| row_int(row, "match_score") >= min_score)
        {
            note_miss(
                why.as_deref_mut(),
                "no_match",
                &format!("only other versions ({})", rejected.join("/")),
            );
        } else if why.is_some() {
            let (reason, detail) =
                why_not_picked(&ranked, old_kbps, include_lossless, min_score, &avoid);
            note_miss(why.as_deref_mut(), &reason, &detail);
        }
    }
    if let Some(why) = why
        && !why.get("reason").is_some_and(truthy)
    {
        note_miss(Some(why), "search_failed", "no search ran");
    }
    Ok(Vec::new())
}

/// `cancel_transfer`: cancel the slskd transfer of `filename` unless it already
/// ended, so the peer doesn't deliver it after Downtify stopped waiting.
pub async fn cancel_transfer(client: &SlskdClient, username: &str, filename: &str) {
    let transfer = client.find_transfer(username, filename).await;
    if let Some(transfer) = transfer
        && truthy(&transfer)
        && !row_text(&transfer, "state").contains("Completed")
    {
        client
            .cancel_download(username, &row_text(&transfer, "id"))
            .await;
    }
}

/// `fetch_candidate`: download the one file `row` names (the candidate the
/// admin chose) and return where slskd put it. A file `skip` says yes to is
/// never taken for it (slskd's search roots can include the library).
///
/// **Deviation (DEV-40):** the original then checks that the downloaded file
/// really is the song's audio
/// (`slskd.verify_downloaded_file_matches_spotify`) and refuses it as
/// `tag_mismatch` otherwise. Rust has no such check yet (see the
/// `TODO(RG-STEP-06)` in `downtify-sources/src/slskd.rs`), so the file is
/// accepted as slskd delivered it.
pub async fn fetch_candidate(
    song: &Value,
    settings: &Value,
    row: &Value,
    progress: Option<ProgressCallback<'_>>,
    cancel: CancelCheck<'_>,
    skip: Option<&(dyn Fn(&Path) -> bool + Send + Sync)>,
) -> Result<PathBuf, UpgradeError> {
    let client = SlskdClient::new(settings);
    if !client.configured() || !client.can_connect().await {
        return Err(UpgradeError::code("slskd_unreachable"));
    }
    let username = row_text(row, "username");
    let filename = row_text(row, "filename");
    let expected = as_int(row.get("size")).unwrap_or(0);
    let remote = client.remote_download_directories().await;
    let roots = slskd::search_roots(settings, &remote);
    let _slot = slskd::maintenance_slot(settings, cancel)
        .await
        .map_err(cancel_error)?;
    if !client.enqueue_download(row).await {
        // slskd may have queued it anyway: it must not arrive later.
        cancel_transfer(&client, &username, &filename).await;
        return Err(UpgradeError::code("enqueue_failed"));
    }
    if let Some(progress) = progress {
        progress(36.0, "slskd · queued", "slskd");
    }
    let waited = slskd::wait_for_slskd_file(
        &client,
        song,
        &username,
        &filename,
        settings,
        &roots,
        expected,
        progress,
        Some(slskd::slskd_deadline(settings)),
        cancel,
        skip,
    )
    .await;
    let mut found = match waited {
        Ok(outcome) => outcome.found,
        Err(error) => {
            // Cancelled (the probe raised) or shut down while waiting.
            cancel_transfer(&client, &username, &filename).await;
            return Err(cancel_error(error));
        }
    };
    if found.is_none() {
        found = slskd::resolve_downloaded_file(&roots, song, &filename, &username, expected, skip);
    }
    if found.is_none() {
        // As normal downloads do: remember the peer's failure and cancel the
        // transfer, so a late copy can't be taken for the next one asked for.
        slskd::give_up_on(&client, &username, &filename).await;
    }
    found.ok_or_else(|| UpgradeError::code("transfer_failed"))
}

// ── Placing the new copy ────────────────────────────────────────────────

/// `target_path`: where the new copy goes, beside `old`, never on its path.
pub fn target_path(old: &Path, new_suffix: &str) -> PathBuf {
    let suffix = format!(".{}", new_suffix.trim_start_matches('.').to_lowercase());
    let old_suffix = old
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if suffix != old_suffix {
        let plain = old.with_extension(suffix.trim_start_matches('.'));
        if !plain.exists() {
            return plain;
        }
    }
    let stem = old
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut candidate = old.with_file_name(format!("{stem}{HQ_SUFFIX}{suffix}"));
    let mut number = 2;
    while candidate.exists() {
        candidate = old.with_file_name(format!("{stem}{HQ_SUFFIX} {number}{suffix}"));
        number += 1;
    }
    candidate
}

/// `_length`: the audio length in seconds.
pub fn length(path: &Path) -> f64 {
    read_audio_metadata(path).duration
}

/// `_decodes`: whether ffmpeg can read the file. With no ffmpeg installed the
/// file is trusted (Python returns `True` then too); a non-zero exit means it
/// can't be decoded.
fn decodes(path: &Path) -> bool {
    match std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "null", "-"])
        .output()
    {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
        Ok(output) => output.status.success(),
    }
}

/// `check_quality`: whether `new` really is a better copy of `old` — readable
/// audio, the same length, and a higher bitrate than `old`. `old_kbps` is what
/// `old` is really worth when its listed bitrate says more; without it the
/// listed bitrate counts.
pub fn check_quality(old: &Path, new: &Path, old_kbps: Option<i64>) -> Result<Value, UpgradeError> {
    let old_meta = read_audio_metadata(old);
    let new_meta = read_audio_metadata(new);
    let new_length = new_meta.duration.max(0.0);
    if new_length <= 0.0 || !decodes(new) {
        return Err(UpgradeError::code("unreadable"));
    }
    let old_length = old_meta.duration;
    if old_length > 0.0 && (new_length - old_length).abs() > DURATION_TOLERANCE_SECONDS {
        return Err(UpgradeError::new(
            "length_mismatch",
            format!("{old_length:.0}s -> {new_length:.0}s"),
        ));
    }
    let old_kbps = old_kbps.unwrap_or_else(|| kbps(old_meta.bitrate));
    let new_kbps = kbps(new_meta.bitrate);
    let lossless = LOSSLESS_CODECS.contains(&new_meta.codec.to_lowercase().as_str());
    if !lossless
        && new_kbps > 0
        && (new_kbps <= old_kbps || (new_kbps as f64) < ACCEPTED_KBPS as f64 * VBR_SHARE)
    {
        return Err(UpgradeError::new(
            "not_better",
            format!("{old_kbps} -> {new_kbps} kbps"),
        ));
    }
    Ok(json!({
        "bitrate_before": old_kbps,
        "bitrate_after": new_kbps,
        "duration_before": round1(old_length),
        "duration_after": round1(new_length),
    }))
}

/// `_sidecar_text`: the first existing `.lrc` sidecar of `audio`, as it is.
fn sidecar_text(audio: &Path, settings: &LrcSettings) -> String {
    for candidate in lyrics::lrc_candidates(audio, settings) {
        if candidate.is_file() {
            return std::fs::read_to_string(&candidate).unwrap_or_default();
        }
    }
    String::new()
}

/// `transfer_tags`: give `new` everything `old` carries — every tag as it is
/// when the format is the same (cover and lyrics included); otherwise the
/// title, artists, album, numbers, date, ISRC, explicit mark, cover and lyrics
/// through Downtify's own tag writers. (The `.lrc` sidecar is copied by
/// [`place_upgrade`], once the file has its final name.)
pub fn transfer_tags(old: &Path, new: &Path, settings: &LrcSettings) -> Result<(), UpgradeError> {
    let write_failed = |error: downtify_tagging::TaggingError| {
        UpgradeError::new("write_failed", error.to_string())
    };
    if path_suffix(old) == path_suffix(new) {
        return tagging_tags::copy_tags(old, new).map_err(write_failed);
    }
    let meta = read_audio_metadata(old);
    let mut song = song_from_metadata(&meta);
    song.genre = Some(meta.genre.clone());
    song.release_date = meta.release_date.clone();
    if meta.compilation {
        song.compilation = Some(true);
    }
    let (cover, _mime) = cover_art::extract_embedded_cover(old);
    let fields = TagFields::from_song(&song, cover);
    tagging_tags::embed_metadata(new, &fields).map_err(write_failed)?;
    if !meta.isrc.is_empty() {
        let _ = isrc::write(new, &meta.isrc);
    }
    let found = lyrics::read_track_lyrics(old, settings, false);
    let plain = found.plain;
    if !plain.is_empty() {
        let lyrics = Lyrics {
            plain: Some(plain),
            synced: None,
        };
        let _ = lyrics::write_to_file(new, &lyrics, settings, None, false);
    }
    Ok(())
}

/// `place_upgrade`: copy `downloaded` in beside `old` with `old`'s tags and
/// date, after [`check_quality`] (with `old_kbps`). `(the new file, its quality
/// figures)`. The old file is not touched; a failure leaves nothing behind.
pub fn place_upgrade(
    old: &Path,
    downloaded: &Path,
    old_kbps: Option<i64>,
    settings: &LrcSettings,
) -> Result<(PathBuf, Value), UpgradeError> {
    if !old.is_file() {
        return Err(UpgradeError::code("missing"));
    }
    if !downloaded.is_file() {
        return Err(UpgradeError::code("transfer_failed"));
    }
    let meta = std::fs::metadata(old)
        .map_err(|error| UpgradeError::new("write_failed", error.to_string()))?;
    let suffix = {
        let downloaded = path_suffix(downloaded);
        if downloaded.is_empty() {
            path_suffix(old)
        } else {
            downloaded
        }
    };
    let stem = old
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_default();
    let staged = old.with_file_name(format!("{stem}{UPGRADE_STAGING_MARKER}.lowbr{suffix}"));
    let cleanup = |error: UpgradeError| -> UpgradeError {
        let _ = std::fs::remove_file(&staged);
        error
    };
    if let Err(error) = std::fs::copy(downloaded, &staged) {
        return Err(cleanup(UpgradeError::new(
            "write_failed",
            error.to_string(),
        )));
    }
    let figures = match check_quality(old, &staged, old_kbps) {
        Ok(figures) => figures,
        Err(error) => return Err(cleanup(error)),
    };
    if let Err(error) = transfer_tags(old, &staged, settings) {
        return Err(cleanup(error));
    }
    if length(&staged) <= 0.0 {
        return Err(cleanup(UpgradeError::code("unreadable")));
    }
    let final_path = target_path(old, &suffix);
    // Never over an existing file (checked again right before).
    if final_path.exists() {
        return Err(cleanup(UpgradeError::new(
            "target_exists",
            file_name_of(&final_path),
        )));
    }
    if let Err(error) = std::fs::rename(&staged, &final_path) {
        return Err(cleanup(UpgradeError::new(
            "write_failed",
            error.to_string(),
        )));
    }
    let synced = sidecar_text(old, settings);
    if !synced.is_empty() {
        let target = lyrics::lrc_path_for(&final_path, settings, None);
        if std::fs::write(&target, synced).is_err() {
            tracing::warn!(file = %old.display(), ".lrc not copied for the new copy");
        }
    }
    // Not "recently added": it is the same song, kept where it was.
    restore_times(&final_path, meta.accessed().ok(), meta.modified().ok());
    Ok((final_path, figures))
}

/// `discard_new_copy`: take a placed copy back out (the merge that should
/// follow it was refused), with its `.lrc`.
pub fn discard_new_copy(path: &Path, settings: &LrcSettings) {
    for sidecar in lyrics::lrc_candidates(path, settings) {
        if sidecar.is_file() && sidecar.file_stem() == path.file_stem() {
            let _ = std::fs::remove_file(&sidecar);
        }
    }
    let _ = std::fs::remove_file(path);
}

/// `discard_transfer`: delete a downloaded copy that was refused (a different
/// song, not better, unreadable), so it doesn't turn up in the library from
/// slskd's folder. Only a file inside slskd's `source_dir` is touched. Whether
/// it was deleted.
pub fn discard_transfer(path: &Path, settings: &Value) -> bool {
    let raw = settings
        .get("source_dir")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (Ok(root), Ok(source)) = (std::fs::canonicalize(raw), std::fs::canonicalize(path)) else {
        return false;
    };
    if raw.trim().is_empty() || path.is_symlink() || !source.is_file() || !source.starts_with(&root)
    {
        return false;
    }
    if std::fs::remove_file(&source).is_err() {
        tracing::warn!(file = %source.display(), "refused copy kept");
        return false;
    }
    tracing::info!(file = %source.display(), "refused copy deleted");
    true
}

// ── Small helpers ───────────────────────────────────────────────────────

/// Python `int(value)`: a whole number from a number or a digit string, else
/// `None` (where Python would raise).
fn as_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().map(|value| value as i64))
            .or_else(|| number.as_f64().map(|value| value.trunc() as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Bool(true) => Some(1),
        Value::Bool(false) => Some(0),
        _ => None,
    }
}

/// Python `bool(value)`: false for null/false/0/""/[]/{}.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `round(value, 1)`.
fn round1(value: f64) -> f64 {
    (value * 10.0).round_ties_even() / 10.0
}

/// A row's value as text (`str(row.get(key) or '')`).
fn row_text(row: &Value, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// A row's value as a whole number (`int(row.get(key) or 0)`).
fn row_int(row: &Value, key: &str) -> i64 {
    as_int(row.get(key)).unwrap_or(0)
}

/// Python `str(detail)[:count]`, counting characters.
fn truncate_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// Python `str(value)` for the scalars that appear here: a string as-is,
/// anything else as its JSON text.
fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `list(value)`: a JSON array's items as text (`settings["avoid_formats"]`).
fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().map(value_text).collect())
        .unwrap_or_default()
}

/// `Path.suffix.lower()`: the extension with its dot, lower-cased.
fn path_suffix(path: &Path) -> String {
    path.extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

/// `Path.name`: the last path component.
fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// `_song_from_tags`: the file's own tags as a [`Song`], from a file's read
/// metadata rather than a catalog row ([`transfer_tags`] passes the metadata
/// here). See `crate::upgrade::song_from_tags`, the catalog-row twin.
fn song_from_metadata(meta: &AudioMetadata) -> Song {
    let artist = meta.artist.clone();
    let mut artists: Vec<String> = artist
        .split(';')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    if artists.is_empty() && !artist.is_empty() {
        artists = vec![artist.clone()];
    }
    Song {
        name: meta.title.clone(),
        artists,
        artist,
        album_name: meta.album.clone(),
        album_artist: Some(meta.album_artist.clone()).filter(|value| !value.is_empty()),
        year: meta.year.clone(),
        track_number: Some(meta.track_number),
        duration: meta.duration as i64,
        explicit: meta.explicit,
        ..Song::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn entry(file: &str, codec: &str, bitrate: i64) -> Entry {
        Entry {
            file: file.to_string(),
            title: "Song".to_string(),
            artist: "A;B".to_string(),
            album: "Album".to_string(),
            duration: 200.0,
            codec: codec.to_string(),
            bitrate,
            size: 4_000_000,
            ..Entry::default()
        }
    }

    #[test]
    fn clamp_threshold_defaults_and_clamps() {
        assert_eq!(clamp_threshold(None), 256);
        assert_eq!(clamp_threshold(Some(&json!("nope"))), 256);
        assert_eq!(clamp_threshold(Some(&json!(10))), 64);
        assert_eq!(clamp_threshold(Some(&json!(1000))), 320);
        assert_eq!(clamp_threshold(Some(&json!(192))), 192);
        // A digit string parses, as Python's int() would.
        assert_eq!(clamp_threshold(Some(&json!("192"))), 192);
    }

    #[test]
    fn kbps_reads_bits_and_never_goes_negative() {
        assert_eq!(kbps(320_000), 320);
        assert_eq!(kbps(128_000), 128);
        assert_eq!(kbps(0), 0);
        assert_eq!(kbps(-5), 0);
    }

    #[test]
    fn is_low_bitrate_skips_lossless_and_unknown() {
        assert!(is_low_bitrate(&entry("a.mp3", "mp3", 128_000), 256));
        assert!(!is_low_bitrate(&entry("a.mp3", "mp3", 320_000), 256));
        assert!(!is_low_bitrate(&entry("a.mp3", "mp3", 0), 256));
        // A flac codec, or a `.flac` name, is never low.
        assert!(!is_low_bitrate(&entry("a.flac", "flac", 100_000), 256));
        assert!(!is_low_bitrate(&entry("a.flac", "mp3", 100_000), 256));
    }

    #[test]
    fn report_rows_filters_sorts_and_shapes() {
        let entries = vec![
            entry("b.mp3", "mp3", 256_000),
            entry("a.mp3", "mp3", 128_000),
            entry("c.m4a", "aac", 96_000),
        ];
        let mut providers = HashMap::new();
        providers.insert("c.m4a".to_string(), "youtube".to_string());
        let rows = report_rows(&entries, 256, &providers);
        assert_eq!(rows.len(), 2);
        // Lowest bitrate first.
        assert_eq!(rows[0]["file"], "c.m4a");
        assert_eq!(rows[1]["file"], "a.mp3");
        assert_eq!(rows[0]["bitrate"], 96);
        assert_eq!(rows[0]["format"], "m4a");
        assert_eq!(rows[0]["source"], "youtube");
        assert_eq!(rows[0]["artist"], "A, B");
        assert_eq!(rows[1]["source"], "");
        assert_eq!(rows[1]["duration"], 200.0);
    }

    #[test]
    fn song_for_entry_splits_artists() {
        let song = song_for_entry(&entry("a.mp3", "mp3", 128_000));
        assert_eq!(song["name"], "Song");
        assert_eq!(song["artists"], json!(["A", "B"]));
        assert_eq!(song["album_name"], "Album");
        assert_eq!(song["duration"], 200);
    }

    #[test]
    fn candidate_id_is_stable_and_peer_specific() {
        let row = json!({"username": "peer", "filename": "x\\Song.mp3"});
        let id = candidate_id(&row);
        assert_eq!(id.len(), 16);
        assert_eq!(id, candidate_id(&row));
        let other = json!({"username": "peer2", "filename": "x\\Song.mp3"});
        assert_ne!(id, candidate_id(&other));
    }

    #[test]
    fn tier_orders_mp3_320_first_and_lossless_last() {
        assert_eq!(tier(&json!({"filename": "a.mp3", "bitRate": 320})), 0);
        assert_eq!(
            tier(&json!({"filename": "a.mp3", "bitRate": 240, "isVariableBitRate": true})),
            0
        );
        assert_eq!(tier(&json!({"filename": "a.mp3", "bitRate": 256})), 1);
        assert_eq!(tier(&json!({"filename": "a.m4a", "bitRate": 256})), 2);
        assert_eq!(tier(&json!({"filename": "a.mp3"})), 3);
        assert_eq!(tier(&json!({"filename": "a.flac", "bitRate": 900})), 4);
    }

    #[test]
    fn acceptable_respects_floor_lossless_and_avoid() {
        let avoid = HashSet::new();
        assert!(acceptable(
            &json!({"filename": "a.mp3", "bitRate": 320}),
            128,
            false,
            &avoid
        ));
        // Not better than the file it replaces.
        assert!(!acceptable(
            &json!({"filename": "a.mp3", "bitRate": 128}),
            128,
            false,
            &avoid
        ));
        // A lossless copy only when asked for.
        assert!(!acceptable(
            &json!({"filename": "a.flac"}),
            128,
            false,
            &avoid
        ));
        assert!(acceptable(
            &json!({"filename": "a.flac"}),
            128,
            true,
            &avoid
        ));
        // A file that lists no bitrate is allowed.
        assert!(acceptable(
            &json!({"filename": "a.mp3"}),
            128,
            false,
            &avoid
        ));
        // An avoided format is never offered.
        let avoid: HashSet<String> = ["m4a".to_string()].into_iter().collect();
        assert!(!acceptable(
            &json!({"filename": "a.m4a", "bitRate": 320}),
            128,
            false,
            &avoid
        ));
    }

    #[test]
    fn pick_candidates_orders_dedupes_and_limits() {
        let ranked = vec![
            json!({"username": "p1", "filename": "x/a.mp3", "bitRate": 256, "match_score": 90}),
            json!({"username": "p2", "filename": "y/b.mp3", "bitRate": 320, "match_score": 80}),
            // Same peer and name as the first: listed once.
            json!({"username": "p1", "filename": "x/a.mp3", "bitRate": 256, "match_score": 90}),
            // Too low a match to be offered.
            json!({"username": "p3", "filename": "z/c.mp3", "bitRate": 320, "match_score": 10}),
        ];
        let picked = pick_candidates(&ranked, 128, false, 50, CANDIDATE_LIMIT, &HashSet::new());
        assert_eq!(picked.len(), 2);
        // The 320 MP3 (tier 0) comes first.
        assert_eq!(picked[0]["username"], "p2");
        assert_eq!(picked[1]["username"], "p1");
    }

    #[test]
    fn public_candidate_shapes_the_page_row() {
        let row = json!({
            "username": "peer",
            "filename": "Music\\Album\\Song.mp3",
            "bitRate": 320,
            "size": 8_000_000,
            "length": "3:20",
            "match_score": 95,
            "queueLength": 2,
        });
        let candidate = public_candidate(&row, 205.0);
        assert_eq!(candidate["name"], "Song.mp3");
        assert_eq!(candidate["folder"], "Album");
        assert_eq!(candidate["format"], "mp3");
        assert_eq!(candidate["bitrate"], 320);
        assert_eq!(candidate["duration"], 200);
        assert_eq!(candidate["duration_diff"], -5);
        assert_eq!(candidate["best"], true);
        assert_eq!(candidate["free_slot"], true);
    }

    #[test]
    fn responses_with_slots_marks_every_file() {
        let responses = vec![json!({
            "username": "peer",
            "hasFreeUploadSlot": true,
            "queueLength": 3,
            "files": [{"filename": "a.mp3"}, {"filename": "b.mp3"}],
        })];
        let marked = responses_with_slots(&responses);
        let files = marked[0]["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["hasFreeUploadSlot"], true);
        assert_eq!(files[0]["queueLength"], 3);
    }

    #[test]
    fn note_miss_keeps_the_furthest_reason() {
        let mut why = json!({});
        note_miss(Some(&mut why), "no_results", "nobody had it");
        note_miss(Some(&mut why), "search_failed", "timed out");
        // search_failed is nearer the start, so no_results stays.
        assert_eq!(why["reason"], "no_results");
        note_miss(Some(&mut why), "not_better", "none better");
        assert_eq!(why["reason"], "not_better");
        assert_eq!(why["detail"], "none better");
    }

    #[test]
    fn reject_rows_collects_reasons_for_good_matches() {
        let ranked = vec![
            json!({"username": "p", "filename": "a.mp3", "match_score": 90}),
            json!({"username": "p", "filename": "a-live.mp3", "match_score": 90}),
            json!({"username": "p", "filename": "b.mp3", "match_score": 10}),
        ];
        let reject = |row: &Value| -> String {
            if row_text(row, "filename").contains("live") {
                "live".to_string()
            } else {
                String::new()
            }
        };
        let (kept, reasons) = reject_rows(&ranked, Some(&reject), 50);
        assert_eq!(kept.len(), 2);
        assert_eq!(reasons, vec!["live".to_string()]);
    }

    #[test]
    fn why_not_picked_explains_each_branch() {
        let avoid = HashSet::new();
        assert_eq!(
            why_not_picked(&[], 128, false, 50, &avoid),
            ("no_match".to_string(), String::new())
        );
        let low = vec![json!({"filename": "a.mp3", "match_score": 10})];
        assert_eq!(
            why_not_picked(&low, 128, false, 50, &avoid),
            (
                "low_confidence".to_string(),
                "best match 10, needs 50".to_string()
            )
        );
        let better = vec![json!({"filename": "a.mp3", "bitRate": 320, "match_score": 90})];
        assert_eq!(
            why_not_picked(&better, 128, false, 50, &avoid),
            (
                "not_better".to_string(),
                "none better than 128 kbps".to_string()
            )
        );
        let filtered = vec![json!({"filename": "a.xyz", "match_score": 90})];
        assert_eq!(
            why_not_picked(&filtered, 128, false, 50, &avoid),
            (
                "quality_filtered".to_string(),
                "1 matching files".to_string()
            )
        );
    }

    #[test]
    fn target_path_avoids_the_old_path() {
        let dir = tempdir();
        let old = dir.join("Song.mp3");
        std::fs::write(&old, b"x").unwrap();
        // Same format: a `(HQ)` copy beside it.
        let same = target_path(&old, ".mp3");
        assert_eq!(same.file_name().unwrap(), "Song (HQ).mp3");
        // A different, free format takes the plain name.
        let other = target_path(&old, ".flac");
        assert_eq!(other.file_name().unwrap(), "Song.flac");
        // With that name taken, a `(HQ)` copy is used.
        std::fs::write(dir.join("Song.flac"), b"x").unwrap();
        let taken = target_path(&old, ".flac");
        assert_eq!(taken.file_name().unwrap(), "Song (HQ).flac");
        // And a second `(HQ)` copy gets a number.
        std::fs::write(dir.join("Song (HQ).flac"), b"x").unwrap();
        let numbered = target_path(&old, ".flac");
        assert_eq!(numbered.file_name().unwrap(), "Song (HQ) 2.flac");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_quality_reports_the_figures() {
        let dir = tempdir();
        let old = dir.join("old.mp3");
        let new = dir.join("new.mp3");
        std::fs::write(&old, b"x").unwrap();
        std::fs::write(&new, b"x").unwrap();
        // Both unreadable: the new copy can't be trusted.
        let error = check_quality(&old, &new, None).unwrap_err();
        assert_eq!(error.code, "unreadable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A unique scratch directory under the system temp dir.
    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "downtify-low-bitrate-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
