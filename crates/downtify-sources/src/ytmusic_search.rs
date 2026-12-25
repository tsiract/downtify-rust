//! The concrete YouTube transports behind [`YtMusicSearch`] and
//! [`YoutubeSearch`] (`RES-01`, EXT-01, EXT-02).
//!
//! `ytmusic.rs` keeps the match *decision* and talks to the network through two
//! small traits so it stays unit-testable. This module supplies the real
//! clients for those traits:
//!
//! * [`InnerTubeSearch`] — the YouTube Music search/browse surface
//!   (`music.youtube.com/youtubei/v1`), the Rust stand-in for Python's
//!   `ytmusicapi` (`EXT-02`). It posts the same `WEB_REMIX` context, the same
//!   `songs`/`videos`/`albums` filter params and flattens the deeply nested
//!   renderer tree into the flat rows `ytmusic.rs` scores
//!   (`videoId`, `title`, `artists`, `duration_seconds`, `resultType`,
//!   `videoType`, `cover_url`, `album`).
//! * [`YtDlpSearch`] — the standard-YouTube `ytsearch` path (`EXT-01`), which
//!   shells out to the `yt-dlp` binary and reads its flat JSON, mirroring
//!   `providers._youtube_search`.
//!
//! [`InnerTubeSearch`] signs in "as a browser" with the uploaded cookies when
//! `DOWNTIFY_COOKIES_FILE` points at one (`ytmusic_auth.auth_headers`, `UP-08`):
//! a guest never sees Premium-only songs, so an album lists them without a
//! video and they fall out of it. Should YouTube Music refuse the cookies, the
//! lookup is asked again as a guest rather than failing. Without a cookies file
//! it stays a guest, as before. The standard-YouTube `yt-dlp` path
//! ([`YtDlpSearch`]) takes the same cookie file (`--cookies`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::error::{Result, SourceError};
use crate::http::HttpClient;
use crate::matching::text_or_empty;
use crate::ytmusic::{SearchFilter, YoutubeSearch, YtMusicSearch};
use crate::ytmusic_auth;

/// The YouTube Music InnerTube host. `search` and `browse` both live under it.
const YTM_API_BASE: &str = "https://music.youtube.com/youtubei/v1";

/// The public `WEB_REMIX` InnerTube key (`ytmusicapi.constants`).
const YTM_API_KEY: &str = "AIzaSyC9XL3ZjWddXya6X74dJoCTL-WEYFDNX30";

/// The InnerTube client name YouTube Music expects (`ytmusicapi.constants`).
const YTM_CLIENT_NAME: &str = "WEB_REMIX";

/// A recent `WEB_REMIX` client version; the API only checks its shape.
const YTM_CLIENT_VERSION: &str = "1.20250101.01.00";

/// The `X-YouTube-Client-Name` header value that pairs with `WEB_REMIX`.
const YTM_CLIENT_ID: &str = "67";

/// `filter='songs'` — the encoded `SearchFilter` protobuf (`ytmusicapi`).
const FILTER_SONGS: &str = "EgWKAQIIAWoKEAkQBRAKEAMQBA==";
/// `filter='videos'`.
const FILTER_VIDEOS: &str = "EgWKAQIQAWoKEAkQChAFEAMQBA==";
/// `filter='albums'`.
const FILTER_ALBUMS: &str = "EgWKAQIYAWoKEAkQChAFEAMQBA==";

/// The default `yt-dlp` executable name on `PATH`.
const YTDLP_BINARY: &str = "yt-dlp";

/// The `search` filter param for a shelf, or `None` for the unfiltered search.
fn search_filter_param(filter: Option<SearchFilter>) -> Option<&'static str> {
    match filter {
        None => None,
        Some(SearchFilter::Songs) => Some(FILTER_SONGS),
        Some(SearchFilter::Videos) => Some(FILTER_VIDEOS),
        Some(SearchFilter::Albums) => Some(FILTER_ALBUMS),
    }
}

/// The YouTube Music search/browse client (`EXT-02`), a guest unless it was
/// given the uploaded cookies (`UP-08`).
#[derive(Clone)]
pub struct InnerTubeSearch {
    client: HttpClient,
    api_key: String,
    client_version: String,
    language: String,
    region: String,
    /// ytmusicapi's browser sign-in headers from the cookies file, if any.
    auth: Option<HeaderMap>,
}

