//! The `navidrome_ratings` settings block (`API-16`): the options a Deezer
//! star-rating run takes and how they are sanitised.
//!
//! Ports the pure half of `downtify/integrations/navidrome_ratings.py` — the
//! star tables and `effective_settings`. The run itself (`RatingRun`) belongs
//! to the Navidrome-ratings slice.

use serde_json::{Map, Value, json};

use crate::settings_service::truthy;

/// Repeat choice -> days between runs (`REPEAT_DAYS`).
pub const REPEAT_DAYS: [(&str, i64); 4] =
    [("off", 0), ("daily", 1), ("weekly", 7), ("monthly", 30)];
/// How a song's Deezer rank is turned into stars (`GRADINGS`).
pub const GRADINGS: [&str; 3] = ["absolute", "artist", "album"];

/// A string option kept only when it is one of `allowed`, else `default`.
fn known_text(data: &Map<String, Value>, key: &str, allowed: &[&str], default: &str) -> String {
    match data.get(key) {
        Some(Value::String(text)) if allowed.contains(&text.as_str()) => text.clone(),
        _ => default.to_string(),
    }
}

/// A flag that falls back to `default` when the key is missing
/// (`bool(data.get(key, default))`).
fn flag(data: &Map<String, Value>, key: &str, default: bool) -> bool {
    data.get(key).map(truthy).unwrap_or(default)
}

/// A fresh dict holding exactly the known options; anything missing or invalid
/// falls back to its default (`navidrome_ratings.effective_settings`).
pub fn effective_settings(raw: &Value) -> Value {
    let data: Map<String, Value> = match raw {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    let repeat = known_text(&data, "repeat", &REPEAT_DAYS.map(|(name, _)| name), "off");
    let grading = known_text(&data, "grading", &GRADINGS, "absolute");
    json!({
        "repeat": repeat,
        "skip_rated": flag(&data, "skip_rated", true),
        "skip_starred": flag(&data, "skip_starred", false),
        "grading": grading,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_unclean_options_fall_back() {
        assert_eq!(
            effective_settings(&json!(null)),
            json!({
                "repeat": "off",
                "skip_rated": true,
                "skip_starred": false,
                "grading": "absolute",
            })
        );
        // An unknown value in either enum falls back; the flags take theirs.
        assert_eq!(
            effective_settings(&json!({
                "repeat": "hourly",
                "grading": "single",
                "skip_rated": false,
                "skip_starred": true,
            })),
            json!({
                "repeat": "off",
                "skip_rated": false,
                "skip_starred": true,
                "grading": "absolute",
            })
        );
    }

    #[test]
    fn known_values_are_kept() {
        assert_eq!(
            effective_settings(&json!({
                "repeat": "weekly",
                "grading": "album",
            })),
            json!({
                "repeat": "weekly",
                "skip_rated": true,
                "skip_starred": false,
                "grading": "album",
            })
        );
    }
}
