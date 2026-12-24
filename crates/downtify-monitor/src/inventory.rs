//! Reading an artist's release tracklists — "Check what I have" (`API-13-11`,
//! `RG-STEP-08`).
//!
//! Ports `take_inventory`, `_release_tracks` and `_credited_release` from
//! `downtify/monitor/core.py`. [`take_inventory`] reads the tracklist of every
//! release in an artist watch's catalogue that has none kept yet, so
//! `GET /api/monitor/playlists/{id}/releases` can count what the library has of
//! each — downloading nothing.
//!
//! A release two catalogues list is read once, from the quickest
//! ([`TRACKLIST_ORDER`]); one that turns out not to be the artist's own (a
//! Deezer guest spot, a bootleg MusicBrainz group) is marked; one a catalogue
//! fails on is left for the next check.
//!
//! The reading itself is a [`ReleaseTracks`], so the pass stays testable with a
//! fake; the live one is [`source_tracks`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use downtify_core::naming::file_name_key;
use downtify_db::Result as DbResult;
use downtify_sources::deezer;
use downtify_sources::http::HttpClient;
use downtify_sources::musicbrainz;
use downtify_sources::song::Song;
use downtify_sources::ytmusic;
use downtify_sources::ytmusic_search::InnerTubeSearch;

use crate::artist_catalogue::{ArtistCatalogue, CatalogueRow, release_key, release_type_of_label};
use crate::watch::MonitoredPlaylist;

/// The prefix of a release id from Deezer (`DEEZER_RELEASE`).
const DEEZER_RELEASE: &str = "deezer:";
/// The prefix of a release id from MusicBrainz, a release group's id
/// (`MUSICBRAINZ_RELEASE`).
const MUSICBRAINZ_RELEASE: &str = "mb:";

/// The catalogue whose tracklist is read first for a release several of them
/// list: Deezer's API is the quickest, MusicBrainz's the slowest (one request a
/// second) — `_TRACKLIST_ORDER`.
const TRACKLIST_ORDER: [&str; 3] = ["deezer", "youtube", "musicbrainz"];

/// A [`ReleaseTracks::read`] in flight (boxed to keep the trait free of
/// `async fn`).
pub type TracklistFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Vec<Song>>, String>> + Send + 'a>>;

/// Reads one release's tracklist. The pass owns the scheduling; the reader owns
/// the catalogue call, so [`take_inventory`] stays free of the sources.
pub trait ReleaseTracks: Send + Sync {
    /// The tracklist of the release *album_id* (*name* names it, *artist* is
    /// the watch's artist), or `None` when the release isn't the artist's own
    /// (`_release_tracks`).
    fn read<'a>(&'a self, album_id: &'a str, name: &'a str, artist: &'a str)
    -> TracklistFuture<'a>;
}

