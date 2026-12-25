//! Library storage and download usage (`API-07-12`, `GET /api/library/usage`).
//!
//! The Rust home of `downtify/library/usage.py`: pure functions over what the
//! server already knows — the library listing rows (their `size` and file
//! date), which provider fetched each file and when
//! ([`downtify_db::store::file_providers`]), the download outcomes
//! ([`downtify_db::store::downloads`]) and the daily size snapshots kept in
//! [`downtify_db::store::usage_snapshots`]. The serving step does the I/O.
//!
//! What counts as the library: every file the Library lists, minus the
//! *working copies* — transfers slskd left in its own folder after Downtify
//! copied them into the library, and, while slskd files aren't left in place,
//! any other file in slskd's folder nothing records as a library song. Those
//! copies are listed apart so a source copy is never taken for unique library
//! content.
//!
//! Growth comes from the snapshots; for the days before the first one, the
//! curve is *estimated* from the dates of the files still in the library (when
//! each was downloaded, else its modified time), so it never shows what was
//! deleted since. Duplicates are files holding the same song: *exact* ones
//! share a name and size, *likely* ones the same artist and title (see
//! [`crate::catalog::song_key`]) and a length within [`DURATION_TOLERANCE`].

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Map, Value, json};

use downtify_core::paths::{EXTERNAL_LIBRARY_PREFIX, SLSKD_LIBRARY_PREFIX};
use downtify_db::store::downloads::{OUTCOME_COMPLETED, OUTCOMES};
use downtify_db::store::guess_provider;

use crate::cache_keys::file_content_key_from_name_and_size;
use crate::catalog::song_key;

/// Where a library file lives.
pub const LOCATION_DOWNLOADS: &str = "downloads";
/// A file under slskd's own folder.
pub const LOCATION_SLSKD: &str = "slskd";
/// A file of an extra music folder.
pub const LOCATION_FOLDERS: &str = "folders";

/// Provider of a file nothing recorded and its path doesn't give away.
pub const UNKNOWN: &str = "unknown";

/// Two files of one song may differ this much in length (seconds).
pub const DURATION_TOLERANCE: f64 = 3.0;
/// How many duplicate groups / working copies are listed by name.
pub const EXAMPLES: usize = 50;
/// The growth curve has a point per day up to this many days, then one a week.
pub const DAILY_POINTS_UP_TO: i64 = 90;

/// The period the usage page covers when none is asked for.
pub const DEFAULT_DAYS: i64 = 30;
/// The longest period the usage page covers.
pub const MAX_DAYS: i64 = 365;
/// Periods up to this many days are bucketed per day, longer per week.
pub const DAILY_BUCKETS_UP_TO: i64 = 14;

/// Watch event outcomes that grew the library.
///
/// The literal strings match `downtify/monitor/watch_history.py`'s
/// `OUTCOME_DOWNLOADED` / `OUTCOME_UNKNOWN`; `downtify-library` cannot depend
/// on `downtify-monitor` (that would be a cycle), so they are repeated here.
const OUTCOME_DOWNLOADED: &str = "downloaded";
const OUTCOME_UNKNOWN: &str = "unknown";

/// `{download, unknown}` — the outcomes a file a watch fetched can carry.
pub fn additions_outcomes() -> HashSet<&'static str> {
    HashSet::from([OUTCOME_DOWNLOADED, OUTCOME_UNKNOWN])
}

/// Python's `str(value or '')`: the text of a value, empty when it is falsy.
pub fn str_of(value: Option<&Value>) -> String {
    if !truthy(value) {
        return String::new();
    }
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// Python's `int(value or 0)` with its `try`/`except` returning `0`.
pub fn int_of(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        Some(Value::Bool(flag)) => i64::from(*flag),
        _ => 0,
    }
}

/// A JSON value as a float, `0.0` when absent or unreadable.
fn float_of(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        _ => 0.0,
    }
}

/// Python truthiness: missing, `null`, `false`, `0`, `""`, `[]` and `{}` are
/// false, everything else true.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|float| float != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
pub fn norm_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// Python's `round(value)` for a float — the nearest integer, ties to even.
pub fn py_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// An ISO timestamp as a UTC instant; a naive timestamp counts as UTC, an
/// unreadable one is `None`. Mirrors `monitor/watch_stats.py:parse_time`.
pub fn parse_time(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let value = value?;
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Null => return None,
        other => other.to_string(),
    };
    if text.is_empty() {
        return None;
    }
    if let Some(found) = downtify_db::time::parse_iso(&text) {
        return Some(found);
    }
    chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc())
}

/// A period in days, kept between 1 and [`MAX_DAYS`].
pub fn clamp_days(days: i64) -> i64 {
    days.clamp(1, MAX_DAYS)
}

/// A day for a short period, a week for a long one.
pub fn bucket_days_for(days: i64) -> i64 {
    if days <= DAILY_BUCKETS_UP_TO { 1 } else { 7 }
}

/// `downloads`, `slskd` or `folders` (extra music folders).
pub fn location_of(path: &str) -> String {
    let name = norm_path(path);
    if name.starts_with(SLSKD_LIBRARY_PREFIX) {
        return LOCATION_SLSKD.to_string();
    }
    if name.starts_with(EXTERNAL_LIBRARY_PREFIX) {
        return LOCATION_FOLDERS.to_string();
    }
    LOCATION_DOWNLOADS.to_string()
}

/// A listing row's size, never negative.
fn size_of(entry: &Value) -> i64 {
    int_of(entry.get("size")).max(0)
}

/// The file's extension, lower-cased, else [`UNKNOWN`].
fn format_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or("");
    let suffix = match name.rfind('.') {
        Some(index) if index > 0 => &name[index..],
        _ => "",
    };
    let trimmed = suffix.trim_start_matches('.');
    if trimmed.is_empty() {
        UNKNOWN.to_string()
    } else {
        trimmed.to_lowercase()
    }
}

/// Provider of a file: what recorded it, else what its path gives away.
pub fn provider_of(path: &str, providers: &BTreeMap<String, String>) -> String {
    if let Some(found) = providers.get(path)
        && !found.is_empty()
    {
        return found.clone();
    }
    let guessed = guess_provider(path);
    if !guessed.is_empty() {
        return guessed;
    }
    UNKNOWN.to_string()
}

