//! YouTube Music search + the match orchestration (`RES-01`).
//!
//! Ports the decision half of `downtify/sources/providers.py`: `find_match`,
//! `_find_youtube_music_match`, `_search_youtube_music_match`,
//! `_find_match_via_youtube`, `_find_match_via_album` and the upload-title
//! helpers. The network calls are abstracted behind two small traits,
//! [`YtMusicSearch`] (the InnerTube YouTube Music API) and [`YoutubeSearch`]
//! (the yt-dlp `ytsearch` path); the concrete transports live alongside the
//! download layer so the orchestration here stays unit-testable.
//!
//! Contract (`RG-STEP-04`): accept a result only when its title resembles the
//! source and it shares at least one artist; reject version variants unless the
//! source is that version; the closest duration wins; retry the search with the
//! words swapped; **if nothing qualifies, fail the track — never download the
//! wrong song.**

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde_json::{Value, json};

use crate::error::Result;
use crate::matching::{
    STRONG_MATCH_MAX_DURATION_DIFF, artists_overlap, candidate_duration, duration_diff,
    norm_compact_title, pick_best, text_or_empty, titles_match,
};
use crate::providers::extract_title_featuring_artist;
use crate::song::Song;

/// A standard-YouTube match is capped at this many seconds off the source.
const YOUTUBE_MAX_DURATION_DIFF: i64 = 30;
/// How many `ytsearch` results the YouTube fallback inspects.
const YOUTUBE_SEARCH_LIMIT: usize = 10;

/// YouTube Music's own classification of a track's upload (`videoType`): a
/// studio recording uploaded with static artwork — the actual album/single
/// release (`_MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO`).
const MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO: &str = "MUSIC_VIDEO_TYPE_ATV";
/// A genuine music video, which often uses a different edit of the song than
/// the album version (`_MUSIC_VIDEO_TYPE_MUSIC_VIDEO`).
const MUSIC_VIDEO_TYPE_MUSIC_VIDEO: &str = "MUSIC_VIDEO_TYPE_OMV";

/// A cache key: an original video id and the normalised title of the track
/// that asked about it, so an album listing that gives several tracks the same
/// video still answers each title on its own (issue #662).
type VideoTitleKey = (String, String);
/// A resolved recording: its video id and length in seconds.
type VideoChoice = (String, i64);

/// Official-audio (ATV) preference per original (OMV) video id *and* title: an
/// album listing can give several tracks the same music video, and each title
/// has its own official audio, so the title is part of the key (issue #662).
/// Bounded so a long-lived process cannot grow it without limit.
static OMV_PREFERENCE_CACHE: LazyLock<Mutex<HashMap<VideoTitleKey, VideoChoice>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// The recording each shared video id *and* title resolves to: an album
/// listing can point several tracks at one music video, and each is searched
/// for on its own. `None` is a remembered "the search found none".
static SHARED_VIDEO_CACHE: LazyLock<Mutex<HashMap<VideoTitleKey, Option<VideoChoice>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Both caches are cleared once they hold more than this many answers.
const VIDEO_CACHE_MAX: usize = 5000;

/// Which YouTube Music shelf a search targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilter {
    /// The `songs` shelf.
    Songs,
    /// The `videos` shelf.
    Videos,
    /// The `albums` shelf.
    Albums,
}

/// The search/match target, built from a resolved song dict.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SongTarget {
    /// `name`
    pub name: String,
    /// `artists`
    pub artists: Vec<String>,
    /// `album_name`
    pub album_name: String,
    /// `duration` (seconds)
    pub duration: i64,
}

impl SongTarget {
    /// Read the target fields from a song dict, mirroring the Python
    /// `song.get(...)` accesses.
    pub fn from_song(song: &Value) -> Self {
        let artists = song
            .get("artists")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| text_or_empty(Some(item)))
                    .filter(|name| !name.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            name: text_or_empty(song.get("name")),
            artists,
            album_name: text_or_empty(song.get("album_name")),
            duration: int_field(song.get("duration")),
        }
    }

    /// `"<artists> <title>"` — the artist-first query.
    fn artist_first_query(&self) -> String {
        format!("{} {}", self.artists.join(" "), self.name)
            .trim()
            .to_string()
    }

    /// `"<title> <artists>"` — the swapped-word-order retry query.
    fn title_first_query(&self) -> String {
        format!("{} {}", self.name, self.artists.join(" "))
            .trim()
            .to_string()
    }
}

