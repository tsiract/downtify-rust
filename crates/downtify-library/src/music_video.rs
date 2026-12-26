//! Black bars burnt into a saved music video (`API-05-05`): measuring the
//! picture's box with `ffmpeg`/`ffprobe`, and the stored form it round-trips
//! through.
//!
//! Ports the crop half of `downtify/downloads/music_video.py`: `probe`,
//! `detect_crop`, `typical_crop`, `picture_crop`, `format_crop`, `parse_crop`
//! and `saved_video`. The video is sampled at a few points with `cropdetect`;
//! each edge's median is kept, so one odd scene doesn't decide alone.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use downtify_sources::music_video::VIDEO_EXTENSIONS;
use downtify_sources::song::Song;

/// Where in the video the picture is sampled (fractions of its length).
const CROP_SAMPLES: [f64; 5] = [0.15, 0.35, 0.5, 0.65, 0.85];
/// Bars thinner than this share of a side are not worth zooming for.
const MIN_BAR: f64 = 0.02;

/// `crop=<w>:<h>:<x>:<y>` lines `cropdetect` writes to its log.
static CROP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"crop=(\d+):(\d+):(\d+):(\d+)").expect("valid crop regex"));

/// Default name: the song's file name plus Plex's `-video` suffix
/// (`music_video.py: DEFAULT_NAME`).
pub const DEFAULT_NAME: &str = "{filename}-video";
/// What a name template may use (`NAME_VARIABLES`).
pub const NAME_VARIABLES: [&str; 5] = ["filename", "title", "artist", "album", "track_number"];
/// Containers a video is saved in (`FORMATS`).
pub const FORMATS: [&str; 2] = ["mp4", "mkv"];
/// The container used when the setting names none (`DEFAULT_FORMAT`).
pub const DEFAULT_FORMAT: &str = "mp4";
/// How tall a video may be saved (`QUALITIES`); `best` is the tallest.
pub const QUALITIES: [&str; 5] = ["720", "1080", "1440", "2160", "best"];
/// The height used when the setting names none (`DEFAULT_QUALITY`).
pub const DEFAULT_QUALITY: &str = "1080";
/// The quality value that means "the tallest picture YouTube has".
pub const QUALITY_BEST: &str = "best";
/// How a video another song has saved reaches the next song that has it too
/// (`music_video_shared`): the same file under its name (a hard link).
pub const SHARED_LINK: &str = "link";
/// The other choice: a download of its own.
pub const SHARED_DOWNLOAD: &str = "download";
/// The sharing mode used when the setting names none (`DEFAULT_SHARED`).
pub const DEFAULT_SHARED: &str = SHARED_LINK;
/// A video that shows the song filmed (`KIND_VIDEO`).
pub const KIND_VIDEO: &str = "video";
/// A video that shows the song's words on screen (`KIND_LYRIC`).
pub const KIND_LYRIC: &str = "lyric";
/// The suffix a hand-picked video is downloaded under before it replaces the
/// song's previous one (`_WORKING_SUFFIX`).
pub const WORKING_SUFFIX: &str = ".downtify-new";

