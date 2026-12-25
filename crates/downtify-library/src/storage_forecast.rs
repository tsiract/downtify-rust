//! How long until the disk that holds the library is full (`API-07-13`).
//!
//! The Rust home of `downtify/library/storage_forecast.py`: pure functions over
//! the library's day-by-day size, what the Playlist Monitor added, what is still
//! waiting to be downloaded and the disk's free space. Part of
//! `GET /api/library/usage` (see [`crate::usage`]).
//!
//! The library rarely grows evenly, so the forecast works the pace out in
//! steps: one-off backfills are taken out of each day's growth, the *usual* pace
//! is the median week of the last [`WINDOW_DAYS`] days (so one busy week doesn't
//! set it), the *recent* pace is the last [`RECENT_DAYS`] days, what is still to
//! come is taken off the free space first, and each watch's own steady downloads
//! are listed as what drives the growth. Every figure is net of deletions: the
//! growth comes from the library's size, not from the download count.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};

use crate::usage::{additions_outcomes, int_of, norm_path, parse_time, py_round, str_of, truthy};

/// How far back the pace is read (twelve whole weeks).
pub const WINDOW_DAYS: i64 = 84;
/// What "lately" means for the recent pace.
pub const RECENT_DAYS: i64 = 14;
/// A week this many times the usual one (and over [`SPIKE_MIN_BYTES`]) is
/// listed as a spike.
pub const SPIKE_FACTOR: f64 = 3.0;
/// The fewest bytes a spike's week must hold.
pub const SPIKE_MIN_BYTES: i64 = 1024 * 1024 * 1024;
/// Fewer days of history than this make the forecast a rough one.
pub const MIN_HISTORY_DAYS: usize = 14;
/// Watches listed by name as what drives the growth; the rest are summed.
pub const TOP_DRIVERS: usize = 8;
/// Past this many days the forecast says "more than ten years".
pub const MAX_DAYS: i64 = 3650;

/// `status` values.
pub const STATUS_OK: &str = "ok";
/// The library isn't growing at its usual pace (or is shrinking).
pub const STATUS_NOT_GROWING: &str = "not_growing";
/// What is still to come doesn't fit in the free space.
pub const STATUS_BACKLOG_TOO_BIG: &str = "backlog_too_big";
/// The disk's free space couldn't be read.
pub const STATUS_NO_DISK: &str = "no_disk";

/// `[{day, bytes, estimated}]`: how much the library grew each day, from
/// [`crate::usage::growth`]'s daily points (each day's end size). `estimated`
/// when either end of the day is.
///
/// The days before the library held anything are left out, so a young library
/// isn't taken for one that stood still for weeks.
pub fn daily_growth(points: &[Value]) -> Vec<Value> {
    let mut days: Vec<Value> = Vec::new();
    let mut started = false;
    for pair in points.windows(2) {
        let before = &pair[0];
        let after = &pair[1];
        if !started {
            if int_of(before.get("bytes")) == 0 && int_of(after.get("bytes")) == 0 {
                continue;
            }
            started = true;
        }
        days.push(json!({
            "day": str_of(after.get("day")),
            "bytes": int_of(after.get("bytes")) - int_of(before.get("bytes")),
            "estimated": truthy(after.get("estimated")) || truthy(before.get("estimated")),
        }));
    }
    days
}

/// `[{watch, name, day, bytes, initial}]`: each file a watch downloaded since
/// *since* and still in the library (`sizes`: `{library path: size}`), once — the
/// first watch to fetch a file gets it.
pub fn watch_additions(
    events: &[Value],
    sizes: &BTreeMap<String, i64>,
    since: chrono::DateTime<chrono::Utc>,
) -> Vec<Value> {
    let added = additions_outcomes();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut found: Vec<Value> = Vec::new();
    for event in events {
        let outcome = str_of(event.get("outcome"));
        if !added.contains(&outcome.as_str()) {
            continue;
        }
        let name = norm_path(&str_of(event.get("filename")));
        if name.is_empty() || seen.contains(&name) || !sizes.contains_key(&name) {
            continue;
        }
        seen.insert(name.clone());
        let Some(moment) = parse_time(event.get("happened_at")) else {
            continue;
        };
        if moment < since {
            continue;
        }
        found.push(json!({
            "watch": int_of(event.get("playlist_id")),
            "name": str_of(event.get("watch_name")),
            "day": moment.date_naive().format("%Y-%m-%d").to_string(),
            "bytes": sizes.get(&name).copied().unwrap_or(0),
            "initial": truthy(event.get("initial")),
        }));
    }
    found
}

