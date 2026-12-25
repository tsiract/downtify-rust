//! The request-side view of per-user storage quotas (`SEC-AUTH-11`).
//!
//! Ports `downtify/services/quota.py`: what a request sees of the quotas store
//! (the status object `GET /api/me/storage` answers, `storage_status`), the
//! refusal a download is met with when the account is out of space
//! (`storage_quota_refusal` / `ensure_storage_quota`, the `507`), and the guard
//! the download queue asks before a job starts. The rules and the store live in
//! [`downtify_db::store::storage_quota`]; the routes live in
//! [`crate::routes::storage_quota`].
//!
//! The refusal is deliberately **fail-open**: a quota hiccup returns `None`
//! and never blocks a download, and an admin is never limited (`SEC-AUTH-11a`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde_json::Value;

use downtify_db::store::Stores;
use downtify_db::store::storage_quota::{
    effective_quota, exceeded_message, quota_status, used_bytes,
};
use downtify_download::queue::{QuotaFuture, QuotaGuard};
use downtify_library::catalog::entry_content_key;
use downtify_library::library_context::{LibraryContext, listing_for_request};

use crate::auth::{Principal, ROLE_ADMIN};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// A store failure a route reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The pieces of the running server the quota rules read.
///
/// Holds clones rather than the whole [`AppState`], so the download queue's
/// guard can own one without a reference back to the state it lives in.
#[derive(Clone)]
pub struct QuotaContext {
    /// Every store over the persistence handle.
    stores: Stores,
    /// The music library root, for the live file sizes.
    download_dir: PathBuf,
    /// Whether `DOWNTIFY_DISABLE_AUTH` turned sign-in off (everyone is then an
    /// admin, and no quota applies).
    auth_disabled: bool,
}

impl QuotaContext {
    /// A context over the given pieces.
    pub fn new(stores: Stores, download_dir: PathBuf, auth_disabled: bool) -> Self {
        QuotaContext {
            stores,
            download_dir,
            auth_disabled,
        }
    }

    /// The context of a running server.
    pub fn from_state(state: &AppState) -> Self {
        QuotaContext::new(
            state.stores.clone(),
            state.paths.download_dir.clone(),
            state.auth_disabled,
        )
    }

    /// `quota.library_live_sizes()`: content key -> size of every file the
    /// Library lists (the cached snapshot; empty when it can't be read).
    pub async fn library_live_sizes(&self) -> HashMap<String, i64> {
        let ctx = LibraryContext::new(self.download_dir.clone());
        let entries = listing_for_request(&ctx, None).await;
        let mut sizes: HashMap<String, i64> = HashMap::new();
        for entry in &entries {
            let key = entry_content_key(entry);
            if !key.is_empty() {
                sizes.insert(key, entry.size);
            }
        }
        sizes
    }

    /// `_account_is_admin`: whether the account is an admin (everyone is, with
    /// auth disabled).
    async fn account_is_admin(&self, user_id: i64) -> bool {
        if self.auth_disabled {
            return true;
        }
        matches!(
            self.stores.auth.get(user_id).await,
            Ok(Some(user)) if user.role == ROLE_ADMIN
        )
    }

    /// `quota.storage_status`: what *user_id* downloaded, their quota and the
    /// space left. `sizes` is the live file sizes when the caller already read
    /// them (a batch of accounts reads them once).
    pub async fn storage_status(
        &self,
        user_id: i64,
        is_admin: bool,
        sizes: Option<&HashMap<String, i64>>,
    ) -> ApiResult<Value> {
        let quotas = &self.stores.storage_quotas;
        let own = if user_id != 0 {
            quotas.get(user_id).await.map_err(internal)?
        } else {
            None
        };
        let default = quotas.default().await.map_err(internal)?;
        let (limit, source) = effective_quota(is_admin, own, default);
        let owned = if user_id != 0 {
            self.stores
                .track_owners
                .owned_keys(user_id)
                .await
                .map_err(internal)?
        } else {
            HashSet::new()
        };
        let live = match sizes {
            Some(sizes) => sizes.clone(),
            None => self.library_live_sizes().await,
        };
        Ok(quota_status(used_bytes(&owned, &live), limit, source, own))
    }

