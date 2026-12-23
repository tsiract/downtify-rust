//! How far each watch has got: the progress rings (`RG-STEP-08`).
//!
//! Ports `downtify/monitor/watch_progress.py`. A watch's songs are split three
//! ways so the Monitor page can draw one ring per watch and one for the whole
//! tab:
//!
//! * `done` — in the library;
//! * `failed` — tried and failed (`watch_failures`): no source had them, and
//!   the watch tries them again later (see [`crate::retry_backoff`]);
//! * `to_go` — not tried yet: still in line.
//!
//! `total` is their sum. For an artist watch it counts the tracks of the
//! releases the watch downloads, out now (an announced release isn't counted
//! until its day); a release whose tracklist isn't read yet is counted by
//! `unread` instead. For a playlist it counts the playlist's tracks at its last
//! check.
//!
//! `repeats` is how many songs the watch downloaded more than once.
//!
//! Pure functions; `GET /api/monitor/progress` reads the database and the
//! library and calls them.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

/// Release states that need nothing more downloaded right now.
pub const NOTHING_TO_DO: [&str; 2] = ["complete", "upcoming"];

/// One ring: `{done, failed, to_go, total, unread}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// In the library.
    pub done: i64,
    /// Tried and failed.
    pub failed: i64,
    /// Still in line.
    pub to_go: i64,
    /// Their sum.
    pub total: i64,
    /// Releases whose tracklist isn't read yet (artist watches).
    pub unread: i64,
}

impl Progress {
    /// The ring as the endpoint shapes it.
    pub fn to_value(&self) -> Value {
        json!({
            "done": self.done,
            "failed": self.failed,
            "to_go": self.to_go,
            "total": self.total,
            "unread": self.unread,
        })
    }
}

/// `{done, failed, to_go, total, unread}`, every part kept within *total*: the
/// failures are only of what isn't done.
fn split(done: i64, failing: i64, total: i64, unread: i64) -> Progress {
    let total = total.max(0);
    let done = done.max(0).min(total);
    let failed = failing.max(0).min(total - done);
    Progress {
        done,
        failed,
        to_go: total - done - failed,
        total,
        unread: unread.max(0),
    }
}

