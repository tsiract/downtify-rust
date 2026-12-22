# Authorization — Identities and Credentials

> **Purpose.** This document tells an independent rebuild team *who* can be a
> caller and *how each caller proves it*. It enumerates every identity the
> backend recognises, the exact credential each one presents, how that credential
> is stored (hashes only, never values), and how long it lives. No source code is
> reproduced and no secret values appear — only secret **names** and their storage
> locations. Companion documents: `02-roles-and-scope-model.md` (what each identity
> may do), `03-route-authorization-table.md` (which routes need which scope).

Stable ids here: `SEC-AUTH-04`, `-05`, `-06`, `-07`, `-09` (mechanics) plus sub-ids
`SEC-AUTH-04a/b`, `-05a/b/c`, `-06a`, `-07a`, `-09a`. All `SEC-AUTH-*` ids are
registered in `../authorization-model.md`.

## Scope

In scope: human/browser sessions, paired-device tokens, signed URLs, WebSocket
tickets, Subsonic app passwords (identity aspect only — see
`05-subsonic-authorization.md`), and OIDC identities. Out of scope: the route
policy that consumes these identities (see `03-route-authorization-table.md`) and
authorization decisions beyond identifying the caller.

## Identity and credential registry

Each row is one caller class, the credential it carries, the scope it resolves to,
and the carrying mechanism.

| Identity | Credential | Resolves to | Carrier | Evidence |
| --- | --- | --- | --- | --- |
| Anonymous caller | none | `public` | — | `downtify/auth/core.py:84,1455-1457` |
| Paired device (first-party app) | `Authorization: Bearer dtfy_<id>_<secret>` | `client` | HTTP header | `downtify/auth/core.py:16-23,124-127,1337-1352` |
| Signed URL (e.g. Cast receiver) | `exp`, `kid`, `sig` query params | `client` | URL query | `downtify/auth/core.py:25-29,939-984` |
| WebSocket client | single-use `?ticket=` (to WS `/api/ws`) | inherits the ticket's principal | WS query | `downtify/auth/core.py:116,310-333,1515-1525` |
| Signed-in browser (normal user) | `downtify_session` cookie | `user` | HttpOnly cookie | `downtify/auth/core.py:8-12,103,1355-1370` |
| Signed-in browser (admin) | `downtify_session` cookie | `admin` | HttpOnly cookie | `downtify/auth/core.py:89-90,1355-1370` |
| OIDC identity | OIDC auth-code + PKCE → a session cookie | `user` or `admin` (by group) | cookie after redirect | `downtify/auth/oidc.py:1,27-70`; `downtify/web/routes/auth.py:52-53,368-376` |
| Subsonic / OpenSubsonic app | Subsonic app password (`apiKey`, `u`+`p`, or `u`+`t`+`s`) | `client` | request params | `downtify/web/routes/subsonic.py:274-331` |
| AI assistant (MCP client) | per-start helper key (checked by the route, not the middleware) | `public` route, key-gated | header/body | `downtify/auth/core.py:1014-1016` |
| Spotify companion extension | paired-app key / agent ticket | `client` / `public` (agent link) | header / URL | `downtify/auth/core.py:1185-1194` |
| Aurral plugin | Aurral key (made by an admin) | `client` | header | `downtify/auth/core.py:1174-1180` |

The middleware recognises exactly two credentials by itself — a device bearer
token or a session cookie (plus signed URLs and WS tickets as fallbacks). Every
other row above is a *route-level* check. Evidence:
`downtify/auth/core.py:1298-1334,1493-1526`.

## Credential formats and storage (names only)

A rebuild MUST store no credential value that can be replayed if the auth database
leaks; random long credentials are stored as hashes and every secret comparison is
constant-time. Evidence: `downtify/auth/core.py:31-35`, `downtify/auth/users.py:23-24`.

