//! Keep Spotify's query codes current without a release
//! (`downtify/metadata/spotify_hashes.py`).
//!
//! Downtify reads playlists, artists and search suggestions signed out,
//! through the web player's GraphQL API. Each request names its query by a
//! code — the sha256 of the query document in Spotify's player (a "persisted
//! query"). Spotify answers an old code with `PersistedQueryNotFound` once it
//! stops accepting it; [`HashStore::repair`] then reads the player's current
//! scripts, finds the new code, remembers it and the caller retries.
//!
//! The HTTP call, the notification sink and the clock are injected, so the
//! Python suite's fakes carry over one-to-one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

/// The web player's page.
pub const PLAYER_URL: &str = "https://open.spotify.com/";
/// Where learnt codes are kept once a path is configured.
pub const FILE_NAME: &str = "spotify_hashes.json";
/// Seconds between two lookups of one query in the player (one per stale
/// answer would hammer Spotify while it is broken).
pub const MIN_LOOKUP_GAP: f64 = 600.0;
/// Seconds before the same "still broken" message goes out again.
pub const BROKEN_REPEAT: f64 = 6.0 * 3600.0;

static HEX64_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").expect("valid regex"));
static SCRIPT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<script[^>]+src="([^"]+/web-player/web-player\.[^"]+\.js)""#)
        .expect("valid regex")
});

/// The lazily loaded player part that holds an operation, if any.
fn chunk_name(operation: &str) -> Option<&'static str> {
    match operation {
        "queryArtistDiscographyAll" => Some("xpui-routes-artist"),
        _ => None,
    }
}

/// The HTTP call the store reads the player with. `Err` is any failed request.
pub type HttpGet = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
/// The notification sink (`emit(event, title, message)`).
pub type Emit = Box<dyn Fn(&str, &str, &str) + Send + Sync>;
/// A monotonic clock in seconds.
pub type Clock = Box<dyn Fn() -> f64 + Send + Sync>;

/// Whether a GraphQL answer says the query code is unknown.
pub fn is_stale(data: &Value) -> bool {
    let Some(errors) = data.get("errors").and_then(Value::as_array) else {
        return false;
    };
    errors.iter().any(|err| {
        let message = match err {
            Value::Object(map) => map.get("message").map(scalar_text).unwrap_or_default(),
            other => scalar_text(other),
        };
        message.contains("PersistedQueryNotFound")
    })
}

/// The code of `operation` in a player `script`, or `None`.
pub fn find_hash(script: &str, operation: &str) -> Option<String> {
    let pattern = format!(
        r#""{}"\s*,\s*"query"\s*,\s*"([0-9a-f]{{64}})""#,
        regex::escape(operation)
    );
    let re = Regex::new(&pattern).ok()?;
    re.captures(script).map(|caps| caps[1].to_string())
}

