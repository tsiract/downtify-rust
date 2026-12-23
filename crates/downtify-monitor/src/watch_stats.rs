//! Playlist Monitor provenance and per-watch statistics (`RG-STEP-08`).
//!
//! Ports `downtify/monitor/watch_stats.py`. Pure functions over what the
//! monitor database records — the `downloaded_tracks` each watch holds and its
//! `watch_events` — plus `{library path: size}` for the files still on disk.
//! `GET /api/monitor/stats` and `GET /api/monitor/provenance` do the I/O.
//!
//! A file several watches hold is still one file: each lists it, but the totals
//! count it once, and a watch's *unique* storage is only what no other watch
//! also holds (`share` splits a shared file evenly). Activity counts the tracks
//! a watch actually added — the ones it downloaded, not those it found already
//! in the library (`linked`), and never its first check's backfill (`initial`).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value, json};

use crate::watch::MonitoredPlaylist;
use crate::watch_history::{OUTCOME_DOWNLOADED, OUTCOME_LINKED, OUTCOME_UNKNOWN};

/// The period the stats cover when none is asked for.
pub const DEFAULT_DAYS: i64 = 30;
/// The longest period the stats cover.
pub const MAX_DAYS: i64 = 365;
/// Periods up to this many days are bucketed per day, longer per week.
pub const DAILY_BUCKETS_UP_TO: i64 = 14;
/// A trend moves when the fitted line changes by more than this share of the
/// average bucket (and by at least one song) over the period.
pub const TREND_THRESHOLD: f64 = 0.25;
/// The fewest buckets a trend needs to be told from.
pub const MIN_TREND_BUCKETS: usize = 3;

/// Outcomes that grew the library.
pub const ADDED: [&str; 2] = [OUTCOME_DOWNLOADED, OUTCOME_UNKNOWN];

/// An ISO timestamp as a UTC instant; a naive timestamp counts as UTC, an
/// unreadable one is `None`.
pub fn parse_time(value: &Value) -> Option<DateTime<Utc>> {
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

/// A requested period in days, kept between 1 and [`MAX_DAYS`].
pub fn clamp_days(value: &Value) -> i64 {
    let days = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Bool(_) => None,
        _ => None,
    };
    days.unwrap_or(DEFAULT_DAYS).clamp(1, MAX_DAYS)
}