| Credential | Format (name/geometry only) | Stored as | Store | Evidence |
| --- | --- | --- | --- | --- |
| Web session token | `secrets.token_urlsafe(32)` (random) | SHA-256 (`auth_sessions.id_hash`) | `downtify_auth.db` | `downtify/auth/core.py:585-606` |
| Device token | `dtfy_<device id>_<secret>`; id = 12 chars from a no-look-alike alphabet; secret random 32–64 base64url | SHA-256 of secret (`auth_devices.token_hash`) | `downtify_auth.db` | `downtify/auth/core.py:124-127,698-729` |
| Pairing code | Crockford base32, 8 chars shown `XXXX-XXXX` (no I/L/O/U) | SHA-256 of the normalised code, in memory only | RAM (`PairingStore`) | `downtify/auth/core.py:130-134,184-203,232-272` |
| Signed-URL signature | `sig` = base64url HMAC-SHA256 over `method\npath\nsorted-params` | not stored (recomputed) | signing key file | `downtify/auth/core.py:926-937,939-957` |
| WebSocket ticket | `secrets.token_urlsafe(24)` | SHA-256, in memory only | RAM (`TicketStore`) | `downtify/auth/core.py:310-333` |
| Subsonic app password | 24 chars, no look-alike letters | SHA-256 **and** a sealed box (HMAC keystream + tag) | `downtify_auth.db` + key file | `downtify/subsonic/credentials.py:37-44,142-164` |
| URL-signing key | random 32 bytes | raw bytes, mode `0o600` | `<data>/.auth_secret` | `downtify/auth/core.py:890-924` |
| Subsonic sealing key | random 32 bytes | raw bytes, mode `0o600` | `<data>/.subsonic_secret` | `downtify/subsonic/credentials.py:70-91` |
| Account password | user-chosen, 8–256 chars | scrypt (`scrypt$N$r$p$salt$hash`) | `downtify_auth.db` (`users.password_hash`) | `downtify/auth/users.py:46-52,87-102` |

**Obligation (MUST):** the signing key and the Subsonic sealing key MUST live
outside `settings.json` (which `GET /api/settings` returns). See `SEC-11` in
`../security-requirements.md`. Evidence: `downtify/auth/core.py:31-35`.

## SEC-AUTH-04 — Browser session

`POST /api/auth/login` with a username and password sets an HttpOnly cookie
`downtify_session` (`SESSION_COOKIE`). The session is stored in `downtify_auth.db`
(`auth_sessions`), keyed by `sha256(token)`, joined to the owning user. It is valid
30 days after last use (`SESSION_TTL`), with expiry pushed back at most hourly
(`SESSION_TOUCH_INTERVAL`), and every comparison is constant-time. Evidence:
`downtify/auth/core.py:8-12,103-107,585-650`.

### SEC-AUTH-04a — Cookie attributes

The session cookie is set with `httponly=True`, `samesite='lax'`, `path='/'`, a
`max_age` equal to the 30-day TTL, and `secure` when the request is HTTPS. It is
deleted on sign-out. Evidence: `downtify/web/routes/auth.py:114-123,529-531`.
**Obligation (MUST):** the session cookie MUST NOT be readable from script
(`HttpOnly`). The `SameSite`/`Secure` attributes observed are `lax` and
conditionally `secure`.

### SEC-AUTH-04b — Sign-in cache and trust window

A checked session (or device token) is trusted without a database re-read for
`SIGN_IN_CACHE_SECONDS = 30`. Signing out, revoking, or any account change clears
the cache immediately (a generation counter prevents a stale in-flight lookup from
re-populating it). A completed lookup runs on a worker thread so a slow database
never stalls the event loop. Evidence: `downtify/auth/core.py:108-113,431-482,
1314-1334`.

## SEC-AUTH-05 — Paired devices and device tokens

Settings > Apps shows a short **pairing code** (and a QR carrying it); an app sends
it to `POST /api/auth/pair` within `PAIRING_TTL_SECONDS = 300` and receives a
long-lived device token `dtfy_<device id>_<secret>` (Bearer). A device belongs to
the user who paired it. **Only a hash of the secret is stored**; a device can be
revoked at any time (which also voids its signed URLs and closes its WebSocket).
Evidence: `downtify/auth/core.py:13-23,115,124-127,698-729,833-842`.