/// Sums of whole weeks, counted back from the last day (the oldest days that
/// don't fill a week are left out).
fn weeks(values: &[i64]) -> Vec<i64> {
    let whole = values.len() / 7;
    let start = values.len() - whole * 7;
    (0..whole)
        .map(|i| values[start + i * 7..start + (i + 1) * 7].iter().sum())
        .collect()
}

/// Python's `statistics.median` for a list of integers (a float).
fn median(values: &[i64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid] as f64
    } else {
        (sorted[mid - 1] as f64 + sorted[mid] as f64) / 2.0
    }
}

/// `(usual bytes a day, weekly sums)`: the median week once there are three,
/// else the average day.
fn pace(steady: &[i64]) -> (f64, Vec<i64>) {
    let weeks = weeks(steady);
    if weeks.len() >= 3 {
        return (median(&weeks) / 7.0, weeks);
    }
    let average = if steady.is_empty() {
        0.0
    } else {
        steady.iter().sum::<i64>() as f64 / steady.len() as f64
    };
    (average, weeks)
}

/// `{days, date, beyond}` for a number of days (None when there is none).
fn when(now: chrono::DateTime<chrono::Utc>, days: Option<f64>) -> Value {
    let Some(days) = days else {
        return Value::Null;
    };
    if days >= MAX_DAYS as f64 {
        return json!({"days": MAX_DAYS, "date": null, "beyond": true});
    }
    let whole = days.floor().max(0.0) as i64;
    let date = (now.date_naive() + chrono::Duration::days(whole))
        .format("%Y-%m-%d")
        .to_string();
    json!({"days": whole, "date": date, "beyond": false})
}

/// `None` when the library doesn't grow.
fn days_to_fill(room: i64, per_day: f64) -> Option<f64> {
    if per_day <= 0.0 {
        return None;
    }
    Some(room.max(0) as f64 / per_day)
}

/// What is still to come: *queued* songs waiting in the queue, and for each
/// watched playlist (`{id, name, expected, held, failing}`) the songs it lists
/// but neither holds nor keeps failing on — all at *average_bytes* a song.
pub fn backlog(queued: i64, watches: &[Value], average_bytes: i64) -> Value {
    let mut waiting: Vec<Value> = Vec::new();
    for watch in watches {
        let missing = int_of(watch.get("expected"))
            - int_of(watch.get("held"))
            - int_of(watch.get("failing"));
        if missing > 0 {
            waiting.push(json!({
                "id": int_of(watch.get("id")),
                "name": str_of(watch.get("name")),
                "songs": missing,
                "bytes": missing * average_bytes,
            }));
        }
    }
    waiting.sort_by(|a, b| {
        int_of(b.get("songs"))
            .cmp(&int_of(a.get("songs")))
            .then_with(|| str_of(a.get("name")).cmp(&str_of(b.get("name"))))
    });
    let watch_songs: i64 = waiting.iter().map(|row| int_of(row.get("songs"))).sum();
    let songs = queued.max(0) + watch_songs;
    json!({
        "songs": songs,
        "bytes": songs * average_bytes,
        "queued": queued.max(0),
        "watch_songs": watch_songs,
        "average_bytes": average_bytes,
        "watches": waiting.iter().take(TOP_DRIVERS).cloned().collect::<Vec<_>>(),
    })
}

/// A watch's own bytes and songs, split by whether they were its backfill.
type WatchTotals = BTreeMap<i64, Value>;

