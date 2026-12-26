//! The `navidrome` settings block (`API-16`): its defaults and the effective
//! settings the form is tested and saved with.
//!
//! Ports `_effective_navidrome_settings` and the Subsonic client from
//! `downtify/integrations/navidrome.py`. The playlist sync that module also
//! owns belongs to a later Navidrome slice.

use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::integration_check::{encode_query, md5_hex, random_salt};
use crate::navidrome_ratings::RatingClient;
use crate::settings_service::{truthy, value_str};

/// The client name Navidrome is told to expect when none is set.
const DEFAULT_CLIENT_NAME: &str = "Downtify";
/// The Subsonic API version assumed when none is set.
const DEFAULT_API_VERSION: &str = "1.16.1";
/// How long one `/rest/` call may take (`timeout`).
const REQUEST_TIMEOUT: u64 = 30;

/// What a transport failure becomes (`_navidrome_message`'s
/// `Could not reach Navidrome`): Python appends the `httpx` error's class name;
/// the Rust client carries the one message it can, without that suffix.
const UNREACHABLE_NAVIDROME: &str = "Could not reach Navidrome";

/// Subsonic error code for a wrong username or password (`SUBSONIC_AUTH_FAILED`).
pub const SUBSONIC_AUTH_FAILED: i64 = 40;

/// What a `200` answer that is not a Subsonic document becomes
/// (`UNREADABLE_NAVIDROME`): a proxy's login page, a body that is not JSON.
///
/// Python raises `ValueError('Invalid Subsonic response')` and the route maps
/// that to this text; the Rust client folds the two into the one message it can
/// carry, so the text is the same one the page shows.
pub const UNREADABLE_NAVIDROME: &str = "Navidrome sent an answer Downtify could not read";

/// A `status: failed` Subsonic reply, with the server's error code.
///
/// Ports `SubsonicError` from `downtify/integrations/navidrome.py`: a
/// `ValueError` subclass whose message comes first and whose `code` defaults to
/// `0`, so callers catch it as a plain error and read the code to tell "wrong
/// password" (`40`) from any other refusal.
///
/// Kept distinct from the streaming API's
/// [`crate::subsonic::protocol::SubsonicError`], which is code-first and
/// renders into the `subsonic-response` envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsonicError {
    /// The message the server returned.
    pub message: String,
    /// The Subsonic error code (`0` when the reply carried none).
    pub code: i64,
}

impl SubsonicError {
    /// An error with the given message and code.
    pub fn new(message: impl Into<String>, code: i64) -> Self {
        SubsonicError {
            message: message.into(),
            code,
        }
    }
}

impl std::fmt::Display for SubsonicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SubsonicError {}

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

/// The Subsonic client (`NavidromeClient`): the `/rest/` calls the rating walk
/// drives.
///
/// Python builds a fresh `httpx` client per request; here one blocking
/// `reqwest` client is built on first use and reused. The walk runs inside
/// `tokio::task::spawn_blocking` (see `maintenance::gate::run` with
/// `on_loop: false`), so the blocking client never runs on the runtime's own
/// threads.
pub struct NavidromeClient {
    base_url: String,
    username: String,
    password: String,
    client_name: String,
    api_version: String,
    http: OnceLock<reqwest::blocking::Client>,
}

impl NavidromeClient {
    /// `NavidromeClient(cfg)`: read the client's settings from an effective
    /// `navidrome` block.
    pub fn new(cfg: &Map<String, Value>) -> Self {
        NavidromeClient {
            base_url: text_or(cfg, "url", "").trim_end_matches('/').to_string(),
            username: text_or(cfg, "username", ""),
            password: text_or(cfg, "password", ""),
            client_name: text_or(cfg, "client_name", DEFAULT_CLIENT_NAME),
            api_version: text_or(cfg, "api_version", DEFAULT_API_VERSION),
            http: OnceLock::new(),
        }
    }

    /// `configured()`: a URL, a username and a password are enough to try.
    pub fn configured(&self) -> bool {
        !self.base_url.is_empty() && !self.username.is_empty() && !self.password.is_empty()
    }

