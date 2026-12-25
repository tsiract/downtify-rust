//! The settings Downtify keeps in `<data>/settings.json` (`API-16`): their
//! defaults, how each value is clamped or cleaned, and the effective provider
//! settings derived from them.
//!
//! Ports the rule half of `downtify/services/settings.py` - `DEFAULT_SETTINGS`,
//! the `clamp_*` / `clean_*` helpers, `effective_slskd_settings`,
//! `effective_deemix_settings`, `effective_audio_providers`,
//! `validate_integration_settings`, `effective_lyrics_providers`,
//! `_default_musicbrainz_kinds`, `_PREVIOUS_DEFAULTS` and `load_settings`. The
//! storage half (`Settings::load` / `save`) lives in `downtify-core`.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Map, Value, json};

use downtify_download::slots;
use downtify_library::external::{
    effective_external_library, extra_dirs_from_settings, slskd_dir_from_settings,
};
use downtify_library::music_video;
use downtify_sources::audio_formats::normalize_formats;
use downtify_sources::deemix;
use downtify_sources::musicbrainz;
use downtify_sources::quality_ladder::{default_ladder, effective_ladder};
use downtify_sources::slskd::normalize_slskd_quality;
use downtify_sources::slskd_outage;
use downtify_sources::ytmusic_artists::DEFAULT_COVER_RESOLUTION;
use downtify_tagging::cover::PREFERENCE_HIGHEST;
use downtify_tagging::lyrics;

use crate::downloader::AUDIO_PROVIDERS;
use crate::stream::MAX_TRACK_DURATION_SECONDS;

/// Lowest "Parallel downloads" (`MIN_PARALLEL_DOWNLOADS`).
pub const MIN_PARALLEL_DOWNLOADS: i64 = 1;
/// Lowest inter-download delay (`MIN_DOWNLOAD_DELAY_SECONDS`).
pub const MIN_DOWNLOAD_DELAY_SECONDS: f64 = 0.0;
/// Upper bound of the inter-download delay (`MAX_DOWNLOAD_DELAY_SECONDS`).
pub const MAX_DOWNLOAD_DELAY_SECONDS: f64 = 300.0;
/// `0` takes every track (`MIN_TRACK_DURATION_SETTING_SECONDS`).
pub const MIN_TRACK_DURATION_SETTING_SECONDS: i64 = 0;
/// Upper bound of the longest track taken (`MAX_TRACK_DURATION_SETTING_SECONDS`).
pub const MAX_TRACK_DURATION_SETTING_SECONDS: i64 = 6 * 3600;
/// Lowest "Cover size" (`MIN_COVER_RESOLUTION`).
pub const MIN_COVER_RESOLUTION: i64 = 300;
/// Upper bound of "Cover size" (`MAX_COVER_RESOLUTION`).
pub const MAX_COVER_RESOLUTION: i64 = 3000;
/// Upper bound of "Minimum cover size" (`MAX_COVER_MIN_RESOLUTION`).
pub const MAX_COVER_MIN_RESOLUTION: i64 = 3000;

/// Settings stored as nested objects: a saved value is merged over the default
/// key by key, so a `settings.json` from an older version keeps every newer
/// option (`_NESTED_SETTINGS`).
pub const NESTED_SETTINGS: [&str; 6] = [
    "deemix",
    "slskd",
    "navidrome",
    "navidrome_ratings",
    "library_upgrade",
    "external_library",
];

/// Defaults that changed for new installs. A settings file saved before,
/// without the key, keeps the old default (`_PREVIOUS_DEFAULTS`).
pub fn previous_defaults() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("organize_by_artist".into(), Value::Bool(false));
    map.insert("organize_by_album".into(), Value::Bool(false));
    map.insert("download_cover_art_playlists".into(), Value::Bool(false));
    map.insert("download_cover_art_artist".into(), Value::Bool(false));
    map
}

/// The `slskd` defaults (`DEFAULT_SETTINGS['slskd']`).
fn default_slskd() -> Value {
    json!({
        "enabled": false,
        "base_url": "",
        "api_key": "",
        "download_dir": "/downloads",
        "source_dir": "/slskd",
        "leave_in_place": true,
        "keep_file_cover": false,
        "timeout_seconds": 20,
        "search_retries": 5,
        "search_poll_seconds": 15,
        "download_attempts": 5,
        "outage_pause_after": slskd_outage::DEFAULT_PAUSE_AFTER,
        "poll_interval_seconds": 5,
        "poll_max_attempts": 60,
        "download_timeout_seconds": 600,
        "queued_timeout_seconds": 180,
        "duration_tolerance_seconds": 10,
        "duration_tolerance_percent": 15,
        "mix_duration_tolerance_percent": 50,
        "extensions": ["mp3", "flac"],
        "strict_format_priority": false,
        "extensions_whitelist": false,
        "min_bitrate": 256,
        "advanced": false,
        "unknown_bitrate": "auto",
        "format_min_bitrate": {},
        "max_bitrate": 0,
        "prefer_bitrate": false,
        "ladder": serde_json::to_value(default_ladder()).expect("ladder serializes"),
    })
}