/// `(library rows, {working copy: size})`.
///
/// *sources* are the recorded transfers still on disk, `{library path: size}`
/// (a path outside the library folders stays as given). While slskd files
/// aren't left in place (*slskd_in_place* false), an `slskd/` file is a working
/// copy too unless *referenced*.
pub fn split_working_copies(
    entries: &[Value],
    sources: &BTreeMap<String, i64>,
    slskd_in_place: bool,
    referenced: &HashSet<String>,
) -> (Vec<Value>, BTreeMap<String, i64>) {
    let mut library: Vec<Value> = Vec::new();
    let mut working: BTreeMap<String, i64> = BTreeMap::new();
    for entry in entries {
        let name = norm_path(&str_of(entry.get("file")));
        if name.is_empty() {
            continue;
        }
        let is_copy = sources.contains_key(&name)
            || (!slskd_in_place
                && name.starts_with(SLSKD_LIBRARY_PREFIX)
                && !referenced.contains(&name));
        if is_copy {
            working.insert(name, size_of(entry));
        } else {
            library.push(entry.clone());
        }
    }
    for (name, size) in sources {
        working.entry(norm_path(name)).or_insert((*size).max(0));
    }
    (library, working)
}

/// `[{id, files, bytes}]`, biggest first, from `(id, size)` pairs.
fn breakdown(rows: impl IntoIterator<Item = (String, i64)>) -> Vec<Value> {
    let mut files: BTreeMap<String, i64> = BTreeMap::new();
    let mut sizes: BTreeMap<String, i64> = BTreeMap::new();
    for (key, size) in rows {
        *files.entry(key.clone()).or_insert(0) += 1;
        *sizes.entry(key).or_insert(0) += size;
    }
    let mut out: Vec<Value> = files
        .iter()
        .map(|(key, count)| {
            json!({
                "id": key,
                "files": count,
                "bytes": sizes.get(key).copied().unwrap_or(0),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        int_of(b.get("bytes"))
            .cmp(&int_of(a.get("bytes")))
            .then_with(|| int_of(b.get("files")).cmp(&int_of(a.get("files"))))
            .then_with(|| str_of(a.get("id")).cmp(&str_of(b.get("id"))))
    });
    out
}

/// Size of the library, by provider, location and format.
pub fn library_totals(entries: &[Value], providers: &BTreeMap<String, String>) -> Value {
    let sized: Vec<(String, i64)> = entries
        .iter()
        .map(|entry| (norm_path(&str_of(entry.get("file"))), size_of(entry)))
        .collect();
    let bytes: i64 = sized.iter().map(|(_name, size)| *size).sum();
    json!({
        "files": sized.len(),
        "bytes": bytes,
        "by_provider": breakdown(sized.iter().map(|(name, size)| (provider_of(name, providers), *size))),
        "by_location": breakdown(sized.iter().map(|(name, size)| (location_of(name), *size))),
        "by_format": breakdown(sized.iter().map(|(name, size)| (format_of(name), *size))),
    })
}

/// When each file came into the library: the download time the provider
/// records keep, else the file's modified time.
pub fn added_times(
    entries: &[Value],
    recorded: &BTreeMap<String, String>,
) -> BTreeMap<String, DateTime<Utc>> {
    let mut times: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
    for entry in entries {
        let name = norm_path(&str_of(entry.get("file")));
        let mut moment = recorded
            .get(&name)
            .and_then(|text| parse_time(Some(&Value::String(text.clone()))));
        if moment.is_none() {
            let stamp = float_of(entry.get("added"));
            if stamp > 0.0 {
                moment = from_unix_seconds(stamp);
            }
        }
        if let Some(moment) = moment {
            times.insert(name, moment);
        }
    }
    times
}

/// `datetime.fromtimestamp(stamp, utc)`.
fn from_unix_seconds(stamp: f64) -> Option<DateTime<Utc>> {
    let total = (stamp * 1_000_000_000.0).round() as i64;
    DateTime::<Utc>::from_timestamp(
        total.div_euclid(1_000_000_000),
        total.rem_euclid(1_000_000_000) as u32,
    )
}

/// Which of *count* buckets of *bucket_days* ending *now* holds *moment*
/// (oldest first), or `None`.
fn bucket_index(
    moment: DateTime<Utc>,
    now: DateTime<Utc>,
    bucket_days: i64,
    count: i64,
) -> Option<i64> {
    if moment > now {
        return None;
    }
    let span_secs = (bucket_days * 86_400) as f64;
    let diff = (now - moment).num_milliseconds() as f64 / 1000.0;
    let index = count - 1 - (diff / span_secs).floor() as i64;
    if (0..count).contains(&index) {
        Some(index)
    } else {
        None
    }
}

/// Songs still in the library that came in during the last *days*: how many,
/// their size, by provider and per day or week.
pub fn period_added(
    entries: &[Value],
    times: &BTreeMap<String, DateTime<Utc>>,
    providers: &BTreeMap<String, String>,
    now: DateTime<Utc>,
    days: i64,
) -> Value {
    let bucket_days = bucket_days_for(days);
    let count = (days + bucket_days - 1) / bucket_days;
    let mut series: Vec<Value> = (0..count)
        .map(|_| json!({"files": 0, "bytes": 0}))
        .collect();
    let start = now - Duration::days(days);
    let mut added: Vec<(String, i64)> = Vec::new();
    for entry in entries {
        let name = norm_path(&str_of(entry.get("file")));
        let Some(moment) = times.get(&name).copied() else {
            continue;
        };
        if moment < start || moment > now {
            continue;
        }
        let size = size_of(entry);
        added.push((name, size));
        if let Some(index) = bucket_index(moment, now, bucket_days, count) {
            let slot = &mut series[index as usize];
            slot["files"] = json!(int_of(slot.get("files")) + 1);
            slot["bytes"] = json!(int_of(slot.get("bytes")) + size);
        }
    }
    let bytes: i64 = added.iter().map(|(_name, size)| *size).sum();
    json!({
        "files": added.len(),
        "bytes": bytes,
        "by_provider": breakdown(added.iter().map(|(name, size)| (provider_of(name, providers), *size))),
        "bucket_days": bucket_days,
        "series": series,
    })
}

/// How big today's files added up to at a given moment.
struct Estimate {
    moments: Vec<DateTime<Utc>>,
    running: Vec<i64>,
}

impl Estimate {
    fn new(entries: &[Value], times: &BTreeMap<String, DateTime<Utc>>) -> Self {
        let mut dated: Vec<(DateTime<Utc>, i64)> = Vec::new();
        for entry in entries {
            let name = norm_path(&str_of(entry.get("file")));
            if let Some(moment) = times.get(&name) {
                dated.push((*moment, size_of(entry)));
            }
        }
        dated.sort_by_key(|pair| pair.0);
        let moments: Vec<DateTime<Utc>> = dated.iter().map(|(moment, _size)| *moment).collect();
        let mut running = vec![0i64];
        for (_moment, size) in &dated {
            running.push(running.last().copied().unwrap_or(0) + size);
        }
        Estimate { moments, running }
    }

    /// `(files, bytes)` of the files that came in before *end*.
    fn before(&self, end: DateTime<Utc>) -> (i64, i64) {
        let count = self.moments.partition_point(|moment| *moment < end);
        (count as i64, self.running[count])
    }
}

/// One growth-curve point.
fn point(day: NaiveDate, files: i64, size: i64, estimated: bool) -> Value {
    json!({
        "day": day.format("%Y-%m-%d").to_string(),
        "files": files,
        "bytes": size,
        "estimated": estimated,
    })
}

/// The library's size at the end of each day (or week) of the last *days*,
/// oldest first, ending with *current* (`(files, bytes)`).
///
/// A day takes the latest snapshot up to it; a day before the first snapshot
/// is `estimated` from the dates of today's files.
pub fn growth(
    snapshots: &[Value],
    entries: &[Value],
    times: &BTreeMap<String, DateTime<Utc>>,
    now: DateTime<Utc>,
    days: i64,
    current: (i64, i64),
) -> Value {
    let step = if days <= DAILY_POINTS_UP_TO { 1 } else { 7 };
    let count = days / step + 1;
    let today = now.date_naive();
    let mut by_day: Vec<(String, Value)> = snapshots
        .iter()
        .filter(|row| !str_of(row.get("day")).is_empty())
        .map(|row| (str_of(row.get("day")), row.clone()))
        .collect();
    by_day.sort_by(|a, b| a.0.cmp(&b.0));
    let estimate = Estimate::new(entries, times);
    let mut points: Vec<Value> = Vec::new();
    for index in 0..count {
        let day = today
            .checked_sub_signed(Duration::days((count - 1 - index) * step))
            .unwrap_or(today);
        let snapshot = latest_on(&by_day, &day.format("%Y-%m-%d").to_string());
        if day == today {
            points.push(point(day, current.0, current.1, false));
        } else if let Some(snapshot) = snapshot {
            points.push(point(
                day,
                int_of(snapshot.get("files")),
                int_of(snapshot.get("bytes")),
                false,
            ));
        } else {
            let end = day
                .checked_add_signed(Duration::days(1))
                .and_then(|next| next.and_hms_opt(0, 0, 0))
                .map(|naive| naive.and_utc())
                .unwrap_or(now);
            let (files, size) = estimate.before(end);
            points.push(point(day, files, size, true));
        }
    }
    let first = &points[0];
    let last = &points[points.len() - 1];
    let change = int_of(last.get("bytes")) - int_of(first.get("bytes"));
    let per_day = py_round(change as f64 / ((count - 1) * step).max(1) as f64);
    json!({
        "step_days": step,
        "points": points,
        "change": {
            "files": int_of(last.get("files")) - int_of(first.get("files")),
            "bytes": change,
        },
        "per_day_bytes": per_day,
        "since": if by_day.is_empty() { Value::Null } else { Value::String(by_day[0].0.clone()) },
    })
}

/// The latest row whose day is not later than *day*.
fn latest_on<'a>(by_day: &'a [(String, Value)], day: &str) -> Option<&'a Value> {
    let mut found: Option<&Value> = None;
    for (key, row) in by_day {
        if key.as_str() > day {
            break;
        }
        found = Some(row);
    }
    found
}

