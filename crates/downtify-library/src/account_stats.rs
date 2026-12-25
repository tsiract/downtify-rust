//! The Stats page's numbers (`GET /api/stats`).
//!
//! The Rust home of `downtify/player/account_stats.py`. Pure functions over
//! what the stores already know: the account's play history, summed up by
//! [`downtify_db::store::play_history::PlayHistory::summary`], and what the
//! account downloaded — its rows in [`downtify_db::store::track_owners`]
//! (which file, since when), matched to the library listing for each song's
//! size and artist. `crates/downtify-server/src/routes/stats.rs` does the I/O.
//!
//! Periods are the last 7, 30, 90 or 365 days, today included, or all time
//! (`0`); **Your year in music** (`crate::year_recap`) reads a calendar year,
//! the current one up to today ([`year_period`]). Days are the viewer's own:
//! the page sends its UTC offset, so a song played at 23:30 counts on that
//! day, not the next one. The chart is drawn per day for 7 and 30 days, per
//! week for 90, per month for a year, and for all time whichever fits how long
//! the history is.
//!
//! Downloads come from `track_owners`: an account owns a file from the moment
//! it asked for it — even when the file was already in the library, since it
//! is in that account's library from then on. Deleting a song drops its
//! ownership, so what was deleted since isn't counted, and the size is the
//! file's size now.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, NaiveDate, SecondsFormat, Utc};
use downtify_db::store::OwnedRow;
use downtify_db::store::play_history::{GENRE_LIMIT, GenreCount, PlaySummary};
use serde_json::{Value as Json, json};

use crate::catalog::{Entry, album_artist_of, entry_content_key, fold_text};

/// The periods the page offers, in days; `0` is all time.
pub const PERIODS: [i64; 5] = [7, 30, 90, 365, 0];
/// The period the page offers first.
pub const DEFAULT_PERIOD: i64 = 30;
/// The furthest a UTC offset can be, in minutes (UTC-12 to UTC+14).
pub const MAX_OFFSET_MINUTES: i64 = 14 * 60;
/// Artists listed under downloads.
pub const DOWNLOAD_ARTISTS: usize = 10;
/// The first year **Your year in music** can be asked for.
pub const FIRST_YEAR: i32 = 2000;

/// The chart shows one bar per day.
pub const DAY: &str = "day";
/// The chart shows one bar per week.
pub const WEEK: &str = "week";
/// The chart shows one bar per month.
pub const MONTH: &str = "month";

/// An ISO timestamp as a UTC instant; a naive timestamp counts as UTC, an
/// unreadable one is `None`.
pub fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    if value.is_empty() {
        return None;
    }
    if let Some(found) = downtify_db::time::parse_iso(value) {
        return Some(found);
    }
    chrono::NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc())
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
pub fn norm_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// Python's `int(value)`: an `int`/`float` (truncated) or a numeric string;
/// anything else (including a bool) is `None`.
fn as_int(value: &Json) -> Option<i64> {
    match value {
        Json::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64)),
        Json::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// A requested period, or its error message for one not offered.
pub fn clean_period(value: &Json) -> Result<i64, String> {
    const MESSAGE: &str = "days must be one of 7, 30, 90, 365 or 0";
    if matches!(value, Json::Bool(_)) {
        return Err(MESSAGE.to_string());
    }
    let days = as_int(value).ok_or(MESSAGE)?;
    if !PERIODS.contains(&days) {
        return Err(MESSAGE.to_string());
    }
    Ok(days)
}

/// A UTC offset in minutes east of UTC (`60` for UTC+1), or its error message.
pub fn clean_offset(value: &Json) -> Result<i64, String> {
    const MESSAGE: &str = "tz must be a UTC offset in minutes";
    let minutes = as_int(value).ok_or(MESSAGE)?;
    if minutes.abs() > MAX_OFFSET_MINUTES {
        return Err(MESSAGE.to_string());
    }
    Ok(minutes)
}

/// A requested year: from [`FIRST_YEAR`] to next year (a viewer east of UTC
/// may already be in it), or its error message.
pub fn clean_year(value: &Json, now: Option<DateTime<Utc>>) -> Result<i32, String> {
    let latest = now.unwrap_or_else(Utc::now).year() + 1;
    let message = format!("year must be from {FIRST_YEAR} to {latest}");
    if matches!(value, Json::Bool(_)) {
        return Err(message);
    }
    let year = as_int(value).ok_or_else(|| message.clone())?;
    let year = i32::try_from(year).map_err(|_| message.clone())?;
    if !(FIRST_YEAR..=latest).contains(&year) {
        return Err(message);
    }
    Ok(year)
}

