//! Shared application state handed to every handler.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use downtify_core::config;
use downtify_core::env::Paths;
use downtify_core::settings::Settings;
use downtify_db::Db;
use downtify_db::store::Stores;

use crate::identity::ServerIdentity;
use crate::media::archive::ArchiveStore;
use crate::net;
use crate::pairing::{PairingStore, RateLimiter, TicketStore};
use crate::signing::UrlSigner;
use crate::ws::Hub;

/// The state every route and middleware reads.
#[derive(Clone)]
pub struct AppState {
    /// The running product version (from the generated config).
    pub version: &'static str,
    /// The address the server bound to.
    pub listen_host: String,
    /// The port the server is listening on.
    pub listen_port: u16,
    /// What chose the listen port (`--port`, the variable's name, `settings` or
    /// `default`), for `Settings > Server`.
    pub listen_source: String,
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
    /// Every store over the persistence handle.
    pub stores: Stores,
    /// Whether `DOWNTIFY_DISABLE_AUTH` turned sign-in off.
    pub auth_disabled: bool,
    /// Signs (and verifies) URLs a player can fetch without a header.
    pub signer: Arc<UrlSigner>,
    /// Single-use, short-lived WebSocket tickets.
    pub tickets: Arc<TicketStore>,
    /// Pairing sessions waiting for an app.
    pub pairing: Arc<PairingStore>,
    /// The proxies whose forwarded headers are believed.
    pub trusted_proxies: Vec<net::Network>,
    /// This server's id and name (`<data>/server.json`).
    pub identity: Arc<ServerIdentity>,
    /// The persisted settings (`<data>/settings.json`).
    pub settings: Arc<Settings>,
    /// Failed sign-ins per address.
    pub login_limiter: Arc<RateLimiter>,
    /// Failed pairing attempts per address.
    pub pair_limiter: Arc<RateLimiter>,
}

impl AppState {
    /// Build the state from a resolved configuration and persistence handle.
    pub fn new(paths: Paths, db: Db) -> Self {
        let data_dir = paths.database_dir.clone();
        AppState {
            version: config::app::VERSION,
            listen_host: config::server::DEFAULT_HOST.to_string(),
            listen_port: config::server::DEFAULT_PORT,
            listen_source: "default".to_string(),
            paths,
            db: db.clone(),
            hub: Hub::new(),
            served_bytes: Arc::new(AtomicU64::new(0)),
            archive: Arc::new(Mutex::new(ArchiveStore::new())),
            stores: Stores::new(db),
            auth_disabled: crate::auth::auth_disabled_from_env(),
            signer: Arc::new(UrlSigner::new(&data_dir.join(".auth_secret"))),
            tickets: Arc::new(TicketStore::new()),
            pairing: Arc::new(PairingStore::new()),
            trusted_proxies: net::trusted_proxies_from_env(),
            identity: Arc::new(ServerIdentity::new(&data_dir)),
            settings: Arc::new(Settings::load(&data_dir)),
            login_limiter: Arc::new(RateLimiter::new(10, Duration::from_secs(300))),
            pair_limiter: Arc::new(RateLimiter::new(10, Duration::from_secs(300))),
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
