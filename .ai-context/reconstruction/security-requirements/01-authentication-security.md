# Authentication Security

> **Purpose.** What a rebuild must guarantee when a caller proves *who* it is:
> a memory-hard password KDF, hashed-only storage of random long credentials, a
> constant-time comparison for every secret, signed URLs that bind method/path/
> query, single-use short-lived WebSocket tickets, a bounded pairing window, and
> brute-force throttling on sign-in. A companion file
> (`../authorization-model/01-identities-and-credentials.md`) covers *which*
> credentials exist and *what* each identity may do; this file covers how the
> credential is protected once presented.
>
> **Capability layer:** the guarantees are identity-proof mechanics and are
> vendor-neutral. **Technology record:** the concrete primitives (scrypt,
> SHA-256, HMAC-SHA256, `hmac.compare_digest`, `secrets`), the parameter values,
> the lifetimes, and the storage locations.
>
> Evidence: `downtify/auth/users.py`, `downtify/auth/core.py`,
> `downtify/auth/oidc.py`, `downtify/web/routes/auth.py`,
> `downtify/web/routes/subsonic.py`, `downtify/subsonic/credentials.py`.

## Scope

In scope: password hashing, session/device token generation and storage, WebSocket
tickets, signed URLs, pairing codes, sign-in throttling, and OIDC verification.
Out of scope: cookie/header transport attributes (see
`02-transport-headers-and-cors.md`), where secrets are kept and how they stay out
of config/exports (see `03-secrets-and-configuration.md`), and the ranked
authorization decisions (`../authorization-model.md`).

## Records in this file

| Sub-id | Record | Class |
| --- | --- | --- |
| `SEC-01a` | Passwords hashed with scrypt at OWASP-minimum parameters, per-user salt | observed |
| `SEC-01b` | Minimum/maximum accepted password length enforced | observed |
| `SEC-02a` | Random long credentials stored as SHA-256 hashes, never in clear | observed |
| `SEC-02b` | Every secret comparison is constant-time | observed |
| `SEC-02c` | Unknown-user/unknown-device paths do equal work (timing equalisation) | observed |
| `SEC-04a` | Signed URL `sig` = HMAC over method + path + every other query parameter | observed |
| `SEC-04b` | Signed URLs are read-only (GET/HEAD), expiry-bounded, device-bound; long-lived tokens never in a URL | observed |
| `SEC-05a` | WebSocket ticket is random, stored only as a hash, single-use | observed |
| `SEC-05b` | WebSocket ticket lifetime is bounded (60 s) | observed |
| `SEC-06` | Pairing code is short-lived (300 s), only its hash stored, single-use | observed |
| `SEC-07` | Subsonic app password is distinct from the account password; Subsonic sign-in rate-limited | observed |
| `SEC-08` | Web sign-in and pairing are rate-limited per client address | observed |
| `SEC-13` | OIDC id-tokens are signature-verified (JWK Set) and claim-checked; PKCE + state cookie | observed |

`SEC-01`, `SEC-02`, `SEC-04`, `SEC-05`, `SEC-06`, `SEC-07`, `SEC-08`, `SEC-13` are
preserved unchanged from the single-file version; the `*a/*b/*c` sub-ids are new
and additive. A rebuild MUST satisfy each; the sub-ids are for traceability only.

## Body

### Password hashing (`SEC-01`)

Passwords are hashed with **scrypt** at `N = 2**15`, `r = 8`, `p = 1`
(≈32 MiB, ~50–100 ms — the OWASP minimum), with a fresh 16-byte per-user salt, and
stored as a self-describing string carrying the scheme and parameters so a future
parameter change stays verifiable. The shortest accepted password is 8 characters;
the longest is 256. Evidence: `downtify/auth/users.py:46-53,87-102,145-151`.

**Rebuild obligation.** No plaintext password is ever stored; hashing is
per-user-salted and memory-hard. *Class: observed.*

### Random credentials hashed and compared constant-time (`SEC-02`)

