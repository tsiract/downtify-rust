# Auth and streaming failures

> **Purpose.** This document records what the rebuilt backend must do when
> **authentication, session/token, ticketing, pairing or rate limiting** fails,
> when the **Subsonic bridge** must degrade, and when **streaming or transcoding**
> fails. It states the observable outcome (which credential is rejected, which
> HTTP/Subsonic error is returned, how a stream degrades) and the recovery, then
> the concrete mechanic with evidence.
>
> Two halves. **Capability layer:** the user- or client-visible result (denied
> request, Subsonic error code, transcode-fallback behaviour). **Technology
> record:** the credential/session/rate-limit mechanics. Behaviour only; no
> secrets.

## Scope

- **In scope:** accounts, sign-in, sessions, devices, pairing and quotas
  (`CAP-10`); the Subsonic/OpenSubsonic bridge's degraded behaviour (`CAP-09`),
  including its HTTP-200 error convention (`DEV-02`); playback streaming and
  cross-device sync failures (`CAP-07`); the shared transcode engine's failure
  outputs.
- **Out of scope:** the passing-through of a session/token during ordinary,
  successful requests; the monitor and integration outages
  (`03-monitor-and-integration-failures.md`); the Doctor surfaces
  (`06-doctor-and-repair-failures.md`).

---

## Half 1 — Capability layer

- A **missing, expired or revoked credential** is refused with an explicit
  challenge; the client re-authenticates.
- A **rate limit** refuses the attempt with a retry hint, without locking the
  account.
- The **Subsonic bridge** reports failures as Subsonic error documents under
  **HTTP 200** (not HTTP status codes) — a deliberate convention.
- A **stream** that cannot be produced or transcoded is not served for that
  variant; a client disconnect ends the range request silently.
- A **sync target** that is offline simply does not receive the command; state
  converges when it returns.

## Half 2 — Technology record

### Session, token and ticket failures (native `/api`)

- **FAIL-301 — Missing / expired / revoked session or token.** The request is
  denied with `401` and header `WWW-Authenticate: Bearer realm="Downtify"`; the
  client re-authenticates. A held scope below the needed one is `403` (`This
  needs an admin` for a session, else `This needs a signed-in browser`). Evidence:
  `downtify/auth/core.py:1467-1480,1545-1546`; `api-contracts/02-authentication-and-sessions.md`.
- **FAIL-302 — A revoked device token is reported `401` even on a public route**,
  so a paired app learns it was unpaired. Evidence: `downtify/auth/core.py:1467-1480`.
- **FAIL-303 — WebSocket denied.** A WebSocket the middleware denies is closed
  with code `4401` **before** `accept()`. Evidence:
  `downtify/auth/core.py:1535-1538`.
- **FAIL-304 — Cross-site cookie request refused.** A cookie-bearing principal
  (`session`/`open`) is refused `403 Cross-site request refused` on unsafe methods
  and on WebSocket handshakes unless the request is same-origin. Evidence:
  `downtify/auth/core.py:1483-1490`.
- **FAIL-305 — Rate limiting on sign-in / pairing / token exchange.** Failed
  attempts are limited per client address; a limited caller is refused `429` with
  `Retry-After`. `POST /api/auth/login` and `POST /api/auth/token` **share** one
  limiter, so switching between them buys no extra tries. Evidence:
  `downtify/web/routes/auth.py:126-131,716-719`;
  `api-contracts/02-authentication-and-sessions.md` (Q-3).
- **FAIL-306 — WebSocket ticket expired or reused.** A ticket is single-use, in
  memory, TTL `WS_TICKET_TTL_SECONDS = 60`; minting it without a user behind the
  caller is `401` (`Sign in required`). Evidence: `downtify/auth/core.py:117,1508-1525`;
  `downtify/web/routes/auth.py:824-830`.
- **FAIL-307 — Wrong or expired pairing code.** `401` (`Wrong or expired pairing
  code`); a code is valid once for `PAIRING_TTL_SECONDS = 300`. Evidence:
  `downtify/web/routes/auth.py:675-706`;
  `downtify/auth/core.py:132-134,184-259`.
- **FAIL-308 — OIDC provider unavailable / callback failure.** Starting the flow
  when OIDC is not configured is `404` (`OIDC is not enabled`); a discovery
  failure is `503` (`Identity provider is unavailable`); any callback failure
  redirects `303` to `/?auth_error=oidc` with the state cookie cleared. Evidence:
  `downtify/web/routes/auth.py:350-440`;
  `downtify/auth/oidc.py:83-143,160-237`.