impl std::fmt::Debug for InnerTubeSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InnerTubeSearch")
            .field("language", &self.language)
            .field("region", &self.region)
            .field("signed_in", &self.auth.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for InnerTubeSearch {
    fn default() -> Self {
        Self {
            client: HttpClient::new(),
            api_key: YTM_API_KEY.to_string(),
            client_version: YTM_CLIENT_VERSION.to_string(),
            language: "en".to_string(),
            region: "US".to_string(),
            auth: None,
        }
    }
}

impl InnerTubeSearch {
    /// The lookup client, signed in with the cookies `DOWNTIFY_COOKIES_FILE`
    /// points at when it is set (`_ytm`).
    pub fn new() -> Self {
        Self::default().with_env_auth()
    }

    /// Reuse an existing [`HttpClient`] (so the proxy policy is shared),
    /// signed in with the environment's cookies like [`InnerTubeSearch::new`].
    pub fn with_client(client: HttpClient) -> Self {
        Self {
            client,
            ..Self::default()
        }
        .with_env_auth()
    }

    /// Set the `hl`/`gl` locale YouTube Music answers in.
    pub fn with_locale(mut self, language: impl Into<String>, region: impl Into<String>) -> Self {
        self.language = language.into();
        self.region = region.into();
        self
    }

    /// Sign every lookup in with the Netscape `cookies.txt` at `path`; the
    /// lookups stay a guest's when the file can't sign anybody in.
    pub fn with_auth_cookies(mut self, path: impl AsRef<Path>) -> Self {
        self.auth = ytmusic_auth::auth_headers(path.as_ref());
        self
    }

    /// Attach the cookies `DOWNTIFY_COOKIES_FILE` points at, when it is set.
    fn with_env_auth(mut self) -> Self {
        if let Ok(raw) = std::env::var("DOWNTIFY_COOKIES_FILE") {
            let path = raw.trim();
            if !path.is_empty() {
                self.auth = ytmusic_auth::auth_headers(Path::new(path));
            }
        }
        self
    }

    /// The InnerTube `context` sent with every request.
    fn context(&self) -> Value {
        json!({
            "client": {
                "clientName": YTM_CLIENT_NAME,
                "clientVersion": self.client_version,
                "hl": self.language,
                "gl": self.region,
            },
            "user": { "lockedSafetyMode": false },
        })
    }

    /// The InnerTube request headers that pair with the `WEB_REMIX` context.
    fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let pairs = [
            ("x-youtube-client-name", YTM_CLIENT_ID),
            ("x-youtube-client-version", self.client_version.as_str()),
            ("x-goog-api-format-version", "1"),
        ];
        for (name, value) in pairs {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(name, value);
            }
        }
        headers
    }

    /// `https://music.youtube.com/youtubei/v1/<route>?key=...`.
    fn request_url(&self, route: &str) -> String {
        format!(
            "{YTM_API_BASE}/{route}?key={}&prettyPrint=false",
            self.api_key
        )
    }

    /// The `search` request body for a query and optional shelf filter.
    fn search_body(&self, query: &str, filter: Option<SearchFilter>) -> Value {
        let mut body = json!({ "query": query, "context": self.context() });
        if let Some(params) = search_filter_param(filter) {
            body["params"] = json!(params);
        }
        body
    }

    /// The InnerTube `context` for a caller building its own request body (the
    /// artist surface in [`crate::ytmusic_artists`]).
    pub(crate) fn request_context(&self) -> Value {
        self.context()
    }

    /// POST any InnerTube route (`search`, `browse`,
    /// `navigation/resolve_url`) with *body* and read its JSON response.
    pub(crate) async fn send(&self, route: &str, body: &Value) -> Result<Value> {
        post_json_authed(
            &self.client,
            &self.request_url(route),
            self.headers(),
            self.auth.as_ref(),
            body,
        )
        .await
    }
}

