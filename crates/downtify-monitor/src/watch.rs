//! The watch model and when its next check is due (`RULE-24`, `OPS-08`).
//!
//! A watch is one row of `monitored_playlists`: a public playlist or an
//! artist's discography a user asked Downtify to keep in sync. This module
//! owns the model ([`MonitoredPlaylist`]), the service a watch was added from
//! ([`watch_source`], read off its URL), the kinds of release an artist watch
//! downloads ([`normalize_release_types`], [`release_type_of`]) and the
//! scheduling: [`next_due_at`] and [`is_due`].
//!
//! Scheduling is `last_checked + interval`, except that an interval which is a
//! whole number of days (daily, weekly, every two weeks, monthly) is snapped to
//! `DOWNTIFY_MONITOR_SYNC_TIME` (`HH:MM`, local) when that is set, so every
//! day-or-longer watch syncs at the same configured hour instead of at whatever
//! time it was added. The anchor is read from the environment at call time, not
//! cached, so a typo is never baked in for the process's lifetime.
//!
//! This ports the `MonitoredPlaylist` model and the `_next_due_at` / `_is_due`
//! scheduler from `downtify/monitor/core.py`.

use std::sync::LazyLock;

use chrono::{DateTime, Local, LocalResult, TimeDelta, TimeZone, Utc};
use regex::Regex;
use serde_json::{Map, Value};

/// Seconds between monitor sweeps ([`MONITOR_LOOP_INTERVAL`], `OPS-08`).
pub const MONITOR_LOOP_INTERVAL: u64 = 60;
/// Seconds between filesystem reconciliation sweeps (`OPS-09`).
pub const RECONCILE_LOOP_INTERVAL: u64 = 3600;
/// Minutes in a day: the interval a whole-day snap applies to.
pub const MINUTES_PER_DAY: i64 = 1440;
/// How long the scheduler spends downloading for one watch before it moves on
/// to the next. The scheduler checks watches one at a time, so a big backfill
/// or a slow source would otherwise hold up every other watch for hours. The
/// watch stays due and carries on at the next sweep.
pub const WATCH_CHECK_BUDGET_SECONDS: u64 = 30 * 60;

/// The environment variable holding the local `HH:MM` a whole-day watch syncs
/// at.
pub const SYNC_TIME_ENV_VAR: &str = "DOWNTIFY_MONITOR_SYNC_TIME";

/// A watch that follows a playlist's tracks.
pub const KIND_PLAYLIST: &str = "playlist";
/// A watch that follows an artist's discography for new releases.
pub const KIND_ARTIST: &str = "artist";
/// A podcast watch. `spotify_id` (the watch table's generic unique-key column)
/// holds the show's RSS feed URL for this kind - there is no Spotify id
/// involved.
pub const KIND_PODCAST: &str = "podcast";

/// A watch added from a Spotify link (also the fallback for anything else).
pub const SOURCE_SPOTIFY: &str = "spotify";
/// A watch added from a YouTube Music link.
pub const SOURCE_YOUTUBE_MUSIC: &str = "youtube_music";
/// A watch added from a Deezer link.
pub const SOURCE_DEEZER: &str = "deezer";
/// A watch added from a MusicBrainz artist link.
pub const SOURCE_MUSICBRAINZ: &str = "musicbrainz";
/// A watch added from a ListenBrainz link.
pub const SOURCE_LISTENBRAINZ: &str = "listenbrainz";

/// The `spotify_id` prefix a Deezer playlist watch is stored under: Deezer's
/// playlist ids are bare numbers, so they are namespaced.
pub const DEEZER_PLAYLIST_PREFIX: &str = "deezer:playlist:";
/// The `spotify_id` prefix of an artist watch followed through MusicBrainz
/// alone (a YouTube Music channel id otherwise).
pub const MUSICBRAINZ_ARTIST_PREFIX: &str = "musicbrainz:artist:";
/// The `spotify_id` prefix a ListenBrainz watch is stored under.
pub const LISTENBRAINZ_KEY_PREFIX: &str = "listenbrainz:";

