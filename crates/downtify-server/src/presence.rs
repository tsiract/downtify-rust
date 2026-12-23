//! Which of a user's devices are connected right now, playing or not
//! (`downtify/player/presence.py`).
//!
//! Every web tab (and every app that wants to take part) announces itself on
//! its WebSocket with `{type: 'presence', auto_sync}`: when the socket opens,
//! whenever the switch changes and every [`HEARTBEAT`] seconds. A socket that
//! closes, or stays silent for [`PRESENCE_TIMEOUT`] seconds, is no longer
//! present. Memory only.
//!
//! A present device has the member id `<device_id>:<client_id>` (the same form
//! as the key [`crate::now_playing::NowPlaying`] uses for a player that reports
//! with `player = client_id`), so a device that plays nothing can still be a
//! member of a sync group.
//!
//! One browser is one device: of the sockets that share a `device_id` (or, for
//! a signed-in browser that has none, the `browser` id its tabs share) only one
//! is a candidate for a group: the one that plays, else the one that connected
//! last.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::clock::monotonic;

/// A socket silent for this long (seconds) is no longer present.
pub const PRESENCE_TIMEOUT: f64 = 90.0;
/// How often (seconds) a client repeats its announcement.
pub const HEARTBEAT: f64 = 30.0;
/// Longest id taken from a client.
const ID_MAX: usize = 64;
/// Longest device name kept.
const LABEL_MAX: usize = 120;

/// The id of a present device in a group.
pub fn member_id(device_id: &str, client_id: &str) -> String {
    format!("{device_id}:{}", truncate(client_id, ID_MAX))
}

/// What makes two sockets one device: the paired device, else the browser id
/// its tabs share, else the socket itself.
pub fn device_key(entry: &PresenceEntry) -> String {
    if !entry.device_id.is_empty() {
        format!("d:{}", entry.device_id)
    } else if !entry.browser.is_empty() {
        format!("b:{}", entry.browser)
    } else {
        format!("c:{}", entry.client_id)
    }
}

/// One announced socket.
#[derive(Debug, Clone)]
pub struct PresenceEntry {
    /// `<device_id>:<client_id>` — the id a group member uses.
    pub id: String,
    /// The client id the player reports itself as.
    pub player: String,
    /// The browser-chosen connection id.
    pub client_id: String,
    /// The paired device, when there is one.
    pub device_id: String,
    /// The browser id its tabs share.
    pub browser: String,
    /// The label the sessions show.
    pub label: String,
    /// The account the socket belongs to.
    pub user_id: i64,
    /// Whether the device takes part in groups that form by themselves.
    pub auto_sync: bool,
    /// The device's own volume (0 to 1), when it said.
    pub volume: Option<f64>,
    /// When it was last heard from.
    pub seen: f64,
    /// When it first connected (kept across announcements).
    pub since: f64,
}

/// The user's connected devices. Thread-safe.
#[derive(Debug, Default)]
pub struct Presence {
    timeout: f64,
    entries: Mutex<HashMap<(i64, String), PresenceEntry>>,
}

