# Startup and database failures

> **Purpose.** This document records what the rebuilt backend must do when the
> **database is unavailable**, when a **migration fails or is mis-run**, how the
> **health endpoint** distinguishes process-liveness from database-reachability,
> and how the server **recovers from a restart in the middle of an operation**.
> It states the observable outcome (health status, startup stop, resume) and the
> concrete mechanic with evidence.
>
> Two halves. **Capability layer:** the operator-visible result (a `503` health
> status, a refused startup, resumed work). **Technology record:** the probe,
> migration and startup-ordering mechanics. Behaviour only.

## Scope

- **In scope:** the persistence boundary's failure modes (`../data-contracts.md`
  DATA-00, `INT-20`); the health endpoint and the container probe; migration
  failure and the migration markers; PostgreSQL-unreachable semantics; the
  startup ordering that resumes interrupted work (queue, upgrades) and the
  non-fatal startup steps.
- **Out of scope:** the download/upgrade logic being resumed (see
  `02-library-and-download-failures.md`); auth startup invariants (see
  `FAIL-309`); the general model (see `01-failure-model-and-degradation.md`).

---

## Half 1 — Capability layer

- The **health endpoint** reports "process up" normally and reports
  `database_unavailable` **only** when a configured PostgreSQL backend cannot be
  reached; SQLite is always healthy.
- A **migration failure** leaves PostgreSQL untouched (one transaction).
- A **backend/marker mismatch** warns and keeps running; it never hard-loses
  availability.
- A **restart mid-operation** resumes the interrupted work rather than corrupting.

## Half 2 — Technology record

### Database-unavailable semantics

- **FAIL-401 — PostgreSQL unreachable.** `GET /api/health` returns `503` with
  `{"status": "database_unavailable"}` **only** when the database runtime's
  `healthcheck()` returns exactly `False` (a configured PostgreSQL server that
  cannot be reached — a `select 1` liveness). Evidence:
  `downtify/core/db/runtime.py:66-79`, `downtify/core/db/core.py:313-319`;
  `downtify/web/routes/system.py:48-72`; `docs/database.md:178-186`.
- **FAIL-402 — SQLite is always healthy.** On SQLite `healthcheck()` returns
  `None` and the answer stays `200`; the check never fails because of the
  database. Evidence: `downtify/core/db/runtime.py:66-79`;
  `docs/database.md:186`.
- **FAIL-403 — The health endpoint is a database probe, not a liveness ping.**
  The probe deliberately does **not** gate on downloader/monitor readiness; it is
  the container `HEALTHCHECK` target (`wget` to `/api/health`, every 30 s, 5 s
  timeout, 20 s start period, 3 retries). `DOWNTIFY_HEALTHCHECK=0` makes the probe
  always report healthy without touching the server. Evidence:
  `healthcheck.sh:8-15`; `Dockerfile:101-102`;
  `../operational-requirements.md` OPS-03; `../deployment-architecture.md`
  ("Health check").

### Migration failures and markers

- **FAIL-404 — A migration fails.** All tables are copied in **one transaction**;
  if anything fails it is rolled back and PostgreSQL is left as it was. Evidence:
  `docs/database.md:144`.
- **FAIL-405 — A migration verification mismatch.** For each table the migration
  compares **row counts and a checksum** over the primary key (or every column
  when there is none); the command **exits `1`** when any table fails (and `0` when
  all pass). Rows with missing foreign keys (orphans) are skipped and counted, not
  fatal. Evidence: `docs/database.md:138,145-146`.
- **FAIL-406 — The migration is run twice.** It **refuses** to run when the marker
  `MIGRATED_TO_POSTGRES` already exists or the target already has rows; `--force`
  repeats the copy but **empties the PostgreSQL tables first**. Evidence:
  `docs/database.md:147,149-151`.
- **FAIL-407 — A backend/marker mismatch.** Starting on SQLite after a completed
  migration (marker present, no PostgreSQL connection set) **warns that the SQLite
  files are stale but keeps running**; a mirror `MIGRATED_TO_SQLITE` marker is also
  checked at startup. **Rebuild rule:** warn, never hard-fail a healthy startup, and
  never silently mix data. Evidence: `downtify/web/app.py:618-640`;
  `../known-deviations.md` DEV-05.
- **FAIL-408 — PostgreSQL connection parts misconfigured.** Setting a variable and
  its `_FILE` variant, or an unreadable `_FILE`, stops startup and **names the
  variable, never its value**. Evidence: `docs/database.md:56`.

