# Database Backends and Topology

> Which database the service runs on and how it is placed. **Capability layer:**
> the service must run correctly against either an embedded file backend
> (default) or a networked backend, chosen at startup, with a versioned schema
> and a one-shot file→server migration. **Technology record:** SQLite files
> (WAL), PostgreSQL with versioned migrations and markers, the pool variables
> and the opt-in Compose profile, plus the disk guard and quotas.
> Evidence: `docs/database.md:1-186`, `docker-compose.yml:42-65`,
> `downtify/core/db/sqlite_utils.py:44`, `downtify/core/db/migrate_sqlite.py:34`.

## Scope

Covers backend selection, the SQLite file set and WAL mode, PostgreSQL
migrations/markers, pool configuration, the Compose PostgreSQL profile, and the
storage quota/disk-guard behaviour. It does **not** cover the logical data
model (see `data-contracts.md`) or the connection advertising under `/rest` (see
`api-contracts/15-subsonic.md`).

## Body

### Capability layer

Exactly one backend is active, chosen at startup. Evidence: `docs/database.md`.

| | SQLite (default) | PostgreSQL |
| --- | --- | --- |
| Trigger | No connection set | `DATABASE_URL` or `POSTGRES_*` set |
| Storage | Six `.db` files under `DATABASE_DIR` | One database, one schema |
| Schema | Each store creates its own on startup | Versioned migrations on startup |
| Best for | Single user / small library | Parallel downloads + monitor + many clients |

### Technology record

Exactly one backend is active, chosen at startup. Evidence: `docs/database.md`.

- SQLite files: `downtify_library.db`, `downtify_monitor.db`, `downtify_auth.db`,
  `downtify_activity.db`, `doctor/audio_hashes.db`, `doctor/duplicates.db`, all in
  WAL mode. Evidence: `docs/database.md:20-31`, `data-contracts.md`,
  `downtify/core/db/sqlite_utils.py:44`.
- Each SQLite file may have `-wal` and `-shm` companions while the server runs.
  Evidence: `docs/database.md:31`.
- PostgreSQL migrations run under a lock; a `MIGRATED_TO_POSTGRES` marker records
  a completed migration. Evidence: `docs/database.md:35,147`,
  `downtify/core/db/migrate_sqlite.py:34`, `data-contracts.md`.
- Migration is read-only on the source, runs in one transaction, verifies row
  counts and a checksum, skips orphan rows, and refuses to run twice without
  `--force`. Evidence: `docs/database.md:141-151`.
- Pool sizing/behaviour via `DB_POOL_MIN` (2), `DB_POOL_MAX` (20),
  `DB_POOL_TIMEOUT` (10), `DB_SEARCH_PATH`. Evidence: `docs/database.md:98-101`.
- **Compose:** PostgreSQL is an **opt-in profile** (`--profile postgres`), always
  paired with `DATABASE_URL`; the `postgres` service owns a named volume
  `pgdata` and its own `pg_isready` healthcheck. Evidence:
  `docker-compose.yml:7-8,25,42-62`.
- Connection precedence when more than one form is set: `DATABASE_URL` →
  `DATABASE_URL_FILE` → `POSTGRES_*`. Evidence: `docs/database.md:84`.
- A server started in SQLite mode while `MIGRATED_TO_POSTGRES` exists logs a
  warning that the SQLite files are stale. Evidence:
  `downtify/web/app.py:618-634`, `docs/database.md:153`.
- `/api/health` reports non-OK only when PostgreSQL is unreachable; SQLite is
  always healthy. Evidence: `downtify/core/db/runtime.py:66-79`,
  `downtify/web/routes/system.py:48-72`.

### Storage quotas and disk guard

- A **disk guard** loop pauses downloads before the volume fills. It samples free
  space of the download and data folders every `CHECK_SECONDS = 30`, pausing when
  free space drops below `min_free_space_gb` (default 5; `0` = off) and resuming
  once every folder has `RESUME_MARGIN_GB = 1` above the limit.
  Evidence: `downtify/web/app.py:777-780`,
  `downtify/downloads/disk_guard.py:8-46`.
- Per-user **storage quotas** gate writes in per-user library mode.
  Evidence: `security-requirements.md` SEC-15, `authorization-model.md`
  SEC-AUTH-11.