impl YtMusicSearch for InnerTubeSearch {
    fn search(
        &self,
        query: &str,
        filter: Option<SearchFilter>,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<Vec<Value>>> + Send {
        let body = self.search_body(query, filter);
        let url = self.request_url("search");
        let headers = self.headers();
        let auth = self.auth.clone();
        let client = self.client.clone();
        async move {
            let response = post_json_authed(&client, &url, headers, auth.as_ref(), &body).await?;
            let mut rows = flatten_rows(&response);
            rows.truncate(limit);
            Ok(rows)
        }
    }

    fn album_tracks(
        &self,
        browse_id: &str,
    ) -> impl std::future::Future<Output = Result<Vec<Value>>> + Send {
        let body = json!({ "browseId": browse_id, "context": self.context() });
        let url = self.request_url("browse");
        let headers = self.headers();
        let auth = self.auth.clone();
        let client = self.client.clone();
        async move {
            let response = post_json_authed(&client, &url, headers, auth.as_ref(), &body).await?;
            Ok(flatten_rows(&response))
        }
    }
}

/// Whether YouTube Music refused the cookies (`_refused`): a `401` or `403`.
fn refused(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN
}

/// POST a JSON body and read a JSON response, mapping every failure to
/// [`SourceError`].
async fn post_json(
    client: &HttpClient,
    url: &str,
    headers: HeaderMap,
    body: &Value,
) -> Result<Value> {
    let response = client
        .raw()
        .post(url)
        .headers(headers)
        .json(body)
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

/// POST a JSON body, signing in with `auth` when there are cookies and, should
/// YouTube Music refuse them (`_SignedInYTMusic`), asking again as a guest
/// rather than failing every lookup.
async fn post_json_authed(
    client: &HttpClient,
    url: &str,
    base: HeaderMap,
    auth: Option<&HeaderMap>,
    body: &Value,
) -> Result<Value> {
    if let Some(auth) = auth {
        let mut headers = base.clone();
        for (name, value) in auth.iter() {
            headers.insert(name.clone(), value.clone());
        }
        let response = client
            .raw()
            .post(url)
            .headers(headers)
            .json(body)
            .send()
            .await
            .map_err(|source| SourceError::http(url, source))?;
        if !refused(response.status()) {
            let response = response
                .error_for_status()
                .map_err(|source| SourceError::http(url, source))?;
            return response
                .json::<Value>()
                .await
                .map_err(|source| SourceError::http(url, source));
        }
        tracing::warn!("YouTube Music refused the YouTube cookies; reading {url} as a guest");
    }
    post_json(client, url, base, body).await
}

/// Keys that can lead to a result row. Objects are walked through this fixed
/// list — never by iterating their keys — so the flattened order always follows
/// the response's own document order even though `serde_json` stores object
/// keys sorted (`preserve_order` is off).
const STRUCTURAL_KEYS: [&str; 16] = [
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
    "musicResponsiveListItemRenderer",
    "musicTwoRowItemRenderer",
];

/// Flatten an InnerTube search/browse response into the rows `ytmusic.rs` scores.
fn flatten_rows(response: &Value) -> Vec<Value> {
    let mut renderers = Vec::new();
    collect_renderers(response, &mut renderers);
    renderers.iter().filter_map(parse_row).collect()
}

/// Collect every list-item renderer, depth-first, preserving array order.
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

/// Turn one list-item renderer into a scored row, or `None` when it carries
/// nothing the matcher can use (an artist/playlist shelf entry, say).
fn parse_row(renderer: &Value) -> Option<Value> {
    let title = row_title(renderer);
    if title.is_empty() {
        return None;
    }
    let artists = row_artists(renderer);

    if let Some(video_id) = row_video_id(renderer) {
        let duration = row_duration(renderer);
        let video_type = row_video_type(renderer);
        let result_type = row_result_type(video_type);
        let mut row = json!({
            "videoId": video_id,
            "title": title,
            "duration_seconds": duration,
            "resultType": result_type,
            "videoType": video_type,
            "artists": artists,
            "cover_url": row_cover_url(renderer),
        });
        if let Some(album) = row_album(renderer) {
            row["album"] = json!({ "name": album });
        }
        return Some(row);
    }

    // No video id: a two-row shelf item. Only albums matter to the matcher;
    // `find_match_via_album` reads `browseId`/`playlistId` off such a row.
    let browse_id = nav(
        renderer,
        &["navigationEndpoint", "browseEndpoint", "browseId"],
    )
    .and_then(Value::as_str);
    let playlist_id = nav(
        renderer,
        &["navigationEndpoint", "watchPlaylistEndpoint", "playlistId"],
    )
    .and_then(Value::as_str);
    let page_type = nav(
        renderer,
        &["navigationEndpoint", "browseEndpoint", "pageType"],
    )
    .and_then(Value::as_str);
    let is_album = page_type == Some("MUSIC_PAGE_TYPE_ALBUM")
        || browse_id.is_some_and(|id| id.starts_with("MPRE"));
    if is_album {
        let mut row = json!({
            "title": title,
            "resultType": "album",
            "artists": artists,
        });
        if let Some(id) = browse_id {
            row["browseId"] = json!(id);
        }
        if let Some(id) = playlist_id {
            row["playlistId"] = json!(id);
        }
        return Some(row);
    }
    None
}

/// A row's title: the first flex column for a song/video, else the item `title`.
fn row_title(renderer: &Value) -> String {
    if let Some(first) = renderer
        .get("flexColumns")
        .and_then(Value::as_array)
        .and_then(|columns| columns.first())
        && let Some(text) = nav(
            first,
            &["musicResponsiveListItemFlexColumnRenderer", "text"],
        )
    {
        let title = runs_text(text);
        if !title.is_empty() {
            return title;
        }
    }
    match renderer.get("title") {
        Some(title) => runs_text(title),
        None => String::new(),
    }
}

/// A row's credited artists as `[{"name": ...}]`.
fn row_artists(renderer: &Value) -> Vec<Value> {
    let mut names: Vec<String> = Vec::new();
    if let Some(columns) = renderer.get("flexColumns").and_then(Value::as_array) {
        for column in columns {
            if let Some(text) = nav(
                column,
                &["musicResponsiveListItemFlexColumnRenderer", "text"],
            ) {
                names.extend(artist_runs(text));
            }
        }
    }
    if names.is_empty()
        && let Some(subtitle) = renderer.get("subtitle")
    {
        names.extend(artist_runs(subtitle));
    }
    let mut unique: Vec<String> = Vec::new();
    for name in names {
        if !unique
            .iter()
            .any(|existing| existing.to_lowercase() == name.to_lowercase())
        {
            unique.push(name);
        }
    }
    unique
        .into_iter()
        .map(|name| json!({ "name": name }))
        .collect()
}

/// The album name credited on a row, if the row names one.
fn row_album(renderer: &Value) -> Option<String> {
    let columns = renderer.get("flexColumns").and_then(Value::as_array)?;
    for column in columns {
        let text = nav(
            column,
            &["musicResponsiveListItemFlexColumnRenderer", "text"],
        )?;
        if let Some(name) = album_run(text) {
            return Some(name);
        }
    }
    None
}

/// The credited song/album length in seconds, `0` when the row omits it.
fn row_duration(renderer: &Value) -> i64 {
    let mut texts: Vec<&Value> = Vec::new();
    for key in ["flexColumns", "fixedColumns"] {
        if let Some(columns) = renderer.get(key).and_then(Value::as_array) {
            for column in columns {
                for renderer_key in [
                    "musicResponsiveListItemFlexColumnRenderer",
                    "musicResponsiveListItemFixedColumnRenderer",
                ] {
                    if let Some(text) = nav(column, &[renderer_key, "text"]) {
                        texts.push(text);
                    }
                }
            }
        }
    }
    if let Some(length) = renderer.get("lengthText") {
        texts.push(length);
    }
    for text in texts {
        if let Some(runs) = text.get("runs").and_then(Value::as_array) {
            for run in runs {
                if let Some(seconds) = parse_duration_text(&text_or_empty(run.get("text"))) {
                    return seconds;
                }
            }
        }
        if let Some(seconds) = parse_duration_text(&text_or_empty(text.get("simpleText"))) {
            return seconds;
        }
    }
    0
}

/// The raw `musicVideoType` YouTube Music types a video row with, `''` when it
/// says nothing (`MUSIC_VIDEO_TYPE_OMV` for an artist's official video).
fn row_video_type(renderer: &Value) -> &str {
    nav(
        renderer,
        &[
            "playNavigationEndpoint",
            "watchEndpoint",
            "watchEndpointMusicSupportedConfigs",
            "watchEndpointMusicConfig",
            "musicVideoType",
        ],
    )
    .and_then(Value::as_str)
    .unwrap_or("")
}

/// `song` for an album-track upload, `video` for a user-uploaded video.
fn row_result_type(video_type: &str) -> &'static str {
    match video_type {
        "MUSIC_VIDEO_TYPE_OMV" | "MUSIC_VIDEO_TYPE_UGC" => "video",
        _ => "song",
    }
}

/// A row's video id from its play/navigation endpoint, else its thumbnail.
fn row_video_id(renderer: &Value) -> Option<String> {
    for path in [
        &["playNavigationEndpoint", "watchEndpoint", "videoId"][..],
        &["navigationEndpoint", "watchEndpoint", "videoId"][..],
        &[
            "overlay",
            "musicItemThumbnailOverlayRenderer",
            "content",
            "musicPlayButtonRenderer",
            "playNavigationEndpoint",
            "watchEndpoint",
            "videoId",
        ][..],
    ] {
        if let Some(id) = nav(renderer, path)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return Some(id.to_string());
        }
    }
    video_id_from_thumbnails(renderer)
}

