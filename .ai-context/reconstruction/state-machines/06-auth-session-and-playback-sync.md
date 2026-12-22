# Auth, session and playback sync — states and transitions

> **Purpose.** This document specifies the stateful machines of the authentication
> and real-time layer: the **browser session**, the **device token**, the
> **WebSocket ticket**, the **pairing** flow, the **OIDC transaction**, and the
> playback-sync **presence** and **group**/handover state. It records the lifetime of
> each and where it is held, so a rebuild team can reproduce sign-in, pairing,
> sockets and synchronized playback with the same TTLs and the same durable/ephemeral
> split. Cross-link `api-contracts/02-authentication-and-sessions.md` (`API-02`) and
> `data-contracts/03-auth-and-activity-stores.md` (`DATA-03`).

## Scope

- **In scope:** the browser session (`STATE-26`); the device token (`STATE-27`); the
  WebSocket ticket (`STATE-28`); pairing (`STATE-29`); the OIDC transaction
  (`STATE-30`); presence (`STATE-31`); the playback-sync group (`STATE-32`); the
  leader **handover** (`STATE-33`).
- **Out of scope:** user/role records and the endpoints' shapes (see `API-02`); the
  signed-URL signer beyond noting its TTL; the download WebSocket frames (see 02); the
  rate limiter behind sign-in (see `api-contracts/02` and index `Q-5`).
- **Compatibility target:** the observed system; every statement carries
  `Evidence: <path>:<line>` or is labelled `unknown`. Half 1 is the technology-free
  model; Half 2 is the technology record.

---

## Half 1 — Technology-free model

### `STATE-26` — browser session

- **State set:** *valid* → *live* (touched, expiry pushed forward) → *expired*
  (deleted on presentation) → *ended* (explicit sign-out). Evidence:
  `downtify/auth/core.py:585-650,670-694` (observed).
- **Initial state:** a session is created valid with `expires_at = now + SESSION_TTL`.
  Evidence: `downtify/auth/core.py:585-606` (observed).
- **Terminal state:** expired (deleted) or ended (deleted). Evidence:
  `downtify/auth/core.py:630-634,670-694` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | valid | sign-in succeeds | — | an `auth_sessions` row keyed by the token's hash; the cookie is set |
| valid | live | the session is presented | not past `expires_at` | if touched at least `SESSION_TOUCH_INTERVAL` ago, `expires_at` pushed to `now + SESSION_TTL` |
| valid | expired | the session is presented | past `expires_at` | the row is deleted; the request is anonymous |
| valid/live | ended | sign-out | — | the row is deleted; the sign-in cache cleared |
| valid (all of a user) | ended | password change / revoke user, keeping one | — | every other session of the user deleted |
| valid (all) | ended | revoke everything | — | all sessions deleted; the signing key rotated |

  Evidence: `downtify/auth/core.py:585-694,844-877` (observed).
- **Lifetime & guards (observed/documented):** the cookie is `downtify_session`; the
  TTL is `SESSION_TTL = 30 days`; the touch interval is `SESSION_TOUCH_INTERVAL = 1h`;
  a sign-in result is cached for `SIGN_IN_CACHE_SECONDS = 30.0`. Evidence:
  `downtify/auth/core.py:103-113`; also stated in `api-contracts/02` (`API-02`)
  (documented).
- **Persistence:** durable — the `auth_sessions` table in the auth DB. Evidence:
  `downtify/auth/core.py:548-605` (observed).

### `STATE-27` — device token

- **State set:** *active* → *revoked*. Evidence:
  `downtify/auth/core.py:698-729,833-842` (observed).
- **Initial state:** active at creation (`revoked_at` empty). Evidence:
  `downtify/auth/core.py:698-729` (observed).
- **Terminal state:** revoked (`revoked_at` set) — the token is refused afterwards.
  Evidence: `downtify/auth/core.py:804,833-842` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | active | a device is paired | — | an `auth_devices` row; the token is returned once and never stored |