/// Days until the disk fills at *per_day_bytes*, if it grows.
pub fn forecast_days(disk: Option<&BTreeMap<String, i64>>, per_day_bytes: i64) -> Option<i64> {
    let disk = disk?;
    if per_day_bytes <= 0 {
        return None;
    }
    let free = disk.get("free").copied().unwrap_or(0).max(0);
    Some(free / per_day_bytes)
}

/// Union-find over file names.
struct Groups {
    parent: HashMap<String, String>,
}

impl Groups {
    fn new() -> Self {
        Groups {
            parent: HashMap::new(),
        }
    }

    fn find(&mut self, name: &str) -> String {
        self.parent
            .entry(name.to_string())
            .or_insert_with(|| name.to_string());
        let mut root = name.to_string();
        while self.parent[&root] != root {
            root = self.parent[&root].clone();
        }
        let mut node = name.to_string();
        while node != root {
            let next = self.parent[&node].clone();
            self.parent.insert(node.clone(), root.clone());
            node = next;
        }
        root
    }

    fn join(&mut self, names: &[String]) {
        let roots: Vec<String> = names.iter().map(|name| self.find(name)).collect();
        let Some(first) = roots.first().cloned() else {
            return;
        };
        for root in roots.iter().skip(1) {
            self.parent.insert(root.clone(), first.clone());
        }
    }
}

/// A row's duration in seconds, `0.0` when absent.
fn duration_of(entry: &Value) -> f64 {
    float_of(entry.get("duration"))
}

/// Files of one artist/title whose lengths chain within the tolerance; files
/// of unknown length never match on it.
fn same_length_runs(rows: &[Value]) -> Vec<Vec<String>> {
    let mut timed: Vec<(f64, String)> = rows
        .iter()
        .filter_map(|row| {
            let length = duration_of(row);
            if length != 0.0 {
                Some((length, norm_path(&str_of(row.get("file")))))
            } else {
                None
            }
        })
        .collect();
    timed.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    let mut runs: Vec<Vec<String>> = Vec::new();
    let mut run: Vec<String> = Vec::new();
    let mut previous = 0.0f64;
    for (length, name) in timed {
        if !run.is_empty() && length - previous > DURATION_TOLERANCE {
            runs.push(std::mem::take(&mut run));
        }
        run.push(name);
        previous = length;
    }
    if !run.is_empty() {
        runs.push(run);
    }
    runs.into_iter().filter(|names| names.len() > 1).collect()
}

/// The content key of a listing row (`catalog.entry_content_key`), over JSON.
fn content_key_of(entry: &Value) -> String {
    let size = match entry.get("size") {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64))
            .unwrap_or(0),
        Some(Value::String(text)) if text.trim().is_empty() => 0,
        Some(Value::String(text)) => match text.trim().parse::<i64>() {
            Ok(value) => value,
            Err(_) => return String::new(),
        },
        Some(Value::Bool(flag)) => i64::from(*flag),
        _ => 0,
    };
    file_content_key_from_name_and_size(&str_of(entry.get("file")), size).unwrap_or_default()
}

