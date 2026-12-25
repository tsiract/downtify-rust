//! File naming and placement (`RES-03`, `CAP-05`).
//!
//! Ports the naming half of `downtify/downloads/downloader.py`: the output
//! template (`{artists} - {title}` by default) is rendered from the song's
//! fields, split into safe path components with the invalid characters
//! stripped (`RULE-16`), and placed under the artist / album folders
//! ("Organize by artist" / "Organize by album") or a caller-supplied fallback
//! (`RULE-17`). "Organize by artist" files under the *album* artist, so every
//! track of an album lands together, except a various-artists compilation
//! whose tracks go to their own first artist.
//!
//! The case-matching helpers keep a case-sensitive disk from growing a second
//! folder (`LINKIN PARK/` beside `Linkin Park/`) or a second file per spelling.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use downtify_core::naming::{UNKNOWN_NAME, casefold, sanitize_file_name};
use downtify_sources::song::Song;

/// Extensions counted as audio when matching existing files (the two that
/// matter for a downgrade: an interrupted yt-dlp download keeps its upstream
/// extension). `downtify/library/name_index.py: AUDIO_EXTENSIONS`.
pub const AUDIO_EXTENSIONS: [&str; 5] = ["mp3", "flac", "ogg", "opus", "m4a"];

/// The default output template, as the Settings preview shows it.
pub const DEFAULT_OUTPUT_TEMPLATE: &str = "{artists} - {title}.{output-ext}";

/// How the downloader names and places a downloaded file (`CAP-05`).
#[derive(Debug, Clone)]
pub struct Placement {
    /// The music root the file lands under.
    pub download_dir: PathBuf,
    /// The rendered output template, e.g. `{artists} - {title}.{output-ext}`.
    pub output_template: String,
    /// The output container's extension, without the dot (`mp3`, `m4a`, …).
    pub audio_format: String,
    /// File under `<Artist>/` ("Organize by artist").
    pub organize_by_artist: bool,
    /// File under `<Album>/` ("Organize by album").
    pub organize_by_album: bool,
    /// Reuse an existing folder/file whose name differs only in case.
    pub match_folder_case: bool,
}

impl Default for Placement {
    fn default() -> Self {
        Placement {
            download_dir: PathBuf::from("."),
            output_template: DEFAULT_OUTPUT_TEMPLATE.to_string(),
            audio_format: "mp3".to_string(),
            organize_by_artist: true,
            organize_by_album: true,
            match_folder_case: true,
        }
    }
}

/// `text` as a single file or folder name ([`sanitize_file_name`]).
pub fn sanitize(text: &str) -> String {
    sanitize_file_name(text)
}

/// The fields the output template may reference
/// (`downtify/downloads/downloader.py: _template_values`).
pub fn template_values(song: &Song) -> BTreeMap<&'static str, String> {
    let artist_names: Vec<String> = song.artists.iter().map(|a| sanitize(a)).collect();
    let joined: Vec<&String> = artist_names.iter().filter(|a| !a.is_empty()).collect();
    let artists = if joined.is_empty() {
        "Unknown Artist".to_string()
    } else {
        joined
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (track_number, _total) = album_track_index(song);
    let date = recording_date(song);
    let year = date
        .get(..4)
        .filter(|y| y.chars().all(|c| c.is_ascii_digit()));
    let title = if song.name.is_empty() {
        "Unknown".to_string()
    } else {
        sanitize(&song.name)
    };
    BTreeMap::from([
        ("title", title),
        ("artists", artists),
        (
            "artist",
            artist_names
                .iter()
                .find(|a| !a.is_empty())
                .cloned()
                .unwrap_or_else(|| "Unknown Artist".to_string()),
        ),
        ("album", sanitize(&song.album_name)),
        (
            "tracknumber",
            match track_number {
                Some(n) => format!("{n:02}"),
                None => String::new(),
            },
        ),
        ("year", year.unwrap_or("").to_string()),
    ])
}

