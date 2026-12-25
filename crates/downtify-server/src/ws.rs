//! The live channel's connection hub.
//!
//! `/api/ws` (documented as `API-30`) carries change pushes — library, queue,
//! device pairing, playback state — to every connected client. This keeps the
//! set of connections and lets any part of the server push an event to them.
//! Playback-sync signalling (the received-message half) lives in
//! [`crate::playback_sync`]; the transport and the push shape live here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use downtify_download::pause::QueueStatus;
use downtify_download::progress::{ProgressEvent, ProgressSink};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::downloads_service::JobRegistry;

/// One connected client.
#[derive(Debug)]
pub struct Client {
    /// The browser-chosen id (`?client_id=`); its key in the hub.
    pub client_id: String,
    /// The paired device, when the principal is one (`''` for a browser).
    pub device_id: String,
    /// The signed-in account, or `0` for an anonymous reader.
    pub user_id: i64,
    /// Whether the principal is an admin.
    pub is_admin: bool,
    /// A human label for the connection (browser/OS), for the Activity view.
    pub label: String,
    /// The name the user gave this web player (`''` when none).
    pub name: String,
    /// The queue a broadcast is written to.
    pub tx: mpsc::UnboundedSender<String>,
}

/// An event pushed to the clients, in the wire shape the client expects
/// (`{"topic": ..., "data": ...}`).
#[derive(Debug, Serialize)]
pub struct Event<'a> {
    /// The topic (`library_changed`, `playlists_changed`, …).
    pub topic: &'a str,
    /// The payload; `null` for topics that carry nothing.
    pub data: serde_json::Value,
}

/// The set of live `/api/ws` connections, shared through [`crate::AppState`].
#[derive(Clone, Default)]
pub struct Hub {
    inner: Arc<Mutex<HashMap<String, Client>>>,
}

impl Hub {
    /// An empty hub.
    pub fn new() -> Self {
        Hub::default()
    }

    /// Register a connection, replacing any earlier one with the same id.
    pub fn connect(&self, client: Client) {
        let mut map = self.inner.lock().expect("hub lock");
        map.insert(client.client_id.clone(), client);
    }

    /// Forget a connection.
    pub fn disconnect(&self, client_id: &str) {
        let mut map = self.inner.lock().expect("hub lock");
        map.remove(client_id);
    }

    /// How many connections are live.
    pub fn count(&self) -> usize {
        self.inner.lock().expect("hub lock").len()
    }

    /// Push an event to every connection. Sends to closed channels are dropped
    /// and their client removed.
    pub fn broadcast(&self, topic: &str, data: serde_json::Value) {
        let payload = Event { topic, data };
        let text = match serde_json::to_string(&payload) {
            Ok(text) => text,
            Err(err) => {
                tracing::warn!("ws: could not serialise event {topic}: {err}");
                return;
            }
        };

        let mut map = self.inner.lock().expect("hub lock");
        map.retain(|_, client| client.tx.send(text.clone()).is_ok());
    }

    /// Write one already-shaped message (a `{type: ...}` frame) to a single
    /// connection; whether it was still live.
    pub fn send(&self, client_id: &str, value: &serde_json::Value) -> bool {
        let text = match serde_json::to_string(value) {
            Ok(text) => text,
            Err(_) => return false,
        };
        let map = self.inner.lock().expect("hub lock");
        match map.get(client_id) {
            Some(client) => client.tx.send(text).is_ok(),
            None => false,
        }
    }

    /// Write one already-shaped message to every connection of `user_id`
    /// (`connections.send_user`); sends to closed channels are dropped.
    pub fn send_user(&self, user_id: i64, value: &serde_json::Value) {
        let text = match serde_json::to_string(value) {
            Ok(text) => text,
            Err(_) => return,
        };
        let mut map = self.inner.lock().expect("hub lock");
        map.retain(|_, client| client.user_id != user_id || client.tx.send(text.clone()).is_ok());
    }

    /// Write one already-shaped message to every connection (`connections.
    /// broadcast`). The frame is the flat `{"type": ...}` shape the SPA reads;
    /// sends to closed channels are dropped.
    pub fn send_all(&self, value: &serde_json::Value) {
        let text = match serde_json::to_string(value) {
            Ok(text) => text,
            Err(_) => return,
        };
        let mut map = self.inner.lock().expect("hub lock");
        map.retain(|_, client| client.tx.send(text.clone()).is_ok());
    }

