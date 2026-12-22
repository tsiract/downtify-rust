# Persistence Abstraction and Backend Choice

> **Purpose.** Define the single data-access layer every store in Downtify sits on,
> so an independent team can rebuild it against either backend without reading the
> source. Two halves: the **capability layer** (the responsibility the layer must
> carry — uniform connections, transactions, dialect helpers, a versioned migration
> runner and a one-shot file-to-server migrator) and the **technology record** (the
> concrete Python package and the two backends that carry it today, with evidence).
> The layer is the *stage*; the stores that use it are specified in the sibling
> documents `01`–`05`.

## Scope

- In scope: the storage-agnostic abstraction `DATA-00`; the choice of default backend;
  the dialect helpers, migration runner, runtime target selection, batching and
  SQLite file-to-PostgreSQL migrator that the abstraction offers.
- Out of scope: the logical schema of each store (see `01`–`05`) and the wire/API
  contracts (see `../api-contracts.md`). Physical table definitions are the *current
  carrier*; a rebuild may keep or replace them but must preserve ownership, identity
  and the invariants in `05-cross-store-invariants-and-migration.md`.
- Classification: everything below is **observed** in the source unless labelled
  `PROPOSED`, `documented`, `inferred` or `unknown`.

## Body

### DATA-00 — Persistence abstraction (the responsibility)

**Capability layer.** A single data-access layer MUST offer, to every store:

- uniform connections with **one placeholder syntax** for both backends;
- transactions with a defined commit/rollback boundary, re-entrant per thread;
- a pooling strategy for the server backend (and connection reuse for the file backend);
- **dialect helpers** that hide backend differences (identity insert, table/column
  introspection, insertion order, case-insensitive equality, date arithmetic);
- a **versioned migration runner** for the server backend;
- a one-shot **migrator** that copies an existing file-based install into the server
  backend and verifies it.

A store MUST NOT need to branch on the backend except through these helpers.

**Technology record.** Package `downtify/core/db/` (one module per responsibility):

| Sub-id | Responsibility | Carrier (module) | Evidence |
| --- | --- | --- | --- |
| `DATA-00-1` | Backend enum + DB **groups** + connection settings | `downtify/core/db/config.py` | `downtify/core/db/config.py:16-18,22-29,132-187` |
| `DATA-00-2` | Connections, re-entrant transactions, pooling | `downtify/core/db/core.py` | `downtify/core/db/core.py:152-218,273-327` |
| `DATA-00-3` | Placeholder translation (`?` → `%s`) | `downtify/core/db/sql.py` | `downtify/core/db/sql.py:53-84` |
| `DATA-00-4` | Dialect helpers | `downtify/core/db/dialect.py` | `downtify/core/db/dialect.py:39-118` |
| `DATA-00-5` | Versioned migration runner (server backend) | `downtify/core/db/migrations/runner.py` | `downtify/core/db/migrations/runner.py:44-113` |
| `DATA-00-6` | File→server migrator + marker | `downtify/core/db/migrate_sqlite.py` | `downtify/core/db/migrate_sqlite.py:34,498-606` |
| `DATA-00-7` | Runtime target selection (per store group) | `downtify/core/db/runtime.py` | `downtify/core/db/runtime.py:32-79` |
| `DATA-00-8` | Bounded write batching | `downtify/core/db/batching.py` | `downtify/core/db/batching.py:28-70` |
| `DATA-00-9` | SQLite connection tuning (WAL, busy timeout, sync) | `downtify/core/db/sqlite_utils.py` | `downtify/core/db/sqlite_utils.py:34-47` |

**Groups.** The abstraction knows **six** store groups by name, each mapping to a
SQLite file under the data directory; on the server backend all six collapse into
one database/schema. Evidence: `downtify/core/db/config.py:22-29`.

| Group | SQLite file (relative to `DATABASE_DIR`) | Owning document |
| --- | --- | --- |
| `library` | `downtify_library.db` | `01-library-store.md` |
| `monitor` | `downtify_monitor.db` | `02-monitor-and-doctor-stores.md` |
| `auth` | `downtify_auth.db` | `03-auth-and-activity-stores.md` |
| `activity` | `downtify_activity.db` | `03-auth-and-activity-stores.md` |
| `doctor_hashes` | `doctor/audio_hashes.db` | `02-monitor-and-doctor-stores.md` |
| `doctor_dupes` | `doctor/duplicates.db` | `02-monitor-and-doctor-stores.md` |