### SEC-AUTH-05a — Pairing codes

A pairing code is Crockford base32, 8 characters (≈40 bits), displayed
`XXXX-XXXX`, drawn from an alphabet without I, L, O or U. Typed/scanned codes are
normalised (case, dashes, and look-alike letters mapped as Crockford reads them).
Pending pairing sessions are in memory only and are single-use. Evidence:
`downtify/auth/core.py:130-134,184-203,211-272`.

### SEC-AUTH-05b — Device identifiers and token regex

A device id is 12 characters from `abcdefghijkmnpqrstuvwxyz23456789`; the token is
validated against `^dtfy_([a-z2-9]{12})_([A-Za-z0-9_-]{32,64})$`. An unknown
device id still performs the same hash work so timing does not reveal existence.
Evidence: `downtify/auth/core.py:124-127,774-802`.

### SEC-AUTH-05c — Username+password token exchange

An app may instead exchange a username and password at `POST /api/auth/token` and
receive the same kind of device token without visiting the web page. Evidence:
`downtify/auth/core.py:18-20`, `downtify/auth/core.py:1013` (route is `public`).

**Obligation (MUST):** a device token MUST resolve to `client` scope, MUST be
revocable, and a revoked token MUST be rejected (401) even on a route anyone may
use, so an app learns it was unpaired. Evidence:
`downtify/auth/core.py:1400-1410,1467-1469`.

## SEC-AUTH-06 — Signed URLs

Players that cannot send headers use signed URLs: query parameters `exp` (expiry),
`kid` (the device) and `sig` — an **HMAC over the HTTP method, the path and every
other query parameter** — valid until `exp` and only while the device is not
revoked. Only `GET`/`HEAD` are accepted (`HEAD` is checked as the `GET` it stands
for). Default lifetime `SIGNED_URL_DEFAULT_TTL = 3600 s`, maximum
`SIGNED_URL_MAX_TTL = 86400 s`. Long-lived tokens are never placed in a URL.
Evidence: `downtify/auth/core.py:25-29,118-120,939-984`.

### SEC-AUTH-06a — Signing key and rotation

The signing key is 32 random bytes in `<data>/.auth_secret` (mode `0o600`). Rotating
it (e.g. via "sign out everything") voids every URL signed so far. A revoked device
also voids its URLs immediately because verification re-checks that the device is
still active. Evidence: `downtify/auth/core.py:890-924,865-878`.

## SEC-AUTH-07 — WebSocket tickets

A client obtains a single-use, short-lived ticket from `POST /api/auth/ws-ticket`
(`client` scope). `TicketStore` keeps `sha256(ticket) → (expiry, principal)` in
memory; the middleware claims `?ticket=` on a WebSocket scope and removes it on
first use. TTL constant `WS_TICKET_TTL_SECONDS = 60`. If the ticket carries a
device id, the device must still be active. Evidence:
`downtify/auth/core.py:116,310-333,1026,1515-1525`.

### SEC-AUTH-07a — Ticket scope

The ticket route needs `client` scope, so a signed-in browser (user or admin) or a
paired app may request one. Evidence: `downtify/auth/core.py:1026`.

## SEC-AUTH-09 — OIDC identity

OIDC uses the Authorization Code flow **with PKCE**, verified with `joserfc` (JWK
Set + claims registry). Configuration comes from environment variables
`DOWNTIFY_OIDC_ISSUER`, `DOWNTIFY_OIDC_CLIENT_ID`, `DOWNTIFY_OIDC_CLIENT_SECRET`
(plus optional scopes and claim names); the username claim defaults to
`preferred_username`, groups claim to `groups`, and `allowed_groups` /
`admin_groups` map to the role. A successful sign-in provisions or resolves a local
account and then issues an ordinary session. Evidence: `downtify/auth/oidc.py:1,27-70`,
`downtify/auth/users.py:436-512`.