fn int_field(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// The YouTube Music search surface the matcher needs.
pub trait YtMusicSearch {
    /// Run a search. `filter = None` is the unfiltered (Top-result) search.
    fn search(
        &self,
        query: &str,
        filter: Option<SearchFilter>,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<Vec<Value>>> + Send;

    /// Fetch an album's full tracklist by browse id (the `get_album` call).
    fn album_tracks(
        &self,
        browse_id: &str,
    ) -> impl std::future::Future<Output = Result<Vec<Value>>> + Send;
}

/// The standard-YouTube search surface (the yt-dlp `ytsearch` path).
pub trait YoutubeSearch {
    /// `ytsearch<limit>:<query>` results as flat entries.
    fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<Vec<Value>>> + Send;
}

/// `(videoId, full_result)` that best matches `song`, or `(None, None)`.
///
/// YouTube Music is searched first; when it finds nothing — or only a hit whose
/// length is off by more than [`STRONG_MATCH_MAX_DURATION_DIFF`] — standard
/// YouTube is searched too. A YouTube hit replaces a weak YouTube Music one only
/// when its length is strictly closer.
pub async fn find_match<S, Y>(
    ytm: &S,
    youtube: Option<&Y>,
    song: &SongTarget,
    excluded: &HashSet<String>,
) -> (Option<String>, Option<Value>)
where
    S: YtMusicSearch + Sync,
    Y: YoutubeSearch + Sync,
{
    let (video_id, matched) = find_youtube_music_match(ytm, song, excluded).await;
    let ytm_diff = duration_diff(song.duration, matched.as_ref());
    if video_id.is_some()
        && (ytm_diff.is_none() || ytm_diff.is_some_and(|d| d <= STRONG_MATCH_MAX_DURATION_DIFF))
    {
        return (video_id, matched);
    }

    let Some(youtube) = youtube else {
        return (video_id, matched);
    };
    let (yt_video_id, yt_diff) = find_match_via_youtube(youtube, song, excluded).await;
    let Some(yt_video_id) = yt_video_id else {
        return (video_id, matched);
    };
    if video_id.is_some() && (yt_diff.is_none() || yt_diff >= ytm_diff) {
        tracing::info!(
            ytm_diff = ?ytm_diff,
            yt_diff = ?yt_diff,
            "find_match: keeping the weak YouTube Music hit over standard YouTube"
        );
        return (video_id, matched);
    }
    (Some(yt_video_id), None)
}

/// `(videoId, result)` from the YouTube Music half of [`find_match`].
pub async fn find_youtube_music_match<S>(
    ytm: &S,
    song: &SongTarget,
    excluded: &HashSet<String>,
) -> (Option<String>, Option<Value>)
where
    S: YtMusicSearch + Sync,
{
    let query = song.artist_first_query();
    if query.is_empty() {
        return (None, None);
    }

    let (video_id, result) = search_youtube_music_match(ytm, &query, song, excluded).await;
    if video_id.is_some() {
        return (video_id, result);
    }

    // YouTube Music's ranking depends on word order: for some tracks the
    // artist-first query buries the right song, while "<title> <artist>"
    // returns it first. Same stages and gates, the other order.
    let title_first_query = song.title_first_query();
    if !song.name.is_empty() && !song.artists.is_empty() && title_first_query != query {
        let (video_id, result) =
            search_youtube_music_match(ytm, &title_first_query, song, excluded).await;
        if video_id.is_some() {
            tracing::info!(query = %title_first_query, "YouTube Music resolved via title-first query");
            return (video_id, result);
        }
    }

    let (album_video_id, album_match) = find_match_via_album(ytm, song, excluded).await;
    if album_video_id.is_some() {
        return (album_video_id, album_match);
    }
    (None, None)
}

/// Best gated YouTube Music `(videoId, result)` for one query.
async fn search_youtube_music_match<S>(
    ytm: &S,
    query: &str,
    song: &SongTarget,
    excluded: &HashSet<String>,
) -> (Option<String>, Option<Value>)
where
    S: YtMusicSearch + Sync,
{
    let title = song.name.as_str();
    let artists = song.artists.as_slice();
    let album = song.album_name.as_str();
    let duration = song.duration;

    // Unfiltered search first: the only request that includes YouTube Music's
    // own "Top result" card, which is more reliable than the `songs` shelf for
    // tracks the filtered search omits entirely.
    let top_results = ytm.search(query, None, 5).await.unwrap_or_default();
    let usable_top: Vec<Value> = top_results
        .iter()
        .filter(|row| {
            matches!(
                row.get("resultType").and_then(Value::as_str),
                Some("song" | "video")
            )
        })
        .cloned()
        .collect();
    if let Some(best) = pick_best(&usable_top, duration, title, Some(artists), album, excluded) {
        return (video_id_of(&best), Some(best));
    }

    let mut results = ytm
        .search(query, Some(SearchFilter::Songs), 10)
        .await
        .unwrap_or_default();
    if results.is_empty() {
        results = ytm
            .search(query, Some(SearchFilter::Videos), 10)
            .await
            .unwrap_or_default();
    }
    if let Some(best) = pick_best(&results, duration, title, Some(artists), album, excluded) {
        return (video_id_of(&best), Some(best));
    }

    // Same hard title/artist requirements as `pick_best`: never fall back to
    // "the first result" if its title doesn't resemble the source track.
    for result in &results {
        let video_id = video_id_of(result);
        let Some(video_id) = video_id else {
            continue;
        };
        if excluded.contains(&video_id) {
            continue;
        }
        let title_ok = title.is_empty() || titles_match(Some(&json!(title)), result.get("title"));
        if title_ok && artists_overlap(Some(artists), result) {
            return (Some(video_id), Some(result.clone()));
        }
    }
    (None, None)
}

/// Best standard-YouTube `(videoId, duration_diff)` for `song`.
async fn find_match_via_youtube<Y>(
    youtube: &Y,
    song: &SongTarget,
    excluded: &HashSet<String>,
) -> (Option<String>, Option<i64>)
where
    Y: YoutubeSearch + Sync,
{
    let query = song.artist_first_query();
    if query.is_empty() {
        return (None, None);
    }
    let entries = match youtube.search(&query, YOUTUBE_SEARCH_LIMIT).await {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(%error, "YouTube fallback search failed");
            return (None, None);
        }
    };

    let target_title_l = song.name.to_lowercase();
    let mut candidates = Vec::new();
    for entry in &entries {
        let raw_title_l = text_or_empty(entry.get("title")).to_lowercase();
        if crate::matching::NEGATIVE_KEYWORDS
            .iter()
            .any(|kw| raw_title_l.contains(kw) && !target_title_l.contains(kw))
        {
            continue;
        }
        let Some(result) = youtube_entry_to_result(entry) else {
            continue;
        };
        let diff = duration_diff(song.duration, Some(&result));
        if diff.is_some_and(|d| d > YOUTUBE_MAX_DURATION_DIFF) {
            continue;
        }
        candidates.push(result);
    }

    let core_title = youtube_core_title(&song.name);
    let best = pick_best(
        &candidates,
        song.duration,
        &core_title,
        Some(song.artists.as_slice()),
        "",
        excluded,
    );
    match best {
        Some(best) => {
            let diff = duration_diff(song.duration, Some(&best));
            (video_id_of(&best), diff)
        }
        None => (None, None),
    }
}

/// Resolve a track by scanning its album's tracklist directly.
async fn find_match_via_album<S>(
    ytm: &S,
    song: &SongTarget,
    excluded: &HashSet<String>,
) -> (Option<String>, Option<Value>)
where
    S: YtMusicSearch + Sync,
{
    let title = song.name.as_str();
    let album_name = song.album_name.trim();
    if title.is_empty() || album_name.is_empty() {
        return (None, None);
    }

    let Some(browse_id) = album_browse_id_from_search(ytm, song).await else {
        return (None, None);
    };
    let tracks = ytm.album_tracks(&browse_id).await.unwrap_or_default();
    for track in &tracks {
        let Some(video_id) = row_video_id(track) else {
            continue;
        };
        if excluded.contains(&video_id) {
            continue;
        }
        if titles_match(Some(&json!(title)), track.get("title")) {
            return (Some(video_id), Some(track.clone()));
        }
    }
    (None, None)
}

/// The album browse id for `song`, found via the `albums` search shelf.
async fn album_browse_id_from_search<S>(ytm: &S, song: &SongTarget) -> Option<String>
where
    S: YtMusicSearch + Sync,
{
    let artists = song.artists.join(" ");
    let query = format!("{} {}", artists, song.album_name)
        .trim()
        .to_string();
    if query.is_empty() {
        return None;
    }
    let results = ytm
        .search(&query, Some(SearchFilter::Albums), 10)
        .await
        .unwrap_or_default();
    for row in &results {
        let row_title = text_or_empty(row.get("title"));
        let row_artists = row_artist_names(row);
        let album_ok =
            crate::matching::albums_match(Some(&json!(song.album_name)), Some(&json!(row_title)));
        let artist_ok = song.artists.is_empty()
            || row_artists
                .iter()
                .any(|name| song.artists.iter().any(|want| names_equal(name, want)));
        if !(album_ok && artist_ok) {
            continue;
        }
        if let Some(browse_id) = row
            .get("browseId")
            .or_else(|| row.get("browse_id"))
            .and_then(Value::as_str)
        {
            return Some(browse_id.to_string());
        }
        // A playlist-style row carries its id on `playlistId`.
        if let Some(id) = row.get("playlistId").and_then(Value::as_str) {
            return Some(id.to_string());
        }
    }
    None
}

/// Resolve a YouTube Music album/browse id into Spotify-shaped song rows
/// (`providers.album_tracks_from_browse_id`).
///
/// The album's tracklist is one browse response ([`YtMusicSearch::album_tracks`]);
/// each row becomes a [`Song`] the batch download and the M3U writer accept:
/// the video id is the `song_id`, the row's own title, artists, length and
/// cover are copied, its album name becomes `album_name`, and the row's place
/// in the listing numbers the album (`track_number` / `album_track_total`).
///
/// Deferred with the album's own metadata capability: the flattened rows do not
/// carry the release year, the release type or the album's own credited artist,
/// so those fields (`year`, `release_date`, `release_type` and the album-artist
/// / hidden-song handling) stay empty until a browse that returns the album
/// header is ported. A row without a video id — an album header, an artist
/// entry — is skipped, like the Python `_row_video_id` guard.
///
/// Each track is then given a recording of its own ([`split_shared_videos`],
/// issue #662): YouTube Music sometimes lists one music video for several
/// tracks, and downloading that would save one recording under all of them.
pub async fn album_tracks_from_browse_id<S>(ytm: &S, browse_id: &str) -> Vec<Song>
where
    S: YtMusicSearch + Sync,
{
    let tracks = ytm.album_tracks(browse_id).await.unwrap_or_default();
    let total = tracks.len() as i64;
    let mut songs = Vec::new();
    for (index, track) in tracks.iter().enumerate() {
        let Some(video_id) = row_video_id(track) else {
            continue;
        };
        songs.push(album_track_song(ytm, track, &video_id, index as i64 + 1, total).await);
    }
    split_shared_videos(ytm, songs).await
}

/// One album-track browse row as a [`Song`] (`_album_track_song`), given its
/// video id and 1-based place in the album. An official video is swapped for
/// its official-audio (ATV) counterpart first, when one can be found.
async fn album_track_song<S>(
    ytm: &S,
    track: &Value,
    video_id: &str,
    position: i64,
    total: i64,
) -> Song
where
    S: YtMusicSearch + Sync,
{
    let artists: Vec<String> = track
        .get("artists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| match item.get("name") {
                    Some(name) => text_or_empty(Some(name)),
                    None => text_or_empty(Some(item)),
                })
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let album_name = track
        .get("album")
        .and_then(|album| album.get("name"))
        .map(|name| text_or_empty(Some(name)))
        .unwrap_or_default();
    let title = text_or_empty(track.get("title"));
    // YouTube Music sometimes credits only the lead artist and names the guest
    // in the title ("… (feat. X)"); add them (`_extract_title_featuring_artist`).
    let artists = extract_title_featuring_artist(&title, &artists);
    let duration = candidate_duration(track);
    let video_type = track.get("videoType").and_then(Value::as_str).unwrap_or("");
    let (video_id, duration) =
        prefer_official_audio_track(ytm, video_id, duration, &title, &artists, video_type).await;
    Song {
        song_id: video_id.clone(),
        name: title,
        artist: artists.join(", "),
        artists,
        album_name,
        cover_url: text_or_empty(track.get("cover_url")),
        duration,
        url: format!("https://music.youtube.com/watch?v={video_id}"),
        source: "youtube".to_string(),
        track_number: Some(position),
        album_track_total: Some(total),
        ..Song::default()
    }
}

