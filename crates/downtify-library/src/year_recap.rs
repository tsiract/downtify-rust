//! **Your year in music**: one calendar year of an account's plays
//! (`GET /api/stats/year`).
//!
//! The Rust home of `downtify/player/year_recap.py`. The same play history and
//! counting rules as the Stats page (`crate::account_stats`): a year is a
//! [`Period`] from 1 January to 31 December in the viewer's own days — the
//! current one up to today — and
//! [`PlayHistory::summary`](downtify_db::store::play_history::PlayHistory::summary)
//! adds up its plays (totals, top lists, genres, plays per hour); the functions
//! here only turn those buckets into what the page shows: plays per month, the
//! busiest day and the longest streak of days with music.
//! [`first_play`](downtify_db::store::play_history::PlayHistory::first_play)
//! and
//! [`new_artists`](downtify_db::store::play_history::PlayHistory::new_artists)
//! add the year's first song and the artists first played ever that year.
//!
//! [`recap`] reads it all from the store; the rest are pure functions. Covers
//! come from the library rows the caller may browse ([`attach_covers`]).

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use downtify_core::naming::{file_name_key, title_key};
use downtify_db::store::play_history::{
    FirstPlay, HOUR, HourCount, MINUTE, PlayHistory, PlaySummary,
};
use serde_json::{Value as Json, json};

use crate::account_stats::{Period, bucket_moment, genre_breakdown, year_period};
use crate::catalog::{Entry, album_artist_of, song_key};
use crate::error::Result;

/// Entries in each of the year's top lists.
pub const YEAR_TOP: i64 = 5;

/// The time bucket the year's plays are added up by: per UTC hour when the
/// viewer's days start on one, else per minute (UTC+5:30), so a play just
/// after midnight never counts on the day before.
pub fn bucket_for(offset_minutes: i64) -> u32 {
    if offset_minutes % 60 == 0 {
        HOUR
    } else {
        MINUTE
    }
}

/// The album key the discover store groups an album by.
fn album_key(artist: &str, title: &str) -> String {
    format!("{}|{}", file_name_key(artist), title_key(title))
}

/// Plays and seconds per viewer's day of *period*, from
/// [`PlayHistory::summary`](downtify_db::store::play_history::PlayHistory::summary)'s
/// `hours`. A bucket from outside the period (none, with the right
/// [`bucket_for`]) counts on its nearest day, so the days always add up to the
/// totals.
pub fn daily_totals(period: &Period, buckets: &[HourCount]) -> BTreeMap<NaiveDate, (i64, i64)> {
    let mut days: BTreeMap<NaiveDate, (i64, i64)> = BTreeMap::new();
    for row in buckets {
        let Some(moment) = bucket_moment(&row.hour) else {
            continue;
        };
        let mut day = period.local_day(moment);
        if let Some(first) = period.first {
            day = day.max(first);
        }
        if let Some(last) = period.last {
            day = day.min(last);
        }
        let entry = days.entry(day).or_insert((0, 0));
        entry.0 += row.plays;
        entry.1 += row.seconds;
    }
    days
}

/// `{month, plays, seconds}` for each month of *year*, January first.
pub fn month_totals(year: i32, days: &BTreeMap<NaiveDate, (i64, i64)>) -> Vec<Json> {
    let mut months: Vec<Json> = (1..=12)
        .map(|month| json!({"month": month, "plays": 0, "seconds": 0}))
        .collect();
    for (day, totals) in days {
        if day.year() != year {
            continue;
        }
        let index = (day.month() - 1) as usize;
        let plays = months[index]["plays"].as_i64().unwrap_or(0) + totals.0;
        let seconds = months[index]["seconds"].as_i64().unwrap_or(0) + totals.1;
        months[index]["plays"] = json!(plays);
        months[index]["seconds"] = json!(seconds);
    }
    months
}

/// The day with the most plays (then the longest listened, then the earliest):
/// `{date, plays, seconds}`, or `None` without plays.
pub fn busiest_day(days: &BTreeMap<NaiveDate, (i64, i64)>) -> Option<Json> {
    let (day, totals) = days
        .iter()
        .filter(|(_, totals)| totals.0 != 0)
        .min_by_key(|(day, totals)| (-totals.0, -totals.1, **day))?;
    Some(json!({
        "date": day.format("%Y-%m-%d").to_string(),
        "plays": totals.0,
        "seconds": totals.1,
    }))
}

/// The longest run of consecutive days with at least one play (the earliest of
/// equally long ones): `{days, first, last}`, or `None` without plays.
pub fn longest_streak(days: &BTreeMap<NaiveDate, (i64, i64)>) -> Option<Json> {
    let played: Vec<NaiveDate> = days
        .iter()
        .filter(|(_, totals)| totals.0 != 0)
        .map(|(day, _)| *day)
        .collect();
    let (&first_day, rest) = played.split_first()?;
    let (mut first, mut last, mut start) = (first_day, first_day, first_day);
    for (previous, day) in played.iter().zip(rest.iter()) {
        if *day - *previous != Duration::days(1) {
            start = *day;
        }
        if *day - start > last - first {
            first = start;
            last = *day;
        }
    }
    Some(json!({
        "days": (last - first).num_days() + 1,
        "first": first.format("%Y-%m-%d").to_string(),
        "last": last.format("%Y-%m-%d").to_string(),
    }))
}