/// A whole album release.
pub const RELEASE_ALBUM: &str = "album";
/// A single release.
pub const RELEASE_SINGLE: &str = "single";
/// An EP release.
pub const RELEASE_EP: &str = "ep";
/// The release kinds a watch stores, in this order (YouTube Music's own
/// `Album` / `Single` / `EP` split).
pub const RELEASE_TYPES: [&str; 3] = [RELEASE_ALBUM, RELEASE_SINGLE, RELEASE_EP];
/// Every release kind, as the stored default.
pub const ALL_RELEASE_TYPES: &str = "album,single,ep";

static MUSICBRAINZ_ARTIST_PAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^\s*(?:https?://)?(?:[a-z]+\.)?musicbrainz\.org/artist/",
        r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})",
        r"(?:[/?#].*)?\s*$",
    ))
    .expect("valid regex")
});

static LISTENBRAINZ_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^https?://(?:www\.|beta\.)?listenbrainz\.org/(?:",
        r"playlist/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}",
        r"|user/[A-Za-z0-9_.@+-]{1,64}/recommendations)/?",
    ))
    .expect("valid regex")
});

/// The watch key of an artist followed through MusicBrainz alone.
pub fn musicbrainz_artist_key(artist_id: &str) -> String {
    format!("{MUSICBRAINZ_ARTIST_PREFIX}{artist_id}")
}

/// The MusicBrainz artist id of a MusicBrainz-only artist watch's key, else
/// `""` (the key is a YouTube Music channel id).
pub fn musicbrainz_artist_of(watch_key: &str) -> String {
    watch_key
        .strip_prefix(MUSICBRAINZ_ARTIST_PREFIX)
        .unwrap_or("")
        .to_string()
}

/// The MusicBrainz artist id of an artist page link, else `None`.
fn musicbrainz_artist_id(url: &str) -> Option<String> {
    MUSICBRAINZ_ARTIST_PAGE
        .captures(url)
        .map(|found| found[1].to_lowercase())
}

/// Whether *url* is a ListenBrainz playlist or recommendation link.
fn is_listenbrainz_url(url: &str) -> bool {
    LISTENBRAINZ_URL.is_match(url.trim())
}

/// The service a watch was added from, read off the URL it was added with.
///
/// Anything that isn't a YouTube Music, Deezer, MusicBrainz or ListenBrainz
/// URL is Spotify, which is what every watch was before the other services
/// existed, so older rows need no migration.
pub fn watch_source(url: &str) -> &'static str {
    if downtify_sources::urls::parse_youtube_url(url).is_some() {
        return SOURCE_YOUTUBE_MUSIC;
    }
    if downtify_sources::deezer::parse_deezer_url(url).is_some() {
        return SOURCE_DEEZER;
    }
    if musicbrainz_artist_id(url).is_some() {
        return SOURCE_MUSICBRAINZ;
    }
    if is_listenbrainz_url(url) {
        return SOURCE_LISTENBRAINZ;
    }
    SOURCE_SPOTIFY
}

/// The key (`spotify_id` column) a playlist watch is stored under: the
/// playlist's own id, namespaced for Deezer and ListenBrainz, whose ids are
/// not unique on their own.
pub fn playlist_watch_key(source: &str, playlist_id: &str) -> String {
    match source {
        SOURCE_DEEZER => format!("{DEEZER_PLAYLIST_PREFIX}{playlist_id}"),
        SOURCE_LISTENBRAINZ => {
            let rest = playlist_id
                .strip_prefix(LISTENBRAINZ_KEY_PREFIX)
                .unwrap_or(playlist_id);
            format!("{LISTENBRAINZ_KEY_PREFIX}{rest}")
        }
        _ => playlist_id.to_string(),
    }
}

