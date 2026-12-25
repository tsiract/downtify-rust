//! What Downtify's folders hold besides library songs (`TA-208`).
//!
//! The Rust home of `downtify/library/storage_scan.py`: it walks the
//! folders Downtify writes to - the downloads folder, slskd's folder and
//! the dedicated lyrics folder - once, and sorts every file into a kind
//! ([`KINDS`]), so the library usage page can say what else takes room and
//! what is safe to clean up:
//!
//! * *leftovers* - temporary files an interrupted download, conversion or
//!   library upgrade left behind ([`is_temporary`]), only once they are
//!   older than [`LEFTOVER_MIN_AGE`] (a younger one may be in use);
//! * *orphans* - sidecars whose song is gone: an `.lrc` with no audio file
//!   of the same name beside it (or, in the lyrics folder, no library song
//!   at its path) and an album `cover.jpg` in a folder with no audio file
//!   and no playlist left.
//!
//! Nothing is deleted. `GET /api/library/usage/scan` runs it and keeps the
//! result for a few minutes.

use std::collections::{BTreeMap, HashSet};
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::library_context::{
    AUDIO_EXTENSIONS, IMAGE_EXTENSIONS, PODCASTS_DIRNAME, UPGRADE_STAGING_MARKER, VIDEO_EXTENSIONS,
};

/// Every kind a file is sorted into.
pub const KINDS: [&str; 9] = [
    "audio",
    "music_videos",
    "podcasts",
    "lyrics",
    "images",
    "playlists",
    "metadata",
    "temporary",
    "other",
];
/// A temporary file younger than this may still be written to.
pub const LEFTOVER_MIN_AGE: f64 = 3600.0;
/// How many leftovers / orphans are listed by name (biggest first).
pub const EXAMPLES: usize = 50;
/// Saved artist photos, banners and profiles (`.metadata/...`).
pub const METADATA_DIRNAME: &str = ".metadata";
/// Playlist files (`.m3u`, `.m3u8`).
pub const PLAYLIST_EXTENSIONS: [&str; 2] = [".m3u", ".m3u8"];
/// The album cover Downtify saves next to a downloaded album.
pub const ALBUM_COVER_FILENAME: &str = "cover.jpg";

fn temporary_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // yt-dlp's partial downloads and fragments (`.part`,
        // `.part-Frag3`), its resume notes (`.ytdl`), ffmpeg's
        // `name.temp.mp3` while it converts, and the `.tmp` of atomic
        // writes.
        Regex::new(r"(?i)(\.part(-frag\d+)?|\.ytdl|\.tmp|\.temp(\.\w{1,5})?)$")
            .expect("temporary-file regex")
    })
}

/// Whether `name` is a file only ever meant to exist for a while.
pub fn is_temporary(name: &str) -> bool {
    name.contains(UPGRADE_STAGING_MARKER) || temporary_re().is_match(name)
}

/// One folder to walk: `id` names it, `skip` are folders inside it walked
/// on their own (or not at all).
#[derive(Clone, Debug)]
pub struct Folder {
    pub id: String,
    pub path: PathBuf,
    pub skip: Vec<PathBuf>,
}

impl Folder {
    pub fn new(id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
            skip: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub fn with_skip(id: impl Into<String>, path: impl Into<PathBuf>, skip: Vec<PathBuf>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
            skip,
        }
    }
}

struct Item {
    rel: String,
    name: String,
    size: i64,
    mtime: f64,
    /// `(device, inode)`, and how many names the file has: a music video
    /// several songs share is one file under several names.
    same_file: (u64, u64),
    links: u64,
}

struct Tally {
    files: i64,
    bytes: i64,
    kinds: BTreeMap<&'static str, (i64, i64)>,
    linked: HashSet<(u64, u64)>,
}

impl Tally {
    fn new() -> Self {
        Self {
            files: 0,
            bytes: 0,
            kinds: BTreeMap::new(),
            linked: HashSet::new(),
        }
    }

    fn add(&mut self, kind: &'static str, item: &Item) {
        if item.links > 1 && item.same_file.1 != 0 {
            // A hard link takes room once, whatever its names.
            if self.linked.contains(&item.same_file) {
                return;
            }
            self.linked.insert(item.same_file);
        }
        self.files += 1;
        self.bytes += item.size;
        let entry = self.kinds.entry(kind).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += item.size;
    }
}

