# System, health and cross-cutting conventions

**Purpose.** This document specifies the three system endpoints that report the
product's version, liveness and last release check, and — because every other
endpoint is served through the same HTTP pipeline — the response conventions the
rebuild team must reproduce everywhere: the middleware stack, the ranked scope
model and route guards, CORS, compression, conditional GET, async-job responses
and static serving. These conventions are the edges every other contract in this
folder shares, so a rebuilt implementation MUST honour them for the rest of the
API to behave the same.

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence.

Evidence base: `downtify/web/routes/system.py`, `downtify/web/app.py`,
`downtify/web/routers.py`, `downtify/web/deps.py`, `downtify/web/etag.py`,
`downtify/web/static.py`, `downtify/auth/core.py`, `downtify/library/library_only.py`.

## Scope

- **In scope:** the group `API-01` operations (`GET /api/version`,
  `GET /api/health`, `GET /api/check_update`); the app-level middleware stack;
  the ranked-scope model, the route rule table and the library-only guard; CORS,
  compression, conditional GET and async-job conventions; the static mounts.
- **Out of scope:** the WebSocket live channel itself, documented as `API-30` and
  only referenced here; every other operation group (`API-02` … `API-40`), each
  in its own document under this folder.
- **Compatibility target:** plain HTTP/JSON over one origin. No response schema
  here is invented; where a field set is not derivable it is marked
  `unknown, see <file>`.

---

## Half 1 — Capability layer

The system surface does three things, and the whole API shares one delivery
pipeline:

1. **Report identity** — the running product version as a bare string.
2. **Answer a liveness probe** — whether the process is up and can answer, with a
   single exception for a database that is configured but unreachable.
3. **Report the last release check** — the cached result of an hourly check against
   the project's releases, or "not yet run".

Around them, the conventions every endpoint obeys:

- **One origin.** Browsers, first-party apps, third-party Subsonic players and
  the compiled web GUI are all served from the same host.
- **Ranked access.** A caller holds exactly one scope; a route needs one; a caller
  may use the route when its held scope ranks at least as high as the needed one.
  The ranks are `public < client < user < admin`.
- **A library-only mode.** When enabled, an operator can deny every operation that
  would fetch, resolve or suggest music from an external provider, while local
  library answers keep working.
- **Predictable edges.** Large listings are compressed and conditionally cached;
  cross-origin callers may read a fixed set of headers but never send credentials;
  long-running operations answer with a job id to poll.

---

## Half 2 — Technology record

**Framework.** The HTTP API is a **FastAPI** (ASGI/Starlette) application built by
a factory, `build_app()`. All responses are JSON unless noted. Evidence:
`downtify/web/app.py:883-891`.

### The middleware stack

Middleware is added in this order; a later add wraps the ones before it (so the
last added is the outermost layer). Evidence: `downtify/web/app.py:894-960`.

| Order added | Middleware | Responsibility |
| --- | --- | --- |
| 1 | `TrafficMiddleware` | Count per-user served bytes; runs *inside* auth so it sees the resolved principal. Evidence `app.py:894-896`. |
| 2 | `AuthMiddleware` | Resolve a session cookie, device token, signed URL or WebSocket ticket into a principal, then enforce the route rule table. Evidence `app.py:921-925`, mechanics `downtify/auth/core.py:1400-1552`. |
| 3 | `CORSMiddleware` | `allow_origins=['*']`, **`allow_credentials=False`**, all methods and headers; exposes `Accept-Ranges, Content-Length, Content-Range, ETag, X-Downtify-Transcoded`. Evidence `app.py:929-944`. |
| 4 | `JsonETagMiddleware` | Conditional `304` for the named large listings: `/tracks`, `/playlists`, `/api/library/albums`, `/api/library/artists`, `/api/library/summary`. Evidence `app.py:947-956`. |
| 5 | `GZipMiddleware` | Compress responses ≥ 1000 bytes at level 4. Evidence `app.py:960`. |

Routers are registered in two ordered tuples, `API_ROUTERS` then the rest, plus a
separate radio router included first and the library file router last. Order
matters only where two routes can match the same request: **the first registered
wins**. Evidence: `downtify/web/routers.py:57-107`,
`downtify/web/app.py:1071-1075`.

### Ranked scopes and route guards

The scope model is a rank table:

- `PUBLIC='public'`, `CLIENT='client'`, `USER='user'`, `ADMIN='admin'`;
  `_RANK = {public:0, client:1, user:2, admin:3}`; access is
  `_RANK[held] >= _RANK[needed]`. Evidence: `downtify/auth/core.py:84-99`.
- Scope meanings: `client` = a paired app (or a signed URL for one); `user` = a
  browser signed in as a normal user; `admin` = a browser signed in as an admin.
  Evidence: `downtify/auth/core.py:84-90`.

