//! The runtime environment surface.
//!
//! Reproduces `downtify/core/paths.py` and `downtify/core/server_port.py`: the
//! two volumes (`/downloads`, `/data`), the yt-dlp work area, the SPA bundle
//! location, and how the listen port is chosen. Only environment variables and
//! the mounted volumes define a deployment; nothing here reads a database.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::config;
use crate::error::{CoreError, Result};

/// Where the server keeps things, resolved from the environment.
#[derive(Debug, Clone)]
pub struct Paths {
    /// The music library root (`DOWNLOAD_DIR`, default `/downloads`).
    pub download_dir: PathBuf,
    /// The state root (`DATABASE_DIR`, default `/data`).
    pub database_dir: PathBuf,
    /// yt-dlp's work area (`YTDLP_DIR`, default `<database_dir>/ytdlp`).
    pub ytdlp_dir: PathBuf,
    /// The compiled SPA bundle (`WEB_GUI_LOCATION`).
    pub web_gui_location: PathBuf,
}

impl Paths {
    /// Read the environment, filling a `.env` next to the process first.
    pub fn from_env() -> Self {
        load_dotenv();

        let download_dir = env_path("DOWNLOAD_DIR", config::storage::DOWNLOAD_DIR);
        let database_dir = env_path("DATABASE_DIR", config::storage::DATA_DIR);
        let ytdlp_dir = env::var("YTDLP_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| database_dir.join(config::storage::YTDLP_DIR));
        let web_gui_location = env::var("WEB_GUI_LOCATION")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(config::storage::SPA_DIR));

        Paths {
            download_dir,
            database_dir,
            ytdlp_dir,
            web_gui_location,
        }
    }

    /// Create `/downloads` and `/data` if missing (startup step 1).
    pub fn ensure_created(&self) -> Result<()> {
        for dir in [&self.download_dir, &self.database_dir] {
            std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
        }
        Ok(())
    }
}

fn env_path(name: &str, default: &str) -> PathBuf {
    env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

/// Fill unset variables from a `.env` file next to the process, ignoring every
/// failure (a missing file is the normal case).
pub fn load_dotenv() {
    let _ = dotenvy::dotenv();
}

/// Which of the ordered sources chose the listen port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortSource {
    /// `--port` on the command line.
    Cli,
    /// The `DOWNTIFY_PORT` / `PORT` variable that chose the port.
    Env(String),
    /// The port saved in `Settings > Server` (`<data>/server.json`).
    Settings,
    /// The built-in default.
    Default,
}

impl PortSource {
    /// The label shown by `Settings > Server` for where the port came from
    /// (the variable's name, exactly as the Python helper reports it).
    pub fn label(&self) -> &str {
        match self {
            PortSource::Cli => "--port",
            PortSource::Env(name) => name,
            PortSource::Settings => "settings",
            PortSource::Default => "default",
        }
    }

    /// What locks the port so `Settings` may not change it (`""` when nothing).
    pub fn locked_by(&self) -> &str {
        match self {
            PortSource::Cli => "--port",
            PortSource::Env(name) => name,
            PortSource::Settings | PortSource::Default => "",
        }
    }
}

/// The accepted port range (`MIN_PORT..=MAX_PORT`); below 1024 needs root.
pub const MIN_PORT: u16 = 1024;
/// Highest accepted port.
pub const MAX_PORT: u16 = 65535;

/// Validate a port the way `Settings` accepts it.
pub fn clean_port(value: impl ToString) -> Result<u16> {
    let raw = value.to_string();
    let port: i64 = raw
        .trim()
        .parse()
        .map_err(|_| CoreError::InvalidPort("The port must be a number".into()))?;
    if (MIN_PORT as i64..=MAX_PORT as i64).contains(&port) {
        Ok(port as u16)
    } else {
        Err(CoreError::InvalidPort(format!(
            "Use a port from {MIN_PORT} to {MAX_PORT}"
        )))
    }
}

fn env_port() -> Option<(u16, String)> {
    for name in ["DOWNTIFY_PORT", "PORT"] {
        if let Ok(raw) = env::var(name) {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && let Ok(port) = trimmed.parse::<u16>()
            {
                return Some((port, name.to_string()));
            }
        }
    }
    None
}

/// `(port, source)` — the port to listen on and what chose it, in the order
/// `--port` → `DOWNTIFY_PORT`/`PORT` → saved setting → default.
pub fn resolve_port(cli_port: Option<u16>, saved_port: Option<u16>) -> (u16, PortSource) {
    if let Some(port) = cli_port {
        return (port, PortSource::Cli);
    }
    if let Some((port, name)) = env_port() {
        return (port, PortSource::Env(name));
    }
    if let Some(port) = saved_port {
        return (port, PortSource::Settings);
    }
    (config::server::DEFAULT_PORT, PortSource::Default)
}

/// Note the port the server listens on, for `healthcheck.sh`.
pub fn write_runtime_port(port: u16, path: &Path) {
    let _ = std::fs::write(path, port.to_string());
}

/// Whether `port` can be listened on at `host` right now (a bind probe, as
/// `Settings > Server` does before saving a new port).
pub fn port_available(host: &str, port: u16) -> bool {
    let host = if host.is_empty() { "0.0.0.0" } else { host };
    let address = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    std::net::TcpListener::bind(address).is_ok()
}

/// Whether the process runs inside a Docker container.
pub fn in_docker() -> bool {
    Path::new("/.dockerenv").exists()
}

/// A restart handler: stops the running server so the CLI can start it again in
/// the same process (Docker's tini and systemd see it carry on).
pub type RestartHandler = Arc<dyn Fn() + Send + Sync>;

static RESTART: OnceLock<Mutex<Option<RestartHandler>>> = OnceLock::new();
static RESTART_WANTED: AtomicBool = AtomicBool::new(false);

fn restart_slot() -> &'static Mutex<Option<RestartHandler>> {
    RESTART.get_or_init(|| Mutex::new(None))
}

/// Set (or clear) what stops the running server for a restart.
pub fn set_restart_handler(handler: Option<RestartHandler>) {
    *restart_slot().lock().expect("restart lock") = handler;
}

/// Whether the running process can restart itself in place.
pub fn can_restart() -> bool {
    restart_slot().lock().expect("restart lock").is_some()
}

/// Ask the running server to stop; `false` when no handler is installed.
pub fn request_restart() -> bool {
    let handler = restart_slot().lock().expect("restart lock").clone();
    match handler {
        Some(handler) => {
            RESTART_WANTED.store(true, Ordering::SeqCst);
            handler();
            true
        }
        None => false,
    }
}

/// Whether a restart has been requested (`downtify/cli.py` starts again then).
pub fn restart_wanted() -> bool {
    RESTART_WANTED.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_port_rejects_out_of_range() {
        assert_eq!(clean_port("8000").unwrap(), 8000);
        assert!(clean_port("80").is_err());
        assert!(clean_port("abc").is_err());
    }

    #[test]
    fn default_port_is_from_config() {
        let (port, source) = resolve_port(None, None);
        assert_eq!(port, config::server::DEFAULT_PORT);
        assert_eq!(source, PortSource::Default);
    }

    #[test]
    fn cli_port_wins() {
        let (port, source) = resolve_port(Some(9000), Some(9100));
        assert_eq!(port, 9000);
        assert_eq!(source, PortSource::Cli);
    }
}
