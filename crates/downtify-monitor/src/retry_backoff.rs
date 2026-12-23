//! How often a watch tries again a song it keeps failing to download
//! (`FAIL-205` … `FAIL-208`, `RULE-25`).
//!
//! A watch's check downloads every song of the playlist (or every song of an
//! artist's unfinished releases) it doesn't hold yet — a song that failed
//! included. Without a wait, a song no source has is searched for again on
//! every check: on slskd, YouTube Music and the rest, each hour, for weeks.
//!
//! So a failing song (`watch_failures`, see the monitor store) waits before its
//! next try: a quarter of the time it has been failing, at least [`MIN_WAIT`]
//! and at most [`MAX_WAIT`]. A song that just failed is tried again in an hour,
//! one failing for four days once a day, one failing for a month once a week.
//! **It is never given up on.**
//!
//! The waits start over (every failing song is tried on the next check) when
//! what could make a try succeed changes: another Downtify or yt-dlp version
//! ([`fingerprint`]). A watch's **Check now** tries every failing song of that
//! watch ([`every_failure`]); **Forget failures** drops the rows, and with them
//! the waits. A failure list that can't be read waits for nothing (best effort).
//!
//! This ports `downtify/monitor/retry_backoff.py`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::RwLock;

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};

/// The shortest wait between two tries of a song.
pub const MIN_WAIT: TimeDelta = TimeDelta::seconds(3600);
/// The longest wait between two tries of a song.
pub const MAX_WAIT: TimeDelta = TimeDelta::seconds(604_800);
/// The wait is the time the song has been failing, divided by this.
pub const WAIT_SHARE: i32 = 4;

/// One `watch_failures` row: a track a watch keeps failing to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The track id the failure is about.
    pub track_id: String,
    /// When the song first failed (UTC ISO-8601).
    pub first_failed_at: String,
    /// When the song last failed (UTC ISO-8601).
    pub last_failed_at: String,
}

tokio::task_local! {
    /// Set while a check tries every failing song (**Check now**). A
    /// `ContextVar` in Python, so it is per-task rather than process-wide.
    static EVERY_FAILURE: bool;
}

/// Within *future*, a check tries every failing song, waiting or not.
///
/// Mirrors the Python `retry_backoff.every_failure()` context manager.
pub async fn every_failure<F: Future>(future: F) -> F::Output {
    EVERY_FAILURE.scope(true, future).await
}

/// Whether the current task is inside an [`every_failure`] scope.
pub fn in_every_failure() -> bool {
    EVERY_FAILURE.try_with(|value| *value).unwrap_or(false)
}

/// Parse a stored timestamp (a Python `datetime.isoformat()` string). An
/// unreadable value is `None`; a naive value is taken as UTC.
pub fn parse(value: &str) -> Option<DateTime<Utc>> {
    let text = value.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(found) = DateTime::parse_from_rfc3339(text) {
        return Some(found.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Some(naive.and_utc());
        }
    }
    None
}

/// When a song failing since *first_failed_at* (last at *last_failed_at*) is
/// tried again; `None`: on the next check.
///
/// A failure from before the waits started over (*since*) counts as none: the
/// song is tried right away and, failing again, waits as one that only just
/// started failing.
pub fn next_try(
    first_failed_at: &str,
    last_failed_at: &str,
    since: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let last = parse(last_failed_at)?;
    if let Some(since) = since
        && last < since
    {
        return None;
    }
    let first = match parse(first_failed_at) {
        Some(first) => match since {
            Some(since) if first < since => since,
            _ => first,
        },
        None => last,
    };
    let failing = (last - first).max(TimeDelta::zero());
    let wait = (failing / WAIT_SHARE).clamp(MIN_WAIT, MAX_WAIT);
    Some(last + wait)
}

/// `{track id: next try}` of the *failures* not to try yet, with *since* the
/// moment the waits last started over.
pub fn waiting_rows(
    failures: &[Failure],
    now: DateTime<Utc>,
    since: Option<DateTime<Utc>>,
) -> HashMap<String, DateTime<Utc>> {
    let mut out: HashMap<String, DateTime<Utc>> = HashMap::new();
    for row in failures {
        let track_id = row.track_id.clone();
        if track_id.is_empty() {
            continue;
        }
        if let Some(when) = next_try(&row.first_failed_at, &row.last_failed_at, since)
            && when > now
        {
            out.insert(track_id, when);
        }
    }
    out
}

/// What a try's outcome depends on besides the song and the settings:
/// Downtify's and yt-dlp's versions (`FAIL-206`).
///
/// The exact text is only ever compared for equality, but it is shaped like the
/// Python `json.dumps({...}, sort_keys=True)` so an old value compares equal.
pub fn fingerprint(downtify_version: &str, yt_dlp_version: &str) -> String {
    let downtify = serde_json::to_string(downtify_version).unwrap_or_default();
    let yt_dlp = serde_json::to_string(yt_dlp_version).unwrap_or_default();
    format!("{{\"downtify\": {downtify}, \"yt_dlp\": {yt_dlp}}}")
}

/// The product's own version (the other half of [`fingerprint`]).
pub fn product_version() -> &'static str {
    downtify_core::config::app::VERSION
}

/// When the waits last started over — a single process-wide moment, `None`:
/// never.
#[derive(Debug, Default)]
pub struct Backoff {
    started_over: RwLock<Option<DateTime<Utc>>>,
}

impl Backoff {
    /// A fresh backoff: never started over.
    pub fn new() -> Self {
        Backoff {
            started_over: RwLock::new(None),
        }
    }

