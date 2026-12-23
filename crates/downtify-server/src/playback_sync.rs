//! Synchronized playback over the WebSocket (`downtify/services/playback_sync.py`).
//!
//! The clock the players tune themselves against, the leader's state relayed to
//! the other devices of its group ([`crate::sync`]), and the presence each
//! socket announces, which lets groups form by themselves ([`crate::presence`]).
//!
//! The socket loop only hands each text message to
//! [`PlaybackSync::handle_message`], which never raises: anything malformed, too
//! long or unknown is ignored.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::activity_service::{clean_name, clean_track, clean_volume};
use crate::clock::server_ms;
use crate::now_playing::NowPlaying;
use crate::sync::{Outcome, SyncGroups};
use crate::ws::Hub;

/// Longest message a client may send, in bytes.
pub const MAX_MESSAGE: usize = 8 * 1024;
/// Longest output latency taken as true, in seconds.
pub const MAX_LATENCY: f64 = 5.0;
/// How often (seconds) the leader's queue is read again while it leads.
pub const QUEUE_REFRESH: f64 = 10.0;
/// Songs whose ids were filled in, kept per group (bounded).
const FILLED_MAX: usize = 64;

/// The ids a song was completed to (`_fill_ids`'s `_filled` cache).
type FilledKey = (String, String, String);

/// The synchronized-playback service carried by [`crate::AppState`].
pub struct PlaybackSync {
    now_playing: Arc<NowPlaying>,
    sync: Arc<SyncGroups>,
    hub: Hub,
    /// Songs whose ids were filled in, kept per group (bounded).
    filled: Mutex<HashMap<FilledKey, Map<String, Value>>>,
    /// The pending "look again" timers, one per user (`_later`).
    timers: Mutex<HashMap<i64, tokio::task::JoinHandle<()>>>,
}

impl PlaybackSync {
    /// The service over an account's now-playing registry, its groups and the
    /// connection hub.
    pub fn new(now_playing: Arc<NowPlaying>, sync: Arc<SyncGroups>, hub: Hub) -> Self {
        PlaybackSync {
            now_playing,
            sync,
            hub,
            filled: Mutex::new(HashMap::new()),
            timers: Mutex::new(HashMap::new()),
        }
    }