/// What a period covers, in the viewer's days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    /// 7, 30, 90, 365, or 0 for all time; a calendar year's own length.
    pub days: i64,
    /// The viewer's UTC offset, in minutes.
    pub offset_minutes: i64,
    /// The viewer's today.
    pub today: NaiveDate,
    /// The first day counted; `None` for all time.
    pub first: Option<NaiveDate>,
    /// The last day counted; `None` means up to now (every period of the
    /// Stats page, which ends today).
    pub last: Option<NaiveDate>,
}

impl Period {
    /// When the viewer's *day* starts, as stored timestamps read.
    pub fn start_of(&self, day: NaiveDate) -> String {
        let midnight = day.and_hms_opt(0, 0, 0).expect("valid time").and_utc();
        (midnight - Duration::minutes(self.offset_minutes))
            .to_rfc3339_opts(SecondsFormat::Secs, false)
    }

    /// The first day's start as stored timestamps read (UTC text), or `None`
    /// for all time.
    pub fn since(&self) -> Option<String> {
        self.first.map(|day| self.start_of(day))
    }

    /// The end of the last day — the next day's start, not counted — as stored
    /// timestamps read, or `None` for a period up to now.
    pub fn until(&self) -> Option<String> {
        self.last.map(|day| self.start_of(day + Duration::days(1)))
    }

    /// The viewer's day *moment* falls on.
    pub fn local_day(&self, moment: DateTime<Utc>) -> NaiveDate {
        (moment + Duration::minutes(self.offset_minutes)).date_naive()
    }
}

/// The last *days* days up to *now*, today included (`0`: all time), in the
/// viewer's days (UTC + *offset_minutes*).
pub fn period_for(days: i64, offset_minutes: i64, now: Option<DateTime<Utc>>) -> Period {
    let now = now.unwrap_or_else(Utc::now);
    let today = (now + Duration::minutes(offset_minutes)).date_naive();
    let first = if days == 0 {
        None
    } else {
        Some(today - Duration::days(days - 1))
    };
    Period {
        days,
        offset_minutes,
        today,
        first,
        last: None,
    }
}

/// The calendar *year* in the viewer's days (UTC + *offset_minutes*):
/// 1 January to 31 December, or to today while it runs.
pub fn year_period(year: i32, offset_minutes: i64, now: Option<DateTime<Utc>>) -> Period {
    let today = period_for(0, offset_minutes, now).today;
    let first = NaiveDate::from_ymd_opt(year, 1, 1).expect("valid year");
    let mut last = NaiveDate::from_ymd_opt(year, 12, 31).expect("valid year");
    if first <= today && today < last {
        last = today;
    }
    Period {
        days: (last - first).num_days() + 1,
        offset_minutes,
        today,
        first: Some(first),
        last: Some(last),
    }
}

/// Day, week or month: what the chart shows one bar per.
pub fn bucket_unit(days: i64, first: NaiveDate, today: NaiveDate) -> &'static str {
    if days == 7 || days == 30 {
        return DAY;
    }
    if days == 90 {
        return WEEK;
    }
    if days == 365 {
        return MONTH;
    }
    let span = (today - first).num_days() + 1;
    if span <= 31 {
        return DAY;
    }
    if span <= 26 * 7 {
        return WEEK;
    }
    MONTH
}

/// The first day of each bar from *first* to *today*, oldest first.
///
/// Days are days; weeks are seven days ending today (the oldest cut at
/// *first*); months are calendar months, the first one starting at *first*.
pub fn bucket_starts(first: NaiveDate, today: NaiveDate, unit: &str) -> Vec<NaiveDate> {
    let first = first.min(today);
    if unit == DAY {
        let count = (today - first).num_days() + 1;
        return (0..count).map(|n| first + Duration::days(n)).collect();
    }
    if unit == WEEK {
        let mut starts: Vec<NaiveDate> = Vec::new();
        let mut start = today - Duration::days(6);
        while start > first {
            starts.push(start);
            start -= Duration::days(7);
        }
        starts.push(first);
        starts.reverse();
        return starts;
    }
    let mut starts = vec![first];
    let mut year = first.year();
    let mut month = first.month();
    loop {
        month += 1;
        if month > 12 {
            year += 1;
            month = 1;
        }
        let start = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month");
        if start > today {
            return starts;
        }
        starts.push(start);
    }
}

