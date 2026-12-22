//! Shared application state handed to every handler.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use downtify_core::config;
use downtify_core::env::Paths;
use downtify_db::Db;

use crate::auth::AuthStore;
use crate::media::archive::ArchiveStore;
use crate::ws::Hub;

/// The state every route and middleware reads.
#[derive(Clone)]
pub struct AppState {
    /// The running product version (from the generated config).
    pub version: &'static str,
    /// The two volumes plus the SPA bundle location.
    pub paths: Paths,
    /// The persistence handle (embedded SQLite by default, PostgreSQL optional).
    pub db: Db,
    /// The set of live `/api/ws` connections.
    pub hub: Hub,
    /// Served bytes, for the traffic counter.
    pub served_bytes: Arc<AtomicU64>,
    /// Prepared "download as ZIP" selections.
    pub archive: Arc<Mutex<ArchiveStore>>,
    /// The accounts-off flag and the live credentials.
    pub auth: AuthStore,
}

impl AppState {
    /// Build the state from a resolved configuration and persistence handle.
    pub fn new(paths: Paths, db: Db) -> Self {
        AppState {
            version: config::app::VERSION,
            paths,
            db,
            hub: Hub::new(),
            served_bytes: Arc::new(AtomicU64::new(0)),
            archive: Arc::new(Mutex::new(ArchiveStore::new())),
            auth: AuthStore::from_env(),
        }
    }

    /// Record `n` served bytes.
    pub fn add_served_bytes(&self, n: u64) {
        self.served_bytes
            .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// The total bytes served since start.
    pub fn served_bytes(&self) -> u64 {
        self.served_bytes.load(std::sync::atomic::Ordering::Relaxed)
    }
}