/// How the *additions* that fall on one of *days* split: `(one-off bytes per
/// day, one-off per watch, after-the-first-check per watch)`.
fn split_additions(days: &[Value], additions: &[Value]) -> (Vec<i64>, WatchTotals, WatchTotals) {
    let mut order: HashMap<String, usize> = HashMap::new();
    for (index, row) in days.iter().enumerate() {
        order.insert(str_of(row.get("day")), index);
    }
    let mut one_off = vec![0i64; days.len()];
    let mut initial_by_watch: WatchTotals = BTreeMap::new();
    let mut steady_by_watch: WatchTotals = BTreeMap::new();
    for row in additions {
        let Some(index) = order.get(&str_of(row.get("day"))).copied() else {
            continue;
        };
        let is_initial = truthy(row.get("initial"));
        let target = if is_initial {
            &mut initial_by_watch
        } else {
            &mut steady_by_watch
        };
        let watch = int_of(row.get("watch"));
        let entry = target.entry(watch).or_insert_with(
            || json!({"id": watch, "name": str_of(row.get("name")), "bytes": 0, "songs": 0}),
        );
        let bytes = int_of(entry.get("bytes")) + int_of(row.get("bytes"));
        let songs = int_of(entry.get("songs")) + 1;
        entry["bytes"] = json!(bytes);
        entry["songs"] = json!(songs);
        if is_initial {
            one_off[index] += int_of(row.get("bytes"));
        }
    }
    (one_off, initial_by_watch, steady_by_watch)
}

/// Rows sorted biggest first, ties by name.
fn biggest<'a>(rows: impl IntoIterator<Item = &'a Value>) -> Vec<Value> {
    let mut sorted: Vec<Value> = rows.into_iter().cloned().collect();
    sorted.sort_by(|a, b| {
        int_of(b.get("bytes"))
            .cmp(&int_of(a.get("bytes")))
            .then_with(|| str_of(a.get("name")).cmp(&str_of(b.get("name"))))
    });
    sorted
}

/// The weeks well above the usual one: `[{from, to, bytes}]`.
fn spikes(days: &[Value], weeks: &[i64], usual: f64) -> Vec<Value> {
    if weeks.len() < 3 {
        return Vec::new();
    }
    let start = days.len() - weeks.len() * 7;
    let mut out = Vec::new();
    for (i, size) in weeks.iter().enumerate() {
        let threshold = SPIKE_FACTOR * (usual * 7.0).max(0.0);
        if *size > SPIKE_MIN_BYTES && (*size as f64) > threshold {
            out.push(json!({
                "from": str_of(days[start + i * 7].get("day")),
                "to": str_of(days[start + i * 7 + 6].get("day")),
                "bytes": size,
            }));
        }
    }
    out
}

/// Each watch's share of the steady growth, and everything else.
fn drivers(steady: &[i64], by_watch: &WatchTotals) -> Value {
    let window = steady.len().max(1) as i64;
    let decorated: Vec<Value> = by_watch
        .values()
        .map(|row| {
            let mut cloned = row.clone();
            let per_week = py_round(int_of(row.get("bytes")) as f64 / window as f64 * 7.0);
            cloned["per_week_bytes"] = json!(per_week);
            cloned
        })
        .collect();
    let rows = biggest(decorated.iter());
    let rows_total: i64 = rows.iter().map(|row| int_of(row.get("bytes"))).sum();
    let others = steady.iter().sum::<i64>() - rows_total;
    let more_watches_bytes: i64 = rows
        .iter()
        .skip(TOP_DRIVERS)
        .map(|row| int_of(row.get("bytes")))
        .sum();
    json!({
        "watches": rows.iter().take(TOP_DRIVERS).cloned().collect::<Vec<_>>(),
        "more_watches": (rows.len() as i64 - TOP_DRIVERS as i64).max(0),
        "more_watches_bytes": more_watches_bytes,
        "other_bytes": others,
        "other_per_week_bytes": py_round(others as f64 / window as f64 * 7.0),
    })
}

