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
pub fn candidate_duration(result: &Value) -> i64 {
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

    // ---- `tests/test_providers.py` (mirror) ----
    //
    // The pure matching helpers `_artists_overlap`, `_albums_match`,
    // `_titles_match` and `_pick_best`, and every case the suite pins on them
    // (its `test_enrich_from_match_*` / `find_match` / SoundCloud halves are
    // network- or cache-bound and wait on those seams).

    fn s(text: &str) -> Value {
        Value::String(text.to_string())
    }

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|name| name.to_string()).collect()
    }

    /// `tests/test_providers.py::_song_row`.
    fn song_row(title: &str, artist: &str, album: &str, duration: i64, video_id: &str) -> Value {
        json!({
            "videoId": video_id,
            "title": title,
            "artists": [{ "name": artist }],
            "album": { "name": album },
            "duration_seconds": duration,
        })
    }

    fn titles(target: &str, candidate: &str) -> bool {
        titles_match(Some(&s(target)), Some(&s(candidate)))
    }

    fn albums(target: &str, candidate: &str) -> bool {
        albums_match(Some(&s(target)), Some(&s(candidate)))
    }

    fn pick(
        results: &[Value],
        duration: i64,
        title: &str,
        artists: &[&str],
        album: &str,
    ) -> Option<Value> {
        pick_best(
            results,
            duration,
            title,
            Some(&names(artists)),
            album,
            &HashSet::new(),
        )
    }

    // ── _artists_overlap ──────────────────────────────────────────────────

    /// Mirrors `test_artists_overlap_true_when_shared_artist`.
    #[test]
    fn artists_overlap_true_when_shared_artist() {
        let result = json!({ "artists": [{ "name": "Mica Ferreira" }] });
        assert!(artists_overlap(Some(&names(&["Mica Ferreira"])), &result));
    }

    /// Mirrors `test_artists_overlap_false_for_unrelated_artist`.
    #[test]
    fn artists_overlap_false_for_unrelated_artist() {
        let result = json!({ "artists": [{ "name": "Kid Spirit" }, { "name": "Maggie Szabo" }] });
        assert!(!artists_overlap(Some(&names(&["Mica Ferreira"])), &result));
    }

    /// Mirrors `test_artists_overlap_true_when_any_credited_artist_matches`.
    #[test]
    fn artists_overlap_true_when_any_credited_artist_matches() {
        let result = json!({ "artists": [{ "name": "Solenne" }] });
        assert!(artists_overlap(
            Some(&names(&["Solenne", "Mica Ferreira"])),
            &result
        ));
    }

    /// Mirrors `test_artists_overlap_vacuously_true_without_target_artists`.
    #[test]
    fn artists_overlap_vacuously_true_without_target_artists() {
        let result = json!({ "artists": [{ "name": "Anyone" }] });
        assert!(artists_overlap(Some(&[]), &result));
        assert!(artists_overlap(None, &result));
    }

    /// Mirrors `test_artists_overlap_case_insensitive`.
    #[test]
    fn artists_overlap_case_insensitive() {
        let result = json!({ "artists": [{ "name": "MICA FERREIRA" }] });
        assert!(artists_overlap(Some(&names(&["mica ferreira"])), &result));
    }

    /// Mirrors `test_artists_overlap_ignores_leading_the`.
    #[test]
    fn artists_overlap_ignores_leading_the() {
        assert!(artists_overlap(
            Some(&names(&["Eden Project"])),
            &json!({ "artists": [{ "name": "The Eden Project" }] })
        ));
        assert!(artists_overlap(
            Some(&names(&["The Beatles"])),
            &json!({ "artists": [{ "name": "Beatles, and Someone" }] })
        ));
        assert!(!artists_overlap(
            Some(&names(&["Eden Project"])),
            &json!({ "artists": [{ "name": "EDEN" }] })
        ));
    }

    /// Mirrors `test_artists_overlap_splits_packed_credit`.
    #[test]
    fn artists_overlap_splits_packed_credit() {
        let packed =
            json!({ "artists": [{ "name": "JIRAYAUAI, DOUTH!, VITOR BUENO, and SAM SAM" }] });
        assert!(artists_overlap(
            Some(&names(&["JIRAYAUAI", "Douth!"])),
            &packed
        ));
        assert!(artists_overlap(Some(&names(&["Sam Sam"])), &packed));
        assert!(!artists_overlap(Some(&names(&["Ana Castela"])), &packed));
        let duo = json!({ "artists": [{ "name": "Rionegro & Solimões" }] });
        assert!(artists_overlap(
            Some(&names(&["Rionegro & Solimões"])),
            &duo
        ));
    }

    // ── _albums_match ─────────────────────────────────────────────────────

    /// Mirrors `test_albums_match_exact_casefold`.
    #[test]
    fn albums_match_exact_casefold() {
        assert!(albums("Equilibristi", "equilibristi"));
    }

    /// Mirrors `test_albums_match_tolerates_cosmetic_edition_suffix`.
    #[test]
    fn albums_match_tolerates_cosmetic_edition_suffix() {
        assert!(albums("Amber Field", "Amber Field (Deluxe)"));
        assert!(albums("Equilibristi", "Equilibristi (Deluxe Edition)"));
        assert!(albums("Unplugged", "Unplugged [Remastered 2011]"));
    }

    /// Mirrors `test_albums_match_rejects_version_qualified_suffix`.
    #[test]
    fn albums_match_rejects_version_qualified_suffix() {
        assert!(!albums("Nevermind", "Nevermind - Live"));
    }

    /// Mirrors `test_albums_match_rejects_different_albums`.
    #[test]
    fn albums_match_rejects_different_albums() {
        assert!(!albums(
            "Equilibristi",
            "Ferretti Bruno Conti Live al Foro Italico"
        ));
    }

    /// Mirrors `test_albums_match_short_names_do_not_collide`.
    #[test]
    fn albums_match_short_names_do_not_collide() {
        assert!(!albums("RIP", "Drip"));
    }

    /// Mirrors `test_albums_match_empty_is_false`.
    #[test]
    fn albums_match_empty_is_false() {
        assert!(!albums("", "Equilibristi"));
        assert!(!albums("Equilibristi", ""));
    }

    // ── _titles_match ─────────────────────────────────────────────────────

    /// Mirrors `test_titles_match_exact_casefold`.
    #[test]
    fn titles_match_exact_casefold() {
        assert!(titles("Quiet Static", "quiet static"));
    }

    /// Mirrors `test_titles_match_tolerates_only_whitespace_differences`.
    #[test]
    fn titles_match_tolerates_only_whitespace_differences() {
        assert!(titles("Quiet  Static", "Quiet Static"));
    }

    /// Mirrors `test_titles_match_tolerates_cosmetic_suffix`.
    #[test]
    fn titles_match_tolerates_cosmetic_suffix() {
        assert!(titles(
            "Quiet Static - Remastered 2023",
            "Quiet Static - Remastered 2023"
        ));
        assert!(titles("Quiet Static - Remastered 2023", "Quiet Static"));
        assert!(titles("Song (Radio Edit)", "Song"));
    }

    /// Mirrors `test_titles_match_rejects_unrelated_titles`.
    #[test]
    fn titles_match_rejects_unrelated_titles() {
        assert!(!titles("Quiet Static", "Paper Weight"));
        assert!(!titles("Quiet Static", "Faint Signal"));
    }

    /// Mirrors `test_titles_match_short_names_do_not_collide`.
    #[test]
    fn titles_match_short_names_do_not_collide() {
        assert!(!titles("U", "You & We"));
    }

    /// Mirrors `test_titles_match_rejects_containment`.
    #[test]
    fn titles_match_rejects_containment() {
        assert!(!titles("Storm - Live", "A Perfect Storm"));
        assert!(!titles("Storm", "A Perfect Storm"));
    }

    /// Mirrors `test_titles_match_live_target_rejects_studio_candidate`.
    #[test]
    fn titles_match_live_target_rejects_studio_candidate() {
        assert!(!titles("Wait It Out - Live", "Wait It Out"));
    }

    /// Mirrors `test_titles_match_accepts_differently_formatted_live_tag`.
    #[test]
    fn titles_match_accepts_differently_formatted_live_tag() {
        assert!(titles("Wait It Out - Live", "Wait It Out (Live)"));
        assert!(titles("Wait It Out - Live", "Wait It Out - Live"));
        assert!(!titles(
            "Wait It Out - Live",
            "Wait It Out (Live at Wembley)"
        ));
    }

    /// Mirrors `test_titles_match_title_with_dash_and_feat_suffix`.
    #[test]
    fn titles_match_title_with_dash_and_feat_suffix() {
        let cases: &[(&str, &str, bool)] = &[
            (
                "Tu - Na Sever, Ya - Na Yug",
                "Tu - Na Sever, Ya - Na Yug (feat. Ирина Билык)",
                true,
            ),
            ("Song - Remastered 2011", "Song (Remastered 2011)", true),
            ("Yellow - Live", "Yellow (Live)", true),
            ("Tubarões - Ao Vivo", "Tubarões", false),
            ("Yellow", "Yellow - Live", false),
            ("A - B", "A - B (Live)", false),
            ("Wait It Out - Live", "Wait It Out - Live at Wembley", false),
            ("A - B", "A - B - Bonus", false),
            ("U", "Unplugged", false),
        ];
        for (target, candidate, expected) in cases {
            assert_eq!(
                titles(target, candidate),
                *expected,
                "{target} / {candidate}"
            );
        }
    }

    /// Mirrors `test_titles_match_ignores_featuring_credits`.
    #[test]
    fn titles_match_ignores_featuring_credits() {
        let cases: &[(&str, &str, bool)] = &[
            (
                "Lantern Road (feat. Ines Baur, Tom Okoye & Vale) (Metal Cover)",
                "Lantern Road (Metal Cover) (feat. Ines Baur & Tom Okoye)",
                true,
            ),
            (
                "Paper Doll (Metal Version)",
                "Paper Doll feat. Ines Baur (feat. Ines Baur & Tom Okoye)",
                true,
            ),
            (
                "Paper Doll [ft. Ines Baur] (Live)",
                "Paper Doll (Live)",
                true,
            ),
            (
                "Paper Doll (feat. Ines Baur)",
                "Paper Doll (Live) (feat. Ines Baur)",
                false,
            ),
            (
                "Paper Doll (feat. Ines Baur) (Live)",
                "Paper Doll (feat. Tom Okoye)",
                false,
            ),
            (
                "Paper Doll (feat. Ines Baur)",
                "Glass Doll (feat. Ines Baur)",
                false,
            ),
            ("(feat. Ines Baur)", "(feat. Tom Okoye)", false),
            ("Six Ft Under (Demo)", "Six (Demo)", false),
        ];
        for (target, candidate, expected) in cases {
            assert_eq!(
                titles(target, candidate),
                *expected,
                "{target} / {candidate}"
            );
        }
    }

    /// Mirrors `test_titles_match_studio_target_rejects_live_candidate`.
    #[test]
    fn titles_match_studio_target_rejects_live_candidate() {
        assert!(!titles("Wait It Out", "Wait It Out (Live)"));
    }

    /// Mirrors `test_titles_match_rejects_remix_for_plain_target`.
    #[test]
    fn titles_match_rejects_remix_for_plain_target() {
        assert!(!titles("Fernglow", "Fernglow (DJ Koze Remix)"));
    }

    /// Mirrors `test_titles_match_qualifier_words_are_word_bounded`.
    #[test]
    fn titles_match_qualifier_words_are_word_bounded() {
        assert!(titles("Storm", "Storm (Olive Edition)"));
    }

    /// Mirrors `test_titles_match_spotify_dash_suffix_vs_parenthesised`.
    #[test]
    fn titles_match_spotify_dash_suffix_vs_parenthesised() {
        let pairs: &[(&str, &str)] = &[
            ("Tubarões - Ao Vivo", "Tubarões (Ao Vivo)"),
            (
                "Ai Cowboy - BeM Interior, Ao Vivo",
                "Ai Cowboy (BeM Interior, Ao Vivo)",
            ),
            (
                "Voltinha de Trator (Bom de Cama) - Ao Vivo",
                "Voltinha de Trator (Bom de Cama) (Ao Vivo)",
            ),
            ("Yellow - Live", "Yellow (Live)"),
            ("Song - Remastered 2011", "Song (Remastered 2011)"),
        ];
        for (spotify, ytm) in pairs {
            assert!(titles(spotify, ytm), "{spotify} / {ytm}");
            assert!(titles(ytm, spotify), "{ytm} / {spotify}");
        }
    }

    /// Mirrors `test_titles_match_keeps_live_and_studio_apart`.
    #[test]
    fn titles_match_keeps_live_and_studio_apart() {
        assert!(!titles("Tubarões - Ao Vivo", "Tubarões"));
        assert!(!titles("Tubarões", "Tubarões (Ao Vivo)"));
        assert!(!titles("Canción", "Canción (En Vivo)"));
    }

    /// Mirrors `test_titles_match_accepts_title_as_dash_segment`.
    #[test]
    fn titles_match_accepts_title_as_dash_segment() {
        let pairs: &[(&str, &str)] = &[
            ("Kuchizuke Diamond", "くちづけDiamond - Kuchizuke Diamond"),
            (
                "Smash Hit Theme",
                "Smash Hit OST - Smash Hit Theme Full Version - Douglas Holmquist",
            ),
            (
                "Tubarões - Ao Vivo",
                "Diego & Victor Hugo - Tubarões (Ao Vivo)",
            ),
        ];
        for (target, candidate) in pairs {
            assert!(titles(target, candidate), "{target} / {candidate}");
            assert!(titles(candidate, target), "{candidate} / {target}");
        }
    }

    /// Mirrors `test_titles_match_segment_rejections`.
    #[test]
    fn titles_match_segment_rejections() {
        let pairs: &[(&str, &str)] = &[
            (
                "Smash Hit Theme",
                "Smash Hit - All Boss Soundtracks - Artist",
            ),
            ("Yellow", "Yellow - Live"),
            ("Yellow", "Coldplay - Yellow - Remix"),
            ("Tubarões - Ao Vivo", "Diego & Victor Hugo - Tubarões"),
            ("Storm", "Artist - A Perfect Storm"),
        ];
        for (target, candidate) in pairs {
            assert!(!titles(target, candidate), "{target} / {candidate}");
        }
    }

    /// Mirrors `test_titles_match_rejects_other_language_version`.
    #[test]
    fn titles_match_rejects_other_language_version() {
        assert!(!titles("Song", "Song (Spanish Version)"));
        assert!(!titles("Song", "Song (Versión en Español)"));
        assert!(titles("Song", "Song (Remastered 2011)"));
    }

    // ── _pick_best album disambiguation ───────────────────────────────────

    /// Mirrors `test_pick_best_prefers_correct_album_over_closer_duration`.
    #[test]
    fn pick_best_prefers_correct_album_over_closer_duration() {
        let correct = song_row(
            "La mia strada",
            "Marco Ferretti",
            "Equilibristi",
            240,
            "right",
        );
        let wrong = song_row(
            "La mia strada",
            "Marco Ferretti",
            "Ferretti Bruno Conti Live al Foro Italico",
            238,
            "wrong",
        );
        let best = pick(
            &[wrong, correct],
            238,
            "La mia strada",
            &["Marco Ferretti"],
            "Equilibristi",
        )
        .unwrap();
        assert_eq!(best["videoId"], json!("right"));
    }

    /// Mirrors `test_pick_best_without_album_is_unchanged`.
    #[test]
    fn pick_best_without_album_is_unchanged() {
        let a = song_row("La mia strada", "Marco Ferretti", "Equilibristi", 240, "a");
        let b = song_row("La mia strada", "Marco Ferretti", "Live", 238, "b");
        let best = pick(&[a, b], 238, "La mia strada", &["Marco Ferretti"], "").unwrap();
        assert_eq!(best["videoId"], json!("b"));
    }

    /// Mirrors `test_pick_best_prefers_exact_album_match`.
    #[test]
    fn pick_best_prefers_exact_album_match() {
        let correct = song_row("Song", "Artist", "The Album", 200, "right");
        let other = song_row("Song", "Artist", "Some Compilation", 200, "other");
        let best = pick(&[other, correct], 200, "Song", &["Artist"], "The Album").unwrap();
        assert_eq!(best["videoId"], json!("right"));
    }

    /// Mirrors `test_pick_best_does_not_penalise_albumless_video_results`.
    #[test]
    fn pick_best_does_not_penalise_albumless_video_results() {
        let only = json!({
            "videoId": "vid",
            "title": "Song",
            "artists": [{ "name": "Artist" }],
            "duration_seconds": 200,
        });
        let best = pick(&[only], 200, "Song", &["Artist"], "Some Album").unwrap();
        assert_eq!(best["videoId"], json!("vid"));
    }

    // ── _pick_best rejects title-mismatched candidates ────────────────────

    /// Mirrors `test_pick_best_rejects_all_candidates_with_wrong_title`.
    #[test]
    fn pick_best_rejects_all_candidates_with_wrong_title() {
        let candidates = vec![
            song_row("Steps We Never Made", "Mica Ferreira", "", 307, "a"),
            song_row("Faint Signal", "Mica Ferreira", "", 161, "b"),
            song_row("Paper Weight", "Mica Ferreira", "", 172, "c"),
        ];
        let best = pick(
            &candidates,
            172,
            "Quiet Static - Remastered 2023",
            &["Mica Ferreira"],
            "",
        );
        assert!(best.is_none());
    }

    /// Mirrors `test_pick_best_rejects_title_collision_across_unrelated_artists`.
    #[test]
    fn pick_best_rejects_title_collision_across_unrelated_artists() {
        let kid_spirit = song_row(
            "Fallen Wires",
            "Kid Spirit",
            "Fallen Wires",
            165,
            "wrong-close",
        );
        let solenne = song_row("Fallen Wires", "Solenne", "Nightfall", 233, "wrong-far");
        let best = pick(
            &[kid_spirit, solenne],
            118,
            "Fallen Wires",
            &["Mica Ferreira"],
            "",
        );
        assert!(best.is_none());
    }

    /// Mirrors `test_pick_best_accepts_featured_artist_not_in_candidate_list`.
    #[test]
    fn pick_best_accepts_featured_artist_not_in_candidate_list() {
        let candidate = song_row("Fallen Wires", "Solenne", "Nightfall", 233, "right");
        let best = pick(
            &[candidate],
            233,
            "Fallen Wires",
            &["Solenne", "Mica Ferreira"],
            "",
        )
        .unwrap();
        assert_eq!(best["videoId"], json!("right"));
    }

    /// Mirrors `test_pick_best_accepts_guests_credited_after_the_version_tag`.
    #[test]
    fn pick_best_accepts_guests_credited_after_the_version_tag() {
        let candidate = song_row(
            "Lantern Road (Metal Cover) (feat. Ines Baur & Tom Okoye)",
            "Solenne",
            "",
            639,
            "right",
        );
        let best = pick(
            &[candidate],
            638,
            "Lantern Road (feat. Ines Baur, Tom Okoye & Vale) (Metal Cover)",
            &["Solenne", "Ines Baur", "Tom Okoye", "Vale"],
            "",
        )
        .unwrap();
        assert_eq!(best["videoId"], json!("right"));
    }

    /// Mirrors `test_pick_best_rejects_containment_match`.
    #[test]
    fn pick_best_rejects_containment_match() {
        let candidates = vec![song_row(
            "A Perfect Storm",
            "Mica Ferreira",
            "",
            185,
            "wrong",
        )];
        let best = pick(&candidates, 185, "Storm - Live", &["Mica Ferreira"], "");
        assert!(best.is_none());
    }

    /// Mirrors `test_pick_best_rejects_remix_when_no_plain_take_available`.
    #[test]
    fn pick_best_rejects_remix_when_no_plain_take_available() {
        let candidates = vec![song_row(
            "Fernglow (DJ Koze Remix)",
            "Mica Ferreira",
            "Amber Field (Deluxe)",
            363,
            "remix",
        )];
        let best = pick(
            &candidates,
            154,
            "Fernglow",
            &["Mica Ferreira"],
            "Amber Field",
        );
        assert!(best.is_none());
    }

    /// Mirrors `test_pick_best_accepts_deluxe_album_for_plain_target`.
    #[test]
    fn pick_best_accepts_deluxe_album_for_plain_target() {
        let candidates = vec![song_row(
            "Fernglow",
            "Mica Ferreira",
            "Amber Field (Deluxe)",
            154,
            "right",
        )];
        let best = pick(
            &candidates,
            154,
            "Fernglow",
            &["Mica Ferreira"],
            "Amber Field",
        )
        .unwrap();
        assert_eq!(best["videoId"], json!("right"));
    }

    /// Mirrors `test_pick_best_prefers_exact_title_match_over_studio_take`.
    #[test]
    fn pick_best_prefers_exact_title_match_over_studio_take() {
        let studio = song_row("North Bend", "Mica Ferreira", "Driftlight", 441, "studio");
        let live = song_row(
            "North Bend - Live",
            "Mica Ferreira",
            "After Hours",
            430,
            "live",
        );
        let best = pick(
            &[studio, live],
            430,
            "North Bend - Live",
            &["Mica Ferreira"],
            "",
        )
        .unwrap();
        assert_eq!(best["videoId"], json!("live"));
    }

    /// Mirrors `test_pick_best_errors_out_when_only_studio_take_available`.
    #[test]
    fn pick_best_errors_out_when_only_studio_take_available() {
        let studio_only = vec![song_row(
            "Wait It Out",
            "Mica Ferreira",
            "Driftlight",
            200,
            "studio",
        )];
        let best = pick(
            &studio_only,
            200,
            "Wait It Out - Live",
            &["Mica Ferreira"],
            "",
        );
        assert!(best.is_none());
    }

    /// Mirrors `test_pick_best_accepts_title_matching_candidate_among_noise`.
    #[test]
    fn pick_best_accepts_title_matching_candidate_among_noise() {
        let candidates = vec![
            song_row("Paper Weight", "Mica Ferreira", "", 172, "wrong"),
            song_row(
                "Quiet Static - Remastered 2023",
                "Mica Ferreira",
                "Driftlight",
                172,
                "right",
            ),
        ];
        let best = pick(
            &candidates,
            172,
            "Quiet Static - Remastered 2023",
            &["Mica Ferreira"],
            "Driftlight",
        )
        .unwrap();
        assert_eq!(best["videoId"], json!("right"));
    }
}
