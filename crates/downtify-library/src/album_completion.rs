//! Complete an album: the songs a library album is missing (issue #724).
//!
//! The Rust home of `downtify/library/album_completion.py`. Importing playlists
//! leaves albums with a song or two. **Complete album** on an album's page looks
//! the album up and offers the rest of it:
//!
//! 1. **Editions.** The album is looked up by album artist and title on Deezer
//!    ([`Lookup::search_deezer`]); a listing counts only when it is the same
//!    album by [`album_key`] — the artist's file-name key and the title's
//!    edition-stripped key, so `Dummy (Deluxe Edition)` is the `Dummy` on disk —
//!    and each one's track list is read ([`Lookup::read_deezer`]). When Deezer
//!    lists none, or can't be reached, YouTube Music's album search is asked
//!    instead. At most [`CANDIDATES_MAX`] editions, and two listings with the
//!    same track list are one.
//! 2. **What the library has.** A song counts only when the library has it **on
//!    this album**. It is matched the way an artist watch matches songs
//!    ([`crate::songs::LibrarySongs`]): the same ISRC, or the same song key and a
//!    close length. On the album itself the length may be off by up to
//!    [`ALBUM_SONG_SECONDS`]. A song still not found is looked for among the
//!    album's files that are none of the edition's other songs, by title alone
//!    ([`spelling_key`]), then as a version only one side names at the song's own
//!    track number. Only the files the caller may see count (`allowed_keys`).
//! 3. **The pick.** The edition holding most of the album's songs comes first; on
//!    a tie, the one whose length is closest to the album's, then the catalogue's
//!    own order.
//! 4. **Joining the album.** The tracks come ready to queue: album title, album
//!    artist and year are the library album's, the track numbers the edition's.
//!
//! The editions found are kept for [`CACHE_SECONDS`] per album, and for weeks in
//! [`downtify_db::store::AlbumEditions`] when the caller passes it (`store`).
//! An album here is the Library's ([`kept_key`]).
//!
//! The Doctor's **Incomplete albums** check runs the same steps for every
//! library album through [`completion_for`], reading at most
//! [`SCAN_CANDIDATES`] editions per album.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use serde_json::{Map, Value, json};

use downtify_core::naming::{file_name_key, title_key};
use downtify_db::store::AlbumEditions;

use crate::catalog::{Entry, album_owner_of, fold_text};
use crate::library_context::{LibraryContext, listing_for_request};
use crate::songs::{LibrarySongs, SongRow, song_identity};

/// Most editions offered for one album.
pub const CANDIDATES_MAX: usize = 5;

/// Most editions read per album by the Doctor's library-wide check: the
/// catalogue lists the best matches first, and each read is a request.
pub const SCAN_CANDIDATES: usize = 3;

/// How long the editions found for an album are kept (seconds).
pub const CACHE_SECONDS: f64 = 600.0;

/// Most albums kept in the cache at once.
const CACHE_MAX: usize = 256;

/// How far (seconds) a file's length may be from the edition's track on the
/// album itself. Wider than an artist watch's
/// [`crate::songs::SAME_SONG_SECONDS`], which compares songs across releases.
pub const ALBUM_SONG_SECONDS: f64 = 10.0;

/// The `source` of a Deezer edition.
pub const SOURCE_DEEZER: &str = "deezer";
/// The `source` of a YouTube Music edition.
pub const SOURCE_YOUTUBE: &str = "youtube";

/// One cached look-up: when it was taken and the editions it answered.
type CacheEntry = (Instant, Vec<Value>);

/// The editions found lately, by album key (`album_completion._CACHE`).
static CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A boxed future returned by a [`Lookup`] method.
pub type EngineFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How to look an album up - the real catalogues by default; tests pass their
/// own (`album_completion.Lookup`).
///
/// `search_deezer`/`read_deezer` may fail (the catalogue couldn't be asked or
/// the album couldn't be read); YouTube Music's search and track read never
/// fail, answering `[]` when there is nothing.
pub trait Lookup: Send + Sync {
    /// Deezer albums that may be `artist`'s `title`, best match first.
    fn search_deezer<'a>(
        &'a self,
        artist: &'a str,
        title: &'a str,
    ) -> EngineFuture<'a, Result<Vec<Value>, String>>;
    /// A Deezer album's full resource, its track list included.
    fn read_deezer<'a>(&'a self, album_id: &'a str) -> EngineFuture<'a, Result<Value, String>>;
    /// YouTube Music's `albums` search results for `query`.
    fn search_youtube<'a>(&'a self, query: &'a str, limit: usize) -> EngineFuture<'a, Vec<Value>>;
    /// A YouTube Music album's track list by its browse id.
    fn read_youtube<'a>(&'a self, browse_id: &'a str) -> EngineFuture<'a, Vec<Value>>;
}