/// *report* with its `status`, `room_bytes` and dates.
fn fill(
    mut report: Map<String, Value>,
    disk: Option<&BTreeMap<String, i64>>,
    usual: f64,
    recent: f64,
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    let Some(disk) = disk else {
        return Value::Object(report);
    };
    let still_to_come = report.get("still_to_come").cloned().unwrap_or(Value::Null);
    let room = disk.get("free").copied().unwrap_or(0) - int_of(still_to_come.get("bytes"));
    report.insert("room_bytes".to_string(), json!(room));
    if room <= 0 {
        report.insert("status".to_string(), json!(STATUS_BACKLOG_TOO_BIG));
        return Value::Object(report);
    }
    report.insert(
        "status".to_string(),
        json!(if usual > 0.0 {
            STATUS_OK
        } else {
            STATUS_NOT_GROWING
        }),
    );
    let paces: Vec<f64> = [usual, recent].into_iter().filter(|p| *p > 0.0).collect();
    if paces.is_empty() {
        return Value::Object(report);
    }
    report.insert("full".to_string(), when(now, days_to_fill(room, usual)));
    let fastest = paces.iter().cloned().fold(f64::MIN, f64::max);
    let slowest = paces.iter().cloned().fold(f64::MAX, f64::min);
    report.insert(
        "soonest".to_string(),
        when(now, days_to_fill(room, fastest)),
    );
    report.insert("latest".to_string(), when(now, days_to_fill(room, slowest)));
    Value::Object(report)
}

/// When the disk is full at the library's usual pace.
///
/// *points* are the library's daily sizes over [`WINDOW_DAYS`] (oldest first,
/// ending today), *additions* what watches downloaded in that time
/// ([`watch_additions`]), *still_to_come* the [`backlog`] and *disk* the
/// volume's `{total, used, free}`.
pub fn storage_forecast(
    points: &[Value],
    additions: &[Value],
    disk: Option<&BTreeMap<String, i64>>,
    still_to_come: Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    let days = daily_growth(points);
    let (one_off, one_off_by_watch, steady_by_watch) = split_additions(&days, additions);
    let steady: Vec<i64> = days
        .iter()
        .enumerate()
        .map(|(i, row)| int_of(row.get("bytes")) - one_off[i])
        .collect();
    let (usual, weeks) = pace(&steady);
    let recent_days: Vec<i64> = steady
        .iter()
        .rev()
        .take(RECENT_DAYS as usize)
        .rev()
        .copied()
        .collect();
    let recent = if recent_days.is_empty() {
        0.0
    } else {
        recent_days.iter().sum::<i64>() as f64 / recent_days.len() as f64
    };
    let estimated_days = days
        .iter()
        .filter(|row| truthy(row.get("estimated")))
        .count();

    let mut report: Map<String, Value> = Map::new();
    report.insert("window_days".to_string(), json!(WINDOW_DAYS));
    report.insert("history_days".to_string(), json!(days.len()));
    report.insert("estimated_days".to_string(), json!(estimated_days));
    report.insert("rough".to_string(), json!(days.len() < MIN_HISTORY_DAYS));
    report.insert("usual_per_day_bytes".to_string(), json!(py_round(usual)));
    report.insert("recent_per_day_bytes".to_string(), json!(py_round(recent)));
    report.insert("recent_days".to_string(), json!(recent_days.len()));
    report.insert(
        "one_off".to_string(),
        json!({
            "bytes": one_off.iter().sum::<i64>(),
            "watches": biggest(one_off_by_watch.values()).into_iter().take(TOP_DRIVERS).collect::<Vec<_>>(),
        }),
    );
    report.insert("spikes".to_string(), json!(spikes(&days, &weeks, usual)));
    report.insert("drivers".to_string(), drivers(&steady, &steady_by_watch));
    report.insert("still_to_come".to_string(), still_to_come);
    report.insert("room_bytes".to_string(), Value::Null);
    report.insert("status".to_string(), json!(STATUS_NO_DISK));
    report.insert("full".to_string(), Value::Null);
    report.insert("soonest".to_string(), Value::Null);
    report.insert("latest".to_string(), Value::Null);
    fill(report, disk, usual, recent, now)
}

