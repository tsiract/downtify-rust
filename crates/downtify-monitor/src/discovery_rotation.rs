//! What happens to songs that leave a ListenBrainz discovery watch
//! (`RG-STEP-08`).
//!
//! Ports `downtify/monitor/discovery_rotation.py`. A watch of "my Weekly
//! Exploration" reads a new playlist every week, so its playlist always holds
//! this week's songs and last week's drop out. Their files stay in the library;
//! each watch decides what then happens to them ([`Mode`]):
//!
//! * `keep` (the default) — nothing: every song stays;
//! * `unless_kept` — after `weeks` out of the playlist a song goes to the music
//!   trash unless it was kept: liked, starred or rated, played at least
//!   [`KEEP_PLAYS`] times, or added to another playlist;
//! * `unless_played` — the same, but one play is enough to keep it.
//!
//! Whatever the mode, a song is only ever removed when this watch downloaded it
//! itself. [`DiscoveryRotation`] keeps, per watch, the mode, the weeks and when
//! each song left the playlist; [`decide`] is the pure verdict.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value, json};

use downtify_db::{AnyRow, Backend, Conn, Db, Result as DbResult, StoreGroup, Value as DbValue};

/// Keep every song that leaves (the default).
pub const MODE_KEEP: &str = "keep";
/// Trash one that wasn't kept once its weeks are up.
pub const MODE_UNLESS_KEPT: &str = "unless_kept";
/// The same, but one play keeps it.
pub const MODE_UNLESS_PLAYED: &str = "unless_played";
/// The modes a watch may be set to.
pub const MODES: [&str; 3] = [MODE_KEEP, MODE_UNLESS_KEPT, MODE_UNLESS_PLAYED];
/// Weeks a song stays after it left the playlist, by default.
pub const DEFAULT_WEEKS: i64 = 4;
/// The fewest weeks a watch may be set to.
pub const MIN_WEEKS: i64 = 1;
/// The most weeks a watch may be set to.
pub const MAX_WEEKS: i64 = 52;
/// Plays that keep a song in `unless_kept`.
pub const KEEP_PLAYS: i64 = 3;

/// [`decide`]: the song stays.
pub const KEEP: &str = "keep";
/// [`decide`]: the song goes to the music trash.
pub const TRASH: &str = "trash";
/// [`decide`]: Navidrome couldn't say this time; wait for the next run.
pub const WAIT: &str = "wait";

/// The row states of a song that left: out and waiting, kept, or trashed.
pub const STATE_OUT: &str = "out";
/// Kept for good.
pub const STATE_KEPT: &str = "kept";
/// Sent to the music trash.
pub const STATE_TRASHED: &str = "trashed";

/// The `discovery_options` and `discovery_left` tables of the monitor database.
pub const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS discovery_options (
    playlist_id INTEGER PRIMARY KEY,
    mode TEXT NOT NULL DEFAULT 'keep',
    weeks INTEGER NOT NULL DEFAULT 4,
    FOREIGN KEY (playlist_id)
        REFERENCES monitored_playlists(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS discovery_left (
    playlist_id INTEGER NOT NULL,
    track_id TEXT NOT NULL,
    filename TEXT NOT NULL DEFAULT '',
    left_at TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'out',
    reason TEXT NOT NULL DEFAULT '',
    decided_at TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (playlist_id, track_id),
    FOREIGN KEY (playlist_id)
        REFERENCES monitored_playlists(id) ON DELETE CASCADE
);
";

/// What Navidrome says about a song, when it is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Navidrome {
    /// Navidrome is set up but couldn't tell about the song this time.
    Unknown,
    /// What it said.
    Known {
        /// Plays it counts (Downtify's own app and, in Navidrome, Symfonium
        /// and the rest).
        plays: i64,
        /// Whether the song is starred.
        starred: bool,
        /// Its rating, 0 when unrated.
        rating: i64,
    },
}

/// What is known about one song that left the playlist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SongFacts {
    /// This watch fetched the audio itself (not only linked a song the library
    /// had).
    pub downloaded_here: bool,
    /// Whether the song was liked.
    pub liked: bool,
    /// Another playlist, watch or account holds the file.
    pub held_elsewhere: bool,
    /// Plays in Downtify (its players and Subsonic apps).
    pub downtify_plays: i64,
    /// `None` when Navidrome isn't set up.
    pub navidrome: Option<Navidrome>,
}

