# Authorization Model — index

> **Purpose.** The stable entry point for everything about *who can call what*.
> This file is the index; the detail lives in the numbered sub-documents in
> `authorization-model/`. The single-file version of this document was expanded into
> this folder (same `SEC-AUTH-*` ids) so each area stays readable. Together they let
> an independent rebuild reproduce the ranked scope model, the default-deny route
> table, the two roles, the per-user isolation/quotas, and the separate Subsonic
> credential model — with no access to the source.
>
> A rebuild team must be able to answer "may caller X do Y?" from this folder alone.
> `SEC-AUTH-*` mechanics are referenced by `security-requirements.md`.

Evidence base for the whole folder: `downtify/auth/core.py`, `downtify/auth/users.py`,
`downtify/auth/oidc.py`, `downtify/auth/storage_quota.py`, `downtify/auth/traffic.py`,
`downtify/subsonic/credentials.py`, `downtify/services/{access,ownership,quota,
user_folders}.py`, `downtify/library/{visibility,user_folders,library_only}.py`,
`downtify/web/{app,deps}.py`, `downtify/web/routes/{auth,subsonic,storage_quota}.py`.

## Sub-documents

| File | Covers | `SEC-AUTH-*` ids |
| --- | --- | --- |
| [01-identities-and-credentials.md](authorization-model/01-identities-and-credentials.md) | Identities (anonymous, device, signed URL, WS ticket, browser session, OIDC); credential formats (names only), storage as hashes, lifetimes | `SEC-AUTH-04`, `-04a`, `-04b`, `-05`, `-05a`, `-05b`, `-05c`, `-06`, `-06a`, `-07`, `-07a`, `-09`, `-09a` |
| [02-roles-and-scope-model.md](authorization-model/02-roles-and-scope-model.md) | Scope ladder `public < client < user < admin`; roles; role→scope; `admin`/`user` accounts; library-only mode; `DOWNTIFY_DISABLE_AUTH`; local-login-disabled | `SEC-AUTH-01`, `-03`, `-03a`, `-03b`, `-12`, `-13`, `-13a` |
| [03-route-authorization-table.md](authorization-model/03-route-authorization-table.md) | The full ordered `(methods, path-regex) → scope` rule set; `classify`; the "every registered route must appear" guarantee; first-match-wins/shadowing caveats | `SEC-AUTH-02`, `-02a`, `-02b`, `-02c` |
| [04-per-user-isolation-and-quotas.md](authorization-model/04-per-user-isolation-and-quotas.md) | Shared vs. per-user library; visibility; ownership; per-user folders; storage quotas; traffic counters; isolation guarantees | `SEC-AUTH-10`, `-10a`, `-10b`, `-10c`, `-10d`, `-11`, `-11a`, `-11b` |
| [05-subsonic-authorization.md](authorization-model/05-subsonic-authorization.md) | The separate Subsonic app-password model, its three sign-in modes, its dedicated rate limit, and why `/rest` is `public` | `SEC-AUTH-08`, `-08a`, `-08b`, `-08c` |

Every `SEC-AUTH-*` id from the single-file version is preserved (no renumbering);
`SEC-AUTH-01`…`SEC-AUTH-13` are the parent records and the `-<n><letter>` ids are new
sub-records. The full record text and evidence for each id now live in the
sub-document named above.

## The scope ladder (summary)

Four scopes with a **total order**: `public` (0) `<` `client` (1) `<` `user` (2)
`<` `admin` (3). A principal **holds** exactly one scope; a route **needs** one;
access is granted iff `rank(held) >= rank(needed)`, and an unrecognised scope denies
(fail closed).

- `public` — no credential (sign-in page, health/version, sign-in/pairing, `/rest`).
- `client` — a paired app, a signed URL, or a Subsonic app: read/play the library,
  ask for downloads; cannot change settings/credentials, delete files or manage
  devices.
- `user` — a signed-in browser as a normal user: everything `client` can do, plus
  their own account, preferences, devices and pairing.
- `admin` — everything.

Authority is scope-only: two roles (`admin`, `user`), no per-user permission
overrides. Routes are classified by one ordered table; **anything not listed needs
`admin`** (default-deny), and a test asserts every registered route is classified on
purpose. Full detail: `02-roles-and-scope-model.md`,
`03-route-authorization-table.md`. Evidence: `downtify/auth/core.py:84-99,997-1255`.

## Compatibility and deviations

- The `SEC-AUTH-*` ids are stable and unchanged from the single-file version; the
  `-<n><letter>` sub-ids are new and additive.
- The expansion is **id-preserving**: no id was renumbered, and every record's
  content and evidence were carried into the sub-documents.
- The Subsonic surface is deliberately `public` at the middleware (it checks its own
  credentials and returns Subsonic errors); see `05-subsonic-authorization.md` and
  `../api-contracts/15-subsonic.md` (`API-31`).
- The library is shared by default; per-user isolation (`per_user_library`) and
  per-user folders (`user_folders`) are opt-in and are listing filters, not fetch
  authorization; see `04-per-user-isolation-and-quotas.md`.

## Open questions

- **Q-1** Whether every write path enforces ownership versus relying solely on the
  scope table was not exhaustively verified. See
  `04-per-user-isolation-and-quotas.md`.
- **Q-2** The exact same-site/CSRF mechanism for cookie-authenticated writes was read
  from the middleware's `_same_origin` check only, not traced end to end. See
  `01-identities-and-credentials.md`.
- **Q-3** The Cookie `SameSite`/`Secure` attributes other than the ones read from
  `_set_session`, and `auth/activity.py` / `auth/traffic.py` internals beyond the
  header level, remain `unknown`. See `01-identities-and-credentials.md`,
  `04-per-user-isolation-and-quotas.md`.

## Evidence index

Folder-level evidence: `downtify/auth/core.py`, `downtify/auth/users.py`,
`downtify/web/app.py`. Per-record evidence is listed at the end of each
sub-document, cross-linked to `../security-requirements.md` (`SEC-*`) and
`../api-contracts.md` (`API-*`). Classification: observed.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
