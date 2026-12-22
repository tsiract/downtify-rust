# Unknowns and Open Risks

> **Purpose.** The honest residue: every place the single-file `SEC-*` list was
> marked `unknown`, what was subsequently *closed by source* and what remains
> open, plus the residual risks a rebuild inherits but cannot "fix" without
> changing the product's threat model. Each item states the file checked and the
> impact. Nothing here is claimed exploitable without proof.
>
> **Capability layer:** a truthful risk register so an independent team knows
> where the system relies on the operator or the environment rather than on code.
> **Technology record:** the specific observations (`auth/core.py`,
> `web/routes/auth.py`, `web/app.py`, `auth/users.py`) that bracket each gap.
>
> Evidence: `downtify/auth/core.py`, `downtify/web/routes/auth.py`,
> `downtify/web/app.py`, `downtify/auth/users.py`, `downtify/core/log.py`.

## Scope

In scope: the `SEC-18` records, whether each is now closed or still open, and the
residual risks that follow from deliberate design choices. Out of scope: the
controls themselves (see `01`–`05`) and the deployment packaging gaps
(`../deployment-architecture.md`).

## Records in this file

| Sub-id | Record | Class | Status |
| --- | --- | --- | --- |
| `SEC-18` | Unknown / to confirm (parent record) | unknown | superseded by the sub-ids below |
| `SEC-18a` | Cookie `SameSite`/`Secure` flags | observed | **closed** — `Lax`, `Secure` when HTTPS (`02`) |
| `SEC-18b` | CSRF / same-site protection for cookie writes | observed | **closed** — same-origin guard (`auth/core.py:1479-1490`) |
| `SEC-18c` | Security response headers (`HSTS`, `X-Frame-Options`, `CSP`, …) | unknown | **open** — none observed |
| `SEC-18d` | Default credentials (`admin`/`downtify`) enforcement | observed | **partial** — a suggestion, not a hard block |
| `SEC-18e` | Encryption at rest for the databases | unknown | **open** — none observed |

`SEC-18` is preserved as the parent; the sub-ids are new and additive. A rebuild
MUST resolve `SEC-18a`/`SEC-18b` the same way (they are now requirements) and MUST
make a deliberate decision for `SEC-18c`/`SEC-18d`/`SEC-18e`.

## Body

### `SEC-18a` — Cookie `SameSite`/`Secure` (previously unknown; now observed)

The single-file version knew only that the cookie was `HttpOnly` and left the
other attributes unconfirmed. Source shows the web session cookie is set with
`SameSite=Lax` and `Secure` **when the request is HTTPS**, `Path=/`, 30-day
`max_age`; the OIDC state cookie uses the same attributes. Evidence:
`downtify/web/routes/auth.py:114-123,368-376`; see `02-transport-headers-and-cors.md`.
**Impact of the residual gap:** a TLS-terminating proxy not listed in
`DOWNTIFY_TRUSTED_PROXIES` yields a cookie without `Secure`. See risk `R-01`.

### `SEC-18b` — Same-site / CSRF protection for cookie-authenticated writes (previously unknown; now observed)

The reference `auth/core.py:44-45` pointed at a same-site check whose mechanism was
not traced. The mechanism is in the auth middleware: for a principal whose kind is
`session` or `open` (i.e. a browser cookie), an unsafe method (`_UNSAFE`) or a
WebSocket upgrade is refused with `403 Cross-site request refused` unless the
request is same-origin (`_same_origin`, which uses the trusted-proxy-aware host).
Header-based app principals are unaffected. Evidence:
`downtify/auth/core.py:1279,1479-1490`.

