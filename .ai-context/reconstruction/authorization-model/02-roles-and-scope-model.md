# Authorization — Roles and Scope Model

> **Purpose.** This document defines the ranked scope ladder a rebuild must
> reproduce, how the two roles (`admin`, `user`) map onto that ladder, and the three
> server-wide modes that change who a request is before the route table is
> consulted: the "library-only" mode, `DOWNTIFY_DISABLE_AUTH`, and
> `DOWNTIFY_DISABLE_LOCAL_LOGIN`. It is the *semantics* of authorization; the
> per-route assignment lives in `03-route-authorization-table.md`.

Stable ids here: `SEC-AUTH-01`, `-03`, `-12`, `-13` plus sub-ids `SEC-AUTH-03a/b`,
`-13a`. All `SEC-AUTH-*` ids are registered in `../authorization-model.md`.

## Scope

In scope: the four-scope total order, the role→scope mapping, the first-run/upgrade
account rules, library-only mode, and auth-disabled / local-login-disabled modes.
Out of scope: the credentials themselves (`01-identities-and-credentials.md`), the
route table (`03-route-authorization-table.md`), and per-user data isolation
(`04-per-user-isolation-and-quotas.md`).

## SEC-AUTH-01 — The ranked scope model

There are four scopes with a **total order**:
`public` (0) `<` `client` (1) `<` `user` (2) `<` `admin` (3). A principal *holds*
exactly one scope; a route *needs* one; access is granted iff `rank(held) >=
rank(needed)`. An unknown scope ranks as 0 for the holder and as 3 for the need
(fail closed).

- `public` — no credential; the sign-in page, health/version, sign-in and pairing
  endpoints, and the Subsonic `/rest` surface (which checks its own credentials).
- `client` — a paired app, a signed URL, or a Subsonic app: read and play the
  library, ask for downloads; **cannot** change settings, credentials, delete files
  or manage devices.
- `user` — a signed-in browser as a normal user: everything `client` can do, plus
  their own account, preferences, devices and pairing.
- `admin` — everything.

Evidence: `downtify/auth/core.py:84-99`, `:8-23`. Verified by the ranking test at
`tests/test_auth.py:682-687`.

**Obligation (MUST):** access decisions MUST be a comparison over this total order,
and an unrecognised scope MUST deny (rank 0 held, rank 3 needed). Evidence:
`downtify/auth/core.py:95-99`.

The scope a principal resolves to (`_device_identity`, `_session_identity`): a
device always holds `client`; a browser session holds `admin` if the user's role is
admin, else `user`. Evidence: `downtify/auth/core.py:1337-1370`.

## SEC-AUTH-03 — Roles

There are two roles, `admin` and `user` (`ROLE_ADMIN = 'admin'`,
`ROLE_USER = 'user'`, `ROLES = (admin, user)`).

- `admin` — every setting, every user, the activity log.
- `user` — listen, search, download, like; in Settings only General, Apps and About,
  and only their own account, preferences and devices.

A user also keeps a small set of self-scoped preferences (theme, locale,
lyrics/video toggles, album-search, public-playlist visibility). Evidence:
`downtify/auth/users.py:1-24,55-76`.

### SEC-AUTH-03a — First run, upgrades and recovery

A new install starts with one admin `admin` / `downtify` (`DEFAULT_USERNAME`,
`DEFAULT_PASSWORD`), flagged as still using the default password
(`default_password`) so the web app keeps suggesting a change. An install upgraded
from a version without accounts gets the same account — or, if it had set the
single sign-in password of the version before, that password (so it keeps working) —
plus a one-time notice on the sign-in page (`UserStore.notice`). Devices paired
before accounts existed are given to the admin. `python main.py auth-reset` restores
`admin` / `downtify` as an admin. Evidence: `downtify/auth/users.py:11-21,55-60,
274-322,324-339,345-372`.

**Obligation (MUST):** the default credentials MUST be flagged so the UI can nudge a
change; they exist by design. Evidence: `downtify/auth/users.py:177-184`.

### SEC-AUTH-03b — Last-admin protection

The last admin cannot be deleted or demoted: `UserStore.update` and
`UserStore.delete` raise `UserError('The last admin must stay an admin' /
'The last admin cannot be deleted')` when a demotion/deletion would leave zero
admins. The OIDC role-mapping path enforces the same rule. Evidence:
`downtify/auth/users.py:541-579,601-615,459-474`.

