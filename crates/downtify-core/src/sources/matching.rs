//! The audio-matching core (`RG-STEP-04`, CAP-02 / `RULE-04`..`RULE-08`).
//!
//! Pure helpers that decide whether a candidate search result really is the
//! recording a source track names. They implement the documented rules: a result
//! is accepted only when its title resembles the source and it shares at least
//! one artist; version variants (karaoke, cover, instrumental, sped up/slowed,
//! live, another language, …) are rejected unless the source itself is that
//! version; among acceptable results the closest duration wins with a bonus for
//! a matching album. Nothing here does I/O, so the network providers reuse it
//! and the tests stay fast.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

/// How far a YouTube Music match may be off the source before standard YouTube
/// is tried as well (`find_match`).
pub const STRONG_MATCH_MAX_DURATION_DIFF: i64 = 10;

/// Qualifiers that mark a genuinely different recording — a different
/// performance or edit, not just a different pressing of the same audio. When
/// one name is a prefix of the other the extra text is tolerated *unless* it
/// contains one of these, so a plain "Fernglow" never matches
/// "Fernglow (DJ Koze Remix)".
pub const VERSION_QUALIFIER_WORDS: [&str; 31] = [
    "live",
    "remix",
    "cover",
    "karaoke",
    "acoustic",
    "unplugged",
    "demo",
    "instrumental",
    "tribute",
    "ao vivo",
    "en vivo",
    "acústico",
    "acustico",
    // A song sung in another language is a different recording.
    "spanish",
    "español",
    "espanol",
    "english",
    "inglés",
    "ingles",
    "portuguese",
    "português",
    "portugues",
    "french",
    "français",
    "francais",
    "italian",
    "italiano",
    "german",
    "japanese",
    "korean",
    "chinese",
];

/// Modifiers that mark a wrong-audio result (`_pick_best`).
pub const NEGATIVE_KEYWORDS: [&str; 13] = [
    "karaoke",
    "instrumental",
    "cover ",
    "cover)",
    "tribute",
    "guitar lesson",
    "sped up",
    "slowed",
    "reverb",
    "nightcore",
    "8d audio",
    "1 hour",
    "bass boosted",
];

static VERSION_QUALIFIER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"\b({})\b", VERSION_QUALIFIER_WORDS.join("|"))).expect("valid regex")
});

// Spotify writes a version as a dash suffix ("Tubarões - Ao Vivo",
// "Song - Remastered 2011") where YouTube Music uses parentheses
// ("Tubarões (Ao Vivo)"); only the last " - " segment is rewritten.
static DASH_VERSION_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*\S)\s+-\s+([^()\[\]]+?)$").expect("valid regex"));

// A guest credit written into a title: "(feat. X)" or "[ft. X]" anywhere, or a
// bare "feat. X" running to the next bracket or the end. Outside brackets only
// the dotted abbreviation counts, so "Six Ft Under" keeps its words. The bare
// form's Python look-behind `(?<=\s)` is emulated by consuming one leading
// whitespace: the match is replaced with a single space and the result is
// whitespace-collapsed, so the two forms cannot diverge.
static TITLE_FEATURING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[(\[]\s*(?:feat\.?|ft\.?|featuring)\s[^)\]]*[)\]]|\s(?:feat|ft)\.\s[^()\[\]]*")
        .expect("valid regex")
});

// Separators between artists in one credit string: an upload's "A & B feat. C"
// head, or a packed "A, B, and C" entry.
static ARTIST_CREDIT_SPLIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\s*(?:,|&|\+|\bx\b|\bvs\.?|\band\b|\bfeat\.?|\bft\.?|\bfeaturing\b)\s*")
        .expect("valid regex")
});

static THE_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^the\s+").expect("valid regex"));

/// `str(value or '')`, the text a Python helper reads from a field.
pub fn text_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "True".to_string()
            } else {
                String::new()
            }
        }
        Some(Value::Number(number)) => {
            if number.as_f64().is_some_and(|value| value == 0.0) {
                String::new()
            } else {
                number.to_string()
            }
        }
        Some(_) => String::new(),
    }
}

