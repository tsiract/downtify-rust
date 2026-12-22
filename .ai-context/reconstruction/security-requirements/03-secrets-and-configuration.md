# Secrets and Configuration

> **Purpose.** Where every secret lives, and the rule a rebuild MUST keep: no
> secret is stored in plaintext in user-readable configuration, in an export, or
> in a backup; operational secrets live in their own files under the state volume
> and may be supplied through Docker/Podman `*_FILE` secrets rather than inline
> environment variables.
>
> **Capability layer:** segregation of secret material from user-visible config,
> and a standard way to inject secrets at run time. **Technology record:** the
> concrete secret file names and locations, the `settings.json` boundary, the
> `*_FILE` mechanism, the `.env` loader, and the diagnostic-export scrubbing.
>
> Evidence: `downtify/web/app.py`, `downtify/core/db/config.py`,
> `downtify/core/paths.py`, `downtify/core/diagnostics.py`,
> `downtify/subsonic/credentials.py`, `downtify/metadata/acoustid.py`,
> `downtify/integrations/notifications.py`, `downtify/integrations/listenbrainz.py`,
> `downtify/sources/deemix.py`, `downtify/integrations/check.py`,
> `downtify/web/routes/acoustid.py`, `downtify/web/routes/diagnostics.py`.

## Scope

In scope: which secrets exist, where each is stored, the `settings.json`
boundary, the `*_FILE` secret mechanism, the `.env` loader, file permissions, and
how secrets stay out of the diagnostic export and backups. Out of scope: log
redaction (see `05-redaction-audit-and-logging.md`) and the dangerous-mode
startup guards (recorded here as `SEC-14`, which is a configuration posture).

## Records in this file

| Sub-id | Record | Class |
| --- | --- | --- |
| `SEC-11` | Secrets never reach settings, backups or logs | observed |
| `SEC-11a` | Operational secrets are separate files under the state volume (`.auth_secret`, `.subsonic_secret`, `.acoustid_key`) | observed |
| `SEC-11b` | Channel/account secrets live in their own JSON files (`notifications.json`, `listenbrainz.json`); the page learns only whether each is set | observed |
| `SEC-11c` | The Deemix **ARL is never stored**; embedded credentials in a base URL are rejected | observed |
| `SEC-11d` | Integration test results never echo exception text (which can carry a URL with a token) | observed |
| `SEC-11e` | Secrets are stripped from the diagnostic export (by name, by shape, and by live value) | observed |
| `SEC-11f` | Secret/key files are created with owner-only permissions (`0600`) | observed |
| `SEC-11g` | Secrets may be supplied via `*_FILE` (Docker/Podman secret) instead of inline env | observed |
| `SEC-14` | Dangerous "no auth" mode is explicit and warned; disabling local login without OIDC fails startup | observed |

`SEC-11` and `SEC-14` are preserved unchanged; the sub-ids are new and additive.

## Body

### The no-plaintext rule (`SEC-11`)

Secrets are segregated from the user-readable config that `GET /api/settings`
returns and that backups include. Evidence: `downtify/web/app.py:581-615,902-905`,
`downtify/web/routes/settings.py:208-210`.

| Secret | Location | Shown to the page as | Evidence |
| --- | --- | --- | --- |
| Auth signing key (URL signatures) | `<data>/.auth_secret` (32 random bytes, `0600`) | never | `downtify/auth/core.py:890-924` |
| Subsonic sealing key | `<data>/.subsonic_secret` (32 bytes, `0600`) | never | `downtify/subsonic/credentials.py:73-91`, `downtify/web/app.py:903-906` |
| AcoustID application key | `<data>/.acoustid_key` (`0600`) | only the last four characters (`key_hint`) | `downtify/web/routes/acoustid.py:30,49-53`, `downtify/metadata/acoustid.py:105-131` |
| Notification webhooks/tokens | `notifications.json` (beside `settings.json`, `0600`) | only whether each is set | `downtify/integrations/notifications.py:1-7,48,768` |
| ListenBrainz user tokens | `listenbrainz.json`, per account (`0600`) | only the last four characters | `downtify/integrations/listenbrainz.py:18,280-297` |
| YouTube cookies jar | `<data>/cookies.txt` (`0600`) | only whether it is loaded/locked | `downtify/sources/ytdlp/cookies.py:215,352`, `downtify/web/routes/settings.py:129-173` |
| Deemix ARL | **not stored**; read from `DOWNTIFY_DEEMIX_ARL_FILE` only when opening a session | never | `downtify/sources/deemix.py:34-60,100-121` |
| PostgreSQL password | env / `*_FILE` only | never | `downtify/core/db/config.py:52-108` |

**Rebuild obligation.** Secret material MUST be segregated from user-readable
config and from any export/log path; a rebuild MUST NOT introduce plaintext
secret storage in `settings.json` or backups. *Class: observed.*

### The `*_FILE` secret mechanism (`SEC-11g`)

For any variable `NAME`, the value may be given inline (`NAME`) **or** as a path in
`NAME_FILE` whose (trailing-newline-stripped) contents are the value; setting both
is an error, and the value is never echoed in an error message. This is the
Docker/Podman secrets path and applies to `DATABASE_URL` and each
`POSTGRES_*` (host/port/user/password/db). Evidence:
`downtify/core/db/config.py:52-76,111-129`.