Evidence: `downtify/core/db/config.py:22-29`, `docs/database.md:20-31`.

### DATA-00-1 — Backend selection and connection settings

Only one backend is active at a time. Selection is **presence-based**: a PostgreSQL
URL (`DATABASE_URL`, `DATABASE_URL_FILE`) **or** `POSTGRES_HOST` (with friends) turns
PostgreSQL on; otherwise the file backend is used. `DATABASE_URL` wins over
`DATABASE_URL_FILE`, which wins over the `POSTGRES_*` parts. `POSTGRES_USER`/
`PASSWORD`/`DB`/`PORT` alone do **not** switch the backend — `POSTGRES_HOST` is the
switch. Rebuild obligation: a rebuild MUST preserve this precedence and the
"host is the switch" rule, and MUST never echo a credential-bearing URL in an error.
Evidence: `downtify/core/db/config.py:79-129,154-187`, `docs/database.md:7,49-96`.

Connection settings: pool min/max/timeout, a data directory, and an optional server
schema search path (validated as a plain identifier). Evidence:
`downtify/core/db/config.py:132-187`, `docs/database.md:90-102`.

### DATA-00-2 — Connections, transactions, pooling

`Database` hands out `Connection` objects. Both expose the same small API: `?`
placeholders (translated for the server backend), rows addressable by index or column
name, and errors normalised to the package's error classes. `connect()`/`transaction()`
are **re-entrant per thread** — only the outermost block commits or rolls back and
releases the connection; a nested call reuses the open connection. On SQLite a write
lock can be taken up front (`BEGIN IMMEDIATE`); `run()` retries on serialization
failure with backoff. The server backend is reached through a process-wide,
keyed connection pool (`psycopg_pool`). Evidence:
`downtify/core/db/core.py:83-327`, `docs/database.md:98-100`.

Rebuild obligation: the re-entrancy rule (outermost commits), the serialization-retry
semantics and the "one pool per (url, search_path) per process" behaviour are
**load-bearing** — batching (below) and shutdown both depend on them. Evidence:
`downtify/core/db/core.py:237-311`, `downtify/core/db/batching.py:35-70`.

### DATA-00-3 — Placeholder translation

SQL is written once with `?` placeholders. For the server backend a translator rewrites
each `?` to `%s` **outside** string literals, quoted identifiers and comments, and
escapes literal `%` as `%%`. It is applied only when parameters are passed; a
parameterless script is not translated. Evidence: `downtify/core/db/sql.py:53-84`.

### DATA-00-4 — Dialect helpers

Helpers that hide the two backends, each taking a `Connection` (which carries its
dialect):

| Helper | Responsibility | Evidence |
| --- | --- | --- |
| `insert_returning_id` | New integer id for an INSERT (SQLite `lastrowid`, else `RETURNING id`) | `downtify/core/db/dialect.py:39-59` |
| `table_exists` | Table presence (`sqlite_master` vs `information_schema`) | `downtify/core/db/dialect.py:62-75` |
| `column_names` | Declared column order (`PRAGMA` vs `information_schema`) | `downtify/core/db/dialect.py:78-91` |
| `insertion_order_col` | Column ordering rows by insertion (`rowid` vs `id`) | `downtify/core/db/dialect.py:94-98` |
| `ci_eq` | Case-insensitive equality (`lower(col) = lower(?)`) | `downtify/core/db/dialect.py:101-104` |
| `days_between_sql` | Fractional-days expression between two ISO-8601 text timestamps | `downtify/core/db/dialect.py:107-118` |

Rebuild obligation: identity handling and "insertion order" differ between backends;
a rebuild MUST reproduce the observable behaviour of these helpers (see the `id`
columns noted in `01`–`03`). Evidence: `downtify/core/db/dialect.py:39-118`.

### DATA-00-5 — Versioned migration runner (server backend)

The server backend is created by ordered, versioned migration modules
(`NNNN_name`, four digits then a lowercase name) each exposing `up(conn)`. The runner
discovers them in version order, records applied versions in a `schema_migrations`
table, and applies **all pending migrations in one transaction** under a lock so
concurrent starters queue instead of racing. Any failure rolls the whole run back.
The runner is a **no-op on the file backend**, where each store owns its own schema.
Evidence: `downtify/core/db/migrations/runner.py:26-34,44-113`,
`docs/database.md:16,35`.

