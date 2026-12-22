# Authentication, sessions, devices and pairing

**Purpose.** This document specifies how a caller becomes known to the server —
as a signed-in browser, a paired first-party app, an OIDC identity, or a Subsonic
app — and how a user manages their own sessions and devices. It also covers the
server's own identity and listening port, because an app must learn a server's
address and capabilities before it can present any credentials. This is the
contract every other authenticated endpoint in this folder builds on.

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology once, with evidence.

Evidence base: `downtify/web/routes/auth.py`, `downtify/auth/core.py`,
`downtify/auth/users.py`, `downtify/auth/oidc.py`, `downtify/core/server_identity.py`,
`downtify/core/server_port.py`, `downtify/web/app.py`.

## Scope

- **In scope:** the group `API-02` operations — server identity/port, status and
  OIDC sign-in, password sign-in, paired devices, Subsonic app passwords, pairing
  and device-token exchange, and the WebSocket ticket. It also records the
  credential mechanics (cookie, token format, hashing, TTLs).
- **Out of scope:** the WebSocket channel itself (`API-30`); per-account
  preferences and admin user management (`API-03`); the Subsonic `/rest` protocol
  (`API-31`); the physical server mount. Where a response schema is not derivable
  it is marked `unknown, see <file>`.
- **Compatibility target:** HTTP/JSON over one origin (`build_app()`); all paths
  here are absolute because this router declares no prefix.

---

## Half 1 — Capability layer

The authentication surface lets a client:

1. **Discover the server** — its id, name, product, version, API version,
   whether sign-in is required, and which capabilities it offers; and its
   listening port.
2. **Sign in a browser** — with a username and password, or through an external
   OIDC provider; the browser then carries a session cookie.
3. **Sign a paired app in** — either by exchanging a short pairing code shown in
   the web UI, or by trading a username/password for a device token; the app then
   sends that token on every request.
4. **Manage devices** — list them, rename one, unpair one, or (as an admin) sign
   out everything at once.
5. **Create Subsonic app passwords** — a separate credential so third-party
   Subsonic players can authenticate (the account password does not work there).
6. **Mint a one-use WebSocket ticket** — so a client that cannot set an
   `Authorization` header on the handshake can still open the live channel.

Identity model in domain terms:

- A **browser session**: created on sign-in, carried in a cookie, expiring after
  30 idle days.
- A **device**: a paired app; its **device token** is shown once and never stored
  in the clear. It belongs to the user who paired it.
- A **signed URL**: bound to a device, letting a player that cannot send a token
  fetch a resource for a bounded time.
- A **WebSocket ticket**: single-use, in memory, valid for one minute.
- A **Subsonic app password**: a device-like credential usable only through
  `/rest` (see `API-31`).

---

## Half 2 — Technology record

**Framework and transport.** Routes are FastAPI handlers on the app built by
`build_app()`. This router declares no prefix (`APIRouter()`); every path below is
absolute. Evidence: `downtify/web/routes/auth.py:49`.

**Credential mechanics.** Evidence: `downtify/auth/core.py`.

| Concern | Value | Evidence |
| --- | --- | --- |
| Session cookie | `downtify_session`, `HttpOnly`, `SameSite=Lax`, `Secure` when the request is HTTPS, `path=/` | `auth.py:114-123`, `core.py:103` |
| Session lifetime | `SESSION_TTL = 30 days`; expiry pushed back at most hourly (`SESSION_TOUCH_INTERVAL`) | `core.py:105-107` |
| Device token | `dtfy_<12-char id>_<secret>`, sent as `Authorization: Bearer`; matched by `^dtfy_([a-z2-9]{12})_([A-Za-z0-9_-]{32,64})$`; prefix `dtfy_` | `core.py:124-127` |
| WebSocket ticket | single-use, in memory (`TicketStore`), TTL `WS_TICKET_TTL_SECONDS = 60` | `core.py:117`, `1508-1525` |
| Pairing code | Crockford base32, 8 chars shown `XXXX-XXXX`, TTL `PAIRING_TTL_SECONDS = 300`, single-use | `core.py:115`, `132-134`, `184-259` |
| Device name cap | `MAX_DEVICE_NAME = 64`; blank becomes `Unnamed device` | `core.py:122`, `206-208` |
| Signed-URL TTL | default 3600 s, max `24*3600` s | `core.py:119-120` |
| Sign-in cache | a checked session/device is trusted without a DB re-read for `SIGN_IN_CACHE_SECONDS = 30.0`; device last-seen/IP written at most every `DEVICE_TOUCH_INTERVAL` | `core.py:109-113` |