/// The caller's library has no album by that artist and title
/// (`album_completion.AlbumNotInLibrary`).
#[derive(Debug, thiserror::Error)]
pub enum AlbumCompletionError {
    /// No album by that artist and title is in the caller's library.
    #[error("{0}")]
    NotInLibrary(String),
    /// No catalogue could be asked about the album.
    #[error("{0}")]
    Lookup(String),
}

/// Forget every edition looked up so far (`album_completion.clear_cache`).
pub fn clear_cache() {
    cache().clear();
}

/// The process-wide cache, poison-tolerant.
fn cache() -> std::sync::MutexGuard<'static, HashMap<String, (Instant, Vec<Value>)>> {
    CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ── Keys and small readers ──────────────────────────────────────────────

/// The key an album is known by across services: its artist's file-name key and
/// its edition-stripped title key (`discover.album_key`).
pub fn album_key(artist: &str, title: &str) -> String {
    format!("{}|{}", file_name_key(artist), title_key(title))
}

/// What the editions found for the album are kept by: the album as the Library
/// groups it, not [`album_key`] alone (`album_completion._kept_key`).
pub fn kept_key(artist: &str, title: &str) -> String {
    format!(
        "{}|{}",
        album_key(artist, title),
        title.trim().to_lowercase()
    )
}

/// Python's `str(value or '')` for the string/number cases a catalogue returns.
fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// The artists an edition track credits, in order.
fn artists_of(track: &Value) -> Vec<String> {
    match track.get("artists") {
        Some(Value::Array(list)) => list
            .iter()
            .map(|item| match item {
                Value::String(name) => name.clone(),
                other => text_of(Some(other)),
            })
            .filter(|name| !name.is_empty())
            .collect(),
        Some(Value::String(name)) => vec![name.clone()],
        _ => Vec::new(),
    }
}

/// A track's song key here (its first artist and title), `''` when either is
/// missing (`songs.song_identity` of an edition track).
fn track_identity(track: &Value) -> String {
    song_identity(&artists_of(track), &text_of(track.get("name")))
}

/// A non-negative length (`album_completion._length`).
fn clamp_length(value: f64) -> f64 {
    if value.is_nan() { 0.0 } else { value.max(0.0) }
}

/// A JSON field read as a non-negative length (`album_completion._length`).
fn value_length(value: Option<&Value>) -> f64 {
    let raw = match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    };
    if raw.is_nan() { 0.0 } else { raw.max(0.0) }
}

/// A JSON field read as a non-negative integer (`album_completion._number`).
fn value_number(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.parse::<i64>().unwrap_or(0),
        _ => 0,
    }
    .max(0)
}

/// The words of `title` as [`spelling_key`] compares them
/// (`album_completion._title_words`).
fn title_words(title: &str) -> BTreeSet<String> {
    let folded = fold_text(title);
    let spaced: String = folded
        .chars()
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect();
    spaced
        .split_whitespace()
        .filter(|word| !word.starts_with("remaster"))
        .map(str::to_string)
        .collect()
}

/// `title` as the album's own files compare it once the song key has found
/// nothing: its words, whatever their order, repetition and brackets, and
/// without the word saying it is remastered (`album_completion._spelling_key`).
fn spelling_key(title: &str) -> String {
    let text = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let words = title_words(&text);
    if words.is_empty() {
        text.to_lowercase()
    } else {
        words.into_iter().collect::<Vec<_>>().join(" ")
    }
}

/// Of `files` (`(file, length)`) not in `taken`, the one closest to `length` and
/// no further off than [`ALBUM_SONG_SECONDS`]; an unknown length on either side
/// leaves the choice to the title (`album_completion._closest`).
fn closest<'a>(
    files: impl IntoIterator<Item = &'a (String, f64)>,
    length: f64,
    taken: &HashSet<String>,
) -> Option<String> {
    let mut best: Option<(f64, String)> = None;
    for (file, other) in files {
        if taken.contains(file) {
            continue;
        }
        let far = if length > 0.0 && *other > 0.0 {
            (other - length).abs()
        } else {
            0.0
        };
        if length > 0.0 && *other > 0.0 && far > ALBUM_SONG_SECONDS {
            continue;
        }
        let candidate = (far, file.clone());
        match &best {
            Some(current) if current <= &candidate => {}
            _ => best = Some(candidate),
        }
    }
    best.map(|(_, file)| file)
}