    /// A download-job event: the job's waiters and the admins, nobody else
    /// (`connections.broadcast_job`) — the titles would otherwise tell every
    /// connected client what someone else is downloading. With no waiter
    /// recorded, everyone.
    pub fn broadcast_job(&self, user_ids: &[i64], value: &serde_json::Value) {
        let text = match serde_json::to_string(value) {
            Ok(text) => text,
            Err(_) => return,
        };
        let mut map = self.inner.lock().expect("hub lock");
        if user_ids.is_empty() {
            map.retain(|_, client| client.tx.send(text.clone()).is_ok());
            return;
        }
        map.retain(|_, client| {
            let targeted = client.is_admin || user_ids.contains(&client.user_id);
            !targeted || client.tx.send(text.clone()).is_ok()
        });
    }

    /// The paired device a connection acts as (`''` for a browser).
    pub fn device_of(&self, client_id: &str) -> String {
        self.inner
            .lock()
            .expect("hub lock")
            .get(client_id)
            .map(|client| client.device_id.clone())
            .unwrap_or_default()
    }

    /// The device name: the one its user chose, else the one given when the
    /// socket connected (`label_of`).
    pub fn label_of(&self, client_id: &str) -> String {
        self.inner
            .lock()
            .expect("hub lock")
            .get(client_id)
            .map(|client| {
                if client.name.is_empty() {
                    client.label.clone()
                } else {
                    client.name.clone()
                }
            })
            .unwrap_or_default()
    }

    /// The name the user gave a web player (`''` clears it, `set_name`).
    pub fn set_name(&self, client_id: &str, name: &str) {
        let mut map = self.inner.lock().expect("hub lock");
        if let Some(client) = map.get_mut(client_id) {
            client.name = name.to_string();
        }
    }

    /// Drop every connection of a device (unpairing closes its sockets).
    pub fn close_device(&self, device_id: &str) {
        if device_id.is_empty() {
            return;
        }
        let mut map = self.inner.lock().expect("hub lock");
        map.retain(|_, client| client.device_id != device_id);
    }

    /// Drop every connection of a user (signing out closes its sockets).
    pub fn close_user(&self, user_id: i64) {
        let mut map = self.inner.lock().expect("hub lock");
        map.retain(|_, client| client.user_id != user_id);
    }
}

/// The `queue_reload` frame a queued batch, an import or a queue edit
/// broadcasts once, so a page refetches `GET /api/queue` in a single go. The
/// rows are already in the registry; the client fetches them itself.
pub fn queue_reload_frame() -> serde_json::Value {
    serde_json::json!({ "type": "queue_reload" })
}

/// The `queue_state` frame a pause, a resume or a drained pause broadcasts
/// (`_broadcast_queue_state`): the switch's status, flat, with its `type`.
pub fn queue_state_frame(status: &QueueStatus) -> serde_json::Value {
    serde_json::json!({
        "type": "queue_state",
        "paused": status.paused,
        "focus": status.focus,
        "state": status.state.as_str(),
        "active": status.active,
        "memory": status.memory.as_str(),
    })
}

/// The `playlists_changed` frame a playlist edit or a watch that followed a
/// rename on its source broadcasts, so the Library and Monitor pages refetch
/// their playlists.
pub fn playlists_changed_frame() -> serde_json::Value {
    serde_json::json!({ "type": "playlists_changed" })
}

/// The `library_changed` frame the trash watcher broadcasts once the journal's
/// revision moved (`services/library_events.announce_library_changed`), so an
/// open Library page refetches after a file is trashed, restored or purged.
pub fn library_changed_frame() -> serde_json::Value {
    serde_json::json!({ "type": "library_changed" })
}

/// The download-progress sink the queue reports through: it folds each
/// [`ProgressEvent`] into the shared [`JobRegistry`] (so `GET /api/queue` reads
/// the live rows), turns it into the flat `{song, status, progress, message,
/// provider, filename}` frame the SPA reads (`services/downloads.py`'s progress
/// callback) and hands it to the job's waiters and the admins.
#[derive(Clone)]
pub struct JobProgressSink {
    hub: Hub,
    jobs: Arc<JobRegistry>,
}

impl JobProgressSink {
    /// A sink writing to `hub` and folding rows into `jobs`.
    pub fn new(hub: Hub, jobs: Arc<JobRegistry>) -> Self {
        JobProgressSink { hub, jobs }
    }
}

impl ProgressSink for JobProgressSink {
    fn publish(&self, event: ProgressEvent) {
        self.jobs.apply(&event);
        let frame = serde_json::json!({
            "song": event.song,
            "progress": event.progress,
            "message": event.message,
            "provider": event.provider,
            "status": event.status,
            "filename": event.filename,
        });
        self.hub.broadcast_job(&event.user_ids, &frame);
    }
}
