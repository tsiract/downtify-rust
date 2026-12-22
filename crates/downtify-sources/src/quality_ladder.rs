//! The slskd quality ladder: sound-quality bands crossed with a format order.
//!
//! Port of `downtify/sources/quality_ladder.py`. Pure helpers, no I/O. A
//! [`Ladder`] sorts a search result into a *band* by its bitrate in MP3 terms
//! (other formats are scaled by a factor, or by a per-format override), and a
//! download walks the ticked bands in three steps: the **normal** step, the
//! **last resort** step (after the *harder* line) and the **backup** step
//! (after the *YouTube* line).

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::audio_formats;

/// Best to worst; `unknown` is a file with no usable bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Band {
    Lossless,
    High,
    Mid,
    Low,
    Poor,
    Trash,
    Unknown,
}

/// Every band, best first.
pub const BANDS: [Band; 7] = [
    Band::Lossless,
    Band::High,
    Band::Mid,
    Band::Low,
    Band::Poor,
    Band::Trash,
    Band::Unknown,
];

/// Bands with a bitrate floor, best first.
const FLOOR_BANDS: [Band; 5] = [Band::High, Band::Mid, Band::Low, Band::Poor, Band::Trash];

/// Formats that are lossless whatever their bitrate.
pub const LOSSLESS_FORMATS: [&str; 5] = ["flac", "wav", "aiff", "ape", "wv"];

/// Formats a ladder can list (MP3 is not in `FORMATS`; it is the base).
pub const LADDER_FORMATS: [&str; 9] = [
    "mp3", "flac", "wav", "aiff", "ape", "wv", "m4a", "ogg", "opus",
];

/// A `.m4a` above this many kbps is ALAC (lossless), not AAC.
const M4A_LOSSLESS_KBPS: i64 = 500;
/// A VBR file passes a floor at this share of it.
const VBR_FLOOR_SHARE: f64 = 0.85;

/// The three download steps a ladder walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Normal,
    LastResort,
    Backup,
}

/// Every step, in order.
pub const STEPS: [Step; 3] = [Step::Normal, Step::LastResort, Step::Backup];

impl Band {
    /// The band's name, as it appears in a saved ladder.
    pub fn as_str(self) -> &'static str {
        match self {
            Band::Lossless => "lossless",
            Band::High => "high",
            Band::Mid => "mid",
            Band::Low => "low",
            Band::Poor => "poor",
            Band::Trash => "trash",
            Band::Unknown => "unknown",
        }
    }

    /// The band named `name`, or `None`.
    pub fn parse(name: &str) -> Option<Band> {
        BANDS.into_iter().find(|band| band.as_str() == name)
    }

    /// The band's position in [`BANDS`] (best is `0`).
    fn index(self) -> usize {
        self as usize
    }
}

impl Step {
    /// The step's name.
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Normal => "normal",
            Step::LastResort => "last_resort",
            Step::Backup => "backup",
        }
    }

    /// The step named `name`, or `None`.
    pub fn parse(name: &str) -> Option<Step> {
        STEPS.into_iter().find(|step| step.as_str() == name)
    }
}

/// Which bands are ticked, keyed by band.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bands {
    pub lossless: bool,
    pub high: bool,
    pub mid: bool,
    pub low: bool,
    pub poor: bool,
    pub trash: bool,
    pub unknown: bool,
}

impl Bands {
    /// Whether `band` is ticked.
    pub fn get(&self, band: Band) -> bool {
        match band {
            Band::Lossless => self.lossless,
            Band::High => self.high,
            Band::Mid => self.mid,
            Band::Low => self.low,
            Band::Poor => self.poor,
            Band::Trash => self.trash,
            Band::Unknown => self.unknown,
        }
    }

    /// Tick or untick `band`.
    pub fn set(&mut self, band: Band, value: bool) {
        match band {
            Band::Lossless => self.lossless = value,
            Band::High => self.high = value,
            Band::Mid => self.mid = value,
            Band::Low => self.low = value,
            Band::Poor => self.poor = value,
            Band::Trash => self.trash = value,
            Band::Unknown => self.unknown = value,
        }
    }

    /// Whether any band is ticked.
    pub fn any(&self) -> bool {
        BANDS.into_iter().any(|band| self.get(band))
    }
}