/// A requested mode, cleaned: one of [`MODES`], else `''`.
pub fn clean_mode(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.trim().to_lowercase(),
        Value::Null => String::new(),
        other => other.to_string().trim().to_lowercase(),
    };
    if MODES.contains(&text.as_str()) {
        text
    } else {
        String::new()
    }
}

/// A requested period in weeks, kept within [`MIN_WEEKS`]..=[`MAX_WEEKS`] and
/// never a bool, else `None`.
pub fn clean_weeks(value: &Value) -> Option<i64> {
    let weeks = match value {
        Value::Bool(_) => None,
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }?;
    (MIN_WEEKS..=MAX_WEEKS).contains(&weeks).then_some(weeks)
}

/// `(KEEP | TRASH | WAIT, reason)` for a song whose weeks out of the playlist
/// are over.
pub fn decide(mode: &str, facts: &SongFacts) -> (&'static str, &'static str) {
    if !matches!(mode, MODE_UNLESS_KEPT | MODE_UNLESS_PLAYED) {
        return (KEEP, "keep_all");
    }
    if !facts.downloaded_here {
        return (KEEP, "not_downloaded_here");
    }
    if facts.liked {
        return (KEEP, "liked");
    }
    if facts.held_elsewhere {
        return (KEEP, "elsewhere");
    }
    let navidrome = match &facts.navidrome {
        None => Navidrome::Known {
            plays: 0,
            starred: false,
            rating: 0,
        },
        Some(Navidrome::Unknown) => return (WAIT, "navidrome_unknown"),
        Some(known) => known.clone(),
    };
    let Navidrome::Known {
        plays,
        starred,
        rating,
    } = navidrome
    else {
        unreachable!("the unknown arm already returned");
    };
    if starred {
        return (KEEP, "starred");
    }
    if rating > 0 {
        return (KEEP, "rated");
    }
    let plays = facts.downtify_plays.max(plays);
    let needed = if mode == MODE_UNLESS_PLAYED {
        1
    } else {
        KEEP_PLAYS
    };
    if plays >= needed {
        return (KEEP, "played");
    }
    (TRASH, "not_kept")
}

/// Each discovery watch's choice and the songs that left it.
#[derive(Clone)]
pub struct DiscoveryRotation {
    db: Db,
}

impl DiscoveryRotation {
    /// A rotation over *db*.
    pub fn new(db: Db) -> Self {
        DiscoveryRotation { db }
    }

    /// The `monitor` group connection.
    pub async fn conn(&self) -> DbResult<Conn> {
        self.db.conn(StoreGroup::Monitor).await
    }

    /// Create the tables when they are missing. On the server backend the
    /// migrations own the schema, so only the SQLite DDL runs here.
    pub async fn ensure_schema(&self) -> DbResult<()> {
        if self.db.backend() == Backend::Sqlite {
            self.conn().await?.execute_script(SQLITE_SCHEMA).await?;
        }
        Ok(())
    }