**Rebuild obligation.** Cookie-authenticated state changes MUST be gated on a
same-origin check (independent of the cookie's `SameSite` value). *Class: observed.*

### `SEC-18c` — Security response headers (still open)

No middleware sets `Strict-Transport-Security`, `X-Frame-Options`,
`Content-Security-Policy`, `X-Content-Type-Options` or `Referrer-Policy`; the SPA
is mounted directly and the only added middleware are Traffic, Auth, CORS, ETag
and GZip. Evidence: `downtify/web/app.py:894-960`. **Impact:** the browser is not
given HSTS (HTTPS is not pinned), the app cannot be framed-protected, and there is
no CSP; a rebuild that fronts the app with a reverse proxy may reasonably add
these there instead. File checked: `downtify/web/app.py`. Class: unknown
(absence of a control is not proof of exploitability).

### `SEC-18d` — Default credentials (`admin`/`downtify`) (partial)

A new install creates an admin `admin` with password `downtify`, flagged with a
`default_password` marker so the web app keeps **suggesting** a change; setting a
new password clears the marker. Evidence: `downtify/auth/users.py:12-13,59-60,
274-372,585`. **Impact:** until changed, a reachable instance is open to anyone who
knows the well-known default. Whether any endpoint *hard-blocks* other actions
while the default is in place was not traced — the observed behaviour is a
suggestion/nudge, not an enforcement. File checked: `downtify/auth/users.py`.
Class: observed (suggestion); the "hard block" question is unknown.

### `SEC-18e` — Encryption at rest (still open)

No encryption of the databases/stores was observed; the auth store, activity store
and settings are ordinary files under the data volume, and the operator's
volume-level protection is relied on. Evidence: `downtify/core/log.py:37-53`
(log file path mirrors the data volume); secret files are permission-restricted
(`0600`) rather than encrypted (see `03-secrets-and-configuration.md`,
`SEC-11f`). **Impact:** anyone with the volume has the stores and the secret files.
File checked: `downtify/auth/core.py`, `downtify/auth/users.py`,
`downtify/core/log.py`. Class: unknown (absence).

## Residual risks

Each residual risk names the file(s) checked and the impact. These are inherited
by design; a rebuild SHOULD document its stance rather than silently inherit.

| Id | Risk | File(s) checked | Impact | Cross-ref |
| --- | --- | --- | --- | --- |
| `R-01` | TLS terminated in front of Downtify without listing the proxy in `DOWNTIFY_TRUSTED_PROXIES` | `web/routes/auth.py:95-104`; `auth/core.py:374-404` | Session cookie lacks `Secure`; rate limits keyed on the proxy address | `02` (`SEC-18a`), `04` (`SEC-17f`) |
| `R-02` | LAN discovery (mDNS) on by default | `core/mdns.py:33-86`; `web/app.py:827-837` | Server id/name/version/port advertised to the local network (no secret) | `04` (`SEC-17e`) |
| `R-03` | No security response headers | `web/app.py:894-960` | No HSTS/framing/CSP protection from the app itself | `SEC-18c` |
| `R-04` | Default `admin`/`downtify` credentials | `auth/users.py:59-60,274-372` | Open instance until the password is changed (a nudge, not a block) | `SEC-18d` |
| `R-05` | No encryption at rest | `auth/core.py`, `auth/users.py`, `core/log.py` | Volume access yields stores and secret files | `SEC-18e` |
| `R-06` | Wildcard CORS origin | `web/app.py:926-944` | Mitigated by `allow_credentials=False`; safe only while that stays false | `02` (`SEC-10`) |
| `R-07` | `DOWNTIFY_DISABLE_AUTH=true` grants admin to anyone who can reach the server | `web/app.py:603-609`; `auth/core.py:1373-1391` | Full access by design; warned at startup only | `03` (`SEC-14`) |
| `R-08` | Proxy URL may embed credentials and lives in the process environment | `core/proxy.py:142-148` | Env exposure; only the authority is logged, the URL is not | `04` (`SEC-17a`) |
| `R-09` | Secret files rely on `0600` permissions | `subsonic/credentials.py`; `web/routes/acoustid.py` | A permissive `UMASK`/root access weakens it | `03` (`SEC-11f`, `Q-06`) |

## Compatibility & deviations

- `SEC-18c` (no security headers) and `SEC-18e` (no encryption at rest) are
  deliberate "the environment provides it" postures; a rebuild that adds headers
  or at-rest encryption is a **deviation** and MUST be recorded as such. Evidence:
  `downtify/web/app.py:894-960`, `../deployment-architecture.md:81-90`.
- `SEC-18a`/`SEC-18b` are no longer unknowns and MUST be rebuilt as requirements
  (`01`/`02`). The parent `SEC-18` is retained only as the historical bucket.

## Open questions

- **Q-15** — Whether the default-password marker gates any endpoint (hard block)
  or is purely advisory to the UI. Class: unknown. Evidence:
  `downtify/auth/users.py:180,328-337`.
- **Q-16** — Whether HTTP `Strict-Transport-Security` is set by any image/entry
  path (none seen in the app). Class: unknown. Evidence:
  `downtify/web/app.py:894-960`, `entrypoint.sh`.
- **Q-17** — Whether the auth/activity databases are ever placed on an
  operator-provided encrypted volume by the shipped compose (not seen). Class:
  unknown. Evidence: `docker-compose.yml`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/auth/core.py:1279,1479-1490` | same-origin guard (`SEC-18b`) |
| `downtify/web/routes/auth.py:114-123,368-376` | cookie flags (`SEC-18a`) |
| `downtify/web/app.py:894-960` | middleware set (no security headers) |
| `downtify/auth/users.py:12-13,59-60,274-372,585` | default credentials + marker |
| `downtify/core/log.py:37-53` | data-volume stores (no at-rest encryption seen) |
| `downtify/web/app.py:603-609`; `auth/core.py:1373-1391` | auth-disabled posture |
| `downtify/core/proxy.py:142-148` | proxy env (may embed credentials) |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