/// Give every track of a release a recording of its own
/// (`_split_shared_videos`, issue #662).
///
/// YouTube Music's album listing sometimes points several tracks at one music
/// video — three songs of a record all at one upload, or a song and its
/// "(No Choir)" version at the same one — and downloading that would save one
/// recording under every one of those titles.
///
/// Each such track is searched for by its own title and artists. A track the
/// search finds a different song for gets it; one the search confirms the
/// shared video for keeps it. The rest keep it only for the first of them: the
/// others are downloaded by matching their name instead (marked
/// `_match_by_metadata` / `download_by_metadata`), with no length, since the
/// one listed was the shared video's. Tracks with the same title share a video
/// legitimately, so titles are compared exactly.
async fn split_shared_videos<S>(ytm: &S, songs: Vec<Song>) -> Vec<Song>
where
    S: YtMusicSearch + Sync,
{
    // Group by `song_id`, keeping first-appearance order (like the Python dict).
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut slot_of: HashMap<String, usize> = HashMap::new();
    for (index, song) in songs.iter().enumerate() {
        match slot_of.get(&song.song_id) {
            Some(&slot) => groups[slot].1.push(index),
            None => {
                slot_of.insert(song.song_id.clone(), groups.len());
                groups.push((song.song_id.clone(), vec![index]));
            }
        }
    }

    let mut out = songs;
    for (shared_id, members) in groups {
        if shared_id.is_empty() || members.len() < 2 {
            continue;
        }
        let titles: HashSet<String> = members
            .iter()
            .map(|&index| norm_compact_title(Some(&json!(out[index].name))))
            .collect();
        if titles.len() < 2 {
            continue;
        }
        let mut owner: Option<usize> = None;
        let mut unresolved: Vec<usize> = Vec::new();
        for &index in &members {
            let found = {
                let song = &out[index];
                own_track_video(ytm, &shared_id, &song.name, &song.artists).await
            };
            match found {
                Some((video_id, duration)) if video_id != shared_id => {
                    out[index] = with_video(&out[index], &video_id, duration);
                }
                Some(_) if owner.is_none() => owner = Some(index),
                _ => unresolved.push(index),
            }
        }
        if owner.is_none() && !unresolved.is_empty() {
            owner = Some(unresolved.remove(0));
        }
        let matched_by_name = unresolved.len();
        for index in unresolved {
            let song = &mut out[index];
            song.match_by_metadata = Some(true);
            song.download_by_metadata = Some(true);
            song.duration = 0;
        }
        tracing::info!(
            shared_id = %shared_id,
            tracks = members.len(),
            album = %out[members[0]].album_name,
            owner = owner.map(|index| out[index].name.as_str()).unwrap_or(""),
            found_own = members.len() - matched_by_name - usize::from(owner.is_some()),
            matched_by_name,
            "YouTube Music lists one video for several tracks of an album"
        );
    }
    out
}