**Failure response.** An unauthenticated denial is `401` with
`WWW-Authenticate: Bearer realm="Downtify"`. A WebSocket denial is a close with
code `4401`. Evidence: `downtify/auth/core.py:1545-1546`, `1535-1538`.

**Password and account mechanics.** Evidence: `downtify/auth/users.py`.

- Passwords are hashed with **scrypt** (`N=2**15, r=8, p=1`), stored as
  `scrypt$N$r$p$<salt>$<hash>`; verification uses a constant-time compare.
  Evidence: `users.py:49-53,87-126`.
- `MIN_PASSWORD_LENGTH = 8`; the longest accepted is 256. Evidence:
  `users.py:47,145-151`.
- Usernames match `^[A-Za-z0-9._-]{3,32}$`. Evidence: `users.py:63,133-142`.
- First-run default account: `DEFAULT_USERNAME='admin'`,
  `DEFAULT_PASSWORD='downtify'`. Evidence: `users.py:59-60`.

**OIDC.** The Authorization Code flow with PKCE (`code_challenge_method=S256`) and
a `nonce`; transactions are single-use, in-memory, TTL 600 s; the state is also
carried in a `downtify_oidc_state` cookie (TTL 600 s). ID-token signatures are
checked against an allowed-algorithm allow-list; group claims map to role.
Configuration comes from `DOWNTIFY_OIDC_ISSUER`, `DOWNTIFY_OIDC_CLIENT_ID`,
`DOWNTIFY_OIDC_CLIENT_SECRET`, `DOWNTIFY_OIDC_SCOPES` (default
`openid profile email`), `DOWNTIFY_OIDC_REDIRECT_URI`,
`DOWNTIFY_OIDC_USERNAME_CLAIM` (default `preferred_username`),
`DOWNTIFY_OIDC_GROUPS_CLAIM` (default `groups`), `DOWNTIFY_OIDC_ALLOWED_GROUPS`,
`DOWNTIFY_OIDC_ADMIN_GROUPS`. Local password sign-in is disabled when
`DOWNTIFY_DISABLE_LOCAL_LOGIN` is one of `1/true/yes/on`. Evidence:
`downtify/auth/oidc.py:27-80,83-110,146-199,211-237,248-259`;
`downtify/web/routes/auth.py:52-53,350-440`.

**Startup invariants.** `DOWNTIFY_DISABLE_LOCAL_LOGIN` requires OIDC to be
configured, else `build_app()` raises `ValueError`. Evidence:
`downtify/web/app.py:907-917`.

**Server identity / port.** The server id and name persist in
`<data>/server.json`; the id is a 32-hex-char token, the name defaults to the host
name truncated to `MAX_NAME_LENGTH = 64`. The port comes from `--port`,
`DOWNTIFY_PORT`/`PORT`, saved settings, or `DEFAULT_PORT = 8000`; accepted range
`[MIN_PORT=1024, MAX_PORT=65535]`. Evidence:
`downtify/core/server_identity.py:31-34,55-130`;
`downtify/core/server_port.py:26-31,40-101`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-02-01 | `GET /api/server/info` | public | no |
| API-02-02 | `PATCH /api/server` | admin | no |
| API-02-03 | `GET /api/server/port` | admin | no |
| API-02-04 | `PUT /api/server/port` | admin | no |
| API-02-05 | `GET /api/auth/status` | public | no |
| API-02-06 | `GET /api/auth/oidc` | public | no |
| API-02-07 | `GET /api/auth/oidc/callback` | public | no |
| API-02-08 | `POST /api/auth/login` | public | no |
| API-02-09 | `POST /api/auth/logout` | public | no |
| API-02-10 | `GET /api/auth/devices` | user | no |
| API-02-11 | `PATCH /api/auth/devices/{device_id}` | user | no |
| API-02-12 | `DELETE /api/auth/devices/{device_id}` | user | no |
| API-02-13 | `POST /api/auth/revoke-all` | admin | no |
| API-02-14 | `GET /api/auth/subsonic` | user | no |
| API-02-15 | `POST /api/auth/subsonic` | user | no |
| API-02-16 | `POST /api/auth/pairing` | user | no |
| API-02-17 | `GET /api/auth/pairing/{pairing_id}` | user | no |
| API-02-18 | `DELETE /api/auth/pairing/{pairing_id}` | user | no |
| API-02-19 | `POST /api/auth/pair` | public | no |
| API-02-20 | `POST /api/auth/token` | public | no |
| API-02-21 | `POST /api/auth/ws-ticket` | client | no |

