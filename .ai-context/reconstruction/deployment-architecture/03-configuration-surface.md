# Configuration Surface

> How a deployment is configured. **Capability layer:** the environment supplies
> initial defaults and the mounted volumes define a deployment; runtime settings
> the operator changes in the UI persist to a JSON file under the state volume
> and survive restarts, while secrets live outside that file.
> **Technology record:** the full environment-variable table, the `.env` file
> that fills unset variables before paths are read, and `settings.json`.
> Evidence: `.env.example:1-23`, `docker-compose.yml:22-37`, `Dockerfile:46-53`,
> `downtify/core/paths.py:14-16`, `downtify/web/app.py:962-967`,
> `docs/database.md:90-102`.

## Scope

Covers every environment variable that materially changes a deployment, the
`.env` loading rule, and the persistence of UI-edited settings. It does **not**
cover where those paths lead (see `02-volumes-and-filesystem.md`), the database
backend selection mechanics beyond variable names (see
`05-database-backends-and-topology.md`), or the network/proxy behaviour beyond
the variable names (see `06-networking-health-and-discovery.md`).

## Body

### Capability layer

Only two things define a deployment: **environment variables** and the **mounted
volumes**. Evidence: `.env.example`, `docker-compose.yml:22-37`,
`Dockerfile:46-53`.

Settings changed in the UI live in `settings.json` under `/data` and persist
across restarts; the environment provides the initial defaults.
Evidence: `security-requirements.md` SEC-11, `downtify/web/app.py:962-967`.

A `.env` file next to the server fills unset variables before paths are read.
Evidence: `downtify/core/paths.py:14-16`.

Secrets (`<data>/.auth_secret`, `<data>/.subsonic_secret`,
`<data>/.acoustid_key`, `notifications.json`, `listenbrainz.json`) live outside
`settings.json`; Deemix ARL is never stored.
Evidence: `security-requirements.md` SEC-11.

### Technology record — environment variables

| Variable | Default | Effect | Evidence |
| --- | --- | --- | --- |
| `DOWNLOAD_DIR` | `/downloads` | Music library root | `Dockerfile:32` (label), `downtify/core/paths.py:18` |
| `DATABASE_DIR` | `/data` | State root | `downtify/core/paths.py:19`, `docs/database.md:97` |
| `YTDLP_DIR` | `<DATABASE_DIR>/ytdlp` | yt-dlp work area | `downtify/core/paths.py:20-23` |
| `WEB_GUI_LOCATION` | `/downtify/frontend/dist` | SPA bundle path | `downtify/core/paths.py:24`, `.env.example:2` |
| `DOWNTIFY_PORT` / `PORT` | `8000` | Listen port | `downtify/core/server_port.py:26,33`, `.env.example:3` |
| `HOST` | `0.0.0.0` | Bind address default | `downtify/web/app.py:294` |
| `DOWNTIFY_LOG_LEVEL` | `info` | Log verbosity | `Dockerfile:49`, `entrypoint.sh:3` |
| `DOWNTIFY_HEALTHCHECK` | `1` | Enable/disable the container probe | `Dockerfile:50`, `healthcheck.sh:8-10` |
| `DATABASE_URL` / `DATABASE_URL_FILE` | unset (SQLite) | Select PostgreSQL (URL or file) | `docs/database.md:94-95` |
| `POSTGRES_HOST` / `_PORT` / `_USER` / `_PASSWORD` / `_DB` (each also `*_FILE`) | unset | PostgreSQL connection in parts; `POSTGRES_HOST` is the trigger | `docs/database.md:96,49-56` |
| `POSTGRES_PASSWORD` (Compose) | `downtify` | Compose PG password (change when exposed) | `.env.example:23`, `docker-compose.yml:50` |
| `DB_POOL_MIN` | `2` | Pooled connections kept open | `docs/database.md:98` |
| `DB_POOL_MAX` | `20` | Pool size ceiling | `docs/database.md:99` |
| `DB_POOL_TIMEOUT` | `10` | Seconds to wait for a free connection | `docs/database.md:100` |
| `DB_SEARCH_PATH` | unset (`public`) | PostgreSQL schema | `docs/database.md:101` |
| `TZ` | UTC | Local timezone for monitor scheduling | `.env.example:13`, `docs/database.md` |
| `DOWNTIFY_MONITOR_SYNC_TIME` | unset | Wall-clock time for daily+ monitor sync | `.env.example:19`, `operational-requirements.md` OPS-08 |
| `DOWNTIFY_TRASH` | (compose sets `true`) | Enable recoverable deletion | `docker-compose.yml:26` |
| `DOWNTIFY_POLL_INTERVAL` / `_IDLE_INTERVAL` / `_TRANSFERS_TTL` / `_POLL_DEEP_SCAN_EVERY` | `5` / `60` / `3` / `12` | slskd polling cadence | `docker-compose.yml:29-32` |
| `DOWNTIFY_PROXY` / `_STRICT` / `_BYPASS` | unset | Outbound proxy policy | `.env.example:7-9`, `downtify/core/proxy.py:69,83,97` |
| `DOWNTIFY_COOKIES_FILE` | unset | YouTube cookies file | `docker-compose.yml:35` |
| `DOWNTIFY_COOKIES_REFRESH_MINUTES` | `15` | Cookie-refresh interval | `operational-requirements.md` OPS-11 |
| `DOWNTIFY_DISCOVERY` | enabled | mDNS LAN announcement on/off | `downtify/core/mdns.py:38-40` |
| `DOWNTIFY_DISABLE_AUTH` | unset | Air-gapped "no auth" mode (warned) | `security-requirements.md` SEC-14, `downtify/web/app.py:603-609` |
| `DOWNTIFY_DISABLE_LOCAL_LOGIN` | unset | Requires OIDC; else startup fails | `downtify/web/app.py:909-916` |
| `UID` / `GID` / `UMASK` | `1000` / `1000` / `022` | File ownership of written media | `Dockerfile:51-53` |