- **FAIL-309 — Disabling local login without an OIDC provider.** Startup fails
  with `ValueError` (deliberate, loud). `DOWNTIFY_DISABLE_AUTH` instead logs a
  loud warning and makes any reachable client the admin. Evidence:
  `downtify/web/app.py:907-917,603-609`; `../security-requirements.md` SEC-14.
- **FAIL-310 — A quota is exceeded.** The write is refused (per-user storage
  quota); other operations continue. Evidence: `../security-requirements.md`
  SEC-15; `downtify/auth/storage_quota.py`.
- **FAIL-311 — The last admin cannot be deleted.** This is a guard, not a
  failure: the operation is refused. Evidence: `../authorization-model.md`
  SEC-AUTH.

### Subsonic bridge degradation

- **FAIL-312 — Wrong credentials.** Subsonic error **code 40**
  (`WRONG_CREDENTIALS`); the account password is explicitly rejected (it is a
  scrypt hash that cannot answer the md5 challenge — only a Subsonic app password
  works). All Subsonic errors are returned as a **failed status document under
  HTTP 200** (`DEV-02`). Evidence: `downtify/web/routes/subsonic.py:23-27,274-331`;
  `downtify/subsonic/credentials.py:1-14`; `../security-requirements.md` SEC-07.
- **FAIL-313 — Brute force.** Failed sign-ins are limited to **20 per 300 s per
  address** (`RateLimiter(limit=20, window=300.0)`); a success resets the counter.
  Evidence: `downtify/web/routes/subsonic.py:119-120,285-331`;
  `../security-requirements.md` SEC-07.
- **FAIL-314 — Conflicting auth modes.** Sending `apiKey` together with a
  username/secret is rejected with code 43 (`CONFLICTING_AUTH`); a wrong `apiKey`
  is code 44 (`INVALID_API_KEY`). Evidence:
  `downtify/subsonic/credentials.py:59-67,213-298`;
  `downtify/subsonic/protocol.py:24-34`.
- **FAIL-315 — Missing parameter.** A missing `u`/`p` is code 10
  (`MISSING_PARAMETER`). Evidence: `downtify/web/routes/subsonic.py:274-331`.
- **FAIL-316 — The Subsonic API is switched off.** Every call except the public
  one raises `NOT_AUTHORIZED` (50). Evidence:
  `downtify/web/routes/subsonic.py:343-359`.
- **FAIL-317 — Unknown / unsupported method.** An unknown method raises `GENERIC`
  (0) "Not supported: …"; the account-management methods
  (`createUser`/`updateUser`/`deleteUser`/`changePassword`/`jukeboxControl`) are
  `NOT_AUTHORIZED` (50). A handler's FastAPI `HTTPException` is translated:
  `404`→`NOT_FOUND` (70), `403`/`401`→`NOT_AUTHORIZED` (50), else `GENERIC` (0).
  Evidence: `downtify/web/routes/subsonic.py:343-359,376-385,1703-1714`.
- **FAIL-318 — `getOpenSubsonicExtensions` is the only public method** (no auth);
  all others require sign-in. Evidence: `downtify/web/routes/subsonic.py:116,343-347`;
  `api-contracts/15-subsonic.md`.

### Streaming, transcoding and playback sync

- **FAIL-319 — Client disconnects mid-stream.** The range request ends; there is
  no server error. Ranges are served with `Accept-Ranges` via Starlette
  `FileResponse`. Evidence: `api-contracts/08-likes-and-streaming.md`;
  `../functional-capabilities.md` CAP-07.
- **FAIL-320 — The YouTube stream source is unreachable / not ready.**
  `GET /api/stream` answers `503` (YouTube unreachable) for a resolution failure;
  `GET /api/stream/file` and `POST /api/stream/prefetch` answer `503`
  (`Streaming is not ready yet`) while the cache is not ready. Evidence:
  `downtify/web/routes/stream.py:46-173`;
  `api-contracts/08-likes-and-streaming.md`.
- **FAIL-321 — Transcoding unavailable or failing.** A consuming route answers
  `501 Transcoding is not available` when the engine is unavailable; an unknown
  target format is `400 Unknown format`; a **failure to transcode is not served
  for that variant**. A source already lossy and no larger than the target is
  served **unchanged** with `X-Downtify-Transcoded: no`, otherwise
  `X-Downtify-Transcoded: {fmt}/{kbps}`. Evidence:
  `downtify/player/transcode.py:93,109,189`; `downtify/web/routes/mobile.py:765,768,781,789`.