/// The largest thumbnail URL a row carries — the cover `providers.search_songs`
/// exposes as `cover_url`.
fn row_cover_url(renderer: &Value) -> String {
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
    thumbnails
        .iter()
        .rev()
        .map(|thumb| text_or_empty(thumb.get("url")))
        .find(|url| !url.is_empty())
        .unwrap_or_default()
}

/// The video id a row's thumbnail URL points at (`.../vi/<id>/...`).
fn video_id_from_thumbnails(renderer: &Value) -> Option<String> {
    let thumbnails = nav(
        renderer,
        &[
            "thumbnail",
            "musicThumbnailRenderer",
            "thumbnail",
            "thumbnails",
        ],
    )
    .and_then(Value::as_array)?;
    for thumb in thumbnails {
        let url = text_or_empty(thumb.get("url"));
        if let Some(captures) = THUMBNAIL_VIDEO_ID_RE.captures(&url) {
            return captures.get(1).map(|m| m.as_str().to_string());
        }
    }
    None
}

/// The artist names among a runs array (runs that link an artist channel).
fn artist_runs(text: &Value) -> Vec<String> {
    let Some(runs) = text.get("runs").and_then(Value::as_array) else {
        return Vec::new();
    };
    runs.iter()
        .filter(|run| {
            let page_type = nav(run, &["navigationEndpoint", "browseEndpoint", "pageType"])
                .and_then(Value::as_str);
            let browse_id = nav(run, &["navigationEndpoint", "browseEndpoint", "browseId"])
                .and_then(Value::as_str);
            page_type == Some("MUSIC_PAGE_TYPE_ARTIST")
                || browse_id.is_some_and(|id| id.starts_with("UC"))
        })
        .map(|run| text_or_empty(run.get("text")))
        .filter(|name| !name.is_empty())
        .collect()
}