/// The viewer's day *stamp* falls on, or `None`.
fn local_day(period: &Period, stamp: Option<&str>) -> Option<NaiveDate> {
    let stamp = stamp?;
    if stamp.is_empty() {
        return None;
    }
    crate::account_stats::parse_time(stamp).map(|moment| period.local_day(moment))
}

/// The day the account's history starts (*first_played*, its first play ever)
/// when that is inside *period* after its first day — the page then says
/// "since" that day rather than implying a whole year — else `None`.
pub fn history_since(period: &Period, first_played: Option<&str>) -> Option<String> {
    let day = local_day(period, first_played)?;
    let first = period.first?;
    if day <= first {
        return None;
    }
    if let Some(last) = period.last
        && day > last
    {
        return None;
    }
    Some(day.format("%Y-%m-%d").to_string())
}

/// Everything **Your year in music** shows for *period* (a [`year_period`]).
///
/// *listening* is
/// [`PlayHistory::summary`](downtify_db::store::play_history::PlayHistory::summary)
/// over the year, *years* the years the account has plays in, *first_played*
/// its first play ever, *first_song*
/// [`first_play`](downtify_db::store::play_history::PlayHistory::first_play)
/// over the year and *new_artists*
/// [`new_artists`](downtify_db::store::play_history::PlayHistory::new_artists).
pub fn year_report(
    period: &Period,
    listening: &PlaySummary,
    years: &[i64],
    first_played: Option<&str>,
    first_song: Option<&FirstPlay>,
    new_artists: Option<(i64, Vec<Json>)>,
) -> Json {
    let first = period.first.unwrap_or(period.today);
    let last = period.last.unwrap_or(period.today);
    let days = daily_totals(period, &listening.hours);

    let song = first_song.map(|song| {
        let day = local_day(period, Some(&song.played_at));
        json!({
            "title": song.title,
            "artist": song.artist,
            "album": song.album,
            "played_at": song.played_at,
            "date": day.map(|day| day.format("%Y-%m-%d").to_string()),
        })
    });

    let (genres, other_genres, no_genre) = genre_breakdown(&listening.genres);
    let (new_count, new_top) = new_artists.unwrap_or((0, Vec::new()));

    json!({
        "year": first.year(),
        "from": first.format("%Y-%m-%d").to_string(),
        "to": last.format("%Y-%m-%d").to_string(),
        "years": years,
        "since": history_since(period, first_played),
        "totals": {
            "plays": listening.plays,
            "seconds": listening.seconds,
            "songs": listening.tracks,
            "artists": listening.artists,
            "albums": listening.albums,
        },
        "top_artists": first_n(&listening.top_artists),
        "top_songs": first_n(&listening.top_tracks),
        "top_albums": first_n(&listening.top_albums),
        "genres": genres,
        "other_genres": other_genres,
        "no_genre": no_genre,
        "months": month_totals(first.year(), &days),
        "busiest_day": busiest_day(&days),
        "first_song": song,
        "new_artists": {
            "count": new_count,
            "top": new_top.into_iter().take(YEAR_TOP as usize).collect::<Vec<_>>(),
        },
        "streak": longest_streak(&days),
    })
}

/// The first [`YEAR_TOP`] rows of a top list.
fn first_n(rows: &[Json]) -> Vec<Json> {
    rows.iter().take(YEAR_TOP as usize).cloned().collect()
}

/// *user_id*'s **Your year in music** for *year*, in the viewer's days
/// (UTC + *offset_minutes*): a [`year_report`] read from *history* in a fixed
/// handful of queries on the account's own rows, however many plays the year
/// holds.
pub async fn recap(
    history: &PlayHistory,
    user_id: i64,
    year: i32,
    offset_minutes: i64,
    now: Option<DateTime<Utc>>,
) -> Result<Json> {
    let period = year_period(year, offset_minutes, now);
    let since = period.since();
    let until = period.until();
    let listening = history
        .summary(
            user_id,
            since.as_deref(),
            YEAR_TOP,
            until.as_deref(),
            bucket_for(offset_minutes),
        )
        .await?;
    let years = history.play_years(user_id, offset_minutes).await?;
    let first_played = history.first_played(user_id).await?;
    let first_song = history
        .first_play(user_id, since.as_deref(), until.as_deref())
        .await?;
    let new_artists = match since.as_deref() {
        Some(since) => Some(
            history
                .new_artists(user_id, since, until.as_deref(), YEAR_TOP)
                .await?,
        ),
        None => None,
    };
    Ok(year_report(
        &period,
        &listening,
        &years,
        first_played.as_deref(),
        first_song.as_ref(),
        new_artists,
    ))
}