// ── The library album ───────────────────────────────────────────────────

/// The case-folded key the Library groups an album by: its owner and album tag
/// (`album_completion._same_album_key`).
fn same_album_key(entry: &Entry) -> (String, String) {
    (
        album_owner_of(entry).to_lowercase(),
        entry.album.trim().to_lowercase(),
    )
}

/// The listing rows of the album `artist` - `title`, grouped the way the
/// Library groups albums (`album_completion.album_rows`).
pub fn album_rows(entries: &[Entry], artist: &str, title: &str) -> Vec<Entry> {
    let wanted = (artist.trim().to_lowercase(), title.trim().to_lowercase());
    entries
        .iter()
        .filter(|entry| same_album_key(entry) == wanted)
        .cloned()
        .collect()
}

/// Every album's listing rows, grouped as [`album_rows`] finds one album
/// (tracks without an album tag are no album) (`album_completion.library_albums`).
pub fn library_albums(entries: &[Entry]) -> Vec<Vec<Entry>> {
    let mut albums: Vec<((String, String), Vec<Entry>)> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for entry in entries {
        let key = same_album_key(entry);
        if key.1.is_empty() {
            continue;
        }
        match index.get(&key) {
            Some(&at) => albums[at].1.push(entry.clone()),
            None => {
                index.insert(key.clone(), albums.len());
                albums.push((key, vec![entry.clone()]));
            }
        }
    }
    albums.into_iter().map(|(_, rows)| rows).collect()
}

/// The album `rows` make up, as the Library shows it
/// (`album_completion.album_summary`).
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumSummary {
    pub artist: String,
    pub title: String,
    pub year: String,
    pub release_date: String,
    pub compilation: bool,
    pub track_count: usize,
}

/// [`album_summary`] of the listing `rows` (`album_completion.album_summary`).
pub fn album_summary(rows: &[Entry]) -> AlbumSummary {
    let first = &rows[0];
    let year = rows
        .iter()
        .find(|row| !row.year.trim().is_empty())
        .map(|row| row.year.trim().to_string())
        .unwrap_or_default();
    let release_date = rows
        .iter()
        .find(|row| !row.release_date.trim().is_empty())
        .map(|row| row.release_date.trim().to_string())
        .unwrap_or_default();
    AlbumSummary {
        artist: album_owner_of(first),
        title: first.album.trim().to_string(),
        release_date: if release_date.is_empty() {
            year.clone()
        } else {
            release_date
        },
        year,
        compilation: rows.iter().any(|row| row.compilation),
        track_count: rows.len(),
    }
}

// ── Editions ────────────────────────────────────────────────────────────

