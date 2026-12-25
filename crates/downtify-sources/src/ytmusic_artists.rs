//! The YouTube Music artist surface the monitor resolver and the artist
//! picker need (`RES-01`, `EXT-02`, `API-13-02`).
//!
//! The Python original resolves a watched Spotify artist through YouTube Music
//! (`providers.search_artists`, `artist_info_from_channel_id`) and turns a
//! `music.youtube.com/@handle` link into a `UC…` channel id
//! (`resolve_artist_channel_id`). This module ports those three calls onto the
//! same InnerTube transport the search client uses ([`InnerTubeSearch`]).
//!
//! Only the parts the monitor needs live here; the discography shelves, the
//! album and top-song listings and the matching helpers stay with the providers
//! they belong to.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use crate::error::{Result, SourceError};
use crate::http::HttpClient;
use crate::matching::text_or_empty;
use crate::ytmusic_search::InnerTubeSearch;

/// The size a YouTube Music thumbnail is asked for
/// (`DEFAULT_COVER_RESOLUTION`): the release's master image, resized by the CDN.
pub const DEFAULT_COVER_RESOLUTION: i64 = 1200;

/// The `params` that ask the search for the *artists* shelf
/// (`ytmusicapi.SearchFilter.ARTISTS`).
const FILTER_ARTISTS: &str = "EgWKAQIgAWoKEAkQChAFEAMQBA==";

/// A two-row item or responsive list item that links an artist channel.
const ARTIST_PAGE_TYPE: &str = "MUSIC_PAGE_TYPE_ARTIST";

/// The response wrappers a search/browse answer nests its shelves under, walked
/// in this fixed order so the flattened rows keep the response's own document
/// order (`serde_json` stores object keys sorted otherwise).
const STRUCTURAL_KEYS: [&str; 18] = [
    "contents",
    "content",
    "items",
    "tabs",
    "tabRenderer",
    "sectionListRenderer",
    "tabbedSearchResultsRenderer",
    "singleColumnBrowseResultsRenderer",
    "twoColumnBrowseResultsRenderer",
    "musicShelfRenderer",
    "musicCardShelfRenderer",
    "musicPlaylistShelfRenderer",
    "musicCarouselShelfRenderer",
    "gridRenderer",
    "continuationContents",
    "musicShelfContinuation",
    "musicResponsiveListItemRenderer",
    "musicTwoRowItemRenderer",
];

/// `=w60-h60-…` on a YouTube thumbnail, whatever the size the response sent.
static THUMBNAIL_SIZE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"=w\d+-h\d+.*$").unwrap());

/// A YouTube Music cover asked for at *size* pixels (`resize_thumbnail`).
pub fn resize_thumbnail(url: &str, size: i64) -> String {
    if url.is_empty() {
        return String::new();
    }
    THUMBNAIL_SIZE_RE
        .replace(url, format!("=w{size}-h{size}-l90-rj"))
        .into_owned()
}

/// Search YouTube Music for artists matching *query*.
///
/// Returns lightweight artist summaries (`{artist_id, name, cover_url, url,
/// source}`), the rows the artist-suggestion picker expects. A failed search
/// answers an empty list, matching the original which logs and carries on
/// rather than failing the request.
pub async fn search_artists(client: &HttpClient, query: &str, limit: usize) -> Vec<Value> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let inner = InnerTubeSearch::with_client(client.clone());
    let body = json!({
        "query": query,
        "params": FILTER_ARTISTS,
        "context": inner.request_context(),
    });
    match inner.send("search", &body).await {
        Ok(response) => {
            let mut rows = artists_from_response(&response);
            rows.truncate(limit);
            rows
        }
        Err(error) => {
            tracing::warn!(%error, "YouTube Music artist search failed");
            Vec::new()
        }
    }
}

/// An artist's display name from their channel page (`artist_info_from_channel_id`
/// name half); an empty string when the page names no artist.
pub async fn artist_name_from_channel_id(client: &HttpClient, channel_id: &str) -> Result<String> {
    let trimmed = channel_id.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let inner = InnerTubeSearch::with_client(client.clone());
    let body = json!({ "browseId": trimmed, "context": inner.request_context() });
    let response = inner.send("browse", &body).await?;
    Ok(header_title(&response))
}