/// `re.sub(r'\s+', ' ', s).strip()`.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lowercase, whitespace-collapsed title (`_norm_compact_title`).
pub fn norm_compact_title(value: Option<&Value>) -> String {
    collapse_whitespace(&text_or_empty(value).to_lowercase())
}

fn dash_suffix_to_parens(text: &str) -> String {
    DASH_VERSION_SUFFIX_RE
        .replace_all(text, "$1 ($2)")
        .into_owned()
}

/// `_normalized_names_match`: exact, or one is a ≥4-character prefix of the
/// other whose extra text names no different recording.
fn normalized_names_match(t: &str, c: &str) -> bool {
    if t.is_empty() || c.is_empty() {
        return false;
    }
    if t == c {
        return true;
    }
    let (shorter, longer) = if t.chars().count() <= c.chars().count() {
        (t, c)
    } else {
        (c, t)
    };
    if shorter.chars().count() < 4 || !longer.starts_with(shorter) {
        return false;
    }
    let tail = &longer[shorter.len()..];
    !VERSION_QUALIFIER_RE.is_match(tail)
}

/// `_names_match`: two free-text names (title or album) that refer to the same
/// release, tolerating cosmetic edition tags but not a different recording.
pub fn names_match(target: Option<&Value>, candidate: Option<&Value>) -> bool {
    let t = norm_compact_title(target);
    let c = norm_compact_title(candidate);
    if normalized_names_match(&dash_suffix_to_parens(&t), &dash_suffix_to_parens(&c)) {
        return true;
    }
    // The rewrite only touches the last " - " segment, so compare the plain
    // forms too; only a bracketed tag may follow the shared name there.
    let (shorter, longer) = if t.chars().count() <= c.chars().count() {
        (&t, &c)
    } else {
        (&c, &t)
    };
    let tail: String = longer.chars().skip(shorter.chars().count()).collect();
    let tail = tail.trim_start();
    (tail.starts_with('(') || tail.starts_with('[')) && normalized_names_match(&t, &c)
}

/// `_albums_match` — the same rule as [`names_match`].
pub fn albums_match(target: Option<&Value>, candidate: Option<&Value>) -> bool {
    names_match(target, candidate)
}

/// `_without_featuring_credits`: `title` with its guest credits stripped and
/// normalized.
pub fn without_featuring_credits(title: Option<&Value>) -> String {
    let text = text_or_empty(title);
    let stripped = TITLE_FEATURING_RE.replace_all(&text, " ").into_owned();
    norm_compact_title(Some(&Value::String(stripped)))
}

/// `_written_titles_match`.
fn written_titles_match(target: Option<&Value>, candidate: Option<&Value>) -> bool {
    if names_match(target, candidate) {
        return true;
    }
    for (whole, segmented) in [(target, candidate), (candidate, target)] {
        let whole_norm = dash_suffix_to_parens(&norm_compact_title(whole));
        let segmented_norm = norm_compact_title(segmented);
        if whole_norm.is_empty() {
            continue;
        }
        let segments: Vec<&str> = segmented_norm.split(" - ").collect();
        if segments.len() < 2 {
            continue;
        }
        for (index, segment) in segments.iter().enumerate() {
            let rest = segments
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .map(|(_, part)| *part)
                .collect::<Vec<_>>()
                .join(" ");
            if segment.starts_with(&whole_norm)
                && names_match(
                    Some(&Value::String(whole_norm.clone())),
                    Some(&Value::String((*segment).to_string())),
                )
                && !VERSION_QUALIFIER_RE.is_match(&rest)
            {
                return true;
            }
        }
    }
    false
}

/// `_titles_match`: two song titles that refer to the same recording, also
/// matching one " - "-separated segment and ignoring guest credits.
pub fn titles_match(target: Option<&Value>, candidate: Option<&Value>) -> bool {
    if written_titles_match(target, candidate) {
        return true;
    }
    written_titles_match(
        Some(&Value::String(without_featuring_credits(target))),
        Some(&Value::String(without_featuring_credits(candidate))),
    )
}