**Rebuild obligation.** A rebuild MUST accept secrets as files as well as inline
env, MUST reject setting both, and MUST NOT put a secret value in an error/log
message. *Class: observed.*

### `.env` loading

A `.env` file next to the server fills unset variables before any path is read
("fills in what the environment leaves unset"). Evidence:
`downtify/core/paths.py:14-16`. `.env.example` documents the public,
non-secret surface (dirs, port, proxy, TZ, sync time, PG password) and warns that
`POSTGRES_PASSWORD` must be changed when exposed. Evidence: `.env.example:1-23`.

### Keep secrets out of the export (`SEC-11e`)

`GET /api/diagnostics/export` (admin) builds one plain-text report and removes
secrets **three times over**: by field name, by value shape (emails, webhook
links, `user:password@` links, `api_key=…`), and by removing the actual live
secret values wherever they appear (including log lines). It also reads two
secret sources outside settings — the AcoustID key and the Deemix ARL file — so
they can be removed from the text. Kept on purpose: server addresses, user names,
folder paths, and song/artist/playlist names. The response carries
`Cache-Control: no-store`. Evidence: `downtify/core/diagnostics.py:1-22,52-100,
125-227,433-478`, `downtify/web/routes/diagnostics.py:31-99`.

**Rebuild obligation.** Any "export diagnostics" path MUST scrub secrets by name,
by shape, and by live value, and MUST NOT be cached. *Class: observed.*

### Integration checks never echo tokens (`SEC-11d`)

The slskd / Navidrome / Deemix / proxy test endpoints return a structured result
(`{id, status, code, detail}`) where `detail` is only a short fact (a path, a
state name, an HTTP status). Nothing from an exception message is passed on
because `httpx` puts the request URL in it and a Subsonic URL carries a login
token; a failed check logs only `type(exc).__name__`. Evidence:
`downtify/integrations/check.py:1-14,69-88,118-125,271-286`,
`downtify/web/routes/settings.py:576-623`.

**Rebuild obligation.** A connectivity test MUST NOT echo exception text.
*Class: observed.*

### Dangerous modes are explicit (`SEC-14`)

- `DOWNTIFY_DISABLE_AUTH=true` (anyone who can reach the server acts as the first
  admin) logs a **clear warning** at startup; auth-disabled is a deliberate,
  logged operator choice. Evidence: `downtify/web/app.py:603-609`,
  `downtify/auth/core.py:42-45,1373-1391`.
- Disabling local login without an OIDC provider configured **fails startup** with
  `ValueError`. Evidence: `downtify/web/app.py:907-917`.

**Rebuild obligation.** A "no auth" posture MUST be deliberate and logged, never a
silent default; an unsupported login configuration MUST fail closed at startup.
*Class: observed.*

## Compatibility & deviations

- `settings.json` is the *only* UI-editable config that is returned by the API and
  included in backups; a rebuild MUST keep secrets out of it. Evidence:
  `downtify/web/routes/settings.py:208-210`, `../data-contracts.md` (DATA-06).
- The Deemix ARL is deliberately **not** a setting: only the file path
  (`DOWNTIFY_DEEMIX_ARL_FILE`) is known and it is read on demand. A rebuild MUST
  NOT add an ARL setting. Evidence: `downtify/sources/deemix.py:34-60,105-121`.
- A `.env` fills unset variables only (never overrides the container environment).
  Evidence: `downtify/core/paths.py:14-16`.

## Open questions

- **Q-06** — Are all secret-bearing files (`notifications.json`,
  `listenbrainz.json`, `cookies.txt`) always written with `0600`, or only on the
  atomic-write path? `os.chmod` was seen for several; a deployment with a
  restrictive `UMASK` could differ. Class: inferred. Evidence:
  `downtify/integrations/notifications.py:768`,
  `downtify/integrations/listenbrainz.py:285`,
  `downtify/sources/ytdlp/cookies.py:215,352`.
- **Q-07** — Whether the `POSTGRES_PASSWORD` compose default (`downtify`) is
  actively refused or only warned when it reaches a non-localhost host. Class:
  unknown. Evidence: `.env.example:21-23`.
- **Q-08** — Whether any secret is ever written to the activity store
  (`downtify_activity.db`). The activity `detail` is documented as names-only for
  settings changes. Class: observed (settings path only). Evidence:
  `downtify/web/routes/settings.py:552-563`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/web/app.py:581-615` | auth store + secret file paths; require-sign-in warning |
| `downtify/web/app.py:902-917` | subsonic secret, OIDC/local-login startup guard |
| `downtify/core/db/config.py:52-129` | `*_FILE` mechanism + PostgreSQL URL |
| `downtify/core/paths.py:14-16` | `.env` load |
| `downtify/core/diagnostics.py:52-100,125-227,433-478` | export scrubbing (3 passes) |
| `downtify/web/routes/diagnostics.py:31-99` | extra secret sources + `no-store` |
| `downtify/subsonic/credentials.py:73-91` | sealing key file (`0600`) |
| `downtify/metadata/acoustid.py:105-131` | AcoustID key store (`0600`) |
| `downtify/integrations/notifications.py:1-7,48` | `notifications.json` boundary |
| `downtify/integrations/listenbrainz.py:18,280-297` | `listenbrainz.json` + token hint |
| `downtify/sources/deemix.py:34-60,100-121` | ARL never stored; embedded creds rejected |
| `downtify/integrations/check.py:69-88` | test failures never echo exception text |
| `.env.example:1-23` | public config surface |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
