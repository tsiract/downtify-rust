//! The settings Downtify keeps in `<data>/settings.json`.
//!
//! Reproduces the storage half of `downtify/services/settings.py`: one JSON
//! object on disk, read once at startup and written back whole. Callers ask for
//! a key with a default, so a settings file saved by an older version keeps
//! working as newer keys are added. The per-key clamping and the effective
//! provider settings are layered on top of this by the slices that own them.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde_json::{Map, Value};

const FILE_NAME: &str = "settings.json";

/// The persisted settings, shared across the server.
pub struct Settings {
    path: PathBuf,
    data: RwLock<Map<String, Value>>,
}

impl Settings {
    /// Load the settings in `data_dir`, or an empty set when the file is
    /// missing or unreadable.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        Settings {
            path,
            data: RwLock::new(data),
        }
    }

    /// The stored value of `key`, if any.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.data.read().expect("settings lock").get(key).cloned()
    }

    /// `key` as a flag: the stored value is not `false`, or `default` when it
    /// is unset (the `settings.get(key, default) is not False` idiom).
    pub fn flag(&self, key: &str, default: bool) -> bool {
        match self.get(key) {
            Some(value) => value != Value::Bool(false),
            None => default,
        }
    }

    /// `key` is exactly `true` (the `settings.get(key) is True` idiom).
    pub fn is_true(&self, key: &str) -> bool {
        self.get(key) == Some(Value::Bool(true))
    }

    /// Every stored setting.
    pub fn all(&self) -> Map<String, Value> {
        self.data.read().expect("settings lock").clone()
    }

    /// Store `key` = `value` and persist the file.
    pub fn set(&self, key: &str, value: Value) {
        {
            let mut data = self.data.write().expect("settings lock");
            data.insert(key.to_string(), value);
        }
        self.save();
    }

    /// Replace every stored setting with `map` and persist the file (the
    /// multi-key `settings/update` write, where Python rebinds the whole
    /// `state.settings` dict).
    pub fn replace_all(&self, map: Map<String, Value>) {
        {
            let mut data = self.data.write().expect("settings lock");
            *data = map;
        }
        self.save();
    }

    /// Write the settings file (best effort, like the Python `save_settings`).
    pub fn save(&self) {
        let text = {
            let data = self.data.read().expect("settings lock");
            serde_json::to_string_pretty(&Value::Object(data.clone()))
        };
        let Ok(text) = text else { return };
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_read_defaults_and_false() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-settings-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let settings = Settings::load(&dir);
        // Unset: the caller's default wins.
        assert!(settings.flag("subsonic_enabled", true));
        assert!(!settings.flag("library_only", false));
        assert!(!settings.is_true("library_only"));

        settings.set("library_only", Value::Bool(true));
        settings.set("subsonic_enabled", Value::Bool(false));

        // Reloaded, the values round-trip.
        let again = Settings::load(&dir);
        assert!(again.is_true("library_only"));
        assert!(!again.flag("subsonic_enabled", true));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
