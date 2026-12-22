//! Timestamp helpers.
//!
//! Every store persists **UTC ISO-8601 text** timestamps; these functions are
//! the single place that shape is produced so the whole workspace agrees.

use chrono::{DateTime, SecondsFormat, Utc};

/// The current time as a UTC ISO-8601 string with microsecond precision and a
/// trailing `Z` (e.g. `2026-12-23T12:34:56.789012Z`).
pub fn now_iso() -> String {
    format_iso(Utc::now())
}

/// Format an instant the same way [`now_iso`] does.
pub fn format_iso(instant: DateTime<Utc>) -> String {
    instant.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// Parse an ISO-8601 timestamp written by either backend (Rust's `…Z` form or
/// Python's `…+00:00`).
pub fn parse_iso(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|moment| moment.with_timezone(&Utc))
}

/// The current time as whole seconds since the Unix epoch.
pub fn now_unix() -> i64 {
    Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_timestamps_are_utc_and_parseable() {
        let stamp = now_iso();
        assert!(stamp.ends_with('Z'), "expected a UTC suffix: {stamp}");
        assert!(chrono::DateTime::parse_from_rfc3339(&stamp).is_ok());
    }

    #[test]
    fn unix_seconds_are_positive() {
        assert!(now_unix() > 0);
    }
}