/// The `navidrome` defaults (`DEFAULT_SETTINGS['navidrome']`).
fn default_navidrome() -> Value {
    json!({
        "enabled": false,
        "url": "",
        "username": "",
        "password": "",
        "admin_username": "",
        "admin_password": "",
        "public_playlist": false,
        "m3u_import": false,
        "scan_after_download": true,
        "scan_full": false,
        "scan_when_idle": false,
        "scan_wait_seconds": 120,
        "scan_poll_seconds": 5,
        "scan_retry_seconds": 15,
        "client_name": "Downtify",
        "api_version": "1.16.1",
    })
}

/// The `navidrome_ratings` defaults (`navidrome_ratings.DEFAULTS`).
fn default_navidrome_ratings() -> Value {
    json!({
        "repeat": "off",
        "skip_rated": true,
        "skip_starred": false,
        "grading": "absolute",
    })
}

/// `DEFAULT_SETTINGS`: every setting and its default.
pub fn default_settings() -> Map<String, Value> {
    let value = json!({
        "library_only": false,
        "audio_providers": ["youtube-music"],
        "deemix": deemix::default_settings(),
        "lyrics_providers": lyrics::PROVIDER_ORDER,
        "download_lyrics": true,
        "lyrics_synced_only": false,
        "lyrics_lrc_beside": true,
        "lyrics_lrc_dir": lyrics::DEFAULT_LYRICS_LRC_DIR,
        "format": "mp3",
        "bitrate": "320",
        "avoid_formats": [],
        "verify_downloaded_audio": true,
        "keep_youtube_original": false,
        "output": "{artists} - {title}.{output-ext}",
        "generate_m3u": true,
        "download_music_videos": false,
        "music_video_name": music_video::DEFAULT_NAME,
        "music_video_format": music_video::DEFAULT_FORMAT,
        "music_video_quality": music_video::DEFAULT_QUALITY,
        "music_video_lyric_videos": false,
        "music_video_artists": [],
        "music_video_shared": music_video::DEFAULT_SHARED,
        "download_cover_art_playlists": true,
        "download_cover_art_artist": true,
        "download_cover_art_artist_banner": false,
        "artist_watch_deezer": true,
        "artist_watch_musicbrainz": true,
        "artist_watch_musicbrainz_kinds": ["mixtape", "soundtrack"],
        "artist_watch_complete_albums": false,
        "max_parallel_downloads": 3,
        "maintenance_download_slots": 0,
        "min_free_space_gb": 5,
        "memory_budget_gb": 0,
        "download_delay_seconds": 0,
        "download_retry_budget_minutes": 0,
        "max_track_duration_seconds": MAX_TRACK_DURATION_SECONDS as i64,
        "external_sync_delay_seconds": 0,
        "cover_resolution": DEFAULT_COVER_RESOLUTION,
        "cover_min_resolution": 0,
        "backup_interval_hours": 0,
        "cover_largest": false,
        "write_isrc": true,
        "write_replaygain": false,
        "acoustid_enabled": false,
        "aurral_enabled": false,
        "subsonic_enabled": true,
        "subsonic_online_search": true,
        "download_cover_art": true,
        "overwrite_existing_files": true,
        "overwrite_keep_better": false,
        "organize_by_artist": true,
        "organize_by_album": true,
        "match_folder_case": true,
        "search_albums": true,
        "mini_player_enabled": true,
        "ui_language": "",
        "slskd": default_slskd(),
        "sync_navidrome": true,
        "allow_playlist_sharing": true,
        "per_user_library": false,
        "user_folders": false,
        "discover_navidrome_plays": false,
        "navidrome": default_navidrome(),
        "navidrome_ratings": default_navidrome_ratings(),
        "external_library": { "folders": [] },
        "cache_cover_art": false,
        "library_upgrade": {
            "artwork_min_px": 1200,
            "artwork_source": PREFERENCE_HIGHEST,
            "recheck_days": 30,
        },
    });
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// `str(value)` for the JSON shapes Python accepts.
pub(crate) fn value_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Null => "None".to_string(),
        _ => value.to_string(),
    }
}

/// `map.get(key)`, or `null` when absent (Python `settings.get(key)`).
fn value_at(map: &Map<String, Value>, key: &str) -> Value {
    map.get(key).cloned().unwrap_or(Value::Null)
}

