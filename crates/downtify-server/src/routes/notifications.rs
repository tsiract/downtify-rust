//! The notifications settings API (admins): Settings > Notifications.
//!
//! Ports `downtify/web/routes/notifications.py` (prefix `/api/notifications`):
//!
//! * `GET  /api/notifications` — the settings (each secret only says whether it
//!   is set), each channel's last error and the Discord bot's state (`_view`);
//! * `PUT  /api/notifications` — save them; `clear` lists the secrets to remove
//!   (`discord.bot_token`, …);
//! * `POST /api/notifications/test/{channel}` — send a test message with the
//!   page's unsaved values (a blank secret uses the saved one).
//!
//! The settings engine — [`crate::notifications`] — is already ported; this
//! module is the thin HTTP layer over it plus the startup wiring: [`configure`]
//! loads the saved settings, and [`spawn_loop`] runs the dispatcher's poll loop
//! (`web/routes/notifications.py`:`setup`/`run`).
//!
//! Every route answers admins only. The rule table already classifies
//! `/api/notifications(/.*)?` as admin-only (`core/scopes.rs`), so the handlers
//! never re-check the role — the same reason `/api/backups` does not.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * `DEV-35`: the settings file lives in `state.paths.database_dir`; the Rust
//!   state has no `settings_path`, which is how Python finds its data directory
//!   (else `/data`);
//! * the `bot` key of `_view` reports the off state with the command names,
//!   because the Discord bot (`discord_bot.py`) is not ported yet — the shape
//!   Python answers while the bot is off;
//! * Python's `setup` registers the task sources that read the Doctor,
//!   Library-upgrade, low-bitrate and YouTube-upgrade route records and the
//!   `answer` helpers behind the Discord commands; those route modules are not
//!   ported yet, so no source is registered and the page's task list stays
//!   empty.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use axum::extract::{Path as AxumPath, Request, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::error::{ApiError, ApiResult};
use crate::notifications;
use crate::routes::api_path;
use crate::state::AppState;

/// The Discord commands the bot would register (`discord_bot.py:COMMANDS`).
///
/// The bot is not ported yet; `_view` still lists the names, as Python does
/// while the bot is off.
const BOT_COMMANDS: [&str; 9] = [
    "help", "status", "progress", "queue", "doctor", "upgrade", "lyrics", "ratings", "wanted",
];

/// The notifications routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            &api_path("/notifications"),
            get(notifications_status).put(notifications_save),
        )
        .route(
            &api_path("/notifications/test/{channel}"),
            post(notifications_test),
        )
}

// ── Startup and the loop ────────────────────────────────────────────────

/// Load the saved settings and hook up the task sources and the config hooks
/// (`web/routes/notifications.py:setup`).
///
/// The task sources that read the Doctor, Library-upgrade, low-bitrate and
/// YouTube-upgrade route records belong to route modules that are not ported
/// yet, so none is registered for now (see the module doc). The saved settings
/// are still loaded, so the page shows the saved channels and the dispatcher
/// carries them from the first tick.
pub fn configure(state: &AppState) {
    let dispatcher = notifications::dispatcher();
    dispatcher.configure(&notifications::load(&settings_path(state)));
}

/// The dispatcher loop's cancellation token, so a `Ctrl-C` stops it.
static CANCEL: OnceLock<CancellationToken> = OnceLock::new();

/// Run the dispatcher's poll loop (`web/routes/notifications.py:run`), started
/// with the server: set up, then watch the task records until shutdown.
pub fn spawn_loop(state: AppState) {
    configure(&state);
    let dispatcher = notifications::dispatcher().clone();
    let cancel = CANCEL.get_or_init(CancellationToken::new).clone();
    tokio::spawn(async move {
        dispatcher
            .run(Duration::from_secs_f64(notifications::POLL_SECONDS), cancel)
            .await;
    });
}

/// Stop the dispatcher loop on shutdown (`run`'s `finally: await bot.stop()`).
pub fn cancel_on_shutdown() {
    if let Some(token) = CANCEL.get() {
        token.cancel();
    }
}

// ── The reading ─────────────────────────────────────────────────────────

/// The settings file's path (`_path`): `notifications.json` in the data
/// directory (`DEV-35` — the Rust state has no `settings_path`).
fn settings_path(state: &AppState) -> PathBuf {
    state.paths.database_dir.join(notifications::FILE_NAME)
}

