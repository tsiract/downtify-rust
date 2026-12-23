//! Artists to follow, suggested on the Monitor page's Artists tab
//! (`RG-STEP-08`).
//!
//! Two lists, ranked from what the server already keeps — nothing is searched
//! for while they load:
//!
//! * **listening**: the user's own listens (`DiscoverStore.listens`), each
//!   artist's plays faded by how long ago they were last played, with Discover's
//!   half-life ([`LISTEN_HALF_LIFE_DAYS`]);
//! * **library**: the artists of the library the user can see, by track count,
//!   then album count.
//!
//! Artists the user already watches (paused watches too) and compilation
//! placeholders (`Various Artists`) are left out. Following one is a separate
//! step: [`artist_candidates`] picks the YouTube Music artist an artist watch
//! follows, or leaves the choice to the user.
//!
//! This ports `downtify/monitor/artist_suggestions.py`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Value, json};

use crate::watch::{KIND_ARTIST, MonitoredPlaylist};
use downtify_library::visibility::artist_key;

/// Discover's listen half-life, in days (mirrors
/// `downtify/discovery/discover.py`).
pub const LISTEN_HALF_LIFE_DAYS: f64 = 45.0;

/// Album artists of compilations, never an artist to follow.
static PLACEHOLDERS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    [
        "Various Artists",
        "Various Artist",
        "Various",
        "Artistes divers",
        "Unknown",
        "Unknown Artist",
    ]
    .iter()
    .map(|name| artist_key(name))
    .collect()
});

/// A YouTube Music artist's channel id; anything else isn't offered.
static CHANNEL_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\AUC[A-Za-z0-9_-]{22}\z").expect("channel id pattern"));

/// Where a YouTube Music artist's photo is served from. A photo from anywhere
/// else is dropped, not shown.
const PHOTO_HOSTS: [&str; 3] = [
    "yt3.ggpht.com",
    "yt3.googleusercontent.com",
    "lh3.googleusercontent.com",
];

/// Python's `max(0, int(value or 0))`.
fn nonneg(value: Option<&Value>) -> i64 {
    let count = match value {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse::<i64>().ok(),
        _ => None,
    };
    count.unwrap_or(0).max(0)
}

/// Python's `datetime.fromisoformat(str(value))`, a naive time counting as UTC.
fn parse_time(value: Option<&Value>) -> Option<DateTime<Utc>> {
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

/// One page of *rows*: `{items, total, next_offset}`.
fn page(rows: &[Value], offset: usize, limit: usize) -> Value {
    let end = offset + limit;
    let items: Vec<Value> = rows.iter().skip(offset).take(limit).cloned().collect();
    let next = if end < rows.len() {
        Value::from(end as i64)
    } else {
        Value::Null
    };
    json!({
        "items": items,
        "total": rows.len() as i64,
        "next_offset": next,
    })
}

#[derive(Clone)]
struct LibRow {
    name: String,
    track_count: i64,
    album_count: i64,
}

impl LibRow {
    fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "track_count": self.track_count,
            "album_count": self.album_count,
        })
    }
}

struct PlayedRow {
    name: String,
    track_count: i64,
    album_count: i64,
    plays: i64,
    score: f64,
    last_played: DateTime<Utc>,
}

impl PlayedRow {
    fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "track_count": self.track_count,
            "album_count": self.album_count,
            "plays": self.plays,
            "score": round_to(self.score, 3),
            "last_played": self.last_played.to_rfc3339_opts(SecondsFormat::AutoSi, false),
        })
    }
}

fn round_to(value: f64, digits: u32) -> f64 {
    let factor = 10f64.powi(digits as i32);
    (value * factor).round() / factor
}