/// Python truthiness: `false`, `0`, `""`, `[]`, `{}` and `null` are falsy.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|number| number != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `int(value)`: a number (truncated), or a trimmed integer string.
fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `float(value)`: a number, or a trimmed numeric string.
fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// `_setting_int`: `data[key] or default`, as a whole number clamped to
/// `[minimum, maximum]`.
fn setting_int(
    data: &Map<String, Value>,
    key: &str,
    default: i64,
    minimum: i64,
    maximum: i64,
) -> i64 {
    let value = match data.get(key) {
        Some(raw) if truthy(raw) => py_int(raw).unwrap_or(default),
        _ => default,
    };
    value.clamp(minimum, maximum)
}

/// Coerce and clamp a requested parallel-download count (`clamp_parallel_downloads`).
pub fn clamp_parallel_downloads(value: &Value) -> i64 {
    slots::clamp_parallel_downloads(value) as i64
}

/// Coerce and clamp the inter-download delay, in seconds (`clamp_download_delay`).
pub fn clamp_download_delay(value: &Value) -> f64 {
    py_float(value)
        .unwrap_or(0.0)
        .clamp(MIN_DOWNLOAD_DELAY_SECONDS, MAX_DOWNLOAD_DELAY_SECONDS)
}

/// Coerce and clamp the longest track taken, in seconds (`clamp_track_duration`).
pub fn clamp_track_duration(value: &Value) -> i64 {
    let seconds = match py_int(value) {
        Some(seconds) => seconds,
        None => MAX_TRACK_DURATION_SECONDS as i64,
    };
    if seconds <= 0 {
        return MIN_TRACK_DURATION_SETTING_SECONDS;
    }
    seconds.clamp(60, MAX_TRACK_DURATION_SETTING_SECONDS)
}

/// Coerce and clamp a retry budget, in minutes (`clamp_retry_budget`).
pub fn clamp_retry_budget(value: &Value) -> i64 {
    py_int(value).map(|value| value.clamp(0, 1440)).unwrap_or(0)
}

/// Coerce and clamp the cover art target size, in pixels (`clamp_cover_resolution`).
pub fn clamp_cover_resolution(value: &Value) -> i64 {
    py_int(value)
        .unwrap_or(DEFAULT_COVER_RESOLUTION)
        .clamp(MIN_COVER_RESOLUTION, MAX_COVER_RESOLUTION)
}

/// Coerce and clamp the minimum cover size, in pixels (`clamp_cover_min_resolution`).
pub fn clamp_cover_min_resolution(value: &Value) -> i64 {
    match py_int(value) {
        Some(px) => px.clamp(0, MAX_COVER_MIN_RESOLUTION),
        None => 0,
    }
}

/// Whether `code` is a web-UI language code (`[a-z]{2}(-[A-Z]{2})?`).
fn is_ui_language(code: &str) -> bool {
    let bytes = code.as_bytes();
    let lower = |byte: u8| byte.is_ascii_lowercase();
    let upper = |byte: u8| byte.is_ascii_uppercase();
    match bytes.len() {
        2 => lower(bytes[0]) && lower(bytes[1]),
        5 => {
            bytes[2] == b'-'
                && lower(bytes[0])
                && lower(bytes[1])
                && upper(bytes[3])
                && upper(bytes[4])
        }
        _ => false,
    }
}

/// A web-UI language code, else `''` (`clean_ui_language`).
pub fn clean_ui_language(value: &Value) -> String {
    let code = match value {
        Value::String(text) => text.trim(),
        _ => return String::new(),
    };
    if is_ui_language(code) {
        code.to_string()
    } else {
        String::new()
    }
}