/// The page's view (`_view`).
fn view() -> Value {
    view_of(notifications::dispatcher())
}

/// [`view`] against a given dispatcher (so tests can use their own).
fn view_of(dispatcher: &notifications::Dispatcher) -> Value {
    json!({
        "settings": notifications::public(&dispatcher.cfg()),
        "errors": dispatcher.errors(),
        "bot": bot_status(),
        "tasks": notifications::TASKS,
        "phases": notifications::PHASES,
        "events": notifications::EVENTS,
        "progress_choices": notifications::PROGRESS_CHOICES,
    })
}

/// The Discord bot's state (`DiscordBot.status`).
///
/// The bot (`discord_bot.py`) is not ported yet, so this is the off state with
/// the command names — exactly what Python answers while the bot is off.
fn bot_status() -> Value {
    json!({
        "state": "off",
        "error": "",
        "user": "",
        "invite_url": "",
        "commands": BOT_COMMANDS,
    })
}

// ── Handlers ────────────────────────────────────────────────────────────

/// `GET /api/notifications` (`notifications_status`).
async fn notifications_status() -> ApiResult<Json<Value>> {
    Ok(Json(view()))
}

/// `PUT /api/notifications` (`notifications_save`).
async fn notifications_save(
    State(state): State<AppState>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let payload = read_json(request).await;
    let dispatcher = notifications::dispatcher();
    save_into(dispatcher, &settings_path(&state), &payload)?;
    Ok(Json(view_of(dispatcher)))
}

/// `POST /api/notifications/test/{channel}` (`notifications_test`).
async fn notifications_test(
    AxumPath(channel): AxumPath<String>,
    request: Request,
) -> ApiResult<Json<Value>> {
    ensure_known_channel(&channel)?;
    let payload = read_json(request).await;
    let ch = payload
        .get("channel")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    test_channel(notifications::dispatcher(), &channel, &ch).await?;
    Ok(Json(json!({ "ok": true })))
}

/// The body of `notifications_save`, without the socket.
fn save_into(
    dispatcher: &notifications::Dispatcher,
    path: &Path,
    payload: &Value,
) -> ApiResult<()> {
    let settings = payload
        .get("settings")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let clear: Vec<String> = payload
        .get("clear")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let clear_refs: Vec<&str> = clear.iter().map(String::as_str).collect();
    let cfg = notifications::merge_update(&dispatcher.cfg(), &settings, &clear_refs);
    notifications::save(path, &cfg).map_err(|err| ApiError::CodedMessage {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "save_failed",
        message: err.to_string(),
    })?;
    dispatcher.configure(&cfg);
    Ok(())
}

/// The body of `notifications_test`, without the socket (the Python tests call
/// the coroutine with a patched dispatcher).
async fn test_channel(
    dispatcher: &notifications::Dispatcher,
    channel: &str,
    ch: &Value,
) -> ApiResult<()> {
    let mut channels = Map::new();
    channels.insert(channel.to_string(), ch.clone());
    let payload = json!({ "channels": Value::Object(channels) });
    let cfg = notifications::merge_update(&dispatcher.cfg(), &payload, &[]);
    let effective = cfg
        .get("channels")
        .and_then(|channels| channels.get(channel))
        .cloned()
        .unwrap_or(Value::Null);
    dispatcher
        .test(channel, &effective)
        .await
        .map_err(|err| ApiError::CodedMessage {
            status: StatusCode::BAD_REQUEST,
            code: "send_failed",
            message: err.0,
        })
}

/// The channel-not-known refusal (`notifications.CHANNELS`).
fn ensure_known_channel(channel: &str) -> ApiResult<()> {
    if notifications::CHANNELS.contains(&channel) {
        Ok(())
    } else {
        Err(ApiError::Coded {
            status: StatusCode::NOT_FOUND,
            code: "unknown_channel",
        })
    }
}

