//! What each player is playing right now (`downtify/auth/activity.py`).
//!
//! Kept in memory: what each browser tab and app is playing, from the reports
//! players send to `POST /api/activity/playback` while they play. A player
//! that stops reporting drops off after [`NOW_PLAYING_TIMEOUT`] seconds. A
//! player may add its queue to the report; [`NowPlaying::sessions`] hands a
//! user their own players, so another device can continue where one of them is
//! (`GET /api/playback/sessions`).

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::clock::monotonic;

/// A player that hasn't reported for this long isn't playing any more.
pub const NOW_PLAYING_TIMEOUT: f64 = 90.0;

/// One report from a player.
#[derive(Debug, Clone)]
pub struct Report {
    /// The account the player belongs to.
    pub user_id: i64,
    /// The account's username (for the admin Activity view).
    pub username: String,
    /// How `NowPlaying` knows the player: `<device_id>:<player id>`.
    pub player: String,
    /// The label the sessions show ("Firefox on Linux", the app's name, …).
    pub client: String,
    /// `playing`, `paused` or `stopped`.
    pub state: String,
    /// The song, as `clean_track` reduced it.
    pub track: Value,
    /// Where in the song the player is (seconds).
    pub position: f64,
    /// The client's address.
    pub ip: String,
    /// The player's queue, as `clean_queue` reduced it; `None` keeps the last
    /// one it sent.
    pub queue: Option<Value>,
    /// The player's own volume (0 to 1); `None` keeps the last one.
    pub volume: Option<f64>,
}

/// One player's last report.
#[derive(Debug, Clone)]
struct Player {
    user_id: i64,
    username: String,
    client: String,
    ip: String,
    /// `track_id` or `file`: what the player is on now.
    song: String,
    track: Value,
    paused: bool,
    position: f64,
    queue: Option<Value>,
    volume: Option<f64>,
    seen: f64,
    started_at: String,
}

/// The players of every account, from their reports. In memory only.
#[derive(Debug, Default)]
pub struct NowPlaying {
    players: Mutex<HashMap<(i64, String), Player>>,
}

impl NowPlaying {
    /// An empty registry.
    pub fn new() -> Self {
        NowPlaying::default()
    }