/// Library files holding the same song more than once.
///
/// `bytes` is what keeping only the biggest file of each group would free.
/// `examples` lists the *limit* groups that would free most (every group with
/// `None`). Copies in different accounts' own folders (*user_folders*) are each
/// their account's song, not duplicates of each other.
pub fn duplicates(
    entries: &[Value],
    providers: &BTreeMap<String, String>,
    limit: Option<usize>,
    user_folders: &[String],
) -> Value {
    let folders: HashSet<String> = user_folders
        .iter()
        .map(|folder| folder.to_lowercase())
        .collect();
    let scope = |name: &str| -> String {
        match name.split_once('/') {
            Some((top, _rest)) => {
                let folded = top.to_lowercase();
                if folders.contains(&folded) {
                    folded
                } else {
                    String::new()
                }
            }
            None => String::new(),
        }
    };

    let mut by_file: BTreeMap<String, Value> = BTreeMap::new();
    for entry in entries {
        let name = norm_path(&str_of(entry.get("file")));
        if name.is_empty() {
            continue;
        }
        by_file.insert(name, entry.clone());
    }

    let mut groups = Groups::new();
    let mut by_key: HashMap<String, Vec<String>> = HashMap::new();
    let mut by_song: HashMap<String, Vec<Value>> = HashMap::new();
    for (name, entry) in &by_file {
        let key = content_key_of(entry);
        if !key.is_empty() {
            by_key
                .entry(format!("{}\u{0}{key}", scope(name)))
                .or_default()
                .push(name.clone());
        }
        let song = song_key(&str_of(entry.get("artist")), &str_of(entry.get("title")));
        if song != "|" {
            by_song
                .entry(format!("{}\u{0}{song}", scope(name)))
                .or_default()
                .push(entry.clone());
        }
    }
    for names in by_key.values() {
        if names.len() > 1 {
            groups.join(names);
        }
    }
    for rows in by_song.values() {
        if rows.len() > 1 {
            for run in same_length_runs(rows) {
                groups.join(&run);
            }
        }
    }

    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    for name in by_file.keys() {
        members
            .entry(groups.find(name))
            .or_default()
            .push(name.clone());
    }
    let mut found: Vec<Value> = Vec::new();
    for names in members.values() {
        if names.len() > 1 {
            let mut sorted = names.clone();
            sorted.sort();
            found.push(duplicate_group(&sorted, &by_file, providers));
        }
    }
    found.sort_by(|a, b| {
        int_of(b.get("bytes"))
            .cmp(&int_of(a.get("bytes")))
            .then_with(|| first_file_of(a).cmp(&first_file_of(b)))
    });

    let files_count = |group: &Value| -> i64 {
        group
            .get("files")
            .and_then(Value::as_array)
            .map(|files| files.len() as i64)
            .unwrap_or(0)
            - 1
    };
    let files_of = |kind: &str| -> i64 {
        found
            .iter()
            .filter(|group| str_of(group.get("kind")) == kind)
            .map(&files_count)
            .sum()
    };
    let bytes_of = |kind: &str| -> i64 {
        found
            .iter()
            .filter(|group| str_of(group.get("kind")) == kind)
            .map(|group| int_of(group.get("bytes")))
            .sum()
    };
    let groups_of = |kind: &str| -> i64 {
        found
            .iter()
            .filter(|group| str_of(group.get("kind")) == kind)
            .count() as i64
    };
    let examples = match limit {
        None => found.clone(),
        Some(limit) => found.iter().take(limit).cloned().collect::<Vec<_>>(),
    };
    json!({
        "groups": found.len(),
        "files": found.iter().map(&files_count).sum::<i64>(),
        "bytes": found.iter().map(|group| int_of(group.get("bytes"))).sum::<i64>(),
        "exact": {"groups": groups_of("exact"), "files": files_of("exact"), "bytes": bytes_of("exact")},
        "likely": {"groups": groups_of("likely"), "files": files_of("likely"), "bytes": bytes_of("likely")},
        "examples": examples,
    })
}

/// The `file` of a group's first listed copy.
fn first_file_of(group: &Value) -> String {
    group
        .get("files")
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .map(|row| str_of(row.get("file")))
        .unwrap_or_default()
}

/// One duplicate group's detail.
fn duplicate_group(
    names: &[String],
    by_file: &BTreeMap<String, Value>,
    providers: &BTreeMap<String, String>,
) -> Value {
    let rows: Vec<&Value> = names.iter().map(|name| &by_file[name]).collect();
    let sizes: Vec<i64> = rows.iter().map(|row| size_of(row)).collect();
    let keys: HashSet<String> = rows.iter().map(|row| content_key_of(row)).collect();
    let exact = keys.len() == 1 && !keys.contains("");
    let first = rows[0];
    let total: i64 = sizes.iter().sum();
    let max = sizes.iter().copied().max().unwrap_or(0);
    let mut files: Vec<Value> = names
        .iter()
        .zip(rows.iter())
        .zip(sizes.iter())
        .map(|((name, row), size)| {
            json!({
                "file": name,
                "bytes": size,
                "provider": provider_of(name, providers),
                "codec": str_of(row.get("codec")),
                "bitrate": int_of(row.get("bitrate")),
                "title": str_of(row.get("title")),
                "artist": str_of(row.get("artist")),
                "album": str_of(row.get("album")),
                "duration": duration_of(row),
            })
        })
        .collect();
    files.sort_by(|a, b| {
        int_of(b.get("bytes"))
            .cmp(&int_of(a.get("bytes")))
            .then_with(|| str_of(a.get("file")).cmp(&str_of(b.get("file"))))
    });
    json!({
        "kind": if exact { "exact" } else { "likely" },
        "title": str_of(first.get("title")),
        "artist": str_of(first.get("artist")),
        "bytes": total - max,
        "files": files,
    })
}