## SEC-AUTH-12 — "Library only" mode

A server mode that restricts what **remote** callers may do, so a server can expose
only its local library. `library_only_guard` runs on every API router as a
dependency: for a *remote* route it either yields (if the route has a local answer
and the mode is on) or applies `library_only.policy.external(settings)`, which
raises HTTP `409` with a fixed message while the mode is on. `LOCAL_ROUTES` are
exempt. Turning the mode on is refused (`409`) while external work is in flight.
Evidence: `downtify/web/deps.py:28-47`, `downtify/library/library_only.py:16-30,82-129`.

**Obligation (MUST):** library-only mode MUST NOT be a security boundary by itself —
it gates *which* routes may resolve/fetch external music, not who may call them; it
is independent of scope. In particular, streaming a file whose address is known is
not gated by it, and neither is it by visibility. Evidence:
`downtify/library/visibility.py:23-25`, `downtify/services/access.py:118-120`.

The set of remote routes is enumerated by `REMOTE_PREFIXES` + `REMOTE_ACTIONS` +
`LOCAL_ROUTES` and a `remote_route(path, method)` predicate. Evidence:
`downtify/library/library_only.py:19-95`.

## SEC-AUTH-13 — Auth-disabled mode (dangerous, explicit)

`DOWNTIFY_DISABLE_AUTH=true` turns accounts off: nobody signs in, and every request
without a device token acts as **the first admin** (`open_principal` → the oldest
admin, `UserStore.first_admin`). Paired apps, signed URLs and the same-site check
still work. A clear warning is logged at startup. In Subsonic, a request with no
`apiKey`/`u` and no sign-in also becomes the open principal. Evidence:
`downtify/auth/core.py:42-45,1373-1391`, `downtify/web/app.py:603-609`,
`downtify/web/routes/subsonic.py:290-293`.

**Obligation (MUST):** a "no auth" posture MUST be a deliberate, logged operator
choice (a warning is logged), never a silent default. Evidence:
`downtify/web/app.py:603-609`; `SEC-14` in `../security-requirements.md`.

### SEC-AUTH-13a — Local-login-disabled mode

`DOWNTIFY_DISABLE_LOCAL_LOGIN` turns password sign-in off. It **requires** OIDC to
be configured, or startup raises `ValueError`. The sign-in status endpoint reports
`local_login_enabled` accordingly. Evidence: `downtify/web/app.py:907-917`,
`downtify/auth/oidc.py:248`, `downtify/web/routes/auth.py:318-324`.

**Obligation (MUST):** disabling local login without an alternative identity
provider MUST fail startup, not silently lock everyone out. Evidence:
`downtify/web/app.py:913-916`.

## Compatibility and deviations

- There is no third role and no per-user permission override; authorization is
  scope-only plus the identity's own account. Evidence: `downtify/auth/users.py:55-57`.
- `DOWNTIFY_REQUIRE_SIGN_IN` is ignored (sign-in is always required); only
  `DOWNTIFY_DISABLE_AUTH` removes the requirement. Evidence:
  `downtify/web/app.py:598-602`.
- The `user` role sees only its own account/devices; where a route serves
  "everyone's" data (e.g. all watches), it is gated to `admin`. See
  `03-route-authorization-table.md`.

## Open questions

- **Q-01** The precise UI enforcement of the "default password" nudge (hard block vs.
  suggestion) was not traced; recorded as `unknown` in
  `../security-requirements.md` (SEC-18).
- **Q-02** Whether library-only mode has any effect on non-`/api` file routes was not
  separately confirmed; `REMOTE_PREFIXES` are all under `/api`. Marked `unknown`.

## Evidence index

- `downtify/auth/core.py` — scope constants, rank, identity resolution,
  `open_principal`, `auth_disabled_from_env`.
- `downtify/auth/users.py` — roles, defaults, first-run/upgrade/recovery, last-admin.
- `downtify/library/library_only.py` — remote-route predicate and policy.
- `downtify/web/deps.py` — `library_only_guard`, `request_is_admin`,
  `request_user_id`.
- `downtify/web/app.py` — `DOWNTIFY_DISABLE_AUTH` and local-login startup rules.
- `downtify/web/routes/subsonic.py` — open-principal fallback in auth-disabled mode.
- `tests/test_auth.py:682-687` — scope ranking test.
- Classification: observed.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
