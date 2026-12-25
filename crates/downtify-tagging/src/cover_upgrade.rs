//! Playlist and album pictures at the best size there is.
//!
//! A watched playlist's picture is saved beside its M3U, and an album's as
//! `cover.jpg` in its folder. Older downloads kept whatever size was asked
//! for then: Spotify's 300 px picture, or 320 px for a mix whose page only
//! listed that one. A saved picture is never swapped for a smaller copy of
//! the same picture (a bigger size that didn't answer this time); a new
//! picture on the service replaces the old one whatever its size.
//!
//! This module ports the decision half of
//! `downtify/playlists/cover_upgrade.py`. The records store, the
//! `save_watch_cover` writer and the **Check covers** / **Upgrade covers**
//! runner (`CoverRecords`, `save_watch_cover`, `CoverCheck`) still wait.

/// Replace the saved picture with the newly fetched one.
pub const REPLACE: &str = "replace";
/// Keep the saved picture.
pub const KEEP: &str = "keep";

/// Whether a newly fetched playlist picture replaces the saved one.
///
/// * Nothing saved, or the new one is bigger: replace.
/// * The same picture as recorded, not bigger: keep (a bigger size that
///   failed this time must not make the picture smaller).
/// * Another picture than recorded: replace, whatever its size — the
///   playlist got a new picture on its service.
/// * No record (saved before this was kept): a smaller one is kept, so a
///   picture is never made smaller on a guess; the same size replaces it,
///   as before.
pub fn decide(
    saved_px: i64,
    record_picture: Option<&str>,
    picture: &str,
    new_px: i64,
) -> &'static str {
    if saved_px <= 0 || new_px > saved_px {
        return REPLACE;
    }
    match record_picture {
        Some(recorded) => {
            if recorded == picture {
                KEEP
            } else {
                REPLACE
            }
        }
        None => {
            if new_px < saved_px {
                KEEP
            } else {
                REPLACE
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_smaller_answer_never_replaces_the_saved_picture() {
        // Mirrors `test_decide` (`tests/test_cover_upgrade.py`): the saved
        // size, the recorded picture (if any), the new size and the call.
        let cases: [(i64, Option<&str>, i64, &str); 7] = [
            (0, None, 300, REPLACE),         // nothing saved yet
            (320, None, 1280, REPLACE),      // bigger
            (1280, Some("a"), 640, KEEP),    // same picture, smaller
            (1280, Some("a"), 1280, KEEP),   // same picture, same size
            (1280, Some("b"), 640, REPLACE), // a new picture
            (1280, None, 640, KEEP),         // unknown: never smaller on a guess
            (640, None, 640, REPLACE),       // unknown, same size: as before
        ];
        for (saved, record, new, expected) in cases {
            assert_eq!(
                decide(saved, record, "a", new),
                expected,
                "saved={saved} new={new}"
            );
        }
    }
}