The rule table `RULES` is a list of `(methods, path regex, scope)` triples
evaluated in order; **the first match wins**. `classify(method, path)` returns
`PUBLIC` for any path outside `PROTECTED_PREFIXES`, the matching rule's scope
inside, and `ADMIN` as the default when no rule matches. Evidence:
`downtify/auth/core.py:1001-1244`. `PROTECTED_PREFIXES` covers `/api/`,
`/downloads/`, `/media/`, `/tracks`, `/list`, `/playlists`, `/lyrics`, `/cover`,
`/playlist-cover`, `/delete`, `/docs`, `/redoc`, `/openapi.json`, `/rest/`.
Evidence: `downtify/auth/core.py:1217-1232`.

Notable rule anchors the rebuild must preserve (first match wins):

- `GET /api/health`, `GET /api/version`, `GET /api/server/info`,
  `GET /api/auth/status`, `GET /api/auth/oidc(/callback)?` → `PUBLIC`; the
  `POST` verbs of `login`, `logout`, `pair`, `token` → `PUBLIC`. Evidence:
  `downtify/auth/core.py:1005-1013`.
- `GET /api/check_update` → `CLIENT`. Evidence: `downtify/auth/core.py:1173`.
- `ALL /api/ws` → `CLIENT`. Evidence: `downtify/auth/core.py:1119`.
- `ALL /api/auth/subsonic` → `USER`; `POST /api/auth/ws-ticket` → `CLIENT`.
  Evidence: `downtify/auth/core.py:1023-1026`.
- `GET /api/me` → `CLIENT`, but `ALL /api/me(/|$)` → `USER`, so the read is
  reachable by a paired app while everything else under `/api/me` is not.
  Evidence: `downtify/auth/core.py:1027-1030`.
- Router-level guards: every router in `API_ROUTERS` declares
  `dependencies=[Depends(deps.library_only_guard)]` (e.g. `system.py:40`,
  `search.py:79`, `downloads.py:109`, `queue.py:42`). The `AuthMiddleware`
  resolves the principal and sets `scope['state']['principal']`. Evidence:
  `downtify/web/deps.py:53-56`, `downtify/auth/core.py:1465`.

Denial behaviour:

- A missing principal → `401` with body `{"detail": ...}`; the response carries
  `WWW-Authenticate: Bearer realm="Downtify"`. A held scope below the needed one →
  `403` (`This needs an admin` for a session, else `This needs a signed-in
  browser`). A revoked device token is reported `401` even on a public route, so
  an app learns it was unpaired. Evidence: `downtify/auth/core.py:1467-1480`,
  `1545-1546`.
- A cookie-bearing principal (`session` or `open`) is refused `403 Cross-site
  request refused` on unsafe methods and on WebSocket handshakes unless the
  request is same-origin. Evidence: `downtify/auth/core.py:1483-1490`.
- A WebSocket the middleware denies is closed with code `4401` before `accept()`.
  Evidence: `downtify/auth/core.py:1535-1538`.

**Library-only guard.** `deps.library_only_guard` is an HTTP-only dependency: for
a non-`http` scope it yields; for a path the policy classifies as remote
(`library_only.remote_route`), when library-only is enabled and the path is not a
local route, it raises `409` with `library_only.DETAIL`
(`Library-only mode is enabled. Only library music is available.`); otherwise it
enters `library_only.policy.external`, which raises the same `409` if the mode is
switched on while external work is admitted. Evidence:
`downtify/web/deps.py:28-47`; `downtify/library/library_only.py:16,19-95,106-115`.

### Cross-cutting response conventions

- **Compression.** Any response ≥ 1000 bytes is gzip-compressed at level 4.
  Evidence: `downtify/web/app.py:960`.
- **Conditional GET.** For the five named JSON list paths above, the middleware
  buffers the body, computes a strong `ETag` = `"` + `blake2b(body,
  digest_size=16).hexdigest()` + `"`, sets `Cache-Control: private, no-cache`, and
  answers `304` (same ETag, empty body) when the request's `If-None-Match`
  matches; non-`200` responses pass through untagged. Evidence:
  `downtify/web/etag.py:18,21-81`.
- **CORS.** Any origin may call; credentials are never allowed cross-origin
  (`allow_credentials=False` with `allow_origins=['*']`); the browser can read
  `Accept-Ranges, Content-Length, Content-Range, ETag, X-Downtify-Transcoded`.
  Evidence: `downtify/web/app.py:929-944`.
- **Async jobs.** Long-running operations answer `202` with a job id to poll (the
  Trash family's `preview`/`confirm`/`restore`/`retry` and the low-bitrate
  `search`/`replace` are the examples in this repo). Evidence:
  `downtify/web/routes/trash.py:233-324`,
  `downtify/web/routes/low_bitrate.py:362-545`; convention stated at
  `.ai-context/reconstruction/api-contracts.md:624-626`.

### Static surfaces

- The compiled web GUI is mounted at `/` via `SPAStaticFiles(..., html=True)`:
  an unknown path falls back to `index.html`; hashed files under `assets/` carry
  `Cache-Control: public, max-age=31536000, immutable`; `text/html` carries
  `Cache-Control: no-cache`. Evidence: `downtify/web/static.py:22,64-84`,
  `downtify/web/app.py:1082-1086`.