/// The last day of the bar at *index* (the day before the next bar, or today).
fn bucket_end(starts: &[NaiveDate], index: usize, today: NaiveDate) -> NaiveDate {
    if index + 1 < starts.len() {
        return starts[index + 1] - Duration::days(1);
    }
    today
}

/// A time bucket of the play history (a stored timestamp's first 13 or 16
/// characters: `'2026-12-02T10'`, `'2026-12-02T10:05'`) as the UTC moment it
/// starts, or `None`.
pub fn bucket_moment(bucket: &str) -> Option<DateTime<Utc>> {
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(bucket, "%Y-%m-%dT%H:%M") {
        return Some(naive.and_utc());
    }
    // chrono can't build a `NaiveTime` from `%H` alone (unlike Python's
    // `strptime`), so a 13-character hour bucket gets its `:00` added.
    let with_minutes = format!("{bucket}:00");
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(&with_minutes, "%Y-%m-%dT%H:%M") {
        return Some(naive.and_utc());
    }
    None
}

/// A library file the account owns, and since when (its day).
#[derive(Debug, Clone, PartialEq)]
pub struct OwnedSong {
    /// The library listing row.
    pub entry: Entry,
    /// The viewer's day it came to own it.
    pub day: NaiveDate,
}

/// The library rows (*entries*) of the files in *owned* (the account's
/// `track_owners` rows: `content_key`, `added_at`, `stored_path`) it came to
/// own during *period*. A row matches its file by content key, else by path;
/// one whose file is gone (or can't be told) is left out, and so is a file
/// owned twice.
pub fn owned_songs(owned: &[OwnedRow], entries: &[Entry], period: &Period) -> Vec<OwnedSong> {
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut by_path: HashMap<String, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let key = entry_content_key(entry);
        if !key.is_empty() {
            by_key.entry(key).or_insert(index);
        }
        by_path.entry(norm_path(&entry.file)).or_insert(index);
    }
    let mut found: Vec<OwnedSong> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in owned {
        let Some(moment) = parse_time(&row.added_at) else {
            continue;
        };
        let day = period.local_day(moment);
        if let Some(first) = period.first
            && day < first
        {
            continue;
        }
        let index = by_key
            .get(&row.content_key)
            .copied()
            .or_else(|| by_path.get(&norm_path(&row.stored_path)).copied());
        let Some(index) = index else {
            continue;
        };
        let name = norm_path(&entries[index].file);
        if !seen.insert(name) {
            continue;
        }
        found.push(OwnedSong {
            entry: entries[index].clone(),
            day,
        });
    }
    found
}

/// The file's size now, never negative.
fn size(entry: &Entry) -> i64 {
    entry.size.max(0)
}

/// One artist's downloads, before ranking.
struct ArtistDownloads {
    key: String,
    name: String,
    songs: i64,
    bytes: i64,
}

/// `{songs, bytes, top_artists}` for *songs*: how many, their size now, and
/// the [`DOWNLOAD_ARTISTS`] artists with the most of them (as the Library
/// groups songs under an artist).
pub fn download_summary(songs: &[OwnedSong]) -> Json {
    let mut artists: HashMap<String, ArtistDownloads> = HashMap::new();
    let mut bytes = 0i64;
    for song in songs {
        let size = size(&song.entry);
        bytes += size;
        let name = album_artist_of(&song.entry);
        if name.is_empty() {
            continue;
        }
        let key = fold_text(&name);
        let entry = artists.entry(key.clone()).or_insert(ArtistDownloads {
            key,
            name: name.clone(),
            songs: 0,
            bytes: 0,
        });
        entry.songs += 1;
        entry.bytes += size;
    }
    let mut ranked: Vec<ArtistDownloads> = artists.into_values().collect();
    ranked.sort_by(|a, b| (-a.songs, -a.bytes, &a.key).cmp(&(-b.songs, -b.bytes, &b.key)));
    let top: Vec<Json> = ranked
        .iter()
        .take(DOWNLOAD_ARTISTS)
        .map(|entry| json!({"name": entry.name, "songs": entry.songs, "bytes": entry.bytes}))
        .collect();
    json!({"songs": songs.len(), "bytes": bytes, "top_artists": top})
}