### DATA-00-6 — File→server migrator and markers

A one-shot command copies an existing file-based install into the server backend:

- The six source files are opened **read-only** and never modified. Evidence:
  `downtify/core/db/migrate_sqlite.py:110-117,143`.
- Tables load **parents before children**, in the order the server foreign keys
  require, in **one transaction** (a failure rolls back and leaves the target as it
  was). Evidence: `downtify/core/db/migrate_sqlite.py:186-208,537-606`.
- Orphans are **skipped and counted** rather than failing the load. Only one rule is
  defined today: a `playlist_tracks` row whose `playlist_name` is absent is skipped.
  Evidence: `downtify/core/db/migrate_sqlite.py:38-43,211-240`.
- After the copy, identity sequences are fixed, then each table is verified against
  its source with **row counts and an order-independent digest** over every column
  (a sum of per-row digests mod 2²⁵⁶, streamed in batches of 5000). A mismatch is
  reported, not raised. Evidence: `downtify/core/db/migrate_sqlite.py:34-35,247-314,325-464`.
- On success a **marker file** `MIGRATED_TO_POSTGRES` is written into the data
  directory (with the migration time). Re-running refuses unless forced; `--force`
  truncates the target first. Evidence:
  `downtify/core/db/migrate_sqlite.py:34,537-606`, `docs/database.md:141-153`.
- `verify` re-checks an already-migrated install without reading or writing the
  marker. Evidence: `downtify/core/db/migrate_sqlite.py:498-534`.

Rebuild obligation: the migrator is part of the upgrade path for existing users; a
rebuild MUST keep a read-only source, a single-transaction load, orphan skipping with
counts, the checksum verification and the marker semantics. See `05-…-migration.md`.

### DATA-00-7 — Runtime target selection

A store asks the runtime for its target by **group name**. With the server backend it
receives one shared `Database` (the server migrations are run once per process, on
first use) after which the same handle serves every group; with the file backend it
receives the group's file path. A health check reports `True`/`False` only for the
server backend and `None` for the file backend. Evidence:
`downtify/core/db/runtime.py:32-79`, `../deployment-architecture.md` (§Health check).

### DATA-00-8 — Bounded write batching

For a loop of many small writes, the abstraction holds **one connection open around a
run of rows**, committing every `500` rows or `0.5` seconds (whichever first), so a
start-up pass over tens of thousands of rows shares one write transaction instead of
paying a per-row open/commit. An exception rolls back only the current batch; earlier
batches are already committed. Evidence: `downtify/core/db/batching.py:28-70`.

### DATA-00-9 — SQLite connection tuning

Every SQLite connection is opened with `check_same_thread=False`, `journal_mode=WAL`,
`busy_timeout=30000 ms`, `synchronous=NORMAL`, and a connection type that closes itself
at the end of its `with` block (a loop of short lookups would otherwise exhaust file
descriptors on Python 3.11+). Evidence: `downtify/core/db/sqlite_utils.py:12-47`,
`docs/database.md:31`.

## Backend choice (PROPOSED — not observed)

> **Status: PROPOSED.** This is a design recommendation for the Rust rebuild
> (`~/Projects/downtify-rust`), consistent with `../target-architecture.md`. It is
> **not** a finding about the existing system, which already ships both backends.

**Decision.** A Rust rebuild SHOULD **default to embedded SQLite** — bundled
`libsqlite3` through `sqlx`'s `sqlite` feature, or `rusqlite`/`libsql` — preserving
the six file-per-store layout and WAL, and SHOULD keep **PostgreSQL optional behind a
runtime switch** (the same presence-based rule as `DATA-00-1`), reached through
`sqlx`'s `postgres` feature.

**Why default to embedded SQLite.**

- It **preserves the current default and footprint**. The shipped product is SQLite
  by default; PostgreSQL is an opt-in Compose profile. A rebuild that defaulted to a
  server backend would add a service the packaged deployment does not have. Evidence:
  `docs/database.md:106-109`, `../deployment-architecture.md` (§Database backends),
  `docker-compose.yml`.
- It **matches the deployment shape** — one binary, one container, two volumes, no
  sidecar — which `../target-architecture.md` fixes as non-negotiable. Evidence:
  `../target-architecture.md:18-21`.