/// Read the tracklist of every release in *playlist*'s catalogue that has none
/// kept yet ("Check what I have"), linking nothing (`take_inventory`).
///
/// `{checked, failed, total}`; *progress* hears `(done, total)` after each
/// release, and *stop* can end the pass early.
pub async fn take_inventory<R: ReleaseTracks + ?Sized>(
    catalogue: &ArtistCatalogue,
    reader: &R,
    playlist: &MonitoredPlaylist,
    progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    stop: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> DbResult<Value> {
    let kept: HashSet<String> = catalogue.tracks(playlist.id).await?.into_keys().collect();

    // Group the listing's rows by release (name + type), keeping the order the
    // sweep listed them in so the pass reads them the same way each time.
    let mut groups: Vec<((String, &'static str), Vec<CatalogueRow>)> = Vec::new();
    let mut at: HashMap<(String, &'static str), usize> = HashMap::new();
    for row in catalogue.rows(playlist.id).await? {
        let key = (
            release_key(&row.name),
            release_type_of_label(&row.release_type),
        );
        match at.get(&key) {
            Some(&index) => groups[index].1.push(row),
            None => {
                at.insert(key.clone(), groups.len());
                groups.push((key, vec![row]));
            }
        }
    }

    let mut todo: Vec<CatalogueRow> = Vec::new();
    for (_key, mut rows) in groups {
        if rows
            .iter()
            .any(|row| kept.contains(&row.album_id) || row.not_own)
        {
            continue;
        }
        rows.sort_by_key(|row| tracklist_rank(&row.source));
        if let Some(row) = rows.into_iter().next() {
            todo.push(row);
        }
    }

    let total = todo.len();
    let mut checked = 0usize;
    let mut failed = 0usize;
    for row in todo {
        if stop.is_some_and(|stop| stop()) {
            break;
        }
        match reader.read(&row.album_id, &row.name, &playlist.name).await {
            Err(err) => {
                failed += 1;
                tracing::info!(
                    error = %err,
                    "could not read the tracks of {} ({})",
                    row.name,
                    row.album_id,
                );
            }
            Ok(None) => {
                catalogue.set_not_own(playlist.id, &row.album_id).await?;
                checked += 1;
            }
            Ok(Some(songs)) => {
                let rows: Vec<Value> = songs
                    .iter()
                    .map(|song| serde_json::to_value(song).unwrap_or_default())
                    .collect();
                catalogue
                    .store_tracks(playlist.id, &row.album_id, &rows)
                    .await?;
                checked += 1;
            }
        }
        if let Some(progress) = progress {
            progress(checked + failed, total);
        }
    }
    tracing::info!(
        "artist \"{}\": read the tracks of {} release(s), {} failed",
        playlist.name,
        checked,
        failed,
    );
    Ok(json!({"checked": checked, "failed": failed, "total": total}))
}

/// Where *source* falls in [`TRACKLIST_ORDER`], the unknown catalogues last
/// (`_TRACKLIST_ORDER.index(r['source'])`).
fn tracklist_rank(source: &str) -> usize {
    TRACKLIST_ORDER
        .iter()
        .position(|name| *name == source)
        .unwrap_or(TRACKLIST_ORDER.len())
}

/// Whether a Deezer release is *artist*'s own (`_credited_release`): credited
/// to them, or a joint release they are one of the `Main` contributors to and
/// no title names them as a guest. Deezer gives a guest the `Main` role too, so
/// a `(feat. Drake)` single is told apart by its title alone.
pub fn credited_release(artist: &str, owner: &str, main: &[String], titles: &[String]) -> bool {
    let wanted = file_name_key(artist);
    if owner.is_empty() || file_name_key(owner) == wanted {
        return true;
    }
    if !main.iter().any(|name| file_name_key(name) == wanted) {
        return false;
    }
    !titles.iter().any(|title| names_guest(artist, title))
}

/// Whether *title* names *artist* as a guest after a `feat`/`ft`/`featuring`/
/// `with` keyword — the guest regex of `_credited_release`.
fn names_guest(artist: &str, title: &str) -> bool {
    let needle = artist.to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let text = title.to_lowercase();
    for keyword in GUEST_KEYWORD.find_iter(&text) {
        // The credit runs to the end of the parenthesis/bracket it sits in.
        let rest = &text[keyword.end()..];
        let segment = rest.split([')', ']']).next().unwrap_or("");
        if stands_alone(segment, &needle) {
            return true;
        }
    }
    false
}

/// Whether *needle* occurs in *text* with no word character touching it — the
/// `(?<!\w)…(?!\w)` lookarounds of the guest regex, which Rust's RE2-style
/// engine cannot express.
fn stands_alone(text: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(found) = text[from..].find(needle) {
        let start = from + found;
        let end = start + needle.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if before.is_none_or(|c| !is_word(c)) && after.is_none_or(|c| !is_word(c)) {
            return true;
        }
        from = end;
    }
    false
}

/// A `\w` character: a Unicode alphanumeric or an underscore, as Python's `re`.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A `feat`/`ft`/`featuring`/`with` keyword opening a guest credit
/// (`\b(?:feat|ft|featuring|with)\b\.?`).
static GUEST_KEYWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:feat|ft|featuring|with)\b\.?").expect("a valid guest-credit regex")
});

/// The one reader the live server uses — the outgoing client is built once.
static TRACKS: LazyLock<SourceTracks> = LazyLock::new(SourceTracks::new);

/// The live [`ReleaseTracks`].
pub fn source_tracks() -> &'static SourceTracks {
    &TRACKS
}

/// Reads a release's tracklist from the catalogue that listed it
/// (`_release_tracks`). Deezer's album credits, YouTube Music's browse and a
/// MusicBrainz release group's best official edition are all covered.
pub struct SourceTracks {
    http: HttpClient,
}

impl SourceTracks {
    /// A reader over its own HTTP client.
    pub fn new() -> Self {
        Self {
            http: HttpClient::new(),
        }
    }
}

impl Default for SourceTracks {
    fn default() -> Self {
        Self::new()
    }
}

