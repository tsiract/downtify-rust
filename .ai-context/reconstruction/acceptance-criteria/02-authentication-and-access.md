# Acceptance Criteria — 02 · Authentication and access

> **Purpose.** This band states the observable acceptance for **who may do what** in
> a rebuilt Downtify: signing in and sessions, first-run defaults, OIDC, pairing a
> device, WebSocket tickets, the ranked scope ladder with its default-deny fallback,
> the "every registered route is classified" invariant, per-user storage quotas,
> Subsonic app credentials, and the traffic counters quotas are measured from. A
> rebuild that gets these wrong is either unusable or insecure, so each scenario
> names the exact status code, header or user-visible outcome. Scenarios are
> source-free; the mechanics are cited as evidence, never restated as code.

## Scope

**Covers**

- Credential and session mechanics (`API-02`), their denial semantics (`FAIL-301`…
  `FAIL-311`), and the security mechanics (`SEC-AUTH-01`…`SEC-AUTH-12`).
- The default-deny route model and its mandatory proof (`SEC-AUTH-02`,
  `RG-VER-09`), per-user isolation and quotas (`SEC-AUTH-10`/`-11`), and the Subsonic
  credential model (`SEC-AUTH-08`).
- The two mandated hard-parity scenarios that live here: the every-route-classified
  invariant (`AC-209`) and the `507` quota refusal (`AC-210`).

**Does not cover**

- The Subsonic **error-document** convention (HTTP `200` + `status=failed`) — that is
  `AC-501`; here only the credential acceptance is asserted.
- Streaming/transcode outcomes (band `AC-4xx`).

**Band.** This file owns `AC-201`–`AC-216`.

## Scenarios

### AC-201 — A valid sign-in issues a session cookie

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `API-02-08`, `SEC-AUTH-04`
**GIVEN** a user `admin` with the stored password and a `POST` of the sign-in request
with correct credentials
**WHEN** the server authenticates them
**THEN** it answers `200` and sets the session cookie `downtify_session` (`HttpOnly`,
`SameSite=Lax`, `Secure` when served over HTTPS, `path=/`) whose lifetime is a
sliding 30 days and is touched at most hourly.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/02-authentication-and-sessions.md`

### AC-202 — Wrong sign-in credentials answer `401`; throttling answers `429`

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `FAIL-305`, `API-02-08`
**GIVEN** a sign-in attempt
**WHEN** the credentials are wrong **THEN** the server answers `401`;
**AND WHEN** failed attempts exceed the shared limiter on sign-in and token exchange
**THEN** it answers `429` with a `Retry-After` header.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:60-64`

### AC-203 — First-run default credentials are `admin`/`downtify`

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `RULE-30`, `DEV-08`
**GIVEN** a fresh install with no users
**WHEN** an operator accesses the server
**THEN** signing in as `admin` with password `downtify` succeeds, with a
change-password nudge. (The exact enforcement — hard block vs. nudge — is `unknown`;
see `DEV-08`.)

**Source:** Evidence: `.ai-context/reconstruction/known-deviations.md:87-93`, `.ai-context/reconstruction/functional-capabilities.md:163`

### AC-204 — OIDC sign-in uses PKCE; disabling local login without a provider fails startup

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `FAIL-308`, `FAIL-309`, `SEC-AUTH-01`
**GIVEN** an OIDC provider is configured
**WHEN** a user starts the authorization-code flow **THEN** the server uses PKCE
(S256) and completes sign-in or, on provider failure, answers the documented
`404`/`503`/`303` outcomes;
**AND GIVEN** local login is disabled with no OIDC provider configured
**WHEN** the server starts **THEN** startup fails with a `ValueError` (it does not
silently become open).

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:74-83`

### AC-205 — Pairing a device issues a token, and a bad code is `401`

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `API-02-19`, `FAIL-307`
**GIVEN** a pairing code generated in Settings → Apps
**WHEN** a client claims it (`POST /api/auth/pair`)
**THEN** the server issues a device token `dtfy_<id>_<secret>` usable as
`Authorization: Bearer`, and pushes a `device_paired` event to the browser;
**AND WHEN** the code is wrong or past its 300 s single-use lifetime **THEN** it
answers `401` with reason `Wrong or expired pairing code`.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:70-73`