### SEC-AUTH-09a — State cookie and local-login toggle

Sign-in state travels in a dedicated cookie `downtify_oidc_state`
(`_OIDC_STATE_COOKIE`) with TTL `600 s`, `HttpOnly`, `SameSite=Lax`, scoped to
`/api/auth/oidc`. `DOWNTIFY_DISABLE_LOCAL_LOGIN` turns password sign-in off and
requires OIDC to be configured, or startup raises `ValueError`. Evidence:
`downtify/web/routes/auth.py:52-53,368-376`, `downtify/auth/oidc.py:248`,
`downtify/web/app.py:907-917`.

**Obligation (MUST):** an id-token MUST be signature-verified and claim-checked,
and the OIDC `state` MUST round-trip. The issuer+subject pair is the identity key;
usernames are display names and MUST NOT be used to link an existing local account.
Evidence: `downtify/auth/users.py:436-450`.

## Lifetimes summary

| Credential | Lifetime | Evidence |
| --- | --- | --- |
| Web session | 30 days after last use; expiry pushed back ≤ hourly | `downtify/auth/core.py:103-107` |
| Sign-in cache trust | 30 s (`SIGN_IN_CACHE_SECONDS`) | `downtify/auth/core.py:113` |
| Device token | long-lived; until revoked | `downtify/auth/core.py:16-18,833-842` |
| Device last-seen/ip touch | at most once per minute (`DEVICE_TOUCH_INTERVAL`) | `downtify/auth/core.py:109,808-813` |
| Pairing code | 300 s (`PAIRING_TTL_SECONDS`) | `downtify/auth/core.py:115` |
| WebSocket ticket | 60 s (`WS_TICKET_TTL_SECONDS`) | `downtify/auth/core.py:116` |
| Signed URL | default 3600 s; max 86400 s | `downtify/auth/core.py:119-120` |
| OIDC state cookie | 600 s | `downtify/web/routes/auth.py:53` |

## Compatibility and deviations

- Session/device credentials are resolved for **HTTP, static mounts and the
  WebSocket alike** from one middleware; a rebuild MUST apply the same identity
  resolution to all three. Evidence: `downtify/auth/core.py:37-40,1400-1491`.
- Signed URLs are read-only (`GET`/`HEAD`); a rebuild MUST NOT accept them for
  unsafe methods. Evidence: `downtify/auth/core.py:965`.
- `DOWNTIFY_REQUIRE_SIGN_IN` is no longer used (ignored with a warning); sign-in is
  always required except under `DOWNTIFY_DISABLE_AUTH`. Evidence:
  `downtify/web/app.py:598-602`; see `../security-requirements.md` "Security-relevant
  deviations".

## Open questions

- **Q-01** Whether the session cookie carries a `SameSite`/`Secure` value in every
  deployment path was read from `_set_session` only; other cookie writers (if any)
  were not exhaustively searched. Marked `unknown`.
- **Q-02** The AI-assistant helper key format and lifetime (`doctor/ai.py`) were not
  traced — the route is `public` and key-gated, but the key's storage was not read.
  `unknown`.

## Evidence index

- `downtify/auth/core.py` — scopes, constants, `Principal`, `PairingStore`,
  `TicketStore`, `RateLimiter`, `AuthStore`, `UrlSigner`, `AuthMiddleware`.
- `downtify/auth/users.py` — password hashing, accounts, OIDC account provisioning.
- `downtify/auth/oidc.py` — OIDC config and provider.
- `downtify/web/routes/auth.py` — cookie set/clear, OIDC state cookie, pairing and
  device routes.
- `downtify/subsonic/credentials.py` — Subsonic app-password geometry and storage.
- `downtify/web/app.py` — middleware wiring and `DOWNTIFY_DISABLE_AUTH` warning.
- Classification: observed (all rows above read directly from code), except the
  two `unknown` items.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
