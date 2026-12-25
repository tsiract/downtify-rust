//! The AcoustID settings routes (`API-27`): the feature's state, its key and a
//! self-test, admins only.
//!
//! Ports `downtify/web/routes/acoustid.py` (prefix `/api/acoustid`):
//!
//! * `GET /api/acoustid` — `{enabled, key_set, key_hint, fingerprinter,
//!   ready}` (`fingerprinter`: `fpcalc`, `ffmpeg` or `''`);
//! * `PUT /api/acoustid/key` `{key}` — save the key (`''` removes it);
//! * `POST /api/acoustid/test` — ask AcoustID whether the saved key works:
//!   `{ok, detail}`.
//!
//! `acoustid_enabled` itself is an ordinary setting (`POST
//! /api/settings/update`). The application key is not: it is kept in
//! `<data>/.acoustid_key` ([`KeyStore`]) and these routes never send it back,
//! only its last four characters. The metadata half lives in
//! [`downtify_library::acoustid`].
//!
//! The auth scope table already classifies `/api/acoustid(/key|/test)?` as
//! `Admin`, so the middleware turns a non-admin away before the handler runs;
//! each handler re-checks the role anyway, mirroring Python's router-level
//! `Depends(admin_user)`. A refusal is `403 {"detail": {"code":
//! "admin_required"}}`.

use axum::extract::{Extension, Request, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{Value, json};

use downtify_library::acoustid::{self, AcoustIdError, KeyStore};

use crate::auth::{Principal, PrincipalKind, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::routes::api_path;
use crate::state::AppState;

/// The key file's name inside the data directory (`KEY_FILE`).
const KEY_FILE: &str = ".acoustid_key";

/// The AcoustID settings routes (`API-27`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/acoustid"), get(status))
        .route(&api_path("/acoustid/key"), put(set_key))
        .route(&api_path("/acoustid/test"), post(test))
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// `403 {"detail": {"code": "admin_required"}}` (`admin_user`).
fn admin_required() -> ApiError {
    ApiError::Coded {
        status: StatusCode::FORBIDDEN,
        code: "admin_required",
    }
}

/// Revalidate administrator privileges (`admin_user`).
///
/// A signed-in browser, a paired app or anyone while sign-in is off, and the
/// account must still be an admin in the user store.
async fn require_admin(state: &AppState, principal: &Principal) -> ApiResult<i64> {
    let allowed = matches!(
        principal.kind,
        PrincipalKind::Session | PrincipalKind::Device | PrincipalKind::Open
    );
    if !allowed || !principal.is_admin() || principal.user_id == 0 {
        return Err(admin_required());
    }
    let user = state
        .stores
        .auth
        .get(principal.user_id)
        .await
        .map_err(|err| ApiError::Internal(err.to_string()))?;
    match user {
        Some(found) if found.role == ROLE_ADMIN => Ok(principal.user_id),
        _ => Err(admin_required()),
    }
}

/// The request body as a JSON value (`Null` for anything that isn't one).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return Value::Null,
    };
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The key store over the data directory (`key_store()`).
fn key_store(state: &AppState) -> KeyStore {
    KeyStore::new(state.paths.database_dir.join(KEY_FILE))
}

/// Whether `acoustid_enabled` is on (`bool(settings.get(...))`).
fn enabled(state: &AppState) -> bool {
    state.settings.is_true("acoustid_enabled")
}

/// The status body, off the async runtime (it may spawn `ffmpeg -muxers`).
async fn status_body(enabled: bool, store: KeyStore) -> ApiResult<Value> {
    tokio::task::spawn_blocking(move || acoustid::status(enabled, &store))
        .await
        .map_err(|err| ApiError::Internal(err.to_string()))
}

/// Ask AcoustID whether the saved key works, shaping the JSON answer
/// ([`run_test`] does the I/O, this maps the outcome).
async fn probe(web: &dyn acoustid::Transport, key: &str) -> Value {
    match acoustid::check_key(web, key).await {
        Ok(()) => json!({ "ok": true, "detail": "AcoustID accepted the key" }),
        // Most often the account's own "user API key", which AcoustID takes
        // only for submissions, pasted instead of an application's.
        Err(AcoustIdError::InvalidKey(_)) => json!({
            "ok": false,
            "reason": "invalid_key",
            "detail": "AcoustID refused the API key",
        }),
        Err(other) => json!({ "ok": false, "detail": other.to_string() }),
    }
}

/// The body of `POST /api/acoustid/test` over an injected transport.
async fn run_test(state: &AppState, web: &dyn acoustid::Transport) -> ApiResult<Json<Value>> {
    let key = key_store(state).get();
    if key.is_empty() {
        return Ok(Json(
            json!({ "ok": false, "detail": "No API key is saved" }),
        ));
    }
    Ok(Json(probe(web, &key).await))
}

// ── The routes ──────────────────────────────────────────────────────────

/// `GET /api/acoustid` — the feature's state (`_status`).
async fn status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    Ok(Json(status_body(enabled(&state), key_store(&state)).await?))
}