impl Default for Bands {
    fn default() -> Self {
        Self {
            lossless: false,
            high: true,
            mid: true,
            low: true,
            poor: true,
            trash: false,
            unknown: false,
        }
    }
}

/// The minimum bitrate (in MP3 terms) each floored band asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BandFloors {
    pub high: i64,
    pub mid: i64,
    pub low: i64,
    pub poor: i64,
    pub trash: i64,
}

impl BandFloors {
    fn get(&self, band: Band) -> i64 {
        match band {
            Band::High => self.high,
            Band::Mid => self.mid,
            Band::Low => self.low,
            Band::Poor => self.poor,
            Band::Trash => self.trash,
            _ => 0,
        }
    }

    fn set(&mut self, band: Band, value: i64) {
        match band {
            Band::High => self.high = value,
            Band::Mid => self.mid = value,
            Band::Low => self.low = value,
            Band::Poor => self.poor = value,
            Band::Trash => self.trash = value,
            _ => {}
        }
    }
}

impl Default for BandFloors {
    fn default() -> Self {
        Self {
            high: 300,
            mid: 240,
            low: 180,
            poor: 96,
            trash: 0,
        }
    }
}

/// A complete quality ladder: which bands are ticked, the two lines that
/// separate the steps, the formats accepted, the floors and the ordering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ladder {
    pub bands: Bands,
    pub harder_after: Band,
    pub youtube_after: Band,
    pub formats: Vec<String>,
    pub band_floors: BandFloors,
    pub format_overrides: BTreeMap<String, BTreeMap<String, i64>>,
    /// `quality` (band first) or `format` (format first).
    pub order: String,
    pub prefer_bitrate: bool,
    pub search_harder: bool,
    pub harder_timeout_seconds: i64,
    pub backup_timeout_seconds: i64,
}

/// The ladder a fresh install uses.
pub fn default_ladder() -> Ladder {
    Ladder {
        bands: Bands::default(),
        harder_after: Band::Mid,
        youtube_after: Band::Low,
        formats: ["mp3", "m4a", "ogg", "opus"]
            .into_iter()
            .map(String::from)
            .collect(),
        band_floors: BandFloors::default(),
        format_overrides: BTreeMap::new(),
        order: "quality".to_string(),
        prefer_bitrate: false,
        search_harder: true,
        harder_timeout_seconds: 300,
        backup_timeout_seconds: 180,
    }
}