/// How the downloads of the last *days* ended, per day or week.
pub fn download_totals(
    rows: &[Value],
    now: DateTime<Utc>,
    days: i64,
    first_at: Option<String>,
) -> Value {
    let bucket_days = bucket_days_for(days);
    let count = (days + bucket_days - 1) / bucket_days;
    let mut series: Vec<Value> = (0..count)
        .map(|_| json!({"completed": 0, "skipped": 0, "failed": 0}))
        .collect();
    let mut totals: BTreeMap<&'static str, i64> =
        OUTCOMES.iter().map(|outcome| (*outcome, 0)).collect();
    let mut completed: Vec<(String, i64)> = Vec::new();
    let start = now - Duration::days(days);
    for row in rows {
        let Some(moment) = parse_time(row.get("at")) else {
            continue;
        };
        let outcome = str_of(row.get("outcome"));
        if !totals.contains_key(outcome.as_str()) || moment < start {
            continue;
        }
        *totals.get_mut(outcome.as_str()).expect("known outcome") += 1;
        if let Some(index) = bucket_index(moment, now, bucket_days, count) {
            let slot = &mut series[index as usize];
            slot[outcome.as_str()] = json!(int_of(slot.get(outcome.as_str())) + 1);
        }
        if outcome == OUTCOME_COMPLETED {
            let provider = str_of(row.get("provider"));
            let provider = if provider.is_empty() {
                UNKNOWN.to_string()
            } else {
                provider
            };
            completed.push((provider, int_of(row.get("bytes")).max(0)));
        }
    }
    let bytes: i64 = completed.iter().map(|(_provider, size)| *size).sum();
    let mut map = Map::new();
    for (outcome, count) in &totals {
        map.insert((*outcome).to_string(), json!(count));
    }
    map.insert("bytes".to_string(), json!(bytes));
    map.insert(
        "by_provider".to_string(),
        Value::Array(breakdown(
            completed
                .iter()
                .map(|(provider, size)| (provider.clone(), *size)),
        )),
    );
    map.insert("bucket_days".to_string(), json!(bucket_days));
    map.insert("series".to_string(), Value::Array(series));
    map.insert(
        "since".to_string(),
        match first_at {
            Some(value) => Value::String(value),
            None => Value::Null,
        },
    );
    Value::Object(map)
}

