//! The names playlists had on their service when last fetched (`RG-STEP-08`).
//!
//! A watch's check reads a playlist's songs, and the same response carries the
//! playlist's current name. Fetching only the songs keeps that name here, so
//! the check can notice the playlist was renamed on its service without asking
//! the service a second time.
//!
//! This ports `downtify/playlists/names.py`.

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};

/// Enough for every watch of a large library; the oldest go first.
const LIMIT: usize = 5000;

/// A noted name, keyed by `(service, playlist_id)`, with the insertion order
/// kept so the oldest is dropped first (Python's `OrderedDict`).
#[derive(Default)]
struct Names {
    values: HashMap<(String, String), String>,
    order: VecDeque<(String, String)>,
}

impl Names {
    /// Note *name* as a playlist's current name on its service.
    ///
    /// Nothing is kept for an empty name, or one that is just the id (what the
    /// fetchers fall back to when the service gave no name).
    fn remember(&mut self, service: &str, playlist_id: &str, name: &str) {
        let clean = name.trim();
        let pid = playlist_id.trim();
        if clean.is_empty() || pid.is_empty() || clean == pid {
            return;
        }
        let key = (service.to_string(), pid.to_string());
        if self.values.insert(key.clone(), clean.to_string()).is_none() {
            self.order.push_back(key);
            while self.order.len() > LIMIT {
                if let Some(oldest) = self.order.pop_front() {
                    self.values.remove(&oldest);
                }
            }
        }
    }

    /// The name last noted for the playlist, `""` when none.
    fn seen(&self, service: &str, playlist_id: &str) -> String {
        let key = (service.to_string(), playlist_id.trim().to_string());
        self.values.get(&key).cloned().unwrap_or_default()
    }
}

static NAMES: LazyLock<Mutex<Names>> = LazyLock::new(|| Mutex::new(Names::default()));

/// Note *name* as playlist *playlist_id*'s current name on *service*.
pub fn remember(service: &str, playlist_id: &str, name: &str) {
    if let Ok(mut names) = NAMES.lock() {
        names.remember(service, playlist_id, name);
    }
}

/// The name last noted for the playlist, `""` when none.
pub fn seen(service: &str, playlist_id: &str) -> String {
    NAMES
        .lock()
        .map(|names| names.seen(service, playlist_id))
        .unwrap_or_default()
}

/// Drop every noted name (tests).
pub fn forget_all() {
    if let Ok(mut names) = NAMES.lock() {
        names.values.clear();
        names.order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_noted_name_is_read_back_per_service_and_playlist() {
        let mut names = Names::default();
        names.remember("spotify", "pl-1", "My Mix");
        assert_eq!(names.seen("spotify", "pl-1"), "My Mix");
        // The key is per service and per playlist.
        assert_eq!(names.seen("youtube_music", "pl-1"), "");
        assert_eq!(names.seen("spotify", "pl-2"), "");
    }

    #[test]
    fn a_blank_name_or_one_that_is_just_the_id_is_not_kept() {
        let mut names = Names::default();
        names.remember("spotify", "pl-blank", "   ");
        names.remember("spotify", "pl-id", "pl-id");
        assert_eq!(names.seen("spotify", "pl-blank"), "");
        assert_eq!(names.seen("spotify", "pl-id"), "");
    }

    #[test]
    fn a_renamed_playlist_reports_its_newest_name() {
        let mut names = Names::default();
        names.remember("deezer", "dz-1", "Old Name");
        names.remember("deezer", "dz-1", "New Name");
        assert_eq!(names.seen("deezer", "dz-1"), "New Name");
        // A re-noted name is not queued twice.
        assert_eq!(names.order.len(), 1);
    }

    #[test]
    fn the_oldest_name_is_evicted_past_the_limit() {
        let mut names = Names::default();
        for index in 0..LIMIT + 1 {
            names.remember("spotify", &format!("pl-{index}"), "A Name");
        }
        assert_eq!(names.values.len(), LIMIT);
        // The very first one is gone; the rest stay.
        assert_eq!(names.seen("spotify", "pl-0"), "");
        assert_eq!(names.seen("spotify", &format!("pl-{LIMIT}")), "A Name");
    }

    #[test]
    fn the_global_store_keeps_and_forgets_a_name() {
        remember("spotify", "pl-global", "Global Mix");
        assert_eq!(seen("spotify", "pl-global"), "Global Mix");
        forget_all();
        assert_eq!(seen("spotify", "pl-global"), "");
    }
}