/// Render the output template into safe relative path components.
///
/// The `. {output-ext}` placeholder is dropped first (the caller appends the
/// real extension); an unknown placeholder falls back to
/// `{artists} - {title}`; `suffix` (an artist-watch album clash) becomes
/// `" (<suffix>)"` on the last component.
pub fn format_output_parts(song: &Song, template: &str, suffix: &str) -> Vec<String> {
    let template = template.replace(".{output-ext}", "");
    let values = template_values(song);
    let rendered = render(&template, &values)
        .unwrap_or_else(|| format!("{} - {}", values["artists"], values["title"]));

    let mut parts: Vec<String> = split_path_components(&rendered)
        .into_iter()
        .map(|part| sanitize(&part))
        .collect();
    if parts.is_empty() {
        parts.push(UNKNOWN_NAME.to_string());
    }
    let suffix = suffix.trim();
    if !suffix.is_empty() {
        let last = parts.last().cloned().unwrap_or_default();
        parts.pop();
        parts.push(format!("{last} ({})", sanitize(suffix)));
    }
    parts
}

/// Resolve the destination sub-directory for `song`.
///
/// The `organize_by_*` toggles take precedence over the caller's `fallback`
/// (a per-playlist folder). Both enabled nests as `<Artist>/<Album>/`; a
/// single toggle yields just that level; neither uses `fallback` unchanged.
pub fn effective_subdir(
    song: &Song,
    organize_by_artist: bool,
    organize_by_album: bool,
    fallback: Option<&str>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if organize_by_artist {
        parts.push(artist_subdir(song));
    }
    if organize_by_album {
        parts.push(album_subdir(song));
    }
    if parts.is_empty() {
        fallback.map(|s| s.to_string())
    } else {
        Some(parts.join("/"))
    }
}

/// The folder a song is filed under: its filing artist, sanitized.
pub fn artist_subdir(song: &Song) -> String {
    let filing = song.filing_artist();
    let filing = if filing.is_empty() {
        UNKNOWN_NAME.to_string()
    } else {
        filing
    };
    sanitize(&filing)
}

/// The album folder: the song's album name, sanitized.
pub fn album_subdir(song: &Song) -> String {
    let album = if song.album_name.is_empty() {
        UNKNOWN_NAME.to_string()
    } else {
        song.album_name.clone()
    };
    sanitize(&album)
}

/// `(target_dir, relative_prefix, basename)` a download of `song` lands at.
/// Creates nothing.
///
/// The folders named after the song reuse an existing folder whose name
/// differs only in case; a per-playlist `subdir` is kept as it is (its M3U,
/// cover and deletion address it by the playlist's name). Without
/// `match_folder_case` there is no disk access at all.
pub fn expected_location(
    song: &Song,
    placement: &Placement,
    subdir: Option<&str>,
    suffix: &str,
) -> (PathBuf, String, String) {
    let output_parts = format_output_parts(song, &placement.output_template, suffix);
    let effective = effective_subdir(
        song,
        placement.organize_by_artist,
        placement.organize_by_album,
        subdir,
    );
    let leading = subdir_parts(effective.as_deref());
    let (kept, mut named): (Vec<String>, Vec<String>) =
        if placement.organize_by_artist || placement.organize_by_album {
            (
                Vec::new(),
                leading
                    .into_iter()
                    .chain(output_parts[..output_parts.len() - 1].to_vec())
                    .collect(),
            )
        } else {
            (leading, output_parts[..output_parts.len() - 1].to_vec())
        };
    if placement.match_folder_case {
        named = case_matched(
            &placement.download_dir.join(join(&kept)),
            &named,
            placement.match_folder_case,
        );
    }
    let folders: Vec<String> = kept.into_iter().chain(named).collect();
    let target_dir = placement.download_dir.join(join(&folders));
    let mut basename = output_parts.last().cloned().unwrap_or_default();
    if placement.match_folder_case {
        basename = matching_name(&basename, &audio_stems(&target_dir), None);
    }
    let prefix: String = folders.iter().map(|folder| format!("{folder}/")).collect();
    (target_dir, prefix, basename)
}