    /// Act on one text message a socket sent. Never raises.
    pub async fn handle_message(self: &Arc<Self>, client_id: &str, user_id: i64, text: &str) {
        let received = server_ms();
        if text.len() > MAX_MESSAGE {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let Value::Object(message) = value else {
            return;
        };
        match message.get("type").and_then(Value::as_str).unwrap_or("") {
            "clock_ping" => self.clock_ping(client_id, &message, received).await,
            "presence" if user_id != 0 => self.presence(client_id, user_id, &message).await,
            "sync_state" if user_id != 0 => self.sync_state(client_id, user_id, &message).await,
            _ => {}
        }
    }

    /// Answer with the four stamps of an NTP exchange (`_clock_ping`).
    async fn clock_ping(&self, client_id: &str, message: &Map<String, Value>, received: f64) {
        let Some(t0) = message.get("t0").and_then(number) else {
            return;
        };
        self.hub.send(
            client_id,
            &json!({
                "type": "clock_pong",
                "t0": t0,
                "t1": received,
                "t2": server_ms(),
                "server": received,
            }),
        );
    }

    /// Tell the user's sockets how their group stands (`send_group`).
    pub fn send_group(&self, user_id: i64, group: Option<&Value>, handover: Option<&Value>) {
        let mut message = Map::new();
        message.insert("type".into(), json!("playback_sync"));
        message.insert("group".into(), group.cloned().unwrap_or(Value::Null));
        if let Some(handover) = handover {
            message.insert("handover".into(), handover.clone());
        }
        self.hub.send_user(user_id, &Value::Object(message));
    }

    /// Send the frame for *outcome* when the group changed, and keep the new
    /// leader's queue for the next takeover if none is kept (`publish`).
    pub async fn publish(self: &Arc<Self>, user_id: i64, outcome: Outcome) {
        if let Some(retry_in) = outcome.retry_in {
            self.look_again(user_id, retry_in);
        }
        if !outcome.changed {
            return;
        }
        self.send_group(user_id, outcome.group.as_ref(), outcome.handover.as_ref());
        if let Some(group) = &outcome.group {
            let id = group_id(group);
            // A device added meanwhile has heard no state: say where the
            // leader is (its clock stamp keeps the position right).
            if let Some(known) = self.sync.last_state(user_id, id) {
                self.hub.send_user(user_id, &known);
            }
            if self.sync.queue_age(user_id, id) == Some(f64::INFINITY) {
                self.refresh_queue(user_id, group).await;
            }
        }
    }

    /// Check the user's group once more when a leader's grace period is over
    /// (`_look_again`).
    fn look_again(self: &Arc<Self>, user_id: i64, delay: f64) {
        let mut timers = self.timers.lock().expect("playback timers");
        if let Some(previous) = timers.remove(&user_id) {
            previous.abort();
        }
        let me = Arc::clone(self);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs_f64(delay + 0.1)).await;
            me.check_user(user_id).await;
        });
        timers.insert(user_id, handle);
    }

    /// A player of the user reported (`after_report`).
    pub async fn after_report(self: &Arc<Self>, user_id: i64, key: &str, report_state: &str) {
        self.sync.note_report(user_id, key, report_state);
        if report_state == "stopped" {
            self.sync.note_stopped(user_id, key);
        }
        if report_state == "playing" {
            let outcome = self.sync.auto_join(user_id, key);
            self.publish(user_id, outcome).await;
            return;
        }
        self.check_user(user_id).await;
    }

    /// Tell the user's sockets which devices are present (`send_presence`).
    fn send_presence(&self, user_id: i64) {
        self.hub.send_user(
            user_id,
            &json!({
                "type": "presence",
                "devices": self.sync.presence.devices(user_id),
            }),
        );
    }

    /// A socket announces itself (`_presence`).
    async fn presence(
        self: &Arc<Self>,
        client_id: &str,
        user_id: i64,
        message: &Map<String, Value>,
    ) {
        if self.hub.device_of(client_id).is_empty() {
            let name = clean_name(message.get("name").and_then(Value::as_str).unwrap_or(""));
            self.hub.set_name(client_id, &name);
        }
        let browser = message.get("browser").and_then(Value::as_str).unwrap_or("");
        let auto_sync = message.get("auto_sync") != Some(&Value::Bool(false));
        let device_id = self.hub.device_of(client_id);
        let label = self.hub.label_of(client_id);
        let volume = message.get("volume").and_then(clean_volume);
        let (changed, outcome) = self.sync.announce(
            user_id, client_id, &device_id, auto_sync, browser, &label, volume,
        );
        self.publish(user_id, outcome).await;
        if changed {
            self.send_presence(user_id);
        }
    }

    /// A socket closed: its device is no longer present (`socket_closed`).
    pub async fn socket_closed(self: &Arc<Self>, client_id: &str, user_id: i64) {
        if user_id != 0 && self.sync.presence.drop(user_id, client_id) {
            self.send_presence(user_id);
            self.check_user(user_id).await;
        }
    }

    /// Hand a user's group over (or end it) if its leader is gone (`check_user`).
    pub async fn check_user(self: &Arc<Self>, user_id: i64) {
        let outcome = self.sync.check(user_id);
        self.publish(user_id, outcome).await;
    }

    /// Keep the leader's queue, ids completed (`refresh_queue`).
    pub async fn refresh_queue(&self, user_id: i64, group: &Value) {
        let leader = group
            .get("leader")
            .and_then(|leader| leader.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let session = self.now_playing.session(user_id, leader);
        let queue = session
            .as_ref()
            .and_then(|session| session.get("queue"))
            .filter(|queue| truthy(queue))
            .cloned();
        let queue = queue.map(queue_with_both_ids);
        if session.is_some() {
            self.sync.set_queue(user_id, group_id(group), queue);
        }
    }

    /// Read the leader's queue again just before the leader changes by the
    /// user's will (`refresh_leader`).
    pub async fn refresh_leader(self: &Arc<Self>, user_id: i64) {
        let outcome = self.sync.check(user_id);
        self.publish(user_id, outcome.clone()).await;
        if let Some(group) = &outcome.group {
            self.refresh_queue(user_id, group).await;
        }
    }

    /// Relay the leader's state; any other socket's is ignored (`_sync_state`).
    async fn sync_state(
        self: &Arc<Self>,
        client_id: &str,
        user_id: i64,
        message: &Map<String, Value>,
    ) {
        let outcome = self.sync.check(user_id);
        self.publish(user_id, outcome.clone()).await;
        let Some(group) = outcome.group else {
            return;
        };
        let id = group_id(&group).to_string();
        if message.get("group").and_then(Value::as_str) != Some(id.as_str()) {
            return;
        }
        let leader_player = group
            .get("leader")
            .and_then(|leader| leader.get("player"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if client_id != leader_player {
            return;
        }
        let Some(mut frame) = clean_sync_state(message, &id) else {
            return;
        };
        let track = frame
            .get("track")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let has_both =
            track.get("file").is_some_and(truthy) && track.get("track_id").is_some_and(truthy);
        if !has_both {
            let filled = self.fill_ids(&track, &id);
            if let Some(object) = frame.as_object_mut() {
                object.insert("track".into(), Value::Object(filled));
            }
        }
        self.sync.note_state(user_id, &id, frame.clone());
        self.hub.send_user(user_id, &frame);
        if let Some(age) = self.sync.queue_age(user_id, &id)
            && age > QUEUE_REFRESH
        {
            self.refresh_queue(user_id, &group).await;
        }
    }

    /// Complete a song's `file`/`track_id`, once per group (`_fill_ids`).
    fn fill_ids(&self, track: &Map<String, Value>, group_id: &str) -> Map<String, Value> {
        let key = (
            group_id.to_string(),
            text_of(track, "file"),
            text_of(track, "track_id"),
        );
        let mut filled = self.filled.lock().expect("playback filled");
        let found = match filled.get(&key) {
            Some(found) => found.clone(),
            None => {
                let mut session_track = track.clone();
                with_both_ids(&mut session_track);
                let mut found = Map::new();
                for field in ["file", "track_id"] {
                    if let Some(value) = session_track.get(field)
                        && truthy(value)
                    {
                        found.insert(field.to_string(), value.clone());
                    }
                }
                if filled.len() >= FILLED_MAX {
                    filled.clear();
                }
                filled.insert(key, found.clone());
                found
            }
        };
        drop(filled);
        let mut merged = track.clone();
        for (field, value) in found {
            merged.insert(field, value);
        }
        merged
    }
}

/// The `sync_state` frame to relay (known fields only), or `None` when the
/// leader's numbers are unusable (`clean_sync_state`).
pub fn clean_sync_state(message: &Map<String, Value>, group_id: &str) -> Option<Value> {
    let position = message.get("position").and_then(number)?;
    if position < 0.0 {
        return None;
    }
    let at = message.get("at").and_then(number)?;
    let track = clean_track(message.get("track").unwrap_or(&Value::Null));
    if !(track.get("file").is_some_and(truthy) || track.get("track_id").is_some_and(truthy)) {
        return None;
    }
    let index = message.get("index").and_then(number);
    let latency = message.get("latency").and_then(number).unwrap_or(0.0);
    let mut frame = Map::new();
    frame.insert("type".into(), json!("sync_state"));
    frame.insert("group".into(), json!(group_id));
    frame.insert("track".into(), Value::Object(track));
    frame.insert(
        "index".into(),
        match index {
            Some(index) if index >= 0.0 => json!(index.trunc() as i64),
            _ => Value::Null,
        },
    );
    frame.insert("position".into(), json!(position));
    frame.insert("at".into(), json!(at));
    frame.insert(
        "playing".into(),
        json!(message.get("playing") == Some(&Value::Bool(true))),
    );
    frame.insert("latency".into(), json!(latency.clamp(0.0, MAX_LATENCY)));
    if message.get("out") == Some(&Value::Bool(true)) {
        // `at` is the instant the sound leaves the speaker, not the instant
        // the position was decoded.
        frame.insert("out".into(), json!(true));
    }
    Some(Value::Object(frame))
}

/// Fill a song's missing `file`/`track_id` from the library's id map
/// (`playback.with_both_ids`).
///
/// That store (`state.library_sync`) is not carried by this workspace, so this
/// is a documented pass-through: the song is returned as it is, exactly as the
/// Python helper does before `library_sync` is ready.
fn with_both_ids(_track: &mut Map<String, Value>) {}

/// Complete a reported queue's ids (`playback.queue_with_both_ids`); the same
/// documented pass-through as [`with_both_ids`].
fn queue_with_both_ids(queue: Value) -> Value {
    queue
}

/// A finite number, `None` for anything else (`_number`).
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().filter(|number| number.is_finite()),
        _ => None,
    }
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

/// A string field of a JSON object.
fn text_of(object: &Map<String, Value>, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// The id of a public group.
fn group_id(group: &Value) -> &str {
    group.get("id").and_then(Value::as_str).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::now_playing::Report;
    use crate::presence::Announcement;
    use crate::ws::Client;
    use tokio::sync::mpsc;

    fn service() -> Arc<PlaybackSync> {
        let now_playing = Arc::new(NowPlaying::new());
        let sync = Arc::new(SyncGroups::new(Arc::clone(&now_playing)));
        Arc::new(PlaybackSync::new(now_playing, sync, Hub::new()))
    }

    /// Register a client and hand back the channel its frames land on.
    fn connect(
        service: &Arc<PlaybackSync>,
        client_id: &str,
        user_id: i64,
    ) -> mpsc::UnboundedReceiver<String> {
        let (tx, rx) = mpsc::unbounded_channel();
        service.hub.connect(Client {
            client_id: client_id.to_string(),
            device_id: String::new(),
            user_id,
            is_admin: false,
            label: String::new(),
            name: String::new(),
            tx,
        });
        rx
    }

    #[test]
    fn a_frame_needs_a_usable_position_and_a_song() {
        let mut message = Map::new();
        message.insert("position".into(), json!(1.5));
        message.insert("at".into(), json!(1000.0));
        message.insert("track".into(), json!({ "file": "a.mp3" }));
        let frame = clean_sync_state(&message, "g1").expect("frame");
        assert_eq!(frame["group"], json!("g1"));
        assert_eq!(frame["position"], json!(1.5));
        assert_eq!(frame["latency"], json!(0.0));

        // No position: unusable.
        let mut bad = message.clone();
        bad.remove("position");
        assert!(clean_sync_state(&bad, "g1").is_none());
        // A negative position is refused.
        let mut negative = message.clone();
        negative.insert("position".into(), json!(-1.0));
        assert!(clean_sync_state(&negative, "g1").is_none());
        // A song with neither id is refused.
        let mut untracked = message.clone();
        untracked.insert("track".into(), json!({ "title": "x" }));
        assert!(clean_sync_state(&untracked, "g1").is_none());
    }

    #[test]
    fn the_latency_is_clamped_and_the_out_stamp_kept() {
        let mut message = Map::new();
        message.insert("position".into(), json!(0.0));
        message.insert("at".into(), json!(1.0));
        message.insert("track".into(), json!({ "track_id": "t1" }));
        message.insert("latency".into(), json!(99.0));
        message.insert("out".into(), json!(true));
        let frame = clean_sync_state(&message, "g1").unwrap();
        assert_eq!(frame["latency"], json!(MAX_LATENCY));
        assert_eq!(frame["out"], json!(true));
    }

    #[tokio::test]
    async fn a_clock_ping_is_answered_with_the_four_stamps() {
        let service = service();
        let mut rx = connect(&service, "c1", 1);
        service
            .handle_message("c1", 1, r#"{"type":"clock_ping","t0":42.0}"#)
            .await;
        let text = rx.try_recv().expect("a frame");
        let frame: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(frame["type"], json!("clock_pong"));
        assert_eq!(frame["t0"], json!(42.0));
        assert_eq!(frame["t1"], frame["server"]);
    }

    #[tokio::test]
    async fn a_bad_message_is_ignored() {
        let service = service();
        let mut rx = connect(&service, "c1", 1);
        service.handle_message("c1", 1, "not json").await;
        service.handle_message("c1", 1, "[]").await;
        service
            .handle_message("c1", 1, r#"{"type":"nonsense"}"#)
            .await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn presence_announces_the_device() {
        let service = service();
        let mut rx = connect(&service, "c1", 1);
        service
            .handle_message(
                "c1",
                1,
                r#"{"type":"presence","auto_sync":true,"browser":"tab","name":"  My  PC "}"#,
            )
            .await;
        let text = rx.try_recv().expect("a frame");
        let frame: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(frame["type"], json!("presence"));
        assert_eq!(frame["devices"][0]["label"], json!("My PC"));
        assert_eq!(service.hub.label_of("c1"), "My PC");
    }

    #[tokio::test]
    async fn a_closed_socket_is_no_longer_present() {
        let service = service();
        let now_playing = Arc::clone(&service.now_playing);
        now_playing.report(Report {
            user_id: 1,
            username: "sam".into(),
            player: ":c1".into(),
            client: "Web".into(),
            state: "playing".into(),
            track: json!({ "file": "a.mp3" }),
            position: 0.0,
            ip: String::new(),
            queue: None,
            volume: None,
        });
        service.sync.presence.announce(Announcement {
            user_id: 1,
            client_id: "c1",
            device_id: "",
            auto_sync: true,
            browser: "",
            label: "",
            volume: None,
        });
        assert!(service.sync.presence.has(1, ":c1"));
        service.socket_closed("c1", 1).await;
        assert!(!service.sync.presence.has(1, ":c1"));
    }
}
