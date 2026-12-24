//! The Queue's "Still missing" list (`downtify/downloads/still_missing.py`).
//!
//! Two saved lists feed it:
//!
//! * a watch's failing songs (`watch_failures`, `watch_history.rs`): the songs
//!   a playlist or artist watch keeps failing on; a watch's download clears its
//!   row, whichever source the song finally came from;
//! * the queue jobs that failed (`failed_downloads`, `db/store/downloads.rs`): a
//!   pasted link, an album, a CSV row…; retrying one forgets it.
//!
//! A song that failed in both, or in several watches, shows once. A song some
//! watch holds a file for by now is left out (it isn't missing); one queued or
//! downloading again right now reads as `retrying`. The list is latest failure
//! first.
//!
//! The merge takes plain rows ([`MissingFailure`]), not the monitor's own types,
//! so this crate keeps depending only on `downtify-core`, `downtify-db` and
//! `downtify-sources`.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

/// One saved failure, from a watch or a failed queue job.
#[derive(Debug, Clone, Default)]
pub struct MissingFailure {
    /// The song's id (a watch's `track_id`, or a queue job's `song_id`).
    pub song_id: String,
    /// The song's title.
    pub name: String,
    /// The song's artists, already joined.
    pub artists: String,
    /// Why the last try failed.
    pub error: String,
    /// How many times it has failed.
    pub attempts: i64,
    /// When it first failed (UTC ISO-8601).
    pub first_failed_at: String,
    /// When it last failed (UTC ISO-8601).
    pub last_failed_at: String,
    /// The watch that failed (`0` for a failed queue job).
    pub playlist_id: i64,
    /// The song's row, for a failed queue job (the Queue retries it; a watch's
    /// song is tried again by checking the watch).
    pub song: Option<Value>,
}

/// One merged song while the two lists are being folded together.
struct Entry {
    song_id: String,
    name: String,
    artists: String,
    error: String,
    attempts: i64,
    first_failed_at: String,
    last_failed_at: String,
    watches: Vec<Value>,
    song: Option<Value>,
}

impl Entry {
    fn new(song_id: &str) -> Self {
        Entry {
            song_id: song_id.to_string(),
            name: String::new(),
            artists: String::new(),
            error: String::new(),
            attempts: 0,
            first_failed_at: String::new(),
            last_failed_at: String::new(),
            watches: Vec::new(),
            song: None,
        }
    }

    /// Fold one more failure in (the Python `_Entry.saw`).
    fn saw(&mut self, error: &str, first: &str, last: &str, attempts: i64) {
        self.attempts += attempts.max(1);
        if !first.is_empty()
            && (self.first_failed_at.is_empty() || first < self.first_failed_at.as_str())
        {
            self.first_failed_at = first.to_string();
        }
        if !last.is_empty() && last >= self.last_failed_at.as_str() {
            self.last_failed_at = last.to_string();
            if !error.is_empty() {
                self.error = error.to_string();
            }
        } else if !error.is_empty() && self.error.is_empty() {
            self.error = error.to_string();
        }
    }
}

/// Merge the two saved lists into one, latest failure first.
///
/// *watch_failures* are the `watch_failures` rows; only those of a watch in
/// *watches* (`{id: {id, name, kind}}`, the watches the asker may see) count.
/// *queue_failures* are the failed queue jobs the asker may see. *downloaded*
/// are the song ids some watch holds a file for (left out); *running* are the
/// song ids queued or downloading again right now (marked `retrying`).
pub fn still_missing(
    watch_failures: &[MissingFailure],
    watches: &HashMap<i64, Value>,
    queue_failures: &[MissingFailure],
    downloaded: &HashSet<String>,
    running: &HashSet<String>,
) -> Vec<Value> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    // The order a song first showed, so a stable latest-first sort keeps it.
    let mut order: Vec<String> = Vec::new();

    for row in watch_failures {
        if row.song_id.is_empty() || downloaded.contains(&row.song_id) {
            continue;
        }
        let Some(watch) = watches.get(&row.playlist_id) else {
            continue;
        };
        let entry = entries.entry(row.song_id.clone()).or_insert_with(|| {
            order.push(row.song_id.clone());
            Entry::new(&row.song_id)
        });
        if entry.name.is_empty() {
            entry.name = row.name.clone();
        }
        if entry.artists.is_empty() {
            entry.artists = row.artists.clone();
        }
        entry.saw(
            &row.error,
            &row.first_failed_at,
            &row.last_failed_at,
            row.attempts,
        );
        let id = watch.get("id");
        if !entry.watches.iter().any(|seen| seen.get("id") == id) {
            entry.watches.push(watch.clone());
        }
    }

    for row in queue_failures {
        if row.song_id.is_empty() || downloaded.contains(&row.song_id) {
            continue;
        }
        let song = row.song.clone().unwrap_or(Value::Null);
        let entry = entries.entry(row.song_id.clone()).or_insert_with(|| {
            order.push(row.song_id.clone());
            Entry::new(&row.song_id)
        });
        if entry.name.is_empty() {
            entry.name = first_text(&song, &["name", "title"]).unwrap_or_default();
        }
        if entry.artists.is_empty() {
            entry.artists = artists_of(&song);
        }
        entry.saw(&row.error, &row.last_failed_at, &row.last_failed_at, 1);
        entry.song = Some(song);
    }

    // Latest failure first, a stable sort keeping first-seen order on a tie.
    let mut ordered: Vec<&Entry> = order.iter().filter_map(|id| entries.get(id)).collect();
    ordered.sort_by(|a, b| b.last_failed_at.cmp(&a.last_failed_at));

    ordered
        .into_iter()
        .map(|entry| {
            json!({
                "song_id": entry.song_id,
                "name": entry.name,
                "artists": entry.artists,
                "error": entry.error,
                "attempts": entry.attempts,
                "first_failed_at": entry.first_failed_at,
                "last_failed_at": entry.last_failed_at,
                "watches": entry.watches,
                "song": entry.song,
                "retrying": running.contains(&entry.song_id),
            })
        })
        .collect()
}