### Startup resumption and non-fatal steps

Startup runs a fixed, ordered sequence; the resumption steps are each independent
and **non-fatal** (`FAIL-003`). Evidence:
`../deployment-architecture.md` ("Startup sequence");
`downtify/web/app.py:642-870`.

- **FAIL-409 — Restart mid-operation resumes in order.** Library upgrade (skipped
  in library-only mode), then the download queue, then the YouTube upgrade are
  resumed in that order; the reconcile log is seeded **before** the sweep starts so
  its first result is not lost. Evidence: `downtify/web/app.py:660-663,846-869`.
- **FAIL-410 — Ownership backfill fails.** A first-run ownership migration that
  fails is logged ("will retry on next start") and does **not** stop the server.
  Evidence: `downtify/web/app.py:684-690`.
- **FAIL-411 — The liked-songs playlist file is missing.** It is rewritten at
  startup if missing. Evidence: `downtify/web/app.py:840-844`.
- **FAIL-412 — The port is locked or in use.** `PUT /api/server/port` is refused
  `409` when the port is set by the environment/command line, or is already in use;
  a saved change applies on restart. Evidence:
  `downtify/web/routes/auth.py:226-266`; `downtify/core/server_port.py:40-49,87-97`;
  `../known-deviations.md` DEV-07.
- **FAIL-413 — The business database is fine but a warm listing is missing.** See
  `FAIL-118` (doc 02): a missing warm cache only delays the first listing.
- **FAIL-414 — Shutdown.** On shutdown the app clears the maintenance coordinator
  and gate, stops the mDNS announcer, shuts down spawned resources (closing
  WebSockets) and then closes the database runtime — a defined order so a restart
  does not strand state. Evidence: `downtify/web/app.py:872-881`;
  `../operational-requirements.md` OPS-17.

### Cross-store invariants preserved through a failure

A rebuild MUST keep the invariants that make resumption safe: the **content key**
(not a path) is the join key; timestamps are UTC text; secrets are hash-only;
activity is retained 90 days. Evidence: `../data-contracts.md` ("Cross-store
invariants").

---

## Compatibility & deviations

- **`503` is narrow.** `/api/health` reports `503` only for an unreachable
  database, never for a slow downloader or monitor. Evidence:
  `downtify/web/routes/system.py:58-72`; `../operational-requirements.md` OPS-03.
- **Warn, do not fail, on a backend/marker mismatch** (`DEV-05`). Evidence:
  `downtify/web/app.py:618-640`.
- **One transaction for a migration.** A partial copy MUST NOT be committed.
  Evidence: `docs/database.md:144`.
- **The two-volume split is a contract.** A rebuild MUST NOT write state into the
  image layer; `/data` is the only stateful location. Evidence:
  `../deployment-architecture.md` ("Volumes and filesystem contract").

## Open questions

- `Q-1` — **PostgreSQL behaviour under contention** was read statically only; no
  runtime evidence. `unknown, see ../index.md` (Open unknowns #1).
- `Q-2` — **Migration fidelity** (`migrate_sqlite.py` orphan skipping / checksums)
  was documented, not executed. `unknown, see ../index.md` (Open unknowns #5).
- `Q-3` — **`MIGRATED_TO_SQLITE` marker writer** was seen referenced at startup
  but its writer was not traced. `unknown, see ../deployment-architecture.md`.
- `Q-4` — **Pool exhaustion behaviour** (`DB_POOL_TIMEOUT = 10`) at steady state
  under heavy load was not traced. `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/core/db/runtime.py` | 66-79 |
| `downtify/core/db/core.py` | 313-319 |
| `downtify/web/routes/system.py` | 48-72 |
| `downtify/web/app.py` | 618-640, 642-870, 660-663, 684-690, 840-869, 872-881 |
| `downtify/web/routes/auth.py` | 226-266 |
| `downtify/core/server_port.py` | 40-49, 87-97 |
| `healthcheck.sh` | 8-15 |
| `Dockerfile` | 101-102 |
| `docs/database.md` | 56, 138-153, 178-186 |
| `../data-contracts.md` | DATA-00, DATA-06 |
| `../operational-requirements.md` | OPS-02, OPS-03, OPS-17 |
| `../deployment-architecture.md` | Startup sequence, Health check, Volumes |

Classification: observed; `unknown` for `Q-1`…`Q-4`.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
