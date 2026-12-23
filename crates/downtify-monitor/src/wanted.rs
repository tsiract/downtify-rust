//! The Wanted list: what the artist watches still miss, across artists
//! (`API-13-27`, `RG-STEP-08`).
//!
//! [`wanted_view`] gathers, per enabled artist watch (an admin's view covers
//! every watch, a user's only their own), the releases the watch downloads that
//! the library only partly has or lacks, with the tracks missing in total. It
//! reads what the last sweep and "Check what I have" kept; nothing is fetched.
//! A release whose tracklist was never read counts as unchecked (`checked`
//! false), even when the catalogue lists a track count: it may well be in the
//! library. Only checked releases add to the missing tracks. Announced releases
//! the watches download on their release day are listed too (`state`
//! `upcoming`, soonest first, after the rest); they add nothing to the missing
//! tracks. An artist with nothing wanted and nothing unread is left out.
//!
//! [`artist_releases`] is the single-watch half: the whole catalogue an artist
//! watch lists, from its last check, one row per release with what the library
//! has of it. [`wanted_view`] is built on top of it, exactly as the Python
//! `wanted_view` is built on `monitor_routes.artist_releases`.
//!
//! This ports `artist_releases` from `downtify/web/routes/monitor.py` and
//! `scoped_artist_watches` / `wanted_view` from `downtify/web/routes/wanted.py`.

use std::collections::HashSet;

use serde_json::{Value, json};

use downtify_db::Result as DbResult;
use downtify_sources::musicbrainz;

use crate::artist_catalogue::{
    ArtistCatalogue, LibrarySongs, catalogue_view, counts, library_have, missing,
    upcoming_releases, wanted_releases, watch_kinds,
};
use crate::store::MonitorStore;
use crate::watch::{ALL_RELEASE_TYPES, KIND_ARTIST, MonitoredPlaylist};

/// The enabled artist watches a request may see: all of them for an admin,
/// only the caller's own otherwise (the Python `scoped_artist_watches`).
pub async fn artist_watches(
    store: &MonitorStore,
    admin: bool,
    user_id: i64,
) -> DbResult<Vec<MonitoredPlaylist>> {
    let scope = if admin { None } else { Some(user_id) };
    Ok(store
        .list_playlists(scope)
        .await?
        .into_iter()
        .filter(|watch| watch.kind == KIND_ARTIST && watch.enabled)
        .collect())
}

/// An artist watch's whole catalogue, from its last check: one row per release
/// with what the library has of it (`state`: complete, partly, missing,
/// skipped, not_watched, off, not_own), plus the watch's MusicBrainz release
/// kinds (the Python `artist_releases`).
///
/// *songs* is the library listing the releases are counted against (the same
/// index for every watch in one [wanted_view] pass); *inventory* is the watch's
/// "Check what I have" state, *checking* whether a check is running right now.
pub async fn artist_releases(
    store: &MonitorStore,
    catalogue: &ArtistCatalogue,
    watch: &MonitoredPlaylist,
    settings: &Value,
    songs: Option<&dyn LibrarySongs>,
    inventory: Option<Value>,
    checking: bool,
) -> DbResult<Value> {
    let kinds = watch_kinds(watch, settings);
    let kept = catalogue.tracks(watch.id).await?;
    let recorded = store.releases().counts(watch.id).await?;
    let files = store.releases().files(watch.id).await?;
    let have = library_have(&kept, songs, &recorded, Some(&files));
    let types = release_types(watch);
    let releases = catalogue_view(
        &catalogue.rows(watch.id).await?,
        &have,
        &catalogue.seen(watch.id).await?,
        &types,
        &kinds,
        None,
    );

    let kind_names: Vec<Value> = musicbrainz::KINDS
        .iter()
        .filter(|(_, value)| kinds.contains(*value))
        .map(|(name, _)| Value::from(*name))
        .collect();
    let available_kinds: Vec<Value> = musicbrainz::KINDS
        .iter()
        .map(|(name, _)| Value::from(*name))
        .collect();

    Ok(json!({
        "watch": watch.to_dict(),
        "kinds": kind_names,
        "kinds_default": watch.musicbrainz_kinds.is_none(),
        "available_kinds": available_kinds,
        "musicbrainz": setting_flag(settings, "artist_watch_musicbrainz"),
        "releases": releases,
        "counts": counts(&releases),
        "inventory": normalize_inventory(inventory),
        "missing": missing(&releases),
        "checking": checking,
    }))
}