/// A day for a short period, a week for a long one.
pub fn bucket_days_for(days: i64) -> i64 {
    if days <= DAILY_BUCKETS_UP_TO { 1 } else { 7 }
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
pub fn norm_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

fn read_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// Python's `str(value)` without JSON quoting — a string stays itself, a
/// missing value is empty.
fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn round_to(value: f64, digits: u32) -> f64 {
    let factor = 10f64.powi(digits as i32);
    (value * factor).round() / factor
}

/// Which way *series* (added songs per bucket, oldest first) goes.
///
/// `direction` is `new` (fewer than three buckets to tell from), `idle`
/// (nothing added), `up`, `down` or `steady`; `slope` is the least-squares
/// change in songs per bucket, per bucket.
pub fn trend(series: &[i64]) -> Value {
    let count = series.len();
    if count < MIN_TREND_BUCKETS {
        return json!({"direction": "new", "slope": 0.0});
    }
    let total: i64 = series.iter().sum();
    if total == 0 {
        return json!({"direction": "idle", "slope": 0.0});
    }
    let mean_x = (count - 1) as f64 / 2.0;
    let mean_y = total as f64 / count as f64;
    let spread: f64 = (0..count).map(|x| (x as f64 - mean_x).powi(2)).sum();
    let slope = (0..count)
        .map(|x| (x as f64 - mean_x) * (series[x] as f64 - mean_y))
        .sum::<f64>()
        / spread;
    let change = slope * (count - 1) as f64;
    let threshold = 1.0f64.max(TREND_THRESHOLD * mean_y);
    let direction = if change > threshold {
        "up"
    } else if change < -threshold {
        "down"
    } else {
        "steady"
    };
    json!({"direction": direction, "slope": round_to(slope, 3)})
}

/// Songs per bucket over the whole buckets between *start* (the later of the
/// period's start and when the watch began) and *now*, oldest first.
pub fn activity_series(
    times: &[DateTime<Utc>],
    now: DateTime<Utc>,
    start: DateTime<Utc>,
    days: i64,
) -> Vec<i64> {
    let span_secs = (bucket_days_for(days) * 86400) as f64;
    let first = start.max(now - Duration::days(days));
    let count = ((now - first).num_seconds() as f64 / span_secs)
        .floor()
        .max(0.0) as usize;
    let mut series = vec![0i64; count];
    for moment in times {
        if *moment > now {
            continue;
        }
        let back = ((now - *moment).num_seconds() as f64 / span_secs).floor() as i64;
        let index = count as i64 - 1 - back;
        if index >= 0 && (index as usize) < count {
            series[index as usize] += 1;
        }
    }
    series
}

/// `{file: ids of the watches holding it}` — only files *on_disk* when given.
pub fn holders_by_file(
    associations: &[Value],
    on_disk: Option<&HashSet<String>>,
) -> HashMap<String, HashSet<i64>> {
    let mut holders: HashMap<String, HashSet<i64>> = HashMap::new();
    for row in associations {
        let name = norm_path(row.get("filename").and_then(Value::as_str).unwrap_or(""));
        let Some(watch_id) = row.get("playlist_id").and_then(read_i64) else {
            continue;
        };
        if name.is_empty() || on_disk.is_some_and(|disk| !disk.contains(&name)) {
            continue;
        }
        holders.entry(name).or_default().insert(watch_id);
    }
    holders
}

/// `{file: provider}` as the watches' downloads recorded it (the latest wins) —
/// what fetched a file another watch only linked.
pub fn providers_from_events(events: &[Value]) -> HashMap<String, String> {
    let mut found: HashMap<String, String> = HashMap::new();
    for event in events {
        let name = norm_path(event.get("filename").and_then(Value::as_str).unwrap_or(""));
        let outcome = event.get("outcome").and_then(Value::as_str).unwrap_or("");
        let provider = event.get("provider").and_then(Value::as_str).unwrap_or("");
        if !name.is_empty() && outcome == OUTCOME_DOWNLOADED && !provider.is_empty() {
            found.insert(name, provider.to_string());
        }
    }
    found
}

fn event_key(event: &Value) -> Option<(i64, String, String)> {
    Some((
        event.get("playlist_id").and_then(read_i64)?,
        event.get("watch_key").and_then(Value::as_str)?.to_string(),
        event.get("track_id").and_then(Value::as_str)?.to_string(),
    ))
}

/// The earliest event per `(watch id, watch key, track id)`: how the watch got
/// each track. *events* come oldest first.
pub fn first_events(events: &[Value]) -> HashMap<(i64, String, String), Value> {
    let mut firsts: HashMap<(i64, String, String), Value> = HashMap::new();
    for event in events {
        if let Some(key) = event_key(event) {
            firsts.entry(key).or_insert_with(|| event.clone());
        }
    }
    firsts
}

/// What one watch holds and did, gathered in one pass.
struct WatchFacts {
    rows: Vec<Value>,
    events: Vec<Value>,
}

fn gather(
    watches: &[MonitoredPlaylist],
    associations: &[Value],
    events: &[Value],
) -> HashMap<i64, WatchFacts> {
    let mut facts: HashMap<i64, WatchFacts> = watches
        .iter()
        .map(|watch| {
            (
                watch.id,
                WatchFacts {
                    rows: Vec::new(),
                    events: Vec::new(),
                },
            )
        })
        .collect();
    let watch_keys: HashMap<i64, String> = watches
        .iter()
        .map(|watch| (watch.id, watch.spotify_id.clone()))
        .collect();
    for row in associations {
        let Some(watch_id) = row.get("playlist_id").and_then(read_i64) else {
            continue;
        };
        let name = norm_path(row.get("filename").and_then(Value::as_str).unwrap_or(""));
        if let Some(fact) = facts.get_mut(&watch_id)
            && !name.is_empty()
        {
            fact.rows.push(row.clone());
        }
    }
    for event in events {
        let Some(watch_id) = event.get("playlist_id").and_then(read_i64) else {
            continue;
        };
        let key = event.get("watch_key").and_then(Value::as_str).unwrap_or("");
        // A retargeted watch's events of its old target are history.
        if let Some(fact) = facts.get_mut(&watch_id)
            && watch_keys.get(&watch_id).is_some_and(|own| own == key)
        {
            fact.events.push(event.clone());
        }
    }
    facts
}

fn storage(
    fact: &WatchFacts,
    sizes: &HashMap<String, i64>,
    holders: &HashMap<String, HashSet<i64>>,
) -> Value {
    let files: HashSet<String> = fact
        .rows
        .iter()
        .map(|row| norm_path(row.get("filename").and_then(Value::as_str).unwrap_or("")))
        .collect();
    let present: Vec<&String> = files
        .iter()
        .filter(|name| sizes.contains_key(*name))
        .collect();
    let unique: Vec<&&String> = present
        .iter()
        .filter(|name| holders.get(**name).map_or(0, HashSet::len) == 1)
        .collect();
    let shared: Vec<&&String> = present
        .iter()
        .filter(|name| holders.get(**name).map_or(0, HashSet::len) > 1)
        .collect();
    let bytes: i64 = present.iter().map(|name| sizes[*name]).sum();
    let unique_bytes: i64 = unique.iter().map(|name| sizes[**name]).sum();
    let shared_bytes: i64 = shared.iter().map(|name| sizes[**name]).sum();
    let share_bytes = present
        .iter()
        .map(|name| {
            let n = holders.get(*name).map_or(1, HashSet::len).max(1);
            sizes[*name] as f64 / n as f64
        })
        .sum::<f64>()
        .round() as i64;
    json!({
        "files": present.len(),
        "missing": files.len() - present.len(),
        "unique_files": unique.len(),
        "shared_files": shared.len(),
        "bytes": bytes,
        "unique_bytes": unique_bytes,
        "shared_bytes": shared_bytes,
        "share_bytes": share_bytes,
    })
}

fn status(
    fact: &WatchFacts,
    watch: &MonitoredPlaylist,
    firsts: &HashMap<(i64, String, String), Value>,
    sizes: &HashMap<String, i64>,
    providers: &HashMap<String, String>,
) -> (Value, Value) {
    let mut outcomes: HashMap<String, i64> = HashMap::new();
    let mut by_provider: HashMap<String, i64> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in &fact.rows {
        let name = norm_path(row.get("filename").and_then(Value::as_str).unwrap_or(""));
        if !sizes.contains_key(&name) || seen.contains(&name) {
            continue;
        }
        seen.insert(name.clone());
        let track_id = text_of(row.get("track_spotify_id"));
        let first = firsts.get(&(watch.id, watch.spotify_id.clone(), track_id));
        let outcome = first
            .and_then(|event| event.get("outcome").and_then(Value::as_str))
            .unwrap_or(OUTCOME_UNKNOWN);
        *outcomes.entry(outcome.to_string()).or_insert(0) += 1;
        let provider = providers.get(&name).cloned().or_else(|| {
            first
                .and_then(|event| event.get("provider").and_then(Value::as_str))
                .map(str::to_string)
        });
        *by_provider
            .entry(provider.unwrap_or_else(|| "unknown".to_string()))
            .or_insert(0) += 1;
    }
    let outcome_count = |key: &str| outcomes.get(key).copied().unwrap_or(0);
    let status = json!({
        "downloaded": outcome_count(OUTCOME_DOWNLOADED),
        "linked": outcome_count(OUTCOME_LINKED),
        "unknown": outcome_count(OUTCOME_UNKNOWN),
    });
    let providers_value = Value::Object(
        by_provider
            .into_iter()
            .map(|(name, count)| (name, Value::from(count)))
            .collect(),
    );
    (status, providers_value)
}

fn activity(
    fact: &WatchFacts,
    watch: &MonitoredPlaylist,
    sizes: &HashMap<String, i64>,
    now: DateTime<Utc>,
    days: i64,
) -> Value {
    let period_start = now - Duration::days(days);
    let mut counts: HashMap<String, i64> = HashMap::new();
    let mut added_times: Vec<DateTime<Utc>> = Vec::new();
    let mut added_files: HashSet<String> = HashSet::new();
    let mut last_added: Option<DateTime<Utc>> = None;
    for event in &fact.events {
        let Some(moment) = parse_time(event.get("happened_at").unwrap_or(&Value::Null)) else {
            continue;
        };
        let outcome = event.get("outcome").and_then(Value::as_str).unwrap_or("");
        let initial = event
            .get("initial")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let added = ADDED.contains(&outcome) && !initial;
        if added {
            added_times.push(moment);
            last_added = Some(last_added.map_or(moment, |known| known.max(moment)));
        }
        if moment < period_start {
            continue;
        }
        if initial {
            *counts.entry("initial".to_string()).or_insert(0) += 1;
            continue;
        }
        *counts.entry(outcome.to_string()).or_insert(0) += 1;
        if added {
            added_files.insert(norm_path(
                event.get("filename").and_then(Value::as_str).unwrap_or(""),
            ));
        }
    }
    let began = fact
        .events
        .first()
        .and_then(|event| parse_time(event.get("happened_at").unwrap_or(&Value::Null)))
        .or_else(|| parse_time(&Value::from(watch.created_at.clone())))
        .unwrap_or(now);
    let series = activity_series(&added_times, now, began, days);
    let count_of = |key: &str| counts.get(key).copied().unwrap_or(0);
    let added_count = count_of(OUTCOME_DOWNLOADED) + count_of(OUTCOME_UNKNOWN);
    let span_days =
        (1.0f64).max((now - began.max(period_start)).num_milliseconds() as f64 / 1000.0 / 86400.0);
    let per_day = added_count as f64 / span_days;
    json!({
        "period": {
            "added": added_count,
            "downloaded": count_of(OUTCOME_DOWNLOADED),
            "linked": count_of(OUTCOME_LINKED),
            "unknown": count_of(OUTCOME_UNKNOWN),
            "initial": count_of("initial"),
            "bytes": added_files.iter().map(|name| sizes.get(name).copied().unwrap_or(0)).sum::<i64>(),
        },
        "rate": {
            "per_day": round_to(per_day, 3),
            "per_week": round_to(per_day * 7.0, 2),
            "per_month": round_to(per_day * 30.0, 2),
        },
        "series": series,
        "trend": trend(&series),
        "last_added_at": last_added.map(downtify_db::time::format_iso),
    })
}

/// Storage, status and activity of each of *watches*.
///
/// *associations* and *events* are every watch's rows (other watches' tell
/// which files are shared); *sizes* has the library files on disk.
#[allow(clippy::too_many_arguments)]
pub fn watch_stats(
    watches: &[MonitoredPlaylist],
    associations: &[Value],
    events: &[Value],
    sizes: &HashMap<String, i64>,
    now: DateTime<Utc>,
    days: i64,
    providers: Option<&HashMap<String, String>>,
    failures: Option<&HashMap<i64, i64>>,
) -> Value {
    let days = days.clamp(1, MAX_DAYS);
    // What the library recorded for the file wins over the events.
    let mut merged = providers_from_events(events);
    if let Some(providers) = providers {
        for (name, provider) in providers {
            merged.insert(name.clone(), provider.clone());
        }
    }
    let on_disk: HashSet<String> = sizes.keys().cloned().collect();
    let holders = holders_by_file(associations, Some(&on_disk));
    let firsts = first_events(events);
    let facts = gather(watches, associations, events);

    let mut rows = Vec::new();
    for watch in watches {
        let fact = &facts[&watch.id];
        let (mut status_value, providers_value) = status(fact, watch, &firsts, sizes, &merged);
        if let Some(map) = status_value.as_object_mut() {
            map.insert(
                "failing".to_string(),
                Value::from(
                    failures
                        .and_then(|f| f.get(&watch.id))
                        .copied()
                        .unwrap_or(0),
                ),
            );
        }
        let mut row = Map::new();
        row.insert("id".to_string(), Value::from(watch.id));
        row.insert("storage".to_string(), storage(fact, sizes, &holders));
        row.insert("status".to_string(), status_value);
        row.insert("providers".to_string(), providers_value);
        if let Value::Object(activity) = activity(fact, watch, sizes, now, days) {
            for (key, value) in activity {
                row.insert(key, value);
            }
        }
        rows.push(Value::Object(row));
    }

    let files: HashSet<String> = facts
        .values()
        .flat_map(|fact| fact.rows.iter())
        .map(|row| norm_path(row.get("filename").and_then(Value::as_str).unwrap_or("")))
        .filter(|name| sizes.contains_key(name))
        .collect();
    let totals = json!({
        "watches": watches.len(),
        "files": files.len(),
        "bytes": files.iter().map(|name| sizes[name]).sum::<i64>(),
        "shared_files": files.iter().filter(|name| holders.get(*name).map_or(0, HashSet::len) > 1).count(),
    });
    json!({
        "days": days,
        "bucket_days": bucket_days_for(days),
        "generated_at": downtify_db::time::format_iso(now),
        "totals": totals,
        "watches": rows,
    })
}

/// Where one library file came from.
///
/// *associations* are the `downloaded_tracks` rows holding it and *events*
/// every event about it, oldest first. `origin` is the first watch that
/// downloaded it (`estimated` when only an event recorded before outcomes were
/// kept says so); `holders` every watch that holds it now.
pub fn provenance(
    associations: &[Value],
    events: &[Value],
    watches_by_id: &HashMap<i64, MonitoredPlaylist>,
) -> Value {
    let firsts = first_events(events);
    let mut holders: HashMap<i64, Value> = HashMap::new();
    for row in associations {
        let Some(watch_id) = row.get("playlist_id").and_then(read_i64) else {
            continue;
        };
        let Some(watch) = watches_by_id.get(&watch_id) else {
            continue;
        };
        let track_id = text_of(row.get("track_spotify_id"));
        let first = firsts.get(&(watch.id, watch.spotify_id.clone(), track_id));
        let added_at = first
            .and_then(|event| event.get("happened_at").and_then(Value::as_str))
            .map(str::to_string)
            .or_else(|| {
                row.get("downloaded_at")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let outcome = first
            .and_then(|event| event.get("outcome").and_then(Value::as_str))
            .unwrap_or(OUTCOME_UNKNOWN)
            .to_string();
        let initial = first
            .and_then(|event| event.get("initial").and_then(Value::as_bool))
            .unwrap_or(false);
        let entry = json!({
            "watch": watch.to_dict(),
            "added_at": added_at,
            "outcome": outcome,
            "initial": initial,
        });
        match holders.get(&watch.id) {
            Some(known) => {
                let known_at = known.get("added_at").and_then(Value::as_str).unwrap_or("");
                if added_at.as_str() < known_at {
                    holders.insert(watch.id, entry);
                }
            }
            None => {
                holders.insert(watch.id, entry);
            }
        }
    }
    let mut holder_rows: Vec<Value> = holders.into_values().collect();
    holder_rows.sort_by_key(|row| {
        row.get("added_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    });
    json!({
        "origin": origin(events, watches_by_id),
        "holders": holder_rows,
    })
}

fn origin(events: &[Value], watches_by_id: &HashMap<i64, MonitoredPlaylist>) -> Value {
    let downloaded = events
        .iter()
        .find(|event| event.get("outcome").and_then(Value::as_str) == Some(OUTCOME_DOWNLOADED));
    let estimated = downloaded.is_none();
    let event = downloaded.or_else(|| {
        events
            .iter()
            .find(|event| event.get("outcome").and_then(Value::as_str) == Some(OUTCOME_UNKNOWN))
    });
    let Some(event) = event else {
        return Value::Null;
    };
    let watch_id = event.get("playlist_id").and_then(read_i64).unwrap_or(0);
    let watch_key = event.get("watch_key").and_then(Value::as_str).unwrap_or("");
    let watch = watches_by_id.get(&watch_id);
    // Gone, or since pointed at another playlist: only the name is left.
    let current = watch.is_some_and(|watch| watch.spotify_id == watch_key);
    json!({
        "watch": if current { watch.unwrap().to_dict() } else { Value::Null },
        "watch_id": watch_id,
        "user_id": event.get("user_id").and_then(read_i64).unwrap_or(0),
        "name": event.get("watch_name").and_then(Value::as_str).unwrap_or(""),
        "at": event.get("happened_at").and_then(Value::as_str).unwrap_or(""),
        "provider": event.get("provider").and_then(Value::as_str).unwrap_or(""),
        "initial": event.get("initial").and_then(Value::as_bool).unwrap_or(false),
        "estimated": estimated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(id: i64, key: &str) -> MonitoredPlaylist {
        MonitoredPlaylist {
            id,
            spotify_id: key.to_string(),
            name: format!("Watch {id}"),
            url: String::new(),
            interval_minutes: 60,
            enabled: true,
            last_checked: None,
            last_track_count: 0,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            user_id: 1,
            kind: "playlist".to_string(),
            release_types: String::new(),
            new_only: false,
            baseline_pending: false,
            deezer_id: String::new(),
            musicbrainz_id: String::new(),
            musicbrainz_kinds: None,
        }
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_period_is_clamped_to_its_bounds() {
        assert_eq!(clamp_days(&json!(10)), 10);
        assert_eq!(clamp_days(&json!(0)), 1);
        assert_eq!(clamp_days(&json!(9999)), MAX_DAYS);
        assert_eq!(clamp_days(&json!("nonsense")), DEFAULT_DAYS);
        assert_eq!(bucket_days_for(5), 1);
        assert_eq!(bucket_days_for(30), 7);
    }

    #[test]
    fn a_time_reads_with_or_without_a_zone() {
        assert!(parse_time(&json!("2026-01-01T00:00:00Z")).is_some());
        assert!(parse_time(&json!("2026-01-01T00:00:00+00:00")).is_some());
        assert!(parse_time(&json!("2026-01-01T00:00:00")).is_some());
        assert!(parse_time(&json!("not a time")).is_none());
        assert!(parse_time(&json!(null)).is_none());
    }

    #[test]
    fn a_trend_needs_three_buckets_and_something_added() {
        assert_eq!(trend(&[1, 2])["direction"], json!("new"));
        assert_eq!(trend(&[0, 0, 0])["direction"], json!("idle"));
        assert_eq!(trend(&[1, 2, 3, 4])["direction"], json!("up"));
        assert_eq!(trend(&[4, 3, 2, 1])["direction"], json!("down"));
        assert_eq!(trend(&[3, 3, 3, 3])["direction"], json!("steady"));
    }

    #[test]
    fn the_activity_series_places_each_song_in_its_bucket() {
        let now = at("2026-01-10T00:00:00Z");
        let start = at("2026-01-01T00:00:00Z");
        // Nine daily buckets, songs today (last bucket) and eight days ago
        // (the first).
        let times = vec![now - Duration::hours(1), now - Duration::days(8)];
        let series = activity_series(&times, now, start, 9);
        assert_eq!(series.len(), 9);
        assert_eq!(series[8], 1);
        assert_eq!(series[0], 1);
        assert_eq!(series.iter().sum::<i64>(), 2);
    }

    #[test]
    fn holders_name_the_watches_holding_each_file() {
        let rows = vec![
            json!({"playlist_id": 1, "filename": "a.mp3"}),
            json!({"playlist_id": 2, "filename": "a.mp3"}),
            json!({"playlist_id": 1, "filename": "b.mp3"}),
            json!({"playlist_id": 3, "filename": "gone.mp3"}),
        ];
        let on_disk: HashSet<String> = ["a.mp3", "b.mp3"].iter().map(|s| s.to_string()).collect();
        let holders = holders_by_file(&rows, Some(&on_disk));
        assert_eq!(holders["a.mp3"], HashSet::from([1, 2]));
        assert_eq!(holders["b.mp3"], HashSet::from([1]));
        assert!(!holders.contains_key("gone.mp3"));
    }

    #[test]
    fn only_downloads_name_the_provider_of_a_file() {
        let events = vec![
            json!({"filename": "a.mp3", "outcome": "linked", "provider": "youtube"}),
            json!({"filename": "a.mp3", "outcome": "downloaded", "provider": "deezer"}),
            json!({"filename": "b.mp3", "outcome": "downloaded", "provider": "youtube"}),
        ];
        let providers = providers_from_events(&events);
        assert_eq!(providers["a.mp3"], "deezer");
        assert_eq!(providers["b.mp3"], "youtube");
    }

    #[test]
    fn the_first_event_is_the_one_that_counts() {
        let events = vec![
            json!({"playlist_id": 1, "watch_key": "k", "track_id": "t", "outcome": "linked"}),
            json!({"playlist_id": 1, "watch_key": "k", "track_id": "t", "outcome": "downloaded"}),
        ];
        let firsts = first_events(&events);
        let first = &firsts[&(1, "k".to_string(), "t".to_string())];
        assert_eq!(first["outcome"], json!("linked"));
    }

    #[test]
    fn a_shared_file_is_counted_once_but_split_in_the_share() {
        let sizes = HashMap::from([("a.mp3".to_string(), 100i64), ("b.mp3".to_string(), 50i64)]);
        let associations = vec![
            json!({"playlist_id": 1, "filename": "a.mp3", "track_spotify_id": "t1"}),
            json!({"playlist_id": 2, "filename": "a.mp3", "track_spotify_id": "t1"}),
            json!({"playlist_id": 1, "filename": "b.mp3", "track_spotify_id": "t2"}),
        ];
        let watches = vec![watch(1, "k1"), watch(2, "k2")];
        let stats = watch_stats(
            &watches,
            &associations,
            &[],
            &sizes,
            at("2026-01-10T00:00:00Z"),
            DEFAULT_DAYS,
            None,
            None,
        );
        assert_eq!(stats["totals"]["files"], json!(2));
        assert_eq!(stats["totals"]["bytes"], json!(150));
        assert_eq!(stats["totals"]["shared_files"], json!(1));
        // Watch 1: both files, one shared. Watch 2: the shared file only.
        let rows = stats["watches"].as_array().unwrap();
        assert_eq!(rows[0]["storage"]["files"], json!(2));
        assert_eq!(rows[0]["storage"]["shared_files"], json!(1));
        assert_eq!(rows[0]["storage"]["unique_files"], json!(1));
        // share = 100/2 + 50 = 100.
        assert_eq!(rows[0]["storage"]["share_bytes"], json!(100));
        assert_eq!(rows[1]["storage"]["files"], json!(1));
    }

    #[test]
    fn a_watch_activity_counts_added_not_linked() {
        let watch = watch(1, "k1");
        let sizes = HashMap::from([("a.mp3".to_string(), 10i64), ("b.mp3".to_string(), 20i64)]);
        let associations = vec![
            json!({"playlist_id": 1, "filename": "a.mp3", "track_spotify_id": "t1"}),
            json!({"playlist_id": 1, "filename": "b.mp3", "track_spotify_id": "t2"}),
        ];
        let events = vec![
            // The first check's backfill: never counted as added.
            json!({"playlist_id": 1, "watch_key": "k1", "track_id": "t1", "outcome": "downloaded",
                   "filename": "a.mp3", "provider": "youtube", "initial": true,
                   "happened_at": "2026-01-09T00:00:00Z"}),
            // A real download, hence added.
            json!({"playlist_id": 1, "watch_key": "k1", "track_id": "t2", "outcome": "downloaded",
                   "filename": "b.mp3", "provider": "deezer", "initial": false,
                   "happened_at": "2026-01-09T12:00:00Z"}),
        ];
        let stats = watch_stats(
            &[watch],
            &associations,
            &events,
            &sizes,
            at("2026-01-10T00:00:00Z"),
            DEFAULT_DAYS,
            None,
            Some(&HashMap::from([(1i64, 3i64)])),
        );
        let row = &stats["watches"][0];
        assert_eq!(row["period"]["added"], json!(1));
        assert_eq!(row["period"]["initial"], json!(1));
        assert_eq!(row["period"]["bytes"], json!(20));
        assert_eq!(row["status"]["failing"], json!(3));
        assert_eq!(row["status"]["downloaded"], json!(2));
        // Provider of a.mp3 comes from its event; b.mp3 from deezer.
        assert_eq!(row["providers"]["youtube"], json!(1));
        assert_eq!(row["providers"]["deezer"], json!(1));
    }

    #[test]
    fn provenance_names_the_first_watch_that_downloaded_a_file() {
        let watch = watch(1, "k1");
        let watches_by_id = HashMap::from([(1i64, watch)]);
        let associations = vec![json!({
            "playlist_id": 1, "filename": "a.mp3", "track_spotify_id": "t1",
            "downloaded_at": "2026-01-05T00:00:00Z"
        })];
        let events = vec![json!({
            "playlist_id": 1, "watch_key": "k1", "track_id": "t1", "outcome": "downloaded",
            "filename": "a.mp3", "provider": "youtube", "initial": false,
            "user_id": 1, "watch_name": "Watch 1", "happened_at": "2026-01-05T00:00:00Z"
        })];
        let found = provenance(&associations, &events, &watches_by_id);
        assert_eq!(found["origin"]["watch_id"], json!(1));
        assert_eq!(found["origin"]["estimated"], json!(false));
        assert_eq!(found["origin"]["provider"], json!("youtube"));
        assert_eq!(found["holders"].as_array().unwrap().len(), 1);
        assert_eq!(found["holders"][0]["outcome"], json!("downloaded"));
    }

    #[test]
    fn an_origin_with_no_download_event_is_estimated() {
        let watches_by_id = HashMap::new();
        let events = vec![json!({
            "playlist_id": 7, "watch_key": "k", "track_id": "t", "outcome": "unknown",
            "watch_name": "Gone", "happened_at": "2026-01-05T00:00:00Z"
        })];
        let found = provenance(&[], &events, &watches_by_id);
        assert_eq!(found["origin"]["estimated"], json!(true));
        assert_eq!(found["origin"]["name"], json!("Gone"));
        assert_eq!(found["origin"]["watch"], json!(null));
    }
}