/// A Deezer album resource as an edition, or `None` when it has no tracks
/// (`album_completion._deezer_edition`).
fn deezer_edition(album: &Value) -> Option<Value> {
    let tracks: Vec<Value> = album
        .get("tracks")
        .and_then(Value::as_array)
        .map(|tracks| {
            tracks
                .iter()
                .filter(|track| track.is_object())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if tracks.is_empty() {
        return None;
    }
    Some(json!({
        "source": SOURCE_DEEZER,
        "id": text_of(album.get("album_id")),
        "url": text_of(album.get("url")),
        "title": text_of(album.get("name")),
        "artist": text_of(album.get("artist")),
        "year": text_of(album.get("year")),
        "cover_url": text_of(album.get("cover_url")),
        "release_type": text_of(album.get("release_type")),
        "track_count": tracks.len(),
        "tracks": tracks,
    }))
}

/// Deezer's editions of the album (at most `limit`), whether some couldn't be
/// read and whether it lists more than `limit` (`album_completion._deezer_editions`).
async fn deezer_editions(
    artist: &str,
    title: &str,
    lookup: &dyn Lookup,
    limit: usize,
) -> Result<(Vec<Value>, bool, bool), AlbumCompletionError> {
    let wanted = album_key(artist, title);
    let rows = lookup
        .search_deezer(artist, title)
        .await
        .map_err(AlbumCompletionError::Lookup)?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut listed: Vec<String> = Vec::new();
    for row in &rows {
        if !row.is_object() {
            continue;
        }
        let id = text_of(row.get("album_id"));
        if id.is_empty() {
            continue;
        }
        if album_key(&text_of(row.get("artist")), &text_of(row.get("name"))) == wanted
            && seen.insert(id.clone())
        {
            listed.push(id);
        }
    }
    let ids: Vec<String> = listed.iter().take(limit).cloned().collect();
    if ids.is_empty() {
        return Ok((Vec::new(), false, false));
    }
    // The legacy build reads these in a thread pool; a handful of reads run in
    // order here (each is one throttled request anyway).
    let mut editions: Vec<Value> = Vec::new();
    for id in &ids {
        match lookup.read_deezer(id).await {
            Ok(album) => {
                if let Some(edition) = deezer_edition(&album) {
                    editions.push(edition);
                }
            }
            Err(err) => {
                tracing::debug!(album_id = %id, %err, "complete album: Deezer album could not be read");
            }
        }
    }
    if editions.is_empty() {
        return Err(AlbumCompletionError::Lookup(
            "Deezer could not read the album".to_string(),
        ));
    }
    let partial = editions.len() < ids.len();
    Ok((editions, partial, listed.len() > ids.len()))
}

/// YouTube Music's editions of the album (at most `limit`; `[]` when it has none
/// or can't be reached) and whether it lists more (`album_completion._youtube_editions`).
async fn youtube_editions(
    artist: &str,
    title: &str,
    lookup: &dyn Lookup,
    limit: usize,
) -> (Vec<Value>, bool) {
    let wanted = album_key(artist, title);
    let query = format!("{artist} {title}");
    let rows: Vec<Value> = lookup
        .search_youtube(&query, CANDIDATES_MAX)
        .await
        .into_iter()
        .filter(|row| {
            if !row.is_object() || text_of(row.get("album_id")).is_empty() {
                return false;
            }
            let name = text_of(row.get("name"));
            let mut names = artists_of(row);
            names.push(text_of(row.get("artist")));
            names.iter().any(|by| album_key(by, &name) == wanted)
        })
        .collect();
    let mut editions: Vec<Value> = Vec::new();
    let mut read = 0usize;
    for row in &rows {
        if editions.len() >= limit {
            break;
        }
        read += 1;
        let tracks: Vec<Value> = lookup
            .read_youtube(&text_of(row.get("album_id")))
            .await
            .into_iter()
            .filter(|track| track.is_object())
            .collect();
        if tracks.is_empty() {
            continue;
        }
        editions.push(json!({
            "source": SOURCE_YOUTUBE,
            "id": text_of(row.get("album_id")),
            "url": text_of(row.get("url")),
            "title": text_of(row.get("name")),
            "artist": text_of(row.get("artist")),
            "year": text_of(row.get("year")),
            "cover_url": text_of(row.get("cover_url")),
            "release_type": text_of(row.get("release_type")),
            "track_count": tracks.len(),
            "tracks": tracks,
        }));
    }
    (editions, read < rows.len())
}

/// `editions` without a second listing of one release - the same title and track
/// list (`album_completion._distinct`).
fn distinct(editions: Vec<Value>) -> Vec<Value> {
    let mut seen: HashSet<(String, Vec<String>)> = HashSet::new();
    let mut kept: Vec<Value> = Vec::new();
    for edition in editions {
        let title = text_of(edition.get("title")).to_lowercase();
        let identities: Vec<String> = edition
            .get("tracks")
            .and_then(Value::as_array)
            .map(|tracks| tracks.iter().map(track_identity).collect())
            .unwrap_or_default();
        if seen.insert((title, identities)) {
            kept.push(edition);
        }
    }
    kept
}

/// `(editions, partial)` of the album `artist` - `title`: Deezer's, else YouTube
/// Music's, at most `limit` (`album_completion.find_editions`).
pub async fn find_editions(
    artist: &str,
    title: &str,
    lookup: &dyn Lookup,
    store: Option<&AlbumEditions>,
    limit: usize,
) -> Result<(Vec<Value>, bool), AlbumCompletionError> {
    let key = kept_key(artist, title);
    let now = Instant::now();
    if let Some((at, editions)) = cache().get(&key)
        && now.duration_since(*at).as_secs_f64() < CACHE_SECONDS
    {
        return Ok((editions.clone(), false));
    }
    if let Some(store) = store
        && let Some(kept) = store.get(&key, limit as i64).await.unwrap_or(None)
    {
        return Ok((kept, false));
    }
    let mut failed = false;
    let mut editions;
    let partial;
    let mut more;
    match deezer_editions(artist, title, lookup, limit).await {
        Ok((found, was_partial, had_more)) => {
            editions = found;
            partial = was_partial;
            more = had_more;
        }
        Err(_) => {
            tracing::info!(artist, title, "complete album: Deezer lookup failed");
            editions = Vec::new();
            partial = true;
            more = false;
            failed = true;
        }
    }
    if editions.is_empty() {
        let (found, had_more) = youtube_editions(artist, title, lookup, limit).await;
        editions = found;
        more = had_more;
        if failed && editions.is_empty() {
            return Err(AlbumCompletionError::Lookup(
                "Could not reach Deezer to look this album up. Try again in a moment.".to_string(),
            ));
        }
    }
    editions = distinct(editions);
    if !partial {
        if limit >= CANDIDATES_MAX || !more {
            let mut cache = cache();
            if cache.len() >= CACHE_MAX {
                cache.clear();
            }
            cache.insert(key.clone(), (now, editions.clone()));
        }
        if let Some(store) = store
            && let Err(err) = store
                .put(&key, &editions, limit as i64, more, artist, title)
                .await
        {
            tracing::warn!(%err, "complete album: saving the editions failed");
        }
    }
    Ok((editions, partial))
}

/// The editions found lately for the album `artist` - `title` (in memory, else
/// in `store`), without asking a catalogue (`album_completion.kept_editions`).
pub async fn kept_editions(
    artist: &str,
    title: &str,
    store: Option<&AlbumEditions>,
) -> Option<Vec<Value>> {
    let key = kept_key(artist, title);
    if let Some((at, editions)) = cache().get(&key)
        && at.elapsed().as_secs_f64() < CACHE_SECONDS
    {
        return Some(editions.clone());
    }
    match store {
        Some(store) => store.get(&key, 1).await.unwrap_or(None),
        None => None,
    }
}

// ── What the library has, and the pick ──────────────────────────────────

/// The album's own files by song (`album_completion._AlbumSongs`).
struct AlbumSongs {
    songs: LibrarySongs,
    by_key: HashMap<String, Vec<(String, f64)>>,
    by_spelling: HashMap<String, Vec<(String, f64)>>,
    by_place: HashMap<i64, Vec<(String, f64, BTreeSet<String>)>>,
}

impl AlbumSongs {
    fn new(rows: &[Entry]) -> Self {
        let song_rows: Vec<SongRow> = rows
            .iter()
            .map(|row| SongRow {
                file: row.file.clone(),
                artist: row.artist.clone(),
                title: row.title.clone(),
                duration: clamp_length(row.duration),
                isrc: row.isrc.clone(),
            })
            .collect();
        let mut songs = AlbumSongs {
            songs: LibrarySongs::from_rows(&song_rows),
            by_key: HashMap::new(),
            by_spelling: HashMap::new(),
            by_place: HashMap::new(),
        };
        for row in rows {
            let file = row.file.replace('\\', "/");
            if file.is_empty() {
                continue;
            }
            let held = (file.clone(), clamp_length(row.duration));
            let place = row.track_number.max(0);
            let words = title_words(&row.title);
            if place != 0 && !words.is_empty() {
                songs
                    .by_place
                    .entry(place)
                    .or_default()
                    .push((held.0.clone(), held.1, words));
            }
            let key = song_identity(std::slice::from_ref(&row.artist), &row.title);
            if !key.is_empty() {
                songs.by_key.entry(key).or_default().push(held.clone());
            }
            let spelling = spelling_key(&row.title);
            if !spelling.is_empty() {
                songs.by_spelling.entry(spelling).or_default().push(held);
            }
        }
        songs
    }

    /// The album's file holding `song`, else `None`
    /// (`album_completion._AlbumSongs.file_for`).
    fn file_for(&self, song: &Value) -> Option<String> {
        let artists = artists_of(song);
        let name = text_of(song.get("name"));
        let length = value_length(song.get("duration"));
        let isrc = text_of(song.get("isrc"));
        if let Some(found) = self.songs.find(&artists, &name, length, &isrc) {
            return Some(found);
        }
        closest(
            self.by_key.get(&track_identity(song)).into_iter().flatten(),
            length,
            &HashSet::new(),
        )
    }

    /// The album's file holding `song` under another spelling of its title or
    /// with another artist credited first, never one of `taken`
    /// (`album_completion._AlbumSongs.spelled_alike`).
    fn spelled_alike(&self, song: &Value, taken: &HashSet<String>) -> Option<String> {
        closest(
            self.by_spelling
                .get(&spelling_key(&text_of(song.get("name"))))
                .into_iter()
                .flatten(),
            value_length(song.get("duration")),
            taken,
        )
    }

    /// The album's file at `song`'s own track number whose title is the song's
    /// with words added or left out, never one of `taken`
    /// (`album_completion._AlbumSongs.version_at_its_place`).
    fn version_at_its_place(&self, song: &Value, taken: &HashSet<String>) -> Option<String> {
        let words = title_words(&text_of(song.get("name")));
        if words.is_empty() {
            return None;
        }
        let place = value_number(song.get("track_number"));
        let candidates: Vec<(String, f64)> = self
            .by_place
            .get(&place)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|(_, _, other)| words.is_subset(other) || other.is_subset(&words))
                    .map(|(file, length, _)| (file.clone(), *length))
                    .collect()
            })
            .unwrap_or_default();
        closest(candidates.iter(), value_length(song.get("duration")), taken)
    }
}

