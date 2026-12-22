//! In-memory pairing sessions, WebSocket tickets and rate limiters.
//!
//! Reproduces `PairingStore`, `TicketStore` and `RateLimiter` in
//! `downtify/auth/core.py`. Pairing sessions and tickets last minutes and don't
//! survive a restart, so they live in memory; only the **hash** of a pairing
//! code or a ticket is kept, and claiming either is atomic and single-use.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use downtify_db::crypto::{constant_time_eq, random_alphabet, random_token, sha256_hex};
use serde_json::{Value, json};

use crate::auth::Principal;

/// How long a pairing code shown in `Settings > Apps` can be used.
pub const PAIRING_TTL_SECONDS: u64 = 300;
/// How long a WebSocket ticket can be used.
pub const WS_TICKET_TTL_SECONDS: u64 = 60;

/// Crockford base32 (no `I`, `L`, `O`, `U`); 8 characters ≈ 40 bits.
const PAIR_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PAIR_CODE_LENGTH: usize = 8;

/// A random `XXXX-XXXX` pairing code.
pub fn new_pairing_code() -> String {
    let raw = random_alphabet(PAIR_ALPHABET, PAIR_CODE_LENGTH);
    format!("{}-{}", &raw[..4], &raw[4..])
}

/// A typed or scanned code in its canonical form (no dash, upper case,
/// look-alike letters read as Crockford does), or `''`.
pub fn normalize_pairing_code(value: &str) -> String {
    let text: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            'U' => 'V',
            other => other,
        })
        .collect();
    if text.chars().count() != PAIR_CODE_LENGTH || !text.bytes().all(|b| PAIR_ALPHABET.contains(&b))
    {
        return String::new();
    }
    text
}

struct PairingEntry {
    code_hash: String,
    expires: Instant,
    device: Option<Value>,
    user_id: i64,
}

/// Pairing sessions waiting for an app, kept in memory.
#[derive(Default)]
pub struct PairingStore {
    sessions: Mutex<HashMap<String, PairingEntry>>,
}

impl PairingStore {
    /// A new, empty store.
    pub fn new() -> Self {
        PairingStore {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    fn prune(sessions: &mut HashMap<String, PairingEntry>, now: Instant) {
        sessions.retain(|_, entry| {
            // A completed one stays a little longer so the page sees it.
            let grace = match &entry.device {
                Some(device) if !device.is_null() => Duration::from_secs(60),
                _ => Duration::ZERO,
            };
            entry.expires + grace > now
        });
    }

    /// A new pairing session for `user_id`'s account:
    /// `{pairing_id, code, expires_in}`.
    pub fn create(&self, user_id: i64) -> Value {
        let code = new_pairing_code();
        let pairing_id = random_token(12);
        let now = Instant::now();
        let mut sessions = self.sessions.lock().expect("pairing lock");
        Self::prune(&mut sessions, now);
        sessions.insert(
            pairing_id.clone(),
            PairingEntry {
                code_hash: sha256_hex(&normalize_pairing_code(&code)),
                expires: now + Duration::from_secs(PAIRING_TTL_SECONDS),
                device: None,
                user_id,
            },
        );
        json!({
            "pairing_id": pairing_id,
            "code": code,
            "expires_in": PAIRING_TTL_SECONDS,
        })
    }

    /// The id of the pending session `code` belongs to, now used up; `None` for
    /// a wrong, expired or already used code.
    pub fn claim(&self, code: &str) -> Option<String> {
        let canonical = normalize_pairing_code(code);
        if canonical.is_empty() {
            return None;
        }
        let wanted = sha256_hex(&canonical);
        let now = Instant::now();
        let mut sessions = self.sessions.lock().expect("pairing lock");
        Self::prune(&mut sessions, now);
        for (pairing_id, entry) in sessions.iter_mut() {
            if entry.device.is_some() || entry.expires <= now {
                continue;
            }
            if constant_time_eq(&entry.code_hash, &wanted) {
                // Used up at once, before the token is even made.
                entry.code_hash.clear();
                entry.device = Some(Value::Null);
                return Some(pairing_id.clone());
            }
        }
        None
    }

    /// The user a pairing session is for, while it exists.
    pub fn owner(&self, pairing_id: &str) -> Option<i64> {
        let sessions = self.sessions.lock().expect("pairing lock");
        sessions.get(pairing_id).map(|entry| entry.user_id)
    }

    /// Mark a session complete with the device it paired.
    pub fn complete(&self, pairing_id: &str, device: Value) {
        let mut sessions = self.sessions.lock().expect("pairing lock");
        if let Some(entry) = sessions.get_mut(pairing_id) {
            entry.device = Some(device);
        }
    }

    /// `{status: pending|paired|expired, device?, expires_in?}`.
    pub fn status(&self, pairing_id: &str) -> Value {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().expect("pairing lock");
        Self::prune(&mut sessions, now);
        let Some(entry) = sessions.get(pairing_id) else {
            return json!({ "status": "expired" });
        };
        match &entry.device {
            // `Some(Null)` means "claimed but not completed yet".
            Some(device) if !device.is_null() => {
                json!({ "status": "paired", "device": device })
            }
            Some(_) => json!({ "status": "pending", "expires_in": 0 }),
            None if entry.expires <= now => json!({ "status": "expired" }),
            None => {
                let remaining = entry.expires.saturating_duration_since(now).as_secs();
                json!({ "status": "pending", "expires_in": remaining })
            }
        }
    }

    /// Drop a session.
    pub fn cancel(&self, pairing_id: &str) {
        self.sessions
            .lock()
            .expect("pairing lock")
            .remove(pairing_id);
    }
}

/// Single-use, short-lived WebSocket tickets, kept in memory.
#[derive(Default)]
pub struct TicketStore {
    tickets: Mutex<HashMap<String, (Instant, Principal)>>,
}

impl TicketStore {
    /// A new, empty store.
    pub fn new() -> Self {
        TicketStore {
            tickets: Mutex::new(HashMap::new()),
        }
    }

    /// Make a ticket for `principal`.
    pub fn create(&self, principal: Principal) -> String {
        let ticket = random_token(24);
        let now = Instant::now();
        let mut tickets = self.tickets.lock().expect("ticket lock");
        tickets.retain(|_, (expires, _)| *expires > now);
        tickets.insert(
            sha256_hex(&ticket),
            (now + Duration::from_secs(WS_TICKET_TTL_SECONDS), principal),
        );
        ticket
    }

    /// Consume a ticket; the principal it was made for, or `None`.
    pub fn claim(&self, ticket: &str) -> Option<Principal> {
        let found = self
            .tickets
            .lock()
            .expect("ticket lock")
            .remove(&sha256_hex(ticket));
        match found {
            Some((expires, principal)) if expires > Instant::now() => Some(principal),
            _ => None,
        }
    }
}

/// At most `limit` failures per key within `window`.
pub struct RateLimiter {
    limit: usize,
    window: Duration,
    hits: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    /// `limit` failures per `window`.
    pub fn new(limit: usize, window: Duration) -> Self {
        RateLimiter {
            limit,
            window,
            hits: Mutex::new(HashMap::new()),
        }
    }

    fn recent<'a>(
        hits: &'a mut HashMap<String, VecDeque<Instant>>,
        window: Duration,
        key: &str,
        now: Instant,
    ) -> &'a mut VecDeque<Instant> {
        let queue = hits.entry(key.to_string()).or_default();
        while let Some(front) = queue.front()
            && *front <= now - window
        {
            queue.pop_front();
        }
        queue
    }

