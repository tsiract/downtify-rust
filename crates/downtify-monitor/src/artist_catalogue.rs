//! What a watched artist has released, and what the library has of it
//! (`CAP-08`, `RG-RECIPE-08`).
//!
//! Every sweep of an artist watch lists the artist's discography from its
//! catalogues. [`ArtistCatalogue`] keeps the last listing of each release so
//! the watch's page can show the whole catalogue without asking the catalogues
//! again, plus two things learnt along the way: how many tracks a release has
//! (once its tracklist was read) and whether it turned out not to be the
//! artist's own (a guest spot, a bootleg). It also keeps the user's **choice**
//! per release, like Lidarr's per-album monitoring: `on` downloads it even when
//! its type isn't watched, `off` never downloads it, `""` follows the watch.
//!
//! [`catalogue_view`] puts it together for `GET
//! /api/monitor/playlists/{id}/releases`: one row per release - the same album
//! listed by two catalogues is one row - with its state (`complete`, `partly`,
//! `missing`, `upcoming`, `skipped`, `not_watched`, `off`, `not_own`).
//!
//! This ports `downtify/monitor/artist_catalogue.py`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Local, NaiveDate, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use downtify_core::naming::file_name_key;
use downtify_db::{AnyRow, Backend, Conn, Db, Result as DbResult, StoreGroup, Value as DbValue};
use downtify_library::catalog::song_key;
use downtify_sources::musicbrainz;

use crate::watch::release_type_label;

/// The choices a user may set on a release: follow the watch, download it,
/// never download it.
pub const CHOICES: [&str; 3] = ["", "on", "off"];

/// Row order of the states when one release is listed twice: the best news
/// wins.
const STATE_ORDER: [&str; 8] = [
    "complete",
    "partly",
    "upcoming",
    "missing",
    "skipped",
    "not_watched",
    "off",
    "not_own",
];

/// The `artist_catalogue` and `artist_catalogue_tracks` tables of the monitor
/// database.
pub const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS artist_catalogue (
    playlist_id INTEGER NOT NULL,
    album_id TEXT NOT NULL,
    name TEXT NOT NULL,
    release_type TEXT NOT NULL DEFAULT '',
    kinds TEXT NOT NULL DEFAULT '',
    year TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL DEFAULT '',
    cover_url TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    position INTEGER NOT NULL DEFAULT 0,
    track_total INTEGER NOT NULL DEFAULT 0,
    not_own INTEGER NOT NULL DEFAULT 0,
    choice TEXT NOT NULL DEFAULT '',
    listed_at TEXT NOT NULL,
    release_date TEXT NOT NULL DEFAULT '',
    announced_at TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (playlist_id, album_id),
    FOREIGN KEY (playlist_id) REFERENCES monitored_playlists(id)
        ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS artist_catalogue_tracks (
    playlist_id INTEGER NOT NULL,
    album_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    artists TEXT NOT NULL DEFAULT '[]',
    duration REAL NOT NULL DEFAULT 0,
    PRIMARY KEY (playlist_id, album_id, position),
    FOREIGN KEY (playlist_id) REFERENCES monitored_playlists(id)
        ON DELETE CASCADE
);
";

/// One `artist_catalogue` row: a release a sweep has listed.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogueRow {
    /// The release's catalogue id.
    pub album_id: String,
    /// Its name, as the catalogue lists it.
    pub name: String,
    /// Its catalogue label (`album`, `Single`, `EP`, …).
    pub release_type: String,
    /// Its MusicBrainz secondary types, comma-joined (the raw column).
    pub kinds: String,
    /// Its year, as a string.
    pub year: String,
    /// The catalogue it came from.
    pub source: String,
    /// Its cover URL.
    pub cover_url: String,
    /// Its page URL.
    pub url: String,
    /// Its place in the sweep's listing.
    pub position: i64,
    /// How many tracks it has (0 until its tracklist was read).
    pub track_total: i64,
    /// Whether it turned out not to be the artist's own.
    pub not_own: bool,
    /// The user's choice (`''`, `on` or `off`).
    pub choice: String,
    /// When the sweep listed it (UTC ISO-8601).
    pub listed_at: String,
    /// Its release day (`YYYY-MM-DD`, `YYYY-MM` or `YYYY`), `''` without one.
    pub release_date: String,
    /// When it was announced as new (UTC ISO-8601), `''` before.
    pub announced_at: String,
}

/// One track of a release's kept tracklist.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CatalogueTrack {
    /// Its position on the release, from 1.
    pub position: i64,
    /// Its title.
    pub name: String,
    /// Its credited artists.
    pub artists: Vec<String>,
    /// Its length in seconds (0 when unknown).
    pub duration: f64,
}

/// The live library listing a release's tracklist is counted against.
///
/// The Monitor's "what do I have" is the library: whether a file holds a track
/// (by artist, title and length) and whether a file the watch recorded is still
/// listed. The serving layer implements this over its library snapshot.
pub trait LibrarySongs: Send + Sync {
    /// The stored file holding *track*, or `None`.
    fn find(&self, track: &CatalogueTrack) -> Option<String>;
    /// Whether the library still lists *filename*.
    fn holds(&self, filename: &str) -> bool;
}

/// The `artist_catalogue` table of the monitor database.
#[derive(Clone)]
pub struct ArtistCatalogue {
    db: Db,
}

impl ArtistCatalogue {
    /// A catalogue over *db*.
    pub fn new(db: Db) -> Self {
        ArtistCatalogue { db }
    }

    /// The `monitor` group connection.
    pub async fn conn(&self) -> DbResult<Conn> {
        self.db.conn(StoreGroup::Monitor).await
    }

    /// Create the tables when they are missing.
    ///
    /// On the server backend the migrations own the schema, so only the SQLite
    /// DDL runs here.
    pub async fn ensure_schema(&self) -> DbResult<()> {
        if self.db.backend() == Backend::Sqlite {
            self.conn().await?.execute_script(SQLITE_SCHEMA).await?;
        }
        Ok(())
    }

