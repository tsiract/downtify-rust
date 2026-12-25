//! The per-account play history (DATA-01): the Stats page's rows and the play
//! counts Subsonic apps show.
//!
//! This is the Rust home of `downtify/player/play_history.py`. Every listen a
//! player reports adds one small row: when it was played, the song's title,
//! artist, album, genre and length, and the keys that group it — the same keys
//! the library matches songs by, so a song played from its library file and
//! streamed before it was downloaded add up as one.
//!
//! The caller computes the grouping keys (`song_key`, `artist_key`,
//! `album_key`) — the library crate owns them — and hands a [`PlayRow`] in, so
//! this crate never needs the library. A `play_id` is recorded once per account,
//! so a report sent twice never adds a second row.
//!
//! Every table lives in the `library` store group (`downtify_library.db`).

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value as Json, json};

use crate::backend::Backend;
use crate::conn::Value;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;

/// Longest title, artist, album or genre kept (longer ones are cut).
pub const MAX_TEXT_LENGTH: usize = 300;
/// Longest song a play counts the length of (a longer one counts this).
pub const MAX_PLAY_SECONDS: i64 = 6 * 3600;
/// Entries in each top list.
pub const TOP_LIMIT: i64 = 10;
/// Genres listed by name; the rest are added up as `other`.
pub const GENRE_LIMIT: usize = 12;
/// The number of a stored timestamp a time bucket keeps: the UTC hour
/// (`'2026-12-02T10'`), or the minute (`'2026-12-02T10:05'`) for a viewer whose
/// days don't start on a UTC hour (UTC+5:30, say).
pub const HOUR: u32 = 13;
/// The minute bucket width (see [`HOUR`]).
pub const MINUTE: u32 = 16;

/// SQLite schema for the play-history table (library group).
pub const SQLITE_PLAY_HISTORY_DDL: &str = "
CREATE TABLE IF NOT EXISTS play_history (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL,
    played_at TEXT NOT NULL,
    play_id TEXT,
    title TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',
    album TEXT NOT NULL DEFAULT '',
    genre TEXT NOT NULL DEFAULT '',
    seconds INTEGER NOT NULL DEFAULT 0,
    track_key TEXT NOT NULL DEFAULT '',
    artist_key TEXT NOT NULL DEFAULT '',
    album_key TEXT NOT NULL DEFAULT '',
    UNIQUE (user_id, play_id)
);
CREATE INDEX IF NOT EXISTS idx_play_history_user_time
    ON play_history (user_id, played_at);
";

/// The columns of one play, already cleaned and keyed by the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayRow {
    /// The song's title.
    pub title: String,
    /// The song's artist.
    pub artist: String,
    /// The song's album.
    pub album: String,
    /// The song's genre.
    pub genre: String,
    /// The song's length, in whole seconds.
    pub seconds: i64,
    /// The key that groups the song (`song_key`).
    pub track_key: String,
    /// The key that groups the artist (`artist_key`).
    pub artist_key: String,
    /// The key that groups the album (`album_key`).
    pub album_key: String,
}

/// One song's play count and last time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayCount {
    /// The song key.
    pub track_key: String,
    /// How many times it was played.
    pub plays: i64,
    /// When it was last played (UTC stamp).
    pub last: String,
}

/// The earliest play in a range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstPlay {
    /// The song's title.
    pub title: String,
    /// The song's artist.
    pub artist: String,
    /// The song's album.
    pub album: String,
    /// When it was played.
    pub played_at: String,
}

/// *moment* (default now) as the UTC stamp rows are stored and compared by:
/// `2026-12-02T10:00:00+00:00`.
pub fn stamp(moment: Option<DateTime<Utc>>) -> String {
    moment
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// A report's `play_id`, cut to length (`""` for none).
pub fn clean_play_id(value: &str) -> String {
    value.trim().chars().take(64).collect()
}

/// *value* with whitespace runs collapsed to single spaces and cut to
/// [`MAX_TEXT_LENGTH`] characters (Python's `' '.join(value.split())[:300]`).
pub fn clean_text(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TEXT_LENGTH)
        .collect()
}