| active | active (seen) | the token is verified | valid, secret matches, not revoked, user exists | `last_seen_at`/`last_ip` updated when touched at least `DEVICE_TOUCH_INTERVAL` ago |
| active | revoked | the device is revoked | not already revoked | `revoked_at` set; the sign-in cache cleared |
| active (all of a user) | revoked | the user is revoked | — | every device of the user unpaired |
| active (all) | revoked | revoke everything | — | every device unpaired; signing key rotated |

  Evidence: `downtify/auth/core.py:698-729,774-815,833-877` (observed).
- **Token shape & guards (observed):** the token is `dtfy_<device_id>_<secret>`
  (`TOKEN_PREFIX = 'dtfy_'`); only the secret's hash is stored; verification is
  constant-time and refuses a revoked device or a user that no longer exists. The
  touch interval is `DEVICE_TOUCH_INTERVAL = 1 minute`. Evidence:
  `downtify/auth/core.py:109,124-126,698-729,774-815`.
- **Persistence:** durable — the `auth_devices` table in the auth DB. Evidence:
  `downtify/auth/core.py:710-726` (observed).

### `STATE-28` — WebSocket ticket

- **State set:** *issued* (single-use) → *claimed* (used up) or *expired*. Evidence:
  `downtify/auth/core.py:310-333` (observed).
- **Initial state:** issued with `expires = now + WS_TICKET_TTL_SECONDS`. Evidence:
  `downtify/auth/core.py:318-326` (observed).
- **Terminal states:** claimed (popped) or expired (dropped on the next prune or a
  claim). Evidence: `downtify/auth/core.py:322-333` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | issued | a ticket is requested | — | a ticket keyed by its hash in memory |
| issued | claimed | the ticket is presented | not expired | the entry is popped (single use) |
| issued | expired | the ticket is presented after the TTL, or pruned | past `expires` | refused |

  Evidence: `downtify/auth/core.py:310-333` (observed).
- **Lifetime (observed/documented):** `WS_TICKET_TTL_SECONDS = 60`. Evidence:
  `downtify/auth/core.py:117`; also stated in `api-contracts/02` (`API-02`).
- **Persistence:** ephemeral — in-memory `TicketStore`. Evidence:
  `downtify/auth/core.py:310-316` (observed).

### `STATE-29` — pairing

- **State set:** `pending` → `paired`; both reach `expired` (pending) or are pruned.
  Evidence: `downtify/auth/core.py:287-303` (observed).
- **Initial state:** `pending`. Evidence: `downtify/auth/core.py:232-251,300-303`
  (observed).
- **Terminal states:** `paired` (device completed), `expired` (TTL, or pruned),
  cancelled (removed). Evidence: `downtify/auth/core.py:281-307` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `pending` | the web page starts pairing | — | a session with a code hash; `expires = now + PAIRING_TTL_SECONDS` |
| `pending` | (code used) | an app claims the code | correct code, not expired, not already used | the code hash is blanked and the entry marked used, before the token is made |
| `pending` | `paired` | the app completes pairing | — | the device is stored on the entry |
| `pending` | `expired` | the TTL passes, or it is presented after it | `expires <= now` | refused as `expired` |
| (any) | (removed) | cancel | — | the entry is popped |

  Evidence: `downtify/auth/core.py:211-307` (observed).
- **Lifetime & guards (observed/documented):** `PAIRING_TTL_SECONDS = 300`; the code
  is single-use and atomic; a claimed entry lingers 60 s so the page sees it.
  Evidence: `downtify/auth/core.py:115,220-307`; also stated in
  `api-contracts/02` (`API-02`).
- **Persistence:** ephemeral — in-memory `PairingStore` (does not survive a restart,
  which is fine for something lasting five minutes). Evidence:
  `downtify/auth/core.py:211-224` (documented/observed).

### `STATE-30` — OIDC transaction

- **State set:** *pending* (single-use) → *consumed* or *expired*. Evidence:
  `downtify/auth/oidc.py:83-110` (observed).