    /// Keep a sweep's listing (what a release is called, its type, cover…).
    ///
    /// What was learnt about a release and the user's choice are kept as they
    /// are.
    pub async fn record(&self, playlist_id: i64, albums: &[Value]) -> DbResult<()> {
        let conn = self.conn().await?;
        let now = downtify_db::time::now_iso();
        for (position, album) in albums.iter().enumerate() {
            let album_id = str_field(album.get("album_id"));
            if album_id.is_empty() {
                continue;
            }
            conn.execute(
                "INSERT INTO artist_catalogue
                   (playlist_id, album_id, name, release_type, kinds, year,
                    source, cover_url, url, position, listed_at, release_date)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(playlist_id, album_id) DO UPDATE SET
                   name = excluded.name,
                   release_type = excluded.release_type,
                   kinds = excluded.kinds,
                   year = excluded.year,
                   release_date = excluded.release_date,
                   source = excluded.source,
                   cover_url = excluded.cover_url,
                   url = excluded.url,
                   position = excluded.position,
                   listed_at = excluded.listed_at",
                &[
                    DbValue::int(playlist_id),
                    DbValue::text(album_id.clone()),
                    DbValue::text(str_or(album.get("name"), &album_id)),
                    DbValue::text(str_field(album.get("release_type"))),
                    DbValue::text(kinds_join(album)),
                    DbValue::text(str_field(album.get("year"))),
                    DbValue::text(source_of(&album_id, album.get("source"))),
                    DbValue::text(str_field(album.get("cover_url"))),
                    DbValue::text(str_field(album.get("url"))),
                    DbValue::int(position as i64),
                    DbValue::text(now.clone()),
                    DbValue::text(release_day(album)),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// Whether one of the watch's announced releases has come out since its
    /// last check: the day it is due, whatever the interval.
    pub async fn release_day_arrived(
        &self,
        playlist_id: i64,
        last_checked: Option<&str>,
    ) -> DbResult<bool> {
        let Some(raw) = last_checked else {
            return Ok(false);
        };
        let Some(checked) = parse_checked(raw) else {
            return Ok(false);
        };
        let since = checked
            .with_timezone(&Local)
            .date_naive()
            .format("%Y-%m-%d")
            .to_string();
        let today = today_local().format("%Y-%m-%d").to_string();
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT 1 FROM artist_catalogue WHERE playlist_id = ? \
                 AND length(release_date) = 10 AND release_date > ? \
                 AND release_date <= ? LIMIT 1",
                &[
                    DbValue::int(playlist_id),
                    DbValue::text(since),
                    DbValue::text(today),
                ],
            )
            .await?;
        Ok(row.is_some())
    }

    /// Keep a release's tracklist (and its track count).
    pub async fn store_tracks(
        &self,
        playlist_id: i64,
        album_id: &str,
        songs: &[Value],
    ) -> DbResult<()> {
        let conn = self.conn().await?;
        conn.execute(
            "DELETE FROM artist_catalogue_tracks \
             WHERE playlist_id = ? AND album_id = ?",
            &[DbValue::int(playlist_id), DbValue::text(album_id)],
        )
        .await?;
        for (index, song) in songs.iter().enumerate() {
            let artists: Vec<String> = match song.get("artists") {
                Some(Value::Array(rows)) => rows.iter().map(py_str).collect(),
                _ => Vec::new(),
            };
            conn.execute(
                "INSERT INTO artist_catalogue_tracks VALUES (?,?,?,?,?,?)",
                &[
                    DbValue::int(playlist_id),
                    DbValue::text(album_id),
                    DbValue::int((index + 1) as i64),
                    DbValue::text(str_field(song.get("name"))),
                    DbValue::text(serde_json::to_string(&artists).unwrap_or_default()),
                    DbValue::float(song.get("duration").and_then(Value::as_f64).unwrap_or(0.0)),
                ],
            )
            .await?;
        }
        conn.execute(
            "UPDATE artist_catalogue SET track_total = ? \
             WHERE playlist_id = ? AND album_id = ?",
            &[
                DbValue::int(songs.len() as i64),
                DbValue::int(playlist_id),
                DbValue::text(album_id),
            ],
        )
        .await?;
        Ok(())
    }

    /// `{album id: [track]}` for the releases whose tracklist is kept.
    pub async fn tracks(&self, playlist_id: i64) -> DbResult<HashMap<String, Vec<CatalogueTrack>>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT * FROM artist_catalogue_tracks WHERE playlist_id = ? \
                 ORDER BY album_id, position",
                &[DbValue::int(playlist_id)],
            )
            .await?;
        let mut found: HashMap<String, Vec<CatalogueTrack>> = HashMap::new();
        for row in &rows {
            let artists: Vec<String> =
                serde_json::from_str(&row.text("artists")?).unwrap_or_default();
            found
                .entry(row.text("album_id")?)
                .or_default()
                .push(CatalogueTrack {
                    position: row.i64("position")?,
                    name: row.text("name")?,
                    artists,
                    duration: row.f64("duration")?,
                });
        }
        Ok(found)
    }

    /// Set a release's track count.
    pub async fn set_total(&self, playlist_id: i64, album_id: &str, total: i64) -> DbResult<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE artist_catalogue SET track_total = ? \
                 WHERE playlist_id = ? AND album_id = ?",
                &[
                    DbValue::int(total),
                    DbValue::int(playlist_id),
                    DbValue::text(album_id),
                ],
            )
            .await?;
        Ok(())
    }

    /// Remember a release turned out not to be the artist's own.
    pub async fn set_not_own(&self, playlist_id: i64, album_id: &str) -> DbResult<()> {
        self.conn()
            .await?
            .execute(
                "UPDATE artist_catalogue SET not_own = 1 \
                 WHERE playlist_id = ? AND album_id = ?",
                &[DbValue::int(playlist_id), DbValue::text(album_id)],
            )
            .await?;
        Ok(())
    }

    /// The releases a "new releases" notification already named.
    pub async fn announced(&self, playlist_id: i64) -> DbResult<HashSet<String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT album_id FROM artist_catalogue \
                 WHERE playlist_id = ? AND announced_at != ''",
                &[DbValue::int(playlist_id)],
            )
            .await?;
        rows.iter().map(|row| row.text("album_id")).collect()
    }

    /// Remember that *album_ids* were announced as new. A release is news once,
    /// however long it takes to complete.
    pub async fn mark_announced(&self, playlist_id: i64, album_ids: &[String]) -> DbResult<()> {
        let conn = self.conn().await?;
        let now = downtify_db::time::now_iso();
        for album_id in album_ids {
            conn.execute(
                "UPDATE artist_catalogue SET announced_at = ? \
                 WHERE playlist_id = ? AND album_id = ? AND announced_at = ''",
                &[
                    DbValue::text(now.clone()),
                    DbValue::int(playlist_id),
                    DbValue::text(album_id),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// `{album id: 'on' | 'off'}` for releases the user switched.
    pub async fn choices(&self, playlist_id: i64) -> DbResult<HashMap<String, String>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT album_id, choice FROM artist_catalogue \
                 WHERE playlist_id = ? AND choice != ''",
                &[DbValue::int(playlist_id)],
            )
            .await?;
        let mut found = HashMap::new();
        for row in &rows {
            found.insert(row.text("album_id")?, row.text("choice")?);
        }
        Ok(found)
    }

    /// Switch releases `on`, `off` or back to the watch's rules (`""`).
    /// Returns how many of *album_ids* the watch lists.
    pub async fn set_choice(
        &self,
        playlist_id: i64,
        album_ids: &[String],
        choice: &str,
    ) -> DbResult<u64> {
        if !CHOICES.contains(&choice) {
            return Err(downtify_db::DbError::message(format!(
                "unknown choice {choice:?}"
            )));
        }
        let conn = self.conn().await?;
        let mut changed = 0u64;
        for album_id in album_ids {
            changed += conn
                .execute(
                    "UPDATE artist_catalogue SET choice = ? \
                     WHERE playlist_id = ? AND album_id = ?",
                    &[
                        DbValue::text(choice),
                        DbValue::int(playlist_id),
                        DbValue::text(album_id),
                    ],
                )
                .await?;
        }
        Ok(changed)
    }

    /// Every release the watch lists, in the sweep's order.
    pub async fn rows(&self, playlist_id: i64) -> DbResult<Vec<CatalogueRow>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT * FROM artist_catalogue WHERE playlist_id = ? \
                 ORDER BY position, album_id",
                &[DbValue::int(playlist_id)],
            )
            .await?;
        rows.iter().map(row_to_catalogue).collect()
    }

    /// `{album id: skipped}` for the releases a sweep processed.
    pub async fn seen(&self, playlist_id: i64) -> DbResult<HashMap<String, bool>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT album_id, skipped FROM seen_albums WHERE playlist_id = ?",
                &[DbValue::int(playlist_id)],
            )
            .await?;
        let mut found = HashMap::new();
        for row in &rows {
            found.insert(row.text("album_id")?, row.i64("skipped")? != 0);
        }
        Ok(found)
    }

    /// Drop *album_ids* from the releases a watch skipped, so the next check
    /// downloads them (the user switched them on).
    pub async fn forget_skipped(&self, playlist_id: i64, album_ids: &[String]) -> DbResult<u64> {
        let conn = self.conn().await?;
        let mut removed = 0u64;
        for album_id in album_ids {
            removed += conn
                .execute(
                    "DELETE FROM seen_albums WHERE playlist_id = ? \
                     AND album_id = ? AND skipped = 1",
                    &[DbValue::int(playlist_id), DbValue::text(album_id)],
                )
                .await?;
        }
        Ok(removed)
    }

    /// Forget the listing - the watch now follows another artist.
    pub async fn clear(&self, playlist_id: i64) -> DbResult<()> {
        let conn = self.conn().await?;
        for table in ["artist_catalogue", "artist_catalogue_tracks"] {
            conn.execute(
                &format!("DELETE FROM {table} WHERE playlist_id = ?"),
                &[DbValue::int(playlist_id)],
            )
            .await?;
        }
        Ok(())
    }
}

