//! How every YouTube request through yt-dlp is set up: which player clients
//! it asks, the challenge solver, and the Deno it runs.
//!
//! Ports `downtify/sources/ytdlp/runtime.py`. Downloads, the player's streams
//! and the updater's test all take their options from here, so the test checks
//! what downloads really do.
//!
//! Two choices the self-repair ([`crate::ytdlp_update`]) can save in
//! `<data>/ytdlp.json` change what is asked:
//!
//! * `player_clients: 'ytdlp'` — leave the player clients to yt-dlp. It is
//!   saved when Downtify's list fails the test and yt-dlp's own passes.
//! * `deno: {version, path}` — a newer Deno than the image's, installed
//!   because yt-dlp asked for one.
//!
//! `DOWNTIFY_YT_PLAYER_CLIENTS` still wins over both. The saved state is read
//! through [`Runtime`], which caches it by the file's mtime + size (the
//! module-global `_base`/`_cache` of the Python original).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::{Map, Value};

use crate::ytdlp_boot;

/// Order matters: yt-dlp asks every client below and downloads the best format
/// any of them offers (`DEFAULT_PLAYER_CLIENTS`).
pub const DEFAULT_PLAYER_CLIENTS: [&str; 8] = [
    "tv_samsung",
    "visionos",
    "ios",
    "android",
    "web_embedded",
    "mweb",
    "web",
    "tv",
];

/// `player_clients` values in the saved state.
pub const OWN_CLIENTS: &str = "downtify";
pub const YTDLP_CLIENTS: &str = "ytdlp";
/// The environment variable that pins the player clients.
pub const ENV_PLAYER_CLIENTS: &str = "DOWNTIFY_YT_PLAYER_CLIENTS";

#[derive(Default)]
struct Cache {
    key: Option<(String, Option<u128>, Option<u64>)>,
    state: Map<String, Value>,
}

/// The saved choices of one data folder, with the mtime+size cache.
pub struct Runtime {
    base: Option<PathBuf>,
    cache: Mutex<Cache>,
}