Session ids, device secrets, WebSocket tickets and pairing codes are random and
long, so they are stored as **SHA-256** hashes rather than re-run through scrypt;
a database leak of the auth store therefore yields no usable credential.
**Every comparison of a secret** uses a constant-time comparison
(`hmac.compare_digest`) — password verification, device-token verification,
signed-URL signature check, and pairing-code claim. When a credential names a
record that does not exist (unknown user, unknown device), the code performs the
same hashing/comparison work anyway so the response time does not disclose
existence (a dummy password hash is compared for an unknown username; the hash of
the empty string is compared for an unknown device). Evidence:
`downtify/auth/users.py:105-126,214-220,376-391`,
`downtify/auth/core.py:34-35,173-174,799-803,980,267`.

**Rebuild obligation.** No secret is stored in clear; no comparison may
short-circuit on mismatch; unknown-credential paths MUST take comparable time.
*Class: observed.*

| Credential | Randomised as | Stored as | Evidence |
| --- | --- | --- | --- |
| Web session id | `secrets.token_urlsafe(32)` | SHA-256 (`auth_sessions.id_hash`) | `downtify/auth/core.py:585-606` |
| Device secret | random 32–64 base64url, id = 12 chars from a no-look-alike alphabet | SHA-256 (`auth_devices.token_hash`) | `downtify/auth/core.py:124-127,698-729` |
| WebSocket ticket | `secrets.token_urlsafe(24)` | SHA-256, in memory only | `downtify/auth/core.py:310-333` |
| Pairing code | Crockford base32, 8 chars (`XXXX-XXXX`, no I/L/O/U, ≈40 bits) | SHA-256, in memory only | `downtify/auth/core.py:129-134,184-203,232-272` |
| Subsonic app password | 24 chars, no look-alike letters (≈143 bits) | SHA-256 **and** a sealed box; key in `.subsonic_secret` | `downtify/subsonic/credentials.py:36-44,16-20` |

### Signed URLs (`SEC-04`)

A signed URL carries `exp`, `kid` (the device) and `sig` query parameters. `sig`
is an **HMAC-SHA256** over a canonical string of the HTTP method, the path and
every other query parameter (sorted); it is valid until `exp` (default 3600 s,
maximum 24 h) and only while the `kid` device is not revoked. Verification
accepts only read methods (`GET`/`HEAD`; a `HEAD` is checked as the `GET` it
stands for). Long-lived device tokens are never placed in a URL. Evidence:
`downtify/auth/core.py:25-29,118-120,890-984`.

**Rebuild obligation.** A signature MUST NOT be replayable against a different
path, method, or parameter set; expiry MUST be enforced; revoking a device MUST
void its outstanding URLs; a long-lived token MUST NOT appear in a URL. *Class:
observed.*

### Single-use tickets and bounded pairing (`SEC-05`, `SEC-06`)

A WebSocket ticket is random, stored only as a hash, and **removed on first
claim** (single-use); its life is bounded at 60 s. A pairing code shown in
Settings > Apps is valid 300 s, only its hash is stored, it is claimed atomically
and single-use, and pending sessions do not survive a restart (acceptable for a
five-minute window). Evidence: `downtify/auth/core.py:114-117,310-333,211-272`.

**Rebuild obligation.** A WS ticket and a pairing code MUST NOT be reusable or
guessable, and each MUST be time-bounded. *Class: observed.*

### Throttling (SEC-07, SEC-08)

- **Web sign-in** (`POST /api/auth/login`) and **pairing** (`POST /api/auth/pair`)
  are rate-limited **per client address** with an in-memory sliding-window
  counter (default 10 failures / 300 s). A failed sign-in records an activity
  entry and a warning log; a success resets the counter. Evidence:
  `downtify/auth/core.py:339-372`, `downtify/services/state.py:394-395`,
  `downtify/web/routes/auth.py:460-486,687-701,734-760`.
- **Subsonic** sign-in uses a distinct **app password** (never the account
  password — the account password is a scrypt hash that cannot answer the md5
  challenge, and it would leak into app URLs/logs); failed Subsonic sign-ins are
  limited to **20 per 300 s** per address, mirroring the web strategy. Conflicting
  auth modes (an `apiKey` together with a username/secret) are rejected. Evidence:
  `downtify/web/routes/subsonic.py:13-27,119-120,285-331`,
  `downtify/subsonic/credentials.py:1-21`.