/// A release's name as two catalogues are matched by: without a `(feat. …)` /
/// `(with …)` or remaster tag, which one catalogue adds and another leaves out.
pub fn release_key(name: &str) -> String {
    let key = song_key("", name);
    let tail = key.split_once('|').map(|(_, rest)| rest).unwrap_or("");
    if tail.is_empty() {
        file_name_key(name)
    } else {
        tail.to_string()
    }
}

static DATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{4}(-\d{2}(-\d{2})?)?$").expect("valid regex"));

/// A release's date as a catalogue gave it (`YYYY-MM-DD`, or only `YYYY-MM` /
/// `YYYY` for some MusicBrainz groups), `''` without one.
pub fn release_day(album: &Value) -> String {
    release_day_of_text(&str_field(album.get("release_date")))
}

/// Whether *album* is announced but not out yet: its date is after *today* (a
/// month or a year alone: after this month or year). Out on its release day
/// itself.
pub fn upcoming(album: &Value, today: Option<NaiveDate>) -> bool {
    is_upcoming(&release_day(album), today.unwrap_or_else(today_local))
}

/// `album`, `single` or `ep`, like [`crate::watch::release_type_of`]: a
/// catalogue's label; anything else counts as an album.
pub fn release_type_of_label(label: &str) -> &'static str {
    release_type_label(label)
}

/// The MusicBrainz secondary types a watch lets in: its own choice, else the
/// `artist_watch_musicbrainz_kinds` setting.
pub fn watch_kinds(
    playlist: &crate::watch::MonitoredPlaylist,
    settings: &Value,
) -> HashSet<String> {
    match &playlist.musicbrainz_kinds {
        Some(own) => {
            let names: Vec<Value> = own
                .split(',')
                .filter(|kind| !kind.is_empty())
                .map(Value::from)
                .collect();
            musicbrainz::kinds_from_setting(&Value::Array(names))
        }
        None => musicbrainz::kinds_from_setting(
            settings
                .get("artist_watch_musicbrainz_kinds")
                .unwrap_or(&Value::Null),
        ),
    }
}

/// The MusicBrainz release kinds a watch may let in, in listing order.
pub fn musicbrainz_kind_names() -> Vec<&'static str> {
    musicbrainz::KINDS.iter().map(|(name, _)| *name).collect()
}