/// The extensions slskd files may come in (`_slskd_extensions`).
fn slskd_extensions(raw: &Map<String, Value>) -> Vec<String> {
    let values: Vec<Value> = match raw.get("extensions") {
        Some(Value::String(text)) => text
            .split(',')
            .map(|part| Value::String(part.to_string()))
            .collect(),
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    let mut extensions: Vec<String> = Vec::new();
    for value in values {
        let text = value_str(&value);
        if text.trim().is_empty() {
            continue;
        }
        extensions.push(
            text.trim()
                .to_lowercase()
                .trim_start_matches('.')
                .to_string(),
        );
    }
    if extensions.is_empty() {
        vec!["mp3".to_string(), "flac".to_string()]
    } else {
        extensions
    }
}

/// Normalized slskd settings, URLs trimmed and numbers clamped
/// (`effective_slskd_settings`).
pub fn effective_slskd_settings(settings: &Map<String, Value>) -> Value {
    let raw: Map<String, Value> = match settings.get("slskd") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let download_dir = match raw.get("download_dir") {
        Some(value) if truthy(value) => value_str(value).trim().to_string(),
        _ => "/downloads".to_string(),
    };
    let leave_in_place = match raw.get("leave_in_place") {
        None | Some(Value::Null) => true,
        Some(value) => truthy(value),
    };
    let source_dir = {
        let text = match raw.get("source_dir") {
            Some(value) if truthy(value) => value_str(value).trim().to_string(),
            _ => String::new(),
        };
        if text.is_empty() {
            if leave_in_place {
                "/slskd".to_string()
            } else {
                download_dir.clone()
            }
        } else {
            text
        }
    };
    let min_bitrate = raw
        .get("min_bitrate")
        .and_then(py_int)
        .unwrap_or(256)
        .clamp(0, 10000);
    let bounded =
        |key: &str, default: i64, low: i64, high: i64| setting_int(&raw, key, default, low, high);

    let mut result = Map::new();
    result.insert(
        "enabled".into(),
        Value::Bool(raw.get("enabled").is_some_and(truthy)),
    );
    result.insert(
        "base_url".into(),
        Value::String({
            let text = match raw.get("base_url") {
                Some(value) if truthy(value) => value_str(value),
                _ => String::new(),
            };
            text.trim().trim_end_matches('/').to_string()
        }),
    );
    result.insert(
        "api_key".into(),
        Value::String({
            let text = match raw.get("api_key") {
                Some(value) if truthy(value) => value_str(value),
                _ => String::new(),
            };
            text.trim().to_string()
        }),
    );
    result.insert("download_dir".into(), Value::String(download_dir));
    result.insert("source_dir".into(), Value::String(source_dir));
    result.insert("leave_in_place".into(), Value::Bool(leave_in_place));
    result.insert(
        "keep_file_cover".into(),
        Value::Bool(raw.get("keep_file_cover").is_some_and(truthy)),
    );
    result.insert("extensions".into(), json!(slskd_extensions(&raw)));
    result.insert(
        "timeout_seconds".into(),
        json!(bounded("timeout_seconds", 20, 5, 120)),
    );
    result.insert(
        "search_retries".into(),
        json!(bounded("search_retries", 5, 1, 20)),
    );
    result.insert(
        "search_poll_seconds".into(),
        json!(bounded("search_poll_seconds", 15, 3, 60)),
    );
    result.insert(
        "download_attempts".into(),
        json!(bounded("download_attempts", 5, 1, 10)),
    );
    result.insert(
        "outage_pause_after".into(),
        json!(slskd_outage::pause_after(&Value::Object(raw.clone()))),
    );
    result.insert(
        "poll_interval_seconds".into(),
        json!(bounded("poll_interval_seconds", 5, 1, 30)),
    );
    result.insert(
        "poll_max_attempts".into(),
        json!(bounded("poll_max_attempts", 60, 1, 300)),
    );
    result.insert(
        "download_timeout_seconds".into(),
        json!(bounded("download_timeout_seconds", 600, 30, 3600)),
    );
    result.insert(
        "queued_timeout_seconds".into(),
        json!(bounded("queued_timeout_seconds", 180, 15, 3600)),
    );
    result.insert(
        "duration_tolerance_seconds".into(),
        json!(bounded("duration_tolerance_seconds", 10, 1, 120)),
    );
    result.insert(
        "duration_tolerance_percent".into(),
        json!(bounded("duration_tolerance_percent", 15, 1, 100)),
    );
    result.insert(
        "mix_duration_tolerance_percent".into(),
        json!(bounded("mix_duration_tolerance_percent", 50, 1, 200)),
    );
    result.insert(
        "strict_format_priority".into(),
        Value::Bool(raw.get("strict_format_priority").is_some_and(truthy)),
    );
    result.insert(
        "extensions_whitelist".into(),
        Value::Bool(raw.get("extensions_whitelist").is_some_and(truthy)),
    );
    result.insert("min_bitrate".into(), json!(min_bitrate));
    if let Value::Object(quality) = normalize_slskd_quality(&Value::Object(raw.clone())) {
        for (key, value) in quality {
            result.insert(key, value);
        }
    }
    result.insert(
        "ladder".into(),
        serde_json::to_value(effective_ladder(&Value::Object(raw.clone()))).unwrap_or(Value::Null),
    );
    result.insert(
        "max_parallel_downloads".into(),
        json!(setting_int(settings, "max_parallel_downloads", 3, 1, 8)),
    );
    result.insert(
        "maintenance_download_slots".into(),
        json!(setting_int(settings, "maintenance_download_slots", 0, 0, 8)),
    );
    let exclude: Vec<String> = vec![match settings.get("format") {
        Some(value) if truthy(value) => value_str(value),
        _ => "mp3".to_string(),
    }];
    result.insert(
        "avoid_formats".into(),
        json!(normalize_formats(
            settings.get("avoid_formats").unwrap_or(&Value::Null),
            &exclude
        )),
    );
    Value::Object(result)
}

/// The effective Deemix settings (`effective_deemix_settings`).
pub fn effective_deemix_settings(settings: &Map<String, Value>) -> Value {
    deemix::normalize_settings(settings.get("deemix").unwrap_or(&Value::Null))
}

/// Enabled audio providers, in the configured order (`effective_audio_providers`).
pub fn effective_audio_providers(settings: &Map<String, Value>) -> Vec<String> {
    let slskd_enabled = effective_slskd_settings(settings)
        .get("enabled")
        .is_some_and(truthy);
    let deemix_enabled = effective_deemix_settings(settings)
        .get("enabled")
        .is_some_and(truthy);
    let mut providers: Vec<String> = Vec::new();
    if let Some(Value::Array(items)) = settings.get("audio_providers") {
        for raw in items {
            let name = value_str(raw).trim().to_string();
            if name == "slskd" && !slskd_enabled {
                continue;
            }
            if name == "deemix" && !deemix_enabled {
                continue;
            }
            if AUDIO_PROVIDERS.contains(&name.as_str()) && !providers.contains(&name) {
                providers.push(name);
            }
        }
    }
    if providers.is_empty() {
        vec!["youtube-music".to_string()]
    } else {
        providers
    }
}

/// Reject enabling slskd/Navidrome without the fields they need
/// (`validate_integration_settings`).
pub fn validate_integration_settings(slskd: &Value, navidrome: &Value) -> Result<(), String> {
    if slskd.get("enabled").is_some_and(truthy) {
        if !slskd.get("base_url").is_some_and(truthy) {
            return Err("slskd base URL is required when enabled".to_string());
        }
        if !slskd.get("api_key").is_some_and(truthy) {
            return Err("slskd API key is required when enabled".to_string());
        }
    }
    if navidrome.get("enabled").is_some_and(truthy) {
        for (key, label) in [
            ("url", "URL"),
            ("username", "username"),
            ("password", "password"),
        ] {
            if !navidrome.get(key).is_some_and(truthy) {
                return Err(format!("Navidrome {label} is required when enabled"));
            }
        }
    }
    Ok(())
}

/// The lyrics providers to try, in order (`effective_lyrics_providers`).
pub fn effective_lyrics_providers(settings: &Map<String, Value>) -> Vec<String> {
    let download_lyrics = settings.get("download_lyrics").map(truthy).unwrap_or(true);
    let raw: Vec<String> = match settings.get("lyrics_providers") {
        Some(Value::Array(items)) => items.iter().map(value_str).collect(),
        _ => Vec::new(),
    };
    lyrics::providers_from_settings(download_lyrics, &raw)
}

/// The `artist_watch_musicbrainz_kinds` setting from a save: the
/// `musicbrainz.KINDS` names in `value`, in their order (unknown ones dropped);
/// the `saved` list when `value` isn't a list (`_default_musicbrainz_kinds`).
pub fn default_musicbrainz_kinds(value: &Value, saved: Option<&Value>) -> Vec<String> {
    let list: Vec<Value> = match value {
        Value::Array(items) => items.clone(),
        _ => match saved {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        },
    };
    let names: HashSet<String> = list.iter().map(value_str).collect();
    musicbrainz::KINDS
        .iter()
        .map(|(name, _)| (*name).to_string())
        .filter(|name| names.contains(name))
        .collect()
}

/// The effective external-library block (`effective_external_library`), as the
/// stored dict shape: `folders` and, when it is one of them, `primary_folder`.
pub fn external_library_value(settings: &Map<String, Value>) -> Value {
    let effective = effective_external_library(settings);
    let mut map = Map::new();
    map.insert("folders".into(), json!(effective.folders));
    if let Some(primary) = effective.primary_folder {
        map.insert("primary_folder".into(), Value::String(primary));
    }
    Value::Object(map)
}

/// The music folders the lyrics location is validated against: reset
/// `lyrics_lrc_beside` and `lyrics_lrc_dir` so a moved download folder is
/// followed (`normalize_lyrics_location`).
fn normalize_lyrics_location(settings: &mut Map<String, Value>, download_dir: &Path) {
    let slskd_dir = slskd_dir_from_settings(settings);
    let extra = extra_dirs_from_settings(settings, download_dir, slskd_dir.as_deref());
    settings.insert(
        "lyrics_lrc_beside".into(),
        Value::Bool(lyrics::coerce_bool(settings.get("lyrics_lrc_beside"), true)),
    );
    let raw = match settings.get("lyrics_lrc_dir") {
        Some(value) => value_str(value),
        None => String::new(),
    };
    let cleaned = lyrics::sanitize_lyrics_lrc_dir(&raw, download_dir, slskd_dir.as_deref(), &extra);
    settings.insert("lyrics_lrc_dir".into(), Value::String(cleaned));
}

/// Merge `saved` over `DEFAULT_SETTINGS` and the previous defaults, clamp the
/// bounded values, and derive the effective blocks (`load_settings`).
pub fn merge_settings(saved: &Map<String, Value>, download_dir: &Path) -> Map<String, Value> {
    let defaults = default_settings();
    let mut merged = defaults.clone();
    for (key, value) in previous_defaults() {
        merged.insert(key, value);
    }
    for (key, value) in saved {
        if !defaults.contains_key(key) {
            continue;
        }
        if NESTED_SETTINGS.contains(&key.as_str())
            && let (Some(Value::Object(base)), Value::Object(over)) = (defaults.get(key), value)
        {
            let mut block = base.clone();
            for (k, v) in over {
                block.insert(k.clone(), v.clone());
            }
            merged.insert(key.clone(), Value::Object(block));
            continue;
        }
        merged.insert(key.clone(), value.clone());
    }
    let parallel = clamp_parallel_downloads(&value_at(&merged, "max_parallel_downloads"));
    let maintenance = slots::clamp_maintenance_slots(
        setting_int(&merged, "maintenance_download_slots", 0, 0, i64::MAX).max(0) as usize,
    ) as i64;
    let delay = clamp_download_delay(&value_at(&merged, "download_delay_seconds"));
    let track = clamp_track_duration(&value_at(&merged, "max_track_duration_seconds"));
    let sync_delay = clamp_download_delay(&value_at(&merged, "external_sync_delay_seconds"));
    let cover_resolution = clamp_cover_resolution(&value_at(&merged, "cover_resolution"));
    let library_only = merged.get("library_only") == Some(&Value::Bool(true));
    let language = clean_ui_language(&value_at(&merged, "ui_language"));
    merged.insert("max_parallel_downloads".into(), json!(parallel));
    merged.insert("maintenance_download_slots".into(), json!(maintenance));
    merged.insert("download_delay_seconds".into(), json!(delay));
    merged.insert("max_track_duration_seconds".into(), json!(track));
    merged.insert("external_sync_delay_seconds".into(), json!(sync_delay));
    merged.insert("cover_resolution".into(), json!(cover_resolution));
    // From the saved block alone: the defaults merged in above carry the old
    // quality keys and would look like settings to migrate.
    let saved_slskd = match saved.get("slskd") {
        Some(value @ Value::Object(_)) => value.clone(),
        _ => Value::Object(Map::new()),
    };
    let ladder = serde_json::to_value(effective_ladder(&saved_slskd)).unwrap_or(Value::Null);
    let mut slskd = match merged.get("slskd") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    slskd.insert("ladder".into(), ladder);
    merged.insert("slskd".into(), Value::Object(slskd));
    merged.insert("library_only".into(), Value::Bool(library_only));
    merged.insert("ui_language".into(), Value::String(language));
    let external = external_library_value(&merged);
    merged.insert("external_library".into(), external);
    normalize_lyrics_location(&mut merged, download_dir);
    merged
}

/// Read `<data_dir>/settings.json` and return the merged settings
/// (`load_settings`). A missing, invalid or non-object file yields the
/// defaults.
pub fn load_settings(data_dir: &Path, download_dir: &Path) -> Map<String, Value> {
    let path = data_dir.join("settings.json");
    let saved = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(map) if !map.is_empty() => Some(map),
            _ => None,
        });
    match saved {
        Some(map) => merge_settings(&map, download_dir),
        None => default_settings(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    #[test]
    fn defaults_carry_every_documented_key() {
        let defaults = default_settings();
        assert_eq!(defaults.get("format"), Some(&json!("mp3")));
        assert_eq!(
            defaults.get("audio_providers"),
            Some(&json!(["youtube-music"]))
        );
        assert_eq!(defaults.get("max_parallel_downloads"), Some(&json!(3)));
        assert_eq!(defaults.get("cover_resolution"), Some(&json!(1200)));
        assert_eq!(
            defaults.get("max_track_duration_seconds"),
            Some(&json!(600))
        );
        assert_eq!(defaults.get("library_only"), Some(&json!(false)));
        assert_eq!(
            defaults.get("artist_watch_musicbrainz_kinds"),
            Some(&json!(["mixtape", "soundtrack"]))
        );
        assert_eq!(
            defaults.get("lyrics_providers"),
            Some(&json!(["lrclib", "netease", "kugou"]))
        );
        assert!(
            defaults
                .get("slskd")
                .and_then(|v| v.get("ladder"))
                .is_some()
        );
        assert_eq!(
            defaults
                .get("navidrome_ratings")
                .and_then(|v| v.get("grading")),
            Some(&json!("absolute"))
        );
        assert_eq!(
            defaults
                .get("library_upgrade")
                .and_then(|v| v.get("artwork_source")),
            Some(&json!("highest"))
        );
    }

    #[test]
    fn clamps_hold_the_documented_ranges() {
        assert_eq!(clamp_parallel_downloads(&json!(999)), 30);
        assert_eq!(clamp_parallel_downloads(&json!(0)), 1);
        assert_eq!(clamp_parallel_downloads(&json!("x")), 3);
        assert_eq!(clamp_download_delay(&json!(9999.0)), 300.0);
        assert_eq!(clamp_download_delay(&json!(-5)), 0.0);
        assert_eq!(clamp_track_duration(&json!(0)), 0);
        assert_eq!(clamp_track_duration(&json!(30)), 60);
        assert_eq!(clamp_track_duration(&json!(999999)), 6 * 3600);
        assert_eq!(clamp_retry_budget(&json!(-1)), 0);
        assert_eq!(clamp_retry_budget(&json!(5000)), 1440);
        assert_eq!(clamp_retry_budget(&json!("nope")), 0);
        assert_eq!(clamp_cover_resolution(&json!(10)), 300);
        assert_eq!(clamp_cover_resolution(&json!(9000)), 3000);
        assert_eq!(clamp_cover_min_resolution(&json!(-4)), 0);
        assert_eq!(clamp_cover_min_resolution(&json!(9999)), 3000);
        assert_eq!(clamp_cover_min_resolution(&json!("x")), 0);
    }

    #[test]
    fn a_language_code_is_kept_only_in_shape() {
        assert_eq!(clean_ui_language(&json!("en")), "en");
        assert_eq!(clean_ui_language(&json!("pt-BR")), "pt-BR");
        assert_eq!(clean_ui_language(&json!("EN")), "");
        assert_eq!(clean_ui_language(&json!("pt-br")), "");
        assert_eq!(clean_ui_language(&json!("english")), "");
        assert_eq!(clean_ui_language(&json!(42)), "");
    }

    #[test]
    fn effective_slskd_normalizes_and_bounds() {
        let settings = map(json!({
            "max_parallel_downloads": 20,
            "format": "flac",
            "avoid_formats": ["mp3", "flac", "wav"],
            "slskd": {
                "enabled": true,
                "base_url": "http://host:5030/",
                "api_key": "  secret ",
                "leave_in_place": true,
                "timeout_seconds": 5000,
                "min_bitrate": 99999,
                "extensions": "mp3;flac",
            },
        }));
        let effective = effective_slskd_settings(&settings);
        assert_eq!(effective.get("base_url"), Some(&json!("http://host:5030")));
        assert_eq!(effective.get("api_key"), Some(&json!("secret")));
        // Capped at 8 for slskd, whatever the global setting says.
        assert_eq!(effective.get("max_parallel_downloads"), Some(&json!(8)));
        assert_eq!(effective.get("timeout_seconds"), Some(&json!(120)));
        assert_eq!(effective.get("min_bitrate"), Some(&json!(10000)));
        // `mp3` is never a known format and `flac` (the download format here)
        // is excluded, so only `wav` survives.
        assert_eq!(effective.get("avoid_formats"), Some(&json!(["wav"])));
        // `;` is not a separator in the slskd extensions helper (commas are).
        assert_eq!(effective.get("extensions"), Some(&json!(["mp3;flac"])));
    }

    #[test]
    fn slskd_gets_the_formats_to_avoid() {
        // Mirrors `test_avoid_formats.py::test_slskd_gets_the_list`: the
        // app's avoid list reaches the effective slskd settings.
        let mut settings = default_settings();
        settings.insert("avoid_formats".into(), json!(["flac"]));
        let effective = effective_slskd_settings(&settings);
        assert_eq!(effective.get("avoid_formats"), Some(&json!(["flac"])));
    }

    #[test]
    fn slskd_extensions_split_on_commas() {
        let settings = map(json!({ "slskd": { "extensions": "mp3, Flac ,.OGG" } }));
        let effective = effective_slskd_settings(&settings);
        assert_eq!(
            effective.get("extensions"),
            Some(&json!(["mp3", "flac", "ogg"]))
        );
        let empty = effective_slskd_settings(&map(json!({ "slskd": {} })));
        assert_eq!(empty.get("extensions"), Some(&json!(["mp3", "flac"])));
    }

    #[test]
    fn a_disabled_slskd_or_deemix_sources_drops_out() {
        let base = map(json!({
            "audio_providers": ["slskd", "deemix", "youtube-music", "youtube", "youtube-music"],
            "slskd": { "enabled": false },
        }));
        assert_eq!(
            effective_audio_providers(&base),
            vec!["youtube-music", "youtube"]
        );
        let on = map(json!({
            "audio_providers": ["slskd", "youtube-music"],
            "slskd": { "enabled": true },
        }));
        assert_eq!(
            effective_audio_providers(&on),
            vec!["slskd", "youtube-music"]
        );
        // Nothing valid left falls back to YouTube Music.
        let junk = map(json!({ "audio_providers": ["napster"] }));
        assert_eq!(effective_audio_providers(&junk), vec!["youtube-music"]);
    }

    #[test]
    fn enabling_without_the_needed_fields_is_rejected() {
        assert_eq!(
            validate_integration_settings(&json!({ "enabled": true }), &json!({})),
            Err("slskd base URL is required when enabled".to_string())
        );
        assert_eq!(
            validate_integration_settings(
                &json!({ "enabled": true, "base_url": "http://x" }),
                &json!({})
            ),
            Err("slskd API key is required when enabled".to_string())
        );
        assert_eq!(
            validate_integration_settings(
                &json!({}),
                &json!({ "enabled": true, "url": "http://x" })
            ),
            Err("Navidrome username is required when enabled".to_string())
        );
        assert!(validate_integration_settings(&json!({}), &json!({})).is_ok());
    }

    #[test]
    fn lyrics_providers_follow_the_switch() {
        let off = map(json!({ "download_lyrics": false }));
        assert!(effective_lyrics_providers(&off).is_empty());
        let legacy = map(json!({
            "download_lyrics": true,
            "lyrics_providers": ["genius", "musixmatch"],
        }));
        assert_eq!(
            effective_lyrics_providers(&legacy),
            vec!["lrclib", "netease", "kugou"]
        );
        let chosen = map(json!({
            "download_lyrics": true,
            "lyrics_providers": ["netease", "lrclib"],
        }));
        assert_eq!(
            effective_lyrics_providers(&chosen),
            vec!["netease", "lrclib"]
        );
    }

    #[test]
    fn musicbrainz_kinds_keep_only_known_names_in_order() {
        assert_eq!(
            default_musicbrainz_kinds(&json!(["soundtrack", "nope", "mixtape"]), None),
            vec!["mixtape", "soundtrack"]
        );
        // Not a list: the saved list is kept.
        assert_eq!(
            default_musicbrainz_kinds(&json!("live"), Some(&json!(["live"]))),
            vec!["live"]
        );
        assert!(default_musicbrainz_kinds(&json!(null), None).is_empty());
    }

    #[test]
    fn merging_over_defaults_clamps_and_derives() {
        let saved = map(json!({
            "max_parallel_downloads": 999,
            "cover_resolution": 5,
            "library_only": "yes",
            "ui_language": "en",
            "format": "flac",
            "avoid_formats": ["mp3", "flac"],
            "slskd": { "enabled": true },
        }));
        let merged = merge_settings(&saved, Path::new("/music"));
        assert_eq!(merged.get("max_parallel_downloads"), Some(&json!(30)));
        assert_eq!(merged.get("cover_resolution"), Some(&json!(300)));
        // `library_only` is exactly `true`, so the string stays false.
        assert_eq!(merged.get("library_only"), Some(&json!(false)));
        assert_eq!(merged.get("ui_language"), Some(&json!("en")));
        // The nested block keeps its defaults beside the saved key.
        assert_eq!(
            merged.get("slskd").and_then(|v| v.get("base_url")),
            Some(&json!(""))
        );
        assert_eq!(
            merged.get("slskd").and_then(|v| v.get("enabled")),
            Some(&json!(true))
        );
        // A missing key still lands on its default.
        assert_eq!(merged.get("format"), Some(&json!("flac")));
        assert!(merged.get("external_library").is_some());
        assert!(merged.get("lyrics_lrc_dir").is_some());
    }

    #[test]
    fn previous_defaults_keep_organizing_off_for_old_files() {
        let merged = merge_settings(&map(json!({ "format": "mp3" })), Path::new("/music"));
        assert_eq!(merged.get("organize_by_artist"), Some(&json!(false)));
        assert_eq!(merged.get("organize_by_album"), Some(&json!(false)));
        // A saved value wins over the previous default.
        let saved = merge_settings(
            &map(json!({ "organize_by_artist": true })),
            Path::new("/music"),
        );
        assert_eq!(saved.get("organize_by_artist"), Some(&json!(true)));
    }
}