/// The song fields that make a download a track of `album`
/// (`album_completion._joining_fields`).
fn joining_fields(album: &AlbumSummary) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("album_name".to_string(), json!(album.title));
    fields.insert("album_artist".to_string(), json!(album.artist));
    fields.insert("compilation".to_string(), json!(album.compilation));
    if !album.year.is_empty() {
        fields.insert("year".to_string(), json!(album.year));
        fields.insert("release_date".to_string(), json!(album.release_date));
    }
    fields
}

/// `editions`, each with `owned_count` and its tracks marked `owned` (with the
/// `library_file` holding them), best pick first
/// (`album_completion.rank_editions`).
pub fn rank_editions(editions: &[Value], rows: &[Entry], album: &AlbumSummary) -> Vec<Value> {
    let songs = AlbumSongs::new(rows);
    let joining = joining_fields(album);
    let mut ranked: Vec<Value> = Vec::new();
    for edition in editions {
        let tracks: Vec<Value> = edition
            .get("tracks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut found: Vec<Option<String>> =
            tracks.iter().map(|song| songs.file_for(song)).collect();
        let mut files: HashSet<String> = found.iter().flatten().cloned().collect();
        // Spelled differently in the tag, then a version only one side names.
        for pass in 0..2 {
            for (index, song) in tracks.iter().enumerate() {
                if found[index].is_some() {
                    continue;
                }
                let hit = if pass == 0 {
                    songs.spelled_alike(song, &files)
                } else {
                    songs.version_at_its_place(song, &files)
                };
                if let Some(file) = hit {
                    files.insert(file.clone());
                    found[index] = Some(file);
                }
            }
        }
        let mut out_tracks: Vec<Value> = Vec::new();
        for (song, file) in tracks.iter().zip(found.iter()) {
            let mut track = song.as_object().cloned().unwrap_or_default();
            for (key, value) in &joining {
                track.insert(key.clone(), value.clone());
            }
            track.insert("owned".to_string(), Value::Bool(file.is_some()));
            if let Some(file) = file {
                track.insert("library_file".to_string(), Value::String(file.clone()));
            }
            out_tracks.push(Value::Object(track));
        }
        let count = rows.len() as i64;
        let track_count = edition
            .get("track_count")
            .and_then(Value::as_i64)
            .unwrap_or(out_tracks.len() as i64);
        let mut ranked_edition = edition.as_object().cloned().unwrap_or_default();
        ranked_edition.insert("owned_count".to_string(), json!(files.len()));
        ranked_edition.insert("tracks".to_string(), Value::Array(out_tracks));
        ranked_edition.insert(
            "_tiebreak".to_string(),
            json!((-files_count_i64(&files), (track_count - count).abs())),
        );
        ranked.push(Value::Object(ranked_edition));
    }
    ranked.sort_by(|a, b| {
        let key = |value: &Value| {
            let tie = value.get("_tiebreak").and_then(Value::as_array);
            let owned = tie
                .and_then(|pair| pair.first())
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let distance = tie
                .and_then(|pair| pair.get(1))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            (owned, distance)
        };
        key(a).cmp(&key(b))
    });
    for edition in &mut ranked {
        if let Some(map) = edition.as_object_mut() {
            map.remove("_tiebreak");
        }
    }
    ranked
}

/// `files.len()` as `i64` (helper for the sort key).
fn files_count_i64(files: &HashSet<String>) -> i64 {
    files.len() as i64
}

/// `{album, candidates, partial}` for the library album `rows` make up
/// (`album_completion.completion_for`).
pub async fn completion_for(
    rows: &[Entry],
    lookup: &dyn Lookup,
    store: Option<&AlbumEditions>,
    limit: usize,
) -> Result<Value, AlbumCompletionError> {
    let album = album_summary(rows);
    let (editions, partial) =
        find_editions(&album.artist, &album.title, lookup, store, limit).await?;
    Ok(json!({
        "album": {
            "artist": album.artist,
            "title": album.title,
            "year": album.year,
            "track_count": album.track_count,
        },
        "candidates": rank_editions(&editions, rows, &album),
        "partial": partial,
    }))
}

/// `{album, candidates, partial}` for `GET /api/library/albums/complete`
/// (`album_completion.complete_album`).
pub async fn complete_album(
    ctx: &LibraryContext,
    artist: &str,
    title: &str,
    allowed_keys: Option<&HashSet<String>>,
    lookup: &dyn Lookup,
    store: Option<&AlbumEditions>,
) -> Result<Value, AlbumCompletionError> {
    let listing = listing_for_request(ctx, allowed_keys).await;
    let rows = album_rows(&listing, artist, title);
    if rows.is_empty() {
        return Err(AlbumCompletionError::NotInLibrary(format!(
            "{artist} - {title}"
        )));
    }
    completion_for(&rows, lookup, store, CANDIDATES_MAX).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    /// A [`Lookup`] with canned answers.
    #[derive(Default)]
    struct FakeLookup {
        deezer_rows: Vec<Value>,
        deezer_search_fails: bool,
        deezer_albums: HashMap<String, Value>,
        youtube_rows: Vec<Value>,
        youtube_tracks: HashMap<String, Vec<Value>>,
    }

    impl Lookup for FakeLookup {
        fn search_deezer<'a>(
            &'a self,
            _artist: &'a str,
            _title: &'a str,
        ) -> EngineFuture<'a, Result<Vec<Value>, String>> {
            if self.deezer_search_fails {
                Box::pin(ready(Err("deezer down".to_string())))
            } else {
                Box::pin(ready(Ok(self.deezer_rows.clone())))
            }
        }

        fn read_deezer<'a>(&'a self, album_id: &'a str) -> EngineFuture<'a, Result<Value, String>> {
            match self.deezer_albums.get(album_id) {
                Some(album) => Box::pin(ready(Ok(album.clone()))),
                None => Box::pin(ready(Err("no album".to_string()))),
            }
        }

        fn search_youtube<'a>(
            &'a self,
            _query: &'a str,
            _limit: usize,
        ) -> EngineFuture<'a, Vec<Value>> {
            Box::pin(ready(self.youtube_rows.clone()))
        }

        fn read_youtube<'a>(&'a self, browse_id: &'a str) -> EngineFuture<'a, Vec<Value>> {
            Box::pin(ready(
                self.youtube_tracks
                    .get(browse_id)
                    .cloned()
                    .unwrap_or_default(),
            ))
        }
    }

    fn entry(file: &str, artist: &str, title: &str, album: &str, track: i64, secs: f64) -> Entry {
        Entry {
            file: file.to_string(),
            artist: artist.to_string(),
            artists: vec![artist.to_string()],
            title: title.to_string(),
            album: album.to_string(),
            track_number: track,
            duration: secs,
            ..Entry::default()
        }
    }

    fn deezer_album(id: &str, name: &str, artist: &str, tracks: &[(&str, i64)]) -> Value {
        let list: Vec<Value> = tracks
            .iter()
            .map(|(title, n)| json!({"name": title, "artists": [artist], "track_number": n}))
            .collect();
        json!({
            "album_id": id,
            "name": name,
            "artist": artist,
            "cover_url": "cover",
            "year": "2020",
            "url": "https://deezer/album/1",
            "release_type": "Album",
            "tracks": list,
        })
    }

    #[test]
    fn album_key_ignores_case_and_edition_suffixes() {
        assert_eq!(
            album_key("Portishead", "Dummy"),
            album_key("portishead", "Dummy (Deluxe Edition)")
        );
        // A live edition strips to the same key; `kept_key` is what separates it.
        assert_eq!(
            album_key("Portishead", "Dummy"),
            album_key("Portishead", "Dummy (Live)")
        );
    }

    #[test]
    fn kept_key_separates_two_titles_of_one_album_key() {
        // Same album_key (edition stripped), different kept keys.
        assert_ne!(kept_key("X", "Schock"), kept_key("X", "Schock (Live)"));
    }

    #[test]
    fn spelling_key_sorts_words_and_drops_remasters() {
        assert_eq!(
            spelling_key("Angel (Live) [1998 Remaster]"),
            spelling_key("Angel (Live; 1998 Remaster)")
        );
    }

    #[test]
    fn album_rows_groups_by_owner_and_album() {
        let entries = vec![
            entry("a.mp3", "A", "One", "Album", 1, 100.0),
            entry("b.mp3", "A", "Two", "Album", 2, 100.0),
            entry("c.mp3", "A", "Three", "Other", 1, 100.0),
        ];
        let rows = album_rows(&entries, "a", "album");
        assert_eq!(rows.len(), 2);
        assert_eq!(album_summary(&rows).track_count, 2);
    }

    #[test]
    fn rank_editions_prefers_the_most_owned_then_the_closest_length() {
        let rows = vec![
            entry("a/1.mp3", "A", "One", "Album", 1, 100.0),
            entry("a/2.mp3", "A", "Two", "Album", 2, 100.0),
        ];
        let album = album_summary(&rows);
        let standard = json!({
            "source": "deezer", "id": "1", "title": "Album", "artist": "A",
            "track_count": 2,
            "tracks": [{"name": "One", "artists": ["A"], "track_number": 1},
                       {"name": "Two", "artists": ["A"], "track_number": 2}],
        });
        let deluxe = json!({
            "source": "deezer", "id": "2", "title": "Album", "artist": "A",
            "track_count": 3,
            "tracks": [{"name": "One", "artists": ["A"], "track_number": 1},
                       {"name": "Two", "artists": ["A"], "track_number": 2},
                       {"name": "Bonus", "artists": ["A"], "track_number": 3}],
        });
        let ranked = rank_editions(&[deluxe, standard], &rows, &album);
        assert_eq!(ranked[0]["id"], json!("1"));
        assert_eq!(ranked[0]["owned_count"], json!(2));
        assert_eq!(ranked[1]["owned_count"], json!(2));
    }

    #[tokio::test]
    async fn find_editions_falls_back_to_youtube_when_deezer_is_empty() {
        // A key of its own: the cache is process-wide, so tests must not share
        // one album key.
        cache().clear();
        let lookup = FakeLookup {
            deezer_rows: Vec::new(),
            youtube_rows: vec![
                json!({"album_id": "MPREb_1", "name": "YtAlbum", "artists": ["YtArtist"]}),
            ],
            youtube_tracks: HashMap::from([(
                "MPREb_1".to_string(),
                vec![json!({"name": "One", "artists": ["YtArtist"]})],
            )]),
            ..Default::default()
        };
        let (editions, partial) =
            find_editions("YtArtist", "YtAlbum", &lookup, None, CANDIDATES_MAX)
                .await
                .unwrap();
        assert!(!partial);
        assert_eq!(editions[0]["source"], json!("youtube"));
    }

    #[tokio::test]
    async fn find_editions_fails_when_neither_catalogue_answers() {
        cache().clear();
        let lookup = FakeLookup {
            deezer_search_fails: true,
            ..Default::default()
        };
        assert!(
            matches!(
                find_editions("NoArtist", "NoAlbum", &lookup, None, CANDIDATES_MAX).await,
                Err(AlbumCompletionError::Lookup(_))
            ),
            "a failed Deezer and an empty YouTube must fail the lookup"
        );
    }

    #[tokio::test]
    async fn completion_for_offers_the_edition_holding_the_library_rows() {
        cache().clear();
        let lookup = FakeLookup {
            deezer_rows: vec![json!({"album_id": "1", "name": "RowAlbum", "artist": "Owner"})],
            deezer_albums: HashMap::from([(
                "1".to_string(),
                deezer_album(
                    "1",
                    "RowAlbum",
                    "Owner",
                    &[("One", 1), ("Two", 2), ("Three", 3)],
                ),
            )]),
            ..Default::default()
        };
        let entries = vec![
            entry("a/One.mp3", "Owner", "One", "RowAlbum", 1, 100.0),
            entry("a/Two.mp3", "Owner", "Two", "RowAlbum", 2, 100.0),
        ];
        let rows = album_rows(&entries, "Owner", "RowAlbum");
        let out = completion_for(&rows, &lookup, None, CANDIDATES_MAX)
            .await
            .unwrap();
        assert_eq!(out["album"]["track_count"], json!(2));
        let edition = &out["candidates"][0];
        assert_eq!(edition["owned_count"], json!(2));
        assert_eq!(edition["tracks"][2]["owned"], json!(false));
    }
}
