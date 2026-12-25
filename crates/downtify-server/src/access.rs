//! What a request may see of the library (`downtify/services/access.py`).
//!
//! A shared, non-route home for the two questions both the catalogue routes and
//! the Subsonic bridge ask: which rules hide content from a user
//! ([`hidden_rules`], [`admin_hidden_rules`]) and which content keys a
//! non-admin may see ([`allowed_entry_keys`]). Keeping them here lets a route
//! and a service answer identically.

use std::collections::HashSet;

use downtify_library::catalog::entry_content_key;
use downtify_library::library_context::{LibraryContext, listing_for_request};
use downtify_library::visibility::HiddenRules;

use crate::auth::Principal;
use crate::state::AppState;

/// The current hidden rules; an empty set when the store cannot be read
/// (`access.hidden_rules`).
pub async fn hidden_rules(state: &AppState) -> HiddenRules {
    match state.visibility.rules().await {
        Ok(rules) => rules,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the hidden library rules");
            HiddenRules::default()
        }
    }
}

/// The hidden rules an admin's own view annotates with — `None` for everyone
/// else, or while nothing is hidden (`access.admin_hidden_rules`).
pub async fn admin_hidden_rules(state: &AppState, principal: &Principal) -> Option<HiddenRules> {
    if !principal.is_admin() {
        return None;
    }
    let rules = hidden_rules(state).await;
    (!rules.is_empty()).then_some(rules)
}

/// The content keys a non-admin may see, or `None` when the whole library is
/// visible (`access.allowed_entry_keys`).
///
/// An admin sees everything (`None`); an anonymous principal sees nothing
/// (an empty set); a non-admin sees the listing minus what the rules hide
/// (`None` while nothing is hidden, so no request re-walks). The per-user
/// library half of the Python function is not ported — no owner or liked-path
/// store exists yet.
pub async fn allowed_entry_keys(
    state: &AppState,
    ctx: &LibraryContext,
    principal: &Principal,
) -> Option<HashSet<String>> {
    if principal.is_admin() {
        return None;
    }
    if principal.user_id == 0 {
        return Some(HashSet::new());
    }
    let rules = hidden_rules(state).await;
    if rules.is_empty() {
        return None;
    }
    let entries = listing_for_request(ctx, None).await;
    Some(
        entries
            .iter()
            .filter(|entry| !rules.hides(entry))
            .map(entry_content_key)
            .collect(),
    )
}