impl Runtime {
    pub fn new(base: Option<PathBuf>) -> Self {
        Runtime {
            base,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// Read the saved choices from `base` (the data folder) (`configure`).
    pub fn configure(&mut self, base: Option<&Path>) {
        self.base = base.map(Path::to_path_buf);
        if let Ok(mut cache) = self.cache.lock() {
            cache.key = None;
        }
    }

    /// The saved state under `base`, re-read only when the file changed
    /// (`_state`).
    fn state(&self) -> Map<String, Value> {
        let base = self.base.clone().unwrap_or_else(ytdlp_boot::data_dir);
        let path = base.join(ytdlp_boot::STATE_FILE);
        let key = match std::fs::metadata(&path) {
            Ok(meta) => {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .map(|delta| delta.as_nanos());
                (path.to_string_lossy().to_string(), mtime, Some(meta.len()))
            }
            Err(_) => (path.to_string_lossy().to_string(), None, None),
        };
        let Ok(mut cache) = self.cache.lock() else {
            return ytdlp_boot::read_state(&base);
        };
        if cache.key.as_ref() != Some(&key) {
            cache.key = Some(key);
            cache.state = ytdlp_boot::read_state(&base);
        }
        cache.state.clone()
    }

    /// `DOWNTIFY_YT_PLAYER_CLIENTS`, else Downtify's own list
    /// (`configured_player_clients`).
    pub fn configured_player_clients_from(&self, raw: &str) -> Vec<String> {
        let raw = raw.trim();
        if !raw.is_empty() {
            let clients: Vec<String> = raw
                .split(',')
                .map(str::trim)
                .filter(|client| !client.is_empty())
                .map(str::to_string)
                .collect();
            if !clients.is_empty() {
                return clients;
            }
        }
        DEFAULT_PLAYER_CLIENTS
            .iter()
            .map(|client| (*client).to_string())
            .collect()
    }

    /// [`Runtime::configured_player_clients_from`] against the process
    /// environment.
    pub fn configured_player_clients(&self) -> Vec<String> {
        self.configured_player_clients_from(&env_player_clients())
    }

    /// `YTDLP_CLIENTS` when the self-repair moved to yt-dlp's own player
    /// clients (and no environment variable overrides it) (`clients_choice`).
    pub fn clients_choice_from(&self, env_raw: &str) -> String {
        if !env_raw.trim().is_empty() {
            return OWN_CLIENTS.into();
        }
        if self.state().get("player_clients").and_then(Value::as_str) == Some(YTDLP_CLIENTS) {
            return YTDLP_CLIENTS.into();
        }
        OWN_CLIENTS.into()
    }

    /// [`Runtime::clients_choice_from`] against the process environment.
    pub fn clients_choice(&self) -> String {
        self.clients_choice_from(&env_player_clients())
    }

    /// The player clients to ask; `None` leaves them to yt-dlp
    /// (`player_clients`).
    pub fn player_clients_from(&self, choice: Option<&str>, env_raw: &str) -> Option<Vec<String>> {
        let choice = match choice {
            Some(choice) => choice.to_string(),
            None => self.clients_choice_from(env_raw),
        };
        if choice == YTDLP_CLIENTS {
            return None;
        }
        Some(self.configured_player_clients_from(env_raw))
    }

    /// The Deno the self-repair installed, when it is still there
    /// (`saved_deno`).
    pub fn saved_deno(&self) -> Option<String> {
        let state = self.state();
        let deno = state.get("deno")?;
        let path = deno.get("path")?.as_str()?;
        if !path.is_empty() && Path::new(path).is_file() {
            return Some(path.to_string());
        }
        None
    }

    /// The yt-dlp options every YouTube request gets (`youtube_options`).
    ///
    /// `choice` and `deno` override the saved ones (the updater's test tries
    /// them before saving them); `env_raw` is the player-clients environment
    /// variable, passed in so a test never touches the process environment.
    pub fn youtube_options_from(
        &self,
        choice: Option<&str>,
        deno: Option<&str>,
        env_raw: &str,
    ) -> Map<String, Value> {
        let mut options = Map::new();
        // `web`/`web_embedded` need the challenge solver; yt-dlp only fetches
        // it from GitHub when it has no copy of its own.
        options.insert(
            "remote_components".into(),
            Value::Array(vec![Value::String("ejs:github".into())]),
        );
        if let Some(clients) = self.player_clients_from(choice, env_raw) {
            let mut youtube = Map::new();
            youtube.insert(
                "player_client".into(),
                Value::Array(clients.into_iter().map(Value::String).collect()),
            );
            let mut extractor_args = Map::new();
            extractor_args.insert("youtube".into(), Value::Object(youtube));
            options.insert("extractor_args".into(), Value::Object(extractor_args));
        }
        let deno = deno
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .or_else(|| self.saved_deno());
        if let Some(deno) = deno {
            let mut deno_map = Map::new();
            deno_map.insert("path".into(), Value::String(deno));
            let mut js_runtimes = Map::new();
            js_runtimes.insert("deno".into(), Value::Object(deno_map));
            options.insert("js_runtimes".into(), Value::Object(js_runtimes));
        }
        options
    }

    /// [`Runtime::youtube_options_from`] against the process environment
    /// (`youtube_options`).
    pub fn youtube_options(&self, choice: Option<&str>, deno: Option<&str>) -> Map<String, Value> {
        self.youtube_options_from(choice, deno, &env_player_clients())
    }
}

/// `DOWNTIFY_YT_PLAYER_CLIENTS` as it stands (`''` when unset).
pub fn env_player_clients() -> String {
    std::env::var(ENV_PLAYER_CLIENTS).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    //! Mirrors the `runtime` assertions of `tests/test_ytdlp_repair.py`
    //! (player clients, the saved Deno and the request options).

    use super::*;

    fn base(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-ytdlp-runtime-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_state(base: &Path, state: Value) {
        std::fs::write(base.join(ytdlp_boot::STATE_FILE), state.to_string()).unwrap();
    }

    #[test]
    fn configured_player_clients_defaults_and_env() {
        let runtime = Runtime::new(Some(base("clients")));

        assert_eq!(
            runtime.configured_player_clients_from(""),
            DEFAULT_PLAYER_CLIENTS
                .iter()
                .map(|c| (*c).to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(runtime.configured_player_clients_from("web"), vec!["web"]);
        assert_eq!(
            runtime.configured_player_clients_from("web, mweb"),
            vec!["web", "mweb"]
        );
        // Only separators means "unset": the default list.
        assert_eq!(
            runtime.configured_player_clients_from(","),
            DEFAULT_PLAYER_CLIENTS
                .iter()
                .map(|c| (*c).to_string())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn clients_choice_follows_state_and_env() {
        let dir = base("choice");
        let runtime = Runtime::new(Some(dir.clone()));

        assert_eq!(runtime.clients_choice_from(""), OWN_CLIENTS);
        write_state(&dir, serde_json::json!({"player_clients": YTDLP_CLIENTS}));
        assert_eq!(runtime.clients_choice_from(""), YTDLP_CLIENTS);
        // The environment variable wins over the saved choice.
        assert_eq!(runtime.clients_choice_from("web"), OWN_CLIENTS);
    }

    #[test]
    fn saved_deno_needs_a_file() {
        let dir = base("deno");
        let runtime = Runtime::new(Some(dir.clone()));
        assert_eq!(runtime.saved_deno(), None);

        let deno = dir.join("deno").join("3.0.0").join("deno");
        write_state(
            &dir,
            serde_json::json!({"deno": {"version": "3.0.0", "path": deno.to_string_lossy()}}),
        );
        // The file isn't there yet.
        assert_eq!(runtime.saved_deno(), None);

        std::fs::create_dir_all(deno.parent().unwrap()).unwrap();
        std::fs::write(&deno, "#!deno").unwrap();
        assert_eq!(
            runtime.saved_deno(),
            Some(deno.to_string_lossy().to_string())
        );
    }

    #[test]
    fn youtube_options_shape() {
        let dir = base("options");
        let runtime = Runtime::new(Some(dir.clone()));

        // Default: Downtify's clients and the solver, no Deno.
        let options = runtime.youtube_options_from(None, None, "");
        let clients = options["extractor_args"]["youtube"]["player_client"].clone();
        assert_eq!(
            clients,
            Value::Array(
                DEFAULT_PLAYER_CLIENTS
                    .iter()
                    .map(|c| Value::String((*c).to_string()))
                    .collect()
            )
        );
        assert_eq!(
            options["remote_components"],
            serde_json::json!(["ejs:github"])
        );
        assert!(options.get("js_runtimes").is_none());

        // The yt-dlp choice leaves the clients to yt-dlp.
        let options = runtime.youtube_options_from(Some(YTDLP_CLIENTS), None, "");
        assert!(options.get("extractor_args").is_none());

        // A newer Deno is threaded into `js_runtimes`.
        let options = runtime.youtube_options_from(None, Some("/opt/deno"), "");
        assert_eq!(
            options["js_runtimes"],
            serde_json::json!({"deno": {"path": "/opt/deno"}})
        );
    }
}