> `DOWNTIFY_REQUIRE_SIGN_IN` is accepted but ignored with a warning (sign-in is
> always required). Evidence: `downtify/web/app.py:598-602`.

### `.env` loading

A `.env` file next to the server is loaded first ("fills in what the environment
leaves unset"), before `paths.py` reads `DOWNLOAD_DIR`/`DATABASE_DIR`/etc.
Evidence: `downtify/core/paths.py:14-16`.

### `settings.json` persistence

- Loaded from `<DATABASE_DIR>/settings.json` and held in application state.
  Evidence: `downtify/web/app.py:962-964`.
- Merged with a code-defined default set and validated/clamped on load (see
  `data-contracts.md` DATA-06).
- Settings changed in the UI persist across restarts and are returned by
  `GET /api/settings`; secrets never enter this file.
  Evidence: `security-requirements.md` SEC-11, `downtify/web/app.py:962-967`.

### DEP records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `DEP-14` | A deployment is defined by environment variables + mounted volumes; the table above is the full surface. | observed | `.env.example:1-23`, `docker-compose.yml:22-37`, `Dockerfile:46-53` |
| `DEP-15` | A `.env` file fills unset variables before paths are read. | observed | `downtify/core/paths.py:14-16` |
| `DEP-16` | UI-edited settings persist to `<DATABASE_DIR>/settings.json`; secrets live outside it. | observed | `downtify/web/app.py:962-967`, `security-requirements.md` SEC-11 |

## Compatibility & deviations

- **Rebuild requirement:** reproduce the same environment-variable names and
  defaults; keep `.env` precedence (unset-only fill); keep settings in
  `settings.json` under the state volume, with secrets segregated.
  Evidence: `downtify/core/paths.py:14-16`, `security-requirements.md` SEC-11.
- **Deviation:** the SPA path default differs between code and `.env.example`
  (see `02-volumes-and-filesystem.md`). Evidence: `downtify/core/paths.py:24`,
  `.env.example:2`.
- `UID`/`GID`/`UMASK` are listed as the ownership controls but are not applied by
  the shipped entrypoint (see `01-container-image.md` Q-01).

## Open questions

- `Q-07` — Is `HOST` a supported override, or only the code's internal bind
  default? `DEFAULT_HOST = os.getenv('HOST', '0.0.0.0')` is observed, but the
  entrypoint always passes `--host 0.0.0.0`. Class: inferred/unknown.
  Evidence: `downtify/web/app.py:294`, `entrypoint.sh:8`.
- `Q-08` — Are there additional variables read only in code (not listed in
  `.env.example`) that materially affect a deployment? Not exhaustively traced.
  Class: unknown.
- `Q-09` — Does `settings.json` have a schema version and a migration path across
  releases? Not traced here (see `data-contracts.md` DATA-06). Class: unknown.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `.env.example:1-23` | env example (dirs, port, proxy, TZ, sync time, PG password) |
| `docker-compose.yml:22-37` | compose-set env values |
| `Dockerfile:46-53` | baked env defaults |
| `downtify/core/paths.py:14-24` | `.env` load + path vars |
| `downtify/core/server_port.py:26-33` | port vars + default |
| `downtify/core/proxy.py:69,83,97` | proxy vars |
| `downtify/core/mdns.py:38-40` | discovery toggle |
| `downtify/web/app.py:294,598-609,909-916,962-967` | host, auth toggles, settings.json |
| `docs/database.md:90-102` | DB + pool env table |
| `healthcheck.sh:8-10` | healthcheck toggle |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