    /// The watch's choice: `{mode, weeks}`.
    pub async fn options(&self, playlist_id: i64) -> DbResult<Value> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT mode, weeks FROM discovery_options WHERE playlist_id = ?",
                &[DbValue::int(playlist_id)],
            )
            .await?;
        let Some(row) = row else {
            return Ok(json!({"mode": MODE_KEEP, "weeks": DEFAULT_WEEKS}));
        };
        let mode = clean_mode(&Value::from(row.text("mode")?));
        let weeks = clean_weeks(&Value::from(row.i64("weeks")?));
        Ok(json!({
            "mode": if mode.is_empty() { MODE_KEEP } else { mode.as_str() },
            "weeks": weeks.unwrap_or(DEFAULT_WEEKS),
        }))
    }

    /// Set the watch's choice (an unknown mode or out-of-range period leaves
    /// the current one). Returns the new `{mode, weeks}`.
    pub async fn set_options(
        &self,
        playlist_id: i64,
        mode: Option<&Value>,
        weeks: Option<&Value>,
    ) -> DbResult<Value> {
        let current = self.options(playlist_id).await?;
        let chosen_mode = mode
            .map(clean_mode)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| {
                current
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or(MODE_KEEP)
                    .to_string()
            });
        let chosen_weeks = weeks.and_then(clean_weeks).unwrap_or_else(|| {
            current
                .get("weeks")
                .and_then(Value::as_i64)
                .unwrap_or(DEFAULT_WEEKS)
        });
        self.conn()
            .await?
            .execute(
                "INSERT INTO discovery_options (playlist_id, mode, weeks) \
                 VALUES (?, ?, ?) ON CONFLICT (playlist_id) DO UPDATE SET \
                 mode = excluded.mode, weeks = excluded.weeks",
                &[
                    DbValue::int(playlist_id),
                    DbValue::text(&chosen_mode),
                    DbValue::int(chosen_weeks),
                ],
            )
            .await?;
        Ok(json!({"mode": chosen_mode, "weeks": chosen_weeks}))
    }

    /// After a check: songs of *known* (track id → file) not in *current* left
    /// the playlist now (unless they already had); a song back in the playlist
    /// is no longer out. How many left now.
    pub async fn note_check(
        &self,
        playlist_id: i64,
        current: &[String],
        known: &HashMap<String, String>,
        now: Option<DateTime<Utc>>,
    ) -> DbResult<i64> {
        let stamp = downtify_db::time::format_iso(now.unwrap_or_else(Utc::now));
        let current_set: std::collections::HashSet<&String> = current.iter().collect();
        let conn = self.conn().await?;
        if !current.is_empty() {
            let marks = vec!["?"; current.len()].join(",");
            let mut args = vec![DbValue::int(playlist_id)];
            args.extend(current.iter().map(DbValue::text));
            conn.execute(
                &format!(
                    "DELETE FROM discovery_left WHERE playlist_id = ? \
                     AND state IN ('out', 'trashed') AND track_id IN ({marks})"
                ),
                &args,
            )
            .await?;
        }
        let mut left = 0i64;
        for (track_id, filename) in known {
            if current_set.contains(track_id) || filename.is_empty() {
                continue;
            }
            let changed = conn
                .execute(
                    "INSERT INTO discovery_left \
                     (playlist_id, track_id, filename, left_at) \
                     VALUES (?, ?, ?, ?) \
                     ON CONFLICT (playlist_id, track_id) DO NOTHING",
                    &[
                        DbValue::int(playlist_id),
                        DbValue::text(track_id),
                        DbValue::text(filename),
                        DbValue::text(&stamp),
                    ],
                )
                .await?;
            left += changed as i64;
        }
        Ok(left)
    }

    /// Songs out for at least *weeks* and not decided yet.
    pub async fn due(
        &self,
        playlist_id: i64,
        weeks: i64,
        now: Option<DateTime<Utc>>,
    ) -> DbResult<Vec<Value>> {
        let cutoff =
            downtify_db::time::format_iso(now.unwrap_or_else(Utc::now) - Duration::weeks(weeks));
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT track_id, filename, left_at FROM discovery_left \
                 WHERE playlist_id = ? AND state = 'out' AND left_at <= ? \
                 ORDER BY left_at, track_id",
                &[DbValue::int(playlist_id), DbValue::text(cutoff)],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(json!({
                    "track_id": row.text("track_id")?,
                    "filename": row.text("filename")?,
                    "left_at": row.text("left_at")?,
                }))
            })
            .collect()
    }

    /// Move *track_ids* to *state*, with a reason.
    pub async fn mark(
        &self,
        playlist_id: i64,
        track_ids: &[String],
        state: &str,
        reason: &str,
    ) -> DbResult<()> {
        if track_ids.is_empty() {
            return Ok(());
        }
        let stamp = downtify_db::time::now_iso();
        let conn = self.conn().await?;
        for track_id in track_ids {
            conn.execute(
                "UPDATE discovery_left SET state = ?, reason = ?, decided_at = ? \
                 WHERE playlist_id = ? AND track_id = ?",
                &[
                    DbValue::text(state),
                    DbValue::text(reason),
                    DbValue::text(&stamp),
                    DbValue::int(playlist_id),
                    DbValue::text(track_id),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// `{out, kept, trashed}` counts for the watch.
    pub async fn summary(&self, playlist_id: i64) -> DbResult<Value> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT state, COUNT(*) AS n FROM discovery_left \
                 WHERE playlist_id = ? GROUP BY state",
                &[DbValue::int(playlist_id)],
            )
            .await?;
        let mut counts = Map::new();
        counts.insert(STATE_OUT.to_string(), Value::from(0i64));
        counts.insert(STATE_KEPT.to_string(), Value::from(0i64));
        counts.insert(STATE_TRASHED.to_string(), Value::from(0i64));
        for row in &rows {
            counts.insert(row.text("state")?, Value::from(row.i64("n")?));
        }
        Ok(Value::Object(counts))
    }

    /// Whether the watch fetched *track_id*'s audio itself.
    pub async fn downloaded_here(&self, playlist_id: i64, track_id: &str) -> DbResult<bool> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT 1 FROM watch_events WHERE playlist_id = ? \
                 AND track_id = ? AND outcome = 'downloaded' LIMIT 1",
                &[DbValue::int(playlist_id), DbValue::text(track_id)],
            )
            .await?;
        Ok(row.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MonitorStore;
    use crate::watch::{ALL_RELEASE_TYPES, KIND_PLAYLIST};
    use downtify_db::DatabaseSettings;

    fn facts(downloaded: bool) -> SongFacts {
        SongFacts {
            downloaded_here: downloaded,
            ..SongFacts::default()
        }
    }

    #[test]
    fn a_mode_is_one_of_the_three_or_nothing() {
        assert_eq!(clean_mode(&json!("KEEP")), "keep");
        assert_eq!(clean_mode(&json!("unless_kept")), "unless_kept");
        assert_eq!(clean_mode(&json!("nonsense")), "");
        assert_eq!(clean_mode(&json!(null)), "");
    }

    #[test]
    fn a_period_is_kept_within_range_and_never_a_bool() {
        assert_eq!(clean_weeks(&json!(4)), Some(4));
        assert_eq!(clean_weeks(&json!("12")), Some(12));
        assert_eq!(clean_weeks(&json!(0)), None);
        assert_eq!(clean_weeks(&json!(99)), None);
        assert_eq!(clean_weeks(&json!(true)), None);
        assert_eq!(clean_weeks(&json!("soon")), None);
    }

    #[test]
    fn the_keep_mode_keeps_everything() {
        let (verdict, reason) = decide(MODE_KEEP, &facts(true));
        assert_eq!((verdict, reason), (KEEP, "keep_all"));
    }

    #[test]
    fn a_song_not_downloaded_here_is_kept() {
        let (verdict, reason) = decide(MODE_UNLESS_KEPT, &facts(false));
        assert_eq!((verdict, reason), (KEEP, "not_downloaded_here"));
    }

    #[test]
    fn a_liked_or_held_song_is_kept() {
        let mut liked = facts(true);
        liked.liked = true;
        assert_eq!(decide(MODE_UNLESS_KEPT, &liked), (KEEP, "liked"));

        let mut held = facts(true);
        held.held_elsewhere = true;
        assert_eq!(decide(MODE_UNLESS_KEPT, &held), (KEEP, "elsewhere"));
    }

    #[test]
    fn navidrome_that_cannot_say_makes_the_song_wait() {
        let mut waiting = facts(true);
        waiting.navidrome = Some(Navidrome::Unknown);
        assert_eq!(
            decide(MODE_UNLESS_KEPT, &waiting),
            (WAIT, "navidrome_unknown")
        );
    }

    #[test]
    fn a_starred_or_rated_song_is_kept() {
        let mut starred = facts(true);
        starred.navidrome = Some(Navidrome::Known {
            plays: 0,
            starred: true,
            rating: 0,
        });
        assert_eq!(decide(MODE_UNLESS_KEPT, &starred), (KEEP, "starred"));

        let mut rated = facts(true);
        rated.navidrome = Some(Navidrome::Known {
            plays: 0,
            starred: false,
            rating: 4,
        });
        assert_eq!(decide(MODE_UNLESS_KEPT, &rated), (KEEP, "rated"));
    }

    #[test]
    fn enough_plays_keep_a_song_and_a_few_do_not() {
        // The plain mode needs three plays; one play keeps it in the other.
        let mut few = facts(true);
        few.downtify_plays = 1;
        assert_eq!(decide(MODE_UNLESS_KEPT, &few), (TRASH, "not_kept"));
        assert_eq!(decide(MODE_UNLESS_PLAYED, &few), (KEEP, "played"));

        // Navidrome's own plays count as well as Downtify's.
        let mut navidrome = facts(true);
        navidrome.navidrome = Some(Navidrome::Known {
            plays: 3,
            starred: false,
            rating: 0,
        });
        assert_eq!(decide(MODE_UNLESS_KEPT, &navidrome), (KEEP, "played"));
    }

    struct TempDb {
        dir: std::path::PathBuf,
        watches: MonitorStore,
        rotation: DiscoveryRotation,
    }

    impl TempDb {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-discovery-rotation-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
            let watches = MonitorStore::new(db.clone());
            watches.ensure_schema().await.unwrap();
            let rotation = DiscoveryRotation::new(db);
            rotation.ensure_schema().await.unwrap();
            TempDb {
                dir,
                watches,
                rotation,
            }
        }

        async fn watch(&self, key: &str) -> i64 {
            self.watches
                .add_playlist(
                    key,
                    "Weekly",
                    "https://listenbrainz.org/explore",
                    10080,
                    KIND_PLAYLIST,
                    ALL_RELEASE_TYPES,
                    false,
                    0,
                )
                .await
                .unwrap()
                .id
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn the_options_default_then_round_trip() {
        let temp = TempDb::new("options").await;
        let watch = temp.watch("listenbrainz:1").await;
        let defaults = temp.rotation.options(watch).await.unwrap();
        assert_eq!(defaults["mode"], json!("keep"));
        assert_eq!(defaults["weeks"], json!(DEFAULT_WEEKS));

        let set = temp
            .rotation
            .set_options(watch, Some(&json!("unless_played")), Some(&json!(6)))
            .await
            .unwrap();
        assert_eq!(set["mode"], json!("unless_played"));
        assert_eq!(set["weeks"], json!(6));

        // An unknown mode and an out-of-range period leave the choice as is.
        let kept = temp
            .rotation
            .set_options(watch, Some(&json!("nonsense")), Some(&json!(999)))
            .await
            .unwrap();
        assert_eq!(kept["mode"], json!("unless_played"));
        assert_eq!(kept["weeks"], json!(6));
    }

    #[tokio::test]
    async fn a_song_leaving_and_coming_back_is_noted() {
        let temp = TempDb::new("leaving").await;
        let watch = temp.watch("listenbrainz:1").await;
        let known = HashMap::from([
            ("t1".to_string(), "one.mp3".to_string()),
            ("t2".to_string(), "two.mp3".to_string()),
        ]);
        // Only t2 is still in the playlist: t1 left.
        assert_eq!(
            temp.rotation
                .note_check(watch, &["t2".to_string()], &known, None)
                .await
                .unwrap(),
            1
        );
        // A second check finds it already recorded.
        assert_eq!(
            temp.rotation
                .note_check(watch, &["t2".to_string()], &known, None)
                .await
                .unwrap(),
            0
        );
        let summary = temp.rotation.summary(watch).await.unwrap();
        assert_eq!(summary[STATE_OUT], json!(1));

        // t1 back in the playlist is no longer out.
        temp.rotation
            .note_check(watch, &["t1".to_string(), "t2".to_string()], &known, None)
            .await
            .unwrap();
        assert_eq!(
            temp.rotation.summary(watch).await.unwrap()[STATE_OUT],
            json!(0)
        );
    }

    #[tokio::test]
    async fn a_song_is_due_only_after_its_weeks_and_can_be_marked() {
        let temp = TempDb::new("due").await;
        let watch = temp.watch("listenbrainz:1").await;
        let known = HashMap::from([("t1".to_string(), "one.mp3".to_string())]);
        temp.rotation
            .note_check(watch, &[], &known, None)
            .await
            .unwrap();
        // Just left: not due for a fortnight yet.
        assert!(temp.rotation.due(watch, 2, None).await.unwrap().is_empty());
        // Three weeks later it is due.
        let later = Utc::now() + Duration::weeks(3);
        let due = temp.rotation.due(watch, 2, Some(later)).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["track_id"], json!("t1"));

        temp.rotation
            .mark(watch, &["t1".to_string()], STATE_TRASHED, "not_kept")
            .await
            .unwrap();
        assert_eq!(
            temp.rotation.summary(watch).await.unwrap()[STATE_TRASHED],
            json!(1)
        );
        // A trashed song is not due again.
        assert!(
            temp.rotation
                .due(watch, 2, Some(later))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_song_the_watch_downloaded_here_is_known() {
        use crate::watch_history::OUTCOME_DOWNLOADED;
        let temp = TempDb::new("here").await;
        let watch = temp.watch("listenbrainz:1").await;
        assert!(!temp.rotation.downloaded_here(watch, "t1").await.unwrap());
        temp.watches
            .history()
            .record_added(
                watch,
                "t1",
                Some("one.mp3"),
                OUTCOME_DOWNLOADED,
                "youtube",
                false,
            )
            .await
            .unwrap();
        assert!(temp.rotation.downloaded_here(watch, "t1").await.unwrap());
    }
}