- **Initial state:** pending with `expires = now + ttl` (default 600 s), holding a
  state, nonce and verifier. Evidence: `downtify/auth/oidc.py:91-103` (observed).
- **Terminal states:** consumed (popped) or expired. Evidence:
  `downtify/auth/oidc.py:105-110` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | pending | an authorization URL is built | — | a pending entry with state/nonce/verifier |
| pending | consumed | the provider callback returns `state` | the state is present and not expired | the entry is popped; nonce/verifier returned |
| pending | expired | the TTL passes, or pruned | past `expires` | refused |

  Evidence: `downtify/auth/oidc.py:83-110,113-125,331-336` (observed).
- **Lifetime (observed/documented):** default `ttl_seconds = 600` (10 minutes);
  stated as the OIDC transaction TTL in `api-contracts/02` (`API-02`).
- **Persistence:** ephemeral — in-memory `OIDCTransactions`. Evidence:
  `downtify/auth/oidc.py:83-89` (observed/documented).

### `STATE-31` — presence

- **State set:** *present* → *absent*. Evidence:
  `downtify/player/presence.py:1-18,57-70` (observed).
- **Initial state:** absent (a device is not present until it announces). Evidence:
  `downtify/player/presence.py:1-7` (documented).
- **Terminal state:** absent (dropped).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | present | a socket announces itself (`presence`) | — | an entry keyed by `(user_id, client_id)` |
| present | present | a heartbeat or any announcement | — | `seen` updated |
| present | absent | the socket closes | — | the entry is removed |
| present | absent | no announcement for `PRESENCE_TIMEOUT` | `now - seen > timeout` | the entry is dropped on the next prune |

  Evidence: `downtify/player/presence.py:1-7,26-29,57-70` (observed/documented).
- **Guards (observed/documented):** a client repeats its announcement every
  `HEARTBEAT = 30 s`; a socket silent for `PRESENCE_TIMEOUT = 90 s` is no longer
  present; one browser is one device (the socket that plays, else the one that
  connected last). Evidence: `downtify/player/presence.py:1-18,26-54`.
- **Persistence:** ephemeral — in-memory `Presence`; rebuilt from live sockets.
  Evidence: `downtify/player/presence.py:1-7,57-64` (documented/observed).

### `STATE-32` — playback-sync group

- **State set:** *none* → *formed* (≥ 2 distinct devices) → (*handover*, see
  `STATE-33`) → *ended* (fewer than two members). Evidence:
  `downtify/player/sync.py:1-11,239-271,317-391` (observed/documented).
- **Initial state:** no group for the user. Evidence:
  `downtify/player/sync.py:1-11` (documented).