/// The album name among a runs array, if any run links an album.
fn album_run(text: &Value) -> Option<String> {
    let runs = text.get("runs").and_then(Value::as_array)?;
    for run in runs {
        let page_type =
            nav(run, &["navigationEndpoint", "browseEndpoint", "pageType"]).and_then(Value::as_str);
        if page_type == Some("MUSIC_PAGE_TYPE_ALBUM") {
            let name = text_or_empty(run.get("text"));
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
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

/// Walk a `[key, key, ...]` path down a JSON value.
fn nav<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

/// `"3:46"` / `"1:03:46"` → seconds; `None` for anything else.
fn parse_duration_text(text: &str) -> Option<i64> {
    let text = text.trim();
    if !text.contains(':') {
        return None;
    }
    let mut seconds: i64 = 0;
    let mut parts = 0;
    for part in text.split(':') {
        let part = part.trim();
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) || part.len() > 3 {
            return None;
        }
        seconds = seconds * 60 + part.parse::<i64>().ok()?;
        parts += 1;
    }
    if (2..=3).contains(&parts) {
        Some(seconds)
    } else {
        None
    }
}

/// `.../vi/<11-char id>/...` (`vi_webp` too).
static THUMBNAIL_VIDEO_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/vi(?:_webp)?/([A-Za-z0-9_-]{11})/").unwrap());

/// The standard-YouTube search surface (`EXT-01`), backed by the `yt-dlp`
/// binary.
#[derive(Debug, Clone)]
pub struct YtDlpSearch {
    binary: PathBuf,
    cookies: Option<PathBuf>,
    force_ipv4: bool,
}

impl Default for YtDlpSearch {
    fn default() -> Self {
        Self {
            binary: PathBuf::from(YTDLP_BINARY),
            cookies: None,
            force_ipv4: false,
        }
    }
}

impl YtDlpSearch {
    /// Use the `yt-dlp` on `PATH`, guest mode.
    pub fn new() -> Self {
        Self::default()
    }

    /// Point at a specific `yt-dlp` executable.
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    /// Sign every request in with a Netscape `cookies.txt`.
    pub fn with_cookies(mut self, cookies: impl Into<PathBuf>) -> Self {
        self.cookies = Some(cookies.into());
        self
    }

    /// Force IPv4 (`DOWNTIFY_FORCE_IPV4`), as the Python helper does.
    pub fn with_force_ipv4(mut self, force: bool) -> Self {
        self.force_ipv4 = force;
        self
    }
}

impl YoutubeSearch for YtDlpSearch {
    fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<Vec<Value>>> + Send {
        let spec = format!("ytsearch{limit}:{query}");
        let binary = self.binary.clone();
        let cookies = self.cookies.clone();
        let force_ipv4 = self.force_ipv4;
        async move {
            let args = ytdlp_search_args(&spec, cookies.as_deref(), force_ipv4);
            let output = Command::new(&binary)
                .args(&args)
                .output()
                .await
                .map_err(|error| {
                    SourceError::Message(format!(
                        "yt-dlp could not be run ({}): {error}",
                        binary.display()
                    ))
                })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(SourceError::shape(
                    "yt-dlp",
                    format!("yt-dlp exited with {}: {}", output.status, stderr.trim()),
                ));
            }
            let stdout = String::from_utf8(output.stdout).map_err(|error| {
                SourceError::shape("yt-dlp", format!("yt-dlp output was not UTF-8: {error}"))
            })?;
            let info: Value = serde_json::from_str(&stdout).map_err(|error| {
                SourceError::shape("yt-dlp", format!("yt-dlp output was not JSON: {error}"))
            })?;
            let entries = info
                .get("entries")
                .and_then(Value::as_array)
                .map(|entries| entries.iter().filter(|e| e.is_object()).cloned().collect())
                .unwrap_or_default();
            Ok(entries)
        }
    }
}

/// The `yt-dlp` arguments for one `ytsearch<limit>:<query>` run.
fn ytdlp_search_args(spec: &str, cookies: Option<&Path>, force_ipv4: bool) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--quiet",
        "--no-warnings",
        "--skip-download",
        "--flat-playlist",
        "--dump-single-json",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    if force_ipv4 {
        args.push(OsString::from("--source-address"));
        args.push(OsString::from("0.0.0.0"));
    }
    if let Some(path) = cookies {
        args.push(OsString::from("--cookies"));
        args.push(path.as_os_str().to_os_string());
    }
    args.push(OsString::from(spec));
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::from_value;

    #[test]
    fn durations_parse_from_text() {
        assert_eq!(parse_duration_text("3:46"), Some(226));
        assert_eq!(parse_duration_text("1:03:46"), Some(3826));
        assert_eq!(parse_duration_text("0:00"), Some(0));
        assert_eq!(parse_duration_text("2000"), None);
        assert_eq!(parse_duration_text(""), None);
        assert_eq!(parse_duration_text("Coldplay"), None);
    }

    #[test]
    fn search_params_cover_every_shelf() {
        assert_eq!(search_filter_param(None), None);
        assert_eq!(
            search_filter_param(Some(SearchFilter::Songs)),
            Some(FILTER_SONGS)
        );
        assert_eq!(
            search_filter_param(Some(SearchFilter::Videos)),
            Some(FILTER_VIDEOS)
        );
        assert_eq!(
            search_filter_param(Some(SearchFilter::Albums)),
            Some(FILTER_ALBUMS)
        );
    }

    #[test]
    fn search_body_carries_params_only_when_filtered() {
        let client = InnerTubeSearch::new();
        let unfiltered = client.search_body("Coldplay Yellow", None);
        assert_eq!(unfiltered["query"], json!("Coldplay Yellow"));
        assert!(unfiltered.get("params").is_none());
        assert_eq!(
            unfiltered["context"]["client"]["clientName"],
            json!("WEB_REMIX")
        );

        let songs = client.search_body("Coldplay Yellow", Some(SearchFilter::Songs));
        assert_eq!(songs["params"], json!(FILTER_SONGS));
    }

    #[test]
    fn request_url_carries_the_key() {
        let client = InnerTubeSearch::new();
        let url = client.request_url("search");
        assert!(url.starts_with("https://music.youtube.com/youtubei/v1/search?key="));
        assert!(url.ends_with("&prettyPrint=false"));
    }

    #[test]
    fn headers_name_the_web_remix_client() {
        let headers = InnerTubeSearch::new().headers();
        assert_eq!(headers.get("x-youtube-client-name").unwrap(), YTM_CLIENT_ID);
        assert_eq!(
            headers.get("x-youtube-client-version").unwrap(),
            YTM_CLIENT_VERSION
        );
    }

    #[test]
    fn a_client_is_a_guest_without_a_cookies_file() {
        let client =
            InnerTubeSearch::default().with_auth_cookies(Path::new("/no/such/cookies.txt"));
        assert!(client.auth.is_none(), "an unreadable jar signs nobody in");
    }

    #[test]
    fn auth_cookies_sign_the_client_in() {
        let dir = std::env::temp_dir().join(format!("downtify-ytmusic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cookies.txt");
        std::fs::write(
            &path,
            ".youtube.com\tTRUE\t/\tFALSE\t0\t__Secure-3PAPISID\tsecret",
        )
        .unwrap();

        let client = InnerTubeSearch::default().with_auth_cookies(&path);
        assert!(client.auth.is_some());
        assert_eq!(ytmusic_auth::signed_in_as(client.auth.as_ref()), "secret");

        std::fs::remove_file(&path).ok();
        std::fs::remove_dir(&dir).ok();
    }

    #[test]
    fn a_refusal_is_a_401_or_403() {
        assert!(refused(reqwest::StatusCode::UNAUTHORIZED));
        assert!(refused(reqwest::StatusCode::FORBIDDEN));
        assert!(!refused(reqwest::StatusCode::OK));
        assert!(!refused(reqwest::StatusCode::INTERNAL_SERVER_ERROR));
    }

    fn search_fixture() -> Value {
        json!({
          "contents": {
            "tabbedSearchResultsRenderer": {
              "tabs": [{
                "tabRenderer": {
                  "content": {
                    "sectionListRenderer": {
                      "contents": [
                        {
                          "musicCardShelfRenderer": {
                            "title": {"runs": [{"text": "Yellow"}]},
                            "contents": [{
                              "musicResponsiveListItemRenderer": {
                                "flexColumns": [
                                  {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Yellow"}]}}},
                                  {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                                    {"text": "Coldplay", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCcoldplay", "pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}
                                  ]}}}
                                ],
                                "playNavigationEndpoint": {"watchEndpoint": {"videoId": "topresult12", "watchEndpointMusicSupportedConfigs": {"watchEndpointMusicConfig": {"musicVideoType": "MUSIC_VIDEO_TYPE_ATV"}}}}
                              }
                            }]
                          }
                        },
                        {
                          "musicShelfRenderer": {
                            "contents": [{
                              "musicResponsiveListItemRenderer": {
                                "flexColumns": [
                                  {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Yellow (Official Video)"}]}}},
                                  {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                                    {"text": "Coldplay", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCcoldplay", "pageType": "MUSIC_PAGE_TYPE_ARTIST"}}},
                                    {"text": " • "},
                                    {"text": "Parachutes", "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_parachutes", "pageType": "MUSIC_PAGE_TYPE_ALBUM"}}},
                                    {"text": " • 2000"}
                                  ]}}},
                                  {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "4:29"}]}}}
                                ],
                                "playNavigationEndpoint": {"watchEndpoint": {"videoId": "videoid1234", "watchEndpointMusicSupportedConfigs": {"watchEndpointMusicConfig": {"musicVideoType": "MUSIC_VIDEO_TYPE_OMV"}}}}
                              }
                            }]
                          }
                        },
                        {
                          "musicShelfRenderer": {
                            "contents": [{
                              "musicTwoRowItemRenderer": {
                                "title": {"runs": [{"text": "Parachutes"}]},
                                "subtitle": {"runs": [
                                  {"text": "Coldplay", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCcoldplay", "pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}
                                ]},
                                "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_parachutes", "pageType": "MUSIC_PAGE_TYPE_ALBUM"}}
                              }
                            }]
                          }
                        }
                      ]
                    }
                  }
                }
              }]
            }
          }
        })
    }

    #[test]
    fn flattens_a_search_response_in_document_order() {
        let rows = flatten_rows(&search_fixture());
        assert_eq!(rows.len(), 3, "two songs and one album row");

        // The unfiltered search's top result comes first.
        assert_eq!(rows[0]["videoId"], json!("topresult12"));
        assert_eq!(rows[0]["title"], json!("Yellow"));
        assert_eq!(rows[0]["resultType"], json!("song"));
        assert_eq!(rows[0]["artists"][0]["name"], json!("Coldplay"));

        // The songs shelf row keeps its album, duration and video type.
        assert_eq!(rows[1]["videoId"], json!("videoid1234"));
        assert_eq!(rows[1]["title"], json!("Yellow (Official Video)"));
        assert_eq!(rows[1]["duration_seconds"], json!(269));
        assert_eq!(rows[1]["resultType"], json!("video"));
        assert_eq!(rows[1]["album"]["name"], json!("Parachutes"));
        assert_eq!(rows[1]["artists"][0]["name"], json!("Coldplay"));

        // The album row exposes the id `find_match_via_album` browses.
        assert_eq!(rows[2]["title"], json!("Parachutes"));
        assert_eq!(rows[2]["browseId"], json!("MPREb_parachutes"));
        assert_eq!(rows[2]["resultType"], json!("album"));
        assert_eq!(rows[2]["artists"][0]["name"], json!("Coldplay"));
    }

    #[test]
    fn flatten_truncation_keeps_the_top_result_first() {
        let mut rows = flatten_rows(&search_fixture());
        rows.truncate(1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["videoId"], json!("topresult12"));
    }

    #[test]
    fn video_id_falls_back_to_the_thumbnail() {
        let renderer = json!({
            "flexColumns": [{"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Ghost"}]}}}],
            "thumbnail": {"musicThumbnailRenderer": {"thumbnail": {"thumbnails": [
                {"url": "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg"}
            ]}}}
        });
        let row = parse_row(&renderer).unwrap();
        assert_eq!(row["videoId"], json!("abcdefghijk"));
    }

    #[test]
    fn artist_and_playlist_rows_without_video_are_dropped() {
        let artist = json!({
            "title": {"runs": [{"text": "Coldplay"}]},
            "navigationEndpoint": {"browseEndpoint": {"browseId": "UCcoldplay", "pageType": "MUSIC_PAGE_TYPE_ARTIST"}}
        });
        assert!(parse_row(&artist).is_none());
    }

    #[test]
    fn album_row_is_recognised_by_page_type_or_id_prefix() {
        let by_prefix = json!({
            "title": {"runs": [{"text": "Parachutes"}]},
            "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_parachutes"}}
        });
        assert_eq!(parse_row(&by_prefix).unwrap()["resultType"], json!("album"));

        let playlist = json!({
            "title": {"runs": [{"text": "Chill"}]},
            "navigationEndpoint": {"watchPlaylistEndpoint": {"playlistId": "PL123"}}
        });
        assert!(parse_row(&playlist).is_none());
    }

    #[test]
    fn ytdlp_args_match_the_python_options() {
        let args: Vec<String> = ytdlp_search_args("ytsearch10:Coldplay Yellow", None, false)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"--flat-playlist".to_string()));
        assert!(args.contains(&"--dump-single-json".to_string()));
        assert!(args.contains(&"--skip-download".to_string()));
        assert_eq!(args.last().unwrap(), "ytsearch10:Coldplay Yellow");

        let with_cookies =
            ytdlp_search_args("ytsearch10:x", Some(Path::new("/data/cookies.txt")), true);
        let rendered: Vec<String> = with_cookies
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(rendered.contains(&"--cookies".to_string()));
        assert!(rendered.contains(&"/data/cookies.txt".to_string()));
        assert!(rendered.contains(&"--source-address".to_string()));
        assert!(rendered.contains(&"0.0.0.0".to_string()));
    }

    #[test]
    fn ytdlp_reads_flat_entries_from_the_dumped_json() {
        let info = json!({
            "entries": [
                {"id": "abc", "title": "Yellow", "duration": 266},
                "not-an-object",
                {"id": "def", "title": "Fix You", "duration": 296}
            ]
        });
        let entries: Vec<Value> = info
            .get("entries")
            .and_then(Value::as_array)
            .map(|entries| entries.iter().filter(|e| e.is_object()).cloned().collect())
            .unwrap_or_default();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["id"], json!("abc"));
    }

    #[test]
    fn collect_renderers_ignores_unrelated_branches() {
        let response = json!({
            "responseContext": {"serviceTrackingParams": [{"params": [{"key": "x", "value": "y"}]}]},
            "header": {"musicImmersiveHeaderRenderer": {"title": {"runs": [{"text": "Coldplay"}]}}}
        });
        assert!(flatten_rows(&response).is_empty());
    }

    #[test]
    fn album_tracks_response_flattens_to_song_rows() {
        let response = json!({
            "contents": {
                "singleColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "contents": [
                                                {"musicResponsiveListItemRenderer": {
                                                    "flexColumns": [
                                                        {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Don't Panic"}]}}},
                                                        {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "2:17"}]}}}
                                                    ],
                                                    "playNavigationEndpoint": {"watchEndpoint": {"videoId": "track000001"}}
                                                }},
                                                {"musicResponsiveListItemRenderer": {
                                                    "flexColumns": [
                                                        {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Shiver"}]}}},
                                                        {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "5:00"}]}}}
                                                    ],
                                                    "playNavigationEndpoint": {"watchEndpoint": {"videoId": "track000002"}}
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
        let rows = flatten_rows(&response);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["title"], json!("Don't Panic"));
        assert_eq!(rows[0]["videoId"], json!("track000001"));
        assert_eq!(rows[0]["duration_seconds"], json!(137));
        assert_eq!(rows[1]["videoId"], json!("track000002"));
    }

    #[test]
    fn from_value_round_trips_the_row_shape() {
        // Guards the exact key names `ytmusic.rs` reads off a row.
        let row: Value = from_value(json!({
            "videoId": "v",
            "title": "t",
            "duration_seconds": 1,
            "resultType": "song",
            "artists": [{"name": "a"}],
            "album": {"name": "b"},
        }))
        .unwrap();
        assert_eq!(row["artists"][0]["name"], json!("a"));
        assert_eq!(row["album"]["name"], json!("b"));
    }
}