/// `raw` as a complete ladder: defaults filled in, lines clamped so the harder
/// line is never below the YouTube line.
///
/// Errors when nothing could ever be downloaded (no band ticked or no format
/// listed).
pub fn normalize_ladder(raw: &Value) -> Result<Ladder, String> {
    let src = raw.as_object();
    let default = default_ladder();

    // Bands: keep the ticked subset, defaulting each missing band.
    let raw_bands = field(src, "bands").and_then(Value::as_object);
    let mut bands = Bands::default();
    for band in BANDS {
        let fallback = Bands::default().get(band);
        bands.set(
            band,
            to_bool(raw_bands.and_then(|m| m.get(band.as_str())), fallback),
        );
    }

    // Formats: a string is comma-split; a list is read item by item.
    let raw_formats = src.and_then(|obj| obj.get("formats"));
    let items: Vec<Value> = match raw_formats {
        None => default
            .formats
            .iter()
            .map(|f| Value::String(f.clone()))
            .collect(),
        Some(Value::String(text)) => text
            .split(',')
            .map(|piece| Value::String(piece.to_string()))
            .collect(),
        Some(Value::Array(values)) => values.clone(),
        Some(_) => Vec::new(),
    };
    let mut formats: Vec<String> = Vec::new();
    for item in &items {
        let format = clean_format(item);
        if LADDER_FORMATS.contains(&format.as_str()) && !formats.contains(&format) {
            formats.push(format);
        }
    }

    // Floors, then clamped so a lower band never asks for more than the one above.
    let raw_floors = field(src, "band_floors").and_then(Value::as_object);
    let mut floors = BandFloors::default();
    for band in FLOOR_BANDS {
        let fallback = BandFloors::default().get(band);
        let value = match raw_floors.and_then(|m| m.get(band.as_str())) {
            Some(value) => to_int(Some(value), fallback, 0),
            None => fallback,
        };
        floors.set(band, value);
    }
    for pair in FLOOR_BANDS.windows(2) {
        let clamped = floors.get(pair[1]).min(floors.get(pair[0]));
        floors.set(pair[1], clamped);
    }

    // Per-format floors.
    let mut overrides: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    if let Some(map) = field(src, "format_overrides").and_then(Value::as_object) {
        for (raw_format, per_band) in map {
            let name = clean_format(&Value::String(raw_format.clone()));
            if !LADDER_FORMATS.contains(&name.as_str()) {
                continue;
            }
            let Some(per_band) = per_band.as_object() else {
                continue;
            };
            let mut clean: BTreeMap<String, i64> = BTreeMap::new();
            for (band_name, value) in per_band {
                let Some(band) = Band::parse(band_name) else {
                    continue;
                };
                if !FLOOR_BANDS.contains(&band) || !truthy(value) {
                    continue;
                }
                clean.insert(band.as_str().to_string(), to_int(Some(value), 0, 0));
            }
            if !clean.is_empty() {
                overrides.insert(name, clean);
            }
        }
    }

    let harder = field(src, "harder_after")
        .and_then(Value::as_str)
        .and_then(Band::parse)
        .unwrap_or(Band::Mid);
    let mut youtube = field(src, "youtube_after")
        .and_then(Value::as_str)
        .and_then(Band::parse)
        .unwrap_or(Band::Low);
    if youtube.index() < harder.index() {
        youtube = harder;
    }

    let ladder = Ladder {
        bands,
        harder_after: harder,
        youtube_after: youtube,
        formats,
        band_floors: floors,
        format_overrides: overrides,
        order: if field(src, "order").and_then(Value::as_str) == Some("format") {
            "format".to_string()
        } else {
            "quality".to_string()
        },
        prefer_bitrate: to_bool(field(src, "prefer_bitrate"), false),
        search_harder: to_bool(field(src, "search_harder"), default.search_harder),
        harder_timeout_seconds: to_int(
            field(src, "harder_timeout_seconds"),
            default.harder_timeout_seconds,
            1,
        ),
        backup_timeout_seconds: to_int(
            field(src, "backup_timeout_seconds"),
            default.backup_timeout_seconds,
            1,
        ),
    };

    if ladder.formats.is_empty() {
        return Err("Pick at least one format for the ladder.".to_string());
    }
    if !ladder.bands.any() {
        return Err("Tick at least one quality band for the ladder.".to_string());
    }
    Ok(ladder)
}

/// The ticked bands of each step, best band first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Steps {
    pub normal: Vec<Band>,
    pub last_resort: Vec<Band>,
    pub backup: Vec<Band>,
}

/// Split a ladder's ticked bands into the three download steps.
pub fn steps(ladder: &Ladder) -> Steps {
    let harder = ladder.harder_after.index();
    let youtube = ladder.youtube_after.index();
    let mut out = Steps {
        normal: Vec::new(),
        last_resort: Vec::new(),
        backup: Vec::new(),
    };
    for (index, band) in BANDS.into_iter().enumerate() {
        if !ladder.bands.get(band) {
            continue;
        }
        if index <= harder {
            out.normal.push(band);
        } else if index <= youtube {
            out.last_resort.push(band);
        } else {
            out.backup.push(band);
        }
    }
    out
}

/// The band of `file_row`, or `None` when its format is not one of the
/// ladder's formats.
pub fn classify(file_row: &Value, ladder: &Ladder) -> Option<Band> {
    let format = format_of_row(file_row);
    if format.is_empty() || !ladder.formats.contains(&format) {
        return None;
    }
    let bitrate = bitrate(file_row);
    if LOSSLESS_FORMATS.contains(&format.as_str()) {
        return Some(Band::Lossless);
    }
    if format == "m4a" && bitrate > M4A_LOSSLESS_KBPS {
        return Some(Band::Lossless);
    }
    if bitrate <= 0 {
        return Some(Band::Unknown);
    }
    let vbr = field_of_row(file_row, "isVariableBitRate").is_some_and(truthy);
    let factor = format_factor(&format);
    let overrides = ladder.format_overrides.get(&format);
    for band in FLOOR_BANDS {
        let mut floor = match overrides.and_then(|m| m.get(band.as_str())) {
            Some(value) => *value as f64,
            None => ladder.band_floors.get(band) as f64 / factor,
        };
        if vbr {
            floor *= VBR_FLOOR_SHARE;
        }
        if bitrate as f64 >= floor - 1e-9 {
            return Some(band);
        }
    }
    Some(Band::Trash)
}

