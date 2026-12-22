# Target Architecture 04 — Storage: SQLite (default) and PostgreSQL (optional)

> **Status: PROPOSED. Not observed, not approved.** A design opinion for
> `~/Projects/downtify-rust`, not a finding about the existing system.
>
> **Purpose.** This sub-document makes the persistence decision explicit: an
> **embedded SQLite** store (bundled SQLite library, no external server) is the
> default carrier, keeping today's six file-per-store layout and WAL; **PostgreSQL
> stays optional** behind a runtime switch and the same `DATA-00`
> dialect-abstraction responsibility. The rebuild team needs this because
> persistence is the one subsystem whose storage format can silently break a data
> migration from an existing install, so the decision, the layout and the
> invariants must be frozen here.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-401 | Embedded SQLite is the default store (no external DB server) | proposed |
| TA-402 | Two backends behind one runtime switch (connection set → PostgreSQL) | proposed |
| TA-403 | The six file-per-store layout is preserved | proposed |
| TA-404 | WAL mode is preserved | proposed |
| TA-405 | SQLite via a bundled library (`sqlx` `sqlite`, or `rusqlite`/`libsql`); PostgreSQL via `sqlx` | proposed |
| TA-406 | `DATA-00` dialect abstraction is preserved | proposed |
| TA-407 | Versioned migrations and the migration markers | proposed |
| TA-408 | The one-shot SQLite→PostgreSQL migrator is preserved | proposed |
| TA-409 | Connection pooling and the DB config surface are preserved | proposed |
| TA-410 | The `DATA-*` cross-store invariants are preserved | proposed |
| TA-411 | Health semantics: SQLite always healthy; PostgreSQL reachability is the only 503 | proposed |

## Scope

In scope: the backend choice, the file layout, WAL, the dialect abstraction, the
migration machinery and the invariants. Out of scope: the per-store table lists
(owned by `data-contracts.md`), the cache/coordination decision (sub-document 05)
and the connection setup inside the server lifespan (sub-document 06).

## Body

### The storage decision (ta-401, ta-402, ta-405)

**TA-401 — Embedded SQLite is the default.** The rebuild defaults to an embedded
SQLite database with the SQLite library **bundled** into the binary (no system
`libsqlite3` and no external server required). *Rationale:* zero external
dependency, smallest footprint, matches today's default. *Observed baseline:*
SQLite is the default; PostgreSQL requires `DATABASE_URL` or `POSTGRES_*`.
Evidence: `.ai-context/reconstruction/deployment-architecture.md:104-124`.

**TA-402 — Two backends behind one runtime switch.** Exactly one backend is
active, chosen at startup: no connection set → SQLite (default); a connection set
(`DATABASE_URL` / `POSTGRES_*`) → PostgreSQL. *Observed baseline:* "Exactly one
backend is active, chosen at startup." Evidence:
`.ai-context/reconstruction/deployment-architecture.md:104-112`.

**TA-405 — Library choice.** The implementation uses `sqlx` with the `sqlite`
feature for the embedded path (bundled SQLite) and the `postgres` feature for the
optional path, giving one async API over both. The task's alternatives
(`rusqlite`/`libsql`) are acceptable substitutes for the embedded path provided
the file layout, WAL and dialect behaviour are identical (TA-403/404/406);
`libsql` is a drop-in SQLite-compatible fork. *Observed baseline:* the Python
layer uses a dialect-aware wrapper over SQLite and PostgreSQL. Evidence:
`.ai-context/reconstruction/data-contracts.md:7-23`.

### Layout and durability (ta-403, ta-404)

**TA-403 — The six file-per-store layout is preserved.** On SQLite the stores stay
separate files under `DATABASE_DIR`:

| Store | File | `DATA-*` |
| --- | --- | --- |
| Library | `downtify_library.db` | `DATA-01` |
| Monitor | `downtify_monitor.db` | `DATA-02` |
| Auth | `downtify_auth.db` | `DATA-03` |
| Activity | `downtify_activity.db` | `DATA-04` |
| Doctor audio hashes | `doctor/audio_hashes.db` | `DATA-05` |
| Doctor duplicates | `doctor/duplicates.db` | `DATA-05` |

Evidence: `.ai-context/reconstruction/deployment-architecture.md:115-117`,
`.ai-context/reconstruction/data-contracts.md:25-94`.

> The file-per-store layout exists so each store can create its own schema on
> startup and so the stores are independently movable/backup-able. Whether it is
> *externally* load-bearing is recorded as `unknown` in the package — see
> Q-4101. Evidence: `.ai-context/reconstruction/data-contracts.md:23`.

**TA-404 — WAL mode is preserved.** Every SQLite store runs in WAL mode. This is
a durability/concurrency contract, not a preference: it is what lets a reader (a
serving request) proceed while a writer (a loop) commits. The embedded path MUST
enable WAL and MUST NOT silently fall back to the default rollback journal.
Evidence: `.ai-context/reconstruction/deployment-architecture.md:115-117`.

### Dialect abstraction (ta-406)

**TA-406 — The `DATA-00` dialect abstraction is preserved.** A single data-access
layer MUST offer the same responsibilities as the observed one, regardless of
carrier:

1. uniform connection factory with one placeholder syntax for callers;
2. transactions;
3. a pooling strategy;
4. dialect helpers — identity-insert, table/column introspection, date
   arithmetic, case-insensitive equality;
5. a versioned migration runner for the server backend;
6. a one-shot migrator from the file backend.

*Observed baseline:* the package names these six responsibilities explicitly.
Evidence: `.ai-context/reconstruction/data-contracts.md:8-13`. Implementations may
differ (TA-121), but the responsibilities MUST hold for both backends.

### Migrations and markers (ta-407, ta-408)

**TA-407 — Versioned migrations and the migration markers.** PostgreSQL uses
versioned migrations guarded by an advisory lock. Completing a PostgreSQL
migration writes a `MIGRATED_TO_POSTGRES` marker; a mirror `MIGRATED_TO_SQLITE`
marker is checked at startup. A backend/marker mismatch **MUST warn, not
hard-fail**, so a healthy startup is never lost (`DEV-05`). *Observed baseline:*
"a backend/marker mismatch must warn, not silently mix data, and must never
hard-fail a healthy startup". Evidence:
`.ai-context/reconstruction/known-deviations.md:54-64`,
`.ai-context/reconstruction/deployment-architecture.md:118-119`.

**TA-408 — The SQLite→PostgreSQL migrator is preserved.** A one-shot copy from the
file backend to the server backend MUST reproduce the observed semantics:
row-count and checksum verification, and orphan skipping. *Observed baseline:*
documented but not executed (`migrate_sqlite.py`). Evidence:
`.ai-context/reconstruction/data-contracts.md:20`,
`.ai-context/reconstruction/index.md:117`.

### Runtime/config and pooling (ta-409)

**TA-409 — Pooling and config surface are preserved.** The PostgreSQL path honors
the same pool variables (`DB_POOL_MIN` 2, `DB_POOL_MAX` 20, `DB_POOL_TIMEOUT`
10, `DB_SEARCH_PATH`). On SQLite the health check is a no-op (`None`) — only
PostgreSQL gets a `select 1`. *Observed baseline:* `db_target('<name>', dir)`
resolves each logical store; on SQLite `healthcheck()` is `None`. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:120-121`,
`.ai-context/reconstruction/integration-contracts.md:284-292`.

### Invariants the rebuild must preserve (ta-410)

**TA-410 — The `DATA-*` cross-store invariants.** The rebuild MUST preserve:

1. **Content key is the join key** between a file on disk and the catalog;
   choosing a different key (e.g. a path) changes identity and breaks
   reconcile/dedup.
2. **UTC text timestamps** everywhere.
3. **JSON-in-text** for unstructured blobs; keep the same column names if a data
   migration from an existing install is required.
4. **Hash-only secret storage**; no plaintext token storage.
5. **90-day activity retention** and **bounded queue/log sizes** are behaviour,
   not merely config.

Evidence: `.ai-context/reconstruction/data-contracts.md:96-105`.

### Health semantics (ta-411)

**TA-411 — Health semantics.** On the SQLite path the service is always healthy;
the only "unhealthy" condition is an unreachable PostgreSQL backend, answered
`503 database_unavailable`. This is the container `HEALTHCHECK` target, so the
rebuild MUST keep the distinction between "process alive" and "database
reachable". Evidence:
`.ai-context/reconstruction/operational-requirements.md:29-37`.

## Compatibility & deviations

- **Deviation from the observed carrier, not from the contract:** the pre-expansion
  workspace named `sqlx` with both features; this sub-document freezes **SQLite as
  the bundled default** and keeps PostgreSQL optional. No `DATA-*` invariant is
  relaxed (TA-410), and the file layout and WAL are unchanged (TA-403/404).
- The **per-user preferences** boundary is preserved: they live in
  `users.prefs_json` (auth store), not in `settings.json`. The rebuild MUST NOT
  move them. Evidence: `.ai-context/reconstruction/data-contracts.md:94`.
- The non-relational `settings.json` store (`DATA-06`) stays a JSON file with an
  atomic write; it is not moved into SQLite by this decision. Evidence:
  `.ai-context/reconstruction/data-contracts.md:84-94`.

## Open questions

- **Q-4101.** Is the file-per-store SQLite layout externally load-bearing (i.e.
  does any operator or tooling depend on six named files)? Recorded as `unknown`.
  Evidence: `.ai-context/reconstruction/data-contracts.md:23`.
- **Q-4102.** Are the exact `migrate_sqlite.py` copying semantics (orphan
  skipping, checksums) reproducible, or must they be re-derived from a live
  install? Recorded as **not executed** in the package.
  Evidence: `.ai-context/reconstruction/index.md:117`.
- **Q-4103.** Should the rebuild ship `libsql` instead of `sqlx`+bundled SQLite?
  `libsql` adds replication options but is not required by any contract; the
  choice is free provided TA-403/404/406 hold. *unknown* — no operator input.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/data-contracts.md` | 7-23, 25-94, 96-105 |
| `.ai-context/reconstruction/deployment-architecture.md` | 104-124 |
| `.ai-context/reconstruction/integration-contracts.md` | 284-292 |
| `.ai-context/reconstruction/known-deviations.md` | 54-64 |
| `.ai-context/reconstruction/operational-requirements.md` | 29-37 |
| `.ai-context/reconstruction/index.md` | 117 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