/// `(folder relative to root, files)` for every folder under `root`,
/// symlinks not followed.
fn walk(root: &Path, skip: &[PathBuf]) -> Vec<(String, Vec<Item>)> {
    let mut out: Vec<(String, Vec<Item>)> = Vec::new();
    let mut pending: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        let rel_dir = if current.as_path() == root {
            String::new()
        } else {
            match current.strip_prefix(root) {
                Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            }
        };
        let mut files: Vec<Item> = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else { continue };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                if !skip.contains(&path) {
                    pending.push(path);
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{rel_dir}/{name}")
            };
            files.push(Item {
                rel,
                name,
                size: meta.len() as i64,
                mtime: mtime_seconds(&meta),
                same_file: (meta.dev(), meta.ino()),
                links: meta.nlink(),
            });
        }
        out.push((rel_dir, files));
    }
    out
}

fn mtime_seconds(meta: &Metadata) -> f64 {
    meta.mtime() as f64 + meta.mtime_nsec() as f64 / 1_000_000_000.0
}

/// Python's `os.path.splitext`.
fn splitext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

fn suffix_lower(name: &str) -> String {
    splitext(name).1.to_lowercase()
}

fn stem(name: &str) -> &str {
    splitext(name).0
}

fn kind_of(folder_rel: &str, item: &Item, is_downloads: bool) -> &'static str {
    if is_temporary(&item.name) {
        return "temporary";
    }
    let top = folder_rel.split('/').next().unwrap_or("");
    if is_downloads && top == PODCASTS_DIRNAME {
        return "podcasts";
    }
    if top == METADATA_DIRNAME {
        return "metadata";
    }
    let suffix = suffix_lower(&item.name);
    let has = |set: &[&str]| set.contains(&suffix.as_str());
    if has(&AUDIO_EXTENSIONS) {
        return "audio";
    }
    if has(&VIDEO_EXTENSIONS) {
        // The only videos Downtify saves are songs' music videos.
        return "music_videos";
    }
    if suffix == ".lrc" {
        return "lyrics";
    }
    if has(&IMAGE_EXTENSIONS) {
        return "images";
    }
    if has(&PLAYLIST_EXTENSIONS) {
        return "playlists";
    }
    "other"
}

struct FoundItem {
    folder: String,
    file: String,
    bytes: i64,
    kind: String,
    modified: i64,
}

struct Found {
    files: i64,
    bytes: i64,
    by_kind: BTreeMap<String, i64>,
    items: Vec<FoundItem>,
}

impl Found {
    fn new() -> Self {
        Self {
            files: 0,
            bytes: 0,
            by_kind: BTreeMap::new(),
            items: Vec::new(),
        }
    }

    fn add(&mut self, folder: &str, item: &Item, kind: &str) {
        self.files += 1;
        self.bytes += item.size;
        *self.by_kind.entry(kind.to_string()).or_insert(0) += 1;
        self.items.push(FoundItem {
            folder: folder.to_string(),
            file: item.rel.clone(),
            bytes: item.size,
            kind: kind.to_string(),
            modified: item.mtime as i64,
        });
    }

    fn report(&self) -> Value {
        let mut largest: Vec<&FoundItem> = self.items.iter().collect();
        largest.sort_by(|a, b| {
            (-a.bytes, a.folder.as_str(), a.file.as_str()).cmp(&(
                -b.bytes,
                b.folder.as_str(),
                b.file.as_str(),
            ))
        });
        let examples: Vec<Value> = largest
            .iter()
            .take(EXAMPLES)
            .map(|i| {
                json!({
                    "folder": i.folder,
                    "file": i.file,
                    "bytes": i.bytes,
                    "kind": i.kind,
                    "modified": i.modified,
                })
            })
            .collect();
        let mut by_kind: Map<String, Value> = Map::new();
        for (kind, count) in &self.by_kind {
            by_kind.insert(kind.clone(), json!(count));
        }
        json!({
            "files": self.files,
            "bytes": self.bytes,
            "by_kind": by_kind,
            "examples": examples,
        })
    }
}