/// The on-disk filename for `song` if a matching non-empty audio file exists,
/// else `None`. Prefers `{basename}.{audio_format}`, then any `{basename}.*`
/// (yt-dlp occasionally keeps the upstream extension). When `subdir` is given
/// the lookup is scoped to it and the name is `<subdir>/<file>`.
pub fn existing_filename_for(
    song: &Song,
    placement: &Placement,
    subdir: Option<&str>,
    suffix: &str,
) -> Option<String> {
    let (target_dir, prefix, basename) = expected_location(song, placement, subdir, suffix);
    let primary = target_dir.join(format!("{basename}.{}", placement.audio_format));
    if has_audio_bytes(&primary) {
        return Some(format!(
            "{prefix}{}",
            primary.file_name()?.to_string_lossy()
        ));
    }
    let found = same_stem_audio(&target_dir, &basename);
    found.first().map(|path| {
        format!(
            "{prefix}{}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
    })
}

/// The name to give folder (or file) `wanted`, given the `siblings` already in
/// its parent folder. `wanted` itself unless a sibling differs only in case
/// (`str.casefold`) - then that sibling's spelling. When several qualify,
/// those `holds_next` accepts come first; among them (or all, when none does)
/// `wanted`'s own spelling, else the first in sorted order.
pub fn matching_name(
    wanted: &str,
    siblings: &[String],
    holds_next: Option<&dyn Fn(&str) -> bool>,
) -> String {
    let folded = casefold(wanted);
    let mut matches: Vec<&String> = siblings
        .iter()
        .filter(|name| casefold(name) == folded)
        .collect();
    matches.sort();
    if matches.len() < 2 {
        return matches
            .first()
            .map(|s| (*s).clone())
            .unwrap_or_else(|| wanted.to_string());
    }
    let holding: Vec<&String> = match holds_next {
        Some(check) => matches.iter().copied().filter(|name| check(name)).collect(),
        None => Vec::new(),
    };
    let pool = if holding.is_empty() { matches } else { holding };
    if pool.iter().any(|name| name.as_str() == wanted) {
        wanted.to_string()
    } else {
        pool[0].clone()
    }
}

/// Names of the folders directly in `folder`; none when it can't be read.
pub fn subfolder_names(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Names without extension of the audio files directly in `folder`.
pub fn audio_stems(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| {
            let (stem, ext) = name.rsplit_once('.')?;
            AUDIO_EXTENSIONS
                .contains(&ext.to_lowercase().as_str())
                .then(|| stem.to_string())
        })
        .collect()
}

/// The non-empty audio files named `basename` in `target_dir`, any audio
/// extension, sorted.
pub fn same_stem_audio(target_dir: &Path, basename: &str) -> Vec<PathBuf> {
    if !target_dir.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(target_dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            let Some((stem, ext)) = name.rsplit_once('.') else {
                return false;
            };
            stem == basename
                && AUDIO_EXTENSIONS.contains(&ext.to_lowercase().as_str())
                && has_audio_bytes(path)
        })
        .collect();
    found.sort();
    found
}

/// Whether `path` is a file with something in it: an empty file an interrupted
/// download left is not the song.
pub fn has_audio_bytes(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() > 0)
        .unwrap_or(false)
}

/// Whether the folder `candidate` in `parent` has a folder called `name`, any
/// case.
pub fn holds_folder(parent: &Path, name: &str, candidate: &str) -> bool {
    let folded = casefold(name);
    subfolder_names(&parent.join(candidate))
        .iter()
        .any(|n| casefold(n) == folded)
}

/// Whether the song's album has a track number / total for the tagging frames.
pub fn album_track_index(song: &Song) -> (Option<i64>, Option<i64>) {
    let Some(n) = song.track_number else {
        return (None, None);
    };
    if n <= 0 {
        return (None, None);
    }
    let total = song.album_track_total.filter(|t| *t > 0);
    (Some(n), total)
}

/// The recording date for the tags: the full `YYYY-MM-DD` when known, else the
/// bare year, else empty.
pub fn recording_date(song: &Song) -> String {
    let release = song.release_date.trim();
    if !release.is_empty() {
        return release.to_string();
    }
    song.year.trim().to_string()
}

/// The album-artist tag: the album artist the source declares (or the
/// canonical "Various Artists" for a compilation), else the track's first
/// artist. Never inferred from how many artists a track has.
pub fn album_artist_for_tags(song: &Song) -> Option<String> {
    if song.compilation.unwrap_or(false) {
        return Some(downtify_core::naming::VARIOUS_ARTISTS.to_string());
    }
    let album_artist = song.album_artist.as_deref().unwrap_or("").trim();
    if !album_artist.is_empty() {
        return Some(album_artist.to_string());
    }
    song.artists
        .first()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
}