/// `_norm_artist_name`: casefolded, whitespace-collapsed, without a leading
/// "The".
fn norm_artist_name(name: &str) -> String {
    let value = collapse_whitespace(&name.to_lowercase());
    THE_PREFIX_RE.replace(&value, "").into_owned()
}

/// `_artists_overlap`: true when the candidate shares at least one artist with
/// the target. Vacuously true when the target's artist list is unknown.
pub fn artists_overlap(target_artists: Option<&[String]>, result: &Value) -> bool {
    let mut target_set: HashSet<String> = HashSet::new();
    if let Some(list) = target_artists {
        for name in list {
            let normalized = norm_artist_name(name);
            if !normalized.is_empty() {
                target_set.insert(normalized);
            }
        }
    }
    if target_set.is_empty() {
        return true;
    }

    let mut candidate_set: HashSet<String> = HashSet::new();
    if let Some(artists) = result.get("artists").and_then(Value::as_array) {
        for entry in artists {
            let Some(object) = entry.as_object() else {
                continue;
            };
            let name = text_or_empty(object.get("name"));
            candidate_set.insert(norm_artist_name(&name));
            for part in ARTIST_CREDIT_SPLIT_RE.split(&name) {
                if !part.is_empty() {
                    candidate_set.insert(norm_artist_name(part));
                }
            }
        }
    }
    target_set.intersection(&candidate_set).next().is_some()
}

fn integer_field(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) if number.is_i64() || number.is_u64() => number.as_i64(),
        _ => None,
    }
}

/// `_parse_duration`: a `mm:ss` / `hh:mm:ss` string (or an integer) as seconds,
/// else `0`.
pub fn parse_duration(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
            number.as_i64().unwrap_or(0)
        }
        Some(Value::String(text)) => {
            let parts: Option<Vec<i64>> = text.split(':').map(|part| part.parse().ok()).collect();
            match parts.as_deref() {
                Some([minutes, seconds]) => minutes * 60 + seconds,
                Some([hours, minutes, seconds]) => hours * 3600 + minutes * 60 + seconds,
                _ => 0,
            }
        }
        _ => 0,
    }
}

/// The candidate's duration in seconds (`duration_seconds`, else
/// `_parse_duration(duration)`).
fn candidate_duration(result: &Value) -> i64 {
    integer_field(result.get("duration_seconds"))
        .filter(|&value| value != 0)
        .unwrap_or_else(|| parse_duration(result.get("duration")))
}

/// `_duration_diff`: seconds between the source's and the result's lengths, if
/// both are known.
pub fn duration_diff(target_duration: i64, result: Option<&Value>) -> Option<i64> {
    let result = result?;
    if target_duration == 0 {
        return None;
    }
    let candidate = candidate_duration(result);
    if candidate == 0 {
        return None;
    }
    Some((candidate - target_duration).abs())
}