/// The `{variable}` slots a name template may carry.
static VARIABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([a-z_]+)\}").expect("valid variable regex"));
/// Characters a file name can't hold on common filesystems (`_UNSAFE_RE`).
static UNSAFE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[\\/:*?"<>|\x00-\x1f]"#).expect("valid unsafe regex"));

/// A name template with the unknown variables dropped (`clean_template`).
pub fn clean_template(value: Option<&str>) -> String {
    let text = value.unwrap_or("").trim();
    if text.is_empty() {
        return DEFAULT_NAME.to_string();
    }
    let mut cleaned = text.to_string();
    for found in VARIABLE_RE.captures_iter(text) {
        let name = &found[1];
        if !NAME_VARIABLES.contains(&name) {
            cleaned = cleaned.replace(&format!("{{{name}}}"), "");
        }
    }
    cleaned = cleaned.replace(['/', '\\'], "").trim().to_string();
    if !VARIABLE_RE.is_match(&cleaned) {
        return DEFAULT_NAME.to_string();
    }
    cleaned.chars().take(200).collect()
}

/// A video container setting (`clean_format`).
pub fn clean_format(value: Option<&str>) -> String {
    let text = value.unwrap_or("").trim().to_lowercase();
    let text = text.trim_start_matches('.');
    if FORMATS.contains(&text) {
        text.to_string()
    } else {
        DEFAULT_FORMAT.to_string()
    }
}

/// A video quality setting (`clean_quality`): a height, or `best`.
pub fn clean_quality(value: Option<&str>) -> String {
    let text = value.unwrap_or("").trim().to_lowercase();
    let text = text.strip_suffix('p').unwrap_or(&text);
    if QUALITIES.contains(&text) {
        text.to_string()
    } else {
        DEFAULT_QUALITY.to_string()
    }
}

/// How a shared video reaches the next song (`clean_shared`).
pub fn clean_shared(value: Option<&str>) -> String {
    let text = value.unwrap_or("").trim().to_lowercase();
    if text == SHARED_DOWNLOAD {
        SHARED_DOWNLOAD.to_string()
    } else if text == SHARED_LINK {
        SHARED_LINK.to_string()
    } else {
        DEFAULT_SHARED.to_string()
    }
}

/// Whether a video another song saved is linked rather than downloaded again
/// (`links_shared`).
pub fn links_shared(value: Option<&str>) -> bool {
    clean_shared(value) == SHARED_LINK
}

/// The kind a saved video is (`clean_kind`): `lyric` or `video`.
pub fn clean_kind(value: Option<&str>) -> String {
    if value == Some(KIND_LYRIC) {
        KIND_LYRIC.to_string()
    } else {
        KIND_VIDEO.to_string()
    }
}

/// Longest an artist name may be (`_ARTIST_NAME_MAX`).
const ARTIST_NAME_MAX: usize = 200;
/// The most artist names kept (`_ARTISTS_MAX`).
const ARTISTS_MAX: usize = 1000;

/// The artists music videos are limited to (`music_video_artists`): names
/// from a list, or from a text with one to a line or `;` between them - a
/// comma is part of a name. Each name once, whatever its case
/// (`clean_artists`).
pub fn clean_artists(value: Option<&Value>) -> Vec<String> {
    let items: Vec<String> = match value {
        Some(Value::String(text)) => text.split([';', '\n']).map(str::to_string).collect(),
        Some(Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| entry.as_str().map(str::to_string))
            .collect(),
        _ => return Vec::new(),
    };
    let mut names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for item in items {
        let name: String = item.trim().chars().take(ARTIST_NAME_MAX).collect();
        if name.is_empty() {
            continue;
        }
        if seen.insert(name.to_lowercase()) {
            names.push(name);
        }
    }
    names.truncate(ARTISTS_MAX);
    names
}

/// Every name a song gives its artists by (`_names_of`): each of `artists`,
/// the album artist, and the artist tag whole and split where Downtify joins
/// several. Trimmed and lower-cased, empty names dropped.
pub fn names_of(artists: &[String], album_artist: &str, artist: &str) -> HashSet<String> {
    let mut names: Vec<&str> = artists.iter().map(String::as_str).collect();
    names.push(album_artist);
    names.push(artist);
    for part in artist.split(';') {
        names.push(part);
    }
    for part in artist.split(" / ") {
        names.push(part);
    }
    for part in artist.split(", ") {
        names.push(part);
    }
    names
        .into_iter()
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether a song with the artist names `names` gets a music video with the
/// artist list `only` (`music_video_artists`; `artist_wanted`): always when
/// the list is empty, else when one of the song's artists is on it.
pub fn artist_wanted(only: Option<&Value>, names: &HashSet<String>) -> bool {
    let listed: HashSet<String> = clean_artists(only)
        .into_iter()
        .map(|name| name.to_lowercase())
        .collect();
    listed.is_empty() || listed.iter().any(|name| names.contains(name))
}

/// The name a video of `track`'s song is saved under (`render_name`).
pub fn render_name(template: &str, track: &Path, song: &Song) -> String {
    let stem = track
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let artist = song
        .artists
        .first()
        .cloned()
        .unwrap_or_else(|| song.artist.clone());
    let number = song
        .track_number
        .filter(|number| *number > 0)
        .map(|number| format!("{number:02}"))
        .unwrap_or_default();
    let values: [(&str, String); 5] = [
        ("filename", stem.clone()),
        ("title", song.name.clone()),
        ("artist", artist),
        ("album", song.album_name.clone()),
        ("track_number", number),
    ];
    let template = clean_template(Some(template));
    let rendered = VARIABLE_RE.replace_all(&template, |found: &regex::Captures| {
        values
            .iter()
            .find(|(name, _)| *name == &found[1])
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    });
    let name = UNSAFE_RE.replace_all(&rendered, "_");
    let name = name.trim_matches(|c| c == ' ' || c == '.');
    if name.is_empty() || name == stem {
        format!("{stem}-video")
    } else {
        name.to_string()
    }
}

/// `source` under the name `target` too (`_link_copy`): a hard link, or a copy
/// where the two can't share a file.
pub fn link_copy(source: &Path, target: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(source, target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(error),
        Err(_) => std::fs::copy(source, target).map(|_| ()),
    }
}

/// A stored picture box, as `GET /api/music-video` answers its `crop` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crop {
    /// The picture's width.
    pub width: i64,
    /// The picture's height.
    pub height: i64,
    /// Its left edge in the frame.
    pub x: i64,
    /// Its top edge in the frame.
    pub y: i64,
    /// The frame's width.
    pub video_width: i64,
    /// The frame's height.
    pub video_height: i64,
}

/// What `GET /api/music-video` answers for a stored crop (`parse_crop`);
/// `None` when the text is the `''`/`'full'` sentinel or malformed.
pub fn parse_crop(text: &str) -> Option<Crop> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 6
        || !parts
            .iter()
            .all(|part| part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let mut numbers = [0i64; 6];
    for (slot, part) in numbers.iter_mut().zip(&parts) {
        *slot = part.parse().ok()?;
    }
    Some(Crop {
        width: numbers[0],
        height: numbers[1],
        x: numbers[2],
        y: numbers[3],
        video_width: numbers[4],
        video_height: numbers[5],
    })
}

/// The stored form of a measured crop (`format_crop`): `'full'` for none.
pub fn format_crop(crop: Option<(i64, i64, i64, i64, i64, i64)>) -> String {
    match crop {
        Some((w, h, x, y, vw, vh)) => format!("{w}:{h}:{x}:{y}:{vw}:{vh}"),
        None => "full".to_string(),
    }
}

/// `(seconds, width, height)` of the video at `path` (`probe`); zeros when
/// `ffprobe` can't tell.
pub async fn probe(path: &Path) -> (f64, i64, i64) {
    let args = vec![
        "-v".to_string(),
        "error".to_string(),
        "-select_streams".to_string(),
        "v:0".to_string(),
        "-show_entries".to_string(),
        "stream=width,height:format=duration".to_string(),
        "-of".to_string(),
        "default=noprint_wrappers=1".to_string(),
        path.to_string_lossy().into_owned(),
    ];
    let Some((stdout, _)) = run_capture("ffprobe", &args, 30).await else {
        return (0.0, 0, 0);
    };
    let mut values: HashMap<String, String> = HashMap::new();
    for line in stdout.lines() {
        if let Some((key, value)) = line.split_once('=') {
            values.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    let duration = values
        .get("duration")
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let width = values
        .get("width")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let height = values
        .get("height")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    (duration, width, height)
}

/// Black bars burnt into the video at `path` (`detect_crop`): the picture's box
/// and the frame size `(w, h, x, y, W, H)`, or `None` when there are none (or
/// `ffmpeg` can't tell).
pub async fn detect_crop(path: &Path) -> Option<(i64, i64, i64, i64, i64, i64)> {
    let (duration, width, height) = probe(path).await;
    let mut boxes: Vec<(i64, i64, i64, i64)> = Vec::new();
    for share in CROP_SAMPLES {
        let start = format!("{:.2}", (duration * share).max(0.0));
        let args = vec![
            "-hide_banner".to_string(),
            "-nostdin".to_string(),
            "-ss".to_string(),
            start,
            "-i".to_string(),
            path.to_string_lossy().into_owned(),
            "-t".to_string(),
            "3".to_string(),
            "-vf".to_string(),
            "cropdetect=limit=24:round=2:reset=0".to_string(),
            "-an".to_string(),
            "-f".to_string(),
            "null".to_string(),
            "-".to_string(),
        ];
        let Some((_, stderr)) = run_capture("ffmpeg", &args, 60).await else {
            continue;
        };
        let found = crop_matches(&stderr);
        if !found.is_empty() {
            boxes.push(most_common(&found));
        }
    }
    picture_crop(typical_crop(&boxes), width, height)
}

/// The video saved as `name` in `folder`, whatever its extension
/// (`saved_video`).
pub fn saved_video(folder: &Path, name: &str) -> Option<PathBuf> {
    for ext in VIDEO_EXTENSIONS {
        let candidate = folder.join(format!("{name}{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// The picture box `(w, h, x, y)` most of `boxes` agree on: each edge's median
/// (`typical_crop`).
fn typical_crop(boxes: &[(i64, i64, i64, i64)]) -> Option<(i64, i64, i64, i64)> {
    if boxes.is_empty() {
        return None;
    }
    let left = median(boxes.iter().map(|box_| box_.2).collect());
    let top = median(boxes.iter().map(|box_| box_.3).collect());
    let right = median(boxes.iter().map(|box_| box_.2 + box_.0).collect());
    let bottom = median(boxes.iter().map(|box_| box_.3 + box_.1).collect());
    Some((right - left, bottom - top, left, top))
}

/// `(w, h, x, y, W, H)` when the picture `box` leaves real bars in a
/// `width` x `height` video, else `None` (`picture_crop`).
fn picture_crop(
    picture: Option<(i64, i64, i64, i64)>,
    width: i64,
    height: i64,
) -> Option<(i64, i64, i64, i64, i64, i64)> {
    let (w, h, x, y) = picture?;
    if width <= 0 || height <= 0 || w <= 0 || h <= 0 {
        return None;
    }
    if w as f64 >= width as f64 * (1.0 - MIN_BAR) && h as f64 >= height as f64 * (1.0 - MIN_BAR) {
        return None;
    }
    Some((w, h, x, y, width, height))
}

/// The `crop=w:h:x:y` boxes `cropdetect` logged.
fn crop_matches(log: &str) -> Vec<(i64, i64, i64, i64)> {
    CROP_RE
        .captures_iter(log)
        .filter_map(|found| {
            Some((
                found.get(1)?.as_str().parse().ok()?,
                found.get(2)?.as_str().parse().ok()?,
                found.get(3)?.as_str().parse().ok()?,
                found.get(4)?.as_str().parse().ok()?,
            ))
        })
        .collect()
}

/// The box `cropdetect` settled on most often in one sample (`_most_common`).
fn most_common(found: &[(i64, i64, i64, i64)]) -> (i64, i64, i64, i64) {
    let mut counts: HashMap<(i64, i64, i64, i64), usize> = HashMap::new();
    let mut best = found[0];
    let mut best_count = 0;
    for &box_ in found {
        let count = counts.entry(box_).or_insert(0);
        *count += 1;
        if *count > best_count {
            best_count = *count;
            best = box_;
        }
    }
    best
}

/// The median of `values`, truncated to an integer (`statistics.median` +
/// `int`).
fn median(mut values: Vec<i64>) -> i64 {
    values.sort_unstable();
    let len = values.len();
    if len == 0 {
        return 0;
    }
    if len % 2 == 1 {
        values[len / 2]
    } else {
        (values[len / 2 - 1] + values[len / 2]) / 2
    }
}

/// Run a subprocess to completion under a timeout, reading its output
/// (`subprocess.run(..., capture_output=True, timeout=...)`); `None` when it
/// can't be run or overruns. Shared with the poster cache
/// ([`crate::video_posters`]), which runs `ffmpeg` the same way.
pub(crate) async fn run_capture(
    binary: &str,
    args: &[String],
    timeout_secs: u64,
) -> Option<(String, String)> {
    let mut command = tokio::process::Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match tokio::time::timeout(Duration::from_secs(timeout_secs), command.output()).await {
        Ok(Ok(output)) => Some((
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_crop_round_trips_through_its_text() {
        let text = format_crop(Some((640, 480, 0, 120, 1280, 720)));
        assert_eq!(text, "640:480:0:120:1280:720");
        let parsed = parse_crop(&text).unwrap();
        assert_eq!(
            parsed,
            Crop {
                width: 640,
                height: 480,
                x: 0,
                y: 120,
                video_width: 1280,
                video_height: 720,
            }
        );
    }

    #[test]
    fn no_crop_is_full() {
        assert_eq!(format_crop(None), "full");
        assert!(parse_crop("full").is_none());
        assert!(parse_crop("").is_none());
        assert!(parse_crop("1:2:3").is_none());
        assert!(parse_crop("1:2:3:4:5:x").is_none());
    }

    #[test]
    fn a_full_picture_leaves_no_crop() {
        // Already filling the frame: nothing to crop.
        assert!(picture_crop(Some((1280, 720, 0, 0)), 1280, 720).is_none());
        // Real bars: kept.
        assert_eq!(
            picture_crop(Some((1280, 480, 0, 120)), 1280, 720),
            Some((1280, 480, 0, 120, 1280, 720))
        );
        // No box, or a frame we don't know.
        assert!(picture_crop(None, 1280, 720).is_none());
        assert!(picture_crop(Some((1280, 480, 0, 120)), 0, 0).is_none());
    }

    #[test]
    fn the_edges_median_wins() {
        let boxes = vec![
            (1280, 480, 0, 100),
            (1280, 480, 0, 120),
            (1280, 480, 0, 140),
        ];
        assert_eq!(typical_crop(&boxes), Some((1280, 480, 0, 120)));
        assert!(typical_crop(&[]).is_none());
    }

    #[test]
    fn cropdetect_lines_are_read() {
        let log = "crop=1280:480:0:120\nframe=1\ncrop=1280:480:0:120\ncrop=1280:480:0:122";
        let found = crop_matches(log);
        assert_eq!(found.len(), 3);
        assert_eq!(most_common(&found), (1280, 480, 0, 120));
    }

    #[test]
    fn a_saved_video_is_found_by_name() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-video-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Song.mkv"), b"x").unwrap();
        let found = saved_video(&dir, "Song").unwrap();
        assert_eq!(found.file_name().unwrap(), "Song.mkv");
        assert!(saved_video(&dir, "Missing").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn name_song() -> Song {
        Song {
            name: "Fix You".to_string(),
            artists: vec!["Coldplay".to_string()],
            album_name: "X&Y".to_string(),
            track_number: Some(4),
            ..Song::default()
        }
    }

    #[test]
    fn a_name_template_renders_its_variables() {
        let track = Path::new("/music/Coldplay/Fix You.mp3");
        assert_eq!(
            render_name("{filename}-video", track, &name_song()),
            "Fix You-video"
        );
        assert_eq!(
            render_name("{artist} - {title}", track, &name_song()),
            "Coldplay - Fix You"
        );
        assert_eq!(
            render_name("{track_number} {title}", track, &name_song()),
            "04 Fix You"
        );
        assert_eq!(
            render_name("{album}/{title}", track, &name_song()),
            "X&YFix You"
        );
    }

    #[test]
    fn an_empty_or_variable_less_template_falls_back() {
        let track = Path::new("/music/Fix You.mp3");
        assert_eq!(render_name("", track, &name_song()), "Fix You-video");
        assert_eq!(
            render_name("{unknown}", track, &name_song()),
            "Fix You-video"
        );
        // Unsafe characters become underscores.
        assert_eq!(render_name("{title}?", track, &name_song()), "Fix You_");
    }

    #[test]
    fn format_and_quality_settings_are_validated() {
        assert_eq!(clean_format(Some("MKV")), "mkv");
        assert_eq!(clean_format(Some(".mp4")), "mp4");
        assert_eq!(clean_format(Some("avi")), "mp4");
        assert_eq!(clean_format(None), "mp4");
        assert_eq!(clean_quality(Some("1080p")), "1080");
        assert_eq!(clean_quality(Some("best")), "best");
        assert_eq!(clean_quality(Some("999")), "1080");
        assert!(links_shared(Some("link")));
        assert!(!links_shared(Some("download")));
        assert!(links_shared(None));
        assert_eq!(clean_kind(Some("lyric")), "lyric");
        assert_eq!(clean_kind(None), "video");
    }
}
