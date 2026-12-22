# Target Architecture 07 — Authorization Layer and Parity Risks

> **Status: PROPOSED. Not observed, not approved.** A design opinion for
> `~/Projects/downtify-rust`, not a finding about the existing system.
>
> **Purpose.** This sub-document proposes the `tower` authorization layer that
> reproduces the observed ranked-scope + default-deny model, and then enumerates
> the **parity risks** — the places where "a clean Rust rewrite" can silently
> change behaviour — together with the explicit list of things the rebuild MUST NOT
> change. The team needs this because the wire contract and the security controls
> are the parts of a rebuild that are most easily "improved" into incompatibility.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-701 | A `tower` layer implements the ranked scope model | proposed |
| TA-702 | A declarative `(method, path-pattern) → scope` table, evaluated first-match-wins | proposed |
| TA-703 | The session cookie (`downtify_session`, HttpOnly, sliding 30-day) is preserved | proposed |
| TA-704 | The device token (`dtfy_<id>_<secret>` Bearer, SHA-256 stored) is preserved | proposed |
| TA-705 | Signed URLs bind `method + path + sorted query` | proposed |
| TA-706 | Single-use WS tickets and a 300 s pairing TTL are preserved | proposed |
| TA-707 | Subsonic uses a separate app password with its own rate limit | proposed |
| TA-708 | A test asserts every registered route appears in the table | proposed |
| TA-709 | The library-only guard is preserved | proposed |
| TA-710 | Auth-disabled mode is preserved as an explicit, warned posture | proposed |
| TA-711 | Parity risk 1 — tag frames | proposed |
| TA-712 | Parity risk 2 — loudness / ReplayGain | proposed |
| TA-713 | Parity risk 3 — cookie attributes (undefined in the original) | proposed |
| TA-714 | Parity risk 4 — Subsonic error semantics | proposed |
| TA-715 | Parity risk 5 — signed-URL input order | proposed |
| TA-716 | Parity risk 6 — subprocess behaviour | proposed |
| TA-717 | Parity risk 7 — concurrency model | proposed |
| TA-720 | The must-not-change list (restatement of TA-110…TA-114) | proposed |

## Scope

In scope: the authorization layer design, the denial semantics, the parity-risk
list and the must-not-change list. Out of scope: the actor/credential reference
detail (owned by `authorization-model.md`, restated only), the middleware position
in the chain (sub-document 06) and the per-route scope assignment
(`authorization-model.md` SEC-AUTH-02).

## Body

### The authorization layer (ta-701, ta-702)

**TA-701 / TA-702.** The rebuild implements the ranked scope model
(`public < client < user < admin`) and the **default-deny** route table as a
`tower` layer plus a declarative `(method, path-pattern) → scope` table. The table
is a list evaluated **first match wins**; anything not listed requires the
**admin** scope, so a new route fails safe (deny), never open. The layer resolves
a session cookie, device token, signed URL or WS ticket into a principal, then
enforces the table; it applies the same rules to HTTP routes, static mounts **and
the WebSocket**.

*Observed baseline:* access is granted iff `_RANK[held] >= _RANK[needed]`;
`classify()` returns `ADMIN` as the default when no rule matches. Evidence:
`.ai-context/reconstruction/authorization-model.md:25-77`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:86-104`.

Denial semantics the rebuild MUST reproduce:

- missing principal → `401` with a `{"detail": ...}` body and
  `WWW-Authenticate: Bearer realm="Downtify"`;
- held scope below needed → `403` (`This needs an admin` for a session, else
  `This needs a signed-in browser`);
- a revoked device token → `401` even on a public route (so an app learns it was
  unpaired);
- a cookie-bearing principal on an unsafe method or a WS handshake from a
  cross-site request → `403 Cross-site request refused` unless same-origin;
- a denied WS handshake → close code `4401` before `accept()`.

Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:125-137`.

### Mechanics that must be preserved (ta-703…ta-710)