/// One genre, merged across spellings.
struct GenreEntry {
    key: String,
    name: String,
    plays: i64,
    seconds: i64,
    /// The plays of the single spelling the name comes from.
    best: i64,
}

/// Plays per genre, spellings that differ only in case or accents merged
/// under the most played one: `(genres, other_genres, no_genre)` — the
/// [`GENRE_LIMIT`] biggest by name, what the rest add up to, and the plays
/// whose song has no genre.
pub fn genre_breakdown(rows: &[GenreCount]) -> (Vec<Json>, Json, Json) {
    let mut merged: HashMap<String, GenreEntry> = HashMap::new();
    let mut no_plays = 0i64;
    let mut no_seconds = 0i64;
    for row in rows {
        let name = row.genre.trim();
        if name.is_empty() {
            no_plays += row.plays;
            no_seconds += row.seconds;
            continue;
        }
        let key = fold_text(name);
        let entry = merged.entry(key.clone()).or_insert(GenreEntry {
            key,
            name: name.to_string(),
            plays: 0,
            seconds: 0,
            best: -1,
        });
        entry.plays += row.plays;
        entry.seconds += row.seconds;
        if row.plays > entry.best || (row.plays == entry.best && name < entry.name.as_str()) {
            entry.name = name.to_string();
            entry.best = row.plays;
        }
    }
    let mut ranked: Vec<GenreEntry> = merged.into_values().collect();
    ranked.sort_by(|a, b| (-a.plays, -a.seconds, &a.key).cmp(&(-b.plays, -b.seconds, &b.key)));
    let limit = GENRE_LIMIT.min(ranked.len());
    let genres: Vec<Json> = ranked[..limit]
        .iter()
        .map(|entry| json!({"name": entry.name, "plays": entry.plays, "seconds": entry.seconds}))
        .collect();
    let rest = &ranked[limit..];
    let other = json!({
        "count": rest.len(),
        "plays": rest.iter().map(|entry| entry.plays).sum::<i64>(),
        "seconds": rest.iter().map(|entry| entry.seconds).sum::<i64>(),
    });
    (
        genres,
        other,
        json!({"plays": no_plays, "seconds": no_seconds}),
    )
}