- Library audio is mounted at `/downloads` via `LibraryAudioFiles`, which hides
  trashed/remapped files and still serves an old playback URL that a verified
  audio replacement remapped. Evidence: `downtify/web/static.py:25-61`,
  `downtify/web/app.py:1077-1081`.

### Live channel (API-30) — reference

The real-time channel is a single **WebSocket at `/api/ws`**, documented in full
as `API-30`. It is part of the system router but classified `CLIENT`. It requires
a device token, session cookie or `?ticket=` (resolved by the auth middleware onto
`scope['state']['principal']`) plus a `client_id` query parameter. It carries
library/queue/device change pushes and the real-time playback-sync signalling.
Evidence: `downtify/web/routes/system.py:86-117`,
`downtify/auth/core.py:1119`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-01-01 | `GET /api/version` | public | no |
| API-01-02 | `GET /api/health` | public | no |
| API-01-03 | `GET /api/check_update` | client | no |

`WS /api/ws` is group `API-30`, not an `API-01` sub-operation.

### Per-operation detail

#### API-01-01 — `GET /api/version`

- **Needs:** `public`.
- **Response:** the product version string (`state.version`).
- **Status:** `200`.
- Evidence: `downtify/web/routes/system.py:43-45`;
  `downtify/auth/core.py:1006`.

#### API-01-02 — `GET /api/health`

- **Needs:** `public`.
- **Behaviour:** a plain liveness probe. The handler runs as a synchronous `def`,
  so the database round-trip stays off the event loop.
- **Response:** `{status: "ok", version: <str>}`.
- **Status:** `200` normally; `503` with `{status: "database_unavailable"}`
  **only** when the database runtime's `healthcheck()` returns exactly `False`
  (a configured PostgreSQL server that cannot be reached). On SQLite the check
  returns `None` and the answer stays `200`. The probe deliberately does **not**
  gate on downloader/monitor readiness.
- Evidence: `downtify/web/routes/system.py:48-72`;
  `downtify/auth/core.py:1005`.

#### API-01-03 — `GET /api/check_update`

- **Needs:** `client`.
- **Behaviour:** returns the last hourly release-check result; never blocks on the
  network.
- **Response:** the update checker's `status(state.version)` object, or `null`
  (both before the first run and when no checker is wired). Shape
  `unknown, see downtify/core/update_check.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/system.py:75-83`;
  `downtify/auth/core.py:1173`.

---

## Compatibility & deviations

- **Order-sensitive routing.** A rebuilt implementation MUST evaluate routes and
  the auth rule table in registration order with first-match-wins, or public
  carve-outs (e.g. `GET /api/me` before `ALL /api/me(/|$)`, the client playback
  rules before the admin `activity` rule) will resolve to the wrong scope.
  Evidence: `downtify/auth/core.py:1027-1030,1165-1173,1207`.
- **Credentials never cross origins.** CORS MUST keep `allow_credentials=False`
  with a wildcard origin; apps authenticate with a token header, not a cookie.
  Evidence: `downtify/web/app.py:926-944`.
- **Conditional GET scope.** Only the five named list paths emit the middleware
  ETag; the mobile `/api/v1` tree computes its own ETag and is out of scope here
  (see the mobile document). Evidence: `downtify/web/app.py:947-956`.
- **`503` is narrow.** `/api/health` reports `503` only for an unreachable
  database, not for a slow downloader or monitor. Evidence:
  `downtify/web/routes/system.py:58-72`.
- **`classify` return value.** Although its docstring names only `PUBLIC`,
  `CLIENT` and `ADMIN`, `classify` can also return `USER` (many rules do). The
  rebuild MUST implement the full ranked set, not the docstring's list. Evidence:
  `downtify/auth/core.py:1235-1244,1030-1031`.

## Open questions

- `Q-1` — The exact field set of the update-check status object
  (`downtify/core/update_check.py`) is not captured: `unknown, see
  downtify/core/update_check.py`.
- `Q-2` — The precise `open_principal` shape used when `DOWNTIFY_DISABLE_AUTH` is
  set is not restated here; it makes anyone reaching the server act as admin.
  Evidence: `downtify/web/app.py:909-916`; mechanics `downtify/auth/core.py:1463-1465`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/system.py` | 40, 43-45, 48-72, 75-83, 86-117 |
| `downtify/web/app.py` | 883-891, 894-960, 909-916, 1071-1086 |
| `downtify/web/routers.py` | 57-107 |
| `downtify/web/deps.py` | 28-47, 53-56 |
| `downtify/web/etag.py` | 18, 21-81 |
| `downtify/web/static.py` | 22, 25-61, 64-84 |
| `downtify/auth/core.py` | 84-99, 1001-1244, 1217-1232, 1400-1552 |
| `downtify/library/library_only.py` | 16, 19-95, 106-115 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
