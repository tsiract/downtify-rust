//! Import audio that already lives outside Downtify's download folder
//! (`CAP-06`, `RULE-19`).
//!
//! Folders listed in Settings (`external_library.folders`) are scanned in
//! place — files are not copied. Tracks that already exist in the download or
//! slskd trees (same song, by tags) are folded away; artist spellings are
//! rewritten onto a name already in the library when the match is confident.
//!
//! This is the pure half of `downtify/library/external.py` (the fold the
//! Python isolates in `catalog_worker.py`); the Rust side has no GIL, so the
//! fold runs inline. The scanning/enriching half (tagging imported tracks) is
//! served at the operations step. Ports `external.py`, `preference.py` and the
//! `catalog_worker.py` fold entry point.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use downtify_core::paths::{EXTERNAL_LIBRARY_PREFIX, default_slskd_source_roots, resolved};

use crate::catalog::Entry;
use crate::usage::truthy;

/// Most extra folders a settings file may list.
pub const MAX_EXTERNAL_FOLDERS: usize = 20;
/// Longest a folder path may be.
const MAX_FOLDER_PATH_LEN: usize = 1024;
/// The duration (seconds) within which two files with the same identity are the
/// same recording.
const DURATION_TOLERANCE: f64 = 5.0;
/// The fuzzy score an artist name must reach to be folded onto a catalog name.
const NAME_RATIO: f64 = 0.92;

/// A leading `the `, ignored when comparing artist names.
static LEADING_THE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^the\s+").expect("valid regex"));
/// Anything that is not a word or whitespace.
static NON_ALNUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w\s]").expect("valid regex"));
/// Anything that is not a word character (the release key's stripper).
static NON_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w]+").expect("valid regex"));
/// Combining marks left after decomposition.
static COMBINING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Mn}").expect("valid regex"));
/// An optional `(feat. …)` / `[Remastered]` tag in a title.
static SAME_SONG_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[(\x5b](?:(?:feat|ft|with)\b|[^)\x5d]*remaster)[^)\x5d]*[)\x5d]")
        .expect("valid regex")
});
/// A trailing `feat. …`.
static FEAT_TAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s(?:feat|ft)\.?\s.*$").expect("valid regex"));
/// A trailing `- … remaster …`.
static REMASTER_TAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s-\s[^-]*remaster[^-]*$").expect("valid regex"));

/// Whether a stored path is an extra-folder track (`ext/<id>/…`).
pub fn is_external_stored(stored: &str) -> bool {
    stored
        .trim()
        .replace('\\', "/")
        .starts_with(EXTERNAL_LIBRARY_PREFIX)
}

/// Python's `fold_text` in this module: NFKD-decompose, drop combining marks,
/// then casefold.
fn fold_text(value: &str) -> String {
    let decomposed: String = value.nfkd().collect();
    COMBINING.replace_all(&decomposed, "").to_lowercase()
}

/// The release key of one text: casefold, NFKD-fold, drop combining marks and
/// every non-word character.
fn release_key(value: &str) -> String {
    let folded = value.to_lowercase();
    let decomposed: String = folded.nfkd().collect();
    let stripped = COMBINING.replace_all(&decomposed, "");
    NON_WORD.replace_all(&stripped, "").to_string()
}