**Rebuild obligation.** Online password/subsonic guessing MUST be throttled per
address; a Subsonic app password MUST NOT equal the account password. *Class:
observed.*

### OIDC is verified, not trusted (`SEC-13`)

OIDC uses Authorization Code + **PKCE** (`code_challenge_method=S256`), verifies
the id-token with a JWK Set and a claims registry (`joserfc`), and carries state
in a dedicated `downtify_oidc_state` cookie (`SameSite=Lax`, `Secure` when the
request is HTTPS, 600 s). The identity key is `(issuer, subject)`; usernames are
display names only and never link to an existing local account; the role follows
the configured group mapping on each login. Evidence:
`downtify/auth/oidc.py:1,17-20,39-70,139-175,347`,
`downtify/web/routes/auth.py:52-53,368-376,380-443`,
`downtify/auth/users.py:436-512`.

**Rebuild obligation.** An id-token MUST be signature-verified and
claim-checked; PKCE and the state round-trip MUST be enforced; an external
identity MUST be keyed on issuer+subject, never on a username. *Class: observed.*

## Compatibility & deviations

- The scrypt parameter set (`N=2**15, r=8, p=1`, `maxmem=64 MiB`) and the
  `scrypt$N$r$p$salt$hash` stored form are load-bearing: an existing
  `downtify_auth.db` must keep verifying. Evidence:
  `downtify/auth/users.py:87-126`.
- Subsonic deliberately differs from HTTP: a request that leaves `/rest/` is
  `public` in the route table and the route itself checks Subsonic credentials and
  answers HTTP `200` with a failed status document. A rebuild MUST keep this.
  Evidence: `downtify/web/routes/subsonic.py:13-27`.
- `DOWNTIFY_REQUIRE_SIGN_IN` is accepted but ignored with a warning (sign-in is
  always required). Evidence: `downtify/web/app.py:598-602`; see
  `../known-deviations.md`.

## Open questions

- **Q-01** — Exact Subsonic method-level authorization mapping (what an admin's
  app password can do beyond a user's) is summarised as "no more than a user's"
  but not exhaustively enumerated here. Class: unknown. Evidence:
  `downtify/web/routes/subsonic.py:13-27`; see `../authorization-model/`.
- **Q-02** — The rate-limiter `pair_limiter` limit/window are the `RateLimiter`
  defaults (10 / 300 s); whether any deployment override exists is untraced.
  Class: inferred. Evidence: `downtify/services/state.py:394-395`,
  `downtify/auth/core.py:342`.
- **Q-03** — Whether signed-URL generation is additionally scope-gated per route
  (beyond the route's own `client` scope) was not traced for every stream route.
  Class: unknown. Evidence: `downtify/auth/core.py:939-957`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/auth/users.py:46-53` | `MIN_PASSWORD_LENGTH`, scrypt parameters |
| `downtify/auth/users.py:87-126` | `hash_password` / `verify_password`, constant-time compare |
| `downtify/auth/users.py:145-151` | password length rule |
| `downtify/auth/users.py:214-220,376-391` | dummy-hash timing equalisation |
| `downtify/auth/core.py:114-120` | TTLs (pairing, WS ticket, signed URL) |
| `downtify/auth/core.py:124-134` | token format, device alphabet, pairing alphabet |
| `downtify/auth/core.py:184-272` | pairing code creation / claim (single-use) |
| `downtify/auth/core.py:310-333` | ticket store (hashed, single-use) |
| `downtify/auth/core.py:339-372` | `RateLimiter` (sliding window) |
| `downtify/auth/core.py:585-606,698-729` | session/device token storage (hashes) |
| `downtify/auth/core.py:774-822,926-984` | device verify + signed URL sign/verify |
| `downtify/auth/oidc.py:1,17-20,139-175` | PKCE + JWKS + claims registry |
| `downtify/web/routes/auth.py:114-123,445-507,687-760` | session cookie set, login/pair throttling |
| `downtify/web/routes/subsonic.py:119-120,285-331` | Subsonic app-password sign-in + limit |
| `downtify/subsonic/credentials.py:16-44` | app-password storage (hash + sealed box) |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
