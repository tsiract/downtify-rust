//! Backups of what a Downtify install knows, so a fresh install can be brought
//! back: its settings, every watch with its options, and one record per library
//! song (artist, title, album, where it came from).
//!
//! The music files themselves are not in a backup. When they are lost, the song
//! list tells a restored install what it had, and the songs missing on disk can
//! be queued for download again (see [`missing_songs`]).
//!
//! A backup is one gzip-compressed JSON file in the backups folder. Writing one
//! never leaves the folder without two good copies: the new file is written
//! under a temporary name, flushed to disk, read back and checked, and only then
//! renamed into place - after which the oldest is deleted, so the newest two
//! remain ([`write_backup`]).
//!
//! Ports `downtify/core/backup.py` (the schedule half, [`INTERVALS`] /
//! [`clamp_interval`], was already here).

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Duration, NaiveDateTime, SecondsFormat, Utc};
use flate2::read::GzDecoder;
use flate2::{Compression, GzBuilder};
use regex::Regex;
use serde_json::{Map, Value};

/// The `format` every Downtify backup carries (`FORMAT`).
pub const FORMAT: &str = "downtify-backup";
/// The backup document version this build writes (`VERSION`).
pub const VERSION: i64 = 1;
/// Backups kept in the folder: a new one bumps the oldest out (`KEEP`).
pub const KEEP: usize = 2;
/// How often scheduled backups may run, in hours (`0`: off) — `INTERVALS`.
pub const INTERVALS: [i64; 4] = [0, 24, 72, 168];
/// An uploaded backup is refused past this size (compressed) — `MAX_UPLOAD_BYTES`.
pub const MAX_UPLOAD_BYTES: usize = 200 * 1024 * 1024;

/// Watch fields a restore writes after adding the watch (`WATCH_OPTIONS`).
pub const WATCH_OPTIONS: [&str; 4] = [
    "enabled",
    "deezer_id",
    "musicbrainz_id",
    "musicbrainz_kinds",
];

/// Library row fields a backup keeps: enough to find the song again
/// (`_SONG_FIELDS`).
const SONG_FIELDS: [&str; 13] = [
    "file",
    "title",
    "artist",
    "artists",
    "album",
    "album_artist",
    "track_number",
    "year",
    "release_date",
    "genre",
    "duration",
    "isrc",
    "explicit",
];

const PARTIAL_SUFFIX: &str = ".partial";

/// The backup file name shape (`_NAME_RE`).
static NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^downtify-backup-(\d{8}-\d{6})\.json\.gz$").unwrap());

/// Not a Downtify backup, or one this version can't read (`BackupError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupError {
    message: String,
}

impl BackupError {
    /// A backup error carrying *message*.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The message Python's `BackupError` carries.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for BackupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for BackupError {}

impl From<std::io::Error> for BackupError {
    fn from(error: std::io::Error) -> Self {
        Self::new(error.to_string())
    }
}

/// One backup file in the backups folder (`BackupInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupInfo {
    /// The file's name.
    pub name: String,
    /// The document's `created_at`.
    pub created_at: String,
    /// The file's size in bytes.
    pub size: u64,
    /// Whether the backup carries settings.
    pub settings: bool,
    /// How many watches the backup carries.
    pub watches: usize,
    /// How many songs the backup carries.
    pub songs: usize,
}

impl BackupInfo {
    /// The dict the routes hand back (`BackupInfo.to_dict`).
    pub fn to_dict(&self) -> Value {
        let mut map = Map::new();
        map.insert("name".into(), Value::String(self.name.clone()));
        map.insert("created_at".into(), Value::String(self.created_at.clone()));
        map.insert("size".into(), Value::from(self.size));
        map.insert("settings".into(), Value::Bool(self.settings));
        map.insert("watches".into(), Value::from(self.watches));
        map.insert("songs".into(), Value::from(self.songs));
        Value::Object(map)
    }
}

fn now_utc() -> DateTime<Utc> {
    Utc::now()
}

