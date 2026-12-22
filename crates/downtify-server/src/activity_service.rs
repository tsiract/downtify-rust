//! Recording what users do, and naming the client a request came from.
//!
//! Reproduces `downtify/services/activity.py` (the request-side helpers), the
//! label and track helpers of `downtify/auth/activity.py` (`describe_user_agent`,
//! `track_label`, `clean_track`, `clean_volume`, `clean_queue`) and the names in
//! `downtify/services/device_names.py`. The stores themselves live in
//! `downtify-db`; this module turns a request into the row they record.

use axum::http::HeaderMap;
use serde_json::{Map, Value, json};

use downtify_db::store::{ActivityRecord, Stores};

use crate::auth::Principal;

/// Every kind the activity log understands (`auth/activity.py`).
pub const KINDS: &[&str] = &[
    "login",
    "login_failed",
    "logout",
    "playback",
    "download",
    "like",
    "unlike",
    "delete",
    "audio_replaced",
    "album_compilation",
    "lyrics_offset",
    "library_hidden",
    "library_shown",
    "device_paired",
    "device_unpaired",
    "user_created",
    "user_updated",
    "user_deleted",
    "password_changed",
    "settings_changed",
];

/// Longest name a user may give a web player.
pub const NAME_MAX: usize = 40;
/// Most songs a reported queue keeps.
pub const MAX_QUEUE: usize = 500;
/// Songs kept before the playing one when a queue is cut.
pub const QUEUE_HISTORY: usize = 50;

/// `Firefox on Linux`-style label for a browser, or `''`.
pub fn describe_user_agent(user_agent: &str) -> String {
    let browser = if user_agent.contains("Edg/") {
        "Edge"
    } else if user_agent.contains("OPR/") {
        "Opera"
    } else if user_agent.contains("Firefox/") {
        "Firefox"
    } else if user_agent.contains("Chrome/") {
        "Chrome"
    } else if user_agent.contains("Safari/") {
        "Safari"
    } else {
        ""
    };
    let system = if user_agent.contains("Android") {
        "Android"
    } else if user_agent.contains("iPhone") || user_agent.contains("iPad") {
        "iOS"
    } else if user_agent.contains("Windows") {
        "Windows"
    } else if user_agent.contains("Mac OS X") {
        "macOS"
    } else if user_agent.contains("Linux") {
        "Linux"
    } else {
        ""
    };
    if browser.is_empty() {
        system.to_string()
    } else if system.is_empty() {
        browser.to_string()
    } else {
        format!("{browser} on {system}")
    }
}

/// A name given by the user: text, one line, at most [`NAME_MAX`] characters
/// (`''` when there is none).
pub fn clean_name(value: &str) -> String {
    let filtered: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let joined = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    joined
        .chars()
        .take(NAME_MAX)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The first label of a host name (`GROSPC.home` -> `GROSPC`), or `''` when it
/// is only an address in disguise or not a name.
pub fn host_label(hostname: &str) -> String {
    let first = hostname
        .trim()
        .trim_end_matches('.')
        .split('.')
        .next()
        .unwrap_or("")
        .trim();
    if first.is_empty() || first.eq_ignore_ascii_case("localhost") {
        return String::new();
    }
    if first.parse::<std::net::IpAddr>().is_ok() {
        return String::new();
    }
    if first
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '-' | '_' | '.' | 'x' | 'X'))
    {
        return String::new();
    }
    let lower = first.to_ascii_lowercase();
    if lower.starts_with("ip-") || lower.starts_with("ip_") {
        return String::new();
    }
    clean_name(first)
}

/// The host name the network gives `ip` (reverse DNS).
///
/// Reverse DNS needs a resolver the workspace does not carry yet, so this
/// returns the "not found yet" answer `''`: the label falls back to the
/// browser's User-Agent, exactly as the Python helper does before an answer is
/// cached.
pub fn network_name(_ip: &str) -> String {
    String::new()
}

/// What a request came from, for the activity log: a paired app's name, the
/// name a web player's user gave it, the host name the network gives its
/// address, or `Firefox on Linux`.
pub async fn label_for(
    stores: &Stores,
    headers: &HeaderMap,
    principal: Option<&Principal>,
    name: &str,
    ip: &str,
) -> String {
    if let Some(principal) = principal
        && !principal.device_id.is_empty()
    {
        let found = stores
            .auth
            .get_device(&principal.device_id)
            .await
            .ok()
            .flatten();
        let named = found.map(|device| device.name).unwrap_or_default();
        return if named.is_empty() {
            "App".to_string()
        } else {
            named
        };
    }
    let chosen = clean_name(name);
    if !chosen.is_empty() {
        return chosen;
    }
    let host = network_name(ip);
    if !host.is_empty() {
        return host;
    }
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let described = describe_user_agent(user_agent);
    if described.is_empty() {
        "Web".to_string()
    } else {
        described
    }
}

/// Add what `principal` did to the activity log. Never fails the request it is
/// called from.
pub async fn log_activity(
    stores: &Stores,
    headers: &HeaderMap,
    principal: Option<&Principal>,
    ip: &str,
    kind: &str,
    summary: &str,
    detail: Option<Value>,
) {
    let client = label_for(stores, headers, principal, "", ip).await;
    let record = ActivityRecord {
        kind: kind.to_string(),
        user_id: principal.map(|p| p.user_id).unwrap_or(0),
        username: principal.map(|p| p.username.clone()).unwrap_or_default(),
        summary: summary.to_string(),
        detail,
        client,
        ip: ip.to_string(),
    };
    if let Err(err) = stores.activity.record(record).await {
        tracing::warn!("activity log: could not record {kind}: {err}");
    }
}