/// An artist watch's progress: from its catalogue view (*releases*, as
/// [`crate::artist_catalogue::catalogue_view`] lists them) and how many of its
/// tracks are failing (*failing*).
pub fn artist_progress(releases: &[Value], failing: i64) -> Progress {
    let mut done = 0i64;
    let mut total = 0i64;
    let mut unread = 0i64;
    for release in releases {
        if !release
            .get("wanted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let state = release.get("state").and_then(Value::as_str).unwrap_or("");
        if state == "upcoming" {
            continue;
        }
        let size = release.get("total").and_then(Value::as_i64).unwrap_or(0);
        let have = release.get("have").and_then(Value::as_i64).unwrap_or(0);
        if size == 0 {
            if !NOTHING_TO_DO.contains(&state) {
                unread += 1;
            }
            continue;
        }
        total += size;
        done += have.min(size);
    }
    split(done, failing, total, unread)
}

/// A watched playlist's progress: *track_count* tracks at its last check,
/// *held* of them downloaded (or linked) by the watch, *failing* of them
/// failing.
pub fn playlist_progress(track_count: i64, held: i64, failing: i64) -> Progress {
    split(held, failing, track_count.max(held), 0)
}

/// The rings of several watches as one, `repeats` included.
pub fn add_up(rows: &[Value]) -> Value {
    const KEYS: [&str; 6] = ["done", "failed", "to_go", "total", "unread", "repeats"];
    let mut found = Map::new();
    for key in KEYS {
        let mut sum = 0i64;
        for row in rows {
            sum += row.get(key).and_then(Value::as_i64).unwrap_or(0);
        }
        found.insert(key.to_string(), Value::from(sum));
    }
    Value::Object(found)
}

/// `{watch id: songs downloaded more than once}` for the watches' current
/// targets (*watch_keys*, `{id: spotify_id}`): what a retargeted watch fetched
/// for its old target is history.
pub fn repeats_by_watch(
    repeats: &HashMap<(i64, String), i64>,
    watch_keys: &HashMap<i64, String>,
) -> HashMap<i64, i64> {
    watch_keys
        .iter()
        .map(|(watch_id, key)| {
            (
                *watch_id,
                repeats.get(&(*watch_id, key.clone())).copied().unwrap_or(0),
            )
        })
        .collect()
}

/// `{watch id: tracks it holds}` from the `downloaded_tracks` rows.
pub fn held_by_watch(associations: &[Value]) -> HashMap<i64, i64> {
    let mut found: HashMap<i64, i64> = HashMap::new();
    for row in associations {
        if let Some(watch_id) = row.get("playlist_id").and_then(Value::as_i64) {
            *found.entry(watch_id).or_insert(0) += 1;
        }
    }
    found
}

/// One ring as the endpoint lists it: `{id, kind, done, failed, to_go, total,
/// unread, repeats}`.
pub fn progress_row(watch_id: i64, kind: &str, part: Progress, repeats: i64) -> Value {
    json!({
        "id": watch_id,
        "kind": kind,
        "done": part.done,
        "failed": part.failed,
        "to_go": part.to_go,
        "total": part.total,
        "unread": part.unread,
        "repeats": repeats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_keeps_each_part_within_the_total() {
        // A failure can only be of what isn't done.
        let ring = split(3, 10, 5, 0);
        assert_eq!(ring.done, 3);
        assert_eq!(ring.failed, 2);
        assert_eq!(ring.to_go, 0);
        assert_eq!(ring.total, 5);
        // More done than the total is clamped down.
        let ring = split(9, 1, 5, 0);
        assert_eq!(ring.done, 5);
        assert_eq!(ring.failed, 0);
    }

    #[test]
    fn an_artist_ring_counts_the_releases_it_downloads() {
        let releases = vec![
            // A watched release, out, five tracks of seven.
            json!({"wanted": true, "state": "partly", "total": 7, "have": 5}),
            // An announced one isn't counted until its day.
            json!({"wanted": true, "state": "upcoming", "total": 4, "have": 0}),
            // A release the watch doesn't download isn't counted.
            json!({"wanted": false, "state": "missing", "total": 3, "have": 0}),
            // A tracklist not read yet is unread, not counted.
            json!({"wanted": true, "state": "missing", "total": 0, "have": 0}),
            // Complete: two of two, but a "nothing to do" state with no total
            // isn't an unread release either.
            json!({"wanted": true, "state": "complete", "total": 2, "have": 2}),
            json!({"wanted": true, "state": "complete", "total": 0, "have": 0}),
        ];
        let ring = artist_progress(&releases, 1);
        // total = 7 + 2 = 9, done = 5 + 2 = 7, failed = 1, to_go = 1.
        assert_eq!(ring.total, 9);
        assert_eq!(ring.done, 7);
        assert_eq!(ring.failed, 1);
        assert_eq!(ring.to_go, 1);
        assert_eq!(ring.unread, 1);
    }

    #[test]
    fn a_playlist_ring_takes_the_larger_of_its_count_and_what_it_holds() {
        let ring = playlist_progress(10, 4, 2);
        assert_eq!(ring.total, 10);
        assert_eq!(ring.done, 4);
        assert_eq!(ring.failed, 2);
        assert_eq!(ring.to_go, 4);
        // Held more than the last count: the count grows to hold them.
        let ring = playlist_progress(3, 5, 0);
        assert_eq!(ring.total, 5);
        assert_eq!(ring.done, 5);
    }

    #[test]
    fn the_rings_of_several_watches_add_up() {
        let rows = vec![
            json!({"done": 3, "failed": 1, "to_go": 2, "total": 6, "unread": 1, "repeats": 2}),
            json!({"done": 1, "failed": 0, "to_go": 0, "total": 1, "unread": 0}),
        ];
        let whole = add_up(&rows);
        assert_eq!(whole["done"], json!(4));
        assert_eq!(whole["failed"], json!(1));
        assert_eq!(whole["to_go"], json!(2));
        assert_eq!(whole["total"], json!(7));
        assert_eq!(whole["unread"], json!(1));
        assert_eq!(whole["repeats"], json!(2));
    }

    #[test]
    fn repeats_are_only_kept_for_the_current_target() {
        let mut repeats = HashMap::new();
        repeats.insert((1i64, "spotify:old".to_string()), 9i64);
        repeats.insert((1i64, "spotify:new".to_string()), 2i64);
        let mut keys = HashMap::new();
        keys.insert(1i64, "spotify:new".to_string());
        keys.insert(2i64, "spotify:none".to_string());
        let found = repeats_by_watch(&repeats, &keys);
        assert_eq!(found[&1], 2);
        assert_eq!(found[&2], 0);
    }

    #[test]
    fn held_tracks_are_counted_per_watch() {
        let rows = vec![
            json!({"playlist_id": 1, "filename": "a.mp3"}),
            json!({"playlist_id": 1, "filename": "b.mp3"}),
            json!({"playlist_id": 2, "filename": "a.mp3"}),
        ];
        let found = held_by_watch(&rows);
        assert_eq!(found[&1], 2);
        assert_eq!(found[&2], 1);
    }

    #[test]
    fn a_ring_row_carries_its_watch_and_kind() {
        let row = progress_row(7, "artist", split(1, 0, 2, 3), 4);
        assert_eq!(row["id"], json!(7));
        assert_eq!(row["kind"], json!("artist"));
        assert_eq!(row["total"], json!(2));
        assert_eq!(row["unread"], json!(3));
        assert_eq!(row["repeats"], json!(4));
    }
}