/// The rows of `ranked` that belong to `step`, in download order.
///
/// Rows in a globally avoided format are dropped. Within one band and format
/// the better match comes first (or the higher bitrate with `prefer_bitrate`).
pub fn order_for_step<'a>(
    ranked: &'a [Value],
    ladder: &Ladder,
    step: Step,
    avoid: &HashSet<String>,
) -> Vec<&'a Value> {
    let all = steps(ladder);
    let wanted = match step {
        Step::Normal => &all.normal,
        Step::LastResort => &all.last_resort,
        Step::Backup => &all.backup,
    };

    let mut keyed: Vec<([f64; 4], &Value)> = Vec::new();
    for row in ranked {
        let Some(band) = classify(row, ladder) else {
            continue;
        };
        if !wanted.contains(&band) {
            continue;
        }
        let ext = extension(field_of_row(row, "filename"));
        let format = format_of_row(row);
        if avoid.contains(&ext) || avoid.contains(&format) {
            continue;
        }
        let score = match_score(row);
        let bitrate = bitrate(row) as f64;
        let rank = if ladder.prefer_bitrate {
            [-bitrate, -score]
        } else {
            [-score, -bitrate]
        };
        let band_index = band.index() as f64;
        let format_index = ladder
            .formats
            .iter()
            .position(|name| *name == format)
            .map(|index| index as f64)
            .unwrap_or(f64::MAX);
        let key = if ladder.order == "format" {
            [format_index, band_index, rank[0], rank[1]]
        } else {
            [band_index, format_index, rank[0], rank[1]]
        };
        keyed.push((key, row));
    }
    keyed.sort_by(|a, b| compare_keys(&a.0, &b.0));
    keyed.into_iter().map(|(_, row)| row).collect()
}

/// The best band among `ranked` (ticked or not), or `None`. Rows in a globally
/// avoided format don't count, so the answer never names a file that could not
/// be downloaded anyway.
pub fn best_band_seen(ranked: &[Value], ladder: &Ladder, avoid: &HashSet<String>) -> Option<Band> {
    let mut best: Option<usize> = None;
    for row in ranked {
        let ext = extension(field_of_row(row, "filename"));
        let format = format_of_row(row);
        if avoid.contains(&ext) || avoid.contains(&format) {
            continue;
        }
        if let Some(band) = classify(row, ladder) {
            let index = band.index();
            best = Some(best.map_or(index, |current| current.min(index)));
        }
    }
    best.map(|index| BANDS[index])
}

/// The quality keys of versions before the ladder. A saved slskd block with
/// none of them never had quality settings to migrate.
pub const LEGACY_QUALITY_KEYS: [&str; 9] = [
    "extensions",
    "extensions_whitelist",
    "strict_format_priority",
    "min_bitrate",
    "advanced",
    "unknown_bitrate",
    "format_min_bitrate",
    "max_bitrate",
    "prefer_bitrate",
];