/// The sidecars in one folder whose song is gone.
///
/// In the lyrics folder (`library_stems` given) an `.lrc` belongs to the
/// library song at its own path; elsewhere, to the audio beside it.
fn orphans_in<'a>(
    folder_rel: &str,
    files: &'a [Item],
    library_stems: Option<&HashSet<String>>,
) -> Vec<(&'a Item, &'static str)> {
    let mut stems: HashSet<&str> = HashSet::new();
    for item in files {
        if AUDIO_EXTENSIONS.contains(&suffix_lower(&item.name).as_str())
            && !is_temporary(&item.name)
        {
            stems.insert(stem(&item.name));
        }
    }
    let playlists = files
        .iter()
        .any(|i| PLAYLIST_EXTENSIONS.contains(&suffix_lower(&i.name).as_str()));
    let mut found: Vec<(&Item, &'static str)> = Vec::new();
    for item in files {
        let suffix = suffix_lower(&item.name);
        if suffix == ".lrc" {
            match library_stems {
                Some(known) => {
                    if !known.contains(stem(&item.rel)) {
                        found.push((item, "lyrics"));
                    }
                }
                None => {
                    if !stems.contains(stem(&item.name)) {
                        found.push((item, "lyrics"));
                    }
                }
            }
        } else if library_stems.is_none()
            && item.name == ALBUM_COVER_FILENAME
            && stems.is_empty()
            && !playlists
            && !folder_rel.is_empty()
        {
            found.push((item, "cover"));
        }
    }
    found
}

/// Walk `folders` (and the `lyrics` folder, whose `.lrc` files belong to
/// the library songs at `library_stems` - their library paths without the
/// extension).
///
/// `folders` lists what each holds (`{id, path, files, bytes, kinds:
/// {kind: {files, bytes}}}`); `leftovers` and `orphans` count what could
/// go, biggest first.
pub fn scan_folders(
    folders: &[Folder],
    lyrics: Option<&Folder>,
    library_stems: &[String],
    now: Option<f64>,
) -> Value {
    let moment = now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    });
    let stems: HashSet<String> = library_stems.iter().cloned().collect();
    let mut leftovers = Found::new();
    let mut orphans = Found::new();
    let mut report: Vec<Value> = Vec::new();

    let mut walks: Vec<(&Folder, Option<&HashSet<String>>)> =
        folders.iter().map(|folder| (folder, None)).collect();
    if let Some(lyrics_folder) = lyrics {
        walks.push((lyrics_folder, Some(&stems)));
    }

    let started = Instant::now();
    for (folder, owned) in walks {
        let mut tally = Tally::new();
        let is_downloads = folder.id == "downloads";
        for (folder_rel, files) in walk(&folder.path, &folder.skip) {
            for item in &files {
                let kind = kind_of(&folder_rel, item, is_downloads);
                tally.add(kind, item);
                if kind == "temporary" && moment - item.mtime >= LEFTOVER_MIN_AGE {
                    leftovers.add(&folder.id, item, "temporary");
                }
            }
            let top = folder_rel.split('/').next().unwrap_or("");
            let in_podcasts = is_downloads && top == PODCASTS_DIRNAME;
            if top == METADATA_DIRNAME || in_podcasts {
                continue;
            }
            for (item, kind) in orphans_in(&folder_rel, &files, owned) {
                orphans.add(&folder.id, item, kind);
            }
        }
        let mut kinds: Map<String, Value> = Map::new();
        for (kind, (files, bytes)) in &tally.kinds {
            if *files > 0 {
                kinds.insert(kind.to_string(), json!({"files": files, "bytes": bytes}));
            }
        }
        report.push(json!({
            "id": folder.id,
            "path": folder.path.to_string_lossy(),
            "files": tally.files,
            "bytes": tally.bytes,
            "kinds": kinds,
        }));
    }

    let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    json!({
        "folders": report,
        "leftovers": leftovers.report(),
        "orphans": orphans.report(),
        "seconds": seconds,
    })
}

fn resolved(path: &Path) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(path).ok()?;
    resolved.is_dir().then_some(resolved)
}