/// `Artist - Title` for a song as the download endpoints get it.
pub fn song_label(song: &Value) -> String {
    let artist = match song.get("artists") {
        Some(Value::Array(list)) => list
            .iter()
            .map(|item| match item.as_str() {
                Some(text) => text.to_string(),
                None => item.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let title = song
        .get("name")
        .or_else(|| song.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("");
    [artist, title.to_string()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" - ")
}

/// `Artist - Title` (or whichever of the two is known).
pub fn track_label(track: &Value) -> String {
    let title = track
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let artist = track
        .get("artist")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !title.is_empty() && !artist.is_empty() {
        return format!("{artist} - {title}");
    }
    if !title.is_empty() {
        return title.to_string();
    }
    if !artist.is_empty() {
        return artist.to_string();
    }
    track
        .get("file")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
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

/// `str(value)[:length]` for the values the log keeps.
fn clip_text(value: &Value, length: usize) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => if *flag { "True" } else { "False" }.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    text.chars().take(length).collect()
}

/// `float(value)`, or `None` when it is not a number.
fn to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// `int(value)`, or `None` when it is not a number.
fn to_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|n| n.trunc() as i64)),
        Value::String(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().map(|n| n.trunc() as i64)),
        _ => None,
    }
}

/// Round to one decimal place (`round(value, 1)`).
fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// The track a player reports, reduced to what's shown.
pub fn clean_track(value: &Value) -> Map<String, Value> {
    let mut track = Map::new();
    let Value::Object(map) = value else {
        return track;
    };
    for key in ["title", "artist", "album", "file", "track_id", "cover"] {
        if let Some(raw) = map.get(key)
            && truthy(raw)
        {
            track.insert(key.to_string(), Value::String(clip_text(raw, 300)));
        }
    }
    let duration = map.get("duration").and_then(to_f64).unwrap_or(0.0);
    if duration > 0.0 {
        track.insert("duration".into(), json!(round1(duration)));
    }
    track
}

/// The volume a player reports: `0` (silent) to `1` (full), two decimals;
/// `None` for anything else.
pub fn clean_volume(value: &Value) -> Option<f64> {
    let Value::Number(number) = value else {
        return None;
    };
    let volume = number.as_f64()?;
    if !volume.is_finite() {
        return None;
    }
    Some(((volume.clamp(0.0, 1.0)) * 100.0).round() / 100.0)
}

/// The queue a player reports, `{items, index}`, or `None` when the report has
/// none.
pub fn clean_queue(value: &Value) -> Option<Value> {
    let Value::Object(map) = value else {
        return None;
    };
    let Value::Array(items) = map.get("items")? else {
        return None;
    };
    let mut index = map.get("index").and_then(to_i64).unwrap_or(-1);
    let mut kept: Vec<Value> = Vec::new();
    for (position, raw) in items.iter().enumerate() {
        let track = clean_track(raw);
        if track.contains_key("file") || track.contains_key("track_id") {
            kept.push(Value::Object(track));
        } else if (position as i64) < index {
            index -= 1;
        }
    }
    let length = kept.len() as i64;
    if !(0 <= index && index < length) {
        index = if kept.is_empty() { -1 } else { 0 };
    }
    if kept.len() > MAX_QUEUE {
        let start = (index - QUEUE_HISTORY as i64)
            .max(0)
            .min(length - MAX_QUEUE as i64);
        kept = kept[start as usize..start as usize + MAX_QUEUE].to_vec();
        index -= start;
    }
    Some(json!({ "items": kept, "index": index }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agents_read_like_python() {
        assert_eq!(
            describe_user_agent("Mozilla/5.0 (X11; Linux x86_64) Firefox/128.0"),
            "Firefox on Linux"
        );
        assert_eq!(describe_user_agent(""), "");
        assert_eq!(
            describe_user_agent("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0) Safari/604.1"),
            "Safari on iOS"
        );
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Home   PC \n"), "Home PC");
        assert_eq!(clean_name(""), "");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), NAME_MAX);
    }

    #[test]
    fn tracks_are_reduced() {
        let track = clean_track(&json!({
            "title": "Song",
            "artist": "Band",
            "duration": 12.34,
            "empty": "",
        }));
        assert_eq!(track.get("title"), Some(&json!("Song")));
        assert_eq!(track.get("artist"), Some(&json!("Band")));
        assert_eq!(track.get("duration"), Some(&json!(12.3)));
        assert!(!track.contains_key("empty"));
    }

    #[test]
    fn queues_drop_tracks_without_ids() {
        let queue = clean_queue(&json!({
            "items": [
                { "title": "a", "file": "a.mp3" },
                { "title": "b" },
                { "title": "c", "track_id": "3" },
            ],
            "index": 2,
        }))
        .unwrap();
        let items = queue.get("items").unwrap().as_array().unwrap();
        assert_eq!(items.len(), 2);
        // The dropped entry before the playing one moved the index down.
        assert_eq!(queue.get("index"), Some(&json!(1)));
    }

    #[test]
    fn volume_is_a_fraction() {
        assert_eq!(clean_volume(&json!(0.555)), Some(0.56));
        assert_eq!(clean_volume(&json!(2)), Some(1.0));
        assert_eq!(clean_volume(&json!(-1)), Some(0.0));
        assert_eq!(clean_volume(&json!(true)), None);
        assert_eq!(clean_volume(&json!("loud")), None);
    }
}