### AC-206 — A revoked device token is `401` even on a public route

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `FAIL-302`, `RG-VER-09`
**GIVEN** a device token that has been revoked
**WHEN** it is presented at a route whose required scope is `public`
**THEN** the server answers `401` — the presence of a **revoked** principal is itself
a denial, not a downgrade to anonymous.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:51-52`

### AC-207 — A WebSocket ticket is single-use and time-bounded

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `API-02-21`, `FAIL-306`
**GIVEN** a signed-in client that requests a WebSocket ticket
**WHEN** it presents the ticket to open `/api/ws`
**THEN** the ticket is accepted once and expires after 60 s; a reused or expired
ticket is refused, and minting a ticket without being signed in answers `401` with
reason `Sign in required`.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:66-69`

### AC-208 — Denial semantics: `401` with a challenge, `403` below scope

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `FAIL-301`, `SEC-AUTH-02c`
**GIVEN** a request whose principal is missing/expired
**WHEN** the guard denies it **THEN** it answers `401` with
`WWW-Authenticate: Bearer realm="Downtify"`;
**AND GIVEN** a present principal whose held scope is below the needed scope
**WHEN** the guard denies it **THEN** it answers `403`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:128`, `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:46-49`

### AC-209 — Every registered route is classified (default-deny proof) — HARD PARITY

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `SEC-AUTH-02a`/`-02b`/`-02c`, `RULE-*` (unlisted-route rule), `RG-VER-09`,
`RG-VER-03`
**GIVEN** the running application with every route registered across every router
including the Subsonic router
**WHEN** the acceptance test enumerates every registered route and checks each against
the ordered `(methods, path-regex) → scope` table
**THEN** **every** registered route appears in the table; a route not listed falls to
the `admin` default; and adding a route that is absent from the table makes the test
fail loudly (the existing test's hint text names the module where the table lives, so
a new route must be added there). A companion assertion that `POST /api/<new>` needs
`admin` confirms the default.

*Technology record.* Enforcement applies to HTTP, static file serving and WebSocket
(the WebSocket is classified as `GET`); a cookie-bearing principal on an unsafe method
cross-site is `403`. The proof is an executable test, not a code review.

**Source:** Evidence: `.ai-context/reconstruction/authorization-model/03-route-authorization-table.md:219-236`, `.ai-context/reconstruction/authorization-model/03-route-authorization-table.md:29-67`; confirming test name only: `tests/test_auth.py` (route-classification tests)

### AC-210 — A per-user storage quota blocks a write with HTTP `507` — HARD PARITY

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `SEC-AUTH-11a`, `FAIL-310`, `RULE-32`, `API-05-01`
**GIVEN** a non-admin user whose effective storage quota is a finite limit and who is
at or over it (admins are never limited; unlimited is `-1`)
**WHEN** the user starts a download that would store bytes
**THEN** the server refuses the request with **HTTP `507`** (`QUOTA_STATUS_CODE`), and
the refusal is enforced both at request time and when the download starts, so a user
can exceed the limit by at most one in-flight song under parallel downloads.

**Source:** Evidence: `.ai-context/reconstruction/authorization-model/04-per-user-isolation-and-quotas.md:90-123`, `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md:172`

### AC-211 — Subsonic app credentials: three sign-in forms, account password rejected

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `SEC-AUTH-08`, `SEC-AUTH-08a`/`-08b`/`-08c`, `RULE-28`, `FAIL-312`
**GIVEN** a per-account **Subsonic app password** (distinct from the account password,
24 characters from a no-look-alike alphabet)
**WHEN** a Subsonic client signs in
**THEN** the `apiKey`, `u`+`p` (plain or `enc:<hex>`), and `u`+`t`+`s`
(`md5(password+salt)`) forms are accepted, the resolved principal holds the `client`
scope of kind `subsonic`, and the **account password is rejected**; failed sign-ins are
rate-limited at 20 per 300 s. (The failure is delivered as a Subsonic error document —
see `AC-501`.)

**Source:** Evidence: `.ai-context/reconstruction/authorization-model/05-subsonic-authorization.md:20-65`, `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:93-103`

### AC-212 — A cross-site cookie request on an unsafe method is `403`

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `SEC-AUTH-02c`, `FAIL-304`
**GIVEN** a cookie-bearing principal
**WHEN** it issues an unsafe method (e.g. `POST`) with a cross-site origin
**THEN** the server answers `403` (same-origin check), independent of the scope
comparison.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:56-59`

