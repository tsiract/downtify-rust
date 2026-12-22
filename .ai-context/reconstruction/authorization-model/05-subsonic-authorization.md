# Authorization — Subsonic App Credentials

> **Purpose.** The Subsonic/OpenSubsonic surface does **not** use the web session or
> device-token model. This document defines the separate credential model a rebuild
> must implement: a per-account **Subsonic app password** sent in one of three
> Subsonic ways, its storage, its dedicated rate limit, and why the `/rest` surface
> is left `public` at the middleware. Companion:
> `01-identities-and-credentials.md` (general identities),
> `03-route-authorization-table.md` (why `/rest` is public).

Stable ids here: `SEC-AUTH-08` plus sub-ids `SEC-AUTH-08a/b/c`. All `SEC-AUTH-*`
ids are registered in `../authorization-model.md`.

## Scope

In scope: the Subsonic app-password credential, its three presented forms, its
storage, the sign-in flow, and its rate limit. Out of scope: the full Subsonic
method set and response shapes (`../api-contracts/15-subsonic.md`, `API-31`).

## SEC-AUTH-08 — Subsonic applications

A Subsonic app signs in with the account's username and a **Subsonic app
password** (Settings > Apps > Subsonic) — the account password does **not** work —
via `apiKey`, `u`+`p` (possibly `enc:<hex>`), or `u`+`t`+`s`
(`md5(password+salt)`). Sending `apiKey` together with a username/secret is a
`CONFLICTING_AUTH` error. `getOpenSubsonicExtensions` is the only method answered
without signing in. Failed sign-ins are rate-limited (`RateLimiter(20, 300 s)`).
Errors are Subsonic errors (HTTP `200` + failed status), which is why `/rest/` is
left `public` and the route checks credentials itself. The app sees what its user
sees in the web app; an admin's app password manages no more than a user's.
Evidence: `downtify/web/routes/subsonic.py:13-27,111-116,274-331`.

**Obligation (MUST):** a Subsonic app password MUST be distinct from the account
password, and the account password MUST be rejected for Subsonic sign-in. Evidence:
`downtify/subsonic/credentials.py:4-7`; `SEC-07` in `../security-requirements.md`.

**Obligation (MUST):** the resolved principal for a Subsonic app MUST hold the
`client` scope (kind `subsonic`), never higher. Evidence:
`downtify/web/routes/subsonic.py:263-271`.

### SEC-AUTH-08a — App-password creation, geometry and storage

A signed-in browser creates an app password at `POST /api/auth/subsonic` (`user`
scope: any signed-in browser, for its own account). The password is random —
`PASSWORD_LENGTH = 24` characters from a no-look-alike alphabet (≈143 bits) — and is
**shown once, never handed out again**. Creating one also creates a paired device of
platform `Subsonic` (`PLATFORM = 'Subsonic'`, stored in `auth_devices`), so it is
listed and revoked with the other apps under Paired apps, signing an account out
everywhere revokes it, and its last use shows there. Evidence:
`downtify/subsonic/credentials.py:36-44,142-164`,
`downtify/web/routes/auth.py:611-640`.

Storage is `subsonic_passwords` in `downtify_auth.db`: `device_id` (PK), `user_id`,
`secret_hash` (SHA-256, `UNIQUE`, for `p` and `apiKey`), `secret_box` (the password
sealed for the md5 challenge), `created_at`, plus an index on `user_id`. The sealing
is an HMAC-SHA256 keystream plus an HMAC tag (standard library only), with the key
kept in `<data>/.subsonic_secret` (32 bytes, mode `0o600`). The database alone does
not give the passwords away. Evidence: `downtify/subsonic/credentials.py:16-21,
70-132`, `downtify/auth/core.py:555-569`.

**Obligation (MUST):** the sealing key MUST live outside `settings.json`; only
hashes/sealed boxes MUST be stored. Evidence: `downtify/subsonic/credentials.py:16-21`;
`SEC-11` in `../security-requirements.md`.