- It **keeps the file-per-store + WAL behaviour** operators already rely on for
  backup and rollback. Evidence: `docs/database.md:31,155-169`.

**What the rebuild MUST keep either way.**

- The `DATA-00` abstraction (not necessarily its implementation): one placeholder
  syntax, re-entrant transactions, the dialect helpers, the versioned migration runner
  and the file→server migrator.
- The `DATA-*` identity and invariants: the content-key join key, UTC text timestamps,
  JSON-in-text, hash-only secret storage, retention and bounded sizes, and the
  migration markers (see `05-cross-store-invariants-and-migration.md`).
- The six-group mapping and the "PostgreSQL available but off" switch. Evidence:
  `downtify/core/db/config.py:22-29,111-129`.

**What may change freely.** The helper names, the placeholder-translation mechanism
(SQLite's `?` may become `sqlx`'s native binding), the pool library, and the module
layout — provided both backends and the markers behave the same. Evidence:
`../target-architecture.md:158-163`.

**Open risks.** `sqlx`'s SQLite and PostgreSQL drivers differ in type affinity and
in the exact identity/`RETURNING` behaviour the helpers rely on; the rebuild SHOULD
carry the migrator's checksum verification over to prove a conversion is lossless.
Evidence: `downtify/core/db/dialect.py:39-59`, `downtify/core/db/migrate_sqlite.py:325-464`.

## Compatibility & deviations

- **Deviation (documented vs code).** `docs/database.md:145` says the migration
  checks "a checksum over the primary key (or over every column when a table has no
  primary key)"; the code computes an order-independent digest over **every column**
  in all cases. Treated as documented-claim vs code. Evidence:
  `docs/database.md:145`, `downtify/core/db/migrate_sqlite.py:390-464`.
- **`MIGRATED_TO_SQLITE`.** The startup path warns about a `MIGRATED_TO_SQLITE`
  marker (the mirror of `MIGRATED_TO_POSTGRES`), but its writer was not traced.
  Marked **unknown**. Evidence: `../deployment-architecture.md` (§Unknowns).
- **File-per-store load-bearing?** `unknown`: whether the six-file layout is externally
  load-bearing; PostgreSQL collapses all groups into one database/schema. Evidence:
  `docs/database.md:11-16`.
- A rebuild is free to replace the abstraction's implementation as long as both
  backends and the marker behaviour are reproduced. Evidence:
  `../target-architecture.md:158-163`.

## Open questions

- **`Q-DATA00-1`** — Is the file-per-store split a contract (an operator may mount or
  back up individual `.db` files), or an internal detail PostgreSQL already breaks?
- **`Q-DATA00-2`** — Who writes `MIGRATED_TO_SQLITE`, and does the reverse migration
  (server → file) exist, or only the warning?
- **`Q-DATA00-3`** — Should the rebuild keep `BEGIN IMMEDIATE` write-locking semantics
  on SQLite, and does the batching cadence (500 rows / 0.5 s) need to be preserved for
  parity, or only the "bounded transaction" property?
- **`Q-DATA00-4`** — The migration checksum is `repr()`-based; is that stable across a
  language change (Python `repr` vs Rust formatting), and does it matter for an
  independent re-run?

## Evidence index

| Ref | Evidence |
| --- | --- |
| Group/config enum | `downtify/core/db/config.py:16-29,132-187` |
| Backend switch & precedence | `downtify/core/db/config.py:79-129`, `docs/database.md:7,49-96` |
| Connections/transactions | `downtify/core/db/core.py:83-327` |
| Placeholder translation | `downtify/core/db/sql.py:53-84` |
| Dialect helpers | `downtify/core/db/dialect.py:39-118` |
| Migration runner | `downtify/core/db/migrations/runner.py:26-113` |
| File→server migrator | `downtify/core/db/migrate_sqlite.py:34-43,110-117,186-240,247-464,498-606` |
| Runtime target | `downtify/core/db/runtime.py:32-79` |
| Batching | `downtify/core/db/batching.py:28-70` |
| SQLite tuning | `downtify/core/db/sqlite_utils.py:12-47` |
| Docs | `docs/database.md:7-169` |
| Cross-links | `../target-architecture.md`, `../deployment-architecture.md` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