/// `(folders, lyrics folder)` to walk: each folder once, one inside another
/// walked on its own, and the lyrics folder only when it holds none of the
/// others (`.lrc` files beside the songs are found walking the songs'
/// folders).
pub fn plan_folders(
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    lyrics_dir: Option<&Path>,
) -> (Vec<Folder>, Option<Folder>) {
    let Some(downloads) = resolved(download_dir) else {
        return (Vec::new(), None);
    };
    let mut roots: Vec<(String, PathBuf)> = vec![("downloads".to_string(), downloads.clone())];
    if let Some(slskd) = slskd_dir.and_then(resolved)
        && slskd != downloads
    {
        roots.push(("slskd".to_string(), slskd));
    }
    if let Some(lyrics) = lyrics_dir.and_then(resolved) {
        // The lyrics folder is only walked on its own when it holds none of
        // the other roots (`_inside(root, lyrics)` in the Python source).
        if !roots.iter().any(|(_, root)| root.starts_with(&lyrics)) {
            roots.push(("lyrics".to_string(), lyrics));
        }
    }

    let mut folders: Vec<Folder> = Vec::new();
    let mut lyrics_folder: Option<Folder> = None;
    for (key, path) in &roots {
        let skip: Vec<PathBuf> = roots
            .iter()
            .filter(|(name, other)| name != key && other != path && other.starts_with(path))
            .map(|(_, other)| other.clone())
            .collect();
        let folder = Folder {
            id: key.clone(),
            path: path.clone(),
            skip,
        };
        if key == "lyrics" {
            lyrics_folder = Some(folder);
        } else {
            folders.push(folder);
        }
    }
    (folders, lyrics_folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-scan-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn file(path: &Path, size: usize, age: Option<f64>) -> PathBuf {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, vec![b'x'; size]).unwrap();
        if let Some(age) = age {
            let moment = SystemTime::now() - std::time::Duration::from_secs_f64(age);
            let handle = std::fs::File::options().write(true).open(path).unwrap();
            handle.set_modified(moment).unwrap();
        }
        path.to_path_buf()
    }

    #[test]
    fn temporary_files_are_told_apart() {
        for name in [
            "Song.webm.part",
            "Song.f251.webm.part-Frag12",
            "Song.mp4.ytdl",
            "Song.temp.mp3",
            "tmpa1b2c3.tmp",
            "Song.downtify-upgrade.flac",
        ] {
            assert!(is_temporary(name), "{name} should be temporary");
        }
    }

    #[test]
    fn songs_are_not_temporary() {
        for name in ["Song.mp3", "Partition.flac", "Temperance.mp3", "cover.jpg"] {
            assert!(!is_temporary(name), "{name} should not be temporary");
        }
    }

    #[test]
    fn only_old_temporary_files_are_leftovers() {
        let temp = TempDir::new("leftovers");
        let downloads = temp.path().join("downloads");
        file(&downloads.join("Song.mp3"), 100, None);
        file(
            &downloads.join("Old.webm.part"),
            40,
            Some(LEFTOVER_MIN_AGE + 60.0),
        );
        file(&downloads.join("Busy.webm.part"), 30, None);

        let found = scan_folders(&[Folder::new("downloads", &downloads)], None, &[], None);

        assert_eq!(found["leftovers"]["files"], json!(1));
        assert_eq!(found["leftovers"]["bytes"], json!(40));
        assert_eq!(
            found["leftovers"]["examples"][0]["file"],
            json!("Old.webm.part")
        );
        let kinds = &found["folders"][0]["kinds"];
        assert_eq!(kinds["temporary"], json!({"files": 2, "bytes": 70}));
        assert_eq!(kinds["audio"], json!({"files": 1, "bytes": 100}));
    }

    #[test]
    fn sidecars_without_their_song_are_orphans() {
        let temp = TempDir::new("orphans");
        let downloads = temp.path().join("downloads");
        file(&downloads.join("Artist - Kept.mp3"), 10, None);
        file(&downloads.join("Artist - Kept.lrc"), 5, None);
        file(&downloads.join("Artist - Gone.lrc"), 7, None);
        file(&downloads.join("Album").join("Song.flac"), 10, None);
        file(&downloads.join("Album").join("cover.jpg"), 10, None);
        file(&downloads.join("Empty Album").join("cover.jpg"), 50, None);
        file(&downloads.join("Playlist").join("Playlist.m3u8"), 10, None);
        file(&downloads.join("Playlist").join("cover.jpg"), 10, None);

        let found = scan_folders(&[Folder::new("downloads", &downloads)], None, &[], None);

        let orphans = &found["orphans"];
        assert_eq!(orphans["files"], json!(2));
        assert_eq!(orphans["bytes"], json!(57));
        assert_eq!(orphans["by_kind"], json!({"cover": 1, "lyrics": 1}));
        let examples: HashSet<(String, String)> = orphans["examples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                (
                    o["file"].as_str().unwrap().to_string(),
                    o["kind"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert!(examples.contains(&("Artist - Gone.lrc".to_string(), "lyrics".to_string())));
        assert!(examples.contains(&("Empty Album/cover.jpg".to_string(), "cover".to_string())));
    }

    #[test]
    fn lyrics_in_their_own_folder_belong_to_library_paths() {
        let temp = TempDir::new("lyrics");
        let downloads = temp.path().join("downloads");
        let lyrics = temp.path().join("lyrics");
        file(&lyrics.join("Artist - Song.lrc"), 10, None);
        file(&lyrics.join("slskd").join("u").join("Track.lrc"), 10, None);
        file(&lyrics.join("Artist - Deleted.lrc"), 9, None);

        let found = scan_folders(
            &[Folder::new("downloads", &downloads)],
            Some(&Folder::new("lyrics", &lyrics)),
            &["Artist - Song".to_string(), "slskd/u/Track".to_string()],
            None,
        );

        let examples: Vec<String> = found["orphans"]["examples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["file"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(examples, vec!["Artist - Deleted.lrc".to_string()]);
        let folders = found["folders"].as_array().unwrap();
        assert_eq!(folders[folders.len() - 1]["id"], json!("lyrics"));
        assert_eq!(
            folders[folders.len() - 1]["kinds"]["lyrics"]["files"],
            json!(3)
        );
    }

    #[test]
    fn podcasts_and_saved_artist_art_are_kinds_of_their_own() {
        let temp = TempDir::new("kinds");
        let downloads = temp.path().join("downloads");
        file(
            &downloads.join("Podcasts").join("Show").join("Episode.mp3"),
            500,
            None,
        );
        file(
            &downloads
                .join(".metadata")
                .join("Artists")
                .join("A")
                .join("photo.jpg"),
            60,
            None,
        );
        file(&downloads.join("Song.mp3"), 100, None);
        file(&downloads.join("notes.txt"), 1, None);

        let found = scan_folders(&[Folder::new("downloads", &downloads)], None, &[], None);
        let folder = &found["folders"][0];

        assert_eq!(folder["files"], json!(4));
        assert_eq!(folder["bytes"], json!(661));
        assert_eq!(
            folder["kinds"],
            json!({
                "audio": {"files": 1, "bytes": 100},
                "podcasts": {"files": 1, "bytes": 500},
                "metadata": {"files": 1, "bytes": 60},
                "other": {"files": 1, "bytes": 1},
            })
        );
    }

    #[test]
    fn music_videos_are_a_kind_and_a_linked_one_takes_room_once() {
        let temp = TempDir::new("videos");
        let downloads = temp.path().join("downloads");
        file(&downloads.join("Album").join("Song.mp3"), 100, None);
        let video = file(&downloads.join("Album").join("Song-video.mp4"), 400, None);
        file(&downloads.join("Single").join("Song.mp3"), 100, None);
        // The single's song shares the album's video file (a hard link).
        std::fs::create_dir_all(downloads.join("Single")).unwrap();
        std::fs::hard_link(&video, downloads.join("Single").join("Song-video.mp4")).unwrap();
        file(&downloads.join("Live").join("Song-video.webm"), 300, None);

        let found = scan_folders(&[Folder::new("downloads", &downloads)], None, &[], None);
        let folder = &found["folders"][0];

        assert_eq!(
            folder["kinds"],
            json!({
                "audio": {"files": 2, "bytes": 200},
                "music_videos": {"files": 2, "bytes": 700},
            })
        );
        assert_eq!(folder["files"], json!(4));
        assert_eq!(folder["bytes"], json!(900));
    }

    #[test]
    fn a_folder_inside_downloads_is_walked_once() {
        let temp = TempDir::new("nested");
        let downloads = temp.path().join("downloads");
        let slskd = downloads.join("slskd");
        file(&downloads.join("Song.mp3"), 10, None);
        file(&slskd.join("user").join("Transfer.flac"), 20, None);

        let (folders, lyrics) =
            plan_folders(&downloads, Some(&slskd), Some(&temp.path().join("missing")));
        let found = scan_folders(&folders, lyrics.as_ref(), &[], None);

        assert!(lyrics.is_none());
        let folders_json = found["folders"].as_array().unwrap();
        let pairs: Vec<(String, i64)> = folders_json
            .iter()
            .map(|f| {
                (
                    f["id"].as_str().unwrap().to_string(),
                    f["bytes"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            vec![("downloads".to_string(), 10), ("slskd".to_string(), 20),]
        );
    }

    #[test]
    fn the_lyrics_folder_is_skipped_when_it_holds_the_downloads() {
        let temp = TempDir::new("lyr-holds");
        let downloads = temp.path().join("music").join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();

        let (folders, lyrics) = plan_folders(&downloads, None, Some(&temp.path().join("music")));

        assert!(lyrics.is_none());
        let ids: Vec<&str> = folders.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, vec!["downloads"]);
    }

    #[test]
    fn slskd_in_the_downloads_folder_itself_is_not_walked_twice() {
        let temp = TempDir::new("slskd-same");
        let downloads = temp.path().join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();

        let (folders, _lyrics) = plan_folders(&downloads, Some(&downloads), None);

        let ids: Vec<&str> = folders.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, vec!["downloads"]);
    }

    #[test]
    fn a_missing_downloads_folder_walks_nothing() {
        let temp = TempDir::new("missing");
        let (folders, lyrics) = plan_folders(&temp.path().join("nope"), None, None);

        assert!(folders.is_empty());
        assert!(lyrics.is_none());
    }
}