/// The `created_at` text a backup carries: Python's
/// `datetime.isoformat(timespec='seconds')`.
fn iso_seconds(when: DateTime<Utc>) -> String {
    when.to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// A valid schedule in hours: one of [`INTERVALS`], else off
/// (`backup.clamp_interval`).
pub fn clamp_interval(value: &Value) -> i64 {
    let hours = match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64)),
        // `int(text)`: Python strips whitespace; a decimal string is rejected.
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    };
    match hours {
        Some(hours) if INTERVALS.contains(&hours) => hours,
        _ => 0,
    }
}

// ── Building ────────────────────────────────────────────────────────

/// The backup record of one library song (a `/tracks` row) — `song_record`.
pub fn song_record(row: &Value, spotify_id: &str, provider: &str) -> Value {
    let mut record = Map::new();
    if let Some(object) = row.as_object() {
        for key in SONG_FIELDS {
            if let Some(value) = object.get(key) {
                record.insert(key.to_string(), value.clone());
            }
        }
    }
    if !spotify_id.is_empty() {
        record.insert("spotify_id".into(), Value::String(spotify_id.to_string()));
    }
    if !provider.is_empty() {
        record.insert("provider".into(), Value::String(provider.to_string()));
    }
    Value::Object(record)
}

/// The backup document (`build`).
pub fn build(
    settings: Value,
    watches: Vec<Value>,
    songs: Vec<Value>,
    app_version: &str,
    now: Option<DateTime<Utc>>,
) -> Value {
    let mut map = Map::new();
    map.insert("format".into(), Value::String(FORMAT.to_string()));
    map.insert("version".into(), Value::from(VERSION));
    map.insert(
        "created_at".into(),
        Value::String(iso_seconds(now.unwrap_or_else(now_utc))),
    );
    map.insert("app_version".into(), Value::String(app_version.to_string()));
    map.insert("settings".into(), settings);
    map.insert("watches".into(), Value::Array(watches));
    map.insert("songs".into(), Value::Array(songs));
    Value::Object(map)
}

// ── Reading ─────────────────────────────────────────────────────────

/// A backup document from a file's bytes (gzip or plain JSON) — `parse`.
///
/// Raises [`BackupError`] when it isn't a readable Downtify backup.
pub fn parse(raw: &[u8]) -> Result<Value, BackupError> {
    let text: Vec<u8> = if raw.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(raw);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|_| BackupError::new("Not a Downtify backup file"))?;
        out
    } else {
        raw.to_vec()
    };
    let data: Value = serde_json::from_slice(&text)
        .map_err(|_| BackupError::new("Not a Downtify backup file"))?;
    let Some(object) = data.as_object() else {
        return Err(BackupError::new("Not a Downtify backup file"));
    };
    if object.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(BackupError::new("Not a Downtify backup file"));
    }
    // `isinstance(version, bool)` is refused: `as_i64` is `None` for a bool.
    match object.get("version").and_then(Value::as_i64) {
        Some(version) if version >= 1 => {
            if version > VERSION {
                return Err(BackupError::new(
                    "This backup was made by a newer Downtify; update first",
                ));
            }
        }
        _ => return Err(BackupError::new("Not a Downtify backup file")),
    }
    if !matches!(object.get("settings"), Some(Value::Object(_))) {
        return Err(BackupError::new("The backup has no settings"));
    }
    for key in ["watches", "songs"] {
        if !matches!(object.get(key), Some(Value::Array(_))) {
            return Err(BackupError::new(format!("The backup has no {key} list")));
        }
    }
    Ok(data)
}

/// A backup document read from *path* (`read`).
pub fn read(path: &Path) -> Result<Value, BackupError> {
    parse(&std::fs::read(path)?)
}

// ── The folder ──────────────────────────────────────────────────────

