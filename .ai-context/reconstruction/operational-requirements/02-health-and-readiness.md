# Health and Readiness

> What "healthy" and "ready" mean for the running service, and how an operator
> or an orchestrator observes them. Capability layer: a liveness signal that
> separates "process serving" from "database reachable", plus the startup gate
> that decides when the page may answer. Technology record: `/api/health`, the
> container probe script, the port resolution, and the ordered startup gate.
> Parent: `../operational-requirements.md`. Cross-links:
> `../deployment-architecture.md` (startup sequence, volumes), `../failure-behavior.md`
> (fail-closed rules). Evidence: `downtify/web/routes/system.py:48-83`,
> `healthcheck.sh`, `downtify/web/app.py:642-870`, `downtify/core/server_port.py`.

## Scope

In scope: `/api/health` semantics, the Docker `HEALTHCHECK` probe and its
disable switch, the readiness gate that holds the first request until startup
completes, the resumable startup order, and the listen-port resolution. Out of
scope: the individual loops (`01-background-loops-and-cadences.md`), logging
(`03-logging-and-observability.md`), and the shutdown path
(`06-discovery-and-shutdown.md`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `OPS-03` | `/api/health` is a database probe, not a liveness ping | below |
| `OPS-24` | The container probe and its disable switch | below |
| `OPS-02` | Startup is ready-gated and resumable | below |
| `OPS-14` | The listen port has a defined precedence and is changeable at runtime | below |

`OPS-02`/`03`/`14` are preserved from the pre-expansion file; `OPS-24` is added.

## Body

### OPS-03 — Health endpoint is a database probe, not a liveness ping

`GET /api/health` answers `{"status": "ok", "version": …}` in normal operation.
It returns `503 {"status": "database_unavailable"}` **only** when the PostgreSQL
backend is unreachable; on SQLite `healthcheck()` is `None` and the answer stays
`ok`. Deliberately it does **not** gate on the downloader or monitor database —
those are only set up after startup finishes, so gating on them would report
unhealthy during the normal brief boot window. The handler is a plain `def`, so
FastAPI keeps the PostgreSQL `select 1` off the event loop. The route is
registered `public` (no auth). (observed) Evidence:
`downtify/web/routes/system.py:48-72`, `downtify/core/db/runtime.py:66-79`,
`downtify/auth/core.py:1005`, `api-contracts/01-system-health-and-conventions.md`.

**Requirement.** A rebuild must distinguish "process alive" from "database
reachable" and keep the SQLite path always healthy.

### OPS-24 — The container probe and its disable switch

The container health probe requests `http://127.0.0.1:<port>/api/health` with
`wget`. `HEALTHCHECK` runs every 30 s, 5 s timeout, 20 s start period, 3
retries; the start period exists precisely because `/api/health` is expected to
be briefly unavailable only at the socket level during boot, not to report a
half-started process as unhealthy. The probe port comes from `DOWNTIFY_PORT`,
else the file `/tmp/downtify.port` written at start (which may itself come from
Settings), else `8000`. Setting `DOWNTIFY_HEALTHCHECK=0`/`false`/`no`/`off` makes
the probe always report healthy without touching the server, for an orchestrator
that owns liveness. (observed) Evidence: `Dockerfile:101-102`,
`healthcheck.sh:8-15`, `downtify/core/server_port.py:104-110`.

### OPS-02 — Startup is ready-gated and resumable

The app answers requests only after every pre-`yield` startup step completes; the
sequence and its semantic ordering are recorded in `../deployment-architecture.md`
("Startup sequence"). Restarts must resume interrupted work: download queue,
library upgrade, YouTube upgrade — each independent and **non-fatal** on failure
(each wrapped so an error is logged and the next step runs). The ownership
backfill likewise logs and retries next start rather than failing startup.
(observed) Evidence: `downtify/web/app.py:642-870`, `downtify/web/app.py:684-690`,
`downtify/web/app.py:846-869`.

The catalog warm-up runs on a **daemon thread**, not the event loop, so a slow
listing delays only the first listing, never startup. (observed) Evidence:
`downtify/web/app.py:691-695`.

**Requirement.** Startup must be idempotent and resumable; the ordering
(reconcile log seeded before the sweep, download queue restored before the
YouTube upgrade) is semantic, not cosmetic.

### OPS-14 — The listen port is resolved from a defined precedence and changeable at runtime

Port precedence: `--port` on the command line → `DOWNTIFY_PORT` / `PORT`
environment variable → the port saved in Settings > Server (`port` in
`<data>/server.json`) → `8000`. A changed port applies on restart; Settings can
request an immediate **in-process** restart, where the process stops its server
and `os.execv`s itself, so Docker (tini) and systemd see one process. On start
the chosen port is written to `/tmp/downtify.port` for `healthcheck.sh`. Settings
accepts ports `1024`–`65535` (`MIN_PORT`/`MAX_PORT`); the image drops root, so
lower ports are rejected. (observed) Evidence: `downtify/core/server_port.py:3-11,
26-29,63-84,104-110,118-140`, `downtify/cli.py:174-217,220-254`,
`healthcheck.sh:14`.

## Compatibility & deviations

- `/api/health` is intentionally *not* a readiness probe for background work.
  The only non-OK answer is an unreachable PostgreSQL server. A rebuild that
  gated health on monitor/download stores would contradict this. (observed)
  Evidence: `downtify/web/routes/system.py:48-72`.
- The in-process restart means a "restart" changes no PID; anything that keys on
  a process id (systemd, tini) sees continuity. (observed) Evidence:
  `downtify/cli.py:246-253`, `downtify/core/server_port.py:8-11`.

## Open questions

- **Q-OPS-23:** `MIGRATED_TO_SQLITE` marker semantics (mirror of the PostgreSQL
  marker) were seen referenced at startup but the writer was not traced; it only
  triggers a warning, not a readiness change. Marked **unknown**. Evidence:
  `downtify/web/app.py:618-640`.
- **Q-OPS-24:** Whether an orchestrator exists that relies on container exit
  codes for readiness (beyond the `HEALTHCHECK`) was not determined. Marked
  **unknown**.

## Evidence index

- `downtify/web/routes/system.py:48-83` — `/api/health`, `/api/check_update`.
- `downtify/core/db/runtime.py:66-79` — `healthcheck()` (PG `select 1`, SQLite `None`).
- `healthcheck.sh:1-15` — container probe and its disable switch.
- `Dockerfile:95-104` — volumes, `EXPOSE 8000`, `HEALTHCHECK`.
- `downtify/web/app.py:618-640,642-870` — migrate warning; readiness gate; resumable order.
- `downtify/core/server_port.py:3-140` — port precedence and restart.
- `downtify/cli.py:174-254` — main/watchdog; in-process restart; shutdown cleanup.
- `downtify/auth/core.py:1005` — `/api/health` public.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