/// A watch's `musicbrainz_kinds` from a request body (`_musicbrainz_kinds_from`):
/// `Ok(None)` to follow the setting, `Ok(Some(...))` for a list of kind names
/// stored comma-separated in listing order, `Err(message)` for anything else
/// (the route answers `400`).
pub fn musicbrainz_kinds_from(value: &Value) -> Result<Option<String>, String> {
    let names = musicbrainz_kind_names();
    let invalid = || format!("musicbrainz_kinds is a list of: {}", names.join(", "));
    match value {
        Value::Null => Ok(None),
        Value::Array(items) => {
            let given: Vec<String> = items
                .iter()
                .map(|item| match item {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect();
            if given.iter().any(|name| !names.contains(&name.as_str())) {
                return Err(invalid());
            }
            let wanted: HashSet<&str> = given.iter().map(String::as_str).collect();
            Ok(Some(
                names
                    .into_iter()
                    .filter(|name| wanted.contains(name))
                    .collect::<Vec<_>>()
                    .join(","),
            ))
        }
        _ => Err(invalid()),
    }
}

/// Whether the watch's own rules download *album*: one of its release *types*,
/// and only secondary types it lets in.
pub fn follows_watch(
    release_type: &str,
    album_kinds: &[String],
    types: &HashSet<String>,
    kinds: &HashSet<String>,
) -> bool {
    types.contains(release_type) && album_kinds.iter().all(|kind| kinds.contains(kind))
}

/// Whether a sweep downloads *album*: the user's choice, else the watch's
/// rules.
pub fn wanted(
    album_id: &str,
    release_type: &str,
    album_kinds: &[String],
    types: &HashSet<String>,
    kinds: &HashSet<String>,
    choices: &HashMap<String, String>,
) -> bool {
    match choices.get(album_id) {
        Some(choice) if !choice.is_empty() => choice == "on",
        _ => follows_watch(release_type, album_kinds, types, kinds),
    }
}

/// Where a release is listed: `album`, `mixtape`, `ep`, `single`, or `other`
/// (live albums, compilations, remixes…).
pub fn section_of(release_type: &str, kinds: &[String]) -> String {
    if kinds.iter().any(|kind| kind == "mixtape") {
        return "mixtape".to_string();
    }
    if kinds.iter().any(|kind| kind != "soundtrack") {
        return "other".to_string();
    }
    if matches!(release_type, "album" | "ep" | "single") {
        release_type.to_string()
    } else {
        "album".to_string()
    }
}

/// How many tracks of each release the library holds: of its kept tracklist,
/// those *songs* finds, or whose file the watch recorded at that position
/// (*files*) while the library still lists it; for a release with none kept,
/// the tracks the watch recorded (*recorded*).
pub fn library_have(
    tracks: &HashMap<String, Vec<CatalogueTrack>>,
    songs: Option<&dyn LibrarySongs>,
    recorded: &HashMap<String, i64>,
    files: Option<&HashMap<String, HashMap<i64, String>>>,
) -> HashMap<String, i64> {
    let mut have = recorded.clone();
    let Some(songs) = songs else {
        return have;
    };
    let empty = HashMap::new();
    let files = files.unwrap_or(&empty);
    for (album_id, rows) in tracks {
        let kept = files.get(album_id);
        let mut count = 0i64;
        for row in rows {
            let found = songs.find(row).is_some_and(|file| !file.is_empty());
            let kept_hit = kept
                .and_then(|positions| positions.get(&row.position))
                .is_some_and(|name| songs.holds(name));
            if found || kept_hit {
                count += 1;
            }
        }
        have.insert(album_id.clone(), count);
    }
    have
}

/// A release's tracklist with the library file holding each track (`file`,
/// `None` when missing): the one *songs* finds, else the one the watch
/// recorded at that position.
pub fn track_list(
    rows: &[CatalogueTrack],
    songs: Option<&dyn LibrarySongs>,
    recorded: &HashMap<i64, String>,
) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let file = songs
                .and_then(|songs| songs.find(row))
                .filter(|file| !file.is_empty())
                .or_else(|| recorded.get(&row.position).cloned());
            json!({
                "position": row.position,
                "name": row.name,
                "artists": row.artists,
                "duration": row.duration,
                "file": file,
            })
        })
        .collect()
}

/// The watch's releases as the page lists them: one per release (a release two
/// catalogues list is merged: same name, same type).
///
/// *have* is how many tracks of each release the library holds, *seen* whether
/// a processed release was skipped (`true`) or downloaded (`false`); *types*
/// and *kinds* are the watch's rules.
pub fn catalogue_view(
    rows: &[CatalogueRow],
    have: &HashMap<String, i64>,
    seen: &HashMap<String, bool>,
    types: &HashSet<String>,
    kinds: &HashSet<String>,
    today: Option<NaiveDate>,
) -> Vec<Value> {
    let today = today.unwrap_or_else(today_local);
    let mut order: Vec<Value> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for row in rows {
        let album_kinds: Vec<String> = row
            .kinds
            .split(',')
            .filter(|kind| !kind.is_empty())
            .map(str::to_string)
            .collect();
        let release_type = release_type_label(&row.release_type);
        let kind_names: Vec<String> = album_kinds
            .iter()
            .map(|kind| {
                musicbrainz::kind_setting_name(kind)
                    .map(str::to_string)
                    .unwrap_or_else(|| kind.clone())
            })
            .collect();
        let follows = follows_watch(release_type, &album_kinds, types, kinds);
        let have_n = have.get(&row.album_id).copied().unwrap_or(0);
        let skipped = seen.get(&row.album_id).copied();
        let state = state_of(row, have_n, skipped, follows, today);
        let downloads = downloads_of(row, skipped, follows);
        let day = release_day_of_text(&row.release_date);
        let name_key = release_key(&row.name);
        let key = (
            if name_key.is_empty() {
                row.album_id.clone()
            } else {
                name_key
            },
            release_type.to_string(),
        );
        if let Some(&at) = index.get(&key) {
            merge_entry(&mut order[at], row, state, have_n, downloads, &day);
            continue;
        }
        index.insert(key, order.len());
        order.push(build_entry(
            row,
            release_type,
            kind_names,
            state,
            have_n,
            downloads,
            &day,
        ));
    }
    order
}

/// What "Download missing" would fetch: of the releases the watch downloads,
/// how many tracks are missing (`tracks`, in `releases` releases), plus the
/// releases whose tracklist isn't read yet (`unread`).
pub fn missing(releases: &[Value]) -> Value {
    let mut tracks = 0i64;
    let mut found = 0i64;
    let mut unread = 0i64;
    for release in releases {
        if !wanted_of(release) || matches!(state_name(release), "complete" | "upcoming") {
            continue;
        }
        let total = total_of(release);
        if total == 0 {
            unread += 1;
            continue;
        }
        let gap = total - have_of(release);
        if gap > 0 {
            tracks += gap;
            found += 1;
        }
    }
    json!({"tracks": tracks, "releases": found, "unread": unread})
}