fn info_of(path: &Path, data: &Value) -> BackupInfo {
    let object = data.as_object();
    let created_at = match object.and_then(|map| map.get("created_at")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    BackupInfo {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        created_at,
        size: path.metadata().map(|meta| meta.len()).unwrap_or(0),
        settings: object
            .and_then(|map| map.get("settings"))
            .is_some_and(truthy),
        watches: object
            .and_then(|map| map.get("watches"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        songs: object
            .and_then(|map| map.get("songs"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
    }
}

/// Backup file names in *folder*, newest first (`backup_names`).
pub fn backup_names(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| NAME_RE.is_match(name))
        .collect();
    names.sort();
    names.reverse();
    names
}

/// The backup called *name* in *folder* (`None`: not one of them) — `path_of`.
pub fn path_of(folder: &Path, name: &str) -> Option<PathBuf> {
    if !NAME_RE.is_match(name) {
        return None;
    }
    let path = folder.join(name);
    path.is_file().then_some(path)
}

/// The backups in *folder*, newest first. An unreadable file is left out (and
/// logged) rather than failing the list (`list_backups`).
pub fn list_backups(folder: &Path) -> Vec<BackupInfo> {
    let mut found = Vec::new();
    for name in backup_names(folder) {
        let path = folder.join(&name);
        match read(&path) {
            Ok(data) => found.push(info_of(&path, &data)),
            Err(_) => tracing::warn!(path = %path.display(), "Unreadable backup"),
        }
    }
    found
}

/// Makes the rename itself durable; not possible on Windows (`_fsync_dir`).
fn fsync_dir(folder: &Path) {
    #[cfg(unix)]
    if let Ok(file) = File::open(folder) {
        let _ = file.sync_all();
    }
    #[cfg(not(unix))]
    let _ = folder;
}

/// Save *data* as a new backup in *folder* and keep the newest [`KEEP`]
/// (`write_backup`).
pub fn write_backup(folder: &Path, data: &Value) -> Result<BackupInfo, BackupError> {
    write_backup_opts(folder, data, KEEP, None)
}

/// [`write_backup`] with explicit *keep* and *now* (Python's keyword-only
/// arguments).
pub fn write_backup_opts(
    folder: &Path,
    data: &Value,
    keep: usize,
    now: Option<DateTime<Utc>>,
) -> Result<BackupInfo, BackupError> {
    write_backup_with_read(folder, data, keep, now.unwrap_or_else(now_utc), &read)
}

/// The write/verify/commit dance, with the read-back step injectable (the
/// Python tests patch `backup.read`).
fn write_backup_with_read(
    folder: &Path,
    data: &Value,
    keep: usize,
    when: DateTime<Utc>,
    read_back: &dyn Fn(&Path) -> Result<Value, BackupError>,
) -> Result<BackupInfo, BackupError> {
    std::fs::create_dir_all(folder)?;
    let name = format!("downtify-backup-{}.json.gz", when.format("%Y%m%d-%H%M%S"));
    let final_path = folder.join(&name);
    if final_path.exists() {
        // Two backups within one second: the second waits its turn.
        return write_backup_with_read(folder, data, keep, when + Duration::seconds(1), read_back);
    }
    let partial = folder.join(format!("{name}{PARTIAL_SUFFIX}"));
    let outcome = (|| -> Result<Value, BackupError> {
        let payload =
            serde_json::to_vec(data).map_err(|error| BackupError::new(error.to_string()))?;
        let file = File::create(&partial)?;
        let mut encoder = GzBuilder::new()
            .filename(name.clone())
            .mtime(0)
            .write(file, Compression::default());
        encoder.write_all(&payload)?;
        let file = encoder.finish()?;
        file.sync_all()?;
        drop(file);
        // Flush the reopened file the way Python fsyncs it before the read-back.
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&partial)?
            .sync_all()?;
        let written = read_back(&partial)?;
        if written != *data {
            return Err(BackupError::new("The written backup does not match"));
        }
        std::fs::rename(&partial, &final_path)?;
        fsync_dir(folder);
        Ok(written)
    })();
    match outcome {
        Ok(written) => {
            let info = info_of(&final_path, &written);
            prune(folder, keep);
            tracing::info!(
                name = %info.name,
                watches = info.watches,
                songs = info.songs,
                size = info.size,
                "Backup saved",
            );
            Ok(info)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            Err(error)
        }
    }
}

/// Delete all but the newest *keep* backups (and leftover temporary files from
/// an interrupted backup). Returns the names deleted (`prune`).
pub fn prune(folder: &Path, keep: usize) -> Vec<String> {
    let mut removed = Vec::new();
    for name in backup_names(folder).into_iter().skip(keep.max(1)) {
        if std::fs::remove_file(folder.join(&name)).is_ok() {
            removed.push(name);
        }
    }
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_partial = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(PARTIAL_SUFFIX));
            if is_partial {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    removed
}

/// Whether a scheduled backup should run (`last`: ISO time of the newest
/// backup, `None` when there is none) — `due`.
pub fn due(last: Option<&str>, interval_hours: i64, now: Option<DateTime<Utc>>) -> bool {
    if interval_hours <= 0 {
        return false;
    }
    let Some(last) = last.filter(|text| !text.is_empty()) else {
        return true;
    };
    let Some(then) = parse_iso(last) else {
        return true;
    };
    (now.unwrap_or_else(now_utc) - then) >= Duration::hours(interval_hours)
}

/// Python's `datetime.fromisoformat`: RFC 3339, or a naive text taken as UTC.
fn parse_iso(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(when) = DateTime::parse_from_rfc3339(text) {
        return Some(when.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc())
}

// ── Restoring ───────────────────────────────────────────────────────

/// The backup's songs whose file isn't there any more, as songs the download
/// pipeline can look up again (`missing_songs`).
pub fn missing_songs(songs: &[Value], on_disk: &dyn Fn(&str) -> bool) -> Vec<Value> {
    let mut found = Vec::new();
    for record in songs {
        let Some(object) = record.as_object() else {
            continue;
        };
        let title = text_of(object.get("title"));
        let title = title.trim().to_string();
        if title.is_empty() {
            continue;
        }
        let stored = text_of(object.get("file"));
        if !stored.is_empty() && on_disk(&stored) {
            continue;
        }
        let artists = artists_of(object);
        let duration = duration_seconds(object.get("duration"));
        let mut song = Map::new();
        song.insert("name".into(), Value::String(title));
        song.insert(
            "artists".into(),
            Value::Array(artists.iter().cloned().map(Value::String).collect()),
        );
        song.insert("artist".into(), Value::String(artists.join(", ")));
        song.insert(
            "album_name".into(),
            Value::String(text_of(object.get("album"))),
        );
        song.insert("year".into(), Value::String(text_of(object.get("year"))));
        song.insert(
            "release_date".into(),
            Value::String(text_of(object.get("release_date"))),
        );
        song.insert("duration".into(), Value::from(duration));
        if let Some(isrc) = object.get("isrc").filter(|value| truthy(value)) {
            song.insert("isrc".into(), Value::String(py_str(isrc)));
        }
        let spotify_id = text_of(object.get("spotify_id"));
        if !spotify_id.is_empty() {
            song.insert("song_id".into(), Value::String(spotify_id.clone()));
            song.insert(
                "url".into(),
                Value::String(format!("https://open.spotify.com/track/{spotify_id}")),
            );
        }
        found.push(Value::Object(song));
    }
    found
}

/// Python's `bool(value)`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python's `str(value)`.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(flag) => if *flag { "True" } else { "False" }.to_string(),
        other => other.to_string(),
    }
}

/// Python's `str(value or '')`.
fn text_of(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(value) if !truthy(value) => String::new(),
        Some(value) => py_str(value),
    }
}

/// The artists a backup record names (`missing_songs`' artist normalisation).
fn artists_of(object: &Map<String, Value>) -> Vec<String> {
    let mut artists: Vec<String> = Vec::new();
    match object.get("artists") {
        Some(Value::Array(items)) => {
            for item in items {
                let text = py_str(item);
                let text = text.trim();
                if !text.is_empty() {
                    artists.push(text.to_string());
                }
            }
        }
        Some(Value::String(text)) if !text.trim().is_empty() => {
            for part in text.split(',') {
                let part = part.trim();
                if !part.is_empty() {
                    artists.push(part.to_string());
                }
            }
        }
        _ => {}
    }
    if artists.is_empty() {
        for part in text_of(object.get("artist")).split(',') {
            let part = part.trim();
            if !part.is_empty() {
                artists.push(part.to_string());
            }
        }
    }
    artists
}

/// The whole-second duration a backup record names (`float(... or 0)`, then
/// `int(...)`, keeping only a finite, non-negative value).
fn duration_seconds(value: Option<&Value>) -> i64 {
    let Some(value) = value.filter(|value| truthy(value)) else {
        return 0;
    };
    let seconds = match value {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::String(text) => text.trim().parse::<f64>().unwrap_or(0.0),
        Value::Bool(true) => 1.0,
        Value::Bool(false) => 0.0,
        _ => 0.0,
    };
    if seconds.is_finite() && seconds >= 0.0 {
        seconds as i64
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use serde_json::json;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-backup-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-01T03:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn song() -> Value {
        json!({
            "file": "Band/Album/Song.mp3",
            "title": "Song",
            "artist": "Band",
            "artists": ["Band"],
            "album": "Album",
            "year": "2020",
            "duration": 201.4,
            "isrc": "USAAA2000001",
            "codec": "mp3",
        })
    }

    fn data(songs: Vec<Value>, watches: Vec<Value>) -> Value {
        build(
            json!({ "max_parallel_downloads": 2 }),
            watches,
            songs,
            "",
            Some(t0()),
        )
    }

    fn data_default() -> Value {
        data(vec![song_record(&song(), "", "")], vec![])
    }

    // ── Two copies ──────────────────────────────────────────────────

    #[test]
    fn a_backup_is_written_and_reads_back() {
        let dir = temp_dir("write-read");
        let info = write_backup_opts(&dir, &data_default(), KEEP, Some(t0())).unwrap();

        assert_eq!(info.name, "downtify-backup-20261101-030000.json.gz");
        assert_eq!((info.settings, info.watches, info.songs), (true, 0, 1));
        assert_eq!(read(&dir.join(&info.name)).unwrap(), data_default());
    }

    #[test]
    fn the_newest_bumps_the_oldest_out_keeping_two() {
        let dir = temp_dir("keep-two");
        for hours in 0..3 {
            write_backup_opts(
                &dir,
                &data_default(),
                KEEP,
                Some(t0() + Duration::hours(hours)),
            )
            .unwrap();
        }

        assert_eq!(
            backup_names(&dir),
            vec![
                "downtify-backup-20261101-050000.json.gz".to_string(),
                "downtify-backup-20261101-040000.json.gz".to_string(),
            ]
        );
    }

    #[test]
    fn a_failed_backup_deletes_nothing() {
        let dir = temp_dir("failed-keeps");
        for hours in 0..2 {
            write_backup_opts(
                &dir,
                &data_default(),
                KEEP,
                Some(t0() + Duration::hours(hours)),
            )
            .unwrap();
        }
        let before = backup_names(&dir);

        let broken = |_path: &Path| Err(BackupError::new("check failed"));
        let result = write_backup_with_read(
            &dir,
            &data_default(),
            KEEP,
            t0() + Duration::hours(5),
            &broken,
        );
        assert!(result.is_err());

        assert_eq!(backup_names(&dir), before);
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        on_disk.sort();
        let mut expected = before.clone();
        expected.sort();
        assert_eq!(on_disk, expected);
    }

    #[test]
    fn two_backups_in_one_second_both_keep_their_file() {
        let dir = temp_dir("same-second");
        let first = write_backup_opts(&dir, &data_default(), KEEP, Some(t0())).unwrap();
        let second = write_backup_opts(&dir, &data_default(), KEEP, Some(t0())).unwrap();

        assert_ne!(first.name, second.name);
        assert_eq!(backup_names(&dir).len(), 2);
    }

    #[test]
    fn leftovers_of_an_interrupted_backup_are_cleared() {
        let dir = temp_dir("leftovers");
        std::fs::write(
            dir.join("downtify-backup-20261101-010000.json.gz.partial"),
            "half",
        )
        .unwrap();
        write_backup_opts(&dir, &data_default(), KEEP, Some(t0())).unwrap();

        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["downtify-backup-20261101-030000.json.gz"]);
    }

    // ── Reading ─────────────────────────────────────────────────────

    #[test]
    fn plain_json_is_read_too() {
        let raw = serde_json::to_vec(&data_default()).unwrap();

        assert_eq!(parse(&raw).unwrap(), data_default());
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).unwrap();
        let compressed = encoder.finish().unwrap();
        assert_eq!(parse(&compressed).unwrap(), data_default());
    }

    #[test]
    fn what_is_not_a_backup_is_refused() {
        let base = data_default();
        let cases = [
            b"not json".to_vec(),
            br#"{"format": "other"}"#.to_vec(),
            with_field(&base, "version", json!(VERSION + 1)),
            with_field(&base, "version", json!(true)),
            with_field(&base, "version", json!(false)),
            with_field(&base, "version", json!(0)),
            with_field(&base, "version", json!(-1)),
            with_field(&base, "songs", Value::Null),
        ];
        for raw in cases {
            assert!(
                parse(&raw).is_err(),
                "expected a refusal for {}",
                String::from_utf8_lossy(&raw)
            );
        }
    }

    fn with_field(base: &Value, key: &str, value: Value) -> Vec<u8> {
        let mut object = base.as_object().unwrap().clone();
        object.insert(key.to_string(), value);
        serde_json::to_vec(&Value::Object(object)).unwrap()
    }

    #[test]
    fn only_backup_names_are_served() {
        let dir = temp_dir("names");
        write_backup_opts(&dir, &data_default(), KEEP, Some(t0())).unwrap();
        std::fs::write(dir.join("settings.json"), "{}").unwrap();

        assert!(path_of(&dir, "../settings.json").is_none());
        assert!(path_of(&dir, "settings.json").is_none());
        assert!(path_of(&dir, "downtify-backup-20261101-030000.json.gz").is_some());
    }

    // ── Schedule ────────────────────────────────────────────────────

    #[test]
    fn schedule() {
        assert!(!due(None, 0, None));
        assert!(due(None, 24, None));
        let last = t0().to_rfc3339_opts(SecondsFormat::Secs, false);
        assert!(!due(Some(&last), 24, Some(t0() + Duration::hours(23))));
        assert!(due(Some(&last), 24, Some(t0() + Duration::hours(24))));
        assert_eq!(clamp_interval(&json!("168")), 168);
        assert_eq!(clamp_interval(&json!(5)), 0);
    }

    // ── Restoring songs ─────────────────────────────────────────────

    #[test]
    fn songs_whose_file_is_gone_are_downloaded_again() {
        let kept = {
            let mut record = song();
            record["file"] = json!("kept.mp3");
            record["title"] = json!("Kept");
            song_record(&record, "", "")
        };
        let lost = song_record(&song(), "4uLU6hMCjMI75M1A2tKUQC", "");

        let found = missing_songs(&[kept, lost], &|file: &str| file == "kept.mp3");

        assert_eq!(
            found,
            vec![json!({
                "name": "Song",
                "artists": ["Band"],
                "artist": "Band",
                "album_name": "Album",
                "year": "2020",
                "release_date": "",
                "duration": 201,
                "isrc": "USAAA2000001",
                "song_id": "4uLU6hMCjMI75M1A2tKUQC",
                "url": "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC",
            })]
        );
    }

    #[test]
    fn missing_songs_handles_string_artists_and_invalid_durations() {
        let found = missing_songs(
            &[
                json!({"title": "Song A", "artists": "Daft Punk", "duration": "3:45"}),
                json!({"title": "Song B", "artist": "M83", "duration": "nan"}),
                json!({"title": "Song C", "artists": [], "artist": "Air", "duration": -5}),
            ],
            &|_file: &str| false,
        );
        let artists: Vec<&Value> = found.iter().map(|song| &song["artists"]).collect();
        assert_eq!(
            artists,
            vec![&json!(["Daft Punk"]), &json!(["M83"]), &json!(["Air"])]
        );
        let durations: Vec<&Value> = found.iter().map(|song| &song["duration"]).collect();
        assert_eq!(durations, vec![&json!(0), &json!(0), &json!(0)]);
    }
}