/// A song's length in whole seconds, at most [`MAX_PLAY_SECONDS`]; `None` for
/// anything that isn't a finite, non-negative number.
pub fn clean_seconds(value: f64) -> Option<i64> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some((value.round() as i64).min(MAX_PLAY_SECONDS))
}

/// The first of the genres a tag lists (`'Rock; Pop'` → `'Rock'`): a play
/// counts under one genre, so the breakdown adds up to its plays.
pub fn first_genre(value: &str) -> String {
    clean_text(value)
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// `played_at` from a listen report: `None` (now) when missing, unreadable or
/// in the future.
pub fn parse_played_at(value: Option<&str>) -> Option<DateTime<Utc>> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    let text = raw.replace('Z', "+00:00");
    let when = DateTime::parse_from_rfc3339(&text)
        .map(|moment| moment.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S%.f")
                .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc))
        })
        .ok()?;
    if when > Utc::now() { None } else { Some(when) }
}

/// The shape of one [`PlayHistory::top`] query.
struct Top<'a> {
    /// The group column (e.g. `artist_key`).
    key: &'a str,
    /// `(label, column)` — each group is named with the largest spelling of
    /// every column, so both backends answer the same.
    names: &'a [(&'a str, &'a str)],
    /// At most this many rows.
    limit: Option<i64>,
    /// Keep only groups matching this condition, with its arguments.
    having: Option<(&'a str, Vec<Value>)>,
}

/// The play-history store, over the [`StoreGroup::Library`] database.
#[derive(Clone)]
pub struct PlayHistory {
    db: Db,
}