    /// The blocking HTTP client, built on first use.
    fn http(&self) -> &reqwest::blocking::Client {
        self.http.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(REQUEST_TIMEOUT))
                .build()
                .unwrap_or_else(|_| reqwest::blocking::Client::new())
        })
    }

    /// `_auth_query`: the salt/token pair plus the client's identity. The token
    /// is `md5(password + salt)`, the Subsonic token auth.
    fn auth_query(&self, username: &str, password: &str) -> Vec<(String, String)> {
        let salt = random_salt();
        let token = md5_hex(&format!("{password}{salt}"));
        vec![
            ("u".to_string(), username.to_string()),
            ("t".to_string(), token),
            ("s".to_string(), salt),
            ("v".to_string(), self.api_version.clone()),
            ("c".to_string(), self.client_name.clone()),
            ("f".to_string(), "json".to_string()),
        ]
    }

    /// `_request`: one `/rest/<endpoint>` GET, unwrapped to its
    /// `subsonic-response` body.
    ///
    /// A `status: failed` reply becomes a [`SubsonicError`] carrying the server's
    /// own message and code (Python raises the same; a wrong password is code
    /// [`SUBSONIC_AUTH_FAILED`]). A `200` whose body is not a Subsonic document
    /// becomes the [`UNREADABLE_NAVIDROME`] message, matching what the page
    /// shows for Python's `ValueError('Invalid Subsonic response')`.
    fn request(
        &self,
        endpoint: &str,
        extra: &[(&str, String)],
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<Value, SubsonicError> {
        let mut params = self.auth_query(
            username.unwrap_or(&self.username),
            password.unwrap_or(&self.password),
        );
        params.extend(
            extra
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone())),
        );
        let url = format!(
            "{}/rest/{}?{}",
            self.base_url,
            endpoint,
            encode_query(&params)
        );
        let response = self
            .http()
            .get(&url)
            .send()
            .map_err(|_| SubsonicError::new(UNREACHABLE_NAVIDROME, 0))?;
        if !response.status().is_success() {
            // Python's `raise_for_status()`; the route renders it as `HTTP <n>`.
            return Err(SubsonicError::new(
                format!("HTTP {}", response.status().as_u16()),
                0,
            ));
        }
        let data: Value = response
            .json()
            .map_err(|_| SubsonicError::new(UNREADABLE_NAVIDROME, 0))?;
        let body = match data.get("subsonic-response") {
            Some(Value::Object(_)) => data["subsonic-response"].clone(),
            _ => return Err(SubsonicError::new(UNREADABLE_NAVIDROME, 0)),
        };
        if body.get("status").and_then(Value::as_str) == Some("failed") {
            let (message, code) = match body.get("error") {
                Some(Value::Object(map)) => (
                    map.get("message")
                        .map(value_str)
                        .filter(|text| !text.is_empty()),
                    map.get("code").and_then(Value::as_i64).unwrap_or(0),
                ),
                Some(other) if truthy(other) => (Some(value_str(other)), 0),
                _ => (None, 0),
            };
            return Err(SubsonicError::new(
                message.unwrap_or_else(|| "Subsonic request failed".to_string()),
                code,
            ));
        }
        Ok(body)
    }
}

/// `str(row.get(key) or '')`.
fn text_field(row: &Value, key: &str) -> String {
    match row.get(key) {
        Some(value) if truthy(value) => value_str(value),
        _ => String::new(),
    }
}

/// `int(row.get(key) or 0)`.
fn int_field(row: &Value, key: &str) -> i64 {
    match row.get(key) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64))
            .unwrap_or(0),
        Some(Value::Bool(flag)) => i64::from(*flag),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// `_as_list`: Subsonic sends a single entry as an object, not a list.
fn as_list(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.is_object())
            .cloned()
            .collect(),
        Some(Value::Object(_)) => value.cloned().into_iter().collect(),
        _ => Vec::new(),
    }
}

impl RatingClient for NavidromeClient {
    /// `artists()`: every artist (`getArtists`) as `{id, name}`.
    fn artists(&self) -> Result<Vec<Value>, SubsonicError> {
        let body = self.request("getArtists", &[], None, None)?;
        let root = body.get("artists");
        let mut found = Vec::new();
        for index in as_list(root.and_then(|value| value.get("index"))) {
            for artist in as_list(index.get("artist")) {
                found.push(json!({
                    "id": text_field(&artist, "id"),
                    "name": text_field(&artist, "name"),
                }));
            }
        }
        Ok(found)
    }

    /// `artist_albums()`: an artist's albums (`getArtist`) as
    /// `{id, name, song_count}`.
    fn artist_albums(&self, artist_id: &str) -> Result<Vec<Value>, SubsonicError> {
        let body = self.request("getArtist", &[("id", artist_id.to_string())], None, None)?;
        let artist = body.get("artist");
        let mut out = Vec::new();
        for album in as_list(artist.and_then(|value| value.get("album"))) {
            out.push(json!({
                "id": text_field(&album, "id"),
                "name": text_field(&album, "name"),
                "song_count": int_field(&album, "songCount"),
            }));
        }
        Ok(out)
    }

    /// `album()`: an album (`getAlbum`) as `{id, name, artist, songs}`, each
    /// song `{id, title, starred, rating}`.
    fn album(&self, album_id: &str) -> Result<Value, SubsonicError> {
        let body = self.request("getAlbum", &[("id", album_id.to_string())], None, None)?;
        let album = body.get("album").cloned().unwrap_or(Value::Null);
        let mut songs = Vec::new();
        for song in as_list(album.get("song")) {
            songs.push(json!({
                "id": text_field(&song, "id"),
                "title": text_field(&song, "title"),
                "starred": song.get("starred").map(truthy).unwrap_or(false),
                "rating": int_field(&song, "userRating"),
            }));
        }
        let id = match album.get("id") {
            Some(value) if truthy(value) => value_str(value),
            _ => album_id.to_string(),
        };
        Ok(json!({
            "id": id,
            "name": text_field(&album, "name"),
            "artist": text_field(&album, "artist"),
            "songs": songs,
        }))
    }

    /// `set_rating()`: give a song 0-5 stars (`setRating`).
    fn set_rating(&self, song_id: &str, rating: i64) -> Result<(), SubsonicError> {
        let stars = rating.clamp(0, 5);
        self.request(
            "setRating",
            &[("id", song_id.to_string()), ("rating", stars.to_string())],
            None,
            None,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wrap a JSON object as a settings map for the tests.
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