**TA-703 — Session cookie.** `downtify_session`, **HttpOnly**, valid 30 days after
last use, expiry pushed back at most hourly; ids stored hashed (SHA-256) and
compared constant-time; a checked session is trusted for a short cache window and
cleared immediately on sign-out/revoke/account change. Evidence:
`.ai-context/reconstruction/authorization-model.md:92-100`,
`.ai-context/reconstruction/security-requirements.md:25-28`.

**TA-704 — Device token.** `dtfy_<device id>_<secret>` sent as a Bearer header;
**only a hash of the secret is stored**; a device can be revoked any time.
Evidence: `.ai-context/reconstruction/authorization-model.md:102-109`.

**TA-705 — Signed URLs.** Query params `exp`, `kid`, `sig`, where `sig` is an HMAC
over the **HTTP method, the path and every other query parameter**; valid until
`exp` and only while the device is not revoked; long-lived tokens never appear in
a URL. Evidence: `.ai-context/reconstruction/security-requirements.md:31-37`.

**TA-706 — WS tickets and pairing.** A WS ticket is random, stored only as a
SHA-256 hash, removed on first claim, TTL-bounded. A pairing code is valid
`PAIRING_TTL_SECONDS = 300`. The rebuild MUST keep both single-use/bounded.
Evidence: `.ai-context/reconstruction/security-requirements.md:39-50`.

**TA-707 — Subsonic credentials.** A Subsonic **app password** distinct from the
account password (the account password is explicitly rejected here); failed
sign-ins limited to 20 per 300 s per address; conflicting auth modes rejected.
Evidence: `.ai-context/reconstruction/security-requirements.md:52-59`,
`.ai-context/reconstruction/authorization-model.md:126-137`.

**TA-708 — Route-coverage test.** A test MUST assert **every registered route
appears in the table**, reproducing the observed guarantee that a new endpoint
cannot be left open by accident. Evidence:
`.ai-context/reconstruction/security-requirements.md:68-73`.

