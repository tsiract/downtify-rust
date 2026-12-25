//! Apple Music metadata (`EXT-07`, `RES-01`).
//!
//! Ports `downtify/metadata/apple_music.py`: artist bio/origin/formation/hero
//! data read from Apple Music's *internal* web-player catalog API, keyed off
//! ids resolved first through the keyless iTunes Search API. The internal API's
//! "developer token" is scraped out of `music.apple.com`'s own public JS bundle
//! (no Apple ID) and cached in memory until its JWT `exp` claim is near; the
//! catalog is split into per-country storefronts, so localisation goes through
//! the `l=` query parameter with a storefront/lang pair known to work.

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::{Regex, escape};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use tracing::debug;

use downtify_core::naming::file_name_key;

use crate::error::{Result, SourceError};
use crate::http::{HttpClient, headers};

const SEARCH_URL: &str = "https://itunes.apple.com/search";
const BROWSE_URL: &str = "https://music.apple.com/us/browse";
const CATALOG_URL: &str =
    "https://amp-api.music.apple.com/v1/catalog/{storefront}/artists/{artist_id}";
const TIMEOUT: u64 = 10; // seconds
const BUNDLE_TIMEOUT: u64 = 20; // seconds

// The exact header segment of the token's JWT ({"typ":"JWT","alg":"ES256",
// "kid":"WebPlayKid"}, base64url-encoded) - matching on this specific, stable
// prefix instead of a generic "any JWT-looking string" pattern avoids picking
// up one of the bundle's *other* embedded tokens (it also ships a
// per-storefront one, `kid` different, not accepted here).
const TOKEN_HEADER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiIsImtpZCI6IldlYlBsYXlLaWQifQ";
static TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"{}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
        escape(TOKEN_HEADER)
    ))
    .expect("valid regex")
});
static BUNDLE_SRC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"src="(/assets/index~[^"]+\.js)""#).expect("valid regex"));

// (storefront, language tag) known to work for each Downtify UI locale -
// confirmed live against `GET /v1/storefronts/<id>` and by round-tripping an
// actual artist bio and checking the response `url` echoed `?l=<tag>` back
// (silent fallback otherwise). Not just the country's own top-level domain:
// e.g. Greek is served by the `gr` storefront, but Bulgarian genuinely isn't
// offered by Apple Music at all (`bg` storefront only supports `en-GB`) - no
// substitute exists, so it falls back to English.
const DEFAULT_STOREFRONT_LANG: (&str, &str) = ("us", "en-US");

/// The `(storefront, language tag)` pair Apple Music serves *lang* from, or the
/// English default.
fn storefront_lang(lang: &str) -> (&'static str, &'static str) {
    match lang {
        "en" => ("us", "en-US"),
        "pt-BR" => ("br", "pt-BR"),
        "es" => ("es", "es-ES"),
        "fr" => ("fr", "fr-FR"),
        "tr" => ("tr", "tr"),
        "hu" => ("hu", "hu"),
        "bg" => ("bg", "en-GB"),
        "el" => ("gr", "el"),
        "it" => ("it", "it"),
        _ => DEFAULT_STOREFRONT_LANG,
    }
}

/// The cached web-play developer token and the JWT `exp` claim it expires at.
struct TokenCache {
    token: String,
    exp: f64,
}

static TOKEN_CACHE: LazyLock<Mutex<TokenCache>> = LazyLock::new(|| {
    Mutex::new(TokenCache {
        token: String::new(),
        exp: 0.0,
    })
});

/// `quote_plus`-style encoding: everything but the unreserved set is
/// percent-encoded, and spaces become `+`.
const QUOTE_PLUS_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn quote_plus(input: &str) -> String {
    utf8_percent_encode(input, QUOTE_PLUS_SET)
        .to_string()
        .replace("%20", "+")
}

/// A JSON string field as `&str`, empty for `null`/non-string.
fn opt_str(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

/// Python truthiness over a JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// `str(value)`, for the id fields the Python `str(...)` accesses produce.
fn id_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// `int(value)` (a JSON number or a numeric string), or `None`.
fn int_value(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Some(Value::String(text)) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

// ── Token scraping ────────────────────────────────────────────────
/// GET a URL as text with a per-request timeout, mapping failures to
/// [`SourceError`] (the original's `httpx.get(url, timeout=…)` +
/// `raise_for_status()` + `.text`).
async fn get_text_with_timeout(
    client: &HttpClient,
    url: &str,
    headers: HeaderMap,
    timeout_secs: u64,
) -> Result<String> {
    let response = client
        .raw()
        .get(url)
        .headers(headers)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .await
        .map_err(|source| SourceError::http(url, source))?;
    let response = response
        .error_for_status()
        .map_err(|source| SourceError::http(url, source))?;
    response
        .text()
        .await
        .map_err(|source| SourceError::http(url, source))
}

/// GET a URL as JSON with a per-request timeout, mapping failures to
/// [`SourceError`].
async fn get_json_with_timeout(
    client: &HttpClient,
    url: &str,
    headers: HeaderMap,
    timeout_secs: u64,
) -> Result<Value> {
    let response = client
        .raw()
        .get(url)
        .headers(headers)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .await
        .map_err(|source| SourceError::http(url, source))?;
    let response = response
        .error_for_status()
        .map_err(|source| SourceError::http(url, source))?;
    response
        .json::<Value>()
        .await
        .map_err(|source| SourceError::http(url, source))
}

/// Base64url-decode (padding optional), `None` on a stray character.
fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => continue,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// The JWT payload's `exp` claim as a float, or `0.0` on any failure.
fn decode_jwt_exp(token: &str) -> f64 {
    let Some(payload_b64) = token.split('.').nth(1) else {
        return 0.0;
    };
    let Some(payload) = base64url_decode(payload_b64) else {
        return 0.0;
    };
    let Ok(text) = String::from_utf8(payload) else {
        return 0.0;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return 0.0;
    };
    match value.get("exp") {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// The `/assets/index~…js` bundle path on `music.apple.com`'s browse page, or
/// an error when the page carries no web-player bundle link.
fn bundle_src(html: &str) -> Result<String> {
    BUNDLE_SRC_RE
        .captures(html)
        .map(|caps| caps[1].to_string())
        .ok_or_else(|| SourceError::Message("Could not find Apple Music web bundle".to_string()))
}

/// The public "web play" token inside a bundle's script, or an error when the
/// bundle carries none.
fn token_in_bundle(bundle: &str) -> Result<String> {
    TOKEN_RE
        .captures(bundle)
        .and_then(|caps| caps.get(0))
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| {
            SourceError::Message("Could not find Apple Music web token in bundle".to_string())
        })
}

/// Pull the current public "web play" developer token straight out of
/// `music.apple.com`'s own JS bundle - see module docs.
async fn scrape_web_token(client: &HttpClient) -> Result<String> {
    let html = get_text_with_timeout(client, BROWSE_URL, HeaderMap::new(), TIMEOUT).await?;
    let bundle_url = format!("https://music.apple.com{}", bundle_src(&html)?);
    let bundle =
        get_text_with_timeout(client, &bundle_url, HeaderMap::new(), BUNDLE_TIMEOUT).await?;
    token_in_bundle(&bundle)
}

/// The current token, reused while its cached `exp` is more than 60s away.
async fn current_token(client: &HttpClient) -> Result<String> {
    {
        let cache = TOKEN_CACHE.lock().unwrap();
        if !cache.token.is_empty() && cache.exp > unix_now() + 60.0 {
            return Ok(cache.token.clone());
        }
    }
    let token = scrape_web_token(client).await?;
    let exp = decode_jwt_exp(&token);
    {
        let mut cache = TOKEN_CACHE.lock().unwrap();
        cache.token = token.clone();
        cache.exp = exp;
    }
    Ok(token)
}

// ── Artist id resolution ──────────────────────────────────────────
/// The full iTunes Search API row for an exact name match - ignoring case and
/// the characters a file name can't hold, so `ACDC` matches `AC/DC` (see
/// [`file_name_key`]) - or `None` when the search answered and nothing matches.
///
/// Errors when the search itself failed: that is not "no such artist", and a
/// caller that saves what it finds must not treat it as one (see
/// [`lookup_artist_id`]).
async fn search_artist_row(client: &HttpClient, name: &str) -> Result<Option<Value>> {
    let text = name.trim();
    let wanted = file_name_key(text);
    if wanted.is_empty() {
        return Ok(None);
    }
    let params = format!("term={}&entity=musicArtist&limit=25", quote_plus(text));
    let url = format!("{SEARCH_URL}?{params}");
    let data = match get_json_with_timeout(client, &url, HeaderMap::new(), TIMEOUT).await {
        Ok(value) => value,
        Err(_) => {
            debug!("Apple Music artist id lookup failed");
            return Err(SourceError::Message(
                "Could not reach Apple Music".to_string(),
            ));
        }
    };
    let results = data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for row in &results {
        if file_name_key(opt_str(row.get("artistName"))) == wanted {
            return Ok(Some(row.clone()));
        }
    }
    Ok(None)
}

/// [`search_artist_row`], with a failed search reading as no match (`None`) -
/// for the callers where that is good enough. Shared by [`resolve_artist_id`]
/// (numeric id) and [`resolve_artist_slug_id`] (`slug/numeric-id`), so both
/// reuse the one search call/match loop.
async fn resolve_artist_row(client: &HttpClient, name: &str) -> Option<Value> {
    search_artist_row(client, name).await.ok().flatten()
}

/// Apple Music's numeric artist id for an exact name match, or `None`.
pub async fn resolve_artist_id(client: &HttpClient, name: &str) -> Option<String> {
    let row = resolve_artist_row(client, name).await?;
    row.get("artistId").and_then(id_string)
}

/// Like [`resolve_artist_id`], but a failed search errors instead of reading as
/// `None`: `None` here really means Apple Music has no artist by that name.
pub async fn lookup_artist_id(client: &HttpClient, name: &str) -> Result<Option<String>> {
    let row = search_artist_row(client, name).await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(row.get("artistId").and_then(id_string))
}

static ARTIST_LINK_SLUG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/artist/([^/?]+/\d+)").expect("valid regex"));

/// The `slug/numeric-id` part of a `music.apple.com` artist link, or `None`.
fn slug_from_link(link: &str) -> Option<String> {
    if !link.contains("music.apple.com") {
        return None;
    }
    ARTIST_LINK_SLUG_RE
        .captures(link)
        .map(|caps| caps[1].to_string())
}

/// *name*'s `slug/numeric-id` form (e.g. `'paramore/75950796'`) - the shape
/// `platforms_id.applemusic` needs - parsed straight out of the matched search
/// result's own `artistLinkUrl`, no extra request needed.
///
/// `None` if nothing matched, or the matched row's link isn't a
/// `music.apple.com` artist page - the search API occasionally returns a
/// same-named non-music result (an author, a book) even with
/// `entity=musicArtist`, confirmed live.
pub async fn resolve_artist_slug_id(client: &HttpClient, name: &str) -> Option<String> {
    let row = resolve_artist_row(client, name).await?;
    slug_from_link(opt_str(row.get("artistLinkUrl")))
}

// ── Catalog fetches ───────────────────────────────────────────────
fn catalog_url(storefront: &str, artist_id: &str) -> String {
    CATALOG_URL
        .replace("{storefront}", storefront)
        .replace("{artist_id}", artist_id)
}

fn catalog_headers(token: &str) -> HeaderMap {
    let authorization = format!("Bearer {token}");
    headers(&[
        ("Authorization", authorization.as_str()),
        ("Origin", "https://music.apple.com"),
        ("Referer", "https://music.apple.com/"),
    ])
}

/// Bio, origin, formation year, genre and hero colour for an Apple Music
/// artist id, localized to *lang* when a storefront supports it (see module
/// docs - falls back to that storefront's own default language rather than
/// erroring). Errors if the token can't be obtained or the request fails.
pub async fn fetch_artist_full(client: &HttpClient, artist_id: &str, lang: &str) -> Result<Value> {
    let (storefront, tag) = storefront_lang(lang);
    let failure =
        || SourceError::Message("Could not fetch artist info from Apple Music".to_string());

    let token = current_token(client).await.map_err(|_| failure())?;
    let query = format!(
        "extend={}&l={}",
        quote_plus("artistBio,bornOrFormed,origin,isGroup,hero"),
        quote_plus(tag)
    );
    let url = format!("{}?{}", catalog_url(storefront, artist_id), query);
    let payload = get_json_with_timeout(client, &url, catalog_headers(&token), TIMEOUT)
        .await
        .map_err(|_| failure())?;

    let rows = payload.get("data").and_then(Value::as_array);
    let attrs = rows
        .and_then(|items| items.first())
        .and_then(|first| first.get("attributes"))
        .cloned()
        .unwrap_or(Value::Null);

    let mut hero_bg = String::new();
    if let Some(content) = attrs
        .get("hero")
        .and_then(Value::as_array)
        .and_then(|hero| hero.first())
        .and_then(|first| first.get("content"))
        .and_then(Value::as_array)
        .and_then(|content| content.first())
    {
        hero_bg = opt_str(content.get("artwork").and_then(|a| a.get("bgColor"))).to_string();
    }

    let applemusic_id = ARTIST_LINK_SLUG_RE
        .captures(opt_str(attrs.get("url")))
        .map(|caps| caps[1].to_string())
        .unwrap_or_default();
    let genre = attrs
        .get("genreNames")
        .and_then(Value::as_array)
        .and_then(|items| items.iter().find_map(Value::as_str))
        .map(str::trim)
        .unwrap_or("");

    Ok(json!({
        "bio_html": opt_str(attrs.get("artistBio")),
        "origin": opt_str(attrs.get("origin")),
        "born_or_formed": opt_str(attrs.get("bornOrFormed")),
        "is_group": truthy(attrs.get("isGroup")),
        "genre": genre,
        "banner_bg_color": hero_bg,
        "applemusic_id": applemusic_id,
    }))
}

/// Apple's artwork servers make any size up to the original; nothing gains
/// from more than this for an artist photo or banner.
const ARTWORK_MAX_PX: i64 = 3000;

/// Editorial pictures that work as a wide artist banner, best first. Only
/// well-known artists have any. `centeredFullscreenBackground` (2:1) is a plain
/// photo; `bannerUber` (4:1) can carry a printed title.
const BANNER_ARTWORK_KEYS: [&str; 2] = ["centeredFullscreenBackground", "bannerUber"];

/// `{url, width, height}` for one of Apple's artwork objects, asked for at its
/// original size (at most [`ARTWORK_MAX_PX`] wide), or `None`. Apple's url is a
/// template (`.../{w}x{h}bb.jpg`).
fn artwork_image(artwork: &Value) -> Option<Value> {
    let object = artwork.as_object()?;
    let template = opt_str(object.get("url"));
    let mut width = int_value(object.get("width"))?;
    let mut height = int_value(object.get("height"))?;
    if template.is_empty() || !template.contains("{w}") || width <= 0 || height <= 0 {
        return None;
    }
    if width > ARTWORK_MAX_PX {
        height = (height as f64 * ARTWORK_MAX_PX as f64 / width as f64).round() as i64;
        width = ARTWORK_MAX_PX;
    }
    let crop = opt_str(object.get("defaultCropCode"));
    let crop = if crop.is_empty() { "bb" } else { crop };
    let url = template
        .replace("{w}", &width.to_string())
        .replace("{h}", &height.to_string())
        .replace("{c}", crop)
        .replace("{f}", "jpg");
    Some(json!({"url": url, "width": width, "height": height}))
}

/// An Apple Music artist's photo and wide banner at full size:
/// `{'photo': {url, width, height} | None, 'banner': ... | None}`.
///
/// The photo is the artist's own square picture (often 1,000 to 2,400 px, where
/// Spotify stops at 640). The banner is an editorial picture (see
/// [`BANNER_ARTWORK_KEYS`]) and only exists for well-known artists. Errors when
/// Apple Music didn't answer.
pub async fn artist_artwork(client: &HttpClient, artist_id: &str) -> Result<Value> {
    let (storefront, _tag) = DEFAULT_STOREFRONT_LANG;
    let failure = || SourceError::Message("Could not fetch artwork from Apple Music".to_string());

    let token = current_token(client).await.map_err(|_| failure())?;
    let query = format!("extend={}", quote_plus("editorialArtwork"));
    let url = format!("{}?{}", catalog_url(storefront, artist_id), query);
    let payload = get_json_with_timeout(client, &url, catalog_headers(&token), TIMEOUT)
        .await
        .map_err(|_| failure())?;

    let attrs = payload
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|first| first.get("attributes"))
        .cloned()
        .unwrap_or(Value::Null);

    let mut banner = Value::Null;
    if let Some(editorial) = attrs.get("editorialArtwork").filter(|v| v.is_object()) {
        for key in BANNER_ARTWORK_KEYS {
            if let Some(image) = editorial.get(key).and_then(artwork_image) {
                banner = image;
                break;
            }
        }
    }

    Ok(json!({
        "photo": attrs.get("artwork").and_then(artwork_image),
        "banner": banner,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storefront_lang_maps_locales_and_defaults() {
        assert_eq!(storefront_lang("en"), ("us", "en-US"));
        assert_eq!(storefront_lang("el"), ("gr", "el"));
        assert_eq!(storefront_lang("bg"), ("bg", "en-GB"));
        assert_eq!(storefront_lang("pt-BR"), ("br", "pt-BR"));
        assert_eq!(storefront_lang("zz"), ("us", "en-US"));
    }

    #[test]
    fn base64url_decode_handles_alphabet_and_padding() {
        assert_eq!(
            base64url_decode("eyJleHAiOjEyMzQ1Njc4OTB9").unwrap(),
            b"{\"exp\":1234567890}"
        );
        // Padded input decodes the same; url-safe alphabet maps to bytes.
        assert_eq!(base64url_decode("e30=").unwrap(), b"{}");
        assert_eq!(base64url_decode("-_-_").unwrap(), vec![0xFB, 0xFF, 0xBF]);
        assert!(base64url_decode("!!!!").is_none());
    }

    #[test]
    fn decode_jwt_exp_reads_claim_or_zero() {
        let with_exp = "header.eyJleHAiOjEyMzQ1Njc4OTB9.signature";
        assert_eq!(decode_jwt_exp(with_exp), 1234567890.0);
        // Payload without `exp`.
        assert_eq!(decode_jwt_exp("header.e30.sig"), 0.0);
        // No payload segment at all.
        assert_eq!(decode_jwt_exp("nope"), 0.0);
        // Payload isn't JSON.
        assert_eq!(decode_jwt_exp("h.bm90anNvbg.s"), 0.0);
    }

    #[test]
    fn slug_from_link_requires_apple_music_host_and_slug() {
        assert_eq!(
            slug_from_link("https://music.apple.com/us/artist/paramore/75950796"),
            Some("paramore/75950796".to_string())
        );
        assert_eq!(
            slug_from_link("https://example.com/artist/paramore/75950796"),
            None
        );
        assert_eq!(
            slug_from_link("https://music.apple.com/us/artist/paramore"),
            None
        );
    }

    // ---- `tests/test_apple_music.py` (mirror) ----

    /// The token of `test_apple_music.py`: the exact JWT header segment plus a
    /// stub payload/signature.
    fn fake_token() -> String {
        format!("{TOKEN_HEADER}.eyJleHAiOjk5OTk5OTk5OTl9.sig")
    }

    /// Mirrors `test_scrape_web_token_extracts_token_from_bundle`: the browse
    /// page's bundle link is read and the token pulled out of that bundle.
    #[test]
    fn scrape_web_token_extracts_token_from_bundle() {
        let browse_html = r#"<script src="/assets/index~abc123.js"></script>"#;
        assert_eq!(bundle_src(browse_html).unwrap(), "/assets/index~abc123.js");
        let bundle_js = format!(r#"const t="{}";"#, fake_token());
        assert_eq!(token_in_bundle(&bundle_js).unwrap(), fake_token());
    }

    /// Mirrors `test_scrape_web_token_missing_bundle_link_raises`.
    #[test]
    fn scrape_web_token_missing_bundle_link_raises() {
        let error = bundle_src("<html></html>").unwrap_err();
        assert!(format!("{error}").contains("bundle"));
    }

    /// Mirrors `test_scrape_web_token_missing_token_in_bundle_raises`.
    #[test]
    fn scrape_web_token_missing_token_in_bundle_raises() {
        let error = token_in_bundle("no token here").unwrap_err();
        assert!(format!("{error}").contains("token"));
    }

    #[test]
    fn artwork_image_rewrites_template_and_caps_size() {
        let image = artwork_image(&json!({
            "url": "https://x/{w}x{h}bb.jpg",
            "width": 1000,
            "height": 1000
        }))
        .unwrap();
        assert_eq!(image["url"], "https://x/1000x1000bb.jpg");
        assert_eq!(image["width"], 1000);
        assert_eq!(image["height"], 1000);

        let capped = artwork_image(&json!({
            "url": "https://a/{w}x{h}bb.jpg",
            "width": 4000,
            "height": 2000
        }))
        .unwrap();
        assert_eq!(capped["width"], 3000);
        assert_eq!(capped["height"], 1500);
        assert_eq!(capped["url"], "https://a/3000x1500bb.jpg");

        let cropped = artwork_image(&json!({
            "url": "https://a/{w}x{h}{c}.{f}",
            "width": 100,
            "height": 200,
            "defaultCropCode": "sr"
        }))
        .unwrap();
        assert_eq!(cropped["url"], "https://a/100x200sr.jpg");
    }

    #[test]
    fn artwork_image_rejects_unusable_input() {
        assert!(artwork_image(&json!("nope")).is_none());
        assert!(
            artwork_image(&json!({
                "url": "https://a/x.jpg",
                "width": 100,
                "height": 100
            }))
            .is_none()
        );
        assert!(
            artwork_image(&json!({
                "url": "https://a/{w}.jpg",
                "width": 0,
                "height": 10
            }))
            .is_none()
        );
    }

    #[test]
    fn truthy_matches_python() {
        assert!(!truthy(None));
        assert!(!truthy(Some(&json!(null))));
        assert!(!truthy(Some(&json!(false))));
        assert!(!truthy(Some(&json!(0))));
        assert!(!truthy(Some(&json!(""))));
        assert!(truthy(Some(&json!(true))));
        assert!(truthy(Some(&json!(-1))));
        assert!(truthy(Some(&json!("x"))));
        assert!(truthy(Some(&json!([1]))));
    }

    #[test]
    fn id_string_and_int_value_read_scalar_shapes() {
        assert_eq!(id_string(&json!(123)), Some("123".to_string()));
        assert_eq!(id_string(&json!("abc")), Some("abc".to_string()));
        assert_eq!(id_string(&json!(null)), None);

        assert_eq!(int_value(Some(&json!(1000))), Some(1000));
        assert_eq!(int_value(Some(&json!("1000"))), Some(1000));
        assert_eq!(int_value(Some(&json!(null))), None);
        assert_eq!(int_value(Some(&json!("x"))), None);
    }
}