/// Turn an `'artist'` id from the YouTube link parser into a `UC…` channel id.
///
/// A channel id is returned as is; an `@handle` is resolved through YouTube
/// Music's own URL resolver (`navigation/resolve_url`). A handle that isn't an
/// artist raises [`SourceError`] (`resolve_artist_channel_id`).
pub async fn resolve_artist_channel_id(
    client: &HttpClient,
    channel_or_handle: &str,
) -> Result<String> {
    let value = channel_or_handle.trim();
    if value.starts_with("UC") {
        return Ok(value.to_string());
    }
    if !value.starts_with('@') {
        return Err(SourceError::Message(format!(
            "Not a YouTube channel id or handle: {value:?}"
        )));
    }
    let inner = InnerTubeSearch::with_client(client.clone());
    let body = json!({ "url": format!("https://music.youtube.com/{value}") });
    let response = inner.send("navigation/resolve_url", &body).await?;
    let browse_id = nav(&response, &["endpoint", "browseEndpoint", "browseId"])
        .and_then(Value::as_str)
        .unwrap_or("");
    if !browse_id.starts_with("UC") {
        return Err(SourceError::Message(format!(
            "No YouTube Music artist found for {value}"
        )));
    }
    Ok(browse_id.to_string())
}

/// Every artist row of a YouTube Music search response, as summaries.
pub fn artists_from_response(response: &Value) -> Vec<Value> {
    let mut renderers = Vec::new();
    collect_renderers(response, &mut renderers);
    renderers.iter().filter_map(artist_row).collect()
}

/// Collect the artist list-item renderers, depth-first, preserving array order.
fn collect_renderers(node: &Value, out: &mut Vec<Value>) {
    match node {
        Value::Array(items) => {
            for item in items {
                collect_renderers(item, out);
            }
        }
        Value::Object(map) => {
            for key in STRUCTURAL_KEYS {
                if let Some(child) = map.get(key) {
                    if key == "musicResponsiveListItemRenderer" || key == "musicTwoRowItemRenderer"
                    {
                        out.push(child.clone());
                    }
                    collect_renderers(child, out);
                }
            }
        }
        _ => {}
    }
}

/// One list-item renderer as an artist summary, or `None` when it isn't an
/// artist row (a song, album or playlist entry).
fn artist_row(renderer: &Value) -> Option<Value> {
    let channel = nav(
        renderer,
        &["navigationEndpoint", "browseEndpoint", "browseId"],
    )
    .and_then(Value::as_str)?;
    let page_type = nav(
        renderer,
        &["navigationEndpoint", "browseEndpoint", "pageType"],
    )
    .and_then(Value::as_str);
    if page_type != Some(ARTIST_PAGE_TYPE) && !channel.starts_with("UC") {
        return None;
    }
    let name = row_name(renderer);
    let channel = channel.trim();
    if name.is_empty() || !channel.starts_with("UC") {
        return None;
    }
    Some(json!({
        "artist_id": channel,
        "name": name,
        "cover_url": row_cover(renderer),
        "url": format!("https://music.youtube.com/channel/{channel}"),
        "source": "youtube",
    }))
}

/// A row's name: the first flex column for a list item, its `title` otherwise.
fn row_name(renderer: &Value) -> String {
    if let Some(first) = renderer
        .get("flexColumns")
        .and_then(Value::as_array)
        .and_then(|columns| columns.first())
        && let Some(text) = nav(
            first,
            &["musicResponsiveListItemFlexColumnRenderer", "text"],
        )
    {
        let name = runs_text(text);
        if !name.is_empty() {
            return name;
        }
    }
    match renderer.get("title") {
        Some(title) => runs_text(title),
        None => String::new(),
    }
}

/// A row's largest thumbnail, asked for at the default cover size.
fn row_cover(renderer: &Value) -> String {
    let Some(thumbnails) = nav(
        renderer,
        &[
            "thumbnail",
            "musicThumbnailRenderer",
            "thumbnail",
            "thumbnails",
        ],
    )
    .and_then(Value::as_array) else {
        return String::new();
    };
    let raw = thumbnails
        .iter()
        .rev()
        .map(|thumb| text_or_empty(thumb.get("url")))
        .find(|url| !url.is_empty())
        .unwrap_or_default();
    resize_thumbnail(&raw, crate::providers::cover_resolution())
}

/// The artist name in a channel page's header, `""` when it names none.
fn header_title(response: &Value) -> String {
    for path in [
        &["header", "musicImmersiveHeaderRenderer", "title"][..],
        &["header", "musicVisualHeaderRenderer", "title"][..],
        &["header", "musicDetailHeaderRenderer", "title"][..],
        &["header", "musicHeaderRenderer", "title"][..],
    ] {
        if let Some(text) = nav(response, path) {
            let name = runs_text(text).trim().to_string();
            if !name.is_empty() {
                return name;
            }
        }
    }
    String::new()
}