/// A ladder that accepts the same files as the old quality settings
/// (`extensions`, `min_bitrate`, the fine-tune fields), so a user who never
/// touches the ladder sees no change.
pub fn ladder_from_legacy(raw_slskd: &Value) -> Ladder {
    let src = raw_slskd.as_object();
    let strict = to_bool(field(src, "strict_format_priority"), false);
    let whitelist = to_bool(field(src, "extensions_whitelist"), false);
    let advanced = to_bool(field(src, "advanced"), false);
    let general = to_int(field(src, "min_bitrate"), 256, 0);
    let formats = legacy_formats(src, whitelist);

    let mut per_format: BTreeMap<String, i64> = BTreeMap::new();
    let mut explicit: HashSet<String> = HashSet::new();
    if advanced && let Some(map) = field(src, "format_min_bitrate").and_then(Value::as_object) {
        for (ext, value) in map {
            let format = clean_format(&Value::String(ext.clone()));
            if formats.contains(&format) && truthy(value) {
                per_format.insert(format.clone(), to_int(Some(value), general, 0));
                explicit.insert(format);
            }
        }
    }

    let lossy: Vec<String> = formats
        .iter()
        .filter(|format| !LOSSLESS_FORMATS.contains(&format.as_str()))
        .cloned()
        .collect();
    let legacy_floor: BTreeMap<String, i64> = lossy
        .iter()
        .map(|format| {
            (
                format.clone(),
                per_format.get(format).copied().unwrap_or(general),
            )
        })
        .collect();
    let base = legacy_floor.values().copied().min();

    let mut bands = Bands {
        lossless: false,
        high: false,
        mid: false,
        low: false,
        poor: false,
        trash: false,
        unknown: false,
    };
    let mut floors = BandFloors::default();
    if let Some(base) = base {
        let lowest = if base == 0 {
            Band::Trash
        } else {
            let mut lowest = Band::Poor;
            for band in &FLOOR_BANDS[..FLOOR_BANDS.len() - 1] {
                if BandFloors::default().get(*band) <= base {
                    lowest = *band;
                    break;
                }
            }
            lowest
        };
        floors.set(lowest, base);
        for band in FLOOR_BANDS {
            bands.set(band, true);
            if band == lowest {
                break;
            }
        }
    }
    let ticked_floor_bands: Vec<Band> = FLOOR_BANDS
        .into_iter()
        .filter(|band| bands.get(*band))
        .collect();

    let mut overrides: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for format in &lossy {
        let natural = base.is_some_and(|base| {
            (legacy_floor[format] as f64 * format_factor(format) - base as f64).abs() < 1e-9
        });
        if explicit.contains(format) || !natural {
            let mut per_band = BTreeMap::new();
            for band in &ticked_floor_bands {
                per_band.insert(band.as_str().to_string(), legacy_floor[format]);
            }
            overrides.insert(format.clone(), per_band);
        }
    }

    let max_bitrate = if advanced {
        to_int(field(src, "max_bitrate"), 0, 0)
    } else {
        0
    };
    // A cap on the bitrate exists to skip lossless audio: it stays off.
    bands.lossless = max_bitrate == 0
        && (formats
            .iter()
            .any(|format| LOSSLESS_FORMATS.contains(&format.as_str()))
            || formats.contains(&"m4a".to_string()));

    let mut mode = match field(src, "unknown_bitrate") {
        Some(value) if truthy(value) => value_text(value).trim().to_ascii_lowercase(),
        _ => "auto".to_string(),
    };
    if !advanced || !["auto", "allow", "reject"].contains(&mode.as_str()) {
        mode = "auto".to_string();
    }
    bands.unknown = mode == "allow" || (mode == "auto" && !(strict && general > 0));

    let line = if bands.unknown {
        Band::Unknown
    } else {
        BANDS
            .into_iter()
            .rev()
            .find(|band| bands.get(*band))
            .unwrap_or(Band::Lossless)
    };

    normalize_ladder(&serde_json::json!({
        "bands": bands,
        "harder_after": line,
        "youtube_after": line,
        "formats": formats,
        "band_floors": floors,
        "format_overrides": overrides,
        "order": if strict { "format" } else { "quality" },
        "prefer_bitrate": advanced && to_bool(field(src, "prefer_bitrate"), false),
        "search_harder": false,
    }))
    .expect("a legacy ladder always has one band and one format")
}

static WARNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// The saved ladder of the slskd settings, or one migrated from the old quality
/// settings when there is none or it is unusable (not an object, or nothing
/// could be downloaded with it). The fallback is logged once per distinct bad
/// value. Settings with neither a ladder nor any old quality key (a new
/// install) get [`default_ladder`].
pub fn effective_ladder(raw_slskd: &Value) -> Ladder {
    let src = raw_slskd.as_object();
    if let Some(saved) = field(src, "ladder")
        && truthy(saved)
    {
        if saved.is_object() {
            match normalize_ladder(saved) {
                Ok(ladder) => return ladder,
                Err(reason) => warn_ignored(saved, &reason),
            }
        } else {
            warn_ignored(saved, "it is not an object");
        }
    }

    let has_legacy =
        src.is_some_and(|obj| LEGACY_QUALITY_KEYS.iter().any(|key| obj.contains_key(*key)));
    if !has_legacy {
        return default_ladder();
    }
    ladder_from_legacy(raw_slskd)
}

fn warn_ignored(saved: &Value, reason: &str) {
    let key = saved.to_string();
    let mut warned = WARNED.lock().unwrap_or_else(|err| err.into_inner());
    if warned.insert(key) {
        tracing::warn!(
            "Ignoring the saved slskd ladder ({reason}); using the old quality settings instead"
        );
    }
}