/// The song's artists, joined with `, ` (`still_missing._artists`).
fn artists_of(song: &Value) -> String {
    let artists = song
        .get("artists")
        .filter(|value| !value.is_null())
        .or_else(|| song.get("artist"));
    match artists {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// The first non-empty string field among `keys`.
fn first_text(song: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        song.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(id: i64, name: &str) -> Value {
        json!({ "id": id, "name": name, "kind": "playlist" })
    }

    #[test]
    fn a_song_failing_in_two_places_shows_once() {
        let watches: HashMap<i64, Value> = [(1, watch(1, "Mix"))].into_iter().collect();
        let watch_failures = vec![MissingFailure {
            song_id: "t1".into(),
            name: "Song".into(),
            artists: "Artist".into(),
            error: "no match".into(),
            attempts: 2,
            first_failed_at: "2026-01-01T00:00:00Z".into(),
            last_failed_at: "2026-01-02T00:00:00Z".into(),
            playlist_id: 1,
            ..Default::default()
        }];
        let queue_failures = vec![MissingFailure {
            song_id: "t1".into(),
            error: "still no match".into(),
            last_failed_at: "2026-01-03T00:00:00Z".into(),
            song: Some(json!({ "name": "Song", "artists": ["Artist"] })),
            ..Default::default()
        }];
        let out = still_missing(
            &watch_failures,
            &watches,
            &queue_failures,
            &HashSet::new(),
            &HashSet::new(),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["attempts"], 3);
        assert_eq!(out[0]["error"], "still no match");
        assert_eq!(out[0]["last_failed_at"], "2026-01-03T00:00:00Z");
        assert_eq!(out[0]["name"], "Song");
        assert_eq!(out[0]["artists"], "Artist");
        assert_eq!(out[0]["watches"].as_array().unwrap().len(), 1);
        assert!(out[0]["song"].is_object());
    }

    #[test]
    fn a_held_or_unknown_watch_is_left_out() {
        let watches: HashMap<i64, Value> = [(1, watch(1, "Mix"))].into_iter().collect();
        let rows = vec![
            MissingFailure {
                song_id: "held".into(),
                playlist_id: 1,
                ..Default::default()
            },
            MissingFailure {
                song_id: "other-watch".into(),
                playlist_id: 99,
                ..Default::default()
            },
        ];
        let downloaded: HashSet<String> = ["held".to_string()].into_iter().collect();
        let out = still_missing(&rows, &watches, &[], &downloaded, &HashSet::new());
        assert!(out.is_empty());
    }

    #[test]
    fn a_running_song_is_marked_retrying_and_order_is_latest_first() {
        let watches: HashMap<i64, Value> = HashMap::new();
        let rows = vec![
            MissingFailure {
                song_id: "old".into(),
                last_failed_at: "2026-01-01T00:00:00Z".into(),
                ..Default::default()
            },
            MissingFailure {
                song_id: "new".into(),
                last_failed_at: "2026-02-01T00:00:00Z".into(),
                ..Default::default()
            },
        ];
        let running: HashSet<String> = ["old".to_string()].into_iter().collect();
        let out = still_missing(&[], &watches, &rows, &HashSet::new(), &running);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["song_id"], "new");
        assert_eq!(out[0]["retrying"], false);
        assert_eq!(out[1]["song_id"], "old");
        assert_eq!(out[1]["retrying"], true);
    }
}
