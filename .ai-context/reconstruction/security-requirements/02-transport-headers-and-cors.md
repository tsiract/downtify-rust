# Transport, Headers and CORS

> **Purpose.** What a rebuild must guarantee at the HTTP transport layer: the
> cookie the browser carries is unreadable from script and is scoped so it is not
> sent cross-site on unsafe requests; cross-origin calls are answered but never
> with credentials; responses that carry credentials are not cached by
> intermediaries; and a denied request says so in a standard way.
>
> **Capability layer:** browser-credential protection and cross-origin policy.
> **Technology record:** the concrete cookie attributes, the CORS middleware
> configuration, gzip and ETag/`private` caching behaviour, and the
> `WWW-Authenticate` header.
>
> Evidence: `downtify/web/app.py`, `downtify/web/routes/auth.py`,
> `downtify/auth/core.py`.

## Scope

In scope: the session-cookie attributes and lifetime interaction with transport,
the CORS policy, response caching/compression headers on credential-bearing
responses, and the `WWW-Authenticate` challenge. Out of scope: the middleware's
authentication/authorization decision (see `01-authentication-security.md` and
`../authorization-model.md`) and where secrets are kept (see
`03-secrets-and-configuration.md`). The cookie `SameSite`/`Secure` finding also
appears in `06-unknowns-and-open-risks.md` (`SEC-18a`), where the previously-open
question is closed.

## Records in this file

| Sub-id | Record | Class |
| --- | --- | --- |
| `SEC-03` | The session cookie is HttpOnly and slides (30-day life, hourly touch) | observed |
| `SEC-03a` | The session cookie is `SameSite=Lax`, `Path=/`, and `Secure` only when the request is HTTPS | observed |
| `SEC-10` | CORS allows any origin but `allow_credentials=False`; apps auth by token header | observed |
| `SEC-10a` | Cross-origin callers may read only a fixed set of range/cache headers | observed |

`SEC-03` and `SEC-10` are preserved unchanged; `SEC-03a`/`SEC-10a` are new,
additive, and close the cookie-attribute gap that the single-file version had
marked `unknown` in `SEC-18`.

## Body

### Session cookie (`SEC-03`, `SEC-03a`)

The web session cookie `downtify_session` is set with:

- `HttpOnly` — not readable from script;
- `Path=/`;
- `SameSite=Lax` — see the residual note below;
- `Secure` **only when the request is HTTPS** — determined from the URL scheme,
  or from `X-Forwarded-Proto: https` **and only when the TCP peer is a trusted
  proxy**;
- `max_age` = 30 days, matching the sliding session (`SEC-AUTH-04`).

The session's life is 30 days after last use, with the expiry pushed back at most
hourly. Evidence: `downtify/auth/core.py:103-113`,
`downtify/web/routes/auth.py:95-123`. The OIDC **state** cookie uses the same
attributes (`HttpOnly`, `SameSite=Lax`, `Secure=conditional`, `Path=/api/auth/oidc`,
600 s). Evidence: `downtify/web/routes/auth.py:52-53,368-376`.

**Rebuild obligation.** The browser session cookie MUST be `HttpOnly` and MUST
slide on use; the OIDC state cookie MUST round-trip with the same protections.
*Class: observed (previously `unknown` for `SameSite`/`Secure`; now documented
from `downtify/web/routes/auth.py:114-123,368-376`).*

**Residual risk.** Because `Secure` is set only when the server believes the
request is HTTPS, a deployment that terminates TLS in front of Downtify **without**
listing that proxy in `DOWNTIFY_TRUSTED_PROXIES` will issue a session cookie with
no `Secure` attribute (and a worker that believes `X-Forwarded-Proto` from an
untrusted peer would be a spoofing risk, which is why the peer is checked). See
`06-unknowns-and-open-risks.md` (`SEC-18a`) and
`04-network-proxy-and-egress.md` (TLS termination assumption).

### Cross-origin policy (`SEC-10`)

CORS is configured with `allow_origins=['*']`, `allow_credentials=False`,
`allow_methods=['*']`, `allow_headers=['*']`. Because credentials are never sent
across origins, the wildcard origin cannot let another site drive a signed-in
browser; first-party apps authenticate with a token header, not a cross-origin
cookie. The middleware ordering is deliberate: **CORS is outermost**, so it
answers preflights without a credential. Evidence: `downtify/web/app.py:926-944`,
`downtify/web/app.py:894-925`.