/// The formats a legacy slskd block accepts.
fn legacy_formats(raw: Option<&Map<String, Value>>, whitelist: bool) -> Vec<String> {
    let items: Vec<Value> = match raw.and_then(|obj| obj.get("extensions")) {
        Some(Value::String(text)) => text
            .split(',')
            .map(|piece| Value::String(piece.to_string()))
            .collect(),
        Some(Value::Array(values)) => values.clone(),
        _ => Vec::new(),
    };
    let items = if items.iter().any(|item| !value_text(item).trim().is_empty()) {
        items
    } else {
        vec![
            Value::String("mp3".to_string()),
            Value::String("flac".to_string()),
        ]
    };

    let mut listed: Vec<String> = Vec::new();
    for item in &items {
        let format = clean_format(item);
        if LADDER_FORMATS.contains(&format.as_str()) && !listed.contains(&format) {
            listed.push(format);
        }
    }
    if whitelist {
        return if listed.is_empty() {
            vec!["mp3".to_string()]
        } else {
            listed
        };
    }
    for format in LADDER_FORMATS {
        if !listed.contains(&format.to_string()) {
            listed.push(format.to_string());
        }
    }
    listed
}

/// `str(raw or '')`, lowercased, with a leading dot stripped, resolved to a
/// canonical format name.
fn clean_format(raw: &Value) -> String {
    let name = if truthy(raw) {
        value_text(raw)
    } else {
        String::new()
    };
    let name = name.trim().to_ascii_lowercase();
    let name = name.trim_start_matches('.');
    if name == "mp3" {
        return "mp3".to_string();
    }
    let format = audio_formats::format_of_extension(name);
    if format.is_empty() {
        name.to_string()
    } else {
        format.to_string()
    }
}

/// `Path(str(filename or '').replace('\\', '/')).suffix`, lowercased, with
/// every non-alphanumeric character removed.
fn extension(filename: Option<&Value>) -> String {
    let text = match filename {
        Some(value) if truthy(value) => value_text(value),
        _ => String::new(),
    };
    let text = text.replace('\\', "/");
    Path::new(&text)
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// The format of a search-result row (empty when unknown).
fn format_of_row(row: &Value) -> String {
    let ext = extension(field_of_row(row, "filename"));
    if ext == "mp3" {
        "mp3".to_string()
    } else {
        audio_formats::format_of_extension(&ext).to_string()
    }
}

/// The bitrate of a search-result row, in kbps (`bitRate`, else `bitrate`).
fn bitrate(row: &Value) -> i64 {
    let value = row.get("bitRate").or_else(|| row.get("bitrate"));
    to_int(value, 0, 0)
}

/// The `match_score` of a search-result row, or `0.0`.
fn match_score(row: &Value) -> f64 {
    match row.get("match_score") {
        None | Some(Value::Null) => 0.0,
        Some(value) => to_float(value).unwrap_or(0.0),
    }
}

/// One kbps of `format` sounds like this many kbps of MP3.
fn format_factor(format: &str) -> f64 {
    match format {
        "opus" => 1.6,
        _ => 1.0,
    }
}

/// `row[key]`, or `None`.
fn field_of_row<'a>(row: &'a Value, key: &str) -> Option<&'a Value> {
    row.get(key)
}

/// `src[key]`, or `None`.
fn field<'a>(src: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    src.and_then(|obj| obj.get(key))
}

fn to_bool(value: Option<&Value>, default: bool) -> bool {
    match value {
        None | Some(Value::Null) => default,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Some(other) => truthy(other),
    }
}

fn to_int(value: Option<&Value>, default: i64, minimum: i64) -> i64 {
    match to_float_opt(value) {
        Some(number) => (number as i64).max(minimum),
        None => default,
    }
}

fn to_float(value: &Value) -> Option<f64> {
    to_float_opt(Some(value))
}

fn to_float_opt(value: Option<&Value>) -> Option<f64> {
    let number = match value? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        Value::Bool(flag) => {
            if *flag {
                1.0
            } else {
                0.0
            }
        }
        _ => return None,
    };
    number.is_finite().then_some(number)
}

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

