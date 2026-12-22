//! Resolved server configuration: bind address, port and volumes.

use std::env;
use std::path::Path;

use downtify_core::config;
use downtify_core::env::{Paths, PortSource, resolve_port, write_runtime_port};

/// Everything the server needs to bind and run.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Interface to bind (`0.0.0.0` by default).
    pub host: String,
    /// The resolved listen port.
    pub port: u16,
    /// What chose the port (`--port`, env, settings or default).
    pub port_source: PortSource,
    /// Log verbosity (`DOWNTIFY_LOG_LEVEL`, default `info`).
    pub log_level: String,
    /// The two volumes plus the SPA bundle location.
    pub paths: Paths,
}

impl ServerConfig {
    /// Resolve the configuration from the CLI overrides, the environment and
    /// the saved settings, in the documented order.
    pub fn resolve(cli_port: Option<u16>, cli_host: Option<String>) -> Self {
        downtify_core::env::load_dotenv();

        let paths = Paths::from_env();
        let saved_port = read_saved_port(&paths.database_dir);
        let (port, port_source) = resolve_port(cli_port, saved_port);

        let host = cli_host
            .or_else(|| {
                env::var("DOWNTIFY_HOST")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .unwrap_or_else(|| config::server::DEFAULT_HOST.to_string());

        let log_level = env::var("DOWNTIFY_LOG_LEVEL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "info".to_string());

        ServerConfig {
            host,
            port,
            port_source,
            log_level,
            paths,
        }
    }

    /// The `host:port` string to bind.
    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// Write `/tmp/downtify.port` for the container health probe.
    pub fn publish_port(&self) {
        write_runtime_port(self.port, Path::new(config::server::PORT_FILE));
    }
}

/// The port saved by `Settings > Server` (`<data>/server.json`), if any.
fn read_saved_port(database_dir: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(database_dir.join("server.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    value
        .get("port")?
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
}