Scope anchors: server/info/status/oidc/login/logout/pair/token are `PUBLIC`
(`core.py:1005-1013`); `subsonic` is `USER` (`core.py:1023`);
`devices|pairing` are `USER` (`core.py:1031`); everything else under `/api/auth/`
is `ADMIN` (`core.py:1084`); `server(/port)?` is `ADMIN` (`core.py:1085`);
`ws-ticket` is `CLIENT` (`core.py:1026`).

### Per-operation detail

#### API-02-01 — `GET /api/server/info`

- **Needs:** `public`.
- **Response:** the server-info object `{server_id, name, product ('Downtify'),
  version, api_version, require_sign_in, capabilities:{...}}`, where
  `capabilities` carries `transcoding`, `signed_urls:true`, `pairing:true`,
  `password_sign_in`, `podcasts:true`, `discover:true`, `lyrics:true`,
  `library_sync:true`. The route adds `library_only` (bool) and forces
  `capabilities.playlist_editing=true` and `capabilities.playlist_delete=true`.
  `transcoding` is `{available, formats, bitrates}`.
- **Status:** `200`; `503` (`Starting up`) while identity is not yet initialised.
- Evidence: `downtify/web/routes/auth.py:145-172`;
  `downtify/core/server_identity.py:133-171`.

#### API-02-02 — `PATCH /api/server`

- **Needs:** `admin`.
- **Body:** `{name}` (string).
- **Behaviour:** renames the server; on success re-announces to LAN discovery.
- **Response:** the same object as API-02-01.
- **Status:** `200`; `400` when the name is empty (`The server name cannot be
  empty`); `503` while starting up.
- Evidence: `downtify/web/routes/auth.py:175-190`;
  `downtify/core/server_identity.py:120-130`.

#### API-02-03 — `GET /api/server/port`

- **Needs:** `admin`.
- **Response:** `{port, saved, next, locked_by, in_docker, can_restart, min, max}`.
  `port` is the current listen port, `saved` the persisted choice, `next` what the
  next start would use, `locked_by` what overrides Settings (`DOWNTIFY_PORT`,
  `PORT`, `--port`) or `''`.
- **Status:** `200`; `503` while starting up.
- Evidence: `downtify/web/routes/auth.py:193-223`;
  `downtify/core/server_port.py:63-101`.

#### API-02-04 — `PUT /api/server/port`

- **Needs:** `admin`.
- **Body:** `{port, restart}`.
- **Behaviour:** saves the port for the next start; `restart: true` restarts the
  server on it after the response (only when a restart handler is wired and the
  port actually changed).
- **Response:** the API-02-03 object plus `restarting: <bool>`.
- **Status:** `200`; `400` (port out of `[1024, 65535]` or not a number);
  `409` when the port is set by the environment/command line, or is already in
  use; `503` while starting up.
- Evidence: `downtify/web/routes/auth.py:226-266`;
  `downtify/core/server_port.py:40-49,87-97,124-136`.

#### API-02-05 — `GET /api/auth/status`

- **Needs:** `public`.
- **Response:** `{require_sign_in, auth_disabled, local_login_enabled,
  oidc_enabled, min_password_length, signed_in, via, user, device, notice}`.
  `via` is `session`, `device`, `signed`, `ticket` or `null`; `user` is the public
  user row (see `API-03`); `device` is `{id, name}` for a device principal, else
  `null`; `notice` (only while signed out, on a server upgraded from a
  pre-accounts version) is `{username, password}` with `password: null` when the
  old sign-in password was kept.
- **Status:** `200`; `500` (`Sign-in is not ready`) if the auth store is absent.
- Evidence: `downtify/web/routes/auth.py:272-334`.

#### API-02-06 — `GET /api/auth/oidc`

- **Needs:** `public`. Route name `oidc_login`.
- **Behaviour:** starts the OIDC Authorization Code flow with PKCE; sets the
  `downtify_oidc_state` cookie (HttpOnly, `SameSite=Lax`, `path=/api/auth/oidc`,
  600 s).
- **Response:** `303` redirect to the provider's authorization URL.
- **Status:** `303`; `404` (`OIDC is not enabled`) when not configured or auth is
  disabled; `503` (`Identity provider is unavailable`) when discovery fails.
- Evidence: `downtify/web/routes/auth.py:350-377`;
  `downtify/auth/oidc.py:83-143`.

#### API-02-07 — `GET /api/auth/oidc/callback`

- **Needs:** `public`. Route name `oidc_callback`.
- **Behaviour:** validates `state` (query vs cookie) and `code`, verifies the ID
  token, maps group claims to a role, creates or reuses the local OIDC user,
  records the login, creates a web session and sets the session cookie.