/// A string field of a report row (`''` when missing or not a string).
fn text_of(row: &Json, key: &str) -> String {
    row.get(key)
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string()
}

/// The rows under a report key, when it is an array.
fn array_of<'a>(report: &'a Json, key: &str) -> Vec<&'a Json> {
    report
        .get(key)
        .and_then(Json::as_array)
        .map(|rows| rows.iter().collect())
        .unwrap_or_default()
}

/// The artists of a report: the top ones, then the new ones.
fn artist_rows(report: &Json) -> Vec<&Json> {
    let mut rows = array_of(report, "top_artists");
    if let Some(top) = report.pointer("/new_artists/top").and_then(Json::as_array) {
        rows.extend(top.iter());
    }
    rows
}

/// The songs of a report: the top ones, then the year's first one.
fn song_rows(report: &Json) -> Vec<&Json> {
    let mut rows = array_of(report, "top_songs");
    if let Some(first) = report.get("first_song")
        && !first.is_null()
    {
        rows.push(first);
    }
    rows
}

/// Set a row's `cover_file` (the library file, or `null`).
fn set_cover(row: &mut Json, file: Option<&String>) {
    if let Some(object) = row.as_object_mut() {
        let value = file.map_or(Json::Null, |file| Json::String(file.clone()));
        object.insert("cover_file".to_string(), value);
    }
}

