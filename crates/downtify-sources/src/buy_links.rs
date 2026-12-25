//! Where to buy a song, an album or an artist's music
//! (`downtify/discovery/buy_links.py`).
//!
//! For a song (or an album, or an artist) this lists, in order: the iTunes
//! Store item itself with its price ([`crate::itunes::store_match`]), a
//! search on Bandcamp, a search on Qobuz, and the artist's own website when
//! their saved profile has one. Nothing is bought or tracked here — the only
//! request made is the iTunes lookup.
//!
//! [`build_links`] is the pure half (Python's `buy_links` with its `lookup`
//! injected) and [`buy_links`] wires it to the live iTunes lookup, so the
//! link shaping is tested offline.

use serde_json::{Value, json};

use crate::http::HttpClient;
use crate::itunes;

/// What is being bought (`KIND_TRACK` / `KIND_ALBUM` / `KIND_ARTIST`).
pub const KIND_TRACK: &str = "track";
/// An album (`KIND_ALBUM`).
pub const KIND_ALBUM: &str = "album";
/// An artist (`KIND_ARTIST`).
pub const KIND_ARTIST: &str = "artist";

/// The country whose store is searched when the request names none.
const DEFAULT_COUNTRY: &str = "US";

/// What each store calls the kind of item in its search (`_BANDCAMP_TYPES`).
fn bandcamp_type(kind: &str) -> &'static str {
    match kind {
        KIND_TRACK => "t",
        KIND_ALBUM => "a",
        _ => "b",
    }
}

/// What each store calls the kind of item in its search (`_QOBUZ_TYPES`).
fn qobuz_type(kind: &str) -> &'static str {
    match kind {
        KIND_TRACK => "tracks",
        KIND_ALBUM => "albums",
        _ => "artists",
    }
}

/// A two-letter store country, upper-case; the US store otherwise
/// (`normalize_country`).
pub fn normalize_country(value: &str) -> String {
    let text = value.trim();
    let upper = text.to_ascii_uppercase();
    if upper.len() == 2 && upper.chars().all(|ch| ch.is_ascii_alphabetic()) {
        upper
    } else {
        DEFAULT_COUNTRY.to_string()
    }
}

/// An artist's website as a link (`website_url`): `http(s)` as it is, a bare
/// domain made `https`, anything else (another scheme, nothing) `''`.
pub fn website_url(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return String::new();
    }
    let lowered = text.to_ascii_lowercase();
    if lowered.starts_with("http://") || lowered.starts_with("https://") {
        return text.to_string();
    }
    // Another scheme (`mailto:`, `ftp:`, …) is not a website.
    if let Some(colon) = text.find(':') {
        let scheme = &text[..colon];
        if !scheme.is_empty()
            && scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'))
        {
            return String::new();
        }
    }
    format!("https://{text}")
}

/// What is being bought (`kind_of`): a song when there is a title, else an
/// album when there is one, else everything by the artist.
pub fn kind_of(title: &str, album: &str) -> &'static str {
    if !title.is_empty() {
        return KIND_TRACK;
    }
    if !album.is_empty() {
        return KIND_ALBUM;
    }
    KIND_ARTIST
}

/// `{kind, query, links}` for a song, album or artist (`buy_links`), looking
/// the item up in the iTunes Store first.
pub async fn buy_links(
    client: &HttpClient,
    artist: &str,
    title: &str,
    album: &str,
    country: &str,
    website: &str,
) -> Value {
    let artist = artist.trim();
    let title = title.trim();
    let album = album.trim();
    let kind = kind_of(title, album);
    let country = normalize_country(country);
    let query = match kind {
        KIND_TRACK => join_parts(&[artist, title]),
        KIND_ALBUM => join_parts(&[artist, album]),
        _ => join_parts(&[artist]),
    };
    let found = if artist.is_empty() {
        None
    } else {
        match itunes::store_match(client, kind, artist, title, album, &country).await {
            Ok(row) => row,
            Err(err) => {
                tracing::debug!(error = %err, "iTunes Store lookup failed for {query:?}");
                None
            }
        }
    };
    build_links(kind, &country, &query, found, website)
}

/// The link rows, with the iTunes row already resolved (`buy_links`'s body,
/// Python's `lookup` injected). Each link is
/// `{store, label, url, match, price, currency}`; `match` says the link opens
/// the item itself (`false`: a search for it), `price` is set only on an
/// iTunes Store item sold on its own.
pub fn build_links(
    kind: &str,
    country: &str,
    query: &str,
    found: Option<Value>,
    website: &str,
) -> Value {
    let mut links = vec![
        itunes_link(country, query, found),
        link(
            "bandcamp",
            "Bandcamp",
            &format!(
                "https://bandcamp.com/search?q={}&item_type={}",
                quote_plus(query),
                bandcamp_type(kind)
            ),
            false,
            Value::Null,
            "",
        ),
        link(
            "qobuz",
            "Qobuz",
            &format!(
                "https://www.qobuz.com/us-en/search/{}/{}",
                qobuz_type(kind),
                quote_safe_empty(query)
            ),
            false,
            Value::Null,
            "",
        ),
    ];
    let site = website_url(website);
    if !site.is_empty() {
        links.push(link(
            "website",
            "Official website",
            &site,
            true,
            Value::Null,
            "",
        ));
    }
    json!({ "kind": kind, "query": query, "links": links })
}