impl PlayHistory {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        PlayHistory { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_PLAY_HISTORY_DDL).await?;
        }
        Ok(())
    }

    /// Add one play for *user_id*. `false` when nothing was added: no account,
    /// no artist, or a *play_id* this account already reported.
    pub async fn record(
        &self,
        user_id: i64,
        play: &PlayRow,
        when: Option<DateTime<Utc>>,
        play_id: &str,
    ) -> Result<bool> {
        if user_id == 0 || play.artist_key.is_empty() {
            return Ok(false);
        }
        let play_id = clean_play_id(play_id);
        let affected = self
            .conn()
            .await?
            .execute(
                "INSERT INTO play_history \
                 (user_id, played_at, play_id, title, artist, album, genre, seconds, \
                  track_key, artist_key, album_key) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (user_id, play_id) DO NOTHING",
                &[
                    Value::int(user_id),
                    Value::text(stamp(when)),
                    if play_id.is_empty() {
                        Value::Null
                    } else {
                        Value::text(play_id)
                    },
                    Value::text(play.title.clone()),
                    Value::text(play.artist.clone()),
                    Value::text(play.album.clone()),
                    Value::text(play.genre.clone()),
                    Value::int(play.seconds),
                    Value::text(play.track_key.clone()),
                    Value::text(play.artist_key.clone()),
                    Value::text(play.album_key.clone()),
                ],
            )
            .await?;
        Ok(affected > 0)
    }

    /// Forget every play of *user_id*; how many there were.
    pub async fn clear(&self, user_id: i64) -> Result<u64> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM play_history WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await
    }

    /// Forget a deleted account's plays.
    pub async fn remove_user(&self, user_id: i64) -> Result<()> {
        self.clear(user_id).await?;
        Ok(())
    }

    /// When *user_id*'s earliest recorded play was, or `None`.
    pub async fn first_played(&self, user_id: i64) -> Result<Option<String>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT MIN(played_at) AS first FROM play_history WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
        match row {
            Some(row) => row.opt_text("first"),
            None => Ok(None),
        }
    }

    /// `{track_key: (plays, last)}` of every song *user_id* played — the play
    /// counts Subsonic apps show.
    pub async fn song_plays(&self, user_id: i64) -> Result<Vec<PlayCount>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT track_key, COUNT(*) AS plays, MAX(played_at) AS last \
                 FROM play_history WHERE user_id = ? AND track_key != '' \
                 GROUP BY track_key",
                &[Value::int(user_id)],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(PlayCount {
                    track_key: row.text("track_key")?,
                    plays: row.i64("plays")?,
                    last: row.text("last")?,
                })
            })
            .collect()
    }

    /// *user_id*'s earliest play from *since* up to, not including, *until*
    /// (either `None`: no bound); `None` when there is none.
    pub async fn first_play(
        &self,
        user_id: i64,
        since: Option<&str>,
        until: Option<&str>,
    ) -> Result<Option<FirstPlay>> {
        let (where_clause, args) = range(user_id, since, until);
        let row = self
            .conn()
            .await?
            .fetch_optional(
                &format!(
                    "SELECT title, artist, album, played_at FROM play_history \
                     WHERE {where_clause} ORDER BY played_at, id LIMIT 1"
                ),
                &args,
            )
            .await?;
        match row {
            Some(row) => Ok(Some(FirstPlay {
                title: row.text("title")?,
                artist: row.text("artist")?,
                album: row.text("album")?,
                played_at: row.text("played_at")?,
            })),
            None => Ok(None),
        }
    }

    /// How many plays *user_id* has from *since* up to, not including, *until*.
    pub async fn count(
        &self,
        user_id: i64,
        since: Option<&str>,
        until: Option<&str>,
    ) -> Result<i64> {
        let (where_clause, args) = range(user_id, since, until);
        let row = self
            .conn()
            .await?
            .fetch_optional(
                &format!("SELECT COUNT(*) AS n FROM play_history WHERE {where_clause}"),
                &args,
            )
            .await?;
        Ok(row.map(|row| row.i64("n")).transpose()?.unwrap_or(0))
    }

    /// *user_id*'s plays from *since* up to *until*, added up in the database —
    /// a fixed handful of queries, however many plays there are.
    ///
    /// *limit* caps each top list; *bucket* is the width ([`HOUR`] or
    /// [`MINUTE`]) of the `hours` time buckets. The genre rows come back raw —
    /// the caller folds the spellings that differ only in case or accents
    /// (`downtify_library::account_stats::genre_breakdown`).
    pub async fn summary(
        &self,
        user_id: i64,
        since: Option<&str>,
        limit: i64,
        until: Option<&str>,
        bucket: u32,
    ) -> Result<PlaySummary> {
        let (where_clause, args) = range(user_id, since, until);
        let limit = limit.max(1);
        let width = if bucket == MINUTE { MINUTE } else { HOUR };
        let conn = self.conn().await?;
        let totals = conn
            .fetch_optional(
                &format!(
                    "SELECT COUNT(*) AS plays, COALESCE(SUM(seconds), 0) AS seconds, \
                     COUNT(DISTINCT NULLIF(track_key, '')) AS tracks, \
                     COUNT(DISTINCT NULLIF(artist_key, '')) AS artists, \
                     COUNT(DISTINCT NULLIF(album_key, '')) AS albums \
                     FROM play_history WHERE {where_clause}"
                ),
                &args,
            )
            .await?;
        let (plays, seconds, tracks, artists, albums) = match &totals {
            Some(row) => (
                row.i64("plays")?,
                row.i64("seconds")?,
                row.i64("tracks")?,
                row.i64("artists")?,
                row.i64("albums")?,
            ),
            None => (0, 0, 0, 0, 0),
        };
        let top_artists = self
            .top(
                &conn,
                &where_clause,
                &args,
                Top {
                    key: "artist_key",
                    names: &[("name", "artist")],
                    limit: Some(limit),
                    having: None,
                },
            )
            .await?;
        let top_albums = self
            .top(
                &conn,
                &where_clause,
                &args,
                Top {
                    key: "album_key",
                    names: &[("name", "album"), ("artist", "artist")],
                    limit: Some(limit),
                    having: None,
                },
            )
            .await?;
        let top_tracks = self
            .top(
                &conn,
                &where_clause,
                &args,
                Top {
                    key: "track_key",
                    names: &[("title", "title"), ("artist", "artist"), ("album", "album")],
                    limit: Some(limit),
                    having: None,
                },
            )
            .await?;
        let genre_rows = conn
            .fetch_all(
                &format!(
                    "SELECT genre, COUNT(*) AS plays, COALESCE(SUM(seconds), 0) AS seconds \
                     FROM play_history WHERE {where_clause} GROUP BY genre"
                ),
                &args,
            )
            .await?;
        let mut genres = Vec::with_capacity(genre_rows.len());
        for row in &genre_rows {
            genres.push(GenreCount {
                genre: row.text("genre")?,
                plays: row.i64("plays")?,
                seconds: row.i64("seconds")?,
            });
        }
        let hour_rows = conn
            .fetch_all(
                &format!(
                    "SELECT substr(played_at, 1, {width}) AS played_hour, \
                     COUNT(*) AS plays, COALESCE(SUM(seconds), 0) AS seconds \
                     FROM play_history WHERE {where_clause} \
                     GROUP BY substr(played_at, 1, {width}) \
                     ORDER BY substr(played_at, 1, {width})"
                ),
                &args,
            )
            .await?;
        let mut hours = Vec::with_capacity(hour_rows.len());
        for row in &hour_rows {
            hours.push(HourCount {
                hour: row.text("played_hour")?,
                plays: row.i64("plays")?,
                seconds: row.i64("seconds")?,
            });
        }
        Ok(PlaySummary {
            plays,
            seconds,
            tracks,
            artists,
            albums,
            top_artists,
            top_albums,
            top_tracks,
            genres,
            hours,
        })
    }

    /// The *limit* (or all) most played groups by *key*, only those matching
    /// *having* when given; each row names itself with the largest (byte order)
    /// spelling of each column in *names*, so the answer is the same on both
    /// backends.
    async fn top(
        &self,
        conn: &crate::conn::Conn,
        where_clause: &str,
        args: &[Value],
        spec: Top<'_>,
    ) -> Result<Vec<Json>> {
        let Top {
            key,
            names,
            limit,
            having,
        } = spec;
        let shown = names
            .iter()
            .map(|(label, column)| format!("MAX({}) AS {label}", self.sorted(column)))
            .collect::<Vec<_>>()
            .join(", ");
        let (condition, condition_args) = having.unwrap_or(("", Vec::new()));
        let mut sql = format!(
            "SELECT {shown}, COUNT(*) AS plays, COALESCE(SUM(seconds), 0) AS seconds \
             FROM play_history WHERE {where_clause} AND {key} <> '' GROUP BY {key} "
        );
        if !condition.is_empty() {
            sql.push_str(&format!("HAVING {condition} "));
        }
        sql.push_str(&format!(
            "ORDER BY COUNT(*) DESC, COALESCE(SUM(seconds), 0) DESC, {}",
            self.sorted(key)
        ));
        let mut params: Vec<Value> = args.to_vec();
        params.extend(condition_args);
        if let Some(limit) = limit {
            sql.push_str(" LIMIT ?");
            params.push(Value::int(limit));
        }
        let rows = conn.fetch_all(&sql, &params).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut object = serde_json::Map::new();
            for (label, _column) in names {
                object.insert((*label).to_string(), Json::String(row.text(label)?));
            }
            object.insert("plays".to_string(), json!(row.i64("plays")?));
            object.insert("seconds".to_string(), json!(row.i64("seconds")?));
            out.push(Json::Object(object));
        }
        Ok(out)
    }

    /// *column* sorted (and compared) byte by byte on both backends, so ties
    /// and display names come out the same.
    fn sorted(&self, column: &str) -> String {
        if self.db.backend() == Backend::Sqlite {
            column.to_string()
        } else {
            format!("{column} COLLATE \"C\"")
        }
    }

    /// The artists *user_id* first played ever from *since* up to *until*:
    /// `(count, top)` — how many, and the *limit* of them played most in that
    /// time (ranked and shaped like [`summary`](Self::summary)'s `top_artists`).
    pub async fn new_artists(
        &self,
        user_id: i64,
        since: &str,
        until: Option<&str>,
        limit: i64,
    ) -> Result<(i64, Vec<Json>)> {
        let (where_clause, args) = range(user_id, None, until);
        let rows = self
            .top(
                &self.conn().await?,
                &where_clause,
                &args,
                Top {
                    key: "artist_key",
                    names: &[("name", "artist")],
                    limit: None,
                    having: Some(("MIN(played_at) >= ?", vec![Value::text(since)])),
                },
            )
            .await?;
        let count = rows.len() as i64;
        let top = rows.into_iter().take(limit.max(1) as usize).collect();
        Ok((count, top))
    }

    /// The years *user_id* has plays in, oldest first, in the viewer's days
    /// (UTC + *offset_minutes*), in one query.
    pub async fn play_years(&self, user_id: i64, offset_minutes: i64) -> Result<Vec<i64>> {
        let start: DateTime<Utc> = DateTime::from_naive_utc_and_offset(
            chrono::NaiveDate::from_ymd_opt(2001, 1, 1)
                .expect("valid date")
                .and_hms_opt(0, 0, 0)
                .expect("valid time"),
            Utc,
        ) - chrono::Duration::minutes(offset_minutes);
        let start = start.format("%m-%dT%H:%M:%S").to_string();
        let late = if offset_minutes > 0 {
            start.clone()
        } else {
            "13".to_string()
        };
        let early = if offset_minutes < 0 {
            start
        } else {
            String::new()
        };
        let rest = self.sorted("substr(played_at, 6, 14)");
        let rows = self
            .conn()
            .await?
            .fetch_all(
                &format!(
                    "SELECT DISTINCT CAST(substr(played_at, 1, 4) AS INTEGER) + \
                     CASE WHEN {rest} >= ? THEN 1 WHEN {rest} < ? THEN -1 ELSE 0 END AS year \
                     FROM play_history WHERE user_id = ?"
                ),
                &[Value::text(late), Value::text(early), Value::int(user_id)],
            )
            .await?;
        let mut years: Vec<i64> = rows
            .iter()
            .map(|row| row.i64("year"))
            .collect::<Result<_>>()?;
        years.sort_unstable();
        years.dedup();
        Ok(years)
    }
}