### SEC-AUTH-08b — The three sign-in modes

Sign-in parameters: `apiKey` (OpenSubsonic; matched against `secret_hash`),
`u`+`p` (`p` plain or `enc:<hex>`; the hex is decoded then matched),
`u`+`t`+`s` (`t = md5(password + s)`; the salt `s` and the sealed password are used
to recompute and compare). `t`/`s` take precedence over `p` when present: `t` or `s`
present → token mode, else `p` present → password mode, else `missing('p')`. A
correct sign-in resets the rate limiter for the address; a wrong one records a
failure. Evidence: `downtify/web/routes/subsonic.py:274-331`,
`downtify/subsonic/credentials.py:59-67,213-298`.

**Obligation (MUST):** sending more than one credential form MUST be rejected with a
`CONFLICTING_AUTH` error, not silently accepted. Evidence:
`downtify/web/routes/subsonic.py:285-289`.

### SEC-AUTH-08c — Dedicated rate limit and public methods

Failed Subsonic sign-ins are limited to 20 per 300 s per client address
(`RateLimiter(limit=20, window=300.0)`), mirroring the web sign-in strategy; the
address uses the same trusted-proxy resolution as the rest of the app. Exactly one
method, `getOpenSubsonicExtensions`, is answered **without** signing in
(`_PUBLIC_METHODS`), as an `anonymous public` principal. Method names accept an
optional `.view` suffix and both `GET` and form `POST` (OpenSubsonic `formPost`).
Evidence: `downtify/web/routes/subsonic.py:111-120,116,334-359`.

**Obligation (MUST):** brute-forcing an app password MUST be throttled per address,
and only the advertised public method(s) MUST answer without credentials. Evidence:
`downtify/web/routes/subsonic.py:116,119-120,296-330`; `SEC-07`/`SEC-08` in
`../security-requirements.md`.

## Auth-disabled interaction

Under `DOWNTIFY_DISABLE_AUTH`, a Subsonic request with **no** `apiKey` and no `u`
becomes the open principal (the oldest admin), and a failed sign-in also falls back
to the open principal. Evidence: `downtify/web/routes/subsonic.py:290-293,320-323`.

## Compatibility and deviations

- `/rest/<method>(.view)?` is `public` at the auth middleware **by design**; the
  route checks Subsonic credentials itself and returns Subsonic errors
  (HTTP `200` + `status="failed"`). A rebuild MUST preserve this. Evidence:
  `downtify/auth/core.py:1017-1020`, `downtify/web/routes/subsonic.py:23-26`.
- The Subsonic API can be turned off server-wide; when off, sign-in raises
  `NOT_AUTHORIZED` ("turned off on this server"). Evidence:
  `downtify/web/routes/subsonic.py:348-352`.
- The app's view matches its user's web view (hidden items excluded; with per-user
  libraries, its own songs). See `04-per-user-isolation-and-quotas.md`. Evidence:
  `downtify/web/routes/subsonic.py:18-21`.

## Open questions

- **Q-01** The complete Subsonic credential edge cases (e.g. `enc:` malformed input,
  very long inputs) were read from `decode_password` and the `_MAX_INPUT` bound; a
  few method-level parameter edge cases remain `unknown` (see
  `../api-contracts/15-subsonic.md`, `API-31`).
- **Q-02** Whether the rate-limit window is shared with web sign-in was not
  confirmed; the Subsonic limiter is a distinct instance. `unknown`.

## Evidence index

- `downtify/subsonic/credentials.py` — geometry, sealing, three check modes.
- `downtify/web/routes/subsonic.py` — sign-in flow, public method, rate limit.
- `downtify/web/routes/auth.py` — app-password creation route.
- `downtify/auth/core.py:555-569` — `subsonic_passwords` schema; `/rest` rule.
- `../api-contracts/15-subsonic.md` — full Subsonic surface (`API-31`).
- `../security-requirements.md` `SEC-07`, `SEC-08` — Subsonic/web sign-in limits.
- Classification: observed, except the `unknown` items.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
