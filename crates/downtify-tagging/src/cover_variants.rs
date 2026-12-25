//! Bigger copies of a playlist picture than its service lists.
//!
//! Spotify and Deezer keep each picture in fixed sizes, and their pages list
//! only some of them:
//!
//! * Spotify's editorial playlists ("Disney Hits", "Today's Top Hits",
//!   "This Is …") list 64, 300 and 640 px (`ab67706f0000000{1,2,3}`), while
//!   the same address with `…04` is the picture at 1280 px.
//! * Spotify-made mixes and "This Is" covers (`pickasso` pictures) come at
//!   150, 320, 640 and 1280 px (`f00d`, `deef`, `cafe`, `bada`); some pages
//!   list only the 320 px one.
//! * Deezer lists a playlist's picture at 1000 px at most, and serves it at
//!   1200 px when asked.
//!
//! [`larger_variants`] gives those addresses, largest first. Nothing
//! guarantees one exists for every picture, so a caller tries them in order
//! and falls back to the address it was given. Ports
//! `downtify/tagging/cover_variants.py`.

use std::sync::LazyLock;

use regex::Regex;

/// A Spotify image host (`i.scdn.co`, the regional `image-cdn` hosts, the
/// `pickasso` covers and the `mosaic` four-album montage).
static SPOTIFY_HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^https?://(?:i\.scdn\.co|image-cdn-[a-z0-9]+\.spotifycdn\.com|pickasso\.spotifycdn\.com|mosaic\.scdn\.co)/",
    )
    .expect("valid regex")
});

/// Editorial playlist pictures: 64 / 300 / 640 px listed, 1280 px not.
static EDITORIAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"ab67706f0000000[1-4]").expect("valid regex"));
const EDITORIAL_LARGEST: &str = "ab67706f00000004";

/// Spotify-made pictures (mixes, "This Is"): 150 / 320 / 640 / 1280 px.
static MADE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"ab67c0de0000(?:f00d|deef|cafe|bada)").expect("valid regex"));
const MADE_LARGEST: &str = "ab67c0de0000bada";

/// Spotify's four-album mosaic of a playlist with no picture of its own.
static MOSAIC_SIZE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(https?://mosaic\.scdn\.co/)\d+/").expect("valid regex"));

/// A Deezer playlist picture, whose size sits in the path.
static DEEZER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(https?://(?:cdn-images\.dzcdn\.net|e-cdns-images\.dzcdn\.net)/images/playlist/[0-9a-f]+/)\d+x\d+(-.*)$",
    )
    .expect("valid regex")
});
const DEEZER_LARGEST: u32 = 1200;

/// A URL's scheme and host, for the size-independent picture id.
static HOST_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[^/]+/").expect("valid regex"));

/// A YouTube Music thumbnail's `=w<w>-h<h>…` size suffix.
static THUMBNAIL_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"=w\d+-h\d+.*$").expect("valid regex"));

/// Addresses of the picture at `url` in sizes bigger than (or the same as)
/// the ones its service lists, largest first; never `url` itself. Empty for
/// any other address.
pub fn larger_variants(url: &str) -> Vec<String> {
    if url.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    if SPOTIFY_HOST.is_match(url) {
        if EDITORIAL.is_match(url) {
            out.push(EDITORIAL.replace(url, EDITORIAL_LARGEST).into_owned());
        } else if MADE.is_match(url) {
            out.push(MADE.replace(url, MADE_LARGEST).into_owned());
        } else if MOSAIC_SIZE.is_match(url) {
            out.push(MOSAIC_SIZE.replace(url, "${1}640/").into_owned());
        }
    } else if let Some(found) = DEEZER.captures(url) {
        out.push(format!(
            "{}{}x{}{}",
            &found[1], DEEZER_LARGEST, DEEZER_LARGEST, &found[2]
        ));
    }
    out.retain(|candidate| candidate != url);
    out
}

/// `url` with its size left out: two addresses of the same picture at
/// different sizes give the same id, a new picture a new one.
pub fn picture_id(url: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    if SPOTIFY_HOST.is_match(url) {
        let url = EDITORIAL.replace(url, "ab67706f0000000*");
        let url = MADE.replace(&url, "ab67c0de0000*");
        let url = MOSAIC_SIZE.replace(&url, "${1}*/");
        // i.scdn.co and image-cdn-<region>.spotifycdn.com serve the same
        // pictures under the same path.
        return HOST_PREFIX.replace(&url, "spotify:").into_owned();
    }
    if let Some(found) = DEEZER.captures(url) {
        return format!("{}*{}", &found[1], &found[2]);
    }
    // YouTube Music: the size is a "=w1200-h1200…" suffix.
    THUMBNAIL_SUFFIX.replace(url, "").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- `tests/test_cover_upgrade.py` (mirror) ----

    /// A `pickasso` (Spotify-made) picture at `size`.
    fn made(size: &str) -> String {
        format!(
            "https://pickasso.spotifycdn.com/image/ab67c0de0000{size}/dt/v1/img/topic/chill/06HL4z0CvFAxyc27GXpf02/en"
        )
    }

    /// A Deezer playlist picture at `size` x `size`.
    fn deezer(size: u32) -> String {
        format!(
            "https://cdn-images.dzcdn.net/images/playlist/0b92c2f9e94a1a3650f0de769c4fc07c/{size}x{size}-000000-80-0-0.jpg"
        )
    }

    #[test]
    fn an_editorial_playlist_is_asked_for_at_1280px() {
        // Mirrors `test_an_editorial_playlist_is_asked_for_at_1280px`.
        for listed in ["ab67706f00000002", "ab67706f00000003"] {
            let url = format!("https://i.scdn.co/image/{listed}59466c5f516e22f9029c3549");
            assert_eq!(
                larger_variants(&url),
                vec![
                    "https://i.scdn.co/image/ab67706f0000000459466c5f516e22f9029c3549".to_string()
                ]
            );
        }
    }

    #[test]
    fn a_spotify_mix_is_asked_for_at_1280px() {
        // Mirrors `test_a_spotify_mix_is_asked_for_at_1280px`.
        assert_eq!(larger_variants(&made("deef")), vec![made("bada")]);
        // Already the biggest: nothing else to ask for.
        assert!(larger_variants(&made("bada")).is_empty());
    }

    #[test]
    fn a_deezer_playlist_is_asked_for_at_1200px() {
        // Mirrors `test_a_deezer_playlist_is_asked_for_at_1200px`.
        assert_eq!(larger_variants(&deezer(1000)), vec![deezer(1200)]);
    }

    #[test]
    fn other_addresses_have_no_bigger_variant() {
        // Mirrors `test_other_addresses_have_no_bigger_variant`.
        assert!(larger_variants("").is_empty());
        assert!(larger_variants("https://lh3.googleusercontent.com/x=w1200").is_empty());
        assert!(larger_variants("https://i.scdn.co/image/ab67616d0000b273abc").is_empty());
    }

    #[test]
    fn the_same_picture_at_another_size_has_the_same_id() {
        // Mirrors `test_the_same_picture_at_another_size_has_the_same_id`.
        let small = "https://i.scdn.co/image/ab67706f00000002aaa";
        let large = "https://image-cdn-fa.spotifycdn.com/image/ab67706f00000004aaa";
        assert_eq!(picture_id(small), picture_id(large));
        assert_ne!(
            picture_id(small),
            picture_id("https://i.scdn.co/image/ab67706f00000002bbb")
        );
        assert_eq!(picture_id(&made("deef")), picture_id(&made("bada")));
        assert_eq!(picture_id(&deezer(1000)), picture_id(&deezer(1200)));
    }
}