- **FAIL-322 — A device or companion drops.** Its WebSocket closes; presence is
  recomputed and broadcast; other clients are unaffected. Evidence:
  `api-contracts/01-system-health-and-conventions.md` (API-30);
  `../functional-capabilities.md` CAP-07.
- **FAIL-323 — A playback command's target is offline.** The command is delivered
  to connected peers only; sync state converges when a peer reconnects
  (`playback_command`, `playback_sync`, `sync_state`). Evidence:
  `api-contracts/01-system-health-and-conventions.md` (API-30);
  `../functional-capabilities.md` CAP-07.
- **FAIL-324 — Library-only mode is on.** A remote (`/rest`-adjacent or
  provider-fetching) operation is refused with `409` (`Library-only mode is
  enabled. Only library music is available.`); local library answers keep working.
  Evidence: `downtify/web/deps.py:28-47`; `downtify/library/library_only.py:16,19-95`.
- **FAIL-325 — A legacy Subsonic method has no data.** Stubs
  (`getLicense`, `getVideos`, `getBookmarks`, `getPodcasts`, …) return an empty
  result object under HTTP 200, not an error. Evidence:
  `api-contracts/15-subsonic.md` (Q-3); `downtify/web/routes/subsonic.py:399-401,420-428`.

---

## Compatibility & deviations

- **Two error conventions MUST coexist.** Native `/api/...` uses HTTP status
  codes; Subsonic `/rest/...` returns failures under HTTP 200 with
  `status="failed"`. `/rest/` is `PUBLIC` in the middleware and self-authenticates
  (`DEV-02`). Evidence: `downtify/web/routes/subsonic.py:23-27`;
  `../known-deviations.md` DEV-02.
- **The account password cannot be used on Subsonic.** scrypt vs. md5 challenge —
  only an app password works. Evidence:
  `downtify/subsonic/credentials.py:1-14`.
- **Rate limiting is shared and per address.** `login` and `token` share one
  limiter; Subsonic uses 20/300 s. Evidence:
  `downtify/web/routes/auth.py:716-719`; `downtify/web/routes/subsonic.py:119-120`.
- **Transcode output carries a header.** A transcoding surface MUST emit
  `X-Downtify-Transcoded` (or `no` on passthrough). Evidence:
  `downtify/web/routes/mobile.py:781,789`.
- **Two streaming paths stay distinct.** `/api/stream*` is YouTube-audio-by-video-id;
  library-file transcoding lives on the mobile/Subsonic surfaces. Evidence:
  `api-contracts/08-likes-and-streaming.md`.

## Open questions

- `Q-1` — **Rate-limiter window/limit** for `login`/`pair`/`token`.
  `unknown, see downtify/auth/core.py` (limiter objects are
  `login_limiter`/`pair_limiter`).
- `Q-2` — **Session `SameSite`/`Secure` confirmation and CSRF mechanism** are
  partially traced. `unknown, see ../security-requirements.md` SEC-18.
- `Q-3` — **Transcode cache eviction / capacity behaviour** under pressure: the
  bounds are known (`2 GiB`, concurrency 2, timeout 300 s) but the eviction
  policy under sustained pressure was not traced. `unknown`.
- `Q-4` — **Sync-group conflict resolution** when two leaders exist was not
  traced. `unknown, see downtify/services/playback_sync.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/auth/core.py` | 117, 132-134, 184-259, 1467-1490, 1508-1525, 1535-1546 |
| `downtify/web/routes/auth.py` | 126-131, 350-440, 675-706, 716-719, 824-830 |
| `downtify/web/app.py` | 603-609, 907-917 |
| `downtify/web/routes/subsonic.py` | 23-27, 116, 119-120, 274-331, 343-385, 399-428, 1703-1714 |
| `downtify/subsonic/credentials.py` | 1-14, 59-67, 213-298 |
| `downtify/subsonic/protocol.py` | 24-34 |
| `downtify/web/routes/stream.py` | 46-173 |
| `downtify/player/transcode.py` | 93, 109, 189 |
| `downtify/web/routes/mobile.py` | 765, 768, 781, 789 |
| `downtify/web/deps.py` | 28-47 |
| `downtify/library/library_only.py` | 16, 19-95 |
| `../security-requirements.md` | SEC-06, SEC-07, SEC-14, SEC-15 |
| `../authorization-model.md` | SEC-AUTH-01, SEC-AUTH-02 |

Classification: observed; `unknown` for `Q-1`…`Q-4`.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