/// The body of the key route: the cleaned key, `''` to remove it, and a
/// `400` for a non-empty value that isn't a key.
fn read_key(body: &Value) -> ApiResult<String> {
    let raw = body
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let key = acoustid::clean_key(&raw);
    if !raw.is_empty() && key.is_empty() {
        return Err(ApiError::BadRequest(
            "That does not look like an API key".to_string(),
        ));
    }
    Ok(key)
}

/// `PUT /api/acoustid/key` — save the key (`''` removes it).
///
/// A non-empty value that isn't a key answers `400 {"detail": "That does not
/// look like an API key"}`; a write that fails answers `500 {"detail": "Could
/// not save the key"}`.
async fn set_key(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let body = read_json(request).await;
    let key = read_key(&body)?;
    let store = key_store(&state);
    let to_write = key.clone();
    tokio::task::spawn_blocking(move || store.set(&to_write))
        .await
        .map_err(|err| ApiError::Internal(err.to_string()))?
        .map_err(|_err| ApiError::Internal("Could not save the key".to_string()))?;
    Ok(Json(status_body(enabled(&state), key_store(&state)).await?))
}

/// `POST /api/acoustid/test` — ask AcoustID whether the saved key works.
async fn test(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    require_admin(&state, &principal).await?;
    let web = acoustid::HttpLookup::new();
    run_test(&state, &web).await
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    /// An 12-character key shaped like the real ones (`KEY`).
    const KEY: &str = "TestKey123";

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-acoustid-route-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let download_dir = dir.join("downloads");
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let paths = Paths {
            download_dir,
            database_dir: data_dir.clone(),
            ytdlp_dir: data_dir.join("ytdlp"),
            web_gui_location: data_dir.join("dist"),
        };
        let db = Db::new(DatabaseSettings::sqlite_default(data_dir));
        let state = AppState::new(paths, db);
        state.stores.ensure_schemas().await.unwrap();
        (state, dir)
    }

    /// A principal of *kind* with the given role.
    fn principal(kind: PrincipalKind, role: &str) -> Principal {
        Principal {
            kind,
            scope: Scope::User,
            device_id: String::new(),
            user_id: 1,
            username: "u".into(),
            role: role.into(),
        }
    }

    fn admin() -> Principal {
        principal(PrincipalKind::Session, ROLE_ADMIN)
    }

    /// Fingerprinting tools that always report an `fpcalc` (`fingerprinter()`
    /// answers `fpcalc`, as the Python suite monkeypatches it).
    struct FakeTools;

    impl acoustid::Fingerprinter for FakeTools {
        fn fpcalc(&self) -> String {
            "/usr/bin/fpcalc".to_string()
        }
        fn ffmpeg(&self) -> String {
            String::new()
        }
        fn has_chromaprint(&self, _ffmpeg: &str) -> bool {
            false
        }
        fn run(
            &self,
            _program: &str,
            _args: &[String],
        ) -> std::result::Result<(bool, String), String> {
            Ok((false, String::new()))
        }
    }

    /// The status body the routes shape (the tools injected for determinism).
    fn status_of(enabled: bool, store: &KeyStore) -> Value {
        acoustid::status_with(enabled, store, &FakeTools)
    }

    /// A scripted AcoustID web service: answers its queue in order, records
    /// each POST, and answers a plain success once the queue runs dry.
    #[derive(Default)]
    struct FakeLookup {
        answers: Mutex<Vec<(u16, Value)>>,
        seen: Mutex<Vec<Vec<(String, String)>>>,
    }

    impl FakeLookup {
        fn scripted(answers: Vec<(u16, Value)>) -> Self {
            FakeLookup {
                answers: Mutex::new(answers),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl acoustid::Transport for FakeLookup {
        fn post(&self, _url: &str, data: Vec<(String, String)>) -> acoustid::LookupFuture<'_> {
            self.seen.lock().unwrap().push(data.clone());
            let answer = {
                let mut answers = self.answers.lock().unwrap();
                if answers.is_empty() {
                    (200, json!({ "status": "ok" }))
                } else {
                    answers.remove(0)
                }
            };
            Box::pin(async move { Ok(answer) })
        }
    }

    #[test]
    fn a_non_key_is_a_bad_request_and_an_empty_value_removes_it() {
        assert_eq!(read_key(&json!({ "key": KEY })).unwrap(), KEY);
        // An empty (or missing) value removes the key without complaint.
        assert_eq!(read_key(&json!({ "key": "" })).unwrap(), "");
        assert_eq!(read_key(&json!({})).unwrap(), "");
        // Anything that isn't one is a `400`.
        match read_key(&json!({ "key": "not a key!" })) {
            Err(ApiError::BadRequest(detail)) => {
                assert_eq!(detail, "That does not look like an API key");
            }
            other => panic!("expected a bad-request refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_key_is_saved_apart_and_never_sent_back() {
        let (state, dir) = state("key").await;
        let store = key_store(&state);

        // Empty at first: on, but not ready without a key.
        let status = status_of(true, &store);
        assert_eq!(status.get("enabled"), Some(&json!(true)));
        assert_eq!(status.get("key_set"), Some(&json!(false)));
        assert_eq!(status.get("key_hint"), Some(&json!("")));
        assert_eq!(status.get("fingerprinter"), Some(&json!("fpcalc")));
        assert_eq!(status.get("ready"), Some(&json!(false)));

        // Saving keeps it in its own file, and the answer never carries it.
        store.set(KEY).unwrap();
        let status = status_of(true, &store);
        assert_eq!(status.get("key_set"), Some(&json!(true)));
        assert_eq!(status.get("ready"), Some(&json!(true)));
        assert_eq!(status.get("key_hint"), Some(&json!("••••y123")));
        assert!(!status.to_string().contains(KEY));
        assert_eq!(
            std::fs::read_to_string(state.paths.database_dir.join(KEY_FILE)).unwrap(),
            KEY
        );
        assert!(
            !serde_json::to_string(&state.settings.all())
                .unwrap()
                .contains(KEY)
        );

        // An empty value removes it again.
        store.set("").unwrap();
        assert_eq!(status_of(true, &store).get("key_set"), Some(&json!(false)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn testing_the_key() {
        let (state, dir) = state("test").await;

        // Nothing saved: told so, and AcoustID is never asked.
        let empty = run_test(&state, &FakeLookup::default()).await.unwrap().0;
        assert_eq!(empty.get("ok"), Some(&json!(false)));
        assert_eq!(empty.get("detail"), Some(&json!("No API key is saved")));

        key_store(&state).set(KEY).unwrap();

        // Accepted: the saved key is what was checked.
        let good = FakeLookup::scripted(vec![(200, json!({ "status": "ok" }))]);
        let accepted = run_test(&state, &good).await.unwrap().0;
        assert_eq!(accepted.get("ok"), Some(&json!(true)));
        assert_eq!(
            accepted.get("detail"),
            Some(&json!("AcoustID accepted the key"))
        );
        let seen = good.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0]
                .iter()
                .any(|(name, value)| name == "client" && value == KEY)
        );

        // Refused: an invalid-key verdict.
        let bad = FakeLookup::scripted(vec![(
            200,
            json!({ "error": { "code": 4, "message": "invalid API key" } }),
        )]);
        let refused = run_test(&state, &bad).await.unwrap().0;
        assert_eq!(refused.get("ok"), Some(&json!(false)));
        assert_eq!(refused.get("reason"), Some(&json!("invalid_key")));
        assert_eq!(
            refused.get("detail"),
            Some(&json!("AcoustID refused the API key"))
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_admin_gate_rejects_a_non_admin() {
        let (state, dir) = state("gate").await;
        state
            .stores
            .auth
            .create("admin", "Str0ngPass!", ROLE_ADMIN)
            .await
            .unwrap();

        // A signed URL is never an administrator.
        let signed = principal(PrincipalKind::Signed, ROLE_ADMIN);
        assert!(matches!(
            require_admin(&state, &signed).await,
            Err(ApiError::Coded {
                code: "admin_required",
                ..
            })
        ));

        // A signed-in user whose role is not admin is refused too.
        let user = principal(PrincipalKind::Session, "user");
        assert!(require_admin(&state, &user).await.is_err());

        // An administrator passes.
        assert_eq!(require_admin(&state, &admin()).await.unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