/// *value* (a JSON array or a comma-separated string) as the stored form: the
/// known release types it names, in [`RELEASE_TYPES`] order. `""` when it names
/// none - callers treat that as invalid rather than silently watching nothing.
pub fn normalize_release_types(value: &Value) -> String {
    let items: Vec<String> = match value {
        Value::String(text) => text.split(',').map(str::to_string).collect(),
        Value::Array(rows) => rows
            .iter()
            .map(|row| match row {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => return String::new(),
    };
    let wanted: Vec<String> = items
        .iter()
        .map(|item| item.trim().to_lowercase())
        .collect();
    RELEASE_TYPES
        .iter()
        .filter(|kind| wanted.iter().any(|item| item == *kind))
        .copied()
        .collect::<Vec<_>>()
        .join(",")
}

/// The [`RELEASE_TYPES`] entry of a discography release. YouTube Music labels
/// each one `Album`, `Single` or `EP`; anything else (or no label) counts as an
/// album, which is what the albums shelf defaults to.
pub fn release_type_of(album: &Value) -> &'static str {
    let label = album
        .get("release_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    release_type_label(label)
}

/// The stored type of a release label: `single` or `ep` when the catalogue says
/// so (case- and space-insensitively), an `album` for anything else.
pub fn release_type_label(label: &str) -> &'static str {
    let text = label.trim().to_lowercase();
    if text == RELEASE_SINGLE {
        RELEASE_SINGLE
    } else if text == RELEASE_EP {
        RELEASE_EP
    } else {
        RELEASE_ALBUM
    }
}

/// Parse `DOWNTIFY_MONITOR_SYNC_TIME`'s `HH:MM` (24h, local). `None` when
/// unset, empty or malformed, in which case scheduling falls back to the plain
/// `last_checked + interval` behavior.
pub fn parse_anchor(raw: &str) -> Option<(u32, u32)> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let (hour_str, minute_str) = text.split_once(':').unwrap_or((text, ""));
    let hour: u32 = hour_str.trim().parse().ok()?;
    let minute: u32 = if minute_str.is_empty() {
        0
    } else {
        minute_str.trim().parse().ok()?
    };
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

/// [`SYNC_TIME_ENV_VAR`] read and parsed at call time.
fn sync_anchor_time() -> Option<(u32, u32)> {
    parse_anchor(&std::env::var(SYNC_TIME_ENV_VAR).unwrap_or_default())
}

/// When *last*'s next check is due, snapping whole-day intervals to
/// [`sync_anchor_time`].
pub fn next_due_at(last: DateTime<Utc>, interval_minutes: i64) -> DateTime<Utc> {
    next_due_at_anchored(last, interval_minutes, sync_anchor_time())
}

/// [`next_due_at`] with the anchor given, rather than read from the
/// environment: the pure half the tests drive.
pub fn next_due_at_anchored(
    last: DateTime<Utc>,
    interval_minutes: i64,
    anchor: Option<(u32, u32)>,
) -> DateTime<Utc> {
    let due = last + TimeDelta::minutes(interval_minutes);
    if interval_minutes % MINUTES_PER_DAY != 0 {
        return due;
    }
    let Some((hour, minute)) = anchor else {
        return due;
    };
    let local_due = due.with_timezone(&Local);
    let Some(naive) = local_due.date_naive().and_hms_opt(hour, minute, 0) else {
        return due;
    };
    // A local time that doesn't exist or is repeated (a DST change) falls back
    // to the earliest reading, matching Python's `astimezone` (fold=0).
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(found) => found.with_timezone(&Utc),
        LocalResult::Ambiguous(first, _) => first.with_timezone(&Utc),
        LocalResult::None => due,
    }
}

/// Whether a watch whose last check was *last_checked* is due for checking.
/// `None` (or an unreadable value) is due: a watch that was never checked has
/// to be picked up.
pub fn is_due(last_checked: Option<&str>, interval_minutes: i64) -> bool {
    let Some(raw) = last_checked else {
        return true;
    };
    let Some(last) = crate::retry_backoff::parse(raw) else {
        return true;
    };
    Utc::now() >= next_due_at(last, interval_minutes)
}

