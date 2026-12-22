//! The live channel's connection hub.
//!
//! `/api/ws` (documented as `API-30`) carries change pushes — library, queue,
//! device pairing, playback state — to every connected client. This keeps the
//! set of connections and lets any part of the server push an event to them.
//! Playback-sync signalling is a later slice (see
//! `web-frontend/07-client-state-and-api.md`); the transport and the push
//! shape live here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::mpsc;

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
}