- **Response:** `303` redirect to `/` on success; `303` to `/?auth_error=oidc` on
  any failure (with the state cookie cleared).
- **Status:** `303`; `404` (`OIDC is not enabled`) when not configured.
- Evidence: `downtify/web/routes/auth.py:380-440`;
  `downtify/auth/oidc.py:160-237`.

#### API-02-08 — `POST /api/auth/login`

- **Needs:** `public`.
- **Body:** `{username, password}`.
- **Behaviour:** authenticates a browser; on success creates a session and sets
  the session cookie. Rate-limited per client address, sharing the limiter with
  API-02-20.
- **Response:** `{signed_in: true, user}` (the public user row).
- **Status:** `200`; `401` (`Wrong username or password`); `409` when auth is
  disabled (`DOWNTIFY_DISABLE_AUTH`) or local password login is off; `429` with
  `Retry-After` when rate-limited.
- Evidence: `downtify/web/routes/auth.py:443-507,126-131`.

#### API-02-09 — `POST /api/auth/logout`

- **Needs:** `public`.
- **Behaviour:** ends this browser's session; a no-op when it has none. Deletes
  both the session and the OIDC-state cookies.
- **Response:** `{signed_in: false}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/auth.py:510-531`.

#### API-02-10 — `GET /api/auth/devices`

- **Needs:** `user`.
- **Behaviour:** the caller's paired devices; an admin sees everyone's (each row
  carrying `user_id` and `username`).
- **Response:** a list of device rows (shape `unknown, see
  downtify/auth/core.py`).
- **Status:** `200`; `401` when the principal carries no user id.
- Evidence: `downtify/web/routes/auth.py:537-543`;
  `downtify/auth/core.py:1031`.

#### API-02-11 — `PATCH /api/auth/devices/{device_id}`

- **Needs:** `user`.
- **Body:** `{name}`.
- **Behaviour:** renames a device the caller may manage (their own, or any for an
  admin).
- **Response:** the device row.
- **Status:** `200`; `404` (`Device not found`) when unknown, revoked, or not the
  caller's.
- Evidence: `downtify/web/routes/auth.py:546-556,80-92`.

#### API-02-12 — `DELETE /api/auth/devices/{device_id}`

- **Needs:** `user`.
- **Behaviour:** unpairs a device — its token and signed URLs stop working and its
  WebSocket is closed.
- **Response:** `{id, revoked: true}`.
- **Status:** `200`; `404` (`Device not found`).
- Evidence: `downtify/web/routes/auth.py:559-576`.

#### API-02-13 — `POST /api/auth/revoke-all`