/// One `monitored_playlists` row: a playlist or artist a user watches.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitoredPlaylist {
    /// The row id.
    pub id: i64,
    /// The unique key the watch is addressed by: the Spotify or YouTube Music
    /// playlist id, the `deezer:playlist:`-prefixed Deezer id, or for an artist
    /// the YouTube Music channel id (or a MusicBrainz-only key).
    pub spotify_id: String,
    /// The watch's display name.
    pub name: String,
    /// The URL it was added with.
    pub url: String,
    /// How often to check it, in minutes.
    pub interval_minutes: i64,
    /// Whether the sweep checks it at all.
    pub enabled: bool,
    /// When it was last checked (UTC ISO-8601), `None` before its first check.
    pub last_checked: Option<String>,
    /// How many tracks it held at its last check.
    pub last_track_count: i64,
    /// When it was added (UTC ISO-8601).
    pub created_at: String,
    /// Who watches (`0`: before accounts could own anything).
    pub user_id: i64,
    /// [`KIND_PLAYLIST`], [`KIND_ARTIST`] or [`KIND_PODCAST`].
    pub kind: String,
    /// Artist watches only: the release types to download (see
    /// [`RELEASE_TYPES`]), comma-separated.
    pub release_types: String,
    /// Artist watches only: skip everything already released when the watch
    /// started ("new releases only").
    pub new_only: bool,
    /// Set while a "new releases only" watch still has to record the artist's
    /// current discography as already there. Private: never sent to the client.
    pub baseline_pending: bool,
    /// Artist watches: the artist's Deezer id, read alongside YouTube Music
    /// (`""` until found).
    pub deezer_id: String,
    /// Artist watches: the artist's MusicBrainz id, filling in what the other
    /// catalogues miss (`""` until found).
    pub musicbrainz_id: String,
    /// Artist watches: the MusicBrainz secondary types this watch lets in
    /// (comma-separated names); `None` follows the
    /// `artist_watch_musicbrainz_kinds` setting.
    pub musicbrainz_kinds: Option<String>,
}