/// One page of each list: `{listening, library, half_life_days}`.
///
/// *library* is `library_artist_index` rows, *listens* the user's
/// `DiscoverStore.listens` and *watches* their monitor watches — the caller
/// scopes all three to the user asking.
pub fn artist_suggestions(
    library: &[Value],
    listens: &[Value],
    watches: &[MonitoredPlaylist],
    listening_offset: usize,
    library_offset: usize,
    limit: usize,
    now: Option<DateTime<Utc>>,
) -> Value {
    let now = now.unwrap_or_else(Utc::now);
    let mut skip: HashSet<String> = PLACEHOLDERS.clone();
    for watch in watches {
        if watch.kind == KIND_ARTIST {
            skip.insert(artist_key(&watch.name));
        }
    }

    let mut counts: HashMap<String, LibRow> = HashMap::new();
    for row in library {
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let key = artist_key(&name);
        if key.is_empty() || skip.contains(&key) {
            continue;
        }
        let bucket = counts.entry(key).or_insert_with(|| LibRow {
            name: name.clone(),
            track_count: 0,
            album_count: 0,
        });
        bucket.track_count += nonneg(row.get("track_count"));
        bucket.album_count += nonneg(row.get("album_count"));
    }
    let mut in_library: Vec<LibRow> = counts
        .values()
        .filter(|row| row.track_count != 0)
        .cloned()
        .collect();
    in_library.sort_by(|a, b| {
        b.track_count
            .cmp(&a.track_count)
            .then_with(|| b.album_count.cmp(&a.album_count))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let in_library: Vec<Value> = in_library.iter().map(LibRow::to_value).collect();

    let mut played: HashMap<String, PlayedRow> = HashMap::new();
    for row in listens {
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let key = artist_key(&name);
        let plays = nonneg(row.get("plays"));
        let last = parse_time(row.get("last_played"));
        if key.is_empty() || skip.contains(&key) || plays == 0 || last.is_none() {
            continue;
        }
        let last = last.unwrap();
        let age_days = ((now - last).num_milliseconds() as f64 / 1000.0 / 86400.0).max(0.0);
        let bucket = played.entry(key.clone()).or_insert_with(|| {
            let known = counts.get(&key);
            PlayedRow {
                name: known.map_or(name.clone(), |row| row.name.clone()),
                track_count: known.map_or(0, |row| row.track_count),
                album_count: known.map_or(0, |row| row.album_count),
                plays: 0,
                score: 0.0,
                last_played: last,
            }
        });
        bucket.plays += plays;
        bucket.score += plays as f64 * 0.5f64.powf(age_days / LISTEN_HALF_LIFE_DAYS);
        bucket.last_played = bucket.last_played.max(last);
    }
    let mut listening: Vec<PlayedRow> = played.into_values().collect();
    listening.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let listening: Vec<Value> = listening.iter().map(PlayedRow::to_value).collect();

    json!({
        "listening": page(&listening, listening_offset, limit),
        "library": page(&in_library, library_offset, limit),
        "half_life_days": LISTEN_HALF_LIFE_DAYS,
    })
}

/// A YouTube Music photo URL, or empty when it isn't one we serve.
fn photo(row: &Value) -> String {
    let value = row.get("cover_url").and_then(Value::as_str).unwrap_or("");
    if !is_photo_url(value) {
        return String::new();
    }
    value.to_string()
}

fn is_photo_url(url: &str) -> bool {
    if url.len() < 8 || !url[..8].eq_ignore_ascii_case("https://") {
        return false;
    }
    let authority = url[8..].split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (authority, None),
    };
    PHOTO_HOSTS.contains(&host.to_ascii_lowercase().as_str())
        && port.is_none_or(|port| port == "443")
}

/// The YouTube Music artists to offer for *name*: `{candidates, url}`.
///
/// *results* are `providers.search_artists` rows. `url` is set only when exactly
/// one of them is named *name*: that one is followed without asking. Rows
/// without a valid channel id are left out, and the link is built from the id,
/// not taken from the row.
pub fn artist_candidates(name: &str, results: &[Value], limit: usize) -> Value {
    let wanted = artist_key(name);
    let mut named: Vec<Value> = Vec::new();
    let mut others: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in results {
        let channel = row.get("artist_id").and_then(Value::as_str).unwrap_or("");
        if !CHANNEL_ID.is_match(channel) || seen.contains(channel) {
            continue;
        }
        seen.insert(channel.to_string());
        let candidate_name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let candidate = json!({
            "name": candidate_name,
            "artist_id": channel,
            "url": format!("https://music.youtube.com/channel/{channel}"),
            "image_url": photo(row),
        });
        if artist_key(&candidate_name) == wanted {
            named.push(candidate);
        } else {
            others.push(candidate);
        }
    }
    let url = if named.len() == 1 {
        named[0]["url"].clone()
    } else {
        Value::Null
    };
    let mut candidates: Vec<Value> = named.into_iter().chain(others).collect();
    candidates.truncate(limit);
    json!({"candidates": candidates, "url": url})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(id: i64, name: &str, kind: &str) -> MonitoredPlaylist {
        MonitoredPlaylist {
            id,
            spotify_id: "k".to_string(),
            name: name.to_string(),
            url: String::new(),
            interval_minutes: 60,
            enabled: true,
            last_checked: None,
            last_track_count: 0,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            user_id: 1,
            kind: kind.to_string(),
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
    fn watched_artists_and_placeholders_are_left_out() {
        let library = vec![
            json!({"name": "Various Artists", "track_count": 9, "album_count": 1}),
            json!({"name": "Watched", "track_count": 5, "album_count": 1}),
            json!({"name": "Keep", "track_count": 3, "album_count": 1}),
        ];
        let watches = vec![watch(1, "Watched", KIND_ARTIST)];
        let found = artist_suggestions(&library, &[], &watches, 0, 0, 20, None);
        let items = found["library"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], json!("Keep"));
    }

    #[test]
    fn library_artists_rank_by_tracks_then_albums_then_name() {
        let library = vec![
            json!({"name": "B", "track_count": 5, "album_count": 3}),
            json!({"name": "A", "track_count": 5, "album_count": 3}),
            json!({"name": "C", "track_count": 5, "album_count": 1}),
            json!({"name": "D", "track_count": 0, "album_count": 4}),
        ];
        let found = artist_suggestions(&library, &[], &[], 0, 0, 20, None);
        let names: Vec<&str> = found["library"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["A", "B", "C"]);
    }

    #[test]
    fn a_listen_is_faded_by_how_long_ago_it_played() {
        let now = at("2026-01-31T00:00:00Z");
        let listens = vec![
            // Fresh: full weight.
            json!({"name": "Fresh", "plays": 10, "last_played": "2026-01-31T00:00:00Z"}),
            // One half-life old: half weight.
            json!({"name": "Old", "plays": 10, "last_played": "2025-12-17T00:00:00Z"}),
        ];
        let found = artist_suggestions(&[], &listens, &[], 0, 0, 20, Some(now));
        let items = found["listening"]["items"].as_array().unwrap();
        assert_eq!(items[0]["name"], json!("Fresh"));
        assert_eq!(items[0]["score"], json!(10.0));
        assert_eq!(items[1]["name"], json!("Old"));
        assert_eq!(items[1]["score"], json!(5.0));
        assert_eq!(found["half_life_days"], json!(45.0));
    }

    #[test]
    fn a_listen_without_a_readable_time_is_left_out() {
        let listens = vec![
            json!({"name": "Timeless", "plays": 3, "last_played": "not a time"}),
            json!({"name": "Zero", "plays": 0, "last_played": "2026-01-31T00:00:00Z"}),
        ];
        let found = artist_suggestions(&[], &listens, &[], 0, 0, 20, None);
        assert!(found["listening"]["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_page_says_what_follows_it() {
        let library = (0..5)
            .map(|i| json!({"name": format!("A{i}"), "track_count": 1, "album_count": 1}))
            .collect::<Vec<_>>();
        let found = artist_suggestions(&library, &[], &[], 0, 1, 2, None);
        let page = &found["library"];
        assert_eq!(page["total"], json!(5));
        assert_eq!(page["items"].as_array().unwrap().len(), 2);
        assert_eq!(page["items"][0]["name"], json!("A1"));
        assert_eq!(page["next_offset"], json!(3));
    }

    #[test]
    fn one_exact_candidate_is_followed_without_asking() {
        let results = vec![
            json!({"name": "Someone Else", "artist_id": "UC0000000000000000000000", "cover_url": ""}),
            json!({"name": "Nero", "artist_id": "UC1111111111111111111111", "cover_url": ""}),
        ];
        let found = artist_candidates("Nero", &results, 10);
        assert_eq!(
            found["url"],
            json!("https://music.youtube.com/channel/UC1111111111111111111111")
        );
        // The exact one is offered first.
        assert_eq!(found["candidates"][0]["name"], json!("Nero"));
    }

    #[test]
    fn namesakes_leave_the_choice_to_the_user() {
        let results = vec![
            json!({"name": "Nero", "artist_id": "UC1111111111111111111111", "cover_url": ""}),
            json!({"name": "Nero", "artist_id": "UC2222222222222222222222", "cover_url": ""}),
        ];
        let found = artist_candidates("Nero", &results, 10);
        assert_eq!(found["url"], json!(null));
        assert_eq!(found["candidates"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_row_without_a_valid_channel_is_left_out() {
        let results = vec![
            json!({"name": "Bad", "artist_id": "nope", "cover_url": ""}),
            json!({"name": "Good", "artist_id": "UC1111111111111111111111", "cover_url": ""}),
        ];
        let found = artist_candidates("Nothing", &results, 10);
        let items = found["candidates"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], json!("Good"));
    }

    #[test]
    fn only_photos_from_an_allowed_host_are_kept() {
        let results = vec![
            json!({"name": "Ok", "artist_id": "UC1111111111111111111111",
                   "cover_url": "https://yt3.ggpht.com/abc=w120"}),
            json!({"name": "Port", "artist_id": "UC2222222222222222222222",
                   "cover_url": "https://lh3.googleusercontent.com:443/x"}),
            json!({"name": "Evil", "artist_id": "UC3333333333333333333333",
                   "cover_url": "https://evil.example.com/x"}),
            json!({"name": "Userinfo", "artist_id": "UC4444444444444444444444",
                   "cover_url": "https://x@yt3.ggpht.com/y"}),
            json!({"name": "Http", "artist_id": "UC5555555555555555555555",
                   "cover_url": "http://yt3.ggpht.com/z"}),
        ];
        let found = artist_candidates("Nope", &results, 10);
        let by_name: HashMap<&str, &str> = found["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap(),
                    row["image_url"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(by_name["Ok"], "https://yt3.ggpht.com/abc=w120");
        assert_eq!(by_name["Port"], "https://lh3.googleusercontent.com:443/x");
        assert_eq!(by_name["Evil"], "");
        assert_eq!(by_name["Userinfo"], "");
        assert_eq!(by_name["Http"], "");
    }
}