impl ReleaseTracks for SourceTracks {
    fn read<'a>(
        &'a self,
        album_id: &'a str,
        name: &'a str,
        artist: &'a str,
    ) -> TracklistFuture<'a> {
        Box::pin(async move {
            if let Some(id) = album_id.strip_prefix(MUSICBRAINZ_RELEASE) {
                // A MusicBrainz release group: its best official edition.
                let web = musicbrainz::HttpWeb::with_client(self.http.clone());
                let (_edition, songs) = musicbrainz::release_group_tracks(&web, id)
                    .await
                    .map_err(|err| err.to_string())?;
                if songs.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(songs));
            }
            if !album_id.starts_with(DEEZER_RELEASE) {
                // A YouTube Music release: read its browse tracklist.
                let ytm = InnerTubeSearch::with_client(self.http.clone());
                return Ok(Some(
                    ytmusic::album_tracks_from_browse_id(&ytm, album_id).await,
                ));
            }
            let id = album_id.strip_prefix(DEEZER_RELEASE).unwrap_or(album_id);
            let (owner, main, songs) = deezer::album_credits_from_id(&self.http, id)
                .await
                .map_err(|err| err.to_string())?;
            let mut titles: Vec<String> = Vec::with_capacity(songs.len() + 1);
            titles.push(name.to_string());
            titles.extend(songs.iter().map(|song| song.name.clone()));
            if !credited_release(artist, &owner, &main, &titles) {
                return Ok(None);
            }
            Ok(Some(songs))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use downtify_db::{DatabaseSettings, Db};

    /// A reader whose answers the test decides.
    #[derive(Default)]
    struct FakeTracks {
        reads: Mutex<Vec<String>>,
        tracks: HashMap<String, Vec<Song>>,
        not_own: Vec<String>,
        failing: Vec<String>,
    }

    impl ReleaseTracks for FakeTracks {
        fn read<'a>(
            &'a self,
            album_id: &'a str,
            _name: &'a str,
            _artist: &'a str,
        ) -> TracklistFuture<'a> {
            Box::pin(async move {
                self.reads.lock().unwrap().push(album_id.to_string());
                if self.failing.iter().any(|id| id == album_id) {
                    return Err("boom".to_string());
                }
                if self.not_own.iter().any(|id| id == album_id) {
                    return Ok(None);
                }
                Ok(Some(self.tracks.get(album_id).cloned().unwrap_or_default()))
            })
        }
    }

    fn track(name: &str) -> Song {
        Song {
            name: name.to_string(),
            artists: vec!["Someone".to_string()],
            duration: 180,
            ..Song::default()
        }
    }

    fn watch(id: i64, name: &str) -> MonitoredPlaylist {
        MonitoredPlaylist {
            id,
            spotify_id: "artist:1".into(),
            name: name.into(),
            url: "https://music.youtube.com/channel/UC1".into(),
            interval_minutes: 1440,
            enabled: true,
            last_checked: None,
            last_track_count: 0,
            created_at: "2026-01-01T00:00:00Z".into(),
            user_id: 1,
            kind: crate::watch::KIND_ARTIST.into(),
            release_types: "album,single,ep".into(),
            new_only: false,
            baseline_pending: false,
            deezer_id: String::new(),
            musicbrainz_id: String::new(),
            musicbrainz_kinds: None,
        }
    }

    /// A catalogue over a scratch SQLite database, dropped with the returned
    /// directory. A watch row is added first: the catalogue's rows carry a
    /// foreign key to `monitored_playlists`.
    async fn catalogue(tag: &str) -> (std::path::PathBuf, ArtistCatalogue) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-monitor-inventory-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = crate::store::MonitorStore::new(db.clone());
        store.ensure_schema().await.unwrap();
        store
            .add_playlist(
                "artist:1",
                "Someone",
                "https://music.youtube.com/channel/UC1",
                1440,
                crate::watch::KIND_ARTIST,
                crate::watch::ALL_RELEASE_TYPES,
                false,
                1,
            )
            .await
            .unwrap();
        let catalogue = ArtistCatalogue::new(db);
        catalogue.ensure_schema().await.unwrap();
        (dir, catalogue)
    }

    fn release(album_id: &str, name: &str) -> Value {
        json!({"album_id": album_id, "name": name, "release_type": "Album"})
    }

    #[tokio::test]
    async fn every_unkept_release_is_read_once_from_the_quickest_catalogue() {
        let (dir, catalogue) = catalogue("reads").await;
        catalogue
            .record(
                1,
                &[
                    release("ytm-album", "First"),
                    release("deezer:9", "First"),
                    release("ytm-single", "Second"),
                    release("ytm-kept", "Third"),
                    release("ytm-guest", "Fourth"),
                ],
            )
            .await
            .unwrap();
        catalogue
            .store_tracks(
                1,
                "ytm-kept",
                &[json!({"name": "Kept", "artists": ["Someone"], "duration": 100})],
            )
            .await
            .unwrap();
        catalogue.set_not_own(1, "ytm-guest").await.unwrap();

        let mut fake = FakeTracks::default();
        fake.tracks
            .insert("deezer:9".to_string(), vec![track("One"), track("Two")]);
        fake.tracks
            .insert("ytm-single".to_string(), vec![track("Solo")]);

        let result = take_inventory(&catalogue, &fake, &watch(1, "Someone"), None, None)
            .await
            .unwrap();

        assert_eq!(result["checked"], 2);
        assert_eq!(result["failed"], 0);
        assert_eq!(result["total"], 2);
        // "First" is read from Deezer (quickest), not YouTube Music.
        assert_eq!(
            *fake.reads.lock().unwrap(),
            vec!["deezer:9".to_string(), "ytm-single".to_string()],
        );

        let kept = catalogue.tracks(1).await.unwrap();
        assert_eq!(kept["deezer:9"].len(), 2);
        assert_eq!(kept["ytm-single"][0].name, "Solo");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_release_that_is_not_the_artists_own_is_marked() {
        let (dir, catalogue) = catalogue("not-own").await;
        catalogue
            .record(1, &[release("deezer:9", "Guest Spot")])
            .await
            .unwrap();

        let fake = FakeTracks {
            not_own: vec!["deezer:9".to_string()],
            ..Default::default()
        };
        let result = take_inventory(&catalogue, &fake, &watch(1, "Someone"), None, None)
            .await
            .unwrap();

        assert_eq!(result["checked"], 1);
        assert!(catalogue.rows(1).await.unwrap()[0].not_own);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_failed_read_is_left_for_the_next_check() {
        let (dir, catalogue) = catalogue("failed").await;
        catalogue
            .record(1, &[release("ytm-album", "First")])
            .await
            .unwrap();

        let fake = FakeTracks {
            failing: vec!["ytm-album".to_string()],
            ..Default::default()
        };
        let result = take_inventory(&catalogue, &fake, &watch(1, "Someone"), None, None)
            .await
            .unwrap();

        assert_eq!(result["checked"], 0);
        assert_eq!(result["failed"], 1);
        assert!(catalogue.tracks(1).await.unwrap().is_empty());
        // Nothing was marked, so it is read again next time.
        assert!(!catalogue.rows(1).await.unwrap()[0].not_own);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn progress_hears_each_release_and_stop_ends_the_pass() {
        let (dir, catalogue) = catalogue("progress").await;
        catalogue
            .record(1, &[release("ytm-a", "First"), release("ytm-b", "Second")])
            .await
            .unwrap();

        let fake = FakeTracks::default();
        let calls = Mutex::new(Vec::new());
        let progress = |done, total| calls.lock().unwrap().push((done, total));
        take_inventory(
            &catalogue,
            &fake,
            &watch(1, "Someone"),
            Some(&progress),
            None,
        )
        .await
        .unwrap();
        assert_eq!(*calls.lock().unwrap(), vec![(1, 2), (2, 2)]);

        let stop = || true;
        let result = take_inventory(&catalogue, &fake, &watch(1, "Someone"), None, Some(&stop))
            .await
            .unwrap();
        assert_eq!(result["total"], 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deezer_release_is_the_artists_own_unless_a_title_names_a_guest() {
        let main = vec!["Drake".to_string(), "PARTYNEXTDOOR".to_string()];
        // Credited to the artist, or to nobody.
        assert!(credited_release(
            "Drake",
            "Drake",
            &[],
            &["Take Care".into()]
        ));
        assert!(credited_release("Drake", "", &[], &["Take Care".into()]));
        // A joint release they are a Main contributor to.
        assert!(credited_release(
            "Drake",
            "PARTYNEXTDOOR",
            &main,
            &["$ome $exy $ongs 4 U".into()],
        ));
        // A guest spot: not a Main contributor.
        assert!(!credited_release(
            "Drake",
            "Someone Else",
            &["Someone Else".into()],
            &["Not Mine".into()],
        ));
        // A guest spot: a Main contributor, but a title names them as a guest.
        assert!(!credited_release(
            "Drake",
            "Someone Else",
            &["Someone Else".into(), "Drake".into()],
            &["Not Mine (feat. Drake)".into()],
        ));
    }

    #[test]
    fn a_guest_name_must_stand_on_its_own() {
        assert!(names_guest("Drake", "Song (feat. Drake)"));
        assert!(names_guest("Drake", "Song feat. Drake"));
        // A longer word that merely contains the name is not the name.
        assert!(!names_guest("Drake", "Song (feat. Drakes)"));
        // A credit past the closing bracket does not reach it.
        assert!(!names_guest("Drake", "Song (feat. Someone) [Drake]"));
        assert!(!names_guest("", "Song (feat. Drake)"));
    }

    #[test]
    fn the_tracklist_order_prefers_deezer_and_puts_unknown_sources_last() {
        assert_eq!(tracklist_rank("deezer"), 0);
        assert_eq!(tracklist_rank("youtube"), 1);
        assert_eq!(tracklist_rank("musicbrainz"), 2);
        assert_eq!(tracklist_rank("somewhere"), 3);
    }
}