/// The wanted releases of *watches*, grouped by artist (by name). See the
/// module docs; *checking* answers whether each watch's check is running now.
///
/// The library (*songs*) is read once, before the loop, for every watch.
pub async fn wanted_view(
    store: &MonitorStore,
    catalogue: &ArtistCatalogue,
    watches: &[MonitoredPlaylist],
    settings: &Value,
    songs: Option<&dyn LibrarySongs>,
    checking: &(dyn Fn(i64) -> bool + Send + Sync),
) -> DbResult<Value> {
    let mut artists: Vec<Value> = Vec::new();
    for watch in watches {
        let view = artist_releases(
            store,
            catalogue,
            watch,
            settings,
            songs,
            None,
            checking(watch.id),
        )
        .await?;
        let kept: HashSet<String> = catalogue.tracks(watch.id).await?.into_keys().collect();
        let view_releases = view["releases"].as_array().cloned().unwrap_or_default();

        let releases: Vec<Value> = wanted_releases(&view_releases)
            .into_iter()
            .map(|release| {
                let checked = has_kept(&release, &kept);
                with_checked(release, checked)
            })
            .collect();
        let coming: Vec<Value> = upcoming_releases(&view_releases)
            .into_iter()
            .map(|release| with_checked(release, true))
            .collect();

        let checked_wanted: Vec<Value> = view_releases
            .iter()
            .filter(|release| wanted_of(release) && has_kept(release, &kept))
            .cloned()
            .collect();
        let mut gap = view["missing"].as_object().cloned().unwrap_or_default();
        if let Some(fields) = missing(&checked_wanted).as_object() {
            for (key, value) in fields {
                gap.insert(key.clone(), value.clone());
            }
        }
        if let Some(unread) = view["missing"].get("unread") {
            gap.insert("unread".to_string(), unread.clone());
        }

        let unchecked = releases
            .iter()
            .filter(|release| !release["checked"].as_bool().unwrap_or(false))
            .count();
        let unread = gap.get("unread").and_then(Value::as_i64).unwrap_or(0);
        if releases.is_empty() && coming.is_empty() && unread == 0 {
            continue;
        }

        let mut all: Vec<Value> = releases.clone();
        all.extend(coming.iter().cloned());
        artists.push(json!({
            "watch": view["watch"],
            "releases": all,
            "upcoming": coming.len(),
            "missing": gap,
            "unchecked": unchecked,
            "checking": view["checking"],
        }));
    }
    artists.sort_by(|left, right| {
        let left = artist_name(left).to_lowercase();
        let right = artist_name(right).to_lowercase();
        left.cmp(&right)
    });

    let tracks: i64 = artists.iter().map(|a| gap_of(a, "tracks")).sum();
    let releases: i64 = artists.iter().map(|a| gap_of(a, "releases")).sum();
    let unchecked_releases: i64 = artists
        .iter()
        .map(|a| a["unchecked"].as_i64().unwrap_or(0))
        .sum();
    let upcoming: i64 = artists
        .iter()
        .map(|a| a["upcoming"].as_i64().unwrap_or(0))
        .sum();
    let unchecked_artists = artists
        .iter()
        .filter(|a| a["unchecked"].as_i64().unwrap_or(0) != 0)
        .count();

    Ok(json!({
        "artists": artists,
        "totals": {
            "tracks": tracks,
            "releases": releases,
            "artists": artists.len(),
            "unchecked": unchecked_artists,
            "unchecked_releases": unchecked_releases,
            "upcoming": upcoming,
        },
    }))
}

