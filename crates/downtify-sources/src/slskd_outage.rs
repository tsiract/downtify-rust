//! Pausing the queue while slskd can't search the Soulseek network.
//!
//! Ports `downtify/sources/slskd_outage.py`. When slskd loses the network
//! (the server is down, or slskd was kicked off it), slskd's web API still
//! answers but every search is refused, so each song falls through to the
//! next source and picks wrong versions. [`OutageWatch`] counts the downloads
//! in a row slskd could not even search for ([`OUTAGE_REASONS`]); any download
//! it did search for starts the count over. At `slskd.outage_pause_after`
//! (`0` = never) the caller pauses the queue; [`OutageWatch::note`] returns
//! `true` once per outage.

use std::sync::Mutex;

use serde_json::Value;

/// slskd miss reasons that mean slskd could not search at all, as opposed to
/// searching and finding nothing (`OUTAGE_REASONS`).
pub const OUTAGE_REASONS: [&str; 3] = ["unreachable", "offline", "search_failed"];
/// The default for `slskd.outage_pause_after` (`DEFAULT_PAUSE_AFTER`).
pub const DEFAULT_PAUSE_AFTER: i64 = 25;
/// Seconds between two looks at slskd while the queue waits for it
/// (`CHECK_SECONDS`).
pub const CHECK_SECONDS: u64 = 60;

/// Counts the downloads in a row slskd couldn't search for (`OutageWatch`).
#[derive(Debug, Default)]
pub struct OutageWatch {
    inner: Mutex<Inner>,
}

/// The guarded counters of an [`OutageWatch`].
#[derive(Debug, Default)]
struct Inner {
    streak: i64,
    tripped: bool,
    /// The queue is paused because of an outage (not by an admin).
    paused_by_outage: bool,
    /// The last reason counted, for the message.
    last_reason: String,
}

impl OutageWatch {
    /// A fresh watch.
    pub fn new() -> Self {
        Self::default()
    }

    /// The current run of downloads slskd couldn't search for.
    pub fn streak(&self) -> i64 {
        self.inner.lock().expect("outage watch").streak
    }

    /// Whether the queue is paused because of an outage, not by an admin.
    pub fn paused_by_outage(&self) -> bool {
        self.inner.lock().expect("outage watch").paused_by_outage
    }

    /// The last reason counted.
    pub fn last_reason(&self) -> String {
        self.inner.lock().expect("outage watch").last_reason.clone()
    }

    /// Mark that an admin paused or resumed the queue by hand.
    pub fn admin_took_over(&self) {
        let mut inner = self.inner.lock().expect("outage watch");
        inner.paused_by_outage = false;
        inner.streak = 0;
        inner.tripped = false;
    }

    /// slskd searched again: the outage (if any) is over (`reset`).
    pub fn reset(&self) {
        let mut inner = self.inner.lock().expect("outage watch");
        inner.streak = 0;
        inner.tripped = false;
    }

    /// Count one download slskd missed for `reason`; `true` when this one
    /// reaches `pause_after` (once per outage) (`note`).
    pub fn note(&self, reason: &str, pause_after: i64) -> bool {
        let mut inner = self.inner.lock().expect("outage watch");
        if !OUTAGE_REASONS.contains(&reason) {
            inner.streak = 0;
            inner.tripped = false;
            return false;
        }
        inner.streak += 1;
        inner.last_reason = reason.to_string();
        if pause_after <= 0 || inner.tripped {
            return false;
        }
        if inner.streak >= pause_after {
            inner.tripped = true;
            return true;
        }
        false
    }
}

/// `slskd.outage_pause_after` as a whole number, `0` = never (`pause_after`).
pub fn pause_after(slskd_settings: &Value) -> i64 {
    let raw = slskd_settings.get("outage_pause_after");
    if raw.is_none() {
        return DEFAULT_PAUSE_AFTER;
    }
    let raw = raw.expect("checked");
    if let Value::String(text) = raw
        && text.trim().is_empty()
    {
        return DEFAULT_PAUSE_AFTER;
    }
    let value = int_value(raw).unwrap_or(DEFAULT_PAUSE_AFTER);
    value.clamp(0, 1000)
}

/// `int(value)` for the JSON shapes Python accepts, else `None`.
fn int_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// A short description of an outage reason (`reason_text`).
pub fn reason_text(reason: &str) -> &'static str {
    match reason {
        "unreachable" => "slskd's web API did not answer",
        "offline" => "slskd is not logged in to the Soulseek network",
        "search_failed" => "slskd refused the searches",
        _ => "slskd could not search",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pause_after_reads_the_setting_and_defaults_on_junk() {
        assert_eq!(pause_after(&json!({})), DEFAULT_PAUSE_AFTER);
        assert_eq!(pause_after(&json!({ "outage_pause_after": 0 })), 0);
        assert_eq!(pause_after(&json!({ "outage_pause_after": "0" })), 0);
        assert_eq!(pause_after(&json!({ "outage_pause_after": "30" })), 30);
        assert_eq!(
            pause_after(&json!({ "outage_pause_after": "  " })),
            DEFAULT_PAUSE_AFTER
        );
        assert_eq!(
            pause_after(&json!({ "outage_pause_after": "abc" })),
            DEFAULT_PAUSE_AFTER
        );
        // Clamped to 0..=1000.
        assert_eq!(pause_after(&json!({ "outage_pause_after": -5 })), 0);
        assert_eq!(pause_after(&json!({ "outage_pause_after": 99999 })), 1000);
    }

    #[test]
    fn an_outage_trips_once_and_a_search_resets_it() {
        let watch = OutageWatch::new();
        // A searched-but-empty download resets the run.
        assert!(!watch.note("no_results", 3));
        assert_eq!(watch.streak(), 0);
        assert!(!watch.note("unreachable", 3));
        assert!(!watch.note("offline", 3));
        // The third in a row trips, and only once.
        assert!(watch.note("search_failed", 3));
        assert!(!watch.note("unreachable", 3));
        assert_eq!(watch.streak(), 4);
        // A search that worked starts over.
        watch.reset();
        assert_eq!(watch.streak(), 0);
        assert!(!watch.note("no_results", 3));
    }

    #[test]
    fn pause_after_zero_never_trips() {
        let watch = OutageWatch::new();
        for _ in 0..10 {
            assert!(!watch.note("offline", 0));
        }
        assert_eq!(watch.streak(), 10);
    }

    #[test]
    fn reason_text_names_the_documented_reasons() {
        assert_eq!(
            reason_text("offline"),
            "slskd is not logged in to the Soulseek network"
        );
        assert_eq!(reason_text("other"), "slskd could not search");
    }
}
