//! The parameters of a `/rest/<method>` call: the query string and, for a form
//! POST, the body. A name may repeat (`id=1&id=2`).
//!
//! This reproduces `Params` in `downtify/web/routes/subsonic.py`. Both the query
//! and the body are `application/x-www-form-urlencoded`, so one parser reads
//! them: `+` is a space, `%XX` is its byte, and a name without `=` has an empty
//! value.

use percent_encoding::percent_decode_str;

use super::protocol::{self, SubsonicError};

/// Most items one list answer holds (`MAX_LIST`).
pub const MAX_LIST: i64 = 500;
/// Largest form-POST body read (`store.py`'s `1_000_000`).
pub const MAX_BODY_BYTES: usize = 1_000_000;

/// A request's parameters, in the order they were sent.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Params {
    items: Vec<(String, String)>,
}

impl Params {
    /// Wrap the already-split `(name, value)` pairs.
    pub fn new(items: Vec<(String, String)>) -> Params {
        Params { items }
    }

    /// The first value sent for `name`, or `''`.
    pub fn get(&self, name: &str) -> &str {
        self.items
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or("")
    }

    /// Every non-empty value sent for `name`.
    pub fn all(&self, name: &str) -> Vec<String> {
        self.items
            .iter()
            .filter(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.clone())
            .collect()
    }

    /// Whether `name` was sent at all.
    pub fn has(&self, name: &str) -> bool {
        self.items.iter().any(|(key, _)| key == name)
    }

    /// A required value, or `MISSING_PARAMETER`.
    pub fn required(&self, name: &str) -> Result<String, SubsonicError> {
        let value = self.get(name);
        if value.is_empty() {
            return Err(protocol::missing(name));
        }
        Ok(value.to_string())
    }

    /// An integer parameter (`int(float(raw))`), or `default` when unset.
    pub fn int(&self, name: &str, default: i64) -> Result<i64, SubsonicError> {
        let raw = self.get(name).trim();
        if raw.is_empty() {
            return Ok(default);
        }
        match raw.parse::<f64>() {
            Ok(float) if float.is_finite() => Ok(float as i64),
            _ => Err(SubsonicError::new(
                protocol::GENERIC,
                format!("Not a number: {name}"),
            )),
        }
    }

    /// A boolean parameter: `true`, `1` or `yes` (case-insensitively).
    pub fn bool(&self, name: &str, default: bool) -> bool {
        let raw = self.get(name).trim().to_ascii_lowercase();
        if raw.is_empty() {
            return default;
        }
        matches!(raw.as_str(), "true" | "1" | "yes")
    }

    /// A list size, clamped to `0..=MAX_LIST`.
    pub fn size(&self, name: &str, default: i64) -> Result<i64, SubsonicError> {
        Ok(self.int(name, default)?.clamp(0, MAX_LIST))
    }
}

/// Split a URL-encoded string (a query string or a form body) into its
/// `(name, value)` pairs, blank values kept.
pub fn parse_urlencoded(text: &str) -> Vec<(String, String)> {
    text.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((name, value)) => (unquote_plus(name), unquote_plus(value)),
            None => (unquote_plus(part), String::new()),
        })
        .collect()
}

/// `unquote_plus`: a `+` is a space, then the `%XX` escapes.
fn unquote_plus(text: &str) -> String {
    let spaced = text.replace('+', " ");
    percent_decode_str(&spaced).decode_utf8_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_may_repeat_and_a_plus_is_a_space() {
        let params = Params::new(parse_urlencoded("id=1&id=2&name=A+B%26C&flag"));
        assert_eq!(params.get("id"), "1");
        assert_eq!(params.all("id"), vec!["1".to_string(), "2".to_string()]);
        assert_eq!(params.get("name"), "A B&C");
        assert!(params.has("flag"));
        assert_eq!(params.get("flag"), "");
        assert_eq!(params.get("missing"), "");
        assert!(!params.has("missing"));
    }

    #[test]
    fn blank_values_are_dropped_by_all_but_kept_by_get() {
        let params = Params::new(parse_urlencoded("id=1&id="));
        assert!(params.has("id"));
        assert_eq!(params.get("id"), "1");
        assert_eq!(params.all("id"), vec!["1".to_string()]);
    }

    #[test]
    fn required_and_numbers_match_the_python() {
        let params = Params::new(parse_urlencoded("count=4.9&size=9999&off=-3&yes=YES&no=0"));
        assert_eq!(params.required("count").unwrap(), "4.9");
        assert!(params.required("missing").is_err());
        assert_eq!(params.int("count", 0).unwrap(), 4);
        // `int(float(...))` truncates toward zero.
        assert_eq!(params.int("off", 0).unwrap(), -3);
        assert_eq!(params.int("unset", 7).unwrap(), 7);
        // A size is clamped to `0..=MAX_LIST`.
        assert_eq!(params.size("size", 10).unwrap(), MAX_LIST);
        assert_eq!(params.size("unset", 10).unwrap(), 10);
        assert!(params.bool("yes", false));
        assert!(!params.bool("no", true));
        assert!(params.bool("unset", true));
    }

    #[test]
    fn a_non_number_is_a_generic_error() {
        let params = Params::new(parse_urlencoded("count=abc"));
        let err = params.int("count", 0).unwrap_err();
        assert_eq!(err.code, protocol::GENERIC);
        assert_eq!(err.message, "Not a number: count");
    }
}
