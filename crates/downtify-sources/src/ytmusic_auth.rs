//! YouTube Music lookups signed in with the uploaded `cookies.txt` (`UP-08`).
//!
//! The downloads have used the YouTube cookies for a long time, but the
//! YouTube Music lookups (albums, playlists, searches, artists) were always
//! made as a guest. A guest doesn't see Premium-only songs: an album lists
//! them without a video, so they quietly fell out of it (upstream
//! `henriquesebastiao/downtify#761`, tracked here as `UP-08`).
//!
//! `ytmusicapi` signs in "as a browser" when it is given the request headers
//! of a signed-in tab: the `cookie` header, `x-goog-authuser` and an
//! `authorization` header holding `SAPISIDHASH`. The real hash is worked out
//! again for every request from the `__Secure-3PAPISID` cookie, so the header
//! only has to say which kind of sign-in it is. This module builds those
//! headers from a Netscape `cookies.txt`, mirroring the Python
//! `downtify/sources/ytmusic_auth.py`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue};

/// The cookie every signed-in request is signed with. Without it a cookie jar
/// can't sign anybody in, and the lookups stay a guest's.
pub const SAPISID_COOKIE: &str = "__Secure-3PAPISID";

/// Says "browser sign-in" to YouTube Music; the hash itself is replaced on
/// every request (see the module docstring).
const AUTHORIZATION_PLACEHOLDER: &str = "SAPISIDHASH 0_0";

/// Netscape cookie lines have exactly these 7 tab-separated fields.
const NETSCAPE_FIELD_COUNT: usize = 7;

/// One cookie from a Netscape `cookies.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cookie {
    domain: String,
    name: String,
    value: String,
    /// Unix seconds; `0` is a session cookie (never expired).
    expires: i64,
}

impl Cookie {
    /// Whether the cookie is past its expiry at `now`.
    fn is_expired(&self, now: i64) -> bool {
        self.expires != 0 && self.expires <= now
    }
}

/// Whether `domain` is a YouTube host (`_is_youtube_host`).
fn is_youtube_host(domain: &str) -> bool {
    let host = domain.trim_start_matches('.').to_ascii_lowercase();
    host == "youtube.com" || host.ends_with(".youtube.com")
}

/// Split `text` into its Netscape cookie records (`_cookie_lines`).
///
/// Comments and blank lines are dropped. `#HttpOnly_` is a real prefix
/// browsers' export extensions write on otherwise normal records, so it is
/// unwrapped rather than treated as a comment.
fn parse_cookies(text: &str) -> Vec<Cookie> {
    let mut records = Vec::new();
    for raw_line in text.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#HttpOnly_") {
            line = rest;
        } else if line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != NETSCAPE_FIELD_COUNT {
            continue;
        }
        records.push(Cookie {
            domain: fields[0].to_string(),
            name: fields[5].to_string(),
            value: fields[6].to_string(),
            expires: fields[4].trim().parse::<i64>().unwrap_or(0),
        });
    }
    records
}

/// Insert `value` under `name`, replacing an earlier value for the same name.
fn upsert(pairs: &mut Vec<(String, String)>, name: String, value: String) {
    if let Some(slot) = pairs.iter_mut().find(|(existing, _)| *existing == name) {
        slot.1 = value;
    } else {
        pairs.push((name, value));
    }
}

/// ytmusicapi's browser sign-in headers from a Netscape `cookies.txt` body
/// (`auth_headers`, the pure half).
///
/// `None` when the text can't sign anybody in (no YouTube cookies, or no
/// [`SAPISID_COOKIE`]): the lookups then stay a guest's, exactly as before.
fn auth_headers_from_text(text: &str, now: i64) -> Option<HeaderMap> {
    let mut cookies = parse_cookies(text);
    // The broadest domain first, so a cookie `music.youtube.com` set for
    // itself wins over the same name set for all of `.youtube.com`.
    cookies.sort_by_key(|cookie| cookie.domain.trim_start_matches('.').len());
    let mut pairs: Vec<(String, String)> = Vec::new();
    for cookie in &cookies {
        if !is_youtube_host(&cookie.domain) || cookie.value.is_empty() || cookie.is_expired(now) {
            continue;
        }
        upsert(&mut pairs, cookie.name.clone(), cookie.value.clone());
    }
    if !pairs
        .iter()
        .any(|(name, value)| name == SAPISID_COOKIE && !value.is_empty())
    {
        return None;
    }
    let cookie_header = pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");
    let mut headers = HeaderMap::new();
    headers.insert(COOKIE, HeaderValue::from_str(&cookie_header).ok()?);
    headers.insert(
        HeaderName::from_static("x-goog-authuser"),
        HeaderValue::from_static("0"),
    );
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_static(AUTHORIZATION_PLACEHOLDER),
    );
    Some(headers)
}

