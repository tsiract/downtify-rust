//! Who this Downtify server is, for the apps that connect to it.
//!
//! Reproduces `downtify/core/server_identity.py`. A client tells servers apart —
//! and recognises one it has paired with before — by a **server id**: a random
//! value made once and kept in `<data>/server.json`, so it survives restarts,
//! upgrades and a changed address. The file also holds the **server name**
//! people see in the app's server list, and the port chosen in
//! `Settings > Server` if any.
//!
//! [`server_info`] is what `GET /api/server/info` returns; that route is public
//! even when sign-in is required, so it says nothing more than an app needs to
//! decide how to talk to the server.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use downtify_db::crypto::{hex, random_bytes};
use serde_json::{Map, Value, json};

/// The version of the `/api/v1` surface mobile clients use; bumped only for a
/// change that would break an app built against the previous one.
pub const API_VERSION: i64 = 1;
/// Longest server name accepted, in characters.
pub const MAX_NAME_LENGTH: usize = 64;

const FILE_NAME: &str = "server.json";

fn clip(value: &str, length: usize) -> String {
    value.chars().take(length).collect()
}

/// The machine's hostname, or `''` when it can't be read.
fn hostname() -> String {
    if let Ok(name) = std::fs::read_to_string("/etc/hostname") {
        let name = name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    if let Ok(name) = std::env::var("HOSTNAME") {
        let name = name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    String::new()
}

fn default_name() -> String {
    let name = hostname();
    let name = if name.is_empty() {
        "Downtify".to_string()
    } else {
        name
    };
    clip(&name, MAX_NAME_LENGTH)
}

/// `value` as a server name: trimmed, one line, at most [`MAX_NAME_LENGTH`]
/// characters (`''` when nothing is left).
pub fn clean_name(value: &str) -> String {
    let joined: String = value.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&joined, MAX_NAME_LENGTH)
}

struct Data {
    server_id: String,
    name: String,
    port: Option<u16>,
}

/// The server's id and name, persisted in `<data>/server.json`.
pub struct ServerIdentity {
    path: PathBuf,
    data: Mutex<Data>,
}

impl ServerIdentity {
    /// Load (and repair) the identity in `data_dir`, creating the file when the
    /// id or name is missing.
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object);

        let mut changed = false;
        let server_id = {
            let stored = parsed
                .as_ref()
                .and_then(|value| value.get("server_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if stored.chars().count() < 16 {
                changed = true;
                hex(&random_bytes(16))
            } else {
                stored.to_string()
            }
        };
        let name = {
            let stored = parsed
                .as_ref()
                .and_then(|value| value.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let cleaned = clean_name(stored);
            if cleaned.is_empty() {
                changed = true;
                default_name()
            } else {
                cleaned
            }
        };
        let port = parsed
            .as_ref()
            .and_then(|value| value.get("port"))
            .and_then(Value::as_u64)
            .filter(|port| *port > 0 && *port <= u16::MAX as u64)
            .map(|port| port as u16);

        let identity = ServerIdentity {
            path,
            data: Mutex::new(Data {
                server_id,
                name,
                port,
            }),
        };
        if changed {
            let _ = identity.write();
        }
        identity
    }

    fn write(&self) -> std::io::Result<()> {
        let text = {
            let data = self.data.lock().expect("identity lock");
            let mut object = Map::new();
            object.insert("server_id".into(), Value::String(data.server_id.clone()));
            object.insert("name".into(), Value::String(data.name.clone()));
            if let Some(port) = data.port {
                object.insert("port".into(), json!(port));
            }
            Value::Object(object).to_string()
        };
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)
    }

    /// The stable server id.
    pub fn server_id(&self) -> String {
        self.data.lock().expect("identity lock").server_id.clone()
    }

    /// The name people see.
    pub fn name(&self) -> String {
        self.data.lock().expect("identity lock").name.clone()
    }

    /// The port chosen in `Settings > Server`, if any.
    pub fn port(&self) -> Option<u16> {
        self.data.lock().expect("identity lock").port
    }

    /// Rename the server; `Err` for an empty name.
    pub fn set_name(&self, value: &str) -> Result<String, String> {
        let name = clean_name(value);
        if name.is_empty() {
            return Err("The server name cannot be empty".into());
        }
        {
            let mut data = self.data.lock().expect("identity lock");
            data.name = name.clone();
        }
        let _ = self.write();
        Ok(name)
    }

    /// Save the port for the next start.
    pub fn set_port(&self, port: u16) {
        {
            let mut data = self.data.lock().expect("identity lock");
            data.port = Some(port);
        }
        let _ = self.write();
    }
}

/// The public description of this server (`GET /api/server/info`).
///
/// `password_sign_in` says an app may sign in with a username and password
/// (`POST /api/auth/token`); `None` derives it from `require_sign_in`, exactly
/// as the Python helper does.
pub fn server_info(
    identity: &ServerIdentity,
    version: &str,
    require_sign_in: bool,
    password_sign_in: Option<bool>,
) -> Value {
    json!({
        "server_id": identity.server_id(),
        "name": identity.name(),
        "product": "Downtify",
        "version": version,
        "api_version": API_VERSION,
        "require_sign_in": require_sign_in,
        "capabilities": {
            // No transcoder in this slice: the app offers original quality only.
            "transcoding": { "available": false, "formats": [], "bitrates": [] },
            "signed_urls": true,
            "pairing": true,
            "password_sign_in": password_sign_in.unwrap_or(require_sign_in),
            "podcasts": true,
            "discover": true,
            "lyrics": true,
            "library_sync": true,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned_and_bounded() {
        assert_eq!(clean_name("  my   server \n"), "my server");
        assert_eq!(clean_name("   "), "");
        assert_eq!(
            clean_name(&"x".repeat(100)).chars().count(),
            MAX_NAME_LENGTH
        );
    }

    #[test]
    fn identity_persists_and_repairs() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-identity-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let identity = ServerIdentity::new(&dir);
        let id = identity.server_id();
        assert!(id.chars().count() >= 16);
        assert!(!identity.name().is_empty());

        // A second load keeps the same id.
        let again = ServerIdentity::new(&dir);
        assert_eq!(again.server_id(), id);

        // Renaming round-trips and an empty name is refused.
        assert_eq!(again.set_name("  Home  ").unwrap(), "Home");
        assert!(again.set_name("   ").is_err());
        assert_eq!(ServerIdentity::new(&dir).name(), "Home");

        // The port round-trips.
        again.set_port(9100);
        assert_eq!(ServerIdentity::new(&dir).port(), Some(9100));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