/// Swap a music-video (OMV) track for its official-audio (ATV) counterpart
/// when one can be found (`_prefer_official_audio_track`), since the video
/// edit sometimes differs from the album recording. Returns the original
/// `(video_id, duration)` when the track isn't an OMV, or no matching ATV
/// alternative turns up.
async fn prefer_official_audio_track<S>(
    ytm: &S,
    video_id: &str,
    duration: i64,
    title: &str,
    artists: &[String],
    video_type: &str,
) -> (String, i64)
where
    S: YtMusicSearch + Sync,
{
    if video_type != MUSIC_VIDEO_TYPE_MUSIC_VIDEO {
        return (video_id.to_string(), duration);
    }
    let key = (
        video_id.to_string(),
        norm_compact_title(Some(&json!(title))),
    );
    if let Some(cached) = OMV_PREFERENCE_CACHE.lock().unwrap().get(&key).cloned() {
        return cached;
    }
    let query = format!("{} {}", artists.join(" "), title)
        .trim()
        .to_string();
    if query.is_empty() {
        return (video_id.to_string(), duration);
    }
    let results = match ytm.search(&query, Some(SearchFilter::Songs), 10).await {
        Ok(results) => results,
        Err(error) => {
            tracing::debug!(%error, title, "official-audio preference search failed");
            return (video_id.to_string(), duration);
        }
    };
    for result in &results {
        if result.get("videoType").and_then(Value::as_str) != Some(MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO)
        {
            continue;
        }
        if !titles_match(Some(&json!(title)), result.get("title")) {
            continue;
        }
        if !artists_overlap(Some(artists), result) {
            continue;
        }
        let Some(candidate) = result
            .get("videoId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let candidate_duration = candidate_duration(result);
        let chosen = (
            candidate.to_string(),
            if candidate_duration != 0 {
                candidate_duration
            } else {
                duration
            },
        );
        tracing::info!(
            candidate = %chosen.0,
            video_id,
            title,
            "preferring the official-audio recording over the music video"
        );
        remember(&OMV_PREFERENCE_CACHE, key, chosen.clone());
        return chosen;
    }
    remember(&OMV_PREFERENCE_CACHE, key, (video_id.to_string(), duration));
    (video_id.to_string(), duration)
}

/// `(video_id, duration)` of the YouTube Music song that is *title* by
/// *artists*, preferring an official-audio upload (`_own_track_video`); `None`
/// when the search finds none (or fails, which isn't remembered).
///
/// *shared_id* is the video the release listed for this track and others: only
/// a key for the cache, since the answer may well be it.
async fn own_track_video<S>(
    ytm: &S,
    shared_id: &str,
    title: &str,
    artists: &[String],
) -> Option<(String, i64)>
where
    S: YtMusicSearch + Sync,
{
    let key = (
        shared_id.to_string(),
        norm_compact_title(Some(&json!(title))),
    );
    if let Some(cached) = SHARED_VIDEO_CACHE.lock().unwrap().get(&key).cloned() {
        return cached;
    }
    let query = format!("{} {}", artists.join(" "), title)
        .trim()
        .to_string();
    if query.is_empty() {
        return None;
    }
    let results = match ytm.search(&query, Some(SearchFilter::Songs), 10).await {
        Ok(results) => results,
        Err(error) => {
            tracing::debug!(%error, title, "own-recording search failed");
            return None;
        }
    };
    let wanted = norm_compact_title(Some(&json!(title)));
    // The exact title first, then official audio; YouTube Music's own order
    // otherwise (the sort is stable).
    let mut hits: Vec<&Value> = results.iter().filter(|result| result.is_object()).collect();
    hits.sort_by_key(|result| {
        (
            norm_compact_title(result.get("title")) != wanted,
            result.get("videoType").and_then(Value::as_str)
                != Some(MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO),
        )
    });
    let mut found: Option<(String, i64)> = None;
    for result in hits {
        let Some(candidate) = result.get("videoId").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if candidate.is_empty() {
            continue;
        }
        if !titles_match(Some(&json!(title)), result.get("title")) {
            continue;
        }
        if !artists_overlap(Some(artists), result) {
            continue;
        }
        found = Some((candidate.to_string(), candidate_duration(result)));
        break;
    }
    remember(&SHARED_VIDEO_CACHE, key, found.clone());
    found
}

/// The song with *video_id* swapped in as its recording (`_with_video`).
fn with_video(song: &Song, video_id: &str, duration: i64) -> Song {
    let mut updated = song.clone();
    updated.song_id = video_id.to_string();
    updated.url = format!("https://music.youtube.com/watch?v={video_id}");
    updated.duration = if duration != 0 {
        duration
    } else {
        song.duration
    };
    updated
}

/// Insert an answer into one of the bounded lookup caches, clearing it first
/// once it is full.
fn remember<K, V>(cache: &LazyLock<Mutex<HashMap<K, V>>>, key: K, value: V)
where
    K: Eq + std::hash::Hash,
{
    let mut map = cache.lock().unwrap();
    if map.len() >= VIDEO_CACHE_MAX {
        map.clear();
    }
    map.insert(key, value);
}

fn row_artist_names(row: &Value) -> Vec<String> {
    row.get("artists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    item.get("name")
                        .map(|name| text_or_empty(Some(name)))
                        .unwrap_or_else(|| text_or_empty(Some(item)))
                })
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn names_equal(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// A row's video id: `videoId`, else the id its thumbnail points at.
fn row_video_id(row: &Value) -> Option<String> {
    if let Some(id) = row.get("videoId").and_then(Value::as_str)
        && !id.is_empty()
    {
        return Some(id.to_string());
    }
    video_id_from_thumbnails(row)
}

fn video_id_of(result: &Value) -> Option<String> {
    result
        .get("videoId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// The video id a row's thumbnail URLs point at, if any.
fn video_id_from_thumbnails(row: &Value) -> Option<String> {
    let thumbs = row.get("thumbnails").and_then(Value::as_array)?;
    for thumb in thumbs {
        let url = text_or_empty(thumb.get("url"));
        if let Some(captures) = THUMBNAIL_VIDEO_ID_RE.captures(&url) {
            return captures.get(1).map(|m| m.as_str().to_string());
        }
    }
    None
}

/// A yt-dlp search entry in the shape [`pick_best`] scores.
pub fn youtube_entry_to_result(entry: &Value) -> Option<Value> {
    let video_id = match entry.get("id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => return None,
    };
    if matches!(
        entry.get("live_status").and_then(Value::as_str),
        Some("is_live" | "is_upcoming" | "post_live")
    ) {
        return None;
    }

    let raw_title = text_or_empty(entry.get("title"));
    let (title, credited) = split_upload_title(&raw_title, Vec::new());
    // The artist isn't always the first segment: fan/OST uploads read
    // "Game OST - Title - Artist", so every segment is a possible credit.
    let stripped = TITLE_NOISE_RE.replace_all(&raw_title, "");
    let segments: Vec<String> = stripped
        .split(" - ")
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    let mut credits = credited;
    if segments.len() > 1 {
        credits.extend(segments);
    }
    let mut artists: Vec<String> = Vec::new();
    for credit in &credits {
        artists.push(credit.clone());
        for part in ARTIST_CREDIT_SPLIT_RE.split(credit) {
            if !part.is_empty() {
                artists.push(part.to_string());
            }
        }
    }
    let channel_raw = text_or_empty(entry.get("channel").or_else(|| entry.get("uploader")));
    let channel = YOUTUBE_CHANNEL_SUFFIX_RE
        .replace(&channel_raw, "")
        .trim()
        .to_string();
    if !channel.is_empty() {
        artists.push(channel);
    }
    let mut unique: Vec<String> = Vec::new();
    for artist in artists {
        if !unique
            .iter()
            .any(|existing| existing.to_lowercase() == artist.to_lowercase())
        {
            unique.push(artist);
        }
    }
    let duration = int_field(entry.get("duration"));
    Some(json!({
        "videoId": video_id,
        "title": youtube_core_title(&title),
        "artists": unique.into_iter().map(|name| json!({"name": name})).collect::<Vec<_>>(),
        "duration_seconds": duration,
        "resultType": "video",
    }))
}

/// `title` without featured-artist credits, for cross-site matching.
pub fn youtube_core_title(title: &str) -> String {
    let value = title.replace('\u{2019}', "'");
    let stripped = YOUTUBE_TITLE_FEATURING_RE.replace_all(&value, "");
    WHITESPACE_RE.replace_all(&stripped, " ").trim().to_string()
}

/// `(title, artists)` for an upload whose title reads "Artist - Title".
fn split_upload_title(title: &str, artists: Vec<String>) -> (String, Vec<String>) {
    let clean = TITLE_NOISE_RE.replace_all(title, "").trim().to_string();
    let Some((head, tail)) = clean.split_once(" - ") else {
        return (clean, artists);
    };
    if head.trim().is_empty() || tail.trim().is_empty() {
        return (clean, artists);
    }
    if TITLE_VERSION_SUFFIX_RE.is_match(tail.trim()) {
        return (clean, artists);
    }
    let credited = head
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    (tail.trim().to_string(), credited)
}

static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// Channel-name decorations that aren't part of the artist's name.
static YOUTUBE_CHANNEL_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*(?:-\s*topic|vevo|official)\s*$").unwrap());

/// Separators between artists in one credit string.
static ARTIST_CREDIT_SPLIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*(?:,|&|\+|\bx\b|\bvs\.?|\band\b|\bfeat\.?|\bft\.?|\bfeaturing\b)\s*")
        .unwrap()
});

/// A featured-artist credit anywhere in a title.
static YOUTUBE_TITLE_FEATURING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*(?:[\(\[]\s*(?:feat\.?|ft\.?|featuring|with)\s+[^\)\]]*[\)\]]|\b(?:feat\.?|ft\.?|featuring)\s+.*$)",
    )
    .unwrap()
});