    /// `storage_quota_refusal`: why a download for *user_ids* is refused —
    /// every one of them is out of space — or `None` when it may go ahead (no
    /// quotas set, no account behind it, or someone still has room).
    ///
    /// Fail-open: any failure while checking returns `None` and the download
    /// proceeds (`SEC-AUTH-11a`).
    pub async fn refusal(&self, user_ids: &[i64]) -> Option<String> {
        // No quota set at all: nothing to enforce, no library walk.
        if !self.stores.storage_quotas.any_set().await.ok()? {
            return None;
        }
        let users: HashSet<i64> = user_ids.iter().copied().filter(|uid| *uid != 0).collect();
        if users.is_empty() {
            return None;
        }
        let sizes = self.library_live_sizes().await;
        self.refusal_over(&users, &sizes).await
    }

    /// The refusal decision over sizes the caller already read (so tests can
    /// supply them, and a batch walks the library once).
    async fn refusal_over(
        &self,
        users: &HashSet<i64>,
        sizes: &HashMap<String, i64>,
    ) -> Option<String> {
        let mut sorted: Vec<i64> = users.iter().copied().collect();
        sorted.sort();
        let mut message: Option<String> = None;
        for uid in sorted {
            if self.account_is_admin(uid).await {
                return None;
            }
            if self.stores.storage_quotas.get(uid).await.ok()?.is_none()
                && self.stores.storage_quotas.default().await.ok()?.is_none()
            {
                return None;
            }
            let status = self.status_fail_open(uid, sizes).await?;
            if status.get("exceeded").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            message = message.or_else(|| Some(exceeded_message(&status)));
        }
        message
    }

    /// A refusal-style status read that yields `None` on any store failure, so
    /// the caller fails open.
    async fn status_fail_open(&self, user_id: i64, sizes: &HashMap<String, i64>) -> Option<Value> {
        let quotas = &self.stores.storage_quotas;
        let own = quotas.get(user_id).await.ok()?;
        let default = quotas.default().await.ok()?;
        let (limit, source) = effective_quota(false, own, default);
        let owned = self.stores.track_owners.owned_keys(user_id).await.ok()?;
        Some(quota_status(used_bytes(&owned, sizes), limit, source, own))
    }
}

/// `ensure_storage_quota`: `Err` with the `507` refusal when the account
/// behind *principal* has no space left for another download.
pub async fn ensure_storage_quota(ctx: &QuotaContext, principal: &Principal) -> ApiResult<()> {
    // Nothing to enforce: no request-side work at all (no quota is set).
    if !ctx
        .stores
        .storage_quotas
        .any_set()
        .await
        .map_err(internal)?
    {
        return Ok(());
    }
    if principal.is_admin() {
        return Ok(());
    }
    if let Some(message) = ctx.refusal(&[principal.user_id]).await {
        return Err(ApiError::InsufficientStorage(message));
    }
    Ok(())
}

/// The queue's quota guard, over the same context the routes use.
pub struct StoreQuotaGuard {
    ctx: QuotaContext,
}

impl StoreQuotaGuard {
    /// A guard over `ctx`.
    pub fn new(ctx: QuotaContext) -> Self {
        StoreQuotaGuard { ctx }
    }
}

