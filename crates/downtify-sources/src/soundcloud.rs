//! SoundCloud track-link classification (`RES-09`).
//!
//! Ports `parse_soundcloud_url` / `soundcloud_track_url` from
//! `downtify/sources/providers.py`. This half is I/O-free: it decides whether a
//! pasted link is a SoundCloud *track* and returns its canonical URL (the query
//! string, i.e. the `?si=` share tags, dropped). The yt-dlp-backed metadata
//! lookup that consumes it lives with the download layer.

use percent_encoding::percent_decode_str;
use serde_json::Value;

use crate::matching::text_or_empty;

/// Hosts accepted as SoundCloud.
const SOUNDCLOUD_HOSTS: [&str; 3] = ["soundcloud.com", "www.soundcloud.com", "m.soundcloud.com"];

/// First path segments that are a site page rather than a user.
const SOUNDCLOUD_PAGES: [&str; 16] = [
    "charts",
    "discover",
    "feed",
    "messages",
    "mobile",
    "notifications",
    "pages",
    "people",
    "search",
    "settings",
    "stations",
    "stream",
    "tags",
    "terms-of-use",
    "upload",
    "you",
];

/// Second path segments that are a tab of a user page, not a track.
const SOUNDCLOUD_USER_TABS: [&str; 10] = [
    "albums",
    "comments",
    "followers",
    "following",
    "likes",
    "popular-tracks",
    "reposts",
    "sets",
    "spotlight",
    "tracks",
];

/// `[\w-]+` — a URL-safe slug segment.
fn is_slug(part: &str) -> bool {
    !part.is_empty()
        && part
            .chars()
            .all(|c| c == '_' || c == '-' || c.is_alphanumeric())
}

/// Split a parsed URL path into non-empty percent-decoded segments.
fn path_segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|part| !part.is_empty())
        .map(|part| percent_decode_str(part).decode_utf8_lossy().into_owned())
        .collect()
}

/// Minimal URL split good enough for the hosts SoundCloud uses.
struct SimpleUrl<'a> {
    scheme: &'a str,
    host: &'a str,
    has_credentials: bool,
    path: &'a str,
}

/// Parse `scheme://[user[:pass]@]host/path`; `None` when malformed.
fn split_url(text: &str) -> Option<SimpleUrl<'_>> {
    let (scheme, rest) = text.split_once("://")?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return None;
    }
    // Drop the query string and fragment (`?si=` share tags) from the path.
    let path = path.split(['?', '#']).next().unwrap_or("");
    let (userinfo, host) = match authority.rsplit_once('@') {
        Some((userinfo, host)) => (Some(userinfo), host),
        None => (None, authority),
    };
    // Strip an explicit port from the host.
    let host = host.split(':').next().unwrap_or(host);
    Some(SimpleUrl {
        scheme,
        host,
        has_credentials: userinfo.is_some_and(|info| !info.is_empty()),
        path,
    })
}

/// `('track', canonical URL)` for a SoundCloud track link, else `None`.
///
/// Accepts `soundcloud.com/<user>/<track>` (`www.`/`m.`, with or without the
/// scheme) and a private track's `/<user>/<track>/s-<token>`. Sets, a user's own
/// tabs and short `on.soundcloud.com` links are not tracks here. The canonical
/// URL drops the query string.
pub fn parse_soundcloud_url(url: &str) -> Option<(&'static str, String)> {
    let raw = url.trim();
    if raw.is_empty() {
        return None;
    }
    let text = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let parsed = split_url(&text)?;
    let host = parsed.host.to_ascii_lowercase();
    if !matches!(parsed.scheme, "http" | "https")
        || parsed.has_credentials
        || !SOUNDCLOUD_HOSTS.contains(&host.as_str())
    {
        return None;
    }
    let parts = path_segments(parsed.path);
    let private = parts.len() == 3 && parts[2].starts_with("s-");
    if parts.len() != 2 && !private {
        return None;
    }
    if parts.iter().any(|part| !is_slug(part))
        || SOUNDCLOUD_PAGES.contains(&parts[0].to_ascii_lowercase().as_str())
        || SOUNDCLOUD_USER_TABS.contains(&parts[1].to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some((
        "track",
        format!("https://soundcloud.com/{}", parts.join("/")),
    ))
}

/// The SoundCloud track `song` is known to be, else `None`: the
/// `soundcloud_url` a retry pasted, or the link a SoundCloud song was resolved
/// from.
pub fn soundcloud_track_url(song: &Value) -> Option<String> {
    let mut candidates: Vec<Option<&Value>> = vec![song.get("soundcloud_url")];
    if song.get("source").and_then(Value::as_str) == Some("soundcloud") {
        candidates.push(song.get("url"));
    }
    for raw in candidates {
        let text = text_or_empty(raw);
        if let Some((_, canonical)) = parse_soundcloud_url(&text) {
            return Some(canonical);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plain_track_links_are_canonicalised() {
        assert_eq!(
            parse_soundcloud_url("https://soundcloud.com/artist/song"),
            Some(("track", "https://soundcloud.com/artist/song".to_string()))
        );
    }

    #[test]
    fn scheme_less_and_www_links_are_accepted() {
        assert_eq!(
            parse_soundcloud_url("www.soundcloud.com/artist/song"),
            Some(("track", "https://soundcloud.com/artist/song".to_string()))
        );
        assert_eq!(
            parse_soundcloud_url("m.soundcloud.com/artist/song"),
            Some(("track", "https://soundcloud.com/artist/song".to_string()))
        );
    }

    #[test]
    fn query_strings_are_dropped() {
        assert_eq!(
            parse_soundcloud_url("https://soundcloud.com/artist/song?si=abc123"),
            Some(("track", "https://soundcloud.com/artist/song".to_string()))
        );
    }

    #[test]
    fn private_tracks_keep_their_secret_token() {
        assert_eq!(
            parse_soundcloud_url("https://soundcloud.com/artist/song/s-abcdEFGH"),
            Some((
                "track",
                "https://soundcloud.com/artist/song/s-abcdEFGH".to_string()
            ))
        );
    }

    #[test]
    fn sets_and_tabs_and_site_pages_are_rejected() {
        assert_eq!(
            parse_soundcloud_url("https://soundcloud.com/artist/sets/my-set"),
            None
        );
        assert_eq!(
            parse_soundcloud_url("https://soundcloud.com/artist/tracks"),
            None
        );
        assert_eq!(parse_soundcloud_url("https://soundcloud.com/search"), None);
        assert_eq!(parse_soundcloud_url("https://on.soundcloud.com/abc"), None);
    }

    #[test]
    fn credentials_are_rejected() {
        assert_eq!(
            parse_soundcloud_url("https://user:pass@soundcloud.com/artist/song"),
            None
        );
    }

    #[test]
    fn track_url_prefers_the_explicit_retry_link() {
        let song = json!({"soundcloud_url": "https://soundcloud.com/a/b"});
        assert_eq!(
            soundcloud_track_url(&song),
            Some("https://soundcloud.com/a/b".to_string())
        );
    }

    #[test]
    fn track_url_uses_the_resolved_link_only_for_soundcloud_songs() {
        let soundcloud = json!({
            "source": "soundcloud",
            "url": "https://soundcloud.com/a/c"
        });
        assert_eq!(
            soundcloud_track_url(&soundcloud),
            Some("https://soundcloud.com/a/c".to_string())
        );
        let other = json!({"source": "spotify", "url": "https://soundcloud.com/a/c"});
        assert_eq!(soundcloud_track_url(&other), None);
    }
}