- **Terminal state:** ended (the group is removed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | formed | a player starts playing while a candidate device is present (`auto_join`) | at least `MIN_DEVICES` (2) distinct devices | a group `{id, leader, members}` |
| (none) | formed | a device is added by `announce` | enough candidates | as above |
| formed | formed | a device joins or leaves | ≥ `MIN_DEVICES` members remain | the member list changes |
| formed | handover | the leader goes/stops/leaves or a member takes/claims | see `STATE-33` | a new leader; the music goes on |
| formed | ended | a member leaves and fewer than `MIN_DEVICES` remain | `< MIN_DEVICES` | the group is removed; a `playback_sync` frame with `group: null` |

  Evidence: `downtify/player/sync.py:1-11,239-271,317-391,433-456,533-703`;
  `downtify/services/playback_sync.py:136-210` (observed/documented).
- **Guards / rules (observed/documented):** a song ending or changing must never end
  a group (a `stopped` report from the leader is given `LEADER_GRACE` before a
  handover); the device a user touches leads at once (`take`); a group forms by
  itself from present candidates with `auto_sync`. A member needn't play. Evidence:
  `downtify/player/sync.py:1-54,433-456`.
- **Persistence:** ephemeral — in-memory `SyncGroups`, one per user; rebuilt from
  live players/presence. Evidence: `downtify/player/sync.py:1-11` (documented).

### `STATE-33` — playback-sync leader handover

- **State set (the change of leader, and its reason):** reasons `gone`, `leave`,
  `take`, `claim`, `output`. Evidence: `downtify/player/sync.py:77-90,239-271`
  (observed).
- **Initial state:** a leader holds the lead (no handover pending). Evidence:
  `downtify/player/sync.py:1-27` (documented).
- **Settled (terminal) states:** the new leader takes over (`Outcome.handover` sent)
  or the group ends. A *pending* departure is retried after `retry_in`. Evidence:
  `downtify/player/sync.py:88-90,239-271`; `downtify/services/playback_sync.py:151-193`
  (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| leader holds | handover (`gone`) | the leader is gone | a member remains | the first member after it leads; `handover` frame relayed |
| leader holds | handover (`leave`) | the leader leaves | a member remains | as above |
| leader holds | handover (`take`) | the touched device takes the lead | — | that member leads |
| leader holds | handover (`claim`) | a member claims the lead | the leader has been silent for `LEADER_SILENCE` | that member leads |
| leader holds | handover (`output`) | the output is moved | a member remains | that member leads |
| leader paused/stopped | pending then handover | a `stopped` report | the grace of `LEADER_GRACE` passes without a new report | a handover once the grace is over |
| leader paused/away | (forgotten) | `FORGOTTEN_AFTER` passes | — | the leader is forgotten; whoever presses play elsewhere sounds alone |

  Evidence: `downtify/player/sync.py:44-54,77-90,239-271,433-456,664-703`;
  `downtify/services/playback_sync.py:136-210` (observed/documented).
- **Constants / guards (observed):** `MIN_DEVICES = 2`; `LEADER_SILENCE = 4.0 s`;
  `LEADER_GRACE = 5.0 s`; `FORGOTTEN_AFTER = 600.0 s`. A `stopped` report starts the
  grace; a `playing` report triggers `auto_join`; anything else re-checks the group.
  Evidence: `downtify/player/sync.py:43-54`;
  `downtify/services/playback_sync.py:196-210`.
- **Persistence:** ephemeral — in-memory; a handover's queue is kept in memory (and
  refreshed from the database) so a later takeover is right. Evidence:
  `downtify/player/sync.py:1-11`; `downtify/services/playback_sync.py:151-168`
  (documented/observed).

---

## Half 2 — Technology record

| Concern | Technology | Evidence |
| --- | --- | --- |
| Sessions/devices store | `AuthStore` over the auth DB (`auth_sessions`, `auth_devices`) | `downtify/auth/core.py:485-605,698-726` |
| Sign-in cache | `_SignInCache` (generation + TTL), `SIGN_IN_CACHE_SECONDS = 30.0` | `downtify/auth/core.py:113,431-481` |
| Session cookie | `SESSION_COOKIE = 'downtify_session'`; `SESSION_TTL = 30 days`; `SESSION_TOUCH_INTERVAL = 1h` | `downtify/auth/core.py:103-107` |
| Device token | `TOKEN_PREFIX = 'dtfy_'`; `DEVICE_TOUCH_INTERVAL = 1 minute` | `downtify/auth/core.py:109,124-126,698-729` |
| WS tickets | `TicketStore` (in memory), `WS_TICKET_TTL_SECONDS = 60` | `downtify/auth/core.py:117,310-333` |
| Pairing | `PairingStore` (in memory), `PAIRING_TTL_SECONDS = 300` | `downtify/auth/core.py:115,211-307` |
| OIDC transaction | `OIDCTransactions` (in memory, default ttl 600 s) | `downtify/auth/oidc.py:83-110` |
| Signed URLs | `UrlSigner`; `SIGNED_URL_DEFAULT_TTL = 3600`, `SIGNED_URL_MAX_TTL = 24 * 3600` | `downtify/auth/core.py:119-120,890` |
| Presence | `Presence` (in memory), `PRESENCE_TIMEOUT = 90`, `HEARTBEAT = 30` | `downtify/player/presence.py:26-64` |
| Sync groups | `SyncGroups` (in memory), `MIN_DEVICES`/`LEADER_SILENCE`/`LEADER_GRACE`/`FORGOTTEN_AFTER` | `downtify/player/sync.py:43-54` |
| Playback frames | `send_group`/`publish`/`after_report` over the WebSocket | `downtify/services/playback_sync.py:136-210` |

Cross-links: this machine's store record is
`data-contracts/03-auth-and-activity-stores.md` (`DATA-03`); the endpoints and TTLs
are restated in `api-contracts/02-authentication-and-sessions.md` (`API-02`); the
authorization rules are `authorization-model.md` (`SEC-AUTH-*`). The rate limiter
behind sign-in is cross-referenced from `api-contracts/02` (index `Q-5`).

## Compatibility & deviations

- **Durable identity, ephemeral tickets.** Sessions and devices **MUST** be durable
  (survive a restart); tickets, pairings, OIDC transactions, presence and sync groups
  are in memory and **MUST** be re-derived. Evidence:
  `downtify/auth/core.py:211-224,310-316`; `downtify/player/presence.py:1-7`;
  `downtify/player/sync.py:1-11`.
- **Single-use secrets.** A WS ticket, a pairing code and an OIDC state are each
  single-use; a rebuild **MUST** consume them atomically. Evidence:
  `downtify/auth/core.py:253-272,328-333`; `downtify/auth/oidc.py:105-110`.
- **A song change must never end a group.** A rebuild **MUST** keep the leader grace
  so a `stopped` report followed by a new report does not hand over prematurely.
  Evidence: `downtify/player/sync.py:13-19,44-54`;
  `downtify/services/playback_sync.py:196-210`.
- **The token is shown once.** A device token is never stored (only its secret's
  hash); a rebuild **MUST NOT** persist the plaintext token. Evidence:
  `downtify/auth/core.py:698-729`.

## Open questions

- `Q-1` — **The rate-limiter window/limit values** behind the sign-in transitions are
  `unknown, see downtify/auth/core.py` (`RateLimiter`, cross-referenced from
  `api-contracts/02`). `unknown`.
- `Q-2` — **The exact `auth_sessions`/`auth_devices` column sets** (ip, user_agent,
  last_ip) are partly visible: `unknown, see downtify/auth/core.py` and
  `data-contracts/03`. Partially `unknown`.
- `Q-3` — **The `SyncGroups` member/handover queues' full field set** (the kept
  leader queue, `last_state`, `queue_age`) is summarised, not enumerated:
  `unknown, see downtify/player/sync.py` and `downtify/services/playback_sync.py`.
  Partially `unknown`.
- `Q-4` — **Whether a group survives a brief process restart** (all sync state is in
  memory) is `unknown`; by construction it does not, and clients re-form from
  presence. `inferred`.
- `Q-5` — **The signed-URL TTL defaults and max** are documented as constants; their
  per-endpoint overrides are `unknown, see downtify/auth/core.py` (`UrlSigner`) and
  `api-contracts/02`. Partially `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/auth/core.py` | 103-126, 211-333, 431-481, 485-605, 698-877 |
| `downtify/auth/oidc.py` | 83-125, 331-336 |
| `downtify/player/presence.py` | 1-70 |
| `downtify/player/sync.py` | 1-90, 239-271, 317-456, 533-703 |
| `downtify/services/playback_sync.py` | 136-210 |
| `api-contracts/02-authentication-and-sessions.md` | TTL statements (`API-02`) |
| `data-contracts/03-auth-and-activity-stores.md` | stores (`DATA-03`) |

Cross-links: `api-contracts/02-authentication-and-sessions.md` (`API-02`),
`data-contracts/03-auth-and-activity-stores.md` (`DATA-03`),
`authorization-model.md` (`SEC-AUTH-*`), `failure-behavior.md` (`FAIL-001`),
`known-deviations.md` (`DEV-02`).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