/// The release types a watch downloads (`ALL_RELEASE_TYPES` when it names
/// none).
fn release_types(watch: &MonitoredPlaylist) -> HashSet<String> {
    let raw = if watch.release_types.is_empty() {
        ALL_RELEASE_TYPES
    } else {
        &watch.release_types
    };
    raw.split(',')
        .filter(|kind| !kind.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether any of a release's `album_ids` has a kept tracklist.
fn has_kept(release: &Value, kept: &HashSet<String>) -> bool {
    release
        .get("album_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|album_id| {
            album_id
                .as_str()
                .is_some_and(|album_id| kept.contains(album_id))
        })
}

/// *release* with `checked` added.
fn with_checked(mut release: Value, checked: bool) -> Value {
    if let Some(map) = release.as_object_mut() {
        map.insert("checked".to_string(), Value::from(checked));
    }
    release
}

fn wanted_of(release: &Value) -> bool {
    release
        .get("wanted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `dict(inventories.get(id) or {}) or None`: an absent or empty state is a
/// JSON `null`.
fn normalize_inventory(inventory: Option<Value>) -> Value {
    match inventory {
        Some(Value::Object(fields)) if !fields.is_empty() => Value::Object(fields),
        _ => Value::Null,
    }
}

fn artist_name(artist: &Value) -> String {
    artist["watch"]["name"].as_str().unwrap_or("").to_string()
}

fn gap_of(artist: &Value, key: &str) -> i64 {
    artist["missing"]
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// Python truthiness of a settings value: `bool(value)`.
fn setting_flag(settings: &Value, key: &str) -> bool {
    truthy(settings.get(key).unwrap_or(&Value::Null))
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{ALL_RELEASE_TYPES, KIND_PLAYLIST};
    use downtify_db::{DatabaseSettings, Db};

    struct TempDb {
        dir: std::path::PathBuf,
        store: MonitorStore,
        catalogue: ArtistCatalogue,
    }

    impl TempDb {
        async fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("downtify-wanted-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
            let store = MonitorStore::new(db.clone());
            store.ensure_schema().await.unwrap();
            let catalogue = ArtistCatalogue::new(db);
            catalogue.ensure_schema().await.unwrap();
            TempDb {
                dir,
                store,
                catalogue,
            }
        }

        async fn watch(&self, key: &str, kind: &str, enabled: bool) -> i64 {
            let id = self
                .store
                .add_playlist(
                    key,
                    "Boards",
                    "https://music.youtube.com/channel/UCabc",
                    60,
                    kind,
                    ALL_RELEASE_TYPES,
                    false,
                    0,
                )
                .await
                .unwrap()
                .id;
            if !enabled {
                self.store
                    .update_playlist(
                        id,
                        &crate::store::WatchUpdate {
                            enabled: Some(false),
                            ..crate::store::WatchUpdate::default()
                        },
                    )
                    .await
                    .unwrap();
            }
            id
        }

        async fn load(&self, id: i64) -> MonitoredPlaylist {
            self.store.get_playlist(id).await.unwrap().unwrap()
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn no_checking(_id: i64) -> bool {
        false
    }

    #[tokio::test]
    async fn only_enabled_artist_watches_are_scoped() {
        let temp = TempDb::new("scope").await;
        let artist = temp.watch("a", KIND_ARTIST, true).await;
        temp.watch("b", KIND_ARTIST, false).await;
        temp.watch("c", KIND_PLAYLIST, true).await;
        let watches = artist_watches(&temp.store, true, 0).await.unwrap();
        assert_eq!(watches.len(), 1);
        assert_eq!(watches[0].id, artist);
    }

    #[tokio::test]
    async fn an_artist_releases_view_lists_kinds_and_states() {
        let temp = TempDb::new("releases").await;
        let id = temp.watch("a", KIND_ARTIST, true).await;
        temp.catalogue
            .record(id, &[json!({"album_id": "album-1", "name": "Album"})])
            .await
            .unwrap();
        let watch = temp.load(id).await;

        let view = artist_releases(
            &temp.store,
            &temp.catalogue,
            &watch,
            &json!({}),
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(view["kinds_default"], json!(true));
        assert_eq!(view["inventory"], Value::Null);
        assert_eq!(view["releases"][0]["state"], json!("missing"));
        assert_eq!(view["missing"]["tracks"], json!(0));
        assert_eq!(view["missing"]["unread"], json!(1));
        assert_eq!(view["counts"]["missing"], json!(1));
        // The default kinds are the two the watch lets in.
        assert_eq!(view["kinds"], json!(["mixtape", "soundtrack"]));
        assert_eq!(view["available_kinds"].as_array().unwrap().len(), 7);
    }

    #[tokio::test]
    async fn the_wanted_view_skips_artists_with_nothing_missing() {
        let temp = TempDb::new("nothing").await;
        let id = temp.watch("a", KIND_ARTIST, true).await;
        // The watch follows albums only; the catalogue lists an EP.
        temp.store
            .update_playlist(
                id,
                &crate::store::WatchUpdate {
                    release_types: Some("album".to_string()),
                    ..crate::store::WatchUpdate::default()
                },
            )
            .await
            .unwrap();
        temp.catalogue
            .record(
                id,
                &[json!({"album_id": "album-1", "name": "Album", "release_type": "ep"})],
            )
            .await
            .unwrap();
        let watches = artist_watches(&temp.store, true, 0).await.unwrap();
        let view = wanted_view(
            &temp.store,
            &temp.catalogue,
            &watches,
            &json!({"artist_watch_musicbrainz": true}),
            None,
            &no_checking,
        )
        .await
        .unwrap();
        // The EP is not watched and nothing is unread: the artist is left out.
        assert!(view["artists"].as_array().unwrap().is_empty());
        assert_eq!(view["totals"]["artists"], json!(0));
        assert_eq!(view["totals"]["tracks"], json!(0));
        assert_eq!(view["totals"]["unchecked_releases"], json!(0));
    }

    #[tokio::test]
    async fn an_unread_wanted_release_counts_as_unchecked() {
        let temp = TempDb::new("unchecked").await;
        let watch = temp.watch("a", KIND_ARTIST, true).await;
        temp.catalogue
            .record(
                watch,
                &[json!({"album_id": "album-1", "name": "Album", "release_type": "album"})],
            )
            .await
            .unwrap();
        let watches = artist_watches(&temp.store, true, 0).await.unwrap();
        let view = wanted_view(
            &temp.store,
            &temp.catalogue,
            &watches,
            &json!({}),
            None,
            &no_checking,
        )
        .await
        .unwrap();
        let artist = &view["artists"][0];
        assert_eq!(artist["unchecked"], json!(1));
        assert_eq!(artist["releases"][0]["checked"], json!(false));
        assert_eq!(view["totals"]["unchecked"], json!(1));
        assert_eq!(view["totals"]["unchecked_releases"], json!(1));
        // Unread: no gap yet.
        assert_eq!(view["totals"]["tracks"], json!(0));
        assert_eq!(artist["missing"]["unread"], json!(1));
    }

    #[tokio::test]
    async fn a_checked_release_reports_its_gap() {
        let temp = TempDb::new("gap").await;
        let watch = temp.watch("a", KIND_ARTIST, true).await;
        temp.catalogue
            .record(watch, &[json!({"album_id": "album-1", "name": "Album"})])
            .await
            .unwrap();
        // The tracklist was read: 5 tracks, 2 of them kept and found.
        temp.catalogue
            .store_tracks(
                watch,
                "album-1",
                &[
                    json!({"name": "One", "artists": ["Boards"], "duration": 200.0}),
                    json!({"name": "Two"}),
                    json!({"name": "Three"}),
                    json!({"name": "Four"}),
                    json!({"name": "Five"}),
                ],
            )
            .await
            .unwrap();
        // The watch recorded two of the tracks.
        temp.store
            .releases()
            .record(watch, "album-1", 1, "one", "one.mp3")
            .await
            .unwrap();
        temp.store
            .releases()
            .record(watch, "album-1", 2, "two", "two.mp3")
            .await
            .unwrap();

        let watches = artist_watches(&temp.store, true, 0).await.unwrap();
        let view = wanted_view(
            &temp.store,
            &temp.catalogue,
            &watches,
            &json!({}),
            None,
            &no_checking,
        )
        .await
        .unwrap();
        let artist = &view["artists"][0];
        assert_eq!(artist["releases"][0]["checked"], json!(true));
        assert_eq!(artist["unchecked"], json!(0));
        // 5 total, 2 kept: 3 missing, counted on the one checked release.
        assert_eq!(view["totals"]["tracks"], json!(3));
        assert_eq!(view["totals"]["releases"], json!(1));
    }

    #[tokio::test]
    async fn an_upcoming_release_is_listed_after_the_rest() {
        let temp = TempDb::new("upcoming").await;
        let watch = temp.watch("a", KIND_ARTIST, true).await;
        temp.catalogue
            .record(
                watch,
                &[
                    json!({"album_id": "here", "name": "Here", "release_type": "album"}),
                    json!({
                        "album_id": "soon",
                        "name": "Soon",
                        "release_type": "album",
                        "release_date": "2999-01-01",
                    }),
                ],
            )
            .await
            .unwrap();
        let watches = artist_watches(&temp.store, true, 0).await.unwrap();
        let view = wanted_view(
            &temp.store,
            &temp.catalogue,
            &watches,
            &json!({}),
            None,
            &no_checking,
        )
        .await
        .unwrap();
        let artist = &view["artists"][0];
        assert_eq!(artist["upcoming"], json!(1));
        let releases = artist["releases"].as_array().unwrap();
        assert_eq!(releases.last().unwrap()["id"], json!("soon"));
        assert_eq!(releases.last().unwrap()["checked"], json!(true));
        assert_eq!(view["totals"]["upcoming"], json!(1));
    }

    #[tokio::test]
    async fn the_checking_flag_is_carried_through() {
        let temp = TempDb::new("checking").await;
        let watch = temp.watch("a", KIND_ARTIST, true).await;
        temp.catalogue
            .record(watch, &[json!({"album_id": "album-1", "name": "Album"})])
            .await
            .unwrap();
        let watches = artist_watches(&temp.store, true, 0).await.unwrap();
        let view = wanted_view(
            &temp.store,
            &temp.catalogue,
            &watches,
            &json!({}),
            None,
            &|_| true,
        )
        .await
        .unwrap();
        assert_eq!(view["artists"][0]["checking"], json!(true));
    }

    #[tokio::test]
    async fn artists_are_sorted_by_name() {
        let temp = TempDb::new("sorted").await;
        for (key, name) in [("b", "Zebra"), ("a", "apple")] {
            let id = temp
                .store
                .add_playlist(
                    key,
                    name,
                    "https://music.youtube.com/channel/UCabc",
                    60,
                    KIND_ARTIST,
                    ALL_RELEASE_TYPES,
                    false,
                    0,
                )
                .await
                .unwrap()
                .id;
            temp.catalogue
                .record(id, &[json!({"album_id": "album-1", "name": "Album"})])
                .await
                .unwrap();
        }
        let watches = artist_watches(&temp.store, true, 0).await.unwrap();
        let view = wanted_view(
            &temp.store,
            &temp.catalogue,
            &watches,
            &json!({}),
            None,
            &no_checking,
        )
        .await
        .unwrap();
        let names: Vec<&str> = view["artists"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["watch"]["name"].as_str().unwrap())
            .collect();
        // "apple" before "Zebra": casefolded.
        assert_eq!(names, vec!["apple", "Zebra"]);
    }
}