/// `(...)`/`[...]` noise such as "(Official Audio)".
static TITLE_NOISE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*[\(\[](?:[^\)\]]*)\b(?:official|lyrics?|visuali[sz]er|audio|video|hd|hq|4k|mv)\b[^\)\]]*[\)\]]",
    )
    .unwrap()
});

/// The part after " - " naming a version of the song, not the artist.
static TITLE_VERSION_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    let quals = crate::matching::VERSION_QUALIFIER_WORDS.join("|");
    Regex::new(&format!(
        r"(?i)^(?:{quals}|ao vivo|en vivo|remaster\w*|radio edit|extended|edit|version|mix)\b"
    ))
    .unwrap()
});

/// A video's thumbnail lives at `.../vi/<11-char id>/...` (`vi_webp` too).
static THUMBNAIL_VIDEO_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/vi(?:_webp)?/([A-Za-z0-9_-]{11})/").unwrap());

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A scripted [`YtMusicSearch`] keyed by `(query, filter)`.
    #[derive(Default)]
    struct FakeYtm {
        top: Mutex<Vec<(String, Vec<Value>)>>,
        songs: Mutex<Vec<(String, Vec<Value>)>>,
        videos: Mutex<Vec<(String, Vec<Value>)>>,
        albums: Mutex<Vec<(String, Vec<Value>)>>,
        album_rows: Mutex<Vec<(String, Vec<Value>)>>,
        /// How many `search` calls it has served, for the caching tests.
        searches: Mutex<usize>,
    }

    impl YtMusicSearch for FakeYtm {
        async fn search(
            &self,
            query: &str,
            filter: Option<SearchFilter>,
            _limit: usize,
        ) -> Result<Vec<Value>> {
            *self.searches.lock().unwrap() += 1;
            let table = match filter {
                None => &self.top,
                Some(SearchFilter::Songs) => &self.songs,
                Some(SearchFilter::Videos) => &self.videos,
                Some(SearchFilter::Albums) => &self.albums,
            };
            let guard = table.lock().unwrap();
            Ok(guard
                .iter()
                .find(|(key, _)| key == query)
                .map(|(_, rows)| rows.clone())
                .unwrap_or_default())
        }

        async fn album_tracks(&self, browse_id: &str) -> Result<Vec<Value>> {
            let guard = self.album_rows.lock().unwrap();
            Ok(guard
                .iter()
                .find(|(key, _)| key == browse_id)
                .map(|(_, rows)| rows.clone())
                .unwrap_or_default())
        }
    }

    impl YoutubeSearch for FakeYtm {
        async fn search(&self, _query: &str, _limit: usize) -> Result<Vec<Value>> {
            Ok(Vec::new())
        }
    }

    fn song() -> SongTarget {
        SongTarget {
            name: "Yellow".into(),
            artists: vec!["Coldplay".into()],
            album_name: "Parachutes".into(),
            duration: 266,
        }
    }

    fn row(video_id: &str, title: &str, artist: &str, seconds: i64) -> Value {
        json!({
            "videoId": video_id,
            "title": title,
            "artists": [{"name": artist}],
            "duration_seconds": seconds,
            "resultType": "song",
            "album": {"name": "Parachutes"},
        })
    }

    fn album_row(video_id: &str, title: &str, artist: &str, seconds: i64) -> Value {
        json!({
            "videoId": video_id,
            "title": title,
            "artists": [{"name": artist}],
            "duration_seconds": seconds,
            "album": {"name": "Parachutes"},
            "cover_url": "https://cover/x.jpg",
        })
    }

    /// A `songs` search hit with YouTube Music's own `videoType`
    /// (`_search_hit`).
    fn search_hit(
        video_id: &str,
        title: &str,
        artist: &str,
        video_type: &str,
        seconds: i64,
    ) -> Value {
        json!({
            "videoId": video_id,
            "title": title,
            "artists": [{"name": artist}],
            "videoType": video_type,
            "duration_seconds": seconds,
        })
    }

    /// One album-listing row (`_album_track_row`), carrying its place and album.
    fn album_track_row(
        video_id: &str,
        title: &str,
        track_number: i64,
        artist: &str,
        album: &str,
    ) -> Value {
        json!({
            "videoId": video_id,
            "title": title,
            "artists": [{"name": artist}],
            "trackNumber": track_number,
            "duration_seconds": 200,
            "isExplicit": false,
            "album": {"name": album},
            "cover_url": "https://cover/x.jpg",
        })
    }

    #[tokio::test]
    async fn album_rows_become_numbered_songs() {
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_1".into(),
            vec![
                album_row("v1", "Don't Panic", "Coldplay", 169),
                album_row("v2", "Shiver", "Coldplay", 300),
            ],
        ));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_1").await;
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].song_id, "v1");
        assert_eq!(songs[0].name, "Don't Panic");
        assert_eq!(songs[0].artist, "Coldplay");
        assert_eq!(songs[0].album_name, "Parachutes");
        assert_eq!(songs[0].cover_url, "https://cover/x.jpg");
        assert_eq!(songs[0].duration, 169);
        assert_eq!(songs[0].source, "youtube");
        assert_eq!(songs[0].url, "https://music.youtube.com/watch?v=v1");
        assert_eq!(songs[0].track_number, Some(1));
        assert_eq!(songs[1].track_number, Some(2));
        assert_eq!(songs[1].album_track_total, Some(2));
    }

    #[tokio::test]
    async fn an_album_row_without_a_video_id_is_skipped() {
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_1".into(),
            vec![
                json!({"title": "Parachutes"}), // an album header, not a track
                album_row("v1", "Don't Panic", "Coldplay", 169),
            ],
        ));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_1").await;
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].song_id, "v1");
    }

    #[tokio::test]
    async fn an_unknown_album_yields_no_songs() {
        let ytm = FakeYtm::default();
        assert!(
            album_tracks_from_browse_id(&ytm, "MPREb_none")
                .await
                .is_empty()
        );
    }

    // ── issue #662: one recording per album track ──────────────────────────

    /// A [`YtMusicSearch`] whose `search` always fails, for the "a search
    /// error is not fatal" paths.
    struct FailingYtm;

    impl YtMusicSearch for FailingYtm {
        async fn search(
            &self,
            _query: &str,
            _filter: Option<SearchFilter>,
            _limit: usize,
        ) -> Result<Vec<Value>> {
            Err(crate::error::SourceError::Message("network blew up".into()))
        }

        async fn album_tracks(&self, _browse_id: &str) -> Result<Vec<Value>> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn prefer_official_audio_track_swaps_omv_for_atv() {
        // A music-video (OMV) upload sometimes uses a different edit than the
        // album recording — prefer the official-audio (ATV) upload when one
        // exists.
        let ytm = FakeYtm::default();
        ytm.songs.lock().unwrap().push((
            "Artist Song".into(),
            vec![
                search_hit(
                    "omv-id",
                    "Song",
                    "Artist",
                    MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
                    240,
                ),
                search_hit(
                    "atv-id",
                    "Song",
                    "Artist",
                    MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                    200,
                ),
            ],
        ));
        let (video_id, duration) = prefer_official_audio_track(
            &ytm,
            "omv-swap",
            240,
            "Song",
            &["Artist".to_string()],
            MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
        )
        .await;
        assert_eq!(video_id, "atv-id");
        assert_eq!(duration, 200);
    }

    #[tokio::test]
    async fn prefer_official_audio_track_leaves_non_omv_untouched() {
        let ytm = FakeYtm::default();
        let (video_id, duration) = prefer_official_audio_track(
            &ytm,
            "atv-swap",
            200,
            "Song",
            &["Artist".to_string()],
            MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
        )
        .await;
        assert_eq!(video_id, "atv-swap");
        assert_eq!(duration, 200);
        assert_eq!(
            *ytm.searches.lock().unwrap(),
            0,
            "not an OMV: no search should run"
        );
    }

    #[tokio::test]
    async fn prefer_official_audio_track_keeps_omv_when_no_atv_found() {
        let ytm = FakeYtm::default();
        ytm.songs.lock().unwrap().push((
            "Artist Song".into(),
            vec![search_hit(
                "omv-id",
                "Song",
                "Artist",
                MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
                240,
            )],
        ));
        let (video_id, duration) = prefer_official_audio_track(
            &ytm,
            "omv-keep",
            240,
            "Song",
            &["Artist".to_string()],
            MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
        )
        .await;
        assert_eq!(video_id, "omv-keep");
        assert_eq!(duration, 240);
    }

    #[tokio::test]
    async fn prefer_official_audio_track_rejects_wrong_title_match() {
        let ytm = FakeYtm::default();
        ytm.songs.lock().unwrap().push((
            "Artist Song".into(),
            vec![search_hit(
                "atv-id",
                "Unrelated Song",
                "Artist",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            )],
        ));
        let (video_id, duration) = prefer_official_audio_track(
            &ytm,
            "omv-title",
            240,
            "Song",
            &["Artist".to_string()],
            MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
        )
        .await;
        assert_eq!(video_id, "omv-title");
        assert_eq!(duration, 240);
    }

    #[tokio::test]
    async fn prefer_official_audio_track_rejects_wrong_artist_match() {
        let ytm = FakeYtm::default();
        ytm.songs.lock().unwrap().push((
            "Artist Song".into(),
            vec![search_hit(
                "atv-id",
                "Song",
                "Someone Else",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            )],
        ));
        let (video_id, duration) = prefer_official_audio_track(
            &ytm,
            "omv-artist",
            240,
            "Song",
            &["Artist".to_string()],
            MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
        )
        .await;
        assert_eq!(video_id, "omv-artist");
        assert_eq!(duration, 240);
    }

    #[tokio::test]
    async fn prefer_official_audio_track_survives_search_exception() {
        let (video_id, duration) = prefer_official_audio_track(
            &FailingYtm,
            "omv-boom",
            240,
            "Song",
            &["Artist".to_string()],
            MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
        )
        .await;
        assert_eq!(video_id, "omv-boom");
        assert_eq!(duration, 240);
    }

    #[tokio::test]
    async fn prefer_official_audio_track_caches_swap_per_video_and_title() {
        // Regression: the album tracklist is resolved several times per
        // download; without caching, each music-video track reruns a live
        // search every time, which made an album slow to start downloading.
        let ytm = FakeYtm::default();
        ytm.songs.lock().unwrap().push((
            "Artist Song".into(),
            vec![search_hit(
                "atv-id",
                "Song",
                "Artist",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            )],
        ));
        for _ in 0..3 {
            let (video_id, duration) = prefer_official_audio_track(
                &ytm,
                "omv-count",
                240,
                "Song",
                &["Artist".to_string()],
                MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
            )
            .await;
            assert_eq!(video_id, "atv-id");
            assert_eq!(duration, 200);
        }
        assert_eq!(*ytm.searches.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn prefer_official_audio_track_caches_no_match_result() {
        let ytm = FakeYtm::default();
        for _ in 0..3 {
            let (video_id, duration) = prefer_official_audio_track(
                &ytm,
                "omv-nomatch",
                240,
                "Song",
                &["Artist".to_string()],
                MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
            )
            .await;
            assert_eq!(video_id, "omv-nomatch");
            assert_eq!(duration, 240);
        }
        assert_eq!(*ytm.searches.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn prefer_official_audio_track_answers_each_title_on_its_own() {
        // Issue #662: an album listing gives "Divine Intervention (Choir)" and
        // "Divine Intervention (No Choir)" the same music video. Cached by the
        // video alone, the second title got the first one's official audio.
        let ytm = FakeYtm::default();
        ytm.songs.lock().unwrap().push((
            "Two Steps from Hell Divine Intervention (Choir)".into(),
            vec![search_hit(
                "choir-atv",
                "Divine Intervention (Choir)",
                "Two Steps from Hell",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            )],
        ));
        ytm.songs.lock().unwrap().push((
            "Two Steps from Hell Divine Intervention (No Choir)".into(),
            vec![search_hit(
                "no-choir-atv",
                "Divine Intervention (No Choir)",
                "Two Steps from Hell",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            )],
        ));
        let mut chosen = Vec::new();
        for title in [
            "Divine Intervention (Choir)",
            "Divine Intervention (No Choir)",
        ] {
            let (video_id, _) = prefer_official_audio_track(
                &ytm,
                "dx7WbhET7kk",
                300,
                title,
                &["Two Steps from Hell".to_string()],
                MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
            )
            .await;
            chosen.push(video_id);
        }
        assert_eq!(chosen, ["choir-atv", "no-choir-atv"]);
    }

    #[tokio::test]
    async fn album_track_song_prefers_official_audio() {
        let ytm = FakeYtm::default();
        ytm.songs.lock().unwrap().push((
            "Artist Song".into(),
            vec![search_hit(
                "atv-id",
                "Song",
                "Artist",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            )],
        ));
        let track = json!({
            "videoId": "omv-id",
            "title": "Song",
            "artists": [{"name": "Artist"}],
            "trackNumber": 1,
            "duration_seconds": 240,
            "isExplicit": false,
            "videoType": MUSIC_VIDEO_TYPE_MUSIC_VIDEO,
        });
        let song = album_track_song(&ytm, &track, "omv-e2e", 1, 1).await;
        assert_eq!(song.song_id, "atv-id");
        assert_eq!(song.url, "https://music.youtube.com/watch?v=atv-id");
        assert_eq!(song.duration, 200);
    }

    #[tokio::test]
    async fn album_tracks_from_browse_id_resolves_full_tracklist() {
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_full".into(),
            vec![
                album_track_row(
                    "aaaaaaaaaaa",
                    "Quiet Static",
                    1,
                    "Mica Ferreira",
                    "Driftlight",
                ),
                album_track_row(
                    "bbbbbbbbbbb",
                    "Held Together",
                    2,
                    "Mica Ferreira",
                    "Driftlight",
                ),
            ],
        ));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_full").await;
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].name, "Quiet Static");
        assert_eq!(songs[0].album_name, "Driftlight");
        assert_eq!(songs[0].track_number, Some(1));
        assert_eq!(songs[0].album_track_total, Some(2));
        assert_eq!(songs[0].source, "youtube");
        assert_eq!(songs[0].song_id, "aaaaaaaaaaa");
        assert_eq!(songs[1].name, "Held Together");
        assert_eq!(songs[1].track_number, Some(2));
    }

    #[tokio::test]
    async fn album_tracks_from_browse_id_gives_shared_video_tracks_their_own() {
        // Issue #662: YouTube Music lists one music video for three songs of
        // an album. Each title is searched for on its own: the one the video
        // is keeps it, the others get the song the search found.
        let artist = "Jonathan Young";
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_shared".into(),
            vec![
                album_track_row("h21NK3f-9dc", "Ultramarines", 1, artist, "40K HEAVY METAL"),
                album_track_row(
                    "h21NK3f-9dc",
                    "Death Korps of Krieg",
                    2,
                    artist,
                    "40K HEAVY METAL",
                ),
                album_track_row("h21NK3f-9dc", "Tyranids", 3, artist, "40K HEAVY METAL"),
            ],
        ));
        ytm.songs.lock().unwrap().push((
            format!("{artist} Ultramarines"),
            vec![search_hit(
                "h21NK3f-9dc",
                "Ultramarines",
                artist,
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                180,
            )],
        ));
        ytm.songs.lock().unwrap().push((
            format!("{artist} Death Korps of Krieg"),
            vec![search_hit(
                "krieg-atv",
                "Death Korps of Krieg",
                artist,
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                180,
            )],
        ));
        ytm.songs.lock().unwrap().push((
            format!("{artist} Tyranids"),
            vec![search_hit(
                "tyranids-atv",
                "Tyranids",
                artist,
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                180,
            )],
        ));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_shared").await;
        let ids: Vec<&str> = songs.iter().map(|s| s.song_id.as_str()).collect();
        assert_eq!(ids, ["h21NK3f-9dc", "krieg-atv", "tyranids-atv"]);
        assert_eq!(songs[1].url, "https://music.youtube.com/watch?v=krieg-atv");
        assert_eq!(songs[1].duration, 180);
        assert!(songs.iter().all(|s| s.match_by_metadata.is_none()));

        // The listing is read several times per download: searched once.
        album_tracks_from_browse_id(&ytm, "MPREb_shared").await;
        assert_eq!(*ytm.searches.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn album_tracks_from_browse_id_matches_unfound_shared_tracks_by_name() {
        // Nothing found for either title: the first keeps the listed video,
        // the other is downloaded by matching its name, with no length (the
        // listed one was the shared video's).
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_unfound".into(),
            vec![
                album_track_row("XIExyEe3WGI", "I Know", 7, "Eivør", "Some Album"),
                album_track_row("XIExyEe3WGI", "Eg Veit", 11, "Eivør", "Some Album"),
            ],
        ));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_unfound").await;
        assert_eq!(songs.len(), 2);
        let (first, second) = (&songs[0], &songs[1]);
        assert_eq!(first.song_id, "XIExyEe3WGI");
        assert!(first.match_by_metadata.is_none());
        assert_eq!(first.duration, 200);
        assert_eq!(second.match_by_metadata, Some(true));
        assert_eq!(second.download_by_metadata, Some(true));
        assert_eq!(second.duration, 0);
    }

    #[tokio::test]
    async fn album_tracks_from_browse_id_splits_version_titles() {
        // "(History Version)" passes title matching against the plain title,
        // but it is another recording: searched for, and the exact title wins
        // over a plain-title hit listed first.
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_ver".into(),
            vec![
                album_track_row("ddddddddddd", "Varg", 1, "Mica Ferreira", "Varg"),
                album_track_row(
                    "ddddddddddd",
                    "Varg (History Version)",
                    2,
                    "Mica Ferreira",
                    "Varg",
                ),
            ],
        ));
        let both = vec![
            search_hit(
                "ddddddddddd",
                "Varg",
                "Mica Ferreira",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            ),
            search_hit(
                "history-atv",
                "Varg (History Version)",
                "Mica Ferreira",
                MUSIC_VIDEO_TYPE_OFFICIAL_AUDIO,
                200,
            ),
        ];
        ytm.songs
            .lock()
            .unwrap()
            .push(("Mica Ferreira Varg".into(), both.clone()));
        ytm.songs
            .lock()
            .unwrap()
            .push(("Mica Ferreira Varg (History Version)".into(), both.clone()));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_ver").await;
        let ids: Vec<&str> = songs.iter().map(|s| s.song_id.as_str()).collect();
        assert_eq!(ids, ["ddddddddddd", "history-atv"]);
    }

    #[tokio::test]
    async fn album_tracks_from_browse_id_keeps_shared_video_of_one_song() {
        // Two listings of the same song (a reissue in a box set) may share a
        // video: nothing is searched.
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_same".into(),
            vec![
                album_track_row("ccccccccccc", "Held Together", 1, "Mica Ferreira", "X"),
                album_track_row("ccccccccccc", "Held Together", 2, "Mica Ferreira", "X"),
            ],
        ));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_same").await;
        let ids: Vec<&str> = songs.iter().map(|s| s.song_id.as_str()).collect();
        assert_eq!(ids, ["ccccccccccc", "ccccccccccc"]);
        assert!(songs.iter().all(|s| s.match_by_metadata.is_none()));
        assert_eq!(
            *ytm.searches.lock().unwrap(),
            0,
            "one song: nothing to search"
        );
    }

    #[tokio::test]
    async fn album_tracks_from_browse_id_backfills_title_featuring_artist() {
        // Regression: a real "Fine Art" (KNEECAP) track, "Better Way To Live
        // (feat. Grian Chatten)", came back with artists=[{"name": "Turf
        // Rebels"}] only — the featured artist is named in the title alone.
        let ytm = FakeYtm::default();
        ytm.album_rows.lock().unwrap().push((
            "MPREb_feat".into(),
            vec![
                album_track_row("aaaaaaaaaaa", "PULSE WIRE", 1, "Turf Rebels", "Fine Art"),
                album_track_row(
                    "bbbbbbbbbbb",
                    "Better Way To Live (feat. Grian Chatten)",
                    2,
                    "Turf Rebels",
                    "Fine Art",
                ),
            ],
        ));
        let songs = album_tracks_from_browse_id(&ytm, "MPREb_feat").await;
        let track = songs
            .iter()
            .find(|s| s.name.starts_with("Better Way To Live"))
            .expect("the featuring track is in the listing");
        assert_eq!(
            track.artists,
            vec!["Turf Rebels".to_string(), "Grian Chatten".to_string()]
        );
    }

    #[tokio::test]
    async fn top_result_wins_when_it_passes_the_gates() {
        let ytm = FakeYtm::default();
        ytm.top.lock().unwrap().push((
            "Coldplay Yellow".into(),
            vec![row("vid1", "Yellow", "Coldplay", 266)],
        ));
        let (id, matched) = find_match(&ytm, None::<&FakeYtm>, &song(), &HashSet::new()).await;
        assert_eq!(id.as_deref(), Some("vid1"));
        assert!(matched.is_some());
    }

    #[tokio::test]
    async fn version_variants_are_rejected() {
        let ytm = FakeYtm::default();
        ytm.top.lock().unwrap().push((
            "Coldplay Yellow".into(),
            vec![row("live1", "Yellow (Live)", "Coldplay", 266)],
        ));
        ytm.songs.lock().unwrap().push((
            "Coldplay Yellow".into(),
            vec![row("live1", "Yellow (Live)", "Coldplay", 266)],
        ));
        let (id, _) = find_match(&ytm, None::<&FakeYtm>, &song(), &HashSet::new()).await;
        assert_eq!(
            id, None,
            "a live variant must not be accepted for the studio song"
        );
    }

    #[tokio::test]
    async fn title_first_retry_finds_what_artist_first_missed() {
        let ytm = FakeYtm::default();
        // artist-first returns an unrelated song by the same artist
        ytm.top.lock().unwrap().push((
            "Coldplay Yellow".into(),
            vec![row("other", "Speed of Sound", "Coldplay", 297)],
        ));
        ytm.songs.lock().unwrap().push((
            "Coldplay Yellow".into(),
            vec![row("other", "Speed of Sound", "Coldplay", 297)],
        ));
        // title-first resolves it
        ytm.top.lock().unwrap().push((
            "Yellow Coldplay".into(),
            vec![row("right", "Yellow", "Coldplay", 266)],
        ));
        let (id, _) = find_match(&ytm, None::<&FakeYtm>, &song(), &HashSet::new()).await;
        assert_eq!(id.as_deref(), Some("right"));
    }

    #[tokio::test]
    async fn unknown_artists_fail_rather_than_download_the_wrong_song() {
        let ytm = FakeYtm::default();
        ytm.top.lock().unwrap().push((
            "Coldplay Yellow".into(),
            vec![row("wrong", "Yellow", "Some Cover Band", 266)],
        ));
        ytm.songs.lock().unwrap().push((
            "Coldplay Yellow".into(),
            vec![row("wrong", "Yellow", "Some Cover Band", 266)],
        ));
        let (id, _) = find_match(&ytm, None::<&FakeYtm>, &song(), &HashSet::new()).await;
        assert_eq!(id, None);
    }

    #[test]
    fn youtube_core_title_strips_featured_credits() {
        assert_eq!(youtube_core_title("Song (feat. Someone)"), "Song");
        assert_eq!(youtube_core_title("Song feat. Someone"), "Song");
    }

    #[test]
    fn upload_titles_split_into_artist_and_title() {
        let (title, credited) = split_upload_title("Coldplay - Yellow", Vec::new());
        assert_eq!(title, "Yellow");
        assert_eq!(credited, vec!["Coldplay".to_string()]);
        // "Artist - <version>" keeps the whole title: the tail names a version.
        let (title, _credited) = split_upload_title("Coldplay - Live at Glastonbury", vec![]);
        assert_eq!(title, "Coldplay - Live at Glastonbury");
    }

    #[test]
    fn youtube_entries_become_scored_results() {
        let entry = json!({
            "id": "abc12345678",
            "title": "Coldplay - Yellow (Official Video)",
            "channel": "ColdplayVEVO",
            "duration": 266
        });
        let result = youtube_entry_to_result(&entry).unwrap();
        assert_eq!(result["videoId"], "abc12345678");
        assert_eq!(result["duration_seconds"], 266);
        let artists: Vec<String> = result["artists"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].as_str().unwrap().to_string())
            .collect();
        assert!(artists.iter().any(|a| a == "Coldplay"));
    }
}