impl QuotaGuard for StoreQuotaGuard {
    fn refusal<'a>(&'a self, user_ids: &'a [i64]) -> QuotaFuture<'a> {
        Box::pin(async move { self.ctx.refusal(user_ids).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::response::IntoResponse;
    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    const GB: i64 = 1024 * 1024 * 1024;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> AppState {
        let dir = std::env::temp_dir().join(format!(
            "downtify-quota-enforce-{tag}-{}-{:?}",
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
        state
    }

    /// A signed-in account with the given role.
    fn principal(id: i64, role: &str) -> Principal {
        Principal {
            kind: PrincipalKind::Session,
            scope: if role == ROLE_ADMIN {
                Scope::Admin
            } else {
                Scope::User
            },
            device_id: String::new(),
            user_id: id,
            username: format!("u{id}"),
            role: role.into(),
        }
    }

    /// Add an account and return its id.
    async fn add_user(state: &AppState, name: &str, role: &str) -> i64 {
        state
            .stores
            .auth
            .create(name, "secret-pass", role)
            .await
            .unwrap()
            .id
    }

    /// Write a library file of `bytes` bytes and own its content key for
    /// `user_id`, returning that key (the join `track_owners` + the listing
    /// uses).
    async fn own_file(state: &AppState, name: &str, bytes: usize, user_id: i64) -> String {
        let path = state.paths.download_dir.join(name);
        std::fs::write(&path, vec![0u8; bytes]).unwrap();
        let ctx = QuotaContext::from_state(state);
        let key = ctx
            .library_live_sizes()
            .await
            .into_iter()
            .find(|(_, size)| *size == bytes as i64)
            .map(|(key, _)| key)
            .expect("the file the test just wrote is listed");
        state
            .stores
            .track_owners
            .add(&key, user_id, name)
            .await
            .unwrap();
        key
    }

    /// The context of `state`.
    fn ctx(state: &AppState) -> QuotaContext {
        QuotaContext::from_state(state)
    }

    // ── The refusal ────────────────────────────────────────────────────

    #[tokio::test]
    async fn no_quota_never_refuses() {
        let state = state("none").await;
        let ana = add_user(&state, "ana", "user").await;
        let bia = add_user(&state, "bia", "user").await;
        own_file(&state, "A.mp3", 400, ana).await;

        assert_eq!(ctx(&state).refusal(&[ana, bia]).await, None);
        assert_eq!(ctx(&state).refusal(&[]).await, None);
    }

    #[tokio::test]
    async fn a_default_quota_refuses_who_is_out_of_space() {
        let state = state("default").await;
        let boss = add_user(&state, "boss", ROLE_ADMIN).await;
        let ana = add_user(&state, "ana", "user").await;
        let bia = add_user(&state, "bia", "user").await;
        own_file(&state, "A.mp3", 600, ana).await;

        state
            .stores
            .storage_quotas
            .set_default(&serde_json::json!(500))
            .await
            .unwrap();

        let message = ctx(&state)
            .refusal(&[ana])
            .await
            .expect("ana is over the default");
        assert!(message.contains("Storage quota reached"), "{message}");
        // Someone else waiting on the same song still has room.
        assert_eq!(ctx(&state).refusal(&[ana, bia]).await, None);
        // Admins are never limited.
        assert_eq!(ctx(&state).refusal(&[boss]).await, None);
        assert_eq!(
            ctx(&state).storage_status(boss, true, None).await.unwrap()["source"],
            serde_json::json!("admin")
        );
    }

    #[tokio::test]
    async fn an_own_quota_beats_the_default() {
        let state = state("own").await;
        let ana = add_user(&state, "ana", "user").await;
        own_file(&state, "A.mp3", 600, ana).await;
        state
            .stores
            .storage_quotas
            .set_default(&serde_json::json!(500))
            .await
            .unwrap();

        // Unlimited of their own overrides the default.
        state
            .stores
            .storage_quotas
            .set(ana, &serde_json::json!(-1))
            .await
            .unwrap();
        assert_eq!(ctx(&state).refusal(&[ana]).await, None);

        // A roomy own quota leaves the account with room.
        state
            .stores
            .storage_quotas
            .set(ana, &serde_json::json!(GB))
            .await
            .unwrap();
        let status = ctx(&state).storage_status(ana, false, None).await.unwrap();
        assert_eq!(status["remaining"], serde_json::json!(GB - 600));
        assert_eq!(status["source"], serde_json::json!("user"));
    }

    // ── The 507 ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn ensure_storage_quota_answers_507() {
        let state = state("ensure").await;
        let boss = add_user(&state, "boss", ROLE_ADMIN).await;
        let ana = add_user(&state, "ana", "user").await;
        let bia = add_user(&state, "bia", "user").await;
        own_file(&state, "A.mp3", 600, ana).await;
        state
            .stores
            .storage_quotas
            .set(ana, &serde_json::json!(100))
            .await
            .unwrap();

        let err = ensure_storage_quota(&ctx(&state), &principal(ana, "user"))
            .await
            .unwrap_err();
        match err {
            ApiError::InsufficientStorage(message) => {
                assert!(message.contains("100 B"), "{message}");
            }
            other => panic!("expected a 507, got {other:?}"),
        }
        // Room to spare: no refusal.
        ensure_storage_quota(&ctx(&state), &principal(bia, "user"))
            .await
            .unwrap();
        // An admin is never limited.
        ensure_storage_quota(&ctx(&state), &principal(boss, ROLE_ADMIN))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn ensure_storage_quota_is_a_no_op_without_quotas() {
        let state = state("noop").await;
        let ana = add_user(&state, "ana", "user").await;
        own_file(&state, "A.mp3", 600, ana).await;
        // No quota is set: nothing to enforce.
        ensure_storage_quota(&ctx(&state), &principal(ana, "user"))
            .await
            .unwrap();
    }

    #[test]
    fn the_507_body_is_a_plain_message() {
        let response =
            ApiError::InsufficientStorage("Storage quota reached".into()).into_response();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::INSUFFICIENT_STORAGE
        );
    }
}