/// Everything the Stats page shows for *period*.
///
/// *listening* is [`downtify_db::store::play_history::PlayHistory::summary`]
/// for the period, *songs* [`owned_songs`], *first_played* when the account's
/// history starts (any period), *years* the years it has plays in (the page's
/// **Your year in music** cards). The chart's bars (`series`) hold plays,
/// seconds, songs downloaded and their size.
pub fn stats_report(
    period: &Period,
    listening: &PlaySummary,
    songs: &[OwnedSong],
    first_played: Option<&str>,
    years: &[i64],
) -> Json {
    // (moment, plays, seconds) for every bucket that is a real timestamp.
    let hours: Vec<(DateTime<Utc>, i64, i64)> = listening
        .hours
        .iter()
        .filter_map(|row| bucket_moment(&row.hour).map(|moment| (moment, row.plays, row.seconds)))
        .collect();

    let first = match period.first {
        Some(first) => first,
        None => {
            let mut days: Vec<NaiveDate> = hours
                .iter()
                .map(|(moment, _, _)| period.local_day(*moment))
                .collect();
            days.extend(songs.iter().map(|song| song.day));
            days.into_iter().min().unwrap_or(period.today)
        }
    };
    let unit = bucket_unit(period.days, first, period.today);
    let starts = bucket_starts(first, period.today, unit);

    // [plays, seconds, songs, bytes] per bar.
    let mut buckets = vec![[0i64; 4]; starts.len()];
    let index_of = |day: NaiveDate| -> usize {
        // A play from just before the first day (an hour that straddles a
        // half-hour offset's midnight) goes in the first bar, so the bars
        // always add up to the totals.
        starts
            .partition_point(|start| *start <= day)
            .saturating_sub(1)
    };
    for (moment, plays, seconds) in &hours {
        let index = index_of(period.local_day(*moment));
        buckets[index][0] += plays;
        buckets[index][1] += seconds;
    }
    for song in songs {
        let index = index_of(song.day);
        buckets[index][2] += 1;
        buckets[index][3] += size(&song.entry);
    }

    let series: Vec<Json> = starts
        .iter()
        .enumerate()
        .map(|(index, start)| {
            json!({
                "plays": buckets[index][0],
                "seconds": buckets[index][1],
                "songs": buckets[index][2],
                "bytes": buckets[index][3],
                "start": start.format("%Y-%m-%d").to_string(),
                "end": bucket_end(&starts, index, period.today)
                    .format("%Y-%m-%d")
                    .to_string(),
            })
        })
        .collect();

    let (genres, other_genres, no_genre) = genre_breakdown(&listening.genres);
    let mut summary = serde_json::Map::new();
    summary.insert("plays".to_string(), json!(listening.plays));
    summary.insert("seconds".to_string(), json!(listening.seconds));
    summary.insert("tracks".to_string(), json!(listening.tracks));
    summary.insert("artists".to_string(), json!(listening.artists));
    summary.insert("albums".to_string(), json!(listening.albums));
    summary.insert(
        "top_artists".to_string(),
        Json::Array(listening.top_artists.clone()),
    );
    summary.insert(
        "top_albums".to_string(),
        Json::Array(listening.top_albums.clone()),
    );
    summary.insert(
        "top_tracks".to_string(),
        Json::Array(listening.top_tracks.clone()),
    );
    summary.insert("genres".to_string(), Json::Array(genres));
    summary.insert("other_genres".to_string(), other_genres);
    summary.insert("no_genre".to_string(), no_genre);

    json!({
        "days": period.days,
        "from": first.format("%Y-%m-%d").to_string(),
        "to": period.today.format("%Y-%m-%d").to_string(),
        "unit": unit,
        "tracked_since": first_played,
        "years": years,
        "listening": Json::Object(summary),
        "downloads": download_summary(songs),
        "series": series,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;
    use downtify_db::store::play_history::HourCount;

    /// A UTC moment from `'2026-12-02 12:00'`.
    fn at(text: &str) -> DateTime<Utc> {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
            .expect("valid moment")
            .and_utc()
    }

    /// A calendar date.
    fn day(year: i32, month: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, d).expect("valid date")
    }

    /// A listening summary whose totals and hours are those of `rows`.
    fn hours(rows: &[(&str, i64, i64)]) -> PlaySummary {
        PlaySummary {
            plays: rows.iter().map(|row| row.1).sum(),
            seconds: rows.iter().map(|row| row.2).sum(),
            tracks: 0,
            artists: 0,
            albums: 0,
            top_artists: Vec::new(),
            top_albums: Vec::new(),
            top_tracks: Vec::new(),
            genres: Vec::new(),
            hours: rows
                .iter()
                .map(|(hour, plays, seconds)| HourCount {
                    hour: (*hour).to_string(),
                    plays: *plays,
                    seconds: *seconds,
                })
                .collect(),
        }
    }

    #[test]
    fn a_bucket_is_a_hour_or_a_minute() {
        assert_eq!(bucket_moment("2026-11-30T10"), Some(at("2026-11-30 10:00")));
        assert_eq!(
            bucket_moment("2026-11-30T10:05"),
            Some(at("2026-11-30 10:05"))
        );
        assert_eq!(bucket_moment("nonsense"), None);
        assert_eq!(bucket_moment(""), None);
    }

    #[test]
    fn the_offered_periods_are_kept_and_the_rest_refused() {
        for value in [7, 0] {
            assert_eq!(clean_period(&json!(value)).unwrap(), value);
        }
        assert_eq!(clean_period(&json!("30")).unwrap(), 30);
        assert_eq!(clean_period(&json!(90)).unwrap(), 90);
        assert_eq!(clean_period(&json!(365)).unwrap(), 365);
        assert_eq!(clean_period(&json!("0")).unwrap(), 0);
        for value in [
            json!(5),
            json!(-7),
            json!("week"),
            json!(null),
            json!(true),
            json!(3650),
        ] {
            assert!(clean_period(&value).unwrap_err().contains("days"));
        }
    }

    #[test]
    fn an_offset_is_bounded() {
        assert_eq!(clean_offset(&json!("-300")).unwrap(), -300);
        assert_eq!(clean_offset(&json!(0)).unwrap(), 0);
        for value in [json!("abc"), json!(2000), json!(-900)] {
            assert!(clean_offset(&value).unwrap_err().contains("tz"));
        }
    }

    #[test]
    fn the_years_one_may_ask_for_and_the_rest_refused() {
        let later = at("2028-03-01 12:00");
        assert_eq!(clean_year(&json!(2000), Some(later)).unwrap(), 2000);
        assert_eq!(clean_year(&json!("2026"), Some(later)).unwrap(), 2026);
        assert_eq!(clean_year(&json!(2029), Some(later)).unwrap(), 2029);
        for value in [
            json!(1999),
            json!(2030),
            json!("last"),
            json!(null),
            json!(true),
            json!("20.5"),
        ] {
            assert!(
                clean_year(&value, Some(later))
                    .unwrap_err()
                    .contains("year")
            );
        }
    }

    #[test]
    fn a_period_is_counted_in_the_viewers_days() {
        let late = at("2026-12-01 23:30");
        let utc = period_for(7, 0, Some(late));
        let tokyo = period_for(7, 9 * 60, Some(late));

        assert_eq!(
            (utc.first, utc.today),
            (Some(day(2026, 11, 25)), day(2026, 12, 1))
        );
        assert_eq!(utc.since().as_deref(), Some("2026-11-25T00:00:00+00:00"));
        assert_eq!(
            (tokyo.first, tokyo.today),
            (Some(day(2026, 11, 26)), day(2026, 12, 2))
        );
        assert_eq!(tokyo.since().as_deref(), Some("2026-11-25T15:00:00+00:00"));
        assert!(period_for(0, 0, Some(late)).since().is_none());
    }

    #[test]
    fn bars_are_days_weeks_or_months() {
        let today = day(2026, 12, 2);
        assert_eq!(bucket_unit(7, today, today), DAY);
        assert_eq!(bucket_unit(30, today, today), DAY);
        assert_eq!(bucket_unit(90, today, today), WEEK);
        assert_eq!(bucket_unit(365, today, today), MONTH);
        assert_eq!(bucket_unit(0, today - Duration::days(20), today), DAY);
        assert_eq!(bucket_unit(0, today - Duration::days(100), today), WEEK);
        assert_eq!(bucket_unit(0, day(2024, 1, 5), today), MONTH);
    }

    #[test]
    fn weeks_end_today_and_months_are_calendar_months() {
        let today = day(2026, 12, 2);
        let weeks = bucket_starts(today - Duration::days(89), today, WEEK);
        let months = bucket_starts(day(2025, 12, 3), today, MONTH);

        assert_eq!(weeks.len(), 13);
        assert_eq!(weeks[0], today - Duration::days(89));
        assert_eq!(weeks[weeks.len() - 1], today - Duration::days(6));
        for pair in weeks.windows(2).skip(1) {
            assert_eq!((pair[1] - pair[0]).num_days(), 7);
        }
        assert_eq!(months[0], day(2025, 12, 3));
        assert_eq!(&months[1..3], &[day(2026, 1, 1), day(2026, 2, 1)]);
        assert_eq!(months[months.len() - 1], day(2026, 12, 1));
        assert_eq!(months.len(), 13);
        assert_eq!(bucket_starts(today, today, DAY), vec![today]);
    }

    #[test]
    fn the_bars_add_up_to_the_totals_in_the_viewers_days() {
        let period = period_for(7, 120, Some(at("2026-12-02 12:00")));
        let listening = hours(&[("2026-12-01T22", 2, 400), ("2026-11-28T09", 1, 60)]);

        let report = stats_report(&period, &listening, &[], None, &[]);
        let series = report["series"].as_array().unwrap();
        let by_day = |start: &str| -> i64 {
            series.iter().find(|bar| bar["start"] == start).unwrap()["plays"]
                .as_i64()
                .unwrap()
        };
        let sum = |key: &str| {
            series
                .iter()
                .map(|bar| bar[key].as_i64().unwrap())
                .sum::<i64>()
        };

        // 22:00 UTC is midnight in UTC+2: the next day.
        assert_eq!(by_day("2026-12-02"), 2);
        assert_eq!(by_day("2026-11-28"), 1);
        assert_eq!(sum("plays"), 3);
        assert_eq!(sum("seconds"), 460);
        assert_eq!(report["unit"], DAY);
        assert_eq!(report["from"], "2026-11-26");
        assert_eq!(report["to"], "2026-12-02");
        assert!(report["listening"].get("hours").is_none());
    }

    #[test]
    fn all_time_starts_at_the_first_play_or_download() {
        let period = period_for(0, 0, Some(at("2026-12-02 12:00")));
        let entry = Entry {
            file: "a.mp3".into(),
            size: 10,
            artist: "Air".into(),
            ..Default::default()
        };
        let song = OwnedSong {
            entry,
            day: day(2026, 6, 1),
        };

        let report = stats_report(
            &period,
            &hours(&[("2026-11-30T10", 1, 10)]),
            std::slice::from_ref(&song),
            Some("x"),
            &[],
        );
        assert_eq!(report["from"], "2026-06-01");
        assert_eq!(report["unit"], MONTH);
        assert_eq!(report["series"][0]["songs"], 1);
        let plays: Vec<i64> = report["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bar| bar["plays"].as_i64().unwrap())
            .collect();
        assert_eq!(plays, vec![0, 0, 0, 0, 0, 1, 0]);
        assert_eq!(report["series"][5]["start"], "2026-11-01");
        assert_eq!(report["tracked_since"], "x");

        let empty = stats_report(&period, &hours(&[]), &[], None, &[]);
        assert_eq!(empty["from"], "2026-12-02");
        assert_eq!(empty["to"], "2026-12-02");
        assert_eq!(empty["series"].as_array().unwrap().len(), 1);
    }

    fn entry(file: &str, size: i64, artist: &str) -> Entry {
        Entry {
            file: file.into(),
            size,
            artist: artist.into(),
            ..Default::default()
        }
    }

    fn owned(entry: &Entry, when: DateTime<Utc>, content_key: Option<&str>) -> OwnedRow {
        OwnedRow {
            content_key: content_key
                .map(str::to_string)
                .unwrap_or_else(|| entry_content_key(entry)),
            added_at: when.to_rfc3339(),
            stored_path: entry.file.clone(),
        }
    }

    #[test]
    fn downloads_are_the_owned_files_still_in_the_library() {
        let now = at("2026-12-02 12:00");
        let air = entry("Air/a.mp3", 100, "Air");
        let air_two = entry("Air/b.mp3", 50, "Air");
        let moved = entry("Elsewhere/c.mp3", 30, "Portishead");
        let old = entry("Old/d.mp3", 999, "Old");
        let rows = vec![
            owned(&air, now - Duration::days(1), None),
            owned(&air_two, now - Duration::days(2), None),
            // Its key went stale: found by its path.
            owned(&moved, now - Duration::days(3), Some("stale")),
            owned(&old, now - Duration::days(40), None),
            // Deleted since: no library row.
            owned(&entry("Gone.mp3", 7, "Air"), now, None),
            OwnedRow {
                content_key: "x".into(),
                added_at: "not a date".into(),
                stored_path: String::new(),
            },
        ];
        let period = period_for(30, 0, Some(now));
        let entries = vec![air.clone(), air_two, moved, old.clone()];

        let songs = owned_songs(&rows, &entries, &period);
        let summary = download_summary(&songs);

        assert_eq!(summary["songs"], 3);
        assert_eq!(summary["bytes"], 180);
        assert_eq!(
            summary["top_artists"],
            json!([
                {"name": "Air", "songs": 2, "bytes": 150},
                {"name": "Portishead", "songs": 1, "bytes": 30},
            ])
        );
        let all = owned_songs(&rows, &[air, old], &period_for(0, 0, Some(now)));
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn genres_merge_case_and_keep_a_bounded_list() {
        let mut rows = vec![
            GenreCount {
                genre: "Trip Hop".into(),
                plays: 3,
                seconds: 0,
            },
            GenreCount {
                genre: String::new(),
                plays: 1,
                seconds: 0,
            },
        ];
        for n in 0..(GENRE_LIMIT + 2) {
            rows.push(GenreCount {
                genre: format!("Genre {n:02}"),
                plays: 1,
                seconds: n as i64,
            });
        }

        let (genres, other, no_genre) = genre_breakdown(&rows);

        assert_eq!(
            genres[0],
            json!({"name": "Trip Hop", "plays": 3, "seconds": 0})
        );
        assert_eq!(genres.len(), GENRE_LIMIT);
        assert_eq!(other["count"], 3);
        assert_eq!(other["plays"], 3);
        assert_eq!(no_genre, json!({"plays": 1, "seconds": 0}));
    }
}