/// Candidate URLs of the lazily loaded part `name`.
///
/// Webpack keeps a table of part ids to names (`7161:"xpui-routes-artist"`)
/// and tables of ids to file hashes (`7161:"380c5c3e"`, one for scripts, one
/// for styles): every hash for that id is a candidate.
pub fn chunk_urls(script: &str, base: &str, name: &str) -> Vec<String> {
    let id_re = Regex::new(&format!(r#"(\d+):"{}""#, regex::escape(name))).expect("valid regex");
    let mut ids: Vec<String> = Vec::new();
    for caps in id_re.captures_iter(script) {
        let id = caps[1].to_string();
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut urls: Vec<String> = Vec::new();
    for id in ids {
        let digest_re = Regex::new(&format!(r#"\b{}:"([0-9a-f]{{8}})""#, id)).expect("valid regex");
        for caps in digest_re.captures_iter(script) {
            let url = format!("{base}/{name}.{}.js", &caps[1]);
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
    }
    urls
}

/// One learnt code and the built-in code it was learnt over.
#[derive(Clone)]
struct LearntCode {
    code: String,
    replaces: String,
}

/// The codes learnt from Spotify's player, over the built-in ones.
pub struct HashStore {
    path: Option<PathBuf>,
    get: HttpGet,
    emit: Emit,
    clock: Clock,
    learnt: HashMap<String, LearntCode>,
    last_lookup: HashMap<String, f64>,
    broken_sent: HashMap<String, f64>,
    /// The last repair's outcome, for the Doctor / health views.
    pub last_repair: Option<Value>,
}

impl Default for HashStore {
    fn default() -> Self {
        let start = std::time::Instant::now();
        Self {
            path: None,
            get: Box::new(|_url| Err("no HTTP client configured".to_string())),
            emit: Box::new(|_, _, _| {}),
            clock: Box::new(move || start.elapsed().as_secs_f64()),
            learnt: HashMap::new(),
            last_lookup: HashMap::new(),
            broken_sent: HashMap::new(),
            last_repair: None,
        }
    }
}

impl HashStore {
    /// An in-memory store with no client, a no-op sink and a monotonic clock.
    pub fn new() -> Self {
        Self::default()
    }

    /// A store reading through `get`, reporting through `emit`, timed by
    /// `clock` (the seams the Python suite injects).
    pub fn with_seams(get: HttpGet, emit: Emit, clock: Clock) -> Self {
        Self {
            get,
            emit,
            clock,
            ..Self::default()
        }
    }

    /// Keep learnt codes in `path` (`None`: memory only).
    pub fn configure(&mut self, path: Option<&Path>) {
        self.path = path.map(Path::to_path_buf);
        self.learnt.clear();
        let Some(path) = &self.path else {
            return;
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        let Some(codes) = value.get("hashes").and_then(Value::as_object) else {
            return;
        };
        for (op, entry) in codes {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let (Some(code), Some(replaces)) = (entry.get("code"), entry.get("replaces")) else {
                continue;
            };
            if let (Value::String(code), Value::String(replaces)) = (code, replaces)
                && HEX64_RE.is_match(code)
                && HEX64_RE.is_match(replaces)
            {
                self.learnt.insert(
                    op.clone(),
                    LearntCode {
                        code: code.clone(),
                        replaces: replaces.clone(),
                    },
                );
            }
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let mut hashes = Map::new();
        for (op, entry) in &self.learnt {
            hashes.insert(
                op.clone(),
                json!({ "code": entry.code, "replaces": entry.replaces }),
            );
        }
        let document = json!({ "hashes": Value::Object(hashes) });
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("tmp");
        let Ok(text) = serde_json::to_string_pretty(&document) else {
            return;
        };
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// The code to use for `operation`: the learnt one when it was learnt over
    /// `builtin`, else `builtin` itself.
    pub fn current(&self, operation: &str, builtin: &str) -> String {
        match self.learnt.get(operation) {
            Some(entry) if entry.replaces == builtin => entry.code.clone(),
            _ => builtin.to_string(),
        }
    }

    /// The learnt codes by operation.
    pub fn learnt(&self) -> HashMap<String, String> {
        self.learnt
            .iter()
            .map(|(op, entry)| (op.clone(), entry.code.clone()))
            .collect()
    }

    fn fetch(&self, url: &str) -> Result<String, String> {
        (self.get)(url)
    }

    /// The code of `operation` in Spotify's current player.
    fn lookup(&self, operation: &str) -> Result<String, String> {
        let page = self.fetch(PLAYER_URL)?;
        let Some(caps) = SCRIPT_RE.captures(&page) else {
            return Err("Spotify's player page has no web-player script".to_string());
        };
        let main_url = caps[1].to_string();
        let script = self.fetch(&main_url)?;
        if let Some(found) = find_hash(&script, operation) {
            return Ok(found);
        }
        if let Some(name) = chunk_name(operation) {
            let base = match main_url.rsplit_once('/') {
                Some((parent, _)) => parent.to_string(),
                None => main_url.clone(),
            };
            for url in chunk_urls(&script, &base, name) {
                let Ok(chunk) = self.fetch(&url) else {
                    continue;
                };
                if let Some(found) = find_hash(&chunk, operation) {
                    return Ok(found);
                }
            }
        }
        Err(format!("{operation} is not in Spotify's player any more"))
    }

    /// A new code for `operation` after Spotify refused `stale`, or `None`
    /// when none was found (or it was looked up very recently and nothing new
    /// came of it). `builtin` is the code Downtify ships (default `stale`).
    /// Never raises.
    pub fn repair(
        &mut self,
        operation: &str,
        stale: &str,
        builtin: Option<&str>,
    ) -> Option<String> {
        let builtin = builtin.unwrap_or(stale);
        let have = self.current(operation, builtin);
        if have != stale {
            // Another request already repaired it.
            return Some(have);
        }
        let now = (self.clock)();
        if let Some(last) = self.last_lookup.get(operation)
            && now - last < MIN_LOOKUP_GAP
        {
            return None;
        }
        self.last_lookup.insert(operation.to_string(), now);
        let found = match self.lookup(operation) {
            Ok(found) => found,
            Err(reason) => {
                self.broken(operation, &reason);
                return None;
            }
        };
        if found == stale {
            self.broken(operation, "Spotify's player still uses the code it refuses");
            return None;
        }
        self.learnt.insert(
            operation.to_string(),
            LearntCode {
                code: found.clone(),
                replaces: builtin.to_string(),
            },
        );
        self.save();
        self.broken_sent.remove(operation);
        self.last_repair = Some(json!({ "operation": operation, "ok": true }));
        (self.emit)(
            "spotify",
            "Fixed by itself",
            &format!(
                "Spotify changed its player ({operation}). Downtify found the new code and keeps reading Spotify."
            ),
        );
        Some(found)
    }

    fn broken(&mut self, operation: &str, reason: &str) {
        self.last_repair = Some(json!({ "operation": operation, "ok": false, "reason": reason }));
        let now = (self.clock)();
        if let Some(sent) = self.broken_sent.get(operation)
            && now - sent < BROKEN_REPEAT
        {
            return;
        }
        self.broken_sent.insert(operation.to_string(), now);
        (self.emit)(
            "spotify",
            "Reading Spotify is broken",
            &format!(
                "Spotify no longer accepts the {operation} query, and Downtify could not find the new one ({reason}). Spotify playlists and watches fail until a Downtify update fixes it."
            ),
        );
    }
}

fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn old_hash() -> String {
        "a".repeat(64)
    }

    fn new_hash() -> String {
        "b".repeat(64)
    }

    /// The web-player bundle URL of `test_spotify_hashes.py`.
    const MAIN: &str = "https://cdn.example/cdn/build/web-player/web-player.1234abcd.js";

    /// The player page pointing at the bundle.
    fn page_html() -> String {
        format!(
            r#"<html><script src="https://cdn.example/x/gtm.js"></script><script src="{MAIN}"></script></html>"#
        )
    }

    /// A player bundle naming `operation`'s code (`_main`).
    fn main_script(operation: &str, code: &str, extra: &str) -> String {
        format!(r#"xx new tz.l("{operation}","query","{code}",null) yy {extra}"#)
    }

    type Asked = Arc<Mutex<Vec<String>>>;
    type Sent = Arc<Mutex<Vec<(String, String, String)>>>;

    /// A store over a file map, logging the URLs it asks for and the events it
    /// emits (the `_store` helper of `test_spotify_hashes.py`).
    fn store_with(
        files: HashMap<String, String>,
        now: Arc<Mutex<f64>>,
    ) -> (HashStore, Asked, Sent) {
        let asked: Asked = Arc::new(Mutex::new(Vec::new()));
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let files = Arc::new(files);
        let asked_get = asked.clone();
        let get: HttpGet = Box::new(move |url: &str| {
            asked_get.lock().unwrap().push(url.to_string());
            files.get(url).cloned().ok_or_else(|| format!("404 {url}"))
        });
        let sent_emit = sent.clone();
        let emit: Emit = Box::new(move |event: &str, title: &str, message: &str| {
            sent_emit.lock().unwrap().push((
                event.to_string(),
                title.to_string(),
                message.to_string(),
            ));
        });
        let clock: Clock = Box::new(move || *now.lock().unwrap());
        (HashStore::with_seams(get, emit, clock), asked, sent)
    }

    fn files(rows: &[(&str, String)]) -> HashMap<String, String> {
        rows.iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn count(asked: &Asked, url: &str) -> usize {
        asked.lock().unwrap().iter().filter(|u| *u == url).count()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-hashes-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Mirrors `test_is_stale`.
    #[test]
    fn is_stale_mirrors_the_python_cases() {
        assert!(is_stale(&json!({
            "errors": [{ "message": "PersistedQueryNotFound" }]
        })));
        assert!(!is_stale(&json!({ "errors": [{ "message": "other" }] })));
        assert!(!is_stale(&json!({ "data": {} })));
        assert!(!is_stale(&Value::Null));
    }

    /// Mirrors `test_find_hash`.
    #[test]
    fn find_hash_reads_only_the_named_operation() {
        let script = main_script("fetchPlaylist", &new_hash(), "");
        assert_eq!(find_hash(&script, "fetchPlaylist"), Some(new_hash()));
        assert_eq!(find_hash(&script, "searchSuggestions"), None);
    }

    /// Mirrors `test_chunk_urls_try_every_file_of_the_part`.
    #[test]
    fn chunk_urls_try_every_file_of_the_part() {
        let script = r#"{7161:"xpui-routes-artist",770:"home"}{7161:"380c5c3e",770:"11111111"}{7161:"8ce056c1"}"#;
        assert_eq!(
            chunk_urls(script, "https://cdn/web-player", "xpui-routes-artist"),
            vec![
                "https://cdn/web-player/xpui-routes-artist.380c5c3e.js",
                "https://cdn/web-player/xpui-routes-artist.8ce056c1.js",
            ]
        );
    }

    /// Mirrors `test_repair_learns_the_new_code_and_keeps_it`.
    #[test]
    fn repair_learns_the_new_code_and_keeps_it() {
        let dir = temp_dir("learns");
        let path = dir.join(FILE_NAME);
        let (mut store, _asked, sent) = store_with(
            files(&[
                (PLAYER_URL, page_html()),
                (MAIN, main_script("fetchPlaylist", &new_hash(), "")),
            ]),
            Arc::new(Mutex::new(1000.0)),
        );
        store.configure(Some(&path));

        assert_eq!(
            store.repair("fetchPlaylist", &old_hash(), None),
            Some(new_hash())
        );
        assert_eq!(store.current("fetchPlaylist", &old_hash()), new_hash());
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved["hashes"],
            json!({ "fetchPlaylist": { "code": new_hash(), "replaces": old_hash() } })
        );
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent[0].0, "spotify");
            assert_eq!(sent[0].1, "Fixed by itself");
        }

        let mut again = HashStore::new();
        again.configure(Some(&path));
        assert_eq!(again.current("fetchPlaylist", &old_hash()), new_hash());
        assert_eq!(again.current("searchSuggestions", &old_hash()), old_hash());
        // A Downtify update with another built-in code uses that one again.
        let other = "c".repeat(64);
        assert_eq!(again.current("fetchPlaylist", &other), other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Mirrors `test_repair_reads_a_lazily_loaded_part`.
    #[test]
    fn repair_reads_a_lazily_loaded_part() {
        let disco = "queryArtistDiscographyAll";
        let main = format!(
            "{}{}",
            main_script("fetchPlaylist", &new_hash(), ""),
            r#"{7161:"xpui-routes-artist"}{7161:"deadbeef"}{7161:"380c5c3e"}"#
        );
        let chunk = "https://cdn.example/cdn/build/web-player/xpui-routes-artist.380c5c3e.js";
        let (mut store, _asked, _sent) = store_with(
            files(&[
                (PLAYER_URL, page_html()),
                (MAIN, main),
                (chunk, main_script(disco, &new_hash(), "")),
            ]),
            Arc::new(Mutex::new(1000.0)),
        );

        assert_eq!(store.repair(disco, &old_hash(), None), Some(new_hash()));
    }

    /// Mirrors `test_nothing_found_reports_broken_once`.
    #[test]
    fn nothing_found_reports_broken_once() {
        let now = Arc::new(Mutex::new(1000.0));
        let (mut store, asked, sent) = store_with(
            files(&[
                (PLAYER_URL, page_html()),
                (MAIN, "no codes here".to_string()),
            ]),
            now.clone(),
        );

        assert!(store.repair("fetchPlaylist", &old_hash(), None).is_none());
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent[0].1, "Reading Spotify is broken");
            assert!(sent[0].2.contains("fetchPlaylist"));
        }
        // Not looked up again within the gap.
        *now.lock().unwrap() += 60.0;
        assert!(store.repair("fetchPlaylist", &old_hash(), None).is_none());
        assert_eq!(count(&asked, MAIN), 1);
        // Looked up again later, but the message isn't repeated yet.
        *now.lock().unwrap() += MIN_LOOKUP_GAP;
        assert!(store.repair("fetchPlaylist", &old_hash(), None).is_none());
        assert_eq!(count(&asked, MAIN), 2);
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    /// Mirrors `test_the_player_still_using_the_refused_code_is_broken`.
    #[test]
    fn the_player_still_using_the_refused_code_is_broken() {
        let (mut store, _asked, sent) = store_with(
            files(&[
                (PLAYER_URL, page_html()),
                (MAIN, main_script("fetchPlaylist", &old_hash(), "")),
            ]),
            Arc::new(Mutex::new(1000.0)),
        );

        assert!(store.repair("fetchPlaylist", &old_hash(), None).is_none());
        assert_eq!(sent.lock().unwrap()[0].1, "Reading Spotify is broken");
    }

    /// Mirrors `test_a_code_another_request_repaired_is_reused_without_lookup`.
    #[test]
    fn a_code_another_request_repaired_is_reused_without_lookup() {
        let (mut store, asked, _sent) = store_with(
            files(&[
                (PLAYER_URL, page_html()),
                (MAIN, main_script("fetchPlaylist", &new_hash(), "")),
            ]),
            Arc::new(Mutex::new(1000.0)),
        );
        assert_eq!(
            store.repair("fetchPlaylist", &old_hash(), None),
            Some(new_hash())
        );
        asked.lock().unwrap().clear();

        assert_eq!(
            store.repair("fetchPlaylist", &old_hash(), None),
            Some(new_hash())
        );
        assert!(asked.lock().unwrap().is_empty());
    }

    /// Mirrors `test_page_without_the_player_script_is_broken`.
    #[test]
    fn page_without_the_player_script_is_broken() {
        let (mut store, _asked, sent) = store_with(
            files(&[(PLAYER_URL, "<html></html>".to_string())]),
            Arc::new(Mutex::new(1000.0)),
        );

        assert!(store.repair("fetchPlaylist", &old_hash(), None).is_none());
        assert!(sent.lock().unwrap()[0].2.contains("web-player"));
    }
}