    /// When the waits last started over (`None`: never).
    pub fn started_over(&self) -> Option<DateTime<Utc>> {
        *self.started_over.read().expect("backoff lock")
    }

    /// Take *value* as when the waits last started over; `None`: never.
    pub fn set_started_over(&self, value: Option<DateTime<Utc>>) {
        *self.started_over.write().expect("backoff lock") = value;
    }

    /// Every failing song is tried on its watch's next check; returns the
    /// moment, for the caller to save.
    pub fn start_over(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        self.set_started_over(Some(now));
        now
    }

    /// [`waiting_rows`] with this backoff's `since`, and empty while a check
    /// tries every failing song.
    pub fn waiting(
        &self,
        failures: &[Failure],
        now: DateTime<Utc>,
    ) -> HashMap<String, DateTime<Utc>> {
        if in_every_failure() {
            return HashMap::new();
        }
        waiting_rows(failures, now, self.started_over())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-27T12:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn failing_since(first: TimeDelta) -> (String, String) {
        let last = now();
        ((last - first).to_rfc3339(), last.to_rfc3339())
    }

    #[test]
    fn the_wait_grows_with_how_long_the_song_fails() {
        for (failing_for, wait) in [
            (TimeDelta::zero(), TimeDelta::hours(1)),
            (TimeDelta::hours(2), TimeDelta::hours(1)),
            (TimeDelta::days(4), TimeDelta::days(1)),
            (TimeDelta::days(60), TimeDelta::days(7)),
        ] {
            let (first, last) = failing_since(failing_for);
            assert_eq!(next_try(&first, &last, None), Some(now() + wait));
        }
    }

    #[test]
    fn a_failure_from_before_the_start_over_is_tried_now() {
        // The last failure happened two hours ago, the start-over only one.
        let first = now() - TimeDelta::days(30);
        let last = now() - TimeDelta::hours(2);
        let since = now() - TimeDelta::hours(1);
        assert_eq!(
            next_try(&first.to_rfc3339(), &last.to_rfc3339(), Some(since)),
            None
        );
    }

    #[test]
    fn after_a_start_over_the_wait_counts_from_it() {
        let first = now() - TimeDelta::days(30);
        let last = now() - TimeDelta::minutes(10);
        let since = now() - TimeDelta::minutes(30);
        assert_eq!(
            next_try(&first.to_rfc3339(), &last.to_rfc3339(), Some(since)),
            Some(last + MIN_WAIT)
        );
    }

    #[test]
    fn waiting_lists_only_songs_not_due_yet() {
        let rows = vec![
            Failure {
                track_id: "recent".into(),
                first_failed_at: (now() - TimeDelta::minutes(5)).to_rfc3339(),
                last_failed_at: (now() - TimeDelta::minutes(5)).to_rfc3339(),
            },
            Failure {
                track_id: "due".into(),
                first_failed_at: (now() - TimeDelta::hours(3)).to_rfc3339(),
                last_failed_at: (now() - TimeDelta::hours(2)).to_rfc3339(),
            },
        ];
        let waiting = waiting_rows(&rows, now(), None);
        assert_eq!(waiting.keys().collect::<Vec<_>>(), vec!["recent"]);
        // A song that has been failing for hours is due now.
        assert!(!waiting.contains_key("due"));
    }

    #[tokio::test]
    async fn every_failure_scope_empties_the_waiting_list() {
        let backoff = Backoff::new();
        let rows = vec![Failure {
            track_id: "recent".into(),
            first_failed_at: (now() - TimeDelta::minutes(5)).to_rfc3339(),
            last_failed_at: (now() - TimeDelta::minutes(5)).to_rfc3339(),
        }];
        assert!(!in_every_failure());
        assert_eq!(backoff.waiting(&rows, now()).len(), 1);
        every_failure(async {
            assert!(in_every_failure());
            assert!(backoff.waiting(&rows, now()).is_empty());
        })
        .await;
        assert!(!in_every_failure());
    }

    #[test]
    fn the_backoff_records_when_the_waits_started_over() {
        let backoff = Backoff::new();
        assert!(backoff.started_over().is_none());
        let moment = backoff.start_over(now());
        assert_eq!(backoff.started_over(), Some(moment));
        backoff.set_started_over(None);
        assert!(backoff.started_over().is_none());
    }

    #[test]
    fn a_start_over_makes_a_failing_song_due_again() {
        let backoff = Backoff::new();
        let rows = vec![Failure {
            track_id: "song".into(),
            first_failed_at: (now() - TimeDelta::days(30)).to_rfc3339(),
            last_failed_at: (now() - TimeDelta::minutes(5)).to_rfc3339(),
        }];
        assert_eq!(backoff.waiting(&rows, now()).len(), 1);
        backoff.start_over(now());
        assert!(backoff.waiting(&rows, now()).is_empty());
    }

    #[test]
    fn the_fingerprint_changes_with_the_versions() {
        let a = fingerprint("3.16.1", "2024.1.1");
        assert_eq!(a, fingerprint("3.16.1", "2024.1.1"));
        assert_ne!(a, fingerprint("3.16.2", "2024.1.1"));
        assert_ne!(a, fingerprint("3.16.1", "2024.1.2"));
        assert!(a.contains("\"downtify\""));
        assert!(a.contains("\"yt_dlp\""));
    }

    #[test]
    fn an_unreadable_timestamp_waits_for_nothing() {
        assert!(next_try("", "", None).is_none());
        assert!(next_try("not-a-date", "also-not", None).is_none());
        assert!(parse("").is_none());
    }
}