/// The body of a request as a JSON value (`Null` for anything that isn't one).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return Value::Null,
    };
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::notifications::{Dispatcher, Http, HttpFuture, RawResponse};

    const WEBHOOK: &str = "https://discord.com/api/webhooks/1/secret-token";

    /// An `Http` that records every call and answers with one status.
    struct Recorder {
        status: u16,
        requests: Mutex<Vec<(String, Option<Value>)>>,
    }

    impl Recorder {
        fn new(status: u16) -> Self {
            Self {
                status,
                requests: Mutex::new(Vec::new()),
            }
        }
        fn len(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
        fn bodies(&self) -> Vec<Value> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|(_, body)| body.clone().unwrap_or_else(|| json!({})))
                .collect()
        }
    }

    impl Http for Recorder {
        fn call(
            &self,
            _method: reqwest::Method,
            url: String,
            _headers: Vec<(String, String)>,
            body: Option<Value>,
        ) -> HttpFuture {
            self.requests.lock().unwrap().push((url, body));
            let status = self.status;
            Box::pin(async move {
                Ok(RawResponse {
                    status,
                    value: json!({ "id": "1" }),
                })
            })
        }
    }

    /// A dispatcher over a recording transport, and its settings file's path.
    fn fixture(tag: &str, status: u16) -> (Arc<Recorder>, PathBuf, Dispatcher) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let recorder = Arc::new(Recorder::new(status));
        let dir = std::env::temp_dir().join(format!(
            "downtify-routes-notifications-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(notifications::FILE_NAME);
        let dispatcher = Dispatcher::new(recorder.clone());
        (recorder, path, dispatcher)
    }

    #[test]
    fn save_never_returns_secrets() {
        let (_recorder, path, dispatcher) = fixture("save", 200);
        let payload = json!({
            "settings": {
                "enabled": true,
                "channels": { "discord": { "enabled": true, "webhook_url": WEBHOOK } }
            }
        });
        save_into(&dispatcher, &path, &payload).unwrap();

        let view = view_of(&dispatcher);
        assert!(!view.to_string().contains("secret-token"));
        assert_eq!(
            view["settings"]["channels"]["discord"]["webhook_url_set"],
            json!(true)
        );
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["channels"]["discord"]["webhook_url"], json!(WEBHOOK));

        // Saving again without the secret keeps the saved one.
        let again = json!({ "settings": { "channels": { "discord": { "webhook_url": "" } } } });
        save_into(&dispatcher, &path, &again).unwrap();
        assert_eq!(
            dispatcher.cfg()["channels"]["discord"]["webhook_url"],
            json!(WEBHOOK)
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn test_route_uses_unsaved_values() {
        let (recorder, _path, dispatcher) = fixture("unsaved", 200);
        let ch = json!({ "enabled": true, "topic": "mine" });
        test_channel(&dispatcher, "ntfy", &ch).await.unwrap();
        assert_eq!(recorder.len(), 1);
        assert_eq!(recorder.bodies()[0]["topic"], json!("mine"));
    }

    #[tokio::test]
    async fn test_route_reports_failure() {
        let (_recorder, _path, dispatcher) = fixture("failure", 200);
        // A channel that is not filled in fails the test send.
        let err = test_channel(&dispatcher, "gotify", &json!({}))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ApiError::CodedMessage {
                code: "send_failed",
                ..
            }
        ));
        // An unknown channel is refused before anything is sent.
        assert!(matches!(
            ensure_known_channel("pigeon"),
            Err(ApiError::Coded {
                code: "unknown_channel",
                ..
            })
        ));
        assert!(ensure_known_channel("ntfy").is_ok());
    }

    #[test]
    fn the_view_lists_the_vocabulary_and_the_off_bot() {
        let (_recorder, _path, dispatcher) = fixture("view", 200);
        let view = view_of(&dispatcher);
        assert_eq!(
            view["tasks"].as_array().unwrap().len(),
            notifications::TASKS.len()
        );
        assert_eq!(
            view["phases"].as_array().unwrap().len(),
            notifications::PHASES.len()
        );
        assert_eq!(
            view["events"].as_array().unwrap().len(),
            notifications::EVENTS.len()
        );
        assert_eq!(
            view["progress_choices"],
            json!(notifications::PROGRESS_CHOICES)
        );
        assert!(view["errors"].is_object());
        assert_eq!(view["bot"]["state"], json!("off"));
        assert_eq!(
            view["bot"]["commands"].as_array().unwrap().len(),
            BOT_COMMANDS.len()
        );
    }
}