impl MonitoredPlaylist {
    /// The service this watch was added from.
    pub fn source(&self) -> &'static str {
        watch_source(&self.url)
    }

    /// The watch as the routes send it: `baseline_pending` left out (it is the
    /// sweep's business), `release_types` split into an array and `source` added.
    pub fn to_dict(&self) -> Value {
        let mut data = Map::new();
        data.insert("id".into(), Value::from(self.id));
        data.insert("spotify_id".into(), Value::from(self.spotify_id.clone()));
        data.insert("name".into(), Value::from(self.name.clone()));
        data.insert("url".into(), Value::from(self.url.clone()));
        data.insert(
            "interval_minutes".into(),
            Value::from(self.interval_minutes),
        );
        data.insert("enabled".into(), Value::from(self.enabled));
        data.insert(
            "last_checked".into(),
            self.last_checked.clone().map_or(Value::Null, Value::from),
        );
        data.insert(
            "last_track_count".into(),
            Value::from(self.last_track_count),
        );
        data.insert("created_at".into(), Value::from(self.created_at.clone()));
        data.insert("user_id".into(), Value::from(self.user_id));
        data.insert("kind".into(), Value::from(self.kind.clone()));
        data.insert(
            "release_types".into(),
            Value::Array(
                self.release_types
                    .split(',')
                    .filter(|kind| !kind.is_empty())
                    .map(Value::from)
                    .collect(),
            ),
        );
        data.insert("new_only".into(), Value::from(self.new_only));
        data.insert("deezer_id".into(), Value::from(self.deezer_id.clone()));
        data.insert(
            "musicbrainz_id".into(),
            Value::from(self.musicbrainz_id.clone()),
        );
        data.insert(
            "musicbrainz_kinds".into(),
            self.musicbrainz_kinds
                .clone()
                .map_or(Value::Null, Value::from),
        );
        data.insert("source".into(), Value::from(self.source()));
        Value::Object(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_playlist_watch_reports_the_service_it_was_added_from() {
        assert_eq!(
            watch_source("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M"),
            SOURCE_SPOTIFY
        );
        assert_eq!(
            watch_source("https://music.youtube.com/playlist?list=PLabc123"),
            SOURCE_YOUTUBE_MUSIC
        );
        assert_eq!(
            watch_source("https://www.deezer.com/en/playlist/908622995"),
            SOURCE_DEEZER
        );
        assert_eq!(
            watch_source("https://musicbrainz.org/artist/5b11f4ce-a62d-471e-81fc-a69a8278c7da"),
            SOURCE_MUSICBRAINZ
        );
        assert_eq!(
            watch_source("https://listenbrainz.org/playlist/1a2b3c4d-1111-2222-3333-444455556666"),
            SOURCE_LISTENBRAINZ
        );
        // Anything else is Spotify, which is what every watch used to be.
        assert_eq!(watch_source("https://example.com/whatever"), SOURCE_SPOTIFY);
        assert_eq!(watch_source(""), SOURCE_SPOTIFY);
    }

    /// Mirrors `tests/test_youtube_music_sources.py::test_watch_source_from_url`
    /// (the YouTube Music handle and channel rows the parametrization pins).
    #[test]
    fn a_youtube_music_watch_is_youtube_music() {
        assert_eq!(
            watch_source("https://music.youtube.com/@HenriqueeJuliano"),
            SOURCE_YOUTUBE_MUSIC
        );
        assert_eq!(
            watch_source("https://music.youtube.com/channel/UCfLTxnQboSLcoSakgONmukQ"),
            SOURCE_YOUTUBE_MUSIC
        );
        // A Spotify artist watch is Spotify.
        assert_eq!(
            watch_source("https://open.spotify.com/artist/0TnOYISbd1XYRBk9myaseg"),
            SOURCE_SPOTIFY
        );
    }

    #[test]
    fn a_playlist_key_is_namespaced_per_service() {
        assert_eq!(playlist_watch_key(SOURCE_SPOTIFY, "abc"), "abc");
        assert_eq!(
            playlist_watch_key(SOURCE_DEEZER, "908622995"),
            "deezer:playlist:908622995"
        );
        assert_eq!(
            playlist_watch_key(SOURCE_LISTENBRAINZ, "1a2b3c4d"),
            "listenbrainz:1a2b3c4d"
        );
        // The ListenBrainz prefix is only ever added once.
        assert_eq!(
            playlist_watch_key(SOURCE_LISTENBRAINZ, "listenbrainz:1a2b3c4d"),
            "listenbrainz:1a2b3c4d"
        );
    }

    #[test]
    fn a_musicbrainz_artist_key_is_recognised() {
        let key = musicbrainz_artist_key("5B11F4CE-A62D-471E-81FC-A69A8278C7DA");
        assert_eq!(
            musicbrainz_artist_of(&key),
            "5B11F4CE-A62D-471E-81FC-A69A8278C7DA"
        );
        // A YouTube Music channel id is not a MusicBrainz key.
        assert_eq!(musicbrainz_artist_of("UCabc123"), "");
    }

    #[test]
    fn the_release_types_are_kept_in_their_known_order() {
        assert_eq!(normalize_release_types(&json!(["ep", "album"])), "album,ep");
        assert_eq!(normalize_release_types(&json!("single, ep")), "single,ep");
        assert_eq!(
            normalize_release_types(&json!(["Album", "Single", "EP"])),
            ALL_RELEASE_TYPES
        );
        // Nothing known: the empty string (callers treat it as invalid).
        assert_eq!(normalize_release_types(&json!(["mixtape"])), "");
        assert_eq!(normalize_release_types(&json!(42)), "");
    }

    #[test]
    fn a_release_counts_as_an_album_unless_it_says_single_or_ep() {
        assert_eq!(
            release_type_of(&json!({"release_type": "Single"})),
            RELEASE_SINGLE
        );
        assert_eq!(release_type_of(&json!({"release_type": "ep"})), RELEASE_EP);
        assert_eq!(
            release_type_of(&json!({"release_type": "Album"})),
            RELEASE_ALBUM
        );
        assert_eq!(
            release_type_of(&json!({"release_type": "Mixtape"})),
            RELEASE_ALBUM
        );
        assert_eq!(release_type_of(&json!({})), RELEASE_ALBUM);
    }

    #[test]
    fn an_invalid_sync_time_is_ignored() {
        assert_eq!(parse_anchor("03:00"), Some((3, 0)));
        assert_eq!(parse_anchor(" 7:5 "), Some((7, 5)));
        assert_eq!(parse_anchor("12"), Some((12, 0)));
        assert_eq!(parse_anchor(""), None);
        assert_eq!(parse_anchor("  "), None);
        assert_eq!(parse_anchor("24:00"), None);
        assert_eq!(parse_anchor("03:60"), None);
        assert_eq!(parse_anchor("lunchtime"), None);
    }

    #[test]
    fn a_sub_day_interval_is_simply_the_last_check_plus_it() {
        let last = at("2026-01-01T20:00:00+00:00");
        // Even with an anchor set, a sub-day interval is never snapped.
        assert_eq!(
            next_due_at_anchored(last, 60, Some((3, 0))),
            last + TimeDelta::minutes(60)
        );
        assert_eq!(next_due_at(last, 30), last + TimeDelta::minutes(30));
    }

    #[test]
    fn a_whole_day_interval_without_an_anchor_is_unsnapped() {
        let last = at("2026-01-01T20:00:00+00:00");
        assert_eq!(
            next_due_at(last, MINUTES_PER_DAY),
            last + TimeDelta::days(1)
        );
        assert_eq!(
            next_due_at_anchored(last, MINUTES_PER_DAY, None),
            last + TimeDelta::days(1)
        );
    }

    #[test]
    fn a_whole_day_interval_snaps_to_the_configured_local_hour() {
        let last = at("2026-01-01T20:00:00+00:00");
        let due = next_due_at_anchored(last, MINUTES_PER_DAY, Some((3, 0)));
        let local = due.with_timezone(&Local);
        // Same calendar day as the unsnapped due time, at the anchor hour.
        assert_eq!(
            local.date_naive(),
            (last + TimeDelta::days(1))
                .with_timezone(&Local)
                .date_naive()
        );
        assert_eq!(local.format("%H:%M:%S").to_string(), "03:00:00");
    }

    #[test]
    fn a_watch_that_was_never_checked_is_due() {
        assert!(is_due(None, MINUTES_PER_DAY));
        assert!(is_due(Some("not-a-date"), MINUTES_PER_DAY));
        // Checked an hour ago on a daily interval: not due yet.
        let recent = (Utc::now() - TimeDelta::hours(1)).to_rfc3339();
        assert!(!is_due(Some(&recent), MINUTES_PER_DAY));
        // But a minute interval is due straight away.
        assert!(is_due(Some(&recent), 1));
    }

    #[test]
    fn the_watch_dict_drops_the_private_flag_and_splits_the_types() {
        let watch = MonitoredPlaylist {
            id: 7,
            spotify_id: "37i9dQZF1DXcBWIGoYBM5M".into(),
            name: "Chill".into(),
            url: "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M".into(),
            interval_minutes: MINUTES_PER_DAY,
            enabled: true,
            last_checked: None,
            last_track_count: 0,
            created_at: "2026-01-01T00:00:00+00:00".into(),
            user_id: 0,
            kind: KIND_PLAYLIST.into(),
            release_types: ALL_RELEASE_TYPES.into(),
            new_only: false,
            baseline_pending: true,
            deezer_id: String::new(),
            musicbrainz_id: String::new(),
            musicbrainz_kinds: None,
        };
        let dict = watch.to_dict();
        assert!(dict.get("baseline_pending").is_none());
        assert_eq!(dict["release_types"], json!(["album", "single", "ep"]));
        assert_eq!(dict["source"], json!(SOURCE_SPOTIFY));
        assert_eq!(dict["last_checked"], Value::Null);
        assert_eq!(watch.source(), SOURCE_SPOTIFY);
    }
}