impl Presence {
    /// An empty registry with the default timeout.
    pub fn new() -> Self {
        Presence {
            timeout: PRESENCE_TIMEOUT,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Note a socket's announcement; whether the set of present devices (or
    /// one's switch or volume) changed.
    pub fn announce(&self, announcement: Announcement<'_>) -> bool {
        let now = monotonic();
        let client_id = truncate(announcement.client_id, ID_MAX);
        let key = (announcement.user_id, client_id.clone());
        let mut entries = self.entries.lock().expect("presence lock");
        let dropped = drop_stale(&mut entries, now, self.timeout);
        let previous = entries.get(&key);
        let label = truncate(announcement.label, LABEL_MAX);
        let browser = truncate(announcement.browser, ID_MAX);
        let same = previous.is_some_and(|entry| {
            entry.device_id == announcement.device_id
                && entry.auto_sync == announcement.auto_sync
                && entry.browser == browser
                && entry.label == label
                && entry.volume == announcement.volume
        });
        let since = match previous {
            Some(entry) if same => entry.since,
            _ => now,
        };
        entries.insert(
            key,
            PresenceEntry {
                id: member_id(announcement.device_id, &client_id),
                player: client_id.clone(),
                client_id,
                device_id: announcement.device_id.to_string(),
                browser,
                label,
                user_id: announcement.user_id,
                auto_sync: announcement.auto_sync,
                volume: announcement.volume,
                seen: now,
                since,
            },
        );
        dropped || !same
    }

    /// A socket closed; whether it was present.
    pub fn drop(&self, user_id: i64, client_id: &str) -> bool {
        let mut entries = self.entries.lock().expect("presence lock");
        entries
            .remove(&(user_id, truncate(client_id, ID_MAX)))
            .is_some()
    }

    /// Forget every socket of an account.
    pub fn forget_user(&self, user_id: i64) {
        let mut entries = self.entries.lock().expect("presence lock");
        entries.retain(|key, _| key.0 != user_id);
    }

    /// Drop the silent ones; whether any went.
    pub fn expire(&self) -> bool {
        let now = monotonic();
        let mut entries = self.entries.lock().expect("presence lock");
        drop_stale(&mut entries, now, self.timeout)
    }

    /// The user's present sockets, the one that connected first first.
    pub fn entries(&self, user_id: i64) -> Vec<PresenceEntry> {
        let now = monotonic();
        let mut entries = self.entries.lock().expect("presence lock");
        drop_stale(&mut entries, now, self.timeout);
        let mut found: Vec<PresenceEntry> = entries
            .iter()
            .filter(|(key, _)| key.0 == user_id)
            .map(|(_, entry)| entry.clone())
            .collect();
        found.sort_by(|a, b| {
            a.since
                .partial_cmp(&b.since)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        found
    }

    /// One present socket by its member id.
    pub fn get(&self, user_id: i64, mid: &str) -> Option<PresenceEntry> {
        self.entries(user_id)
            .into_iter()
            .find(|entry| entry.id == mid)
    }

    /// Whether a member id is present.
    pub fn has(&self, user_id: i64, mid: &str) -> bool {
        self.get(user_id, mid).is_some()
    }

    /// The sockets that may be in a group: those with `auto_sync`, one per
    /// device — the best by `rank` (higher is better: playing), then the one
    /// that connected last. Ordered as they connected.
    pub fn candidates(
        &self,
        user_id: i64,
        rank: impl Fn(&PresenceEntry) -> i64,
    ) -> Vec<PresenceEntry> {
        let mut best: HashMap<String, PresenceEntry> = HashMap::new();
        for entry in self.entries(user_id) {
            if !entry.auto_sync {
                continue;
            }
            let key = device_key(&entry);
            let replace = match best.get(&key) {
                Some(kept) => (rank(&entry), entry.since) > (rank(kept), kept.since),
                None => true,
            };
            if replace {
                best.insert(key, entry);
            }
        }
        let mut found: Vec<PresenceEntry> = best.into_values().collect();
        found.sort_by(|a, b| {
            a.since
                .partial_cmp(&b.since)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        found
    }

    /// What the user's sockets are told: `[{id, player, auto_sync, label}]`,
    /// one per socket, plus `volume` for a device that said it.
    pub fn devices(&self, user_id: i64) -> Vec<Value> {
        self.entries(user_id)
            .into_iter()
            .map(|entry| {
                let mut row = Map::new();
                row.insert("id".into(), json!(entry.id));
                row.insert("player".into(), json!(entry.player));
                row.insert("auto_sync".into(), json!(entry.auto_sync));
                row.insert("label".into(), json!(entry.label));
                if let Some(volume) = entry.volume {
                    row.insert("volume".into(), json!(volume));
                }
                Value::Object(row)
            })
            .collect()
    }
}

/// One socket's announcement (`Presence.announce`).
#[derive(Debug, Clone, Copy)]
pub struct Announcement<'a> {
    /// The account the socket belongs to.
    pub user_id: i64,
    /// The browser-chosen connection id.
    pub client_id: &'a str,
    /// The paired device, when there is one (`''` for a browser).
    pub device_id: &'a str,
    /// Whether it takes part in groups.
    pub auto_sync: bool,
    /// The browser id its tabs share.
    pub browser: &'a str,
    /// The label the sessions show.
    pub label: &'a str,
    /// The device's own volume (0 to 1), when it said.
    pub volume: Option<f64>,
}

/// Drop the silent ones; whether any went.
fn drop_stale(entries: &mut HashMap<(i64, String), PresenceEntry>, now: f64, timeout: f64) -> bool {
    let before = entries.len();
    entries.retain(|_, entry| now - entry.seen <= timeout);
    entries.len() != before
}

/// `text[:length]` by characters.
fn truncate(text: &str, length: usize) -> String {
    text.chars().take(length).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announce<'a>(client_id: &'a str, device_id: &'a str, auto_sync: bool) -> Announcement<'a> {
        Announcement {
            user_id: 1,
            client_id,
            device_id,
            auto_sync,
            browser: "",
            label: "",
            volume: None,
        }
    }

    #[test]
    fn one_device_one_candidate_and_the_playing_one_wins() {
        let presence = Presence::new();
        presence.announce(announce("a", "dev", true));
        presence.announce(announce("b", "dev", true));
        // Both sockets are the same device: one candidate, the later one.
        let cands = presence.candidates(1, |_| 0);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].client_id, "b");
        // The first one plays: it becomes the candidate.
        let cands = presence.candidates(1, |entry| i64::from(entry.client_id == "a"));
        assert_eq!(cands[0].client_id, "a");
    }

    #[test]
    fn dropping_and_forgetting_remove_entries() {
        let presence = Presence::new();
        presence.announce(announce("a", "", true));
        assert!(presence.has(1, ":a"));
        assert!(presence.drop(1, "a"));
        assert!(!presence.has(1, ":a"));
        assert!(!presence.drop(1, "a"));
    }

    #[test]
    fn devices_report_the_wire_shape() {
        let presence = Presence::new();
        let mut announcement = announce("a", "dev", true);
        announcement.browser = "browser-1";
        announcement.label = "Firefox on Linux";
        announcement.volume = Some(0.5);
        presence.announce(announcement);
        let devices = presence.devices(1);
        assert_eq!(devices[0]["id"], json!("dev:a"));
        assert_eq!(devices[0]["label"], json!("Firefox on Linux"));
        assert_eq!(devices[0]["volume"], json!(0.5));
    }
}
