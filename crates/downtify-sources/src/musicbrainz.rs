//! MusicBrainz's release-type vocabulary, the part the monitor needs.
//!
//! This is the pure half of `downtify/metadata/musicbrainz.py`: a release's
//! primary type (`album`, `single`, `ep`) and its secondary types - the
//! *kinds* an artist watch lets in. The settings and the watch page speak the
//! plain names a user picks (`mixtape`, `soundtrack`, …); MusicBrainz's own web
//! service spells some of them differently (`mixtape/street`), so the two are
//! kept side by side here and translated by [`kinds_from_setting`] and
//! [`kind_setting_name`].
//!
//! The network client itself lives with the other providers; the catalogue
//! view only ever needs this map.

use std::collections::HashSet;

use serde_json::Value;

/// The primary types an artist watch downloads (its `release_types`).
pub const PRIMARY_TYPES: [&str; 3] = ["album", "single", "ep"];

/// The secondary types a user can let in, by setting name -> MusicBrainz's.
pub const KINDS: [(&str, &str); 7] = [
    ("mixtape", "mixtape/street"),
    ("soundtrack", "soundtrack"),
    ("live", "live"),
    ("compilation", "compilation"),
    ("remix", "remix"),
    ("dj-mix", "dj-mix"),
    ("demo", "demo"),
];

/// Let in by default: a mixtape or a soundtrack is the artist's own music;
/// live albums, compilations, remixes, DJ mixes and demos repeat it.
pub const DEFAULT_KINDS: [&str; 2] = ["mixtape", "soundtrack"];

/// MusicBrainz's secondary type for a setting name, else `None`.
pub fn kind_value(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    KINDS
        .iter()
        .find(|(setting, _)| *setting == lower)
        .map(|(_, value)| *value)
}

/// The setting name for a MusicBrainz secondary type, else `None`.
pub fn kind_setting_name(value: &str) -> Option<&'static str> {
    KINDS
        .iter()
        .find(|(_, mb)| *mb == value)
        .map(|(setting, _)| *setting)
}

/// The MusicBrainz secondary types a setting lets in (a JSON array of
/// [`KINDS`] names; anything else is [`DEFAULT_KINDS`]). Unknown names are
/// dropped, matching the Python `kinds_from_setting`.
pub fn kinds_from_setting(value: &Value) -> HashSet<String> {
    let items: Vec<String> = match value {
        Value::Array(rows) => rows
            .iter()
            .map(|row| match row {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => DEFAULT_KINDS.iter().map(|name| name.to_string()).collect(),
    };
    items
        .iter()
        .filter_map(|name| kind_value(name))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_setting_list_keeps_only_the_known_kinds() {
        let found = kinds_from_setting(&json!(["mixtape", "live", "nonsense"]));
        assert!(found.contains("mixtape/street"));
        assert!(found.contains("live"));
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn names_are_matched_case_insensitively() {
        let found = kinds_from_setting(&json!(["Mixtape", "DEMO"]));
        assert!(found.contains("mixtape/street"));
        assert!(found.contains("demo"));
    }

    #[test]
    fn anything_that_is_not_a_list_falls_back_to_the_defaults() {
        for value in [json!(null), json!("live"), json!(42), json!({"a": 1})] {
            let found = kinds_from_setting(&value);
            assert_eq!(found.len(), DEFAULT_KINDS.len());
            assert!(found.contains("mixtape/street"));
            assert!(found.contains("soundtrack"));
        }
    }

    #[test]
    fn the_two_spellings_translate_both_ways() {
        assert_eq!(kind_value("Mixtape"), Some("mixtape/street"));
        assert_eq!(kind_value("dj-mix"), Some("dj-mix"));
        assert_eq!(kind_value("unknown"), None);
        assert_eq!(kind_setting_name("mixtape/street"), Some("mixtape"));
        assert_eq!(kind_setting_name("live"), Some("live"));
        assert_eq!(kind_setting_name("nope"), None);
    }
}