### AC-213 — Library-only mode denies external operations with `409`

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `FAIL-324`, `API-05-01`
**GIVEN** library-only mode enabled
**WHEN** any operation that would fetch, resolve or suggest music externally is called
**THEN** it answers `409` with detail `Library-only mode is enabled. Only library
music is available.`, while local answers keep working.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:151-154`, `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md:172`

### AC-214 — `DOWNTIFY_DISABLE_AUTH=true` makes any reachable client the admin

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `DEV-09`, `SEC-14`, `RULE-30`
**GIVEN** `DOWNTIFY_DISABLE_AUTH` set
**WHEN** any client reaches the server
**THEN** there is no sign-in and the client acts as `admin`; the server logs a loud
warning at startup. This is a deliberate posture, not a bug.

**Source:** Evidence: `.ai-context/reconstruction/known-deviations.md:95-100`

### AC-215 — Traffic counters buffer served bytes and are never lost on normal shutdown

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `SEC-AUTH-11b`, `RULE-32`, `RG-VER-10`
**GIVEN** a user streaming library bytes
**WHEN** served-byte counters are updated
**THEN** at most one row exists per `(user_id, direction)` (`in`/`out`), the counters
are buffered and flushed every 30 s, an unsaved-bytes query includes the buffer, and a
normal shutdown flushes rather than drops the counts.

**Source:** Evidence: `.ai-context/reconstruction/authorization-model/04-per-user-isolation-and-quotas.md:125-137`

### AC-216 — Per-user folders are isolated; visibility is not an access boundary

**Provenance:** derived-from-observation · **Band:** 02
**Verifies:** `SEC-AUTH-10`/`-10a`/`-10b`/`-10c`, `RULE-20`
**GIVEN** a multi-user server with per-user library folders
**WHEN** a non-admin browses the library
**THEN** they see only their own and shared-visible items; a per-user file is
materialised into their own folder by hard-link or copy rather than served by a shared
path; and admin-hidden tracks/albums/artists are invisible to non-admins (visibility
is a listing filter, **not** a substitute for the scope guard).

**Source:** Evidence: `.ai-context/reconstruction/authorization-model/04-per-user-isolation-and-quotas.md:20-90`

## Compatibility & deviations

- **The `507` status code is unusual for a quota and MUST be preserved** — a rebuild
  that returns `403` or `429` diverges (`AC-210`). Evidence:
  `.ai-context/reconstruction/authorization-model/04-per-user-isolation-and-quotas.md:112`.
- **The every-route-classified test is mandatory.** "Every route is listed" MUST be an
  executable test, or the default-deny guarantee is unproven (`AC-209`). Evidence:
  `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:249-251`.
- **The account password is only rejected through the Subsonic surface**, never for
  web sign-in (`AC-211`); conflating the two breaks the app-password model.
- **Revoked is not anonymous** (`AC-206`); a revoked token is a denial even where the
  route is public.

## Open questions

- `Q-6` (`enforcement`) — Whether the first-run default credentials are a hard block
  or a nudge was not fully traced (`DEV-08`). Evidence:
  `.ai-context/reconstruction/known-deviations.md:87-93`.
- `Q-7` (`schema`) — The exact Subsonic credential error document fields are asserted
  behaviourally (`AC-501`), not as a fixed schema (`Q-3`).

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/api-contracts/02-authentication-and-sessions.md` | API-02 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 128 |
| `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md` | 172 |
| `.ai-context/reconstruction/authorization-model/03-route-authorization-table.md` | 29-67, 219-236 |
| `.ai-context/reconstruction/authorization-model/04-per-user-isolation-and-quotas.md` | 20-137 |
| `.ai-context/reconstruction/authorization-model/05-subsonic-authorization.md` | 20-65 |
| `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md` | 46-155 |
| `.ai-context/reconstruction/functional-capabilities.md` | 141-169 |
| `.ai-context/reconstruction/known-deviations.md` | 21-32, 87-100 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