/// `str(value)` for the scalar JSON values a settings block holds.
fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => if *flag { "True" } else { "False" }.to_string(),
        _ => String::new(),
    }
}

fn compare_keys(a: &[f64; 4], b: &[f64; 4]) -> Ordering {
    for index in 0..4 {
        let ordering = a[index].total_cmp(&b[index]);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(filename: &str, bitrate: i64) -> Value {
        json!({ "filename": filename, "bitRate": bitrate })
    }

    #[test]
    fn default_ladder_matches_the_documented_defaults() {
        let ladder = default_ladder();
        assert_eq!(
            ladder.formats,
            vec!["mp3", "m4a", "ogg", "opus"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
        assert_eq!(ladder.harder_after, Band::Mid);
        assert_eq!(ladder.youtube_after, Band::Low);
        assert!(ladder.bands.high && ladder.bands.mid && ladder.bands.low && ladder.bands.poor);
        assert!(!ladder.bands.lossless && !ladder.bands.trash && !ladder.bands.unknown);
    }

    #[test]
    fn normalize_fills_defaults_and_rejects_empty() {
        let ladder = normalize_ladder(&json!({})).expect("defaults are valid");
        assert_eq!(ladder, default_ladder());

        assert_eq!(
            normalize_ladder(&json!({ "formats": [] })).unwrap_err(),
            "Pick at least one format for the ladder."
        );
        assert_eq!(
            normalize_ladder(
                &json!({ "bands": { "high": false, "mid": false, "low": false, "poor": false } })
            )
            .unwrap_err(),
            "Tick at least one quality band for the ladder."
        );
    }

    #[test]
    fn youtube_line_never_precedes_the_harder_line() {
        let ladder = normalize_ladder(&json!({
            "harder_after": "poor",
            "youtube_after": "high",
        }))
        .expect("valid");
        assert_eq!(ladder.harder_after, Band::Poor);
        assert_eq!(ladder.youtube_after, Band::Poor);
    }

    #[test]
    fn floors_only_go_down_the_list() {
        let ladder = normalize_ladder(&json!({
            "band_floors": { "high": 100, "mid": 320, "low": 200, "poor": 300, "trash": 50 },
        }))
        .expect("valid");
        assert_eq!(ladder.band_floors.high, 100);
        assert_eq!(ladder.band_floors.mid, 100);
        assert_eq!(ladder.band_floors.low, 100);
        assert_eq!(ladder.band_floors.poor, 100);
        assert_eq!(ladder.band_floors.trash, 50);
    }

    #[test]
    fn classify_sorts_by_band_with_the_format_factor_and_lossless_rules() {
        let ladder = default_ladder();
        // The default ladder lists mp3/m4a/ogg/opus, so flac is not classified.
        assert_eq!(classify(&row("a.flac", 0), &ladder), None);
        assert_eq!(classify(&row("a.wma", 320), &ladder), None);
        // An .m4a above 500 kbps is ALAC, which is lossless.
        assert_eq!(classify(&row("a.m4a", 600), &ladder), Some(Band::Lossless));
        assert_eq!(classify(&row("a.mp3", 320), &ladder), Some(Band::High));
        assert_eq!(classify(&row("a.mp3", 240), &ladder), Some(Band::Mid));
        assert_eq!(classify(&row("a.mp3", 180), &ladder), Some(Band::Low));
        assert_eq!(classify(&row("a.mp3", 96), &ladder), Some(Band::Poor));
        assert_eq!(classify(&row("a.mp3", 64), &ladder), Some(Band::Trash));
        assert_eq!(classify(&row("a.mp3", 0), &ladder), Some(Band::Unknown));
        // Opus reaches a floor at 1.6x, so 180 kbps clears the "mid" 240 floor.
        assert_eq!(classify(&row("a.opus", 180), &ladder), Some(Band::Mid));
        // Once a lossless format is listed it classifies as "lossless".
        let with_flac = normalize_ladder(&json!({ "formats": ["flac", "mp3"] })).expect("valid");
        assert_eq!(
            classify(&row("a.flac", 0), &with_flac),
            Some(Band::Lossless)
        );
    }

    #[test]
    fn vbr_files_pass_a_floor_at_a_share_of_it() {
        let ladder = default_ladder();
        let mut vbr = row("a.mp3", 260);
        vbr["isVariableBitRate"] = json!(true);
        // 260 >= 300 * 0.85 = 255, so a VBR file still reaches "high".
        assert_eq!(classify(&vbr, &ladder), Some(Band::High));
        assert_eq!(classify(&row("a.mp3", 260), &ladder), Some(Band::Mid));
    }

    #[test]
    fn steps_split_on_the_two_lines() {
        let ladder = default_ladder();
        let split = steps(&ladder);
        // harder_after = mid, youtube_after = low; the ticked bands are
        // high/mid/low/poor, so poor lands in the backup step.
        assert_eq!(split.normal, vec![Band::High, Band::Mid]);
        assert_eq!(split.last_resort, vec![Band::Low]);
        assert_eq!(split.backup, vec![Band::Poor]);
    }

    #[test]
    fn order_for_step_ranks_by_score_then_bitrate() {
        let ladder = default_ladder();
        let ranked = vec![
            json!({ "filename": "low.mp3", "bitRate": 256, "match_score": 0.9 }),
            json!({ "filename": "high.mp3", "bitRate": 320, "match_score": 0.9 }),
            json!({ "filename": "best.mp3", "bitRate": 320, "match_score": 0.95 }),
        ];
        let ordered: Vec<&str> = order_for_step(&ranked, &ladder, Step::Normal, &HashSet::new())
            .iter()
            .map(|row| row["filename"].as_str().unwrap())
            .collect();
        assert_eq!(ordered, vec!["best.mp3", "high.mp3", "low.mp3"]);
    }

    #[test]
    fn order_for_step_drops_avoided_formats() {
        let ladder = default_ladder();
        let ranked = vec![row("a.m4a", 320), row("a.mp3", 320)];
        let mut avoid = HashSet::new();
        avoid.insert("m4a".to_string());
        let ordered: Vec<&str> = order_for_step(&ranked, &ladder, Step::Normal, &avoid)
            .iter()
            .map(|row| row["filename"].as_str().unwrap())
            .collect();
        assert_eq!(ordered, vec!["a.mp3"]);
    }

    #[test]
    fn best_band_seen_prefers_the_strongest_available() {
        let ladder = normalize_ladder(&json!({ "formats": ["flac", "mp3"] })).expect("valid");
        let ranked = vec![row("a.mp3", 240), row("a.flac", 0)];
        assert_eq!(
            best_band_seen(&ranked, &ladder, &HashSet::new()),
            Some(Band::Lossless)
        );
        assert_eq!(best_band_seen(&[], &ladder, &HashSet::new()), None);
    }

    #[test]
    fn a_new_install_gets_the_default_ladder() {
        assert_eq!(effective_ladder(&json!({})), default_ladder());
        // A saved, usable ladder is used as-is.
        let saved = default_ladder();
        let raw = json!({ "ladder": serde_json::to_value(&saved).unwrap() });
        assert_eq!(effective_ladder(&raw), saved);
        // An unusable saved ladder falls back to the legacy settings.
        let broken = json!({ "ladder": { "formats": [] }, "min_bitrate": 256 });
        let migrated = effective_ladder(&broken);
        assert!(!migrated.formats.is_empty());
    }

    #[test]
    fn legacy_settings_migrate_to_an_equivalent_ladder() {
        // The old default picker assumed mp3+flac from 256 kbps up.
        let ladder = ladder_from_legacy(&json!({ "min_bitrate": 256 }));
        assert!(ladder.bands.high && ladder.bands.mid);
        assert!(!ladder.bands.low);
        assert!(ladder.formats.contains(&"mp3".to_string()));
        assert!(ladder.formats.contains(&"flac".to_string()));
        // The lowest legacy floor is 256, which sits in the "mid" band.
        assert_eq!(ladder.band_floors.mid, 256);
    }

    #[test]
    fn legacy_whitelist_keeps_only_the_named_formats() {
        let ladder = ladder_from_legacy(&json!({
            "extensions": ["mp3"],
            "extensions_whitelist": true,
            "min_bitrate": 0,
        }));
        assert_eq!(ladder.formats, vec!["mp3".to_string()]);
    }

    #[test]
    fn an_unlisted_ladder_is_ignored_once() {
        let raw = json!({ "ladder": "not an object", "min_bitrate": 256 });
        let first = effective_ladder(&raw);
        let second = effective_ladder(&raw);
        assert_eq!(first, second);
    }
}