/// `_pick_best`: the result whose recording best matches the target, or `None`.
///
/// A result is skipped when its videoId is missing or in `excluded`, when it
/// carries a [`NEGATIVE_KEYWORDS`] modifier the source lacks, when its title
/// does not resemble the source, or when it shares no artist. Among the rest,
/// the closest duration wins, with a −25 bonus for a matching album (＋15 for a
/// mismatched one) and a −2 bonus for an exact title head.
pub fn pick_best(
    results: &[Value],
    target_duration: i64,
    target_title: &str,
    target_artists: Option<&[String]>,
    target_album: &str,
    excluded: &HashSet<String>,
) -> Option<Value> {
    let target_title_l = target_title.to_lowercase();
    let target_album_norm = norm_compact_title(Some(&Value::String(target_album.to_string())));
    let target_title_value = Value::String(target_title.to_string());
    let target_album_value = Value::String(target_album.to_string());

    let mut best: Option<&Value> = None;
    let mut best_score = f64::INFINITY;
    for result in results {
        let video_id = text_or_empty(result.get("videoId"));
        if video_id.is_empty() || excluded.contains(&video_id) {
            continue;
        }

        let candidate_title = text_or_empty(result.get("title")).to_lowercase();
        if NEGATIVE_KEYWORDS
            .iter()
            .any(|word| candidate_title.contains(word) && !target_title_l.contains(word))
        {
            continue;
        }

        if !target_title.is_empty() && !titles_match(Some(&target_title_value), result.get("title"))
        {
            continue;
        }

        if !artists_overlap(target_artists, result) {
            continue;
        }

        let candidate = candidate_duration(result);
        let mut score = if target_duration != 0 && candidate != 0 {
            (candidate - target_duration).abs() as f64
        } else {
            5.0
        };

        if !target_album_norm.is_empty() {
            let album_name = result
                .get("album")
                .and_then(Value::as_object)
                .map(|album| text_or_empty(album.get("name")))
                .unwrap_or_default();
            if !album_name.is_empty() {
                if albums_match(Some(&target_album_value), Some(&Value::String(album_name))) {
                    score -= 25.0;
                } else {
                    score += 15.0;
                }
            }
        }

        if !candidate_title.is_empty() && !target_title_l.is_empty() {
            let candidate_head = candidate_title.split('(').next().unwrap_or("").trim();
            let target_head = target_title_l.split('(').next().unwrap_or("").trim();
            if candidate_head == target_head {
                score -= 2.0;
            }
        }

        if score < best_score {
            best_score = score;
            best = Some(result);
        }
    }
    best.cloned()
}