### DEP records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `DEP-20` | SQLite (default) stores six `.db` files under `DATABASE_DIR`, each store creating its own schema on startup. | observed / documented | `docs/database.md:18-31`, `data-contracts.md` |
| `DEP-21` | PostgreSQL is selected by `DATABASE_URL`/`DATABASE_URL_FILE`/`POSTGRES_HOST`, one database for everything, schema created by versioned migrations on startup. | documented | `docs/database.md:7,33-56` |
| `DEP-22` | Every SQLite file runs in WAL mode (`PRAGMA journal_mode=WAL`). | observed | `downtify/core/db/sqlite_utils.py:44`, `docs/database.md:31` |
| `DEP-23` | Migration + marker mechanics: migrations run under a lock; a `MIGRATED_TO_POSTGRES` marker records completion; SQLite mode with the marker warns the files are stale. | observed / documented | `downtify/core/db/migrate_sqlite.py:34`, `downtify/web/app.py:618-634`, `docs/database.md:35,147,153` |
| `DEP-24` | Pool configuration: `DB_POOL_MIN` (2), `DB_POOL_MAX` (20), `DB_POOL_TIMEOUT` (10), `DB_SEARCH_PATH`. | documented | `docs/database.md:98-101` |
| `DEP-25` | PostgreSQL ships as an opt-in Compose profile (`--profile postgres`) with named volume `pgdata` and a `pg_isready` healthcheck. | observed | `docker-compose.yml:42-65` |
| `DEP-26` | PROPOSED (not observed): the Rust rebuild defaults to **embedded SQLite (bundled)** and MAY add an **optional Valkey** service for caching/coordination — a deliberate deviation from the observed one-container/no-sidecars topology. | proposed | this document (decision); observed topology `docker-compose.yml:1-65` |
| `DEP-27` | A disk guard pauses downloads before the volume fills; per-user storage quotas gate writes. | observed | `downtify/downloads/disk_guard.py:8-46`, `downtify/web/app.py:777-780`, `security-requirements.md` SEC-15 |

### PROPOSED topology decision (labelled, not observed)

The observed topology is **one container, no sidecars** (see the index topology
summary and `target-architecture.md` §1). The rebuild **PROPOSES**:

- **Default: embedded SQLite (bundled).** The rebuild compiles SQLite into the
  binary and uses it by default — preserving the observed "SQLite is the default
  backend" behaviour (`docs/database.md:7`) while removing the external
  Postgres dependency for the common case.
- **Optional: Valkey.** The rebuild **MAY** add an optional Valkey service for
  caching/coordination, enabled only by explicit configuration. This is a
  **deliberate deviation** from the observed "one container, no sidecars"
  deployment; when Valkey is absent, behaviour must match the observed
  in-process model.

Neither proposal contradicts the observed facts: the observed default is still
SQLite, and PostgreSQL remains available. The Valkey service is additive and
optional; the observed single-container image must remain a valid deployment
without it. Evidence for the observed baseline: `docker-compose.yml:1-65`,
`docs/database.md:7-16`.

## Compatibility & deviations

- **Rebuild requirement:** both backends must remain selectable and behave the
  same at the contract level (same groups, same ownership/identity/invariants);
  keep the migration marker semantics and the "SQLite always healthy, PG 503 when
  down" health behaviour. Evidence: `docs/database.md:7-16`,
  `downtify/core/db/runtime.py:66-79`.
- **Deviation (PROPOSED):** embedded-SQLite default and optional Valkey — see
  DEP-26. This is a rebuild-target decision, not an observed property.
- `MIGRATED_TO_SQLITE` marker semantics (a mirror of the PostgreSQL marker) are
  referenced at startup but its writer was not traced. Class: unknown.
  Evidence: `downtify/web/app.py:618,640`, original `deployment-architecture.md`
  Unknowns.

## Open questions

- `Q-12` — Who writes `MIGRATED_TO_SQLITE`, and what exactly is its semantics?
  Class: unknown. Evidence: `downtify/web/app.py:618-640`.
- `Q-13` — Under PostgreSQL contention, are the pool defaults (2/20/10) the
  correct sizing for the documented "many clients" case? Behaviour was read
  statically, not measured. Class: unknown. Evidence: `docs/database.md:98-100`.
- `Q-14` — If the rebuild bundles SQLite, does any consumer depend on the six
  separate files existing on disk? The file-per-store layout's external
  load-bearing status is marked `unknown`. Class: unknown.
  Evidence: `data-contracts.md` DATA-00 Boundary.
- `Q-15` — For the PROPOSED optional Valkey service, what caching/coordination
  responsibilities would move off-process, and how is it disabled to preserve
  the observed single-container behaviour? Class: unknown (design TBD).
  Evidence: DEP-26 (proposal).

## Evidence index

| Reference | What it supports |
| --- | --- |
| `docs/database.md:1-186` | full DB documentation |
| `docs/database.md:18-31` | SQLite file set + WAL |
| `docs/database.md:33-56` | PostgreSQL connection forms |
| `docs/database.md:98-101` | pool variables |
| `docs/database.md:141-153` | migration + marker semantics |
| `docker-compose.yml:42-65` | opt-in postgres profile + pgdata |
| `downtify/core/db/sqlite_utils.py:44` | `PRAGMA journal_mode=WAL` |
| `downtify/core/db/migrate_sqlite.py:34` | `MIGRATED_TO_POSTGRES` |
| `downtify/web/app.py:618-640,777-780` | SQLite-marker warning, disk guard spawn |
| `downtify/web/routes/system.py:48-72`, `downtify/core/db/runtime.py:66-79` | health contract |
| `downtify/downloads/disk_guard.py:8-46` | disk guard cadence/thresholds |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