/// One link row (`_link`).
fn link(store: &str, label: &str, url: &str, matched: bool, price: Value, currency: &str) -> Value {
    json!({
        "store": store,
        "label": label,
        "url": url,
        "match": matched,
        "price": price,
        "currency": currency,
    })
}

/// The iTunes Store link (`_itunes_link`): the item itself when the lookup
/// found it, an Apple Music search otherwise.
fn itunes_link(country: &str, query: &str, found: Option<Value>) -> Value {
    if let Some(row) = found
        && let Some(url) = row.get("url").and_then(Value::as_str)
    {
        let price = row.get("price").cloned().unwrap_or(Value::Null);
        let currency = row.get("currency").and_then(Value::as_str).unwrap_or("");
        return link("itunes", "iTunes Store", url, true, price, currency);
    }
    link(
        "itunes",
        "iTunes Store",
        &format!(
            "https://music.apple.com/{}/search?term={}",
            country.to_ascii_lowercase(),
            quote_plus(query)
        ),
        false,
        Value::Null,
        "",
    )
}

/// `' '.join(part for part in parts if part)`.
fn join_parts(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `urllib.parse.quote_plus`: unreserved bytes kept, a space `+`, the rest
/// percent-encoded.
fn quote_plus(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `urllib.parse.quote(text, safe='')`: unreserved bytes kept, everything else
/// (including a space and `/`) percent-encoded.
fn quote_safe_empty(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn country_defaults_to_us_and_uppercases_a_valid_code() {
        assert_eq!(normalize_country(""), "US");
        assert_eq!(normalize_country("us"), "US");
        assert_eq!(normalize_country(" gb "), "GB");
        assert_eq!(normalize_country("USA"), "US");
        assert_eq!(normalize_country("1x"), "US");
    }

    #[test]
    fn a_bare_domain_becomes_https_and_another_scheme_is_dropped() {
        assert_eq!(website_url("artist.com"), "https://artist.com");
        assert_eq!(website_url("http://artist.com"), "http://artist.com");
        assert_eq!(website_url("mailto:x@y.z"), "");
        assert_eq!(website_url(""), "");
    }

    #[test]
    fn the_kind_follows_title_then_album() {
        assert_eq!(kind_of("Song", ""), KIND_TRACK);
        assert_eq!(kind_of("", "Album"), KIND_ALBUM);
        assert_eq!(kind_of("", ""), KIND_ARTIST);
    }

    #[test]
    fn quote_helpers_encode_a_space_differently() {
        assert_eq!(quote_plus("a b/c"), "a+b%2Fc");
        assert_eq!(quote_safe_empty("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn build_links_falls_back_to_an_apple_music_search() {
        let rows = build_links("track", "GB", "Coldplay Yellow", None, "coldplay.com");
        assert_eq!(rows["kind"], json!("track"));
        assert_eq!(rows["query"], json!("Coldplay Yellow"));
        let links = rows["links"].as_array().unwrap();
        assert_eq!(links.len(), 4);
        assert_eq!(links[0]["store"], json!("itunes"));
        assert_eq!(links[0]["match"], json!(false));
        assert_eq!(
            links[0]["url"],
            json!("https://music.apple.com/gb/search?term=Coldplay+Yellow")
        );
        assert_eq!(links[1]["store"], json!("bandcamp"));
        assert_eq!(
            links[1]["url"],
            json!("https://bandcamp.com/search?q=Coldplay+Yellow&item_type=t")
        );
        assert_eq!(links[2]["store"], json!("qobuz"));
        assert_eq!(
            links[2]["url"],
            json!("https://www.qobuz.com/us-en/search/tracks/Coldplay%20Yellow")
        );
        assert_eq!(links[3]["store"], json!("website"));
        assert_eq!(links[3]["match"], json!(true));
    }

    #[test]
    fn build_links_uses_a_found_itunes_item_with_its_price() {
        let found = json!({"url": "https://music.apple.com/gb/album/x/1", "price": 1.29, "currency": "GBP"});
        let rows = build_links("track", "GB", "Coldplay Yellow", Some(found), "");
        let links = rows["links"].as_array().unwrap();
        assert_eq!(links[0]["match"], json!(true));
        assert_eq!(links[0]["price"], json!(1.29));
        assert_eq!(links[0]["currency"], json!("GBP"));
        // No website, so only the three named stores.
        assert_eq!(links.len(), 3);
    }
}