Cross-origin callers may read only a fixed set of response headers needed to seek
and range-request a stream: `Accept-Ranges, Content-Length, Content-Range, ETag,
X-Downtify-Transcoded`. Evidence: `downtify/web/app.py:935-943`.

**Rebuild obligation.** The wildcard origin MUST NOT be combined with
`allow_credentials`; apps MUST authenticate with a token header; only the listed
headers MUST be exposed. *Class: observed.*

### Compression and caching on credential-bearing responses

- **gzip:** responses ≥ 1000 bytes are compressed at level 4 (chosen so the work
  on the event loop stays small). Evidence: `downtify/web/app.py:957-960`.
- **ETag / `304`:** a fixed set of JSON list endpoints (`/tracks`, `/playlists`,
  `/api/library/albums`, `/api/library/artists`, `/api/library/summary`) emits an
  `ETag` and may answer `304`. The ETag middleware sits **inside** the compression
  middleware, so a `304` skips compression. Evidence: `downtify/web/app.py:945-956`.
- **`private` / `no-store` on sensitive responses:** the auth-denied response is
  sent with `cache-control: no-store`; the diagnostics export (settings + logs) is
  sent with `Cache-Control: no-store`. Evidence: `downtify/auth/core.py:1540-1546`,
  `downtify/web/routes/diagnostics.py:93-99`.

**Rebuild obligation.** Compressed/`ETag`'d listings MUST NOT be shared across
credential boundaries; a response that carries credentials or settings/logs MUST
carry `no-store`. *Class: observed.*

### `WWW-Authenticate` challenge

A `401` denial includes `WWW-Authenticate: Bearer realm="Downtify"`; the denied
HTTP body is `{"detail": "..."}` with the reason (e.g. "Invalid or revoked
token", "Sign in required"). A WebSocket denial before `accept()` is answered as
HTTP `401`/`403` by the server. Evidence: `downtify/auth/core.py:1528-1551`.

**Rebuild obligation.** A `401` MUST present the standard challenge header.
*Class: observed.*

## Compatibility & deviations

- The wildcard-origin + `allow_credentials=False` combination is intentional and
  load-bearing; a rebuild MUST NOT "fix" it by allowing credentials, and MUST NOT
  restrict the origin in a way that breaks same-origin-less apps. Evidence:
  `downtify/web/app.py:926-934`.
- The cookie `SameSite=Lax` (rather than `Strict`) is required so that a top-level
  navigation to a signed-in link still carries the cookie; cookie-authenticated
  **writes** are instead guarded by the same-origin check (`SEC-18b`). Evidence:
  `downtify/web/routes/auth.py:120`, `downtify/auth/core.py:1479-1490`.
- No security-header middleware (`HSTS`, `X-Frame-Options`, `CSP`,
  `X-Content-Type-Options`, `Referrer-Policy`) was observed; the SPA is mounted
  directly. See `06-unknowns-and-open-risks.md` (`SEC-18c`).

## Open questions

- **Q-04** — Do any stream/transcode responses set `Cache-Control: private`
  explicitly, or is isolation achieved solely by CORS/`no-store` on the denied
  path? Not exhaustively traced. Class: unknown. Evidence:
  `downtify/web/app.py:935-956`.
- **Q-05** — Whether `X-Forwarded-Proto` is the only client-address/proto header
  believed behind a trusted proxy (vs. `Forwarded`) — only `x-forwarded-for` and
  `x-forwarded-proto` were seen. Class: observed (limited). Evidence:
  `downtify/auth/core.py:399-404`, `downtify/web/routes/auth.py:95-104`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/auth/core.py:103-113` | session cookie name, TTL, touch interval |
| `downtify/auth/core.py:1479-1490` | unsafe-method same-origin guard (cookie) |
| `downtify/auth/core.py:1528-1551` | denial response + `WWW-Authenticate` |
| `downtify/web/routes/auth.py:95-123` | `_is_https`, `_set_session` attributes |
| `downtify/web/routes/auth.py:368-376` | OIDC state cookie attributes |
| `downtify/web/app.py:894-960` | middleware ordering, CORS, ETag, gzip |
| `downtify/web/routes/diagnostics.py:93-99` | export `no-store` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