- **Needs:** `admin`.
- **Behaviour:** signs out everything — every user's devices and browsers
  (including the caller's) and every signed URL.
- **Response:** `{revoked: true}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/auth.py:579-590`;
  `downtify/auth/core.py:1084`.

#### API-02-14 — `GET /api/auth/subsonic`

- **Needs:** `user`.
- **Response:** `{enabled, online_search, username, path: '/rest'}` — what a
  Subsonic app needs besides a password.
- **Status:** `200`; `401` when no user.
- Evidence: `downtify/web/routes/auth.py:596-608`;
  `downtify/auth/core.py:1023`.

#### API-02-15 — `POST /api/auth/subsonic`

- **Needs:** `user`.
- **Body:** `{name}` (the app it is for).
- **Behaviour:** creates a Subsonic app password for the caller; shown once, then
  listed and revoked with the paired apps.
- **Response:** `{device, username, password}` (the password shown once).
- **Status:** `200`; `403` (`The Subsonic API is turned off`) when disabled;
  `503` while the credentials store is starting up; `401` when no user.
- Evidence: `downtify/web/routes/auth.py:611-637`.

#### API-02-16 — `POST /api/auth/pairing`

- **Needs:** `user`.
- **Behaviour:** starts pairing an app to the caller's account. The page shows the
  code (and a QR code) and follows the pairing through API-02-17 or the
  `device_paired` WebSocket message.
- **Response:** `{pairing_id, code, expires_in}` (`expires_in` = 300).
- **Status:** `200`.
- Evidence: `downtify/web/routes/auth.py:650-659`;
  `downtify/auth/core.py:232-251`.

#### API-02-17 — `GET /api/auth/pairing/{pairing_id}`

- **Needs:** `user` (the pairing's owner, or an admin).
- **Response:** the pairing status (shape `unknown, see downtify/auth/core.py`).
- **Status:** `200`; `404` (`Pairing not found`) for another user's pairing.
- Evidence: `downtify/web/routes/auth.py:643-647,662-665`.

#### API-02-18 — `DELETE /api/auth/pairing/{pairing_id}`

- **Needs:** `user` (the pairing's owner, or an admin).
- **Response:** `{cancelled: true}`.
- **Status:** `200`; `404` (`Pairing not found`).
- Evidence: `downtify/web/routes/auth.py:643-647,668-672`.

#### API-02-19 — `POST /api/auth/pair`

- **Needs:** `public`. Rate-limited per client address.
- **Body:** `{code, device_name, platform}`.
- **Behaviour:** an app trades a pairing code for its device token; the device
  belongs to the user who showed the code. The code works once and for five
  minutes; the token is shown once and never stored in the clear.
- **Response:** `{token, device:{id, name}, server:{server_id, name},
  user:{username, role}}`.
- **Status:** `200`; `401` (`Wrong or expired pairing code`); `429` with
  `Retry-After`.
- Evidence: `downtify/web/routes/auth.py:675-706,774-821`.

#### API-02-20 — `POST /api/auth/token`

- **Needs:** `public`. Rate-limited per client address, sharing the limiter with
  API-02-08.
- **Body:** `{username, password, device_name, platform}`.
- **Behaviour:** an app trades a username/password for a device token. The device
  belongs to that user.
- **Response:** the same object as API-02-19.
- **Status:** `200`; `401` (`Wrong username or password`); `409` when sign-in is
  disabled (pair with a code then); `429` with `Retry-After`.
- Evidence: `downtify/web/routes/auth.py:709-771,774-821`.

#### API-02-21 — `POST /api/auth/ws-ticket`

- **Needs:** `client`.
- **Behaviour:** mints a single-use ticket (60 s) for opening
  `/api/ws?client_id=…&ticket=…`.
- **Response:** `{ticket}`.
- **Status:** `200`; `401` (`Sign in required`) when no user is behind the caller.
- Evidence: `downtify/web/routes/auth.py:824-830`;
  `downtify/auth/core.py:1026,117,1508-1525`.

---

## Compatibility & deviations

- **Token shown once.** Device tokens and Subsonic app passwords MUST be returned
  once and never stored in a readable form; only their hash is kept. Evidence:
  `downtify/web/routes/auth.py:681-683,615-616`;
  `downtify/web/routes/auth.py:774-821`.
- **Session cookie flags.** A browser session MUST be `HttpOnly`, `SameSite=Lax`,
  `Secure` on HTTPS, `path=/`, max-age 30 days. Evidence:
  `downtify/web/routes/auth.py:114-123`.
- **Shared rate limiter.** `POST /api/auth/login` and `POST /api/auth/token` MUST
  share one per-address limiter, so switching between them buys no extra tries.
  Evidence: `downtify/web/routes/auth.py:716-719`.
- **Startup invariant.** `DOWNTIFY_DISABLE_LOCAL_LOGIN` without OIDC MUST abort
  startup with `ValueError`. Evidence: `downtify/web/app.py:909-916`.
- **Cross-site protection.** A cookie-authenticated unsafe request MUST be
  same-origin, else `403` (see the conventions document). Evidence:
  `downtify/auth/core.py:1483-1490`.

## Open questions

- `Q-1` — The exact device-row field set (`list_devices`, `create_device`,
  `get_device`) is not enumerated: `unknown, see downtify/auth/core.py`.
- `Q-2` — The pairing-status response shape (`PairingStore.status`) is not
  restated: `unknown, see downtify/auth/core.py`.
- `Q-3` — The rate-limiter window/limit values for `login`/`pair`/`token` are not
  captured here: `unknown, see downtify/auth/core.py` (the limiter is
  `app_state.state.login_limiter` / `pair_limiter`).
- `Q-4` — The `notice()` payload semantics on an upgraded server are only partly
  captured (see API-02-05): `unknown, see downtify/auth/users.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/auth.py` | 49, 52-53, 80-92, 114-131, 145-266, 272-334, 350-440, 443-531, 537-590, 596-637, 643-672, 675-771, 774-830 |
| `downtify/auth/core.py` | 103-127, 132-134, 184-259, 1005-1013, 1023-1026, 1031, 1084-1085, 1463-1490, 1508-1525, 1535-1546 |
| `downtify/auth/users.py` | 47, 49-53, 59-63, 87-126, 133-142, 145-151, 173-184 |
| `downtify/auth/oidc.py` | 27-80, 83-110, 113-143, 146-199, 211-237, 240-245, 248-259, 311-366 |
| `downtify/core/server_identity.py` | 31-34, 55-130, 133-171 |
| `downtify/core/server_port.py` | 26-31, 40-49, 63-101, 124-136 |
| `downtify/web/app.py` | 883-891, 907-917 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