**TA-709 — Library-only guard.** A server mode that restricts what *remote*
callers may do; a guard runs on every API router and either allows or raises `409`
for a remote route when library-only is enabled, with local routes exempt.
Evidence: `.ai-context/reconstruction/authorization-model.md:165-170`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:139-146`.

**TA-710 — Auth-disabled mode.** `DOWNTIFY_DISABLE_AUTH` turns accounts off: every
request without a device token acts as **the first admin**, and a clear warning is
logged at startup. Disabling local login without an OIDC provider fails startup.
The rebuild MUST keep this a deliberate, warned posture, never a silent default.
Evidence: `.ai-context/reconstruction/security-requirements.md:118-124`,
`.ai-context/reconstruction/authorization-model.md:172-179`.

### Parity risks to resolve explicitly (ta-711…ta-717)

These are the places where a clean rewrite can silently change behaviour. Each
MUST be resolved by an explicit, documented decision before shipping.

**TA-711 — Parity risk 1: tag frames.** `lofty` and mutagen differ in frame
names/containers. The observed contract writes ISRC into `TSRC`/`ISRC`/`©lyr`
variants across formats and writes **no** MusicBrainz IDs. The rebuild MUST verify
byte-level tag output against these rules. Evidence:
`.ai-context/reconstruction/integration-contracts.md:96-106`.

**TA-712 — Parity risk 2: loudness / ReplayGain.** The Python path measures via
`ffmpeg`; the Rust path (via `ebur128`) MUST produce equivalent values. Evidence:
`.ai-context/reconstruction/integration-contracts.md:104-106`.

**TA-713 — Parity risk 3: cookie attributes.** `SameSite`/`Secure` were **not
confirmed** in the original. The rebuild MUST make an explicit, documented choice
rather than inherit an unknown. Evidence:
`.ai-context/reconstruction/security-requirements.md:152-158`.

**TA-714 — Parity risk 4: Subsonic error semantics.** HTTP 200 + in-body status
(`DEV-02`); easy to "fix" into real HTTP codes and break clients. The rebuild MUST
keep two error conventions and guard `/rest/` inside the handler. Evidence:
`.ai-context/reconstruction/known-deviations.md:21-32`.

**TA-715 — Parity risk 5: signed-URL input order.** Any change to what is signed
invalidates every existing signature; the rebuild MUST keep `method + path +
sorted query`. Evidence: `.ai-context/reconstruction/security-requirements.md:31-37`.

**TA-716 — Parity risk 6: subprocess behaviour.** yt-dlp/ffmpeg/Deno version
pinning, the anti-bot player-client ordering and the self-repair / quiet-restart
path MUST be reproduced, not simplified. Evidence:
`.ai-context/reconstruction/operational-requirements.md:119-123`,
`.ai-context/reconstruction/target-architecture.md:140-142` (pre-expansion §6.6).

**TA-717 — Parity risk 7: concurrency model.** The Python server is a single event
loop; `tokio` is multi-threaded by default. Shared mutable state (counters,
caches, traffic) held as plain attributes in Python becomes
`Mutex`/`RwLock`/`DashMap` — the rebuild MUST review each for **equivalent, not
stronger or weaker, guarantees**. Evidence:
`.ai-context/reconstruction/target-architecture.md:143-146` (pre-expansion §6.7),
`.ai-context/reconstruction/operational-requirements.md:62-66`.

### The must-not-change list (ta-720)

**TA-720.** The rebuild MUST NOT change (restatement of TA-110…TA-114; the contract
documents are authoritative):

- **Deployment topology:** one container, `/downloads` + `/data` volumes,
  `EXPOSE 8000`, the `/api/health` probe, the env surface.
- **Wire contracts and error conventions:** native HTTP-status vs Subsonic
  in-body status.
- **Security controls:** the ranked scope model, default-deny, the KDF, hash-only
  secret storage, constant-time comparison, wildcard CORS **without** credentials,
  fail-closed destructive ops.
- **Startup idempotence/resumability** and the fail-closed destructive-op
  behaviour.
- **`DATA-*` invariants.**

Evidence: `.ai-context/reconstruction/target-architecture.md:148-154` (pre-expansion §7),
`.ai-context/reconstruction/security-requirements.md:9-165`.

## Compatibility & deviations

- This sub-document preserves the pre-expansion §5, §6 and §7 content and adds the
  precise denial semantics from `api-contracts/01`.
- The auth model **always requires sign-in** (the old `DOWNTIFY_REQUIRE_SIGN_IN`
  is ignored with a warning); the rebuild MUST NOT reintroduce an optional-sign-in
  switch (`DEV-01`). Evidence:
  `.ai-context/reconstruction/known-deviations.md:10-19`.

## Open questions

- **Q-7101.** What is the exact same-site/CSRF mechanism for cookie-authenticated
  writes? A same-site check is referenced but not fully traced; the rebuild MUST
  choose and document one. *unknown*. Evidence:
  `.ai-context/reconstruction/security-requirements.md:152-153`.
- **Q-7102.** Which cookie `SameSite`/`Secure` combination to adopt (TA-713)? The
  original left it unconfirmed, so the rebuild makes a documented choice.
- **Q-7103.** Are `library_only` route classifications exhaustive? The guard runs
  on every API router, but whether a route can be misclassified was not
  exhaustively verified. *unknown*. Evidence:
  `.ai-context/reconstruction/authorization-model.md:193-199`.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 108-154 |
| `.ai-context/reconstruction/authorization-model.md` | 25-77, 92-109, 126-137, 165-199 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 86-146 |
| `.ai-context/reconstruction/security-requirements.md` | 9-165 |
| `.ai-context/reconstruction/known-deviations.md` | 10-32 |
| `.ai-context/reconstruction/integration-contracts.md` | 96-106 |
| `.ai-context/reconstruction/operational-requirements.md` | 62-66, 119-123 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
