//! Validated, staged edits of embedded library metadata (`RES-03`).
//!
//! Ports the pure validation half of `downtify/tagging/metadata_edit.py`:
//! [`validate_changes`] turns an edit request (the JSON body of the library
//! Edit form) into a checked, cleaned field list, refusing an empty request,
//! an unknown field, a wrong type or an out-of-range track number before any
//! file is touched. A text field is trimmed, and a blank one clears the tag.
//!
//! Still open — the staged write (`edit_file`, whose `_write_special`
//! overrides clear the multi-artist tag and write the explicit/compilation
//! frames) and the library Edit route that calls it. The Rust tag writer it
//! will reuse is [`crate::tags`]'s `edit_tags`.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::error::{Result, TaggingError};

/// The metadata fields the Edit form may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EditField {
    /// The track title.
    Title,
    /// The credited artist.
    Artist,
    /// The album title.
    Album,
    /// The album artist.
    AlbumArtist,
    /// The track's position on its album.
    TrackNumber,
    /// The release date.
    ReleaseDate,
    /// The genre.
    Genre,
    /// The explicit flag.
    Explicit,
    /// The compilation flag.
    Compilation,
}

impl EditField {
    /// The wire name the field is sent and stored under (the Python
    /// `_FIELDS` key, plus `explicit` / `compilation`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::AlbumArtist => "album_artist",
            Self::TrackNumber => "track_number",
            Self::ReleaseDate => "release_date",
            Self::Genre => "genre",
            Self::Explicit => "explicit",
            Self::Compilation => "compilation",
        }
    }

    /// Parse a wire name; `None` when it is not an editable field.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "title" => Self::Title,
            "artist" => Self::Artist,
            "album" => Self::Album,
            "album_artist" => Self::AlbumArtist,
            "track_number" => Self::TrackNumber,
            "release_date" => Self::ReleaseDate,
            "genre" => Self::Genre,
            "explicit" => Self::Explicit,
            "compilation" => Self::Compilation,
            _ => return None,
        })
    }

    /// Whether this is one of the two flag fields (`explicit`,
    /// `compilation`), whose value must be a boolean or null.
    pub fn is_flag(self) -> bool {
        matches!(self, Self::Explicit | Self::Compilation)
    }
}

/// A validated field value. `None` inside any variant means "clear this
/// field" (the Python `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditValue {
    /// A text field, trimmed; a blank string clears it.
    Text(Option<String>),
    /// The track number, `1..=9999`.
    Number(Option<i64>),
    /// The explicit / compilation flag.
    Flag(Option<bool>),
}

/// Check and clean an edit request, in the order it was sent.
///
/// Ports `metadata_edit.validate_changes`: an empty request, an unknown
/// field, a wrong type or an out-of-range track number is refused with the
/// Python message; a text value is trimmed (a blank one clears the field).
pub fn validate_changes(changes: &Map<String, Value>) -> Result<Vec<(EditField, EditValue)>> {
    if changes.is_empty() {
        return Err(TaggingError::message("Provide at least one metadata field"));
    }
    let mut unknown: BTreeSet<&str> = BTreeSet::new();
    for name in changes.keys() {
        if EditField::parse(name).is_none() {
            unknown.insert(name.as_str());
        }
    }
    if !unknown.is_empty() {
        let joined = unknown.iter().copied().collect::<Vec<_>>().join(", ");
        return Err(TaggingError::message(format!(
            "Unknown metadata fields: {joined}"
        )));
    }
    let mut result = Vec::with_capacity(changes.len());
    for (name, raw) in changes {
        let field = EditField::parse(name).expect("every name was checked above");
        result.push((field, validate_value(field, raw)?));
    }
    Ok(result)
}

/// Validate one field's raw value against its type.
fn validate_value(field: EditField, raw: &Value) -> Result<EditValue> {
    if field.is_flag() {
        return match raw {
            Value::Bool(flag) => Ok(EditValue::Flag(Some(*flag))),
            Value::Null => Ok(EditValue::Flag(None)),
            _ => Err(TaggingError::message(format!(
                "{} must be a boolean or null",
                field.name()
            ))),
        };
    }
    if field == EditField::TrackNumber {
        return match raw {
            Value::Null => Ok(EditValue::Number(None)),
            Value::Number(number) => match number.as_i64() {
                Some(value) if (1..=9999).contains(&value) => Ok(EditValue::Number(Some(value))),
                _ => Err(track_number_error()),
            },
            // A boolean is not a track number, like Python's explicit
            // `isinstance(value, bool)` refusal.
            _ => Err(track_number_error()),
        };
    }
    match raw {
        Value::Null => Ok(EditValue::Text(None)),
        Value::String(text) => {
            if text.chars().count() > 1000 || text.contains('\u{0}') {
                return Err(TaggingError::message(format!("Invalid {}", field.name())));
            }
            let trimmed = text.trim();
            Ok(EditValue::Text(
                (!trimmed.is_empty()).then(|| trimmed.to_string()),
            ))
        }
        // A number, boolean, array or object is not a text value.
        _ => Err(TaggingError::message(format!("Invalid {}", field.name()))),
    }
}

/// The refusal a bad track number gets, worded like Python's.
fn track_number_error() -> TaggingError {
    TaggingError::message("track_number must be an integer between 1 and 9999, or null")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("expected an object, got {other}"),
        }
    }

    /// Sorts a validated request by field name so the assertion does not
    /// depend on the JSON map's iteration order.
    fn by_name(mut validated: Vec<(EditField, EditValue)>) -> Vec<(EditField, EditValue)> {
        validated.sort_by_key(|(field, _)| field.name());
        validated
    }

    #[test]
    fn a_text_value_is_trimmed_and_a_null_clears_the_field() {
        // Mirrors `test_validation`, the first assertion: `'  Name  '` is
        // trimmed and a null `track_number` stays null.
        let validated = validate_changes(&object(json!({
            "title": "  Name  ",
            "track_number": null,
        })))
        .expect("a valid request");
        assert_eq!(
            by_name(validated),
            vec![
                (EditField::Title, EditValue::Text(Some("Name".to_string()))),
                (EditField::TrackNumber, EditValue::Number(None)),
            ]
        );
    }

    #[test]
    fn a_bad_request_is_refused() {
        // Mirrors `test_validation`, the four `pytest.raises(ValueError)`
        // cases: an empty request, an unknown field, a boolean track number
        // and a string explicit flag.
        assert!(validate_changes(&Map::new()).is_err());
        assert!(validate_changes(&object(json!({ "unknown": "x" }))).is_err());
        assert!(validate_changes(&object(json!({ "track_number": true }))).is_err());
        assert!(validate_changes(&object(json!({ "explicit": "yes" }))).is_err());
    }
}