    /// Seconds until `key` may try again; `0` when it may now.
    pub fn retry_after(&self, key: &str) -> i64 {
        let now = Instant::now();
        let mut hits = self.hits.lock().expect("rate lock");
        let queue = Self::recent(&mut hits, self.window, key, now);
        if queue.len() < self.limit {
            return 0;
        }
        let oldest = *queue.front().expect("a full queue is not empty");
        let remaining = (oldest + self.window).saturating_duration_since(now);
        (remaining.as_secs() as i64).max(1) + 1
    }

    /// Record a failure for `key`.
    pub fn fail(&self, key: &str) {
        let now = Instant::now();
        let mut hits = self.hits.lock().expect("rate lock");
        Self::recent(&mut hits, self.window, key, now).push_back(now);
    }

    /// Forget a key's failures.
    pub fn reset(&self, key: &str) {
        self.hits.lock().expect("rate lock").remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_core::scopes::Scope;

    #[test]
    fn pairing_codes_normalize() {
        assert_eq!(normalize_pairing_code("abcd-efgh"), "ABCDEFGH");
        // Crockford look-alikes read as digits/letters.
        assert_eq!(normalize_pairing_code("il0o-vwxy"), "1100VWXY");
        assert_eq!(normalize_pairing_code("0123 4567"), "01234567");
        assert!(new_pairing_code().contains('-'));
    }

    #[test]
    fn pairing_claims_once() {
        let store = PairingStore::new();
        let created = store.create(7);
        let pairing_id = created["pairing_id"].as_str().unwrap().to_string();
        let code = created["code"].as_str().unwrap().to_string();
        assert_eq!(store.owner(&pairing_id), Some(7));
        assert_eq!(store.claim(&code).as_deref(), Some(pairing_id.as_str()));
        // A second claim of the same code fails.
        assert!(store.claim(&code).is_none());
    }

    #[test]
    fn tickets_claim_once() {
        let store = TicketStore::new();
        let principal = Principal::public();
        let ticket = store.create(principal.clone());
        assert!(store.claim(&ticket).is_some());
        assert!(store.claim(&ticket).is_none());
        let _ = Scope::Client;
    }

    #[test]
    fn rate_limiter_counts_and_resets() {
        let limiter = RateLimiter::new(2, Duration::from_secs(300));
        assert_eq!(limiter.retry_after("ip"), 0);
        limiter.fail("ip");
        assert_eq!(limiter.retry_after("ip"), 0);
        limiter.fail("ip");
        assert!(limiter.retry_after("ip") >= 1);
        limiter.reset("ip");
        assert_eq!(limiter.retry_after("ip"), 0);
    }
}