/// A comparable artist key: no leading `the`, punctuation removed.
pub fn artist_match_key(name: &str) -> String {
    let text = fold_text(name);
    let text = LEADING_THE.replace(&text, "");
    let text = NON_ALNUM.replace_all(&text, " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A comparable title key: feature/remaster tags removed, punctuation removed.
fn title_key(title: &str) -> String {
    let mut text = fold_text(title);
    text = SAME_SONG_TAG.replace_all(&text, " ").into_owned();
    text = FEAT_TAIL.replace_all(&text, " ").into_owned();
    text = REMASTER_TAIL.replace_all(&text, " ").into_owned();
    text = NON_ALNUM.replace_all(&text, " ").into_owned();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The album artist, else the first of `;`/`/`/`,`/`\`-separated artists.
fn primary_artist(entry: &Entry) -> String {
    let album_artist = entry.album_artist.trim();
    if !album_artist.is_empty() {
        return album_artist.to_string();
    }
    let artist = entry.artist.trim();
    if artist.is_empty() {
        return String::new();
    }
    for sep in [';', '/', ',', '\\'] {
        if let Some((head, _)) = artist.split_once(sep) {
            return head.trim().to_string();
        }
    }
    artist.to_string()
}

/// The `Artist|Title` identity two extra-folder files share when they are the
/// same song.
pub fn song_identity(entry: &Entry) -> String {
    let title = entry.title.trim();
    let title = if title.is_empty() {
        let stored = entry.file.replace('\\', "/");
        let stem = stored.rsplit('/').next().unwrap_or("");
        match stem.rsplit_once('.') {
            Some((head, _)) if !head.is_empty() => head.to_string(),
            _ => stem.to_string(),
        }
    } else {
        title.to_string()
    };
    format!(
        "{}|{}",
        artist_match_key(&primary_artist(entry)),
        title_key(&title)
    )
}

/// Whether two files' durations are close enough to be the same recording.
fn durations_compatible(left: &Entry, right: &Entry) -> bool {
    let (da, db) = (left.duration, right.duration);
    if da <= 0.0 || db <= 0.0 {
        return true;
    }
    (da - db).abs() <= DURATION_TOLERANCE
}

/// The `(artist, title, album)` release key of an entry, each part folded.
fn release(entry: &Entry) -> (String, String, String) {
    (
        release_key(&entry.artist),
        release_key(&entry.title),
        release_key(&entry.album),
    )
}

/// `difflib.SequenceMatcher(None, a, b).ratio()` — `2·M / (len(a)+len(b))`
/// for the total matched-element count `M`.
fn sequence_ratio(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    (2.0 * matched_total(&a, &b) as f64) / total as f64
}

/// Total matched elements across the longest-matching-block recursion.
fn matched_total(a: &[char], b: &[char]) -> usize {
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, &ch) in b.iter().enumerate() {
        b2j.entry(ch).or_default().push(j);
    }
    let mut total = 0usize;
    let mut queue = vec![(0usize, a.len(), 0usize, b.len())];
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest_match(a, &b2j, alo, ahi, blo, bhi);
        if k > 0 {
            total += k;
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    total
}

/// `find_longest_match` for one `(alo, ahi, blo, bhi)` window.
fn longest_match(
    a: &[char],
    b2j: &HashMap<char, Vec<usize>>,
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> (usize, usize, usize) {
    let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0usize);
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for (i, ch) in a.iter().enumerate().take(ahi).skip(alo) {
        let mut newj2len: HashMap<usize, usize> = HashMap::new();
        if let Some(js) = b2j.get(ch) {
            for &j in js {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = j2len.get(&j.wrapping_sub(1)).copied().unwrap_or(0) + 1;
                newj2len.insert(j, k);
                if k > bestsize {
                    besti = i + 1 - k;
                    bestj = j + 1 - k;
                    bestsize = k;
                }
            }
        }
        j2len = newj2len;
    }
    (besti, bestj, bestsize)
}

/// A catalog of prepared artist names, with per-name results cached.
struct ArtistMatcher {
    catalog: Vec<(String, String)>,
    results: HashMap<String, Option<String>>,
}

impl ArtistMatcher {
    fn new(catalog: &[String]) -> Self {
        ArtistMatcher {
            catalog: catalog
                .iter()
                .map(|name| (name.clone(), artist_match_key(name)))
                .collect(),
            results: HashMap::new(),
        }
    }

    fn match_name(&mut self, name: &str) -> Option<String> {
        if let Some(hit) = self.results.get(name) {
            return hit.clone();
        }
        let result = self.compute(name);
        self.results.insert(name.to_string(), result.clone());
        result
    }

    fn compute(&self, name: &str) -> Option<String> {
        let wanted = artist_match_key(name);
        let compact = wanted.replace(' ', "");
        if wanted.is_empty() {
            return None;
        }
        for (candidate, other) in &self.catalog {
            if *other == wanted || (!compact.is_empty() && other.replace(' ', "") == compact) {
                return Some(candidate.clone());
            }
        }
        if wanted.chars().count() < 4 {
            return None;
        }
        let mut best_name = String::new();
        let mut best_ratio = 0.0;
        for (candidate, other) in &self.catalog {
            if other.is_empty() {
                continue;
            }
            if wanted.contains(other.as_str()) || other.contains(wanted.as_str()) {
                return Some(candidate.clone());
            }
            let ratio = sequence_ratio(&wanted, other);
            if ratio > best_ratio {
                best_ratio = ratio;
                best_name = candidate.clone();
            }
        }
        (best_ratio >= NAME_RATIO).then_some(best_name)
    }
}

/// Return a catalog name when `name` is the same artist, else `None`.
pub fn match_artist(name: &str, catalog: &[String]) -> Option<String> {
    ArtistMatcher::new(catalog).match_name(name)
}

/// The distinct primary artists of `owned`, in order.
fn catalog_from_owned(owned: &[Entry]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for entry in owned {
        let name = primary_artist(entry);
        if name.is_empty() {
            continue;
        }
        let key = artist_match_key(&name);
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        names.push(name);
    }
    names
}

/// Rewrite `artist` so its primary name is `canonical`, keeping the rest.
fn replace_primary_artist(artist: &str, canonical: &str) -> String {
    let text = artist.trim();
    if text.is_empty() {
        return canonical.to_string();
    }
    for sep in ["; ", " / ", ", ", ";", "/", ",", "\\"] {
        if let Some((_, rest)) = text.split_once(sep) {
            let joiner = if matches!(sep, "; " | " / " | ", ") {
                sep.to_string()
            } else {
                format!("{sep} ")
            };
            return format!("{canonical}{joiner}{rest}");
        }
    }
    canonical.to_string()
}

/// Fold an entry's artist onto a catalog name when the match is confident.
fn remap_entry(entry: &Entry, matcher: &mut ArtistMatcher) -> Entry {
    let primary = primary_artist(entry);
    if primary.is_empty() {
        return entry.clone();
    }
    let Some(canonical) = matcher.match_name(&primary) else {
        return entry.clone();
    };
    if canonical == primary {
        return entry.clone();
    }
    let mut out = entry.clone();
    out.album_artist = canonical.clone();
    out.artist = replace_primary_artist(&entry.artist, &canonical);
    out
}

/// The three lists `partition_extra_entries` returns: owned, imported extra,
/// skipped extra with the reason.
pub struct ExtraPartition {
    /// Rows that live in the download/slskd trees.
    pub owned: Vec<Entry>,
    /// Extra-folder rows kept (with their artist remapped).
    pub kept: Vec<Entry>,
    /// Extra-folder rows dropped, each with its reason (`duplicate`,
    /// `duplicate_folder`).
    pub skipped: Vec<(Entry, &'static str)>,
}

/// Split listing rows into owned, imported extra, and skipped extra.
pub fn partition_extra_entries(entries: Vec<Entry>) -> ExtraPartition {
    let mut owned: Vec<Entry> = Vec::new();
    let mut extra: Vec<Entry> = Vec::new();
    for entry in entries {
        if is_external_stored(&entry.file) {
            extra.push(entry);
        } else {
            owned.push(entry);
        }
    }
    if extra.is_empty() {
        return ExtraPartition {
            owned,
            kept: Vec::new(),
            skipped: Vec::new(),
        };
    }

    let mut matcher = ArtistMatcher::new(&catalog_from_owned(&owned));
    let mut owned_by_id: HashMap<String, Vec<Entry>> = HashMap::new();
    for item in &owned {
        owned_by_id
            .entry(song_identity(item))
            .or_default()
            .push(item.clone());
    }

    let mut kept: Vec<Entry> = Vec::new();
    let mut skipped: Vec<(Entry, &'static str)> = Vec::new();
    let mut seen_extra: HashSet<String> = HashSet::new();
    for entry in extra {
        let remapped = remap_entry(&entry, &mut matcher);
        let ident = song_identity(&remapped);
        if seen_extra.contains(&ident) {
            skipped.push((remapped, "duplicate_folder"));
            continue;
        }
        let duplicates = owned_by_id.get(&ident);
        if duplicates.is_some_and(|rows| {
            rows.iter()
                .any(|other| durations_compatible(&remapped, other))
        }) {
            skipped.push((remapped, "duplicate"));
            continue;
        }
        seen_extra.insert(ident);
        kept.push(remapped);
    }
    ExtraPartition {
        owned,
        kept,
        skipped,
    }
}

/// Prefer the primary extra folder's rows over same-release duplicates.
///
/// Full recording/release metadata wins; an old clip's duration never
/// overrides an explicit preference. Unknown artist/title/album and distinct
/// versions stay separate. Ports `preference.py`.
fn prefer_entries(
    entries: Vec<Entry>,
    folder_id: &str,
    fold: impl Fn(Vec<Entry>) -> Vec<Entry>,
) -> Vec<Entry> {
    let prefix = format!("ext/{folder_id}/");
    let mut chosen: Vec<Entry> = entries
        .iter()
        .filter(|entry| entry.file.starts_with(&prefix))
        .cloned()
        .collect();
    if chosen.is_empty() {
        return fold(entries);
    }
    let others: Vec<Entry> = entries
        .into_iter()
        .filter(|entry| !entry.file.starts_with(&prefix))
        .collect();
    let mut by_release: HashMap<(String, String, String), usize> = HashMap::new();
    for (index, entry) in chosen.iter().enumerate() {
        let key = release(entry);
        if !(key.0.is_empty() || key.1.is_empty() || key.2.is_empty()) {
            by_release.insert(key, index);
        }
    }
    let mut kept: Vec<Entry> = Vec::new();
    for row in fold(others) {
        let Some(&index) = by_release.get(&release(&row)) else {
            kept.push(row);
            continue;
        };
        let mut playlists = chosen[index].playlists.clone();
        for playlist in &row.playlists {
            if !playlists.contains(playlist) {
                playlists.push(playlist.clone());
            }
        }
        if !playlists.is_empty() {
            chosen[index].playlists = playlists;
        }
    }
    chosen.extend(kept);
    chosen
}

/// Fold extra-folder tracks onto the rest of the library.
///
/// Extra files that duplicate a download/slskd track (same song) are dropped;
/// artist spellings are rewritten onto a name already in the library when the
/// match is confident. When `primary_extra_id` is set, that folder's rows win.
pub fn fold_library_entries(entries: Vec<Entry>, primary_extra_id: &str) -> Vec<Entry> {
    if !entries.iter().any(|entry| is_external_stored(&entry.file)) {
        return entries;
    }
    if !primary_extra_id.is_empty() {
        return prefer_entries(entries, primary_extra_id, |rows| {
            fold_library_entries(rows, "")
        });
    }
    let ExtraPartition {
        owned,
        kept,
        skipped,
        ..
    } = partition_extra_entries(entries);
    let _ = skipped;
    let mut out = owned;
    out.extend(kept);
    out
}

/// One absolute folder path, or `""` when the entry is unusable.
fn clean_folder_path(raw: &Value) -> String {
    let text = match raw {
        Value::String(text) => text.trim().to_string(),
        Value::Null => return String::new(),
        other => other.to_string().trim().to_string(),
    };
    if text.is_empty() || text.contains('\0') || text.len() > MAX_FOLDER_PATH_LEN {
        return String::new();
    }
    if !Path::new(&text).is_absolute() {
        return String::new();
    }
    text.replace('\\', "/")
}

/// Absolute, unique, capped folder list — empty / relative entries dropped.
pub fn sanitize_external_folders(raw: Option<&Value>) -> Vec<String> {
    let items: Vec<&Value> = match raw {
        Some(Value::String(_)) => vec![raw.expect("checked")],
        Some(Value::Array(items)) => items.iter().collect(),
        _ => Vec::new(),
    };
    let mut folders: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for item in items {
        let cleaned = clean_folder_path(item);
        if cleaned.is_empty() {
            continue;
        }
        let key = resolved(Path::new(&cleaned)).to_string_lossy().to_string();
        if !seen.insert(key) {
            continue;
        }
        folders.push(cleaned);
        if folders.len() >= MAX_EXTERNAL_FOLDERS {
            break;
        }
    }
    folders
}

/// The effective external-library settings: kept folders and, when it is one
/// of them, the primary folder.
pub struct ExternalLibrary {
    /// The sanitized folder list.
    pub folders: Vec<String>,
    /// The primary folder, when it is among `folders`.
    pub primary_folder: Option<String>,
}

/// Readings of a settings map's `external_library` block.
pub fn effective_external_library(settings: &Map<String, Value>) -> ExternalLibrary {
    let raw = settings.get("external_library");
    let folders = sanitize_external_folders(raw.and_then(|value| value.get("folders")));
    let primary = raw
        .and_then(|value| value.get("primary_folder"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let primary_folder = folders.contains(&primary).then_some(primary);
    ExternalLibrary {
        folders,
        primary_folder,
    }
}

/// The configured slskd source folder (`settings.slskd.source_dir`), trimmed,
/// when it names one. When the source folder is blank and slskd is `enabled`,
/// the first of the default mount locations that exists
/// (`DOWNTIFY_SLSKD_SOURCE_DIR`, `/slskd`, `<download_dir>/slskd`). Mirrors
/// `slskd_dir_from_downloader` in `downtify/library/paths.py`.
pub fn slskd_dir_from_settings(settings: &Map<String, Value>) -> Option<PathBuf> {
    let block = settings.get("slskd").and_then(Value::as_object);
    let source = block
        .and_then(|block| block.get("source_dir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !source.is_empty() {
        return Some(PathBuf::from(source));
    }
    if !truthy(block.and_then(|block| block.get("enabled"))) {
        return None;
    }
    let download_dir = block
        .and_then(|block| block.get("download_dir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/downloads"));
    default_slskd_source_roots(&download_dir)
        .into_iter()
        .find(|candidate| candidate.is_dir())
}

/// Folders to scan, skipping ones already covered by downloads/slskd.
pub fn extra_dirs_from_settings(
    settings: &Map<String, Value>,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let download_resolved = resolved(download_dir);
    let slskd_resolved = slskd_dir.map(resolved);
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for text in effective_external_library(settings).folders {
        let root = PathBuf::from(&text);
        let resolved_root = resolved(&root);
        let key = resolved_root.to_string_lossy().to_string();
        if !seen.insert(key) {
            continue;
        }
        if resolved_root.starts_with(&download_resolved) {
            continue;
        }
        if slskd_resolved
            .as_ref()
            .is_some_and(|slskd| resolved_root.starts_with(slskd))
        {
            continue;
        }
        roots.push(root);
    }
    roots
}

/// Configured external folders that do not exist on disk.
pub fn missing_external_folders(settings: &Map<String, Value>) -> Vec<String> {
    effective_external_library(settings)
        .folders
        .into_iter()
        .filter(|text| !Path::new(text).is_dir())
        .collect()
}

/// How many files under `root` carry one of `extensions`.
pub fn count_audio_files(root: &Path, extensions: &[&str]) -> usize {
    if !root.is_dir() {
        return 0;
    }
    let mut total = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
                && extensions
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(ext))
            {
                total += 1;
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serialises the tests that set `DOWNTIFY_SLSKD_SOURCE_DIR` (a
    /// process-global) so parallel runs cannot race on its value.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-external-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(file: &str, artist: &str, title: &str) -> Entry {
        Entry {
            file: file.into(),
            artist: artist.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_ext_prefixed_rows_are_external() {
        assert!(is_external_stored("ext/abc/song.mp3"));
        assert!(is_external_stored("ext\\abc\\song.mp3"));
        assert!(!is_external_stored("Coldplay/Yellow.mp3"));
        assert!(!is_external_stored("slskd/x.mp3"));
    }

    #[test]
    fn artist_keys_drop_a_leading_the_and_punctuation() {
        assert_eq!(artist_match_key("The Beatles"), "beatles");
        assert_eq!(artist_match_key("AC/DC"), "ac dc");
        assert_eq!(artist_match_key("Céline Dion"), "celine dion");
    }

    #[test]
    fn a_fuzzy_match_folds_a_near_name_onto_the_catalog() {
        let catalog = vec!["Coldplay".to_string(), "Radiohead".to_string()];
        assert_eq!(
            match_artist("coldplay", &catalog).as_deref(),
            Some("Coldplay")
        );
        assert_eq!(
            match_artist("The Radiohead", &catalog).as_deref(),
            Some("Radiohead")
        );
        assert_eq!(match_artist("Bjork", &catalog), None);
    }

    #[test]
    fn the_same_song_identity_ignores_feature_and_remaster_tags() {
        let a = entry("x.mp3", "Alice", "Song (feat. Bob)");
        let b = entry("y.mp3", "Alice", "Song (Remastered)");
        assert_eq!(song_identity(&a), song_identity(&b));
        assert_eq!(song_identity(&a), "alice|song");
    }

    #[test]
    fn a_duplicate_extra_file_is_skipped_and_a_unique_one_kept() {
        let rows = vec![
            entry("Coldplay/Yellow.mp3", "Coldplay", "Yellow"),
            entry("ext/abc/copy/Yellow.mp3", "Coldplay", "Yellow"),
            entry("ext/abc/new/Clocks.mp3", "Coldplay", "Clocks"),
        ];
        let part = partition_extra_entries(rows);
        assert_eq!(part.owned.len(), 1);
        assert_eq!(part.kept.len(), 1);
        assert_eq!(part.kept[0].title, "Clocks");
        assert_eq!(part.skipped.len(), 1);
        assert_eq!(part.skipped[0].1, "duplicate");
    }

    #[test]
    fn a_guest_artist_is_remapped_onto_the_library_spelling() {
        let rows = vec![
            entry("Coldplay/Yellow.mp3", "Coldplay", "Yellow"),
            entry("ext/abc/new/Fix You.mp3", "coldplay", "Fix You"),
        ];
        let part = partition_extra_entries(rows);
        assert_eq!(part.kept.len(), 1);
        assert_eq!(part.kept[0].album_artist, "Coldplay");
        assert_eq!(part.kept[0].artist, "Coldplay");
    }

    #[test]
    fn folding_leaves_a_library_without_extras_untouched() {
        let rows = vec![entry("Coldplay/Yellow.mp3", "Coldplay", "Yellow")];
        let folded = fold_library_entries(rows.clone(), "");
        assert_eq!(folded, rows);
    }

    #[test]
    fn the_primary_folder_wins_a_release_tie() {
        let mut preferred = entry("ext/abc/Yellow.mp3", "Coldplay", "Yellow");
        preferred.album = "Parachutes".into();
        let mut other = entry("Coldplay/Yellow.mp3", "Coldplay", "Yellow");
        other.album = "Parachutes".into();
        other.playlists = vec!["My List".into()];
        let folded = fold_library_entries(vec![other, preferred], "abc");
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].file, "ext/abc/Yellow.mp3");
        // The playlist the library copy was in follows the preferred release.
        assert_eq!(folded[0].playlists, vec!["My List".to_string()]);
    }

    #[test]
    fn folder_paths_are_absolute_unique_and_capped() {
        let raw = serde_json::json!(["/music/a", "relative", "/music/a", "/music/b"]);
        assert_eq!(
            sanitize_external_folders(Some(&raw)),
            vec!["/music/a".to_string(), "/music/b".to_string()]
        );
        let single = serde_json::json!("/music/a");
        assert_eq!(
            sanitize_external_folders(Some(&single)),
            vec!["/music/a".to_string()]
        );
    }

    #[test]
    fn slskd_dir_from_settings_falls_back_to_the_env_mount() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let root = temp_dir("slskd-env");
        let mount = root.join("slskd_vol");
        std::fs::create_dir_all(&mount).unwrap();

        let settings: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "slskd": {
                "enabled": true,
                "source_dir": "",
                "download_dir": root.join("downloads"),
                "leave_in_place": true,
            }
        }))
        .unwrap();

        // SAFETY: `ENV_LOCK` serialises the only writer in this binary, and the
        // variable is cleared before the next holder runs.
        unsafe { std::env::set_var("DOWNTIFY_SLSKD_SOURCE_DIR", &mount) };
        let found = slskd_dir_from_settings(&settings);
        unsafe { std::env::remove_var("DOWNTIFY_SLSKD_SOURCE_DIR") };

        assert_eq!(found, Some(mount.clone()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