/// One raw genre's plays, before the caller folds spellings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenreCount {
    /// The genre as stored.
    pub genre: String,
    /// How many plays.
    pub plays: i64,
    /// How many seconds listened.
    pub seconds: i64,
}

/// Plays and seconds in one time bucket (`'2026-12-02T10'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HourCount {
    /// The bucket (a stored timestamp's first 13 or 16 characters).
    pub hour: String,
    /// How many plays.
    pub plays: i64,
    /// How many seconds listened.
    pub seconds: i64,
}

/// An account's plays, added up ([`PlayHistory::summary`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaySummary {
    /// How many plays.
    pub plays: i64,
    /// How many seconds listened.
    pub seconds: i64,
    /// How many different songs.
    pub tracks: i64,
    /// How many different artists.
    pub artists: i64,
    /// How many different albums.
    pub albums: i64,
    /// The most played artists (`{name, plays, seconds}`).
    pub top_artists: Vec<Json>,
    /// The most played albums (`{name, artist, plays, seconds}`).
    pub top_albums: Vec<Json>,
    /// The most played songs (`{title, artist, album, plays, seconds}`).
    pub top_tracks: Vec<Json>,
    /// Plays and seconds per genre (raw, unfurled).
    pub genres: Vec<GenreCount>,
    /// Plays and seconds per time bucket, oldest first.
    pub hours: Vec<HourCount>,
}