/// Join a `text` object's runs (or its `simpleText`).
fn runs_text(node: &Value) -> String {
    if let Some(runs) = node.get("runs").and_then(Value::as_array) {
        return runs
            .iter()
            .map(|run| text_or_empty(run.get("text")))
            .collect();
    }
    text_or_empty(node.get("simpleText"))
}

/// Walk a `[key, key, …]` path down a JSON value.
fn nav<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thumbnail_is_asked_for_at_the_default_size() {
        assert_eq!(
            resize_thumbnail("https://lh3.googleusercontent.com/abc=w60-h60-l90-rj", 1200),
            "https://lh3.googleusercontent.com/abc=w1200-h1200-l90-rj"
        );
        // A URL without a size suffix is left alone.
        assert_eq!(
            resize_thumbnail("https://lh3.googleusercontent.com/abc", 1200),
            "https://lh3.googleusercontent.com/abc"
        );
        assert_eq!(resize_thumbnail("", 1200), "");
    }

    #[test]
    fn an_artists_shelf_flattens_to_summaries() {
        let response = json!({
            "contents": {
                "tabbedSearchResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "contents": [
                                                {"musicResponsiveListItemRenderer": {
                                                    "flexColumns": [
                                                        {"musicResponsiveListItemFlexColumnRenderer": {
                                                            "text": {"runs": [{"text": "Coldplay"}]}
                                                        }}
                                                    ],
                                                    "navigationEndpoint": {"browseEndpoint": {
                                                        "browseId": "UCcoldplay0000000000000",
                                                        "pageType": "MUSIC_PAGE_TYPE_ARTIST"
                                                    }},
                                                    "thumbnail": {"musicThumbnailRenderer": {"thumbnail": {"thumbnails": [
                                                        {"url": "https://lh3.example/abc=w60-h60-l90-rj"}
                                                    ]}}}
                                                }},
                                                {"musicResponsiveListItemRenderer": {
                                                    "flexColumns": [
                                                        {"musicResponsiveListItemFlexColumnRenderer": {
                                                            "text": {"runs": [{"text": "Not an artist"}]}
                                                        }}
                                                    ],
                                                    "playNavigationEndpoint": {"watchEndpoint": {"videoId": "abc123XYZ_-"}}
                                                }}
                                            ]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let rows = artists_from_response(&response);
        assert_eq!(rows.len(), 1, "the song row is dropped");
        assert_eq!(rows[0]["artist_id"], json!("UCcoldplay0000000000000"));
        assert_eq!(rows[0]["name"], json!("Coldplay"));
        assert_eq!(rows[0]["source"], json!("youtube"));
        assert_eq!(
            rows[0]["url"],
            json!("https://music.youtube.com/channel/UCcoldplay0000000000000")
        );
        assert_eq!(
            rows[0]["cover_url"],
            json!("https://lh3.example/abc=w1200-h1200-l90-rj")
        );
    }

    #[test]
    fn a_two_row_artist_item_is_recognised_by_page_type() {
        let renderer = json!({
            "title": {"runs": [{"text": "Coldplay"}]},
            "navigationEndpoint": {"browseEndpoint": {
                "browseId": "UCcoldplay0000000000000",
                "pageType": "MUSIC_PAGE_TYPE_ARTIST"
            }}
        });
        let row = artist_row(&renderer).unwrap();
        assert_eq!(row["name"], json!("Coldplay"));
        assert_eq!(row["cover_url"], json!(""));
    }

    #[test]
    fn an_album_row_is_not_an_artist() {
        let renderer = json!({
            "title": {"runs": [{"text": "Parachutes"}]},
            "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_parachutes"}}
        });
        assert!(artist_row(&renderer).is_none());
    }

    #[test]
    fn the_channel_header_names_the_artist() {
        let response = json!({
            "header": {"musicImmersiveHeaderRenderer": {"title": {"runs": [{"text": "Coldplay"}]}}}
        });
        assert_eq!(header_title(&response), "Coldplay");
        assert_eq!(header_title(&json!({})), "");
    }

    #[tokio::test]
    async fn a_channel_id_is_returned_as_is_without_a_lookup() {
        // A `UC…` id never hits the network.
        let client = HttpClient::new();
        assert_eq!(
            resolve_artist_channel_id(&client, " UCabc123 ")
                .await
                .unwrap(),
            "UCabc123"
        );
        assert!(
            resolve_artist_channel_id(&client, "not-a-handle")
                .await
                .is_err()
        );
    }
}