/// One credited artist of a candidate row, as the `_artists_overlap` helper
/// reads it (`[{"name": …}]`). Exposed for callers that build a target list.
pub fn artist_names(result: &Value) -> Vec<String> {
    result
        .get("artists")
        .and_then(Value::as_array)
        .map(|artists| {
            artists
                .iter()
                .filter_map(Value::as_object)
                .map(|artist: &Map<String, Value>| text_or_empty(artist.get("name")))
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_tolerate_cosmetic_editions_but_not_other_recordings() {
        assert!(names_match(
            Some(&json!("Fernglow")),
            Some(&json!("Fernglow"))
        ));
        assert!(names_match(
            Some(&json!("Local Valley")),
            Some(&json!("Local Valley (Deluxe)"))
        ));
        assert!(!names_match(
            Some(&json!("Fernglow")),
            Some(&json!("Fernglow (DJ Koze Remix)"))
        ));
        // A short common prefix never collides.
        assert!(!names_match(Some(&json!("U")), Some(&json!("Unplugged"))));
    }

    #[test]
    fn dash_version_suffix_is_read_as_a_parenthesised_tag() {
        assert!(names_match(
            Some(&json!("Tubarões")),
            Some(&json!("Tubarões - Remastered 2011"))
        ));
        assert!(!names_match(
            Some(&json!("Tubarões")),
            Some(&json!("Tubarões - Ao Vivo"))
        ));
    }

    #[test]
    fn titles_match_a_dash_separated_segment_of_an_upload() {
        assert!(titles_match(
            Some(&json!("くちづけDiamond")),
            Some(&json!("くちづけDiamond - Kuchizuke Diamond"))
        ));
        // The segment must start with the whole title.
        assert!(!titles_match(
            Some(&json!("Smash Hit Theme")),
            Some(&json!("Smash Hit - Douglas Holmquist"))
        ));
        // A differing recording in the tail still blocks it.
        assert!(!titles_match(
            Some(&json!("Yellow")),
            Some(&json!("Yellow - Live"))
        ));
    }

    #[test]
    fn guest_credits_are_stripped_before_comparing() {
        assert!(titles_match(
            Some(&json!("Sunflower")),
            Some(&json!("Sunflower (feat. Swae Lee)"))
        ));
        assert!(titles_match(
            Some(&json!("Sunflower (Metal Cover) (feat. X)")),
            Some(&json!("Sunflower (feat. X) (Metal Cover)"))
        ));
    }

    #[test]
    fn artist_overlap_is_a_hard_requirement() {
        let result = json!({ "artists": [{ "name": "The Eden Project" }] });
        assert!(artists_overlap(
            Some(&["Eden Project".to_string()]),
            &result
        ));
        let other = json!({ "artists": [{ "name": "Someone Else" }] });
        assert!(!artists_overlap(
            Some(&["Eden Project".to_string()]),
            &other
        ));
        // Unknown target artists never block a match.
        assert!(artists_overlap(None, &other));
    }

    #[test]
    fn packed_artist_credits_are_split() {
        let result = json!({ "artists": [{ "name": "JIRAYAUAI, DOUTH!, VITOR BUENO" }] });
        assert!(artists_overlap(Some(&["VITOR BUENO".to_string()]), &result));
        let ampersand = json!({ "artists": [{ "name": "Rionegro & Solimões" }] });
        assert!(artists_overlap(
            Some(&["Rionegro & Solimões".to_string()]),
            &ampersand
        ));
        assert!(artists_overlap(Some(&["Solimões".to_string()]), &ampersand));
    }

    #[test]
    fn parse_duration_reads_clock_strings_and_ints() {
        assert_eq!(parse_duration(Some(&json!(215))), 215);
        assert_eq!(parse_duration(Some(&json!("3:35"))), 215);
        assert_eq!(parse_duration(Some(&json!("1:03:35"))), 3815);
        assert_eq!(parse_duration(Some(&json!("nope"))), 0);
        assert_eq!(parse_duration(None), 0);
    }

    #[test]
    fn pick_best_prefers_the_closest_duration_within_an_album() {
        let results = vec![
            json!({ "videoId": "a", "title": "Yellow", "duration_seconds": 268, "artists": [{ "name": "Coldplay" }], "album": { "name": "Parachutes" } }),
            json!({ "videoId": "b", "title": "Yellow", "duration_seconds": 271, "artists": [{ "name": "Coldplay" }], "album": { "name": "Live 2012" } }),
        ];
        let picked = pick_best(
            &results,
            266,
            "Yellow",
            Some(&["Coldplay".to_string()]),
            "Parachutes",
            &HashSet::new(),
        )
        .expect("a match");
        assert_eq!(picked["videoId"], json!("a"));
    }

    #[test]
    fn pick_best_rejects_version_variants_and_wrong_artists() {
        let results = vec![
            json!({ "videoId": "karaoke", "title": "Yellow (Karaoke Version)", "duration_seconds": 266, "artists": [{ "name": "Coldplay" }] }),
            json!({ "videoId": "cover", "title": "Yellow", "duration_seconds": 266, "artists": [{ "name": "Some Cover Band" }] }),
            json!({ "videoId": "good", "title": "Yellow", "duration_seconds": 266, "artists": [{ "name": "Coldplay" }] }),
        ];
        let picked = pick_best(
            &results,
            266,
            "Yellow",
            Some(&["Coldplay".to_string()]),
            "",
            &HashSet::new(),
        )
        .expect("a match");
        assert_eq!(picked["videoId"], json!("good"));
    }

    #[test]
    fn pick_best_returns_none_when_nothing_is_acceptable() {
        let results = vec![json!({
            "videoId": "x",
            "title": "Completely Different Song",
            "duration_seconds": 266,
            "artists": [{ "name": "Coldplay" }]
        })];
        assert!(
            pick_best(
                &results,
                266,
                "Yellow",
                Some(&["Coldplay".to_string()]),
                "",
                &HashSet::new(),
            )
            .is_none()
        );
    }

    #[test]
    fn pick_best_honours_the_excluded_set() {
        let results = vec![json!({
            "videoId": "blocked",
            "title": "Yellow",
            "duration_seconds": 266,
            "artists": [{ "name": "Coldplay" }]
        })];
        let mut excluded = HashSet::new();
        excluded.insert("blocked".to_string());
        assert!(
            pick_best(
                &results,
                266,
                "Yellow",
                Some(&["Coldplay".to_string()]),
                "",
                &excluded,
            )
            .is_none()
        );
    }
}