/// The first day [`storage_forecast`] reads.
pub fn window_start(now: chrono::DateTime<chrono::Utc>) -> chrono::NaiveDate {
    now.date_naive() - chrono::Duration::days(WINDOW_DAYS)
}

/// `{watch id: tracks it holds}` from `downloaded_tracks` rows.
pub fn held_counts(associations: &[Value]) -> BTreeMap<i64, i64> {
    let mut counts: BTreeMap<i64, i64> = BTreeMap::new();
    for row in associations {
        if !norm_path(&str_of(row.get("filename"))).is_empty() {
            *counts.entry(int_of(row.get("playlist_id"))).or_insert(0) += 1;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn at(year: i32, month: u32, day: u32) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, 12, 0, 0).unwrap()
    }

    #[test]
    fn watching_additions_counts_a_file_once_the_first_watch_wins() {
        let events = vec![
            json!({"outcome": "downloaded", "filename": "A.mp3", "happened_at": "2026-10-20T00:00:00Z", "playlist_id": 1, "watch_name": "One", "initial": false}),
            // A second watch for the same file is left out.
            json!({"outcome": "downloaded", "filename": "A.mp3", "happened_at": "2026-10-21T00:00:00Z", "playlist_id": 2, "watch_name": "Two"}),
            // A linked find isn't an addition.
            json!({"outcome": "linked", "filename": "B.mp3", "happened_at": "2026-10-20T00:00:00Z", "playlist_id": 1}),
        ];
        let sizes = BTreeMap::from([("A.mp3".to_string(), 100)]);
        let found = watch_additions(&events, &sizes, at(2026, 10, 1));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["watch"], 1);
        assert_eq!(found[0]["day"], "2026-10-20");
        assert_eq!(found[0]["bytes"], 100);
    }

    #[test]
    fn the_backlog_counts_queue_and_missing_watch_songs() {
        let watches =
            vec![json!({"id": 3, "name": "Favs", "expected": 10, "held": 4, "failing": 1})];
        let backlog = backlog(2, &watches, 1000);
        assert_eq!(backlog["queued"], 2);
        assert_eq!(backlog["watch_songs"], 5);
        assert_eq!(backlog["songs"], 7);
        assert_eq!(backlog["bytes"], 7000);
    }

    #[test]
    fn a_full_disk_gives_a_steady_forecast() {
        // Two weeks of steady growth toward a small disk.
        let mut points = vec![];
        for day in 1..=15 {
            points.push(json!({"day": format!("2026-10-{day:02}"), "bytes": day * 1000, "estimated": false}));
        }
        let disk = BTreeMap::from([
            ("total".to_string(), 1_000_000),
            ("used".to_string(), 0),
            ("free".to_string(), 100_000),
        ]);
        let report = storage_forecast(
            &points,
            &[],
            Some(&disk),
            backlog(0, &[], 0),
            at(2026, 10, 15),
        );
        assert_eq!(report["status"], STATUS_OK);
        assert_eq!(report["history_days"], 14);
        assert!(report["usual_per_day_bytes"].as_i64().unwrap() > 0);
        assert_eq!(report["full"]["beyond"], false);
    }

    #[test]
    fn no_disk_means_no_dates() {
        let points = vec![
            json!({"day": "2026-10-14", "bytes": 1000, "estimated": false}),
            json!({"day": "2026-10-15", "bytes": 2000, "estimated": false}),
        ];
        let report = storage_forecast(&points, &[], None, backlog(0, &[], 0), at(2026, 10, 15));
        assert_eq!(report["status"], STATUS_NO_DISK);
        assert!(report["full"].is_null());
    }

    #[test]
    fn held_counts_reads_downloaded_tracks() {
        let rows = vec![
            json!({"playlist_id": 1, "filename": "A.mp3"}),
            json!({"playlist_id": 1, "filename": "B.mp3"}),
            json!({"playlist_id": 2, "filename": ""}),
        ];
        let counts = held_counts(&rows);
        assert_eq!(counts.get(&1), Some(&2));
        assert_eq!(counts.get(&2), None);
    }

    // ---- `tests/test_storage_forecast.py` (mirror) ----

    const GB: i64 = 1024 * 1024 * 1024;
    const MB: i64 = 1024 * 1024;

    fn now() -> chrono::DateTime<Utc> {
        at(2026, 11, 28)
    }

    fn nothing_to_come() -> Value {
        json!({"bytes": 0, "songs": 0})
    }

    fn day(days_ago: i64) -> String {
        (now().date_naive() - chrono::Duration::days(days_ago))
            .format("%Y-%m-%d")
            .to_string()
    }

    fn steady(per_day: i64) -> Vec<i64> {
        vec![per_day; WINDOW_DAYS as usize]
    }

    /// Daily end sizes, oldest first, ending today; *changes* is the list of
    /// daily changes (oldest first).
    fn points(changes: &[i64], start_bytes: i64) -> Vec<Value> {
        let today = now().date_naive();
        let mut running = start_bytes;
        let mut out = vec![json!({
            "day": (today - chrono::Duration::days(changes.len() as i64))
                .format("%Y-%m-%d")
                .to_string(),
            "bytes": running,
            "estimated": false,
        })];
        for (index, change) in changes.iter().enumerate() {
            running += change;
            let d = today - chrono::Duration::days(changes.len() as i64 - 1 - index as i64);
            out.push(json!({
                "day": d.format("%Y-%m-%d").to_string(),
                "bytes": running,
                "estimated": false,
            }));
        }
        out
    }

    #[test]
    fn a_steady_library_fills_the_disk_at_its_pace() {
        let disk = BTreeMap::from([
            ("total".to_string(), 500 * GB),
            ("used".to_string(), 400 * GB),
            ("free".to_string(), 100 * GB),
        ]);
        let forecast = storage_forecast(
            &points(&steady(GB), 100 * GB),
            &[],
            Some(&disk),
            nothing_to_come(),
            now(),
        );
        assert_eq!(str_of(forecast.get("status")), STATUS_OK);
        assert_eq!(int_of(forecast.get("usual_per_day_bytes")), GB);
        assert_eq!(int_of(forecast["full"].get("days")), 100);
        assert_eq!(str_of(forecast["full"].get("date")), "2027-03-08");
        assert_eq!(int_of(forecast["soonest"].get("days")), 100);
        assert_eq!(int_of(forecast["latest"].get("days")), 100);
        assert_eq!(forecast["spikes"], json!([]));
        assert!(!truthy(forecast.get("rough")));
    }

    #[test]
    fn a_new_watchs_first_download_is_not_the_usual_pace() {
        let mut changes = steady(GB / 10);
        // Three days ago a new artist watch pulled in 40 GB on its first check.
        let last = changes.len();
        changes[last - 3] += 40 * GB;
        let additions = vec![json!({
            "watch": 7,
            "name": "Drake",
            "day": day(2),
            "bytes": 40 * GB,
            "initial": true,
        })];
        let disk = BTreeMap::from([("free".to_string(), 100 * GB)]);
        let forecast = storage_forecast(
            &points(&changes, 100 * GB),
            &additions,
            Some(&disk),
            nothing_to_come(),
            now(),
        );
        assert_eq!(int_of(forecast.get("usual_per_day_bytes")), GB / 10);
        assert_eq!(int_of(forecast.get("recent_per_day_bytes")), GB / 10);
        assert_eq!(int_of(forecast["full"].get("days")), 1000);
        assert_eq!(int_of(forecast["one_off"].get("bytes")), 40 * GB);
        assert_eq!(
            str_of(forecast["one_off"]["watches"][0].get("name")),
            "Drake"
        );
        assert_eq!(forecast["spikes"], json!([]));
    }

    #[test]
    fn one_busy_week_is_a_spike_and_moves_only_the_soonest_date() {
        let mut changes = steady(GB / 10);
        // A batch queued by hand, last week: not a watch's first check.
        let last = changes.len();
        for change in changes[last - 7..].iter_mut() {
            *change = 3 * GB;
        }
        let disk = BTreeMap::from([("free".to_string(), 100 * GB)]);
        let forecast = storage_forecast(
            &points(&changes, 100 * GB),
            &[],
            Some(&disk),
            nothing_to_come(),
            now(),
        );
        assert_eq!(int_of(forecast.get("usual_per_day_bytes")), GB / 10);
        assert_eq!(int_of(forecast["full"].get("days")), 1000);
        assert!(int_of(forecast["soonest"].get("days")) < 100);
        assert_eq!(int_of(forecast["latest"].get("days")), 1000);
        let spikes = forecast["spikes"].as_array().unwrap();
        assert_eq!(spikes.len(), 1);
        assert_eq!(str_of(spikes[0].get("to")), day(0));
        assert_eq!(int_of(spikes[0].get("bytes")), 21 * GB);
    }

    #[test]
    fn what_is_still_to_come_is_taken_off_the_free_space_first() {
        let watches = vec![
            json!({"id": 1, "name": "Big", "expected": 500, "held": 300, "failing": 50}),
            json!({"id": 2, "name": "Done", "expected": 10, "held": 10, "failing": 0}),
        ];
        let still = backlog(100, &watches, 10 * MB);
        assert_eq!(int_of(still.get("queued")), 100);
        assert_eq!(int_of(still.get("watch_songs")), 150);
        assert_eq!(int_of(still.get("songs")), 250);
        assert_eq!(int_of(still.get("bytes")), 250 * 10 * MB);
        let names: Vec<String> = still["watches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| str_of(w.get("name")))
            .collect();
        assert_eq!(names, vec!["Big"]);

        let disk = BTreeMap::from([("free".to_string(), 10 * GB)]);
        let forecast = storage_forecast(
            &points(&steady(GB), 100 * GB),
            &[],
            Some(&disk),
            json!({"bytes": 4 * GB, "songs": 1}),
            now(),
        );
        assert_eq!(int_of(forecast.get("room_bytes")), 6 * GB);
        assert_eq!(int_of(forecast["full"].get("days")), 6);
    }

    #[test]
    fn a_backlog_bigger_than_the_free_space_says_so() {
        let disk = BTreeMap::from([("free".to_string(), GB)]);
        let forecast = storage_forecast(
            &points(&steady(GB), 100 * GB),
            &[],
            Some(&disk),
            json!({"bytes": 2 * GB, "songs": 200}),
            now(),
        );
        assert_eq!(str_of(forecast.get("status")), STATUS_BACKLOG_TOO_BIG);
        assert!(forecast["full"].is_null());
    }

    #[test]
    fn a_library_that_is_not_growing_has_no_date() {
        let disk = BTreeMap::from([("free".to_string(), GB)]);
        let forecast = storage_forecast(
            &points(&steady(-(GB / 100)), 100 * GB),
            &[],
            Some(&disk),
            nothing_to_come(),
            now(),
        );
        assert_eq!(str_of(forecast.get("status")), STATUS_NOT_GROWING);
        assert!(forecast["full"].is_null());
    }

    #[test]
    fn no_disk_reading_still_reports_the_pace() {
        let forecast = storage_forecast(
            &points(&steady(GB), 100 * GB),
            &[],
            None,
            nothing_to_come(),
            now(),
        );
        assert_eq!(str_of(forecast.get("status")), STATUS_NO_DISK);
        assert_eq!(int_of(forecast.get("usual_per_day_bytes")), GB);
    }

    #[test]
    fn decades_away_is_beyond() {
        let disk = BTreeMap::from([("free".to_string(), 100 * GB)]);
        let forecast = storage_forecast(
            &points(&steady(MB), 100 * GB),
            &[],
            Some(&disk),
            nothing_to_come(),
            now(),
        );
        assert!(truthy(forecast["full"].get("beyond")));
        assert!(forecast["full"].get("date").unwrap().is_null());
    }

    #[test]
    fn a_young_library_skips_the_empty_days_and_is_rough() {
        let mut changes = vec![0i64; (WINDOW_DAYS - 5) as usize];
        changes.extend(vec![GB; 5]);
        let disk = BTreeMap::from([("free".to_string(), 10 * GB)]);
        let forecast = storage_forecast(
            &points(&changes, 0),
            &[],
            Some(&disk),
            nothing_to_come(),
            now(),
        );
        assert_eq!(int_of(forecast.get("history_days")), 5);
        assert!(truthy(forecast.get("rough")));
        assert_eq!(int_of(forecast.get("usual_per_day_bytes")), GB);
        assert_eq!(int_of(forecast["full"].get("days")), 10);
    }

    #[test]
    fn daily_growth_marks_estimated_days() {
        let p = vec![
            json!({"day": "2026-11-01", "bytes": 10, "estimated": true}),
            json!({"day": "2026-11-02", "bytes": 15, "estimated": false}),
            json!({"day": "2026-11-03", "bytes": 12, "estimated": false}),
        ];
        assert_eq!(
            daily_growth(&p),
            vec![
                json!({"day": "2026-11-02", "bytes": 5, "estimated": true}),
                json!({"day": "2026-11-03", "bytes": -3, "estimated": false}),
            ]
        );
    }

    #[test]
    fn watch_downloads_after_the_first_check_drive_the_growth() {
        let additions: Vec<Value> = (0..WINDOW_DAYS)
            .map(|i| {
                json!({
                    "watch": 1,
                    "name": "Daily Mix",
                    "day": day(i),
                    "bytes": GB / 2,
                    "initial": false,
                })
            })
            .collect();
        let disk = BTreeMap::from([("free".to_string(), 100 * GB)]);
        let forecast = storage_forecast(
            &points(&steady(GB), 100 * GB),
            &additions,
            Some(&disk),
            nothing_to_come(),
            now(),
        );
        let drivers = &forecast["drivers"];
        assert_eq!(str_of(drivers["watches"][0].get("name")), "Daily Mix");
        assert_eq!(
            int_of(drivers["watches"][0].get("per_week_bytes")),
            7 * (GB / 2)
        );
        assert_eq!(int_of(drivers.get("other_per_week_bytes")), 7 * (GB / 2));
    }

    #[test]
    fn watch_additions_count_each_present_file_once() {
        let events = vec![
            json!({"playlist_id": 1, "watch_name": "A", "outcome": "downloaded", "filename": "x.mp3", "initial": 1, "happened_at": (now() - chrono::Duration::days(1)).to_rfc3339()}),
            json!({"playlist_id": 2, "watch_name": "B", "outcome": "downloaded", "filename": "x.mp3", "initial": 0, "happened_at": now().to_rfc3339()}),
            json!({"playlist_id": 2, "watch_name": "B", "outcome": "linked", "filename": "y.mp3", "initial": 0, "happened_at": now().to_rfc3339()}),
            json!({"playlist_id": 2, "watch_name": "B", "outcome": "downloaded", "filename": "gone.mp3", "initial": 0, "happened_at": now().to_rfc3339()}),
            json!({"playlist_id": 3, "watch_name": "C", "outcome": "unknown", "filename": "old.mp3", "initial": 0, "happened_at": (now() - chrono::Duration::days(400)).to_rfc3339()}),
        ];
        let sizes = BTreeMap::from([
            ("x.mp3".to_string(), 5),
            ("y.mp3".to_string(), 6),
            ("old.mp3".to_string(), 7),
        ]);
        let since = now() - chrono::Duration::days(WINDOW_DAYS);
        let found = watch_additions(&events, &sizes, since);
        assert_eq!(
            found,
            vec![json!({"watch": 1, "name": "A", "day": day(1), "bytes": 5, "initial": true})]
        );
    }

    #[test]
    fn held_counts_skip_rows_without_a_file() {
        let rows = vec![
            json!({"playlist_id": 1, "filename": "a.mp3"}),
            json!({"playlist_id": 1, "filename": ""}),
            json!({"playlist_id": 2, "filename": "b.mp3"}),
        ];
        let counts = held_counts(&rows);
        assert_eq!(counts.get(&1), Some(&1));
        assert_eq!(counts.get(&2), Some(&1));
    }
}