/// The announced releases the watch will download on their release day,
/// soonest first.
pub fn upcoming_releases(releases: &[Value]) -> Vec<Value> {
    let mut found: Vec<Value> = releases
        .iter()
        .filter(|release| wanted_of(release) && state_name(release) == "upcoming")
        .cloned()
        .collect();
    found.sort_by_key(|release| {
        release
            .get("release_date")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    });
    found
}

/// How many releases are in each state.
pub fn counts(releases: &[Value]) -> Value {
    let mut found = Map::new();
    for state in STATE_ORDER {
        found.insert(state.to_string(), Value::from(0i64));
    }
    for release in releases {
        let state = state_name(release);
        let current = found.get(state).and_then(Value::as_i64).unwrap_or(0);
        found.insert(state.to_string(), Value::from(current + 1));
    }
    Value::Object(found)
}

/// The releases "Download missing" would still fetch from: the ones the watch
/// downloads that the library has only partly (`partly`) or not at all
/// (`missing`), in the order given.
pub fn wanted_releases(releases: &[Value]) -> Vec<Value> {
    releases
        .iter()
        .filter(|release| wanted_of(release) && matches!(state_name(release), "partly" | "missing"))
        .cloned()
        .collect()
}

/// One answer per state, in the order the catalogue view checks them.
fn state_of(
    row: &CatalogueRow,
    have: i64,
    skipped: Option<bool>,
    follows: bool,
    today: NaiveDate,
) -> &'static str {
    let total = row.track_total;
    if row.choice == "off" {
        return "off";
    }
    if row.not_own {
        return "not_own";
    }
    if have != 0 && total != 0 && have >= total {
        return "complete";
    }
    if have != 0 {
        return "partly";
    }
    if skipped == Some(false) && total == 0 {
        // Processed with nothing to download (an empty release).
        return "complete";
    }
    let coming =
        skipped != Some(true) && is_upcoming(&release_day_of_text(&row.release_date), today);
    if row.choice == "on" {
        return if coming { "upcoming" } else { "missing" };
    }
    if !follows {
        // A type the watch doesn't download: the lasting reason, even for one
        // that also came out before a "new releases only" watch.
        return "not_watched";
    }
    if coming {
        return "upcoming";
    }
    if skipped == Some(true) {
        "skipped"
    } else {
        "missing"
    }
}

/// Whether the watch downloads a release (its switch): the user's choice, else
/// its type and kind - unless it came out before a "new releases only" watch.
fn downloads_of(row: &CatalogueRow, skipped: Option<bool>, follows: bool) -> bool {
    if row.not_own {
        return false;
    }
    if !row.choice.is_empty() {
        return row.choice == "on";
    }
    follows && skipped != Some(true)
}

fn build_entry(
    row: &CatalogueRow,
    release_type: &str,
    kind_names: Vec<String>,
    state: &str,
    have: i64,
    downloads: bool,
    day: &str,
) -> Value {
    let section = section_of(release_type, &kind_names);
    let sources: Vec<String> = if row.source.is_empty() {
        Vec::new()
    } else {
        vec![row.source.clone()]
    };
    json!({
        "id": row.album_id,
        "album_ids": [row.album_id],
        "name": row.name,
        "release_type": release_type,
        "kinds": kind_names,
        "section": section,
        "year": row.year,
        "release_date": day,
        "sources": sources,
        "cover_url": row.cover_url,
        "url": row.url,
        "state": state,
        "have": have,
        "total": row.track_total,
        "choice": row.choice,
        "wanted": downloads,
    })
}

fn merge_entry(
    entry: &mut Value,
    row: &CatalogueRow,
    state: &str,
    have: i64,
    downloads: bool,
    day: &str,
) {
    let Some(map) = entry.as_object_mut() else {
        return;
    };
    if let Some(album_ids) = map.get_mut("album_ids").and_then(Value::as_array_mut) {
        album_ids.push(Value::from(row.album_id.clone()));
    }
    if let Some(sources) = map.get_mut("sources").and_then(Value::as_array_mut)
        && !row.source.is_empty()
        && !sources
            .iter()
            .any(|source| source.as_str() == Some(&row.source))
    {
        sources.push(Value::from(row.source.clone()));
    }
    let current_state = map.get("state").and_then(Value::as_str).unwrap_or("");
    if state_rank(state) < state_rank(current_state) {
        map.insert("state".to_string(), Value::from(state));
    }
    let current_have = map.get("have").and_then(Value::as_i64).unwrap_or(0);
    map.insert("have".to_string(), Value::from(current_have.max(have)));
    let current_total = map.get("total").and_then(Value::as_i64).unwrap_or(0);
    map.insert(
        "total".to_string(),
        Value::from(current_total.max(row.track_total)),
    );
    let year = map.get("year").and_then(Value::as_str).unwrap_or("");
    if year.is_empty() {
        map.insert("year".to_string(), Value::from(row.year.clone()));
    }
    let current_day = map
        .get("release_date")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    map.insert(
        "release_date".to_string(),
        Value::from(current_day.max(day.to_string())),
    );
    let cover = map.get("cover_url").and_then(Value::as_str).unwrap_or("");
    if cover.is_empty() {
        map.insert("cover_url".to_string(), Value::from(row.cover_url.clone()));
    }
    let choice = map.get("choice").and_then(Value::as_str).unwrap_or("");
    if choice.is_empty() {
        map.insert("choice".to_string(), Value::from(row.choice.clone()));
    }
    let wanted = map.get("wanted").and_then(Value::as_bool).unwrap_or(false);
    map.insert("wanted".to_string(), Value::from(wanted || downloads));
}

fn state_rank(state: &str) -> usize {
    STATE_ORDER
        .iter()
        .position(|known| *known == state)
        .unwrap_or(usize::MAX)
}

fn state_name(release: &Value) -> &str {
    release.get("state").and_then(Value::as_str).unwrap_or("")
}

fn wanted_of(release: &Value) -> bool {
    release
        .get("wanted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn have_of(release: &Value) -> i64 {
    release.get("have").and_then(Value::as_i64).unwrap_or(0)
}

fn total_of(release: &Value) -> i64 {
    release.get("total").and_then(Value::as_i64).unwrap_or(0)
}

fn today_local() -> NaiveDate {
    Local::now().date_naive()
}

fn release_day_of_text(raw: &str) -> String {
    let text: String = raw.trim().chars().take(10).collect();
    if DATE_RE.is_match(&text) {
        text
    } else {
        String::new()
    }
}

fn is_upcoming(day: &str, today: NaiveDate) -> bool {
    if day.is_empty() {
        return false;
    }
    let now = today.format("%Y-%m-%d").to_string();
    day > &now[..day.len()]
}

fn parse_checked(raw: &str) -> Option<DateTime<Utc>> {
    if let Some(found) = downtify_db::time::parse_iso(raw) {
        return Some(found);
    }
    chrono::NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc())
}

