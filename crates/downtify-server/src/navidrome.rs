//! The `navidrome` settings block (`API-16`): its defaults and the effective
//! settings the form is tested and saved with.
//!
//! Ports `_effective_navidrome_settings` from
//! `downtify/integrations/navidrome.py`. The Subsonic client and the playlist
//! sync that module also owns belong to the Navidrome slice.

use serde_json::{Map, Value, json};

use crate::settings_service::{truthy, value_str};

/// The client name Navidrome is told to expect when none is set.
const DEFAULT_CLIENT_NAME: &str = "Downtify";
/// The Subsonic API version assumed when none is set.
const DEFAULT_API_VERSION: &str = "1.16.1";

/// Python `str(value or default)`: the value's string form, or `default` when
/// the value is missing or falsy.
fn text_or(raw: &Map<String, Value>, key: &str, default: &str) -> String {
    match raw.get(key) {
        Some(value) if truthy(value) => value_str(value),
        _ => default.to_string(),
    }
}

/// `int(raw[key] or default)`, clamped to `[low, high]` (`_setting_int`).
fn bounded(raw: &Map<String, Value>, key: &str, default: i64, low: i64, high: i64) -> i64 {
    let value = match raw.get(key) {
        Some(raw_value) if truthy(raw_value) => match raw_value {
            Value::Bool(flag) => i64::from(*flag),
            Value::Number(number) => number
                .as_i64()
                .or_else(|| number.as_f64().map(|float| float.trunc() as i64))
                .unwrap_or(default),
            Value::String(text) => text.trim().parse::<i64>().unwrap_or(default),
            _ => default,
        },
        _ => default,
    };
    value.clamp(low, high)
}

/// A flag that defaults to `false` (`bool(raw.get(key, False))`).
fn flag(raw: &Map<String, Value>, key: &str, default: bool) -> bool {
    raw.get(key).map(truthy).unwrap_or(default)
}

/// The effective Navidrome settings (`_effective_navidrome_settings`).
pub fn effective_settings(settings: &Map<String, Value>) -> Value {
    let raw: Map<String, Value> = match settings.get("navidrome") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let url = text_or(&raw, "url", "")
        .trim()
        .trim_end_matches('/')
        .to_string();
    let client_name = {
        let name = text_or(&raw, "client_name", DEFAULT_CLIENT_NAME);
        let trimmed = name.trim();
        if trimmed.is_empty() {
            DEFAULT_CLIENT_NAME.to_string()
        } else {
            trimmed.to_string()
        }
    };
    let api_version = {
        let version = text_or(&raw, "api_version", DEFAULT_API_VERSION);
        let trimmed = version.trim();
        if trimmed.is_empty() {
            DEFAULT_API_VERSION.to_string()
        } else {
            trimmed.to_string()
        }
    };
    json!({
        "enabled": flag(&raw, "enabled", false),
        "url": url,
        "username": text_or(&raw, "username", "").trim(),
        "password": text_or(&raw, "password", ""),
        "admin_username": text_or(&raw, "admin_username", "").trim(),
        "admin_password": text_or(&raw, "admin_password", ""),
        "public_playlist": flag(&raw, "public_playlist", false),
        "m3u_import": flag(&raw, "m3u_import", false),
        "scan_after_download": flag(&raw, "scan_after_download", true),
        "scan_full": flag(&raw, "scan_full", false),
        "scan_when_idle": flag(&raw, "scan_when_idle", false),
        "scan_wait_seconds": bounded(&raw, "scan_wait_seconds", 120, 10, 600),
        "scan_poll_seconds": bounded(&raw, "scan_poll_seconds", 5, 2, 120),
        "scan_retry_seconds": bounded(&raw, "scan_retry_seconds", 15, 0, 120),
        "client_name": client_name,
        "api_version": api_version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    #[test]
    fn missing_block_yields_the_documented_defaults() {
        let effective = effective_settings(&Map::new());
        assert_eq!(effective.get("enabled"), Some(&json!(false)));
        assert_eq!(effective.get("url"), Some(&json!("")));
        assert_eq!(effective.get("scan_after_download"), Some(&json!(true)));
        assert_eq!(effective.get("scan_wait_seconds"), Some(&json!(120)));
        assert_eq!(effective.get("scan_poll_seconds"), Some(&json!(5)));
        assert_eq!(effective.get("scan_retry_seconds"), Some(&json!(15)));
        assert_eq!(effective.get("client_name"), Some(&json!("Downtify")));
        assert_eq!(effective.get("api_version"), Some(&json!("1.16.1")));
    }

    #[test]
    fn strings_are_trimmed_and_urls_lose_the_trailing_slash() {
        let settings = map(json!({
            "navidrome": {
                "url": " http://host:4533/ ",
                "username": " admin ",
                "password": " secret ",
                "client_name": "  ",
            }
        }));
        let effective = effective_settings(&settings);
        assert_eq!(effective.get("url"), Some(&json!("http://host:4533")));
        assert_eq!(effective.get("username"), Some(&json!("admin")));
        // A password keeps its spaces.
        assert_eq!(effective.get("password"), Some(&json!(" secret ")));
        // A blank client name falls back.
        assert_eq!(effective.get("client_name"), Some(&json!("Downtify")));
    }

    #[test]
    fn scan_numbers_are_bounded() {
        let settings = map(json!({
            "navidrome": {
                "scan_wait_seconds": 9999,
                "scan_poll_seconds": 1,
                "scan_retry_seconds": -5,
            }
        }));
        let effective = effective_settings(&settings);
        assert_eq!(effective.get("scan_wait_seconds"), Some(&json!(600)));
        assert_eq!(effective.get("scan_poll_seconds"), Some(&json!(2)));
        assert_eq!(effective.get("scan_retry_seconds"), Some(&json!(0)));
    }
}