/// The `WHERE` clause (and its parameters) of one account's plays in a range.
fn range(user_id: i64, since: Option<&str>, until: Option<&str>) -> (String, Vec<Value>) {
    let mut where_clause = "user_id = ?".to_string();
    let mut args = vec![Value::int(user_id)];
    if let Some(since) = since {
        where_clause.push_str(" AND played_at >= ?");
        args.push(Value::text(since));
    }
    if let Some(until) = until {
        where_clause.push_str(" AND played_at < ?");
        args.push(Value::text(until));
    }
    (where_clause, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;
    use chrono::{Duration, NaiveDateTime};
    use downtify_core::naming::{file_name_key, title_key};

    /// The account the tests report for, and another one.
    const ANA: i64 = 2;
    const BO: i64 = 3;

    /// A UTC moment from `'2026-12-02 12:00'`.
    fn at(text: &str) -> DateTime<Utc> {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
            .expect("valid moment")
            .and_utc()
    }

    /// The moment these tests record at.
    fn now() -> DateTime<Utc> {
        at("2026-12-02 12:00")
    }

    /// A store over a fresh temp database, with the handle that counts queries
    /// and its scratch directory.
    async fn store(tag: &str) -> (PlayHistory, Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("downtify-plays-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = PlayHistory::new(db.clone());
        store.ensure_schema().await.unwrap();
        (store, db, dir)
    }

    /// A play keyed the way `play_row` keys one: the text cleaned, the genre's
    /// first name, and the library's artist, album and song keys.
    fn play_of(artist: &str, title: &str, album: &str, genre: &str, seconds: i64) -> PlayRow {
        let artist_text = clean_text(artist);
        let title_text = clean_text(title);
        let album_text = clean_text(album);
        let track_key = if title_text.is_empty() {
            String::new()
        } else {
            let key = format!("{}|{}", file_name_key(&artist_text), title_key(&title_text));
            if key.starts_with('|') {
                String::new()
            } else {
                key
            }
        };
        PlayRow {
            title: title_text,
            artist: artist_text.clone(),
            album: album_text.clone(),
            genre: first_genre(genre),
            seconds,
            track_key,
            artist_key: file_name_key(&artist_text),
            album_key: if album_text.is_empty() {
                String::new()
            } else {
                format!("{}|{}", file_name_key(&artist_text), title_key(&album_text))
            },
        }
    }

    /// A play with a hand-made track key, for the tests that only need one.
    fn play(title: &str, artist: &str) -> PlayRow {
        PlayRow {
            title: title.into(),
            artist: artist.into(),
            album: "Album".into(),
            genre: "Rock".into(),
            seconds: 200,
            track_key: format!("{artist}|{title}"),
            artist_key: artist.to_lowercase(),
            album_key: format!("{}|album", artist.to_lowercase()),
        }
    }

    /// The names of a summary's top artists, in order.
    fn names(summary: &PlaySummary) -> Vec<String> {
        summary
            .top_artists
            .iter()
            .map(|row| row["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// A summary of everything *user_id* ever played.
    async fn summary_of(store: &PlayHistory, user_id: i64) -> PlaySummary {
        store
            .summary(user_id, None, TOP_LIMIT, None, HOUR)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_play_id_is_recorded_once_per_account() {
        let (store, _db, dir) = store("once").await;
        assert!(store.record(1, &play("A", "X"), None, "p1").await.unwrap());
        // A retry with the same play_id adds nothing.
        assert!(!store.record(1, &play("A", "X"), None, "p1").await.unwrap());
        assert_eq!(store.count(1, None, None).await.unwrap(), 1);
        // A different account's report is its own.
        assert!(store.record(2, &play("A", "X"), None, "p1").await.unwrap());
        assert_eq!(store.count(2, None, None).await.unwrap(), 1);
        // Plays without a play_id are each their own.
        assert!(store.record(1, &play("A", "X"), None, "").await.unwrap());
        assert!(store.record(1, &play("A", "X"), None, "").await.unwrap());
        assert_eq!(store.count(1, None, None).await.unwrap(), 3);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn nothing_is_kept_without_an_account_or_an_artist() {
        let (store, _db, dir) = store("noaccount").await;
        assert!(
            !store
                .record(0, &play("A", "X"), Some(now()), "")
                .await
                .unwrap()
        );
        assert!(
            !store
                .record(ANA, &play_of("  ", "T", "", "", 200), Some(now()), "")
                .await
                .unwrap()
        );
        assert_eq!(summary_of(&store, ANA).await.plays, 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plays_add_up_per_account() {
        let (store, _db, dir) = store("sum").await;
        for _ in 0..2 {
            store
                .record(
                    ANA,
                    &play_of("Air", "Playground Love", "", "Electronic", 200),
                    Some(now()),
                    "",
                )
                .await
                .unwrap();
        }
        store
            .record(
                ANA,
                &play_of("Portishead", "Roads", "", "", 300),
                Some(now()),
                "",
            )
            .await
            .unwrap();
        store
            .record(BO, &play_of("Bo", "Song", "", "", 100), Some(now()), "")
            .await
            .unwrap();

        let mine = summary_of(&store, ANA).await;

        assert_eq!((mine.plays, mine.seconds), (3, 700));
        assert_eq!((mine.tracks, mine.artists), (2, 2));
        assert_eq!(names(&mine), vec!["Air", "Portishead"]);
        assert_eq!(summary_of(&store, BO).await.plays, 1);
        assert_eq!(
            store.first_played(ANA).await.unwrap(),
            Some(stamp(Some(now())))
        );
        assert_eq!(store.first_played(99).await.unwrap(), None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn clearing_forgets_only_ones_own_plays() {
        let (store, _db, dir) = store("clear").await;
        store
            .record(ANA, &play("A", "X"), Some(now()), "a")
            .await
            .unwrap();
        store
            .record(ANA, &play("A", "X"), Some(now()), "b")
            .await
            .unwrap();
        store
            .record(BO, &play("A", "X"), Some(now()), "a")
            .await
            .unwrap();

        assert_eq!(store.clear(ANA).await.unwrap(), 2);
        assert_eq!(summary_of(&store, ANA).await.plays, 0);
        assert_eq!(summary_of(&store, BO).await.plays, 1);
        // A cleared play_id may be reported again.
        assert!(
            store
                .record(ANA, &play("A", "X"), Some(now()), "a")
                .await
                .unwrap()
        );
        store.remove_user(BO).await.unwrap();
        assert_eq!(summary_of(&store, BO).await.plays, 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_period_counts_only_its_own_plays() {
        let (store, _db, dir) = store("period").await;
        store
            .record(
                ANA,
                &play_of("Old", "T", "", "", 200),
                Some(now() - Duration::days(40)),
                "",
            )
            .await
            .unwrap();
        store
            .record(
                ANA,
                &play_of("New", "T", "", "", 200),
                Some(now() - Duration::days(2)),
                "",
            )
            .await
            .unwrap();

        let since = stamp(Some(now() - Duration::days(30)));
        let recent = store
            .summary(ANA, Some(&since), TOP_LIMIT, None, HOUR)
            .await
            .unwrap();

        assert_eq!(recent.plays, 1);
        assert_eq!(names(&recent), vec!["New"]);
        let all = summary_of(&store, ANA).await;
        assert_eq!(all.plays, 2);
        let old = stamp(Some(now() - Duration::days(40)));
        let new = stamp(Some(now() - Duration::days(2)));
        let hours: Vec<String> = all.hours.iter().map(|hour| hour.hour.clone()).collect();
        assert_eq!(hours, vec![old[..13].to_string(), new[..13].to_string()]);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn top_lists_rank_by_plays_then_time_then_name() {
        let (store, _db, dir) = store("rank").await;
        // B and C tie on plays, C listened longer; A and D tie on both.
        for (artist, seconds) in [
            ("B", 100),
            ("B", 100),
            ("C", 300),
            ("C", 300),
            ("D", 50),
            ("A", 50),
            ("E", 10),
            ("E", 10),
            ("E", 10),
        ] {
            store
                .record(
                    ANA,
                    &play_of(artist, "Song", "", "", seconds),
                    Some(now()),
                    "",
                )
                .await
                .unwrap();
        }

        let ranked: Vec<(String, i64)> = summary_of(&store, ANA)
            .await
            .top_artists
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap().to_string(),
                    row["plays"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ranked,
            vec![
                ("E".to_string(), 3),
                ("C".to_string(), 2),
                ("B".to_string(), 2),
                ("A".to_string(), 1),
                ("D".to_string(), 1),
            ]
        );
        let top_two = store.summary(ANA, None, 2, None, HOUR).await.unwrap();
        assert_eq!(names(&top_two), vec!["E", "C"]);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn albums_and_songs_merge_their_spellings() {
        let (store, _db, dir) = store("merge").await;
        store
            .record(
                ANA,
                &play_of("Portishead", "Roads", "Dummy", "", 200),
                Some(now()),
                "",
            )
            .await
            .unwrap();
        store
            .record(
                ANA,
                &play_of("portishead", "Roads", "Dummy (Deluxe Edition)", "", 200),
                Some(now()),
                "",
            )
            .await
            .unwrap();
        store
            .record(
                ANA,
                &play_of("Portishead", "Glory Box", "", "", 200),
                Some(now()),
                "",
            )
            .await
            .unwrap();

        let summary = summary_of(&store, ANA).await;

        let albums: Vec<(i64, String)> = summary
            .top_albums
            .iter()
            .map(|row| {
                (
                    row["plays"].as_i64().unwrap(),
                    row["artist"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(albums, vec![(2, "portishead".to_string())]);
        let tracks: Vec<(String, i64)> = summary
            .top_tracks
            .iter()
            .map(|row| {
                (
                    row["title"].as_str().unwrap().to_string(),
                    row["plays"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            tracks,
            vec![("Roads".to_string(), 2), ("Glory Box".to_string(), 1)]
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn song_plays_aggregate_per_track_key() {
        let (store, _db, dir) = store("agg").await;
        store.record(1, &play("A", "X"), None, "").await.unwrap();
        store.record(1, &play("A", "X"), None, "").await.unwrap();
        store.record(1, &play("B", "X"), None, "").await.unwrap();
        let counts = store.song_plays(1).await.unwrap();
        let a = counts.iter().find(|c| c.track_key == "X|A").unwrap();
        assert_eq!(a.plays, 2);
        assert!(counts.iter().any(|c| c.track_key == "X|B"));

        // An account with no plays, and a cleared one.
        assert!(store.song_plays(9).await.unwrap().is_empty());
        assert_eq!(store.clear(1).await.unwrap(), 3);
        assert!(store.song_plays(1).await.unwrap().is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn all_time_on_thousands_of_plays_is_a_fixed_number_of_queries() {
        let (store, db, dir) = store("many").await;
        let base = now();
        for n in 0..3000i64 {
            let play = play_of(
                &format!("Artist {}", n % 30),
                &format!("Song {}", n % 300),
                "",
                "",
                180,
            );
            store
                .record(
                    ANA,
                    &play,
                    Some(base - Duration::hours(n)),
                    &format!("p{n}"),
                )
                .await
                .unwrap();
        }
        db.reset_query_count();

        let summary = summary_of(&store, ANA).await;

        assert_eq!(db.query_count(), 6);
        assert_eq!(summary.plays, 3000);
        assert_eq!(summary.seconds, 3000 * 180);
        assert_eq!((summary.tracks, summary.artists), (300, 30));
        assert_eq!(
            summary.hours.iter().map(|hour| hour.plays).sum::<i64>(),
            3000
        );
        let plays: Vec<i64> = summary
            .top_artists
            .iter()
            .map(|row| row["plays"].as_i64().unwrap())
            .collect();
        assert_eq!(plays, vec![100; 10]);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stamps_are_seconds_precision_utc() {
        let moment = DateTime::parse_from_rfc3339("2026-12-02T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(stamp(Some(moment)), "2026-12-02T10:00:00+00:00");
    }
}