/// Python truthiness: nothing is falsy only when it is empty or zero.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `str(value)`.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Python `str(value or '')`.
fn str_field(value: Option<&Value>) -> String {
    match value {
        Some(found) if truthy(found) => py_str(found),
        _ => String::new(),
    }
}

/// Python `str(value or fallback)`.
fn str_or(value: Option<&Value>, fallback: &str) -> String {
    match value {
        Some(found) if truthy(found) => py_str(found),
        _ => fallback.to_string(),
    }
}

fn kinds_join(album: &Value) -> String {
    match album.get("kinds") {
        Some(Value::Array(rows)) => rows.iter().map(py_str).collect::<Vec<_>>().join(","),
        _ => String::new(),
    }
}

/// The catalogue a release came from: its own `source`, else read off its id.
fn source_of(album_id: &str, source: Option<&Value>) -> String {
    if let Some(found) = source
        && truthy(found)
    {
        return py_str(found);
    }
    if album_id.starts_with("deezer:") {
        return "deezer".to_string();
    }
    if album_id.starts_with("mb:") {
        return "musicbrainz".to_string();
    }
    "youtube".to_string()
}

fn row_to_catalogue(row: &AnyRow) -> DbResult<CatalogueRow> {
    Ok(CatalogueRow {
        album_id: row.text("album_id")?,
        name: row.text("name")?,
        release_type: row.text("release_type")?,
        kinds: row.text("kinds")?,
        year: row.text("year")?,
        source: row.text("source")?,
        cover_url: row.text("cover_url")?,
        url: row.text("url")?,
        position: row.i64("position")?,
        track_total: row.i64("track_total")?,
        not_own: row.i64("not_own")? != 0,
        choice: row.text("choice")?,
        listed_at: row.text("listed_at")?,
        release_date: row.text("release_date")?,
        announced_at: row.text("announced_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MonitorStore;
    use crate::watch::KIND_ARTIST;
    use downtify_db::DatabaseSettings;

    fn kinds(items: &[&str]) -> HashSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn kinds_from_a_request_keep_the_listing_order() {
        // Names are joined in `KINDS` order, not the request's.
        assert_eq!(
            musicbrainz_kinds_from(&json!(["soundtrack", "mixtape", "live"])).unwrap(),
            Some("mixtape,soundtrack,live".to_string())
        );
        assert_eq!(musicbrainz_kinds_from(&Value::Null).unwrap(), None);
    }

    #[test]
    fn an_unknown_kind_is_refused() {
        let message = musicbrainz_kinds_from(&json!(["mixtape", "b-side"])).unwrap_err();
        assert!(message.starts_with("musicbrainz_kinds is a list of: "));
        // Not a list at all is refused too.
        assert!(musicbrainz_kinds_from(&json!("mixtape")).is_err());
    }

    fn release(name: &str, release_type: &str, album_id: &str) -> CatalogueRow {
        CatalogueRow {
            album_id: album_id.to_string(),
            name: name.to_string(),
            release_type: release_type.to_string(),
            kinds: String::new(),
            year: String::new(),
            source: "youtube".to_string(),
            cover_url: String::new(),
            url: String::new(),
            position: 0,
            track_total: 0,
            not_own: false,
            choice: String::new(),
            listed_at: "2026-01-01T00:00:00Z".to_string(),
            release_date: String::new(),
            announced_at: String::new(),
        }
    }

    fn day(text: &str) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
    }

    #[test]
    fn a_release_key_drops_the_feature_and_remaster_tags() {
        assert_eq!(
            release_key("Laugh Now Cry Later (feat. Lil Durk)"),
            "laugh now cry later"
        );
        assert_eq!(release_key("Laugh Now Cry Later"), "laugh now cry later");
        assert_eq!(release_key(""), "");
    }

    #[test]
    fn a_release_day_keeps_only_a_full_iso_date() {
        assert_eq!(
            release_day(&json!({"release_date": "2026-03-01"})),
            "2026-03-01"
        );
        assert_eq!(release_day(&json!({"release_date": "2026-03"})), "2026-03");
        assert_eq!(release_day(&json!({"release_date": "2026"})), "2026");
        assert_eq!(release_day(&json!({"release_date": "March 2026"})), "");
        assert_eq!(release_day(&json!({})), "");
    }

    #[test]
    fn a_release_is_upcoming_only_after_its_day() {
        let today = day("2026-03-15");
        assert!(upcoming(&json!({"release_date": "2026-03-16"}), today));
        // Out on its release day itself.
        assert!(!upcoming(&json!({"release_date": "2026-03-15"}), today));
        // A month alone: after this month.
        assert!(!upcoming(&json!({"release_date": "2026-03"}), today));
        assert!(upcoming(&json!({"release_date": "2026-04"}), today));
        assert!(!upcoming(&json!({}), today));
    }

    #[test]
    fn a_watch_downloads_only_the_types_and_kinds_it_lets_in() {
        let types = kinds(&["album", "single"]);
        let allowed = musicbrainz::kinds_from_setting(&json!(["mixtape"]));
        assert!(follows_watch("album", &[], &types, &allowed));
        assert!(!follows_watch("ep", &[], &types, &allowed));
        // A secondary type the watch doesn't let in refuses the release.
        assert!(!follows_watch(
            "album",
            &["live".to_string()],
            &types,
            &allowed
        ));
        // A kind it lets in passes.
        assert!(follows_watch(
            "album",
            &["mixtape/street".to_string()],
            &types,
            &allowed
        ));
    }

    #[test]
    fn the_user_choice_overrides_the_watch_rules() {
        let types = kinds(&["album"]);
        let allowed = HashSet::new();
        let mut choices = HashMap::new();
        choices.insert("album-1".to_string(), "on".to_string());
        choices.insert("album-2".to_string(), "off".to_string());
        // "on" downloads even a type the watch doesn't follow.
        assert!(wanted("album-1", "ep", &[], &types, &allowed, &choices));
        // "off" never downloads.
        assert!(!wanted("album-2", "album", &[], &types, &allowed, &choices));
        // No choice: the watch's rules decide.
        assert!(wanted("album-3", "album", &[], &types, &allowed, &choices));
        assert!(!wanted("album-3", "ep", &[], &types, &allowed, &choices));
    }

    #[test]
    fn a_release_is_sectioned_by_its_kinds_then_type() {
        assert_eq!(section_of("album", &["mixtape".to_string()]), "mixtape");
        assert_eq!(section_of("album", &["live".to_string()]), "other");
        assert_eq!(section_of("album", &["soundtrack".to_string()]), "album");
        assert_eq!(section_of("ep", &[]), "ep");
        assert_eq!(section_of("Single", &[]), "album");
    }

    #[test]
    fn the_view_merges_a_release_two_catalogues_list() {
        let mut first = release("Album", "album", "youtube:1");
        first.year = "2020".to_string();
        first.cover_url = "cover".to_string();
        let mut second = release("Album (feat. Guest)", "album", "deezer:2");
        second.source = "deezer".to_string();
        second.year = "2021".to_string();

        let view = catalogue_view(
            &[first, second],
            &HashMap::new(),
            &HashMap::new(),
            &kinds(&["album"]),
            &HashSet::new(),
            None,
        );
        assert_eq!(view.len(), 1);
        assert_eq!(view[0]["album_ids"], json!(["youtube:1", "deezer:2"]));
        assert_eq!(view[0]["sources"], json!(["youtube", "deezer"]));
        // The first-seen year wins, the later one only fills a blank.
        assert_eq!(view[0]["year"], json!("2020"));
        assert_eq!(view[0]["state"], json!("missing"));
        assert_eq!(view[0]["wanted"], json!(true));
    }

    #[test]
    fn a_state_counts_what_the_library_has() {
        let mut row = release("Album", "album", "album-1");
        row.track_total = 10;
        let types = kinds(&["album"]);
        let empty = HashSet::new();
        let mut have = HashMap::new();
        have.insert("album-1".to_string(), 10);
        let view = catalogue_view(
            std::slice::from_ref(&row),
            &have,
            &HashMap::new(),
            &types,
            &empty,
            None,
        );
        assert_eq!(view[0]["state"], json!("complete"));

        have.insert("album-1".to_string(), 4);
        let view = catalogue_view(
            std::slice::from_ref(&row),
            &have,
            &HashMap::new(),
            &types,
            &empty,
            None,
        );
        assert_eq!(view[0]["state"], json!("partly"));
    }

    #[test]
    fn a_switched_off_release_is_off_and_a_guest_spot_is_not_own() {
        let mut off = release("Off", "album", "album-1");
        off.choice = "off".to_string();
        let mut guest = release("Guest", "album", "album-2");
        guest.not_own = true;
        let view = catalogue_view(
            &[off, guest],
            &HashMap::new(),
            &HashMap::new(),
            &kinds(&["album"]),
            &HashSet::new(),
            None,
        );
        assert_eq!(view[0]["state"], json!("off"));
        assert_eq!(view[1]["state"], json!("not_own"));
    }

    #[test]
    fn an_announced_release_is_upcoming_and_leaves_the_missing_count() {
        let mut row = release("Soon", "album", "album-1");
        row.track_total = 5;
        row.release_date = "2026-04-01".to_string();
        let types = kinds(&["album"]);
        let view = catalogue_view(
            std::slice::from_ref(&row),
            &HashMap::new(),
            &HashMap::new(),
            &types,
            &HashSet::new(),
            day("2026-03-15"),
        );
        assert_eq!(view[0]["state"], json!("upcoming"));
        assert_eq!(missing(&view)["tracks"], json!(0));
        assert_eq!(upcoming_releases(&view).len(), 1);
        assert!(wanted_releases(&view).is_empty());
    }

    #[test]
    fn missing_counts_the_gap_and_the_unread_releases() {
        let mut read = release("Read", "album", "a");
        read.track_total = 10;
        let mut unread = release("Unread", "album", "b");
        unread.track_total = 0;
        let view = catalogue_view(
            &[read, unread],
            &HashMap::from([("a".to_string(), 4)]),
            &HashMap::new(),
            &kinds(&["album"]),
            &HashSet::new(),
            None,
        );
        let gaps = missing(&view);
        assert_eq!(gaps["tracks"], json!(6));
        assert_eq!(gaps["releases"], json!(1));
        assert_eq!(gaps["unread"], json!(1));
        assert_eq!(wanted_releases(&view).len(), 2);
        assert_eq!(counts(&view)["missing"], json!(1));
        assert_eq!(counts(&view)["partly"], json!(1));
    }

    struct FakeSongs {
        found: HashMap<(String, String), String>,
        held: HashSet<String>,
    }

    impl LibrarySongs for FakeSongs {
        fn find(&self, track: &CatalogueTrack) -> Option<String> {
            self.found
                .get(&(track.name.clone(), track.position.to_string()))
                .cloned()
        }

        fn holds(&self, filename: &str) -> bool {
            self.held.contains(filename)
        }
    }

    #[test]
    fn the_library_have_counts_matches_and_recorded_files() {
        let tracks = HashMap::from([(
            "album-1".to_string(),
            vec![
                CatalogueTrack {
                    position: 1,
                    name: "One".to_string(),
                    artists: vec![],
                    duration: 1.0,
                },
                CatalogueTrack {
                    position: 2,
                    name: "Two".to_string(),
                    artists: vec![],
                    duration: 1.0,
                },
                CatalogueTrack {
                    position: 3,
                    name: "Three".to_string(),
                    artists: vec![],
                    duration: 1.0,
                },
            ],
        )]);
        let songs = FakeSongs {
            found: HashMap::from([(("One".to_string(), "1".to_string()), "one.mp3".to_string())]),
            held: HashSet::from(["three.mp3".to_string()]),
        };
        let files = HashMap::from([(
            "album-1".to_string(),
            HashMap::from([(3i64, "three.mp3".to_string())]),
        )]);
        let recorded = HashMap::from([("album-2".to_string(), 2i64)]);
        let have = library_have(&tracks, Some(&songs), &recorded, Some(&files));
        // Track 1 found, track 3 recorded and still held, track 2 neither.
        assert_eq!(have["album-1"], 2);
        // A release with no kept tracklist keeps its recorded count.
        assert_eq!(have["album-2"], 2);
    }

    #[test]
    fn a_track_list_names_the_file_holding_each_track() {
        let rows = vec![
            CatalogueTrack {
                position: 1,
                name: "One".to_string(),
                artists: vec![],
                duration: 1.0,
            },
            CatalogueTrack {
                position: 2,
                name: "Two".to_string(),
                artists: vec![],
                duration: 1.0,
            },
        ];
        let songs = FakeSongs {
            found: HashMap::from([(("One".to_string(), "1".to_string()), "one.mp3".to_string())]),
            held: HashSet::new(),
        };
        let recorded = HashMap::from([(2i64, "two.mp3".to_string())]);
        let listed = track_list(&rows, Some(&songs), &recorded);
        assert_eq!(listed[0]["file"], json!("one.mp3"));
        assert_eq!(listed[1]["file"], json!("two.mp3"));
    }

    struct TempDb {
        dir: std::path::PathBuf,
        watches: MonitorStore,
        catalogue: ArtistCatalogue,
    }

    impl TempDb {
        async fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-artist-catalogue-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
            let watches = MonitorStore::new(db.clone());
            watches.ensure_schema().await.unwrap();
            let catalogue = ArtistCatalogue::new(db);
            catalogue.ensure_schema().await.unwrap();
            TempDb {
                dir,
                watches,
                catalogue,
            }
        }

        async fn watch(&self, key: &str) -> i64 {
            self.watches
                .add_playlist(
                    key,
                    "Boards",
                    "https://music.youtube.com/channel/UCabc",
                    60,
                    KIND_ARTIST,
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
    async fn a_listed_release_round_trips_and_keeps_what_was_learnt() {
        let temp = TempDb::new("record").await;
        let watch = temp.watch("artist-1").await;
        temp.catalogue
            .record(
                watch,
                &[json!({
                    "album_id": "youtube:1",
                    "name": "Album",
                    "release_type": "album",
                    "kinds": ["mixtape/street"],
                    "year": "2020",
                    "cover_url": "cover",
                    "release_date": "2020-05-01",
                })],
            )
            .await
            .unwrap();
        // What a release's switch and track count learnt survive a re-listing.
        temp.catalogue
            .set_total(watch, "youtube:1", 8)
            .await
            .unwrap();
        temp.catalogue
            .set_choice(watch, &["youtube:1".to_string()], "on")
            .await
            .unwrap();
        temp.catalogue
            .record(
                watch,
                &[json!({
                    "album_id": "youtube:1",
                    "name": "Album (deluxe)",
                    "release_type": "album",
                    "source": "deezer",
                })],
            )
            .await
            .unwrap();

        let rows = temp.catalogue.rows(watch).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Album (deluxe)");
        assert_eq!(rows[0].track_total, 8);
        assert_eq!(rows[0].choice, "on");
        // A source of its own wins over the id-derived one.
        assert_eq!(rows[0].source, "deezer");
        // The re-listing dropped the release day it no longer names.
        assert_eq!(rows[0].release_date, "");

        // An unknown choice is refused.
        assert!(
            temp.catalogue
                .set_choice(watch, &["youtube:1".to_string()], "maybe")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_release_tracklist_round_trips() {
        let temp = TempDb::new("tracks").await;
        let watch = temp.watch("artist-1").await;
        temp.catalogue
            .record(watch, &[json!({"album_id": "a", "name": "A"})])
            .await
            .unwrap();
        temp.catalogue
            .store_tracks(
                watch,
                "a",
                &[
                    json!({"name": "One", "artists": ["Boards"], "duration": 200.0}),
                    json!({"name": "Two", "artists": ["Boards", "Guest"], "duration": 0}),
                ],
            )
            .await
            .unwrap();

        let tracks = temp.catalogue.tracks(watch).await.unwrap();
        assert_eq!(tracks["a"].len(), 2);
        assert_eq!(tracks["a"][0].position, 1);
        assert_eq!(tracks["a"][1].artists, vec!["Boards", "Guest"]);

        // The track count lands on the release row.
        let rows = temp.catalogue.rows(watch).await.unwrap();
        assert_eq!(rows[0].track_total, 2);
    }

    #[tokio::test]
    async fn announced_releases_are_news_once() {
        let temp = TempDb::new("announced").await;
        let watch = temp.watch("artist-1").await;
        temp.catalogue
            .record(watch, &[json!({"album_id": "a", "name": "A"})])
            .await
            .unwrap();
        assert!(temp.catalogue.announced(watch).await.unwrap().is_empty());
        temp.catalogue
            .mark_announced(watch, &["a".to_string()])
            .await
            .unwrap();
        assert!(temp.catalogue.announced(watch).await.unwrap().contains("a"));
        // A second announcement leaves the first timestamp alone.
        temp.catalogue
            .mark_announced(watch, &["a".to_string()])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_skipped_release_can_be_forgotten_and_the_listing_cleared() {
        let temp = TempDb::new("clear").await;
        let watch = temp.watch("artist-1").await;
        temp.catalogue
            .record(watch, &[json!({"album_id": "a", "name": "A"})])
            .await
            .unwrap();
        temp.watches
            .mark_albums_skipped(watch, &[("a", Some("A"))])
            .await
            .unwrap();
        let seen = temp.catalogue.seen(watch).await.unwrap();
        assert_eq!(seen.get("a"), Some(&true));

        assert_eq!(
            temp.catalogue
                .forget_skipped(watch, &["a".to_string()])
                .await
                .unwrap(),
            1
        );
        assert!(temp.catalogue.seen(watch).await.unwrap().is_empty());

        temp.catalogue.clear(watch).await.unwrap();
        assert!(temp.catalogue.rows(watch).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_release_day_that_arrived_since_the_last_check_is_noticed() {
        let temp = TempDb::new("arrived").await;
        let watch = temp.watch("artist-1").await;
        temp.catalogue
            .record(
                watch,
                &[json!({"album_id": "a", "name": "A", "release_date": "2020-01-01"})],
            )
            .await
            .unwrap();
        // A last check well in the past: the release day has since arrived.
        let long_ago = "2000-01-01T00:00:00Z";
        assert!(
            temp.catalogue
                .release_day_arrived(watch, Some(long_ago))
                .await
                .unwrap()
        );
        // Never checked: nothing to compare against.
        assert!(
            !temp
                .catalogue
                .release_day_arrived(watch, None)
                .await
                .unwrap()
        );
    }

    use crate::watch::ALL_RELEASE_TYPES;
}