    /// Note a player's report; whether it started a new song (the caller logs
    /// that). `state == "stopped"` removes the player.
    pub fn report(&self, report: Report) -> bool {
        let key = (report.user_id, report.player);
        let now = monotonic();
        let mut players = self.players.lock().expect("now_playing lock");
        drop_stale(&mut players, now);
        if report.state == "stopped" {
            players.remove(&key);
            return false;
        }
        let song = report
            .track
            .get("track_id")
            .or_else(|| report.track.get("file"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let previous = players.get(&key);
        let started = previous.is_none_or(|entry| entry.song != song);
        let queue = report
            .queue
            .clone()
            .or_else(|| previous.and_then(|entry| entry.queue.clone()));
        let volume = report
            .volume
            .or_else(|| previous.and_then(|entry| entry.volume));
        let started_at = match previous {
            Some(entry) if !started => entry.started_at.clone(),
            _ => downtify_db::time::now_iso(),
        };
        players.insert(
            key,
            Player {
                user_id: report.user_id,
                username: report.username,
                client: report.client,
                ip: report.ip,
                song,
                track: report.track,
                paused: report.state == "paused",
                position: report.position.max(0.0),
                queue,
                volume,
                seen: now,
                started_at,
            },
        );
        started && report.state == "playing"
    }

    /// Forget every player of an account (it signed out or was deleted).
    pub fn forget_user(&self, user_id: i64) {
        let mut players = self.players.lock().expect("now_playing lock");
        players.retain(|key, _| key.0 != user_id);
    }

    /// Players heard from lately, playing ones first.
    pub fn active(&self) -> Vec<Value> {
        let now = monotonic();
        let mut players = self.players.lock().expect("now_playing lock");
        drop_stale(&mut players, now);
        let mut rows: Vec<&Player> = players.values().collect();
        rows.sort_by(|a, b| {
            (a.paused, a.username.to_lowercase()).cmp(&(b.paused, b.username.to_lowercase()))
        });
        rows.iter()
            .map(|entry| {
                json!({
                    "user_id": entry.user_id,
                    "username": entry.username,
                    "client": entry.client,
                    "ip": entry.ip,
                    "track": entry.track,
                    "paused": entry.paused,
                    "position": round1(entry.position),
                    "started_at": entry.started_at,
                    "seconds_ago": (now - entry.seen) as i64,
                })
            })
            .collect()
    }

    /// `user_id`'s own players heard from lately, latest first, with their
    /// queue.
    pub fn sessions(&self, user_id: i64) -> Vec<Value> {
        let now = monotonic();
        let mut players = self.players.lock().expect("now_playing lock");
        drop_stale(&mut players, now);
        let mut found: Vec<(&(i64, String), &Player)> =
            players.iter().filter(|(key, _)| key.0 == user_id).collect();
        found.sort_by(|a, b| {
            b.1.seen
                .partial_cmp(&a.1.seen)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        found
            .into_iter()
            .map(|(key, entry)| session(&key.1, entry, now))
            .collect()
    }

    /// One of [`NowPlaying::sessions`] (the player known as `key`), or `None`
    /// when `user_id` has no such player.
    pub fn session(&self, user_id: i64, key: &str) -> Option<Value> {
        let now = monotonic();
        let mut players = self.players.lock().expect("now_playing lock");
        drop_stale(&mut players, now);
        players
            .get(&(user_id, key.to_string()))
            .map(|entry| session(key, entry, now))
    }
}

/// Drop the players that have gone silent.
fn drop_stale(players: &mut HashMap<(i64, String), Player>, now: f64) {
    players.retain(|_, entry| now - entry.seen <= NOW_PLAYING_TIMEOUT);
}

/// Where the player should be now, and the shape the sessions API returns.
fn session(key: &str, entry: &Player, now: f64) -> Value {
    let elapsed = now - entry.seen;
    let mut position = entry.position;
    if !entry.paused {
        position += elapsed;
        let duration = entry
            .track
            .get("duration")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if duration > 0.0 {
            position = position.min(duration);
        }
    }
    let queue = match &entry.queue {
        Some(Value::Object(map)) if map.get("items").is_some_and(non_empty) => {
            let mut copy = Map::new();
            copy.insert("items".into(), map["items"].clone());
            if let Some(index) = map.get("index") {
                copy.insert("index".into(), index.clone());
            }
            Some(Value::Object(copy))
        }
        _ => None,
    };
    let mut value = json!({
        "id": key,
        "player": player_of(key),
        "client": entry.client,
        "track": entry.track,
        "paused": entry.paused,
        "position": round1(position),
        "queue": queue,
        "started_at": entry.started_at,
        "seconds_ago": elapsed as i64,
    });
    if let Some(volume) = entry.volume
        && let Some(object) = value.as_object_mut()
    {
        object.insert("volume".into(), json!(volume));
    }
    value
}

/// Whether a JSON array is non-empty (Python truthiness).
fn non_empty(value: &Value) -> bool {
    value.as_array().is_some_and(|items| !items.is_empty())
}

/// `key.split(':', 1)[-1]`: everything after the first colon.
fn player_of(key: &str) -> String {
    match key.split_once(':') {
        Some((_, rest)) => rest.to_string(),
        None => key.to_string(),
    }
}

/// Round to one decimal place (`round(value, 1)`).
fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(user_id: i64, player: &str, state: &str, file: &str) -> Report {
        Report {
            user_id,
            username: "sam".into(),
            player: player.into(),
            client: "Firefox on Linux".into(),
            state: state.into(),
            track: json!({ "title": "Song", "file": file, "duration": 100.0 }),
            position: 1.0,
            ip: "10.0.0.1".into(),
            queue: None,
            volume: None,
        }
    }

    #[test]
    fn a_stopped_report_removes_the_player() {
        let store = NowPlaying::new();
        assert!(store.report(report(1, "d:web", "playing", "a.mp3")));
        assert!(store.session(1, "d:web").is_some());
        store.report(report(1, "d:web", "stopped", "a.mp3"));
        assert!(store.session(1, "d:web").is_none());
    }

    #[test]
    fn a_new_song_that_is_playing_is_reported_as_started() {
        let store = NowPlaying::new();
        assert!(store.report(report(1, "d:web", "playing", "a.mp3")));
        assert!(!store.report(report(1, "d:web", "playing", "a.mp3")));
        assert!(store.report(report(1, "d:web", "playing", "b.mp3")));
        assert!(!store.report(report(1, "d:web", "paused", "c.mp3")));
    }

    #[test]
    fn sessions_keep_one_users_players_and_strip_the_device_prefix() {
        let store = NowPlaying::new();
        store.report(report(1, "d9:web", "playing", "a.mp3"));
        store.report(report(2, "d9:phone", "playing", "a.mp3"));
        let sessions = store.sessions(1);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["player"], json!("web"));
        assert_eq!(sessions[0]["id"], json!("d9:web"));
    }

    #[test]
    fn a_queue_is_kept_until_one_clears_it() {
        let store = NowPlaying::new();
        let mut first = report(1, "d:web", "playing", "a.mp3");
        first.queue = Some(json!({ "items": [{ "file": "a.mp3" }], "index": 0 }));
        store.report(first);
        store.report(report(1, "d:web", "playing", "a.mp3"));
        assert!(store.session(1, "d:web").unwrap()["queue"]["items"].is_array());
        let mut empty = report(1, "d:web", "playing", "a.mp3");
        empty.queue = Some(json!({ "items": [], "index": -1 }));
        store.report(empty);
        assert!(store.session(1, "d:web").unwrap()["queue"].is_null());
    }
}