/// ytmusicapi's browser sign-in headers from the cookies.txt at `path`.
///
/// `None` when the file can't sign anybody in (unreadable, no YouTube
/// cookies, or no [`SAPISID_COOKIE`]).
pub fn auth_headers(path: &Path) -> Option<HeaderMap> {
    let text = std::fs::read_to_string(path).ok()?;
    auth_headers_from_text(&text, unix_now())
}

/// Who `headers` sign in as: the [`SAPISID_COOKIE`] value, or `""` for a guest
/// (`signed_in_as`). Only compared in memory, never logged.
pub fn signed_in_as(headers: Option<&HeaderMap>) -> String {
    let Some(cookie) = headers
        .and_then(|headers| headers.get(COOKIE))
        .and_then(|value| value.to_str().ok())
    else {
        return String::new();
    };
    for part in cookie.split(';') {
        if let Some((name, value)) = part.trim().split_once('=')
            && name == SAPISID_COOKIE
        {
            return value.to_string();
        }
    }
    String::new()
}

/// The current Unix time in seconds.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One Netscape record line.
    fn line(domain: &str, name: &str, value: &str, expires: i64) -> String {
        format!("{domain}\tTRUE\t/\tFALSE\t{expires}\t{name}\t{value}")
    }

    fn write_jar(text: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "downtify-ytmusic-auth-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn no_sapisid_cookie_signs_nobody_in() {
        let text = line(".youtube.com", "SID", "abc", 0);
        assert!(auth_headers_from_text(&text, 0).is_none());
    }

    #[test]
    fn an_empty_body_signs_nobody_in() {
        assert!(auth_headers_from_text("", 0).is_none());
        assert!(auth_headers_from_text("# a comment\n\n", 0).is_none());
    }

    #[test]
    fn a_signed_in_jar_builds_the_browser_headers() {
        let text = [
            line(".youtube.com", "SID", "s", 0),
            line(".youtube.com", SAPISID_COOKIE, "secret", 0),
        ]
        .join("\n");
        let headers = auth_headers_from_text(&text, 0).unwrap();
        assert_eq!(headers.get("x-goog-authuser").unwrap(), "0");
        assert_eq!(
            headers.get(AUTHORIZATION).unwrap(),
            AUTHORIZATION_PLACEHOLDER
        );
        let cookie = headers.get(COOKIE).unwrap().to_str().unwrap();
        assert!(cookie.contains(&format!("{SAPISID_COOKIE}=secret")));
        assert!(cookie.contains("SID=s"));
        assert_eq!(signed_in_as(Some(&headers)), "secret");
    }

    #[test]
    fn a_guest_reports_no_signed_in_identity() {
        assert_eq!(signed_in_as(None), "");
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static("SID=abc"));
        assert_eq!(signed_in_as(Some(&headers)), "");
    }

    #[test]
    fn httponly_lines_are_read_and_comments_skipped() {
        let text = [
            "# Netscape HTTP Cookie File".to_string(),
            format!("#HttpOnly_{}", line(".youtube.com", SAPISID_COOKIE, "h", 0)),
            line(".youtube.com", "SID", "s", 0),
            "not-a-cookie-line".to_string(),
        ]
        .join("\n");
        let headers = auth_headers_from_text(&text, 0).unwrap();
        assert_eq!(signed_in_as(Some(&headers)), "h");
    }

    #[test]
    fn a_non_youtube_host_is_ignored() {
        let text = line(".example.com", SAPISID_COOKIE, "x", 0);
        assert!(auth_headers_from_text(&text, 0).is_none());
    }

    #[test]
    fn an_expired_cookie_is_dropped() {
        let now = 1_000_000;
        let text = line(".youtube.com", SAPISID_COOKIE, "old", now - 1);
        assert!(auth_headers_from_text(&text, now).is_none());
        let live = line(".youtube.com", SAPISID_COOKIE, "live", now + 10);
        assert_eq!(
            signed_in_as(auth_headers_from_text(&live, now).as_ref()),
            "live"
        );
    }

    #[test]
    fn the_narrowest_domain_wins_for_the_same_name() {
        let now = 0;
        let text = [
            line(".youtube.com", SAPISID_COOKIE, "broad", now + 10),
            line("music.youtube.com", SAPISID_COOKIE, "narrow", now + 10),
        ]
        .join("\n");
        assert_eq!(
            signed_in_as(auth_headers_from_text(&text, now).as_ref()),
            "narrow"
        );
    }

    #[test]
    fn auth_headers_reads_the_file_and_a_missing_one_is_a_guest() {
        let path = write_jar(&line(".youtube.com", SAPISID_COOKIE, "file", 0));
        let headers = auth_headers(&path).unwrap();
        assert_eq!(signed_in_as(Some(&headers)), "file");
        std::fs::remove_file(&path).ok();

        assert!(auth_headers(Path::new("/no/such/cookies.txt")).is_none());
    }
}