/// YouTube Music's release classification, lower-cased (`album`/`single`/`ep`).
pub fn release_type_for_tags(song: &Song) -> String {
    song.release_type
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// `subdir` split into its path components (one name per level).
fn subdir_parts(subdir: Option<&str>) -> Vec<String> {
    let Some(subdir) = subdir else {
        return Vec::new();
    };
    subdir
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .map(|part| part.to_string())
        .collect()
}

/// Each level of `folders` (a path below `parent`) spelled like the folder on
/// disk that differs from it only in case, one listing per level until a level
/// is new.
fn case_matched(parent: &Path, folders: &[String], enabled: bool) -> Vec<String> {
    if folders.is_empty() || !enabled {
        return folders.to_vec();
    }
    let mut matched: Vec<String> = Vec::new();
    for (index, name) in folders.iter().enumerate() {
        let current = parent.join(join(&matched));
        let siblings = subfolder_names(&current);
        let next = folders.get(index + 1).cloned().unwrap_or_default();
        let holds = !next.is_empty();
        let holds_next = move |candidate: &str| holds && holds_folder(&current, &next, candidate);
        matched.push(matching_name(name, &siblings, Some(&holds_next)));
    }
    matched
}

/// `render` a `{name}` template with `values`, return `None` on an unknown
/// placeholder (mirrors Python's `KeyError`/`IndexError` fallback).
fn render(template: &str, values: &BTreeMap<&'static str, String>) -> Option<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('}')?;
        let key = &after[..end];
        let value = values.get(key)?;
        out.push_str(value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Split a rendered template on its path separators, dropping empty parts.
fn split_path_components(rendered: &str) -> Vec<String> {
    rendered
        .split(['/', '\\'])
        .map(|part| part.to_string())
        .collect()
}

/// Join already-sanitized folder names into a relative path.
fn join(parts: &[String]) -> PathBuf {
    parts
        .iter()
        .fold(PathBuf::new(), |path, part| path.join(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Song {
        Song {
            name: "Glory Box".to_string(),
            artists: vec!["Portishead".to_string()],
            album_name: "Dummy".to_string(),
            release_date: "1994-08-22".to_string(),
            track_number: Some(3),
            album_track_total: Some(11),
            ..Song::default()
        }
    }

    #[test]
    fn template_values_zero_pad_the_track_number() {
        let values = template_values(&song());
        assert_eq!(values["title"], "Glory Box");
        assert_eq!(values["artists"], "Portishead");
        assert_eq!(values["artist"], "Portishead");
        assert_eq!(values["album"], "Dummy");
        assert_eq!(values["tracknumber"], "03");
        assert_eq!(values["year"], "1994");
    }

    #[test]
    fn default_template_renders_artist_dash_title() {
        let parts = format_output_parts(&song(), DEFAULT_OUTPUT_TEMPLATE, "");
        assert_eq!(parts, vec!["Portishead - Glory Box".to_string()]);
    }

    #[test]
    fn invalid_characters_are_stripped() {
        let mut s = song();
        s.artists = vec!["AC/DC".to_string()];
        let parts = format_output_parts(&s, DEFAULT_OUTPUT_TEMPLATE, "");
        assert_eq!(parts, vec!["ACDC - Glory Box".to_string()]);
    }

    #[test]
    fn unknown_placeholder_falls_back() {
        let parts = format_output_parts(&song(), "{nope} - {title}", "");
        assert_eq!(parts, vec!["Portishead - Glory Box".to_string()]);
    }

    #[test]
    fn output_suffix_is_appended() {
        let parts = format_output_parts(&song(), DEFAULT_OUTPUT_TEMPLATE, "Dummy (Deluxe)");
        assert_eq!(
            parts,
            vec!["Portishead - Glory Box (Dummy (Deluxe))".to_string()]
        );
    }

    #[test]
    fn effective_subdir_nests_artist_then_album() {
        let s = song();
        assert_eq!(
            effective_subdir(&s, true, true, None),
            Some("Portishead/Dummy".to_string())
        );
        assert_eq!(
            effective_subdir(&s, true, false, None),
            Some("Portishead".to_string())
        );
        assert_eq!(
            effective_subdir(&s, false, false, Some("My Playlist")),
            Some("My Playlist".to_string())
        );
    }

    #[test]
    fn matching_name_prefers_an_existing_spelling() {
        let siblings = vec!["LINKIN PARK".to_string()];
        assert_eq!(matching_name("Linkin Park", &siblings, None), "LINKIN PARK");
        assert_eq!(matching_name("Coldplay", &siblings, None), "Coldplay");
        let multi = vec!["A".to_string(), "a".to_string()];
        // The wanted spelling wins among equals.
        assert_eq!(matching_name("a", &multi, None), "a");
        assert_eq!(matching_name("A", &multi, None), "A");
    }

    // ---- `tests/test_folder_case.py` (Picking the spelling, mirror) ----

    #[test]
    fn a_new_name_is_kept_as_it_is() {
        assert_eq!(matching_name("LINKIN PARK", &[], None), "LINKIN PARK");
        let siblings = vec!["Linkin Park Tribute".to_string(), "Muse".to_string()];
        assert_eq!(matching_name("LINKIN PARK", &siblings, None), "LINKIN PARK");
    }

    #[test]
    fn an_existing_folder_differing_only_in_case_is_reused() {
        let siblings = vec!["Muse".to_string(), "Linkin Park".to_string()];
        assert_eq!(matching_name("LINKIN PARK", &siblings, None), "Linkin Park");
        let motley = vec!["Mötley Crüe".to_string()];
        assert_eq!(matching_name("MÖTLEY CRÜE", &motley, None), "Mötley Crüe");
    }

    #[test]
    fn one_match_does_not_look_inside_it() {
        fn holds_next(_name: &str) -> bool {
            panic!("only consulted when several folders match");
        }
        let siblings = vec!["Linkin Park".to_string()];
        assert_eq!(
            matching_name("linkin park", &siblings, Some(&holds_next)),
            "Linkin Park"
        );
    }

    #[test]
    fn several_matches_take_the_first_in_sorted_order() {
        let siblings = vec!["linkin park".to_string(), "Linkin Park".to_string()];
        assert_eq!(matching_name("LINKIN PARK", &siblings, None), "Linkin Park");
        let never = |_name: &str| false;
        assert_eq!(
            matching_name("LINKIN PARK", &siblings, Some(&never)),
            "Linkin Park"
        );
    }

    #[test]
    fn several_matches_prefer_the_song_s_own_spelling() {
        let siblings = vec![
            "linkin park".to_string(),
            "Linkin Park".to_string(),
            "LINKIN PARK".to_string(),
        ];
        assert_eq!(matching_name("linkin park", &siblings, None), "linkin park");
        let never = |_name: &str| false;
        assert_eq!(
            matching_name("Linkin Park", &siblings, Some(&never)),
            "Linkin Park"
        );
    }

    #[test]
    fn several_matches_prefer_the_one_holding_the_next_folder() {
        let siblings = vec![
            "linkin park".to_string(),
            "Linkin Park".to_string(),
            "LINKIN PARK".to_string(),
        ];
        let holding = ["linkin park", "Linkin Park"];
        let holds = |name: &str| holding.contains(&name);
        assert_eq!(
            matching_name("LINKIN PARK", &siblings, Some(&holds)),
            "Linkin Park"
        );
        // The holder wins over the song's own spelling.
        let only = |name: &str| name == "linkin park";
        assert_eq!(
            matching_name("LINKIN PARK", &siblings, Some(&only)),
            "linkin park"
        );
        // Among holders, the song's own spelling.
        assert_eq!(
            matching_name("linkin park", &siblings, Some(&holds)),
            "linkin park"
        );
    }

    #[test]
    fn album_artist_tag_prefers_the_declared_album_artist() {
        let mut s = song();
        s.album_artist = Some("Portishead".to_string());
        assert_eq!(album_artist_for_tags(&s), Some("Portishead".to_string()));
        let mut compilation = song();
        compilation.compilation = Some(true);
        assert_eq!(
            album_artist_for_tags(&compilation),
            Some("Various Artists".to_string())
        );
    }

    #[test]
    fn recording_date_prefers_the_full_date() {
        assert_eq!(recording_date(&song()), "1994-08-22");
        let mut year_only = song();
        year_only.release_date = String::new();
        year_only.year = "1994".to_string();
        assert_eq!(recording_date(&year_only), "1994");
    }
}