/// Everything the library usage page shows but the folder scan.
///
/// *entries* are the listing rows, *providers* `{path: provider}`, *recorded*
/// `{path: download time}`, *sources* the recorded slskd transfers still on
/// disk (see [`split_working_copies`]), *snapshots* the daily sizes kept,
/// *downloads* the download log rows of the period and *disk* the downloads
/// folder's volume (`{total, used, free}`).
///
/// The `forecast` ([`crate::storage_forecast::storage_forecast`]) reads its own
/// [`crate::storage_forecast::WINDOW_DAYS`], whatever the period:
/// *forecast_snapshots* are the snapshots of that window (*snapshots* when
/// `None`), *watch_events* the Playlist Monitor's history, *watched_playlists*
/// each watched playlist's `{id, name, expected, held, failing}` and *queued*
/// the songs waiting in the queue.
#[allow(clippy::too_many_arguments)]
pub fn usage_report(
    entries: &[Value],
    providers: &BTreeMap<String, String>,
    recorded: &BTreeMap<String, String>,
    sources: &BTreeMap<String, i64>,
    slskd_in_place: bool,
    referenced: &HashSet<String>,
    snapshots: &[Value],
    downloads: &[Value],
    downloads_since: Option<String>,
    disk: Option<&BTreeMap<String, i64>>,
    now: DateTime<Utc>,
    days: i64,
    forecast_snapshots: Option<&[Value]>,
    watch_events: &[Value],
    watched_playlists: &[Value],
    queued: i64,
    user_folders: &[String],
) -> Value {
    let days = clamp_days(days);
    let (library, working) = split_working_copies(entries, sources, slskd_in_place, referenced);
    let totals = library_totals(&library, providers);
    let times = added_times(&library, recorded);
    let current = (int_of(totals.get("files")), int_of(totals.get("bytes")));
    let grown = growth(snapshots, &library, &times, now, days, current);
    let mut largest: Vec<(String, i64)> = working
        .iter()
        .map(|(name, size)| (name.clone(), *size))
        .collect();
    largest.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let forecast_value = forecast(
        &library,
        &times,
        &totals,
        forecast_snapshots.unwrap_or(snapshots),
        watch_events,
        watched_playlists,
        queued,
        disk,
        now,
    );
    let full = if str_of(forecast_value.get("status")) == crate::storage_forecast::STATUS_OK {
        forecast_value.get("full").cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let disk_value = match disk {
        None => Value::Null,
        Some(disk) => {
            let days_left = if matches!(full, Value::Null) || truthy(full.get("beyond")) {
                Value::Null
            } else {
                json!(int_of(full.get("days")))
            };
            let mut map = Map::new();
            for (key, value) in disk {
                map.insert(key.clone(), json!(value));
            }
            map.insert("days_left".to_string(), days_left);
            Value::Object(map)
        }
    };
    let working_value = json!({
        "files": working.len(),
        "bytes": working.values().sum::<i64>(),
        "slskd_in_place": slskd_in_place,
        "examples": largest
            .iter()
            .take(EXAMPLES)
            .map(|(name, size)| json!({"file": name, "bytes": size}))
            .collect::<Vec<_>>(),
    });
    let mut report = Map::new();
    report.insert("days".to_string(), json!(days));
    report.insert("generated_at".to_string(), json!(now.to_rfc3339()));
    report.insert("library".to_string(), totals);
    report.insert(
        "period".to_string(),
        period_added(&library, &times, providers, now, days),
    );
    report.insert("growth".to_string(), grown);
    report.insert(
        "downloads".to_string(),
        download_totals(downloads, now, days, downloads_since),
    );
    report.insert(
        "duplicates".to_string(),
        duplicates(&library, providers, Some(EXAMPLES), user_folders),
    );
    report.insert("working".to_string(), working_value);
    report.insert("disk".to_string(), disk_value);
    report.insert("forecast".to_string(), forecast_value);
    Value::Object(report)
}

/// The disk forecast, over the library's own sizes and the Monitor's watch
/// history.
#[allow(clippy::too_many_arguments)]
fn forecast(
    library: &[Value],
    times: &BTreeMap<String, DateTime<Utc>>,
    totals: &Value,
    snapshots: &[Value],
    watch_events: &[Value],
    watched_playlists: &[Value],
    queued: i64,
    disk: Option<&BTreeMap<String, i64>>,
    now: DateTime<Utc>,
) -> Value {
    let current = (int_of(totals.get("files")), int_of(totals.get("bytes")));
    let window = growth(
        snapshots,
        library,
        times,
        now,
        crate::storage_forecast::WINDOW_DAYS,
        current,
    );
    let mut sizes: BTreeMap<String, i64> = BTreeMap::new();
    for entry in library {
        let name = norm_path(&str_of(entry.get("file")));
        if name.is_empty() {
            continue;
        }
        sizes.insert(name, size_of(entry));
    }
    let files = int_of(totals.get("files"));
    let bytes = int_of(totals.get("bytes"));
    let average = if files != 0 { bytes / files } else { 0 };
    let points: Vec<Value> = window
        .get("points")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let since = now - Duration::days(crate::storage_forecast::WINDOW_DAYS + 1);
    let additions = crate::storage_forecast::watch_additions(watch_events, &sizes, since);
    let still_to_come = crate::storage_forecast::backlog(queued, watched_playlists, average);
    crate::storage_forecast::storage_forecast(&points, &additions, disk, still_to_come, now)
}

/// What [`downtify_db::store::usage_snapshots::UsageSnapshots`] keeps of a
/// [`usage_report`].
pub fn snapshot_of(report: &Value) -> Value {
    let library = report.get("library").cloned().unwrap_or(Value::Null);
    let working = report.get("working").cloned().unwrap_or(Value::Null);
    json!({
        "files": int_of(library.get("files")),
        "bytes": int_of(library.get("bytes")),
        "working_files": int_of(working.get("files")),
        "working_bytes": int_of(working.get("bytes")),
        "by_provider": library.get("by_provider").cloned().unwrap_or(Value::Null),
        "by_location": library.get("by_location").cloned().unwrap_or(Value::Null),
    })
}

/// The same as [`snapshot_of`], without the rest of the report (what the hourly
/// reading needs).
pub fn library_snapshot(
    entries: &[Value],
    providers: &BTreeMap<String, String>,
    sources: &BTreeMap<String, i64>,
    slskd_in_place: bool,
    referenced: &HashSet<String>,
) -> Value {
    let (library, working) = split_working_copies(entries, sources, slskd_in_place, referenced);
    let totals = library_totals(&library, providers);
    json!({
        "files": int_of(totals.get("files")),
        "bytes": int_of(totals.get("bytes")),
        "working_files": working.len(),
        "working_bytes": working.values().sum::<i64>(),
        "by_provider": totals.get("by_provider").cloned().unwrap_or(Value::Null),
        "by_location": totals.get("by_location").cloned().unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 12, 0, 0).unwrap()
    }

    const MB: i64 = 1024 * 1024;

    fn row(file: &str, size: i64) -> Value {
        json!({"file": file, "size": size, "title": "", "artist": ""})
    }

    fn aged(file: &str, size: i64, days_ago: i64) -> Value {
        let added = (at_now() - Duration::days(days_ago)).timestamp();
        json!({"file": file, "size": size, "title": "", "artist": "", "added": added})
    }

    fn providers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn a_file_lives_in_downloads_slskd_or_an_extra_folder() {
        assert_eq!(location_of("Artist - Song.mp3"), "downloads");
        assert_eq!(location_of("slskd/user/Song.flac"), "slskd");
        assert_eq!(location_of("ext/abc123/Album/Song.mp3"), "folders");
    }

    #[test]
    fn a_recorded_transfer_is_a_working_copy_not_library_content() {
        let rows = vec![row("Song.flac", 30 * MB), row("slskd/u/Song.flac", 29 * MB)];
        let sources = BTreeMap::from([("slskd/u/Song.flac".to_string(), 29 * MB)]);
        let (library, working) = split_working_copies(&rows, &sources, true, &HashSet::new());
        assert_eq!(
            library
                .iter()
                .map(|r| str_of(r.get("file")))
                .collect::<Vec<_>>(),
            vec!["Song.flac"]
        );
        assert_eq!(working, sources);
    }

    #[test]
    fn a_transfer_outside_the_library_folders_still_counts() {
        let rows = vec![row("Song.flac", MB)];
        let sources = BTreeMap::from([("../slskd/u/Song.flac".to_string(), 5)]);
        let (library, working) = split_working_copies(&rows, &sources, false, &HashSet::new());
        assert_eq!(library.len(), 1);
        assert_eq!(working, sources);
    }

    #[test]
    fn unreferenced_slskd_files_are_working_copies_when_not_kept_there() {
        let rows = vec![
            row("slskd/u/Kept.flac", 10),
            row("slskd/u/Leftover.flac", 20),
            row("Song.mp3", 30),
        ];
        let referenced: HashSet<String> = ["slskd/u/Kept.flac"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (library, working) = split_working_copies(&rows, &BTreeMap::new(), false, &referenced);
        let mut names: Vec<String> = library.iter().map(|r| str_of(r.get("file"))).collect();
        names.sort();
        assert_eq!(names, vec!["Song.mp3", "slskd/u/Kept.flac"]);
        assert_eq!(
            working,
            BTreeMap::from([("slskd/u/Leftover.flac".to_string(), 20)])
        );
    }

    #[test]
    fn slskd_files_are_the_library_while_they_are_left_in_place() {
        let rows = vec![row("slskd/u/Song.flac", MB)];
        let (library, working) =
            split_working_copies(&rows, &BTreeMap::new(), true, &HashSet::new());
        assert_eq!(library.len(), 1);
        assert!(working.is_empty());
    }

    #[test]
    fn totals_break_down_by_provider_location_and_format() {
        let rows = vec![
            row("A.mp3", 10 * MB),
            row("B.mp3", 5 * MB),
            row("slskd/u/C.flac", 40 * MB),
            row("ext/f1/D.mp3", MB),
        ];
        let totals = library_totals(&rows, &providers(&[("A.mp3", "youtube-music")]));
        assert_eq!(int_of(totals.get("files")), 4);
        assert_eq!(int_of(totals.get("bytes")), 56 * MB);
        assert_eq!(
            totals["by_provider"],
            json!([
                {"id": "slskd", "files": 1, "bytes": 40 * MB},
                {"id": "youtube-music", "files": 1, "bytes": 10 * MB},
                {"id": "unknown", "files": 1, "bytes": 5 * MB},
                {"id": "folder", "files": 1, "bytes": MB},
            ])
        );
        let ids: Vec<String> = totals["by_location"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| str_of(b.get("id")))
            .collect();
        assert_eq!(ids, vec!["slskd", "downloads", "folders"]);
        assert_eq!(
            totals["by_format"][0],
            json!({"id": "flac", "files": 1, "bytes": 40 * MB})
        );
    }

    #[test]
    fn a_recorded_download_time_wins_over_the_file_date() {
        let rows = vec![aged("A.mp3", MB, 100), aged("B.mp3", MB, 3)];
        let recorded = BTreeMap::from([(
            "A.mp3".to_string(),
            (at_now() - Duration::days(1)).to_rfc3339(),
        )]);
        let times = added_times(&rows, &recorded);
        assert_eq!(times["A.mp3"], at_now() - Duration::days(1));
        assert_eq!(times["B.mp3"], at_now() - Duration::days(3));
    }

    #[test]
    fn the_period_counts_what_came_in_by_provider_and_bucket() {
        let rows = vec![
            aged("Old.mp3", 7, 40),
            aged("A.mp3", 10, 1),
            aged("B.mp3", 20, 2),
            aged("slskd/u/C.flac", 100, 6),
        ];
        let times = added_times(&rows, &BTreeMap::new());
        let period = period_added(
            &rows,
            &times,
            &providers(&[("A.mp3", "youtube")]),
            at_now(),
            7,
        );
        assert_eq!(int_of(period.get("files")), 3);
        assert_eq!(int_of(period.get("bytes")), 130);
        assert_eq!(int_of(period.get("bucket_days")), 1);
        let series = period["series"].as_array().unwrap();
        assert_eq!(series.len(), 7);
        assert_eq!(series[series.len() - 2], json!({"files": 1, "bytes": 10}));
        assert_eq!(series[series.len() - 3], json!({"files": 1, "bytes": 20}));
        let counts: HashMap<String, i64> = period["by_provider"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (str_of(p.get("id")), int_of(p.get("files"))))
            .collect();
        assert_eq!(counts["slskd"], 1);
        assert_eq!(counts["youtube"], 1);
        assert_eq!(counts["unknown"], 1);
    }

    #[test]
    fn a_long_period_is_bucketed_by_week() {
        let period = period_added(&[], &BTreeMap::new(), &BTreeMap::new(), at_now(), 90);
        assert_eq!(int_of(period.get("bucket_days")), 7);
        assert_eq!(period["series"].as_array().unwrap().len(), 13);
    }

    #[test]
    fn growth_is_estimated_from_file_dates_before_the_first_snapshot() {
        let rows = vec![aged("A.mp3", 10, 5), aged("B.mp3", 20, 2)];
        let times = added_times(&rows, &BTreeMap::new());
        let grown = growth(&[], &rows, &times, at_now(), 7, (2, 30));
        let points = grown["points"].as_array().unwrap();
        assert_eq!(points.len(), 8);
        assert_eq!(
            points[0],
            json!({"day": "2026-10-20", "files": 0, "bytes": 0, "estimated": true})
        );
        assert_eq!(int_of(points[3].get("bytes")), 10);
        assert_eq!(int_of(points[points.len() - 2].get("bytes")), 30);
        assert_eq!(
            points[points.len() - 1],
            json!({"day": "2026-10-27", "files": 2, "bytes": 30, "estimated": false})
        );
        assert_eq!(grown["change"], json!({"files": 2, "bytes": 30}));
        assert!(grown["since"].is_null());
    }

    #[test]
    fn growth_takes_the_latest_snapshot_up_to_each_day() {
        let snapshots = vec![
            json!({"day": "2026-10-10", "files": 1, "bytes": 100}),
            json!({"day": "2026-10-23", "files": 3, "bytes": 300}),
            json!({"day": "2026-10-25", "files": 2, "bytes": 250}),
        ];
        let grown = growth(&snapshots, &[], &BTreeMap::new(), at_now(), 7, (4, 400));
        let by_day: HashMap<String, Value> = grown["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (str_of(p.get("day")), p.clone()))
            .collect();
        assert_eq!(int_of(by_day["2026-10-20"].get("bytes")), 100);
        assert_eq!(int_of(by_day["2026-10-22"].get("bytes")), 100);
        assert_eq!(int_of(by_day["2026-10-23"].get("bytes")), 300);
        assert_eq!(int_of(by_day["2026-10-24"].get("bytes")), 300);
        assert_eq!(int_of(by_day["2026-10-26"].get("bytes")), 250);
        assert!(
            grown["points"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| !truthy(p.get("estimated")))
        );
        assert_eq!(grown["change"], json!({"files": 3, "bytes": 300}));
        assert_eq!(int_of(grown.get("per_day_bytes")), py_round(300.0 / 7.0));
        assert_eq!(str_of(grown.get("since")), "2026-10-10");
    }

    #[test]
    fn a_year_of_growth_has_a_point_a_week() {
        let grown = growth(&[], &[], &BTreeMap::new(), at_now(), 365, (0, 0));
        assert_eq!(int_of(grown.get("step_days")), 7);
        let points = grown["points"].as_array().unwrap();
        assert_eq!(points.len(), 53);
        assert_eq!(str_of(points[points.len() - 1].get("day")), "2026-10-27");
    }

    #[test]
    fn the_disk_fills_at_the_rate_the_library_grows() {
        let disk = BTreeMap::from([("free".to_string(), 1000)]);
        assert_eq!(forecast_days(Some(&disk), 10), Some(100));
        assert_eq!(forecast_days(Some(&disk), 0), None);
        assert_eq!(forecast_days(Some(&disk), -5), None);
        assert_eq!(forecast_days(None, 10), None);
    }

    #[test]
    fn the_same_file_in_two_folders_is_an_exact_duplicate() {
        let rows = vec![
            json!({"file": "Mix A/Artist - Song.mp3", "size": 8 * MB, "artist": "Artist", "title": "Song"}),
            json!({"file": "Mix B/Artist - Song.mp3", "size": 8 * MB, "artist": "Artist", "title": "Song"}),
            json!({"file": "Other.mp3", "size": 3 * MB, "artist": "Else", "title": "Other"}),
        ];
        let found = duplicates(&rows, &BTreeMap::new(), Some(EXAMPLES), &[]);
        assert_eq!(int_of(found.get("groups")), 1);
        assert_eq!(int_of(found.get("files")), 1);
        assert_eq!(int_of(found.get("bytes")), 8 * MB);
        assert_eq!(
            found["exact"],
            json!({"groups": 1, "files": 1, "bytes": 8 * MB})
        );
        assert_eq!(int_of(found["likely"].get("groups")), 0);
        let group = &found["examples"][0];
        assert_eq!(str_of(group.get("kind")), "exact");
        let names: Vec<String> = group["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| str_of(f.get("file")))
            .collect();
        assert_eq!(
            names,
            vec!["Mix A/Artist - Song.mp3", "Mix B/Artist - Song.mp3"]
        );
    }

    #[test]
    fn one_song_from_two_providers_is_a_likely_duplicate() {
        let rows = vec![
            json!({"file": "Artist - Song.mp3", "size": 8 * MB, "artist": "Artist", "title": "Song", "duration": 200.0}),
            json!({"file": "slskd/u/01 Song.flac", "size": 30 * MB, "artist": "Artist; Guest", "title": "Song (feat. Guest)", "duration": 201.5}),
        ];
        let found = duplicates(
            &rows,
            &providers(&[("Artist - Song.mp3", "youtube-music")]),
            Some(EXAMPLES),
            &[],
        );
        assert_eq!(
            found["likely"],
            json!({"groups": 1, "files": 1, "bytes": 8 * MB})
        );
        let group = &found["examples"][0];
        assert_eq!(str_of(group.get("kind")), "likely");
        let pairs: Vec<(String, String)> = group["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (str_of(f.get("file")), str_of(f.get("provider"))))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("slskd/u/01 Song.flac".to_string(), "slskd".to_string()),
                ("Artist - Song.mp3".to_string(), "youtube-music".to_string()),
            ]
        );
    }

    #[test]
    fn songs_of_different_lengths_are_not_duplicates() {
        for (first, second) in [(200.0, 230.0), (0.0, 200.0)] {
            let rows = vec![
                json!({"file": "A.mp3", "size": 1, "artist": "Artist", "title": "Song", "duration": first}),
                json!({"file": "B.mp3", "size": 2, "artist": "Artist", "title": "Song", "duration": second}),
            ];
            assert_eq!(
                int_of(duplicates(&rows, &BTreeMap::new(), Some(EXAMPLES), &[]).get("groups")),
                0
            );
        }
    }

    #[test]
    fn download_totals_count_each_outcome_and_completed_bytes() {
        let at = |days: i64| (at_now() - Duration::days(days)).to_rfc3339();
        let rows = vec![
            json!({"at": at(40), "outcome": OUTCOMES[2], "provider": "", "bytes": 0}),
            json!({"at": at(1), "outcome": OUTCOME_COMPLETED, "provider": "slskd", "bytes": 30}),
            json!({"at": at(2), "outcome": OUTCOME_COMPLETED, "provider": "youtube-music", "bytes": 5}),
            json!({"at": at(2), "outcome": OUTCOMES[1], "provider": "", "bytes": 0}),
            json!({"at": at(3), "outcome": OUTCOMES[2], "provider": "", "bytes": 0}),
        ];
        let totals = download_totals(&rows, at_now(), 7, Some(at(40)));
        assert_eq!(int_of(totals.get("completed")), 2);
        assert_eq!(int_of(totals.get("skipped")), 1);
        assert_eq!(int_of(totals.get("failed")), 1);
        assert_eq!(int_of(totals.get("bytes")), 35);
        assert_eq!(
            totals["by_provider"][0],
            json!({"id": "slskd", "files": 1, "bytes": 30})
        );
        let series = totals["series"].as_array().unwrap();
        assert_eq!(int_of(series[series.len() - 2].get("completed")), 1);
        assert_eq!(
            series[series.len() - 3],
            json!({"completed": 1, "skipped": 1, "failed": 0})
        );
        assert_eq!(str_of(totals.get("since")), at(40));
    }

    #[test]
    fn the_report_keeps_working_copies_out_of_the_library() {
        let rows = vec![
            json!({"file": "Song.flac", "size": 30, "title": "Song", "artist": "A", "added": (at_now() - Duration::days(1)).timestamp()}),
            json!({"file": "slskd/u/Song.flac", "size": 29, "title": "Song", "artist": "A", "added": (at_now() - Duration::days(1)).timestamp()}),
        ];
        let recorded = BTreeMap::new();
        let sources = BTreeMap::from([("slskd/u/Song.flac".to_string(), 29)]);
        let referenced: HashSet<String> = ["Song.flac"].iter().map(|s| s.to_string()).collect();
        let disk = BTreeMap::from([
            ("total".to_string(), 1000),
            ("used".to_string(), 900),
            ("free".to_string(), 100),
        ]);
        let report = usage_report(
            &rows,
            &providers(&[("Song.flac", "slskd")]),
            &recorded,
            &sources,
            false,
            &referenced,
            &[],
            &[],
            None,
            Some(&disk),
            at_now(),
            30,
            None,
            &[],
            &[],
            0,
            &[],
        );
        assert_eq!(int_of(report["library"].get("files")), 1);
        assert_eq!(int_of(report["library"].get("bytes")), 30);
        assert_eq!(int_of(report["working"].get("files")), 1);
        assert_eq!(int_of(report["working"].get("bytes")), 29);
        assert_eq!(
            report["working"]["examples"],
            json!([{"file": "slskd/u/Song.flac", "bytes": 29}])
        );
        assert_eq!(int_of(report["duplicates"].get("groups")), 0);
        assert_eq!(int_of(report["period"].get("files")), 1);
        assert_eq!(int_of(report["disk"].get("free")), 100);
        assert!(!report["forecast"]["full"].is_null());
        assert_eq!(
            int_of(report["disk"].get("days_left")),
            int_of(report["forecast"]["full"].get("days"))
        );
        let snapshot = snapshot_of(&report);
        assert_eq!(snapshot["files"], json!(1));
        assert_eq!(snapshot["bytes"], json!(30));
        assert_eq!(snapshot["working_files"], json!(1));
        assert_eq!(snapshot["working_bytes"], json!(29));
        assert_eq!(snapshot["by_provider"], report["library"]["by_provider"]);
        assert_eq!(snapshot["by_location"], report["library"]["by_location"]);
        let library_snap = library_snapshot(
            &rows,
            &providers(&[("Song.flac", "slskd")]),
            &sources,
            false,
            &referenced,
        );
        assert_eq!(library_snap, snapshot);
    }

    // ---- `tests/test_storage_forecast.py` (mirror) ----

    #[test]
    fn the_usage_report_carries_the_forecast_and_the_tile_days() {
        let gb: i64 = 1024 * 1024 * 1024;
        let entries: Vec<Value> = (0..60)
            .map(|i| aged(&format!("song{i}.mp3"), gb, i))
            .collect();
        let disk = BTreeMap::from([
            ("total".to_string(), 200 * gb),
            ("used".to_string(), 100 * gb),
            ("free".to_string(), 30 * gb),
        ]);
        let watched = vec![json!({"id": 1, "name": "P", "expected": 15, "held": 5, "failing": 0})];
        let report = usage_report(
            &entries,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            false,
            &HashSet::new(),
            &[],
            &[],
            None,
            Some(&disk),
            at_now(),
            7,
            None,
            &[],
            &watched,
            0,
            &[],
        );
        let forecast = &report["forecast"];
        assert_eq!(int_of(forecast.get("usual_per_day_bytes")), gb);
        assert_eq!(int_of(forecast["still_to_come"].get("songs")), 10);
        assert_eq!(int_of(forecast.get("room_bytes")), 20 * gb);
        assert_eq!(int_of(forecast["full"].get("days")), 20);
        assert_eq!(int_of(report["disk"].get("days_left")), 20);
    }
}