/// Give every artist, album and song of *report* (a [`year_report`]) the
/// library file whose embedded cover shows it, as `cover_file` (`null` when the
/// library has none): a song by its song key, an album by its album key, an
/// artist by any of their songs — matched the way the play was grouped, under
/// the artist the Library files the song under.
///
/// *entries* are the library rows the viewer may browse. Only the rows of the
/// artists in the report are keyed, which keeps it quick on a large library.
pub fn attach_covers(report: &mut Json, entries: &[Entry]) {
    let mut wanted: HashSet<String> = HashSet::new();
    let artists = artist_rows(report);
    let albums = array_of(report, "top_albums");
    let songs = song_rows(report);
    for row in &artists {
        wanted.insert(file_name_key(&text_of(row, "name")));
    }
    for row in albums.iter().chain(songs.iter()) {
        wanted.insert(file_name_key(&text_of(row, "artist")));
    }
    wanted.remove("");

    let mut by_artist: BTreeMap<String, String> = BTreeMap::new();
    let mut by_album: BTreeMap<String, String> = BTreeMap::new();
    let mut by_song: BTreeMap<String, String> = BTreeMap::new();
    if !wanted.is_empty() {
        for entry in entries {
            if entry.file.is_empty() || !entry.has_cover {
                continue;
            }
            let name = album_artist_of(entry);
            let key = file_name_key(&name);
            if !wanted.contains(&key) {
                continue;
            }
            by_artist.entry(key).or_insert_with(|| entry.file.clone());
            let album = entry.album.trim();
            if !album.is_empty() {
                by_album
                    .entry(album_key(&name, album))
                    .or_insert_with(|| entry.file.clone());
            }
            let title = entry.title.trim();
            if !title.is_empty() {
                by_song
                    .entry(song_key(&name, title))
                    .or_insert_with(|| entry.file.clone());
            }
        }
    }

    if let Some(array) = report.get_mut("top_artists").and_then(Json::as_array_mut) {
        for row in array.iter_mut() {
            let file = by_artist
                .get(&file_name_key(&text_of(row, "name")))
                .cloned();
            set_cover(row, file.as_ref());
        }
    }
    if let Some(array) = report
        .pointer_mut("/new_artists/top")
        .and_then(Json::as_array_mut)
    {
        for row in array.iter_mut() {
            let file = by_artist
                .get(&file_name_key(&text_of(row, "name")))
                .cloned();
            set_cover(row, file.as_ref());
        }
    }
    if let Some(array) = report.get_mut("top_albums").and_then(Json::as_array_mut) {
        for row in array.iter_mut() {
            let key = album_key(&text_of(row, "artist"), &text_of(row, "name"));
            let file = by_album.get(&key).cloned();
            set_cover(row, file.as_ref());
        }
    }
    if let Some(array) = report.get_mut("top_songs").and_then(Json::as_array_mut) {
        for row in array.iter_mut() {
            let key = song_key(&text_of(row, "artist"), &text_of(row, "title"));
            let file = by_song.get(&key).cloned();
            set_cover(row, file.as_ref());
        }
    }
    if let Some(first) = report.get_mut("first_song")
        && !first.is_null()
    {
        let key = song_key(&text_of(first, "artist"), &text_of(first, "title"));
        let file = by_song.get(&key).cloned();
        set_cover(first, file.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;
    use downtify_db::store::play_history::{PlayRow, stamp};
    use downtify_db::{DatabaseSettings, Db};

    /// The account the tests report for, and another one.
    const ANA: i64 = 2;
    const BO: i64 = 3;

    /// A UTC moment from `'2026-12-31 23:30'`.
    fn at(text: &str) -> DateTime<Utc> {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
            .expect("valid moment")
            .and_utc()
    }

    /// A calendar date.
    fn day(year: i32, month: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, d).expect("valid date")
    }

    /// Long after 2026, so every year in these tests is over.
    fn later() -> DateTime<Utc> {
        at("2028-03-01 12:00")
    }

    /// The play history every store-backed test records into (with the handle
    /// that counts queries) and its scratch directory.
    async fn store(tag: &str) -> (PlayHistory, Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("downtify-recap-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = PlayHistory::new(db.clone());
        store.ensure_schema().await.unwrap();
        (store, db, dir)
    }

    /// A play keyed the way `play_row` does: the library's song, artist and
    /// album keys.
    fn play_of(artist: &str, title: &str, album: &str, genre: &str, seconds: i64) -> PlayRow {
        let track_key = if title.is_empty() {
            String::new()
        } else {
            let key = song_key(artist, title);
            if key.starts_with('|') {
                String::new()
            } else {
                key
            }
        };
        PlayRow {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genre: genre.into(),
            seconds,
            track_key,
            artist_key: file_name_key(artist),
            album_key: if album.is_empty() {
                String::new()
            } else {
                album_key(artist, album)
            },
        }
    }

    /// A play with the defaults the tests use: no album or genre, 200 seconds.
    fn play(artist: &str, title: &str) -> PlayRow {
        play_of(artist, title, "", "", 200)
    }

    /// Record *play* at *when* for *user*.
    async fn played(store: &PlayHistory, user: i64, when: &str, play: &PlayRow) {
        store.record(user, play, Some(at(when)), "").await.unwrap();
    }

    /// The report [`recap`] builds for *year* for [`ANA`], in the viewer's
    /// days (UTC + *offset*).
    async fn year_of(store: &PlayHistory, year: i32, offset: i64) -> Json {
        recap(store, ANA, year, offset, Some(later()))
            .await
            .unwrap()
    }

    /// The names of a report's top artists, in order.
    fn names(report: &Json) -> Vec<String> {
        array_of(report, "top_artists")
            .iter()
            .map(|row| text_of(row, "name"))
            .collect()
    }

    /// A map of days to `(plays, seconds)`, as [`daily_totals`] returns.
    fn days_of(rows: &[(&str, i64, i64)]) -> BTreeMap<NaiveDate, (i64, i64)> {
        rows.iter()
            .map(|(text, plays, seconds)| {
                (
                    NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("valid date"),
                    (*plays, *seconds),
                )
            })
            .collect()
    }

    // ── What a year covers ─────────────────────────────────────────────

    #[test]
    fn a_year_is_1_january_to_31_december_in_the_viewers_days() {
        let later = later();
        let utc = year_period(2026, 0, Some(later));
        let east = year_period(2026, 60, Some(later));
        let west = year_period(2026, -300, Some(later));

        assert_eq!(
            (utc.first, utc.last),
            (Some(day(2026, 1, 1)), Some(day(2026, 12, 31)))
        );
        assert_eq!(utc.since().as_deref(), Some("2026-01-01T00:00:00+00:00"));
        assert_eq!(utc.until().as_deref(), Some("2027-01-01T00:00:00+00:00"));
        assert_eq!(east.since().as_deref(), Some("2025-12-31T23:00:00+00:00"));
        assert_eq!(east.until().as_deref(), Some("2026-12-31T23:00:00+00:00"));
        assert_eq!(west.since().as_deref(), Some("2026-01-01T05:00:00+00:00"));
        assert_eq!(utc.days, 365);
    }

    #[test]
    fn the_current_year_runs_to_today() {
        let now = at("2026-06-15 23:30");

        let period = year_period(2026, 60, Some(now));

        // 00:30 on 16 June for the viewer: today is the 16th.
        assert_eq!(
            (period.first, period.last),
            (Some(day(2026, 1, 1)), Some(day(2026, 6, 16)))
        );
        assert_eq!(period.until().as_deref(), Some("2026-06-16T23:00:00+00:00"));
        assert_eq!(period.days, 167);
    }

    #[test]
    fn a_bucket_width_is_an_hour_or_a_minute() {
        assert_eq!(bucket_for(0), HOUR);
        assert_eq!(bucket_for(60), HOUR);
        assert_eq!(bucket_for(-300), HOUR);
        assert_eq!(bucket_for(330), MINUTE);
    }

    #[test]
    fn a_bucket_outside_the_period_counts_on_its_nearest_day() {
        let period = year_period(2026, 0, Some(later()));
        let days = daily_totals(
            &period,
            &[
                HourCount {
                    hour: "2025-12-31T23".into(),
                    plays: 1,
                    seconds: 10,
                },
                HourCount {
                    hour: "2027-01-01T05".into(),
                    plays: 2,
                    seconds: 20,
                },
            ],
        );

        assert_eq!(days.get(&day(2026, 1, 1)), Some(&(1, 10)));
        assert_eq!(days.get(&day(2026, 12, 31)), Some(&(2, 20)));
    }

    #[test]
    fn a_streak_needs_consecutive_days() {
        assert_eq!(longest_streak(&BTreeMap::new()), None);
        assert_eq!(
            longest_streak(&days_of(&[("2026-05-05", 1, 0)])),
            Some(json!({"days": 1, "first": "2026-05-05", "last": "2026-05-05"}))
        );
        // Two runs of two: the earlier one. A day without plays breaks it.
        assert_eq!(
            longest_streak(&days_of(&[
                ("2026-05-01", 1, 0),
                ("2026-05-02", 1, 0),
                ("2026-05-04", 1, 0),
                ("2026-05-05", 1, 0),
            ])),
            Some(json!({"days": 2, "first": "2026-05-01", "last": "2026-05-02"}))
        );
        assert_eq!(
            longest_streak(&days_of(&[
                ("2026-05-01", 1, 0),
                ("2026-05-02", 0, 0),
                ("2026-05-03", 1, 0),
            ])),
            Some(json!({"days": 1, "first": "2026-05-01", "last": "2026-05-01"}))
        );
        assert_eq!(
            longest_streak(&days_of(&[
                ("2025-12-30", 1, 0),
                ("2025-12-31", 1, 0),
                ("2026-01-01", 1, 0),
                ("2026-03-01", 1, 0),
            ])),
            Some(json!({"days": 3, "first": "2025-12-30", "last": "2026-01-01"}))
        );
    }

    #[test]
    fn the_busiest_day_breaks_ties_by_time_then_date() {
        assert_eq!(busiest_day(&BTreeMap::new()), None);
        let mut tied = days_of(&[
            ("2026-04-02", 3, 100),
            ("2026-04-01", 3, 100),
            ("2026-04-03", 3, 50),
        ]);
        assert_eq!(busiest_day(&tied).unwrap()["date"], "2026-04-01");
        tied.insert(day(2026, 4, 3), (3, 900));
        assert_eq!(busiest_day(&tied).unwrap()["date"], "2026-04-03");
    }

    // ── The year's plays ───────────────────────────────────────────────

    #[tokio::test]
    async fn new_years_eve_counts_in_the_viewers_own_year() {
        let (store, _db, dir) = store("nye").await;
        played(&store, ANA, "2025-12-31 22:30", &play("Before", "T")).await;
        played(&store, ANA, "2025-12-31 23:30", &play("Turn", "T")).await;
        played(&store, ANA, "2026-12-31 22:30", &play("Eve", "T")).await;
        played(&store, ANA, "2026-12-31 23:30", &play("After", "T")).await;
        played(&store, ANA, "2027-01-01 03:00", &play("Late", "T")).await;

        let east = year_of(&store, 2026, 60).await;
        let utc = year_of(&store, 2026, 0).await;
        let west = year_of(&store, 2026, -300).await;

        let mut east_names = names(&east);
        east_names.sort();
        assert_eq!(east_names, vec!["Eve", "Turn"]);
        assert_eq!(east["months"][0]["plays"], 1);
        assert_eq!(east["months"][11]["plays"], 1);
        let mut utc_names = names(&utc);
        utc_names.sort();
        assert_eq!(utc_names, vec!["After", "Eve"]);
        let mut west_names = names(&west);
        west_names.sort();
        assert_eq!(west_names, vec!["After", "Eve", "Late"]);
        assert_eq!(year_of(&store, 2025, 60).await["totals"]["plays"], 1);
        assert_eq!(year_of(&store, 2027, 60).await["totals"]["plays"], 2);
        assert_eq!(
            store.play_years(ANA, 60).await.unwrap(),
            vec![2025, 2026, 2027]
        );
        assert_eq!(
            store.play_years(ANA, 0).await.unwrap(),
            vec![2025, 2026, 2027]
        );
        assert_eq!(store.play_years(ANA, -300).await.unwrap(), vec![2025, 2026]);
        assert_eq!(
            store.play_years(ANA, 14 * 60).await.unwrap(),
            vec![2026, 2027]
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_current_year_counts_up_to_now() {
        let (store, _db, dir) = store("now").await;
        played(&store, ANA, "2026-03-01 10:00", &play("Air", "T")).await;
        played(&store, ANA, "2026-06-15 11:59", &play("Air", "T")).await;

        let report = recap(&store, ANA, 2026, 0, Some(at("2026-06-15 12:00")))
            .await
            .unwrap();

        assert_eq!(report["from"], "2026-01-01");
        assert_eq!(report["to"], "2026-06-15");
        assert_eq!(report["totals"]["plays"], 2);
        assert_eq!(report["months"][5]["plays"], 1);
        assert_eq!(report["months"].as_array().unwrap().len(), 12);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_half_hour_offset_counts_each_play_on_its_own_day() {
        let (store, _db, dir) = store("halfhour").await;
        // 00:10 on 1 February in UTC+5:30, though it's still January in UTC.
        played(&store, ANA, "2026-01-31 18:40", &play("Air", "T")).await;
        played(&store, ANA, "2026-01-31 18:20", &play("Air", "T")).await;

        let report = year_of(&store, 2026, 330).await;

        assert_eq!(report["months"][0]["plays"], 1);
        assert_eq!(report["months"][1]["plays"], 1);
        assert_eq!(
            report["streak"],
            json!({"days": 2, "first": "2026-01-31", "last": "2026-02-01"})
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_years_totals_and_top_lists() {
        let (store, _db, dir) = store("totals").await;
        // One song, album and artist, however each play spelled it.
        played(
            &store,
            ANA,
            "2026-02-01 10:00",
            &play_of("Daft Punk", "One More Time", "Discovery", "", 300),
        )
        .await;
        played(
            &store,
            ANA,
            "2026-02-02 10:00",
            &play_of(
                "daft punk",
                "One More Time (Remastered 2021)",
                "Discovery",
                "",
                300,
            ),
        )
        .await;
        played(
            &store,
            ANA,
            "2026-02-03 10:00",
            &play_of(
                "Daft Punk",
                "One More Time (feat. X)",
                "Discovery (Deluxe)",
                "",
                300,
            ),
        )
        .await;
        for n in 0..7i64 {
            for _ in 0..=n {
                played(
                    &store,
                    ANA,
                    "2026-04-01 10:00",
                    &play_of(&format!("Artist {n}"), &format!("Song {n}"), "", "", 200),
                )
                .await;
            }
        }
        played(
            &store,
            ANA,
            "2025-12-01 10:00",
            &play("Daft Punk", "Aerodynamic"),
        )
        .await;

        let report = year_of(&store, 2026, 0).await;

        assert_eq!(
            report["totals"],
            json!({
                "plays": 31,
                "seconds": 28 * 200 + 3 * 300,
                "songs": 8,
                "artists": 8,
                "albums": 1,
            })
        );
        let top: Vec<(String, i64)> = array_of(&report, "top_artists")
            .iter()
            .map(|row| (text_of(row, "name"), row["plays"].as_i64().unwrap()))
            .collect();
        assert_eq!(
            top,
            vec![
                ("Artist 6".to_string(), 7),
                ("Artist 5".to_string(), 6),
                ("Artist 4".to_string(), 5),
                ("Artist 3".to_string(), 4),
                // The same spelling Stats shows: the largest one, byte by byte.
                ("daft punk".to_string(), 3),
            ]
        );
        let last = YEAR_TOP as usize - 1;
        assert_eq!(array_of(&report, "top_songs").len(), YEAR_TOP as usize);
        assert_eq!(report["top_songs"][last]["plays"], 3);
        assert!(
            report["top_songs"][last]["title"]
                .as_str()
                .unwrap()
                .starts_with("One More Time")
        );
        assert_eq!(array_of(&report, "top_albums").len(), 1);
        assert_eq!(report["top_albums"][0]["plays"], 3);
        assert!(
            report["top_albums"][0]["name"]
                .as_str()
                .unwrap()
                .starts_with("Discovery")
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn months_the_busiest_day_and_the_longest_streak() {
        let (store, _db, dir) = store("months").await;
        // Four days in a row across the end of January...
        for text in ["01-30", "01-31", "02-01", "02-02"] {
            played(
                &store,
                ANA,
                &format!("2026-{text} 20:00"),
                &play("Air", "T"),
            )
            .await;
        }
        // ...and a busier day after a gap, then another lone day.
        for hour in 10..15 {
            played(
                &store,
                ANA,
                &format!("2026-03-10 {hour}:00"),
                &play_of("Air", "T", "", "", 100),
            )
            .await;
        }
        played(&store, ANA, "2026-03-12 09:00", &play("Air", "T")).await;
        played(
            &store,
            ANA,
            "2026-05-01 09:00",
            &play_of("Air", "T", "", "", 600),
        )
        .await;

        let report = year_of(&store, 2026, 0).await;

        let months: Vec<i64> = report["months"]
            .as_array()
            .unwrap()
            .iter()
            .map(|month| month["plays"].as_i64().unwrap())
            .collect();
        assert_eq!(months, vec![2, 2, 6, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            report["months"][2],
            json!({"month": 3, "plays": 6, "seconds": 700})
        );
        assert_eq!(
            report["busiest_day"],
            json!({"date": "2026-03-10", "plays": 5, "seconds": 500})
        );
        assert_eq!(
            report["streak"],
            json!({"days": 4, "first": "2026-01-30", "last": "2026-02-02"})
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_first_song_of_the_year() {
        let (store, _db, dir) = store("first").await;
        played(
            &store,
            ANA,
            "2025-12-31 23:50",
            &play("Old", "Last of 2025"),
        )
        .await;
        played(
            &store,
            ANA,
            "2026-01-02 09:00",
            &play_of("Air", "Sexy Boy", "Moon Safari", "", 200),
        )
        .await;
        // Reported later (an app back online), but played first.
        played(
            &store,
            ANA,
            "2026-01-01 08:00",
            &play_of("Moby", "Porcelain", "Play", "", 200),
        )
        .await;

        let report = year_of(&store, 2026, 0).await;

        assert_eq!(
            report["first_song"],
            json!({
                "title": "Porcelain",
                "artist": "Moby",
                "album": "Play",
                "played_at": stamp(Some(at("2026-01-01 08:00"))),
                "date": "2026-01-01",
            })
        );
        // In UTC+1 the play at 23:50 UTC is the first of 2026.
        let east = year_of(&store, 2026, 60).await;
        assert_eq!(east["first_song"]["title"], "Last of 2025");
        assert_eq!(east["first_song"]["date"], "2026-01-01");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn new_artists_are_first_played_ever_that_year() {
        let (store, _db, dir) = store("newartists").await;
        played(&store, ANA, "2025-06-01 10:00", &play("Air", "T")).await;
        played(&store, ANA, "2026-02-01 10:00", &play("air", "T")).await;
        for day in [3, 4, 5] {
            played(
                &store,
                ANA,
                &format!("2026-03-0{day} 10:00"),
                &play("Portishead", "Roads"),
            )
            .await;
        }
        played(&store, ANA, "2026-11-30 10:00", &play("Moby", "Porcelain")).await;
        played(
            &store,
            ANA,
            "2027-01-10 10:00",
            &play("Burial", "Archangel"),
        )
        .await;
        played(
            &store,
            ANA,
            "2027-01-11 10:00",
            &play("Portishead", "Glory Box"),
        )
        .await;
        // Another account's first plays change nothing here.
        played(&store, BO, "2024-01-01 10:00", &play("Moby", "Porcelain")).await;

        let report = year_of(&store, 2026, 0).await;

        assert_eq!(report["new_artists"]["count"], 2);
        let top: Vec<(String, i64)> = report["new_artists"]["top"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (text_of(row, "name"), row["plays"].as_i64().unwrap()))
            .collect();
        assert_eq!(
            top,
            vec![("Portishead".to_string(), 3), ("Moby".to_string(), 1)]
        );
        assert_eq!(year_of(&store, 2025, 0).await["new_artists"]["count"], 1);
        let later = year_of(&store, 2027, 0).await;
        let later_top: Vec<String> = later["new_artists"]["top"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| text_of(row, "name"))
            .collect();
        assert_eq!(later_top, vec!["Burial"]);
        assert_eq!(later["new_artists"]["count"], 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn since_says_when_the_history_starts_inside_the_year() {
        let (history, _db, dir) = store("since").await;
        played(&history, ANA, "2026-03-14 10:00", &play("Air", "T")).await;
        played(&history, ANA, "2027-02-01 10:00", &play("Air", "T")).await;

        assert_eq!(year_of(&history, 2026, 0).await["since"], "2026-03-14");
        assert_eq!(year_of(&history, 2027, 0).await["since"], Json::Null);
        assert_eq!(year_of(&history, 2025, 0).await["since"], Json::Null);

        // A history that starts on 1 January covers the whole year.
        let (other, _db2, dir2) = store("since2").await;
        other
            .record(BO, &play("Air", "T"), Some(at("2026-01-01 00:10")), "")
            .await
            .unwrap();
        assert_eq!(
            recap(&other, BO, 2026, 0, Some(later())).await.unwrap()["since"],
            Json::Null
        );

        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    #[tokio::test]
    async fn an_empty_year() {
        let (history, _db, dir) = store("empty").await;
        played(&history, ANA, "2024-05-01 10:00", &play("Air", "T")).await;
        played(&history, ANA, "2026-05-01 10:00", &play("Air", "T")).await;

        let report = year_of(&history, 2025, 0).await;

        assert_eq!(report["years"], json!([2024, 2026]));
        assert_eq!(
            report["totals"],
            json!({"plays": 0, "seconds": 0, "songs": 0, "artists": 0, "albums": 0})
        );
        assert_eq!(report["top_artists"], json!([]));
        assert_eq!(report["top_songs"], json!([]));
        assert_eq!(report["top_albums"], json!([]));
        assert_eq!(report["genres"], json!([]));
        let months: Vec<Json> = (1..=12)
            .map(|month| json!({"month": month, "plays": 0, "seconds": 0}))
            .collect();
        assert_eq!(report["months"], Json::Array(months));
        assert_eq!(report["busiest_day"], Json::Null);
        assert_eq!(report["first_song"], Json::Null);
        assert_eq!(report["streak"], Json::Null);
        assert_eq!(report["new_artists"], json!({"count": 0, "top": []}));
        assert_eq!(report["since"], Json::Null);

        let (nobody_store, _db2, dir2) = store("empty2").await;
        let nobody = recap(&nobody_store, 99, 2026, 0, Some(later()))
            .await
            .unwrap();
        assert_eq!(nobody["years"], json!([]));
        assert_eq!(nobody["totals"]["plays"], 0);

        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    #[tokio::test]
    async fn another_accounts_plays_never_show() {
        let (store, _db, dir) = store("other").await;
        played(&store, ANA, "2026-04-01 10:00", &play("Air", "T")).await;
        played(&store, BO, "2026-04-01 10:00", &play("Secret", "T")).await;
        played(&store, BO, "2025-04-01 10:00", &play("Older secret", "T")).await;

        let report = year_of(&store, 2026, 0).await;

        assert_eq!(names(&report), vec!["Air"]);
        assert_eq!(report["years"], json!([2026]));
        assert_eq!(report["new_artists"]["count"], 1);
        assert_eq!(report["totals"]["plays"], 1);
        assert_eq!(
            recap(&store, BO, 2026, 0, Some(later())).await.unwrap()["top_artists"][0]["name"],
            "Secret"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn genres_come_from_the_years_plays() {
        let (store, _db, dir) = store("genres").await;
        played(
            &store,
            ANA,
            "2026-04-01 10:00",
            &play_of("Air", "T", "", "Trip Hop", 200),
        )
        .await;
        played(
            &store,
            ANA,
            "2026-04-02 10:00",
            &play_of("Air", "T", "", "trip hop", 200),
        )
        .await;
        played(
            &store,
            ANA,
            "2026-04-03 10:00",
            &play_of("Air", "T", "", "House", 200),
        )
        .await;
        played(
            &store,
            ANA,
            "2026-04-04 10:00",
            &play_of("Air", "T", "", "", 200),
        )
        .await;
        played(
            &store,
            ANA,
            "2025-04-01 10:00",
            &play_of("Air", "T", "", "Jazz", 200),
        )
        .await;

        let report = year_of(&store, 2026, 0).await;

        let genres: Vec<(String, i64)> = report["genres"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (text_of(row, "name"), row["plays"].as_i64().unwrap()))
            .collect();
        assert_eq!(
            genres,
            vec![("Trip Hop".to_string(), 2), ("House".to_string(), 1)]
        );
        assert_eq!(report["no_genre"]["plays"], 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_full_year_is_a_fixed_number_of_queries() {
        let (store, db, dir) = store("queries").await;
        let start = at("2026-01-01 08:00");
        for n in 0..3000i64 {
            let when = start + Duration::seconds(((n as f64) * 2.9 * 3600.0).round() as i64);
            let play = play_of(
                &format!("Artist {}", n % 40),
                &format!("Song {}", n % 300),
                "",
                "",
                180,
            );
            store
                .record(ANA, &play, Some(when), &format!("p{n}"))
                .await
                .unwrap();
        }
        db.reset_query_count();

        let report = year_of(&store, 2026, 0).await;

        assert_eq!(db.query_count(), 10);
        let month_plays: i64 = report["months"]
            .as_array()
            .unwrap()
            .iter()
            .map(|month| month["plays"].as_i64().unwrap())
            .sum();
        assert_eq!(month_plays, report["totals"]["plays"].as_i64().unwrap());
        assert_eq!(report["totals"]["plays"], 3000);
        assert_eq!(report["new_artists"]["count"], 40);

        let _ = std::fs::remove_dir_all(dir);
    }

    // ── Covers, from the library ───────────────────────────────────────

    /// A library row, as `entries_for_request` returns.
    fn entry(file: &str, artist: &str, title: &str, album: &str, cover: bool) -> Entry {
        Entry {
            file: file.into(),
            artist: artist.into(),
            album_artist: artist.into(),
            title: title.into(),
            album: album.into(),
            has_cover: cover,
            ..Default::default()
        }
    }

    #[test]
    fn covers_are_library_files_of_the_same_song_album_or_artist() {
        let mut report = json!({
            "top_artists": [{"name": "Daft Punk"}, {"name": "Moby"}],
            "top_songs": [
                {"title": "One More Time (Remastered)", "artist": "daft punk"},
                {"title": "Porcelain", "artist": "Moby"},
            ],
            "top_albums": [
                {"name": "Discovery (Deluxe Edition)", "artist": "Daft Punk"}
            ],
            "first_song": {"title": "Porcelain", "artist": "Moby"},
            "new_artists": {"count": 1, "top": [{"name": "Burial"}]},
        });
        let entries = vec![
            entry("dp/aero.mp3", "Daft Punk", "Aerodynamic", "Discovery", true),
            entry(
                "dp/omt.mp3",
                "Daft Punk",
                "One More Time",
                "Discovery",
                true,
            ),
            // No cover in the file: nothing to show.
            entry("moby/porcelain.mp3", "Moby", "Porcelain", "Play", false),
            entry(
                "other.mp3",
                "Someone Else",
                "One More Time",
                "Discovery",
                true,
            ),
        ];

        attach_covers(&mut report, &entries);

        let artist_covers: Vec<Json> = report["top_artists"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["cover_file"].clone())
            .collect();
        assert_eq!(artist_covers, vec![json!("dp/aero.mp3"), Json::Null]);
        let song_covers: Vec<Json> = report["top_songs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["cover_file"].clone())
            .collect();
        assert_eq!(song_covers, vec![json!("dp/omt.mp3"), Json::Null]);
        assert_eq!(report["top_albums"][0]["cover_file"], "dp/aero.mp3");
        assert_eq!(report["first_song"]["cover_file"], Json::Null);
        assert_eq!(report["new_artists"]["top"][0]["cover_file"], Json::Null);
    }
}
