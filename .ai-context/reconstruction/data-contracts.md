# Data Contracts

> Logical persistence model for Downtify. Capability layer: what each store owns,
> how records are identified, and the invariants a rebuild MUST preserve. Technology
> record: the concrete backends, files, tables and migration mechanics. The model
> has two backends (SQLite default, PostgreSQL optional) behind one dialect-aware
> abstraction; physical details here are the *current carrier* — the rebuild MAY keep
> them or replace them, but MUST preserve ownership, identity and invariants.
> This is the **index** of the data-contracts topic; each store below expands into a
> numbered sub-document. Evidence: `downtify/core/db/`, `docs/database.md`.

## Scope

The topic outgrew one readable document, so it is split by store and by concern.
This index names the sub-documents, the `DATA-*` records they define, and the
backend decision at a glance. Each record is defined once, in the file named below.
Stable-ID note: `DATA-*` denotes a **data record**; the registry of ids lives per
file, and this index only maps file → id range.

## Sub-documents

| File | Covers | `DATA-*` ids |
| --- | --- | --- |
| [00-persistence-abstraction-and-backend-choice.md](data-contracts/00-persistence-abstraction-and-backend-choice.md) | The single dialect-aware data-access layer, backend selection, migration runner, file→server migrator, PROPOSED embedded-SQLite-default decision | `DATA-00` (`DATA-00-1`..`DATA-00-9`) |
| [01-library-store.md](data-contracts/01-library-store.md) | Catalog and content-key identity, playlists/membership, queue/log, ownership/visibility/quota/trash, upgrades, likes/marks, podcasts, discover cache, music videos, sync, Subsonic annotations | `DATA-01` (`DATA-01-1`..`DATA-01-12`) |
| [02-monitor-and-doctor-stores.md](data-contracts/02-monitor-and-doctor-stores.md) | Watches, processed state and idempotency, artist catalogue, download policy, history/failures, discovery rotation; audio-hash and kept-apart caches | `DATA-02` (`DATA-02-1`..`DATA-02-6`), `DATA-05` (`DATA-05-1`..`DATA-05-2`) |
| [03-auth-and-activity-stores.md](data-contracts/03-auth-and-activity-stores.md) | Users/config, sessions, paired devices, federated identities, Subsonic app passwords; activity log with 90-day retention and traffic counters | `DATA-03` (`DATA-03-1`..`DATA-03-5`), `DATA-04` (`DATA-04-1`..`DATA-04-2`) |
| [04-settings-and-non-relational-state.md](data-contracts/04-settings-and-non-relational-state.md) | Server-wide settings document, defaults/merge/clamps, sibling JSON state files, per-user preference boundary | `DATA-06` (`DATA-06-1`..`DATA-06-4`) |
| [05-cross-store-invariants-and-migration.md](data-contracts/05-cross-store-invariants-and-migration.md) | Content-key join key, UTC timestamps, JSON-in-text, hash-only secrets, retention/bounds, identity mirroring; file→server migration, markers, rebuild obligations | `DATA-07` (`DATA-07-1`..`DATA-07-6`), `DATA-08` (`DATA-08-1`..`DATA-08-4`) |

## Backend choice (PROPOSED)

**PROPOSED — not observed.** The Rust rebuild defaults to **embedded SQLite**
(bundled libsqlite3 through `sqlx`'s `sqlite` feature, or `rusqlite`/`libsql`),
preserving the six file-per-store layout and WAL, with **PostgreSQL optional**
behind a runtime switch. This matches the observed default (SQLite unless a server
connection is set) and keeps the single-container footprint. The rebuild MUST keep
the `DATA-00` dialect abstraction and every `DATA-*` identity/invariant. The full
rationale, the switch precedence (`DATABASE_URL`, `DATABASE_URL_FILE`, then
`POSTGRES_HOST`) and the risks are in
`data-contracts/00-persistence-abstraction-and-backend-choice.md`. Evidence:
`docs/database.md:7-16`, `:84`.

## Compatibility & deviations

- **Rebuild obligation.** Whatever carrier the rebuild chooses, it MUST preserve:
  the dialect abstraction (`DATA-00`); content-key identity (`DATA-07-1`); UTC
  timestamps; JSON-in-text column names where a data migration is needed;
  hash-only secrets; and the retention/bounded-size behaviour.
- **File-per-store is not proven externally load-bearing.** Whether the exact
  six-file layout is a contract to outside tools is `unknown`; the server backend
  collapses all groups into one database. Evidence: `docs/database.md:11-16`.
- **Deviations found and carried into the sub-documents:** the checksum described
  in `docs/database.md:145` understates the code (which digests every column); the
  settings write is not atomic while sibling state files are; `traffic_counters` is
  grouped in the activity schema but physically lives in the library store; the
  reverse migration marker is `unknown`.

## Open questions

- `Q-INDEX-1`: Which physical carriers are truly load-bearing for outside tools
  (backups, other clients), and which may a rebuild freely replace? Evidence:
  `docs/database.md:11-16`, `:155-169`.
- `Q-INDEX-2`: For a rebuild that keeps SQLite by default, what is the acceptable
  migration path for an install that later turns on PostgreSQL? See
  `DATA-08`. Evidence: `downtify/core/db/migrate_sqlite.py`.

## Evidence index

| Statement | Evidence |
| --- | --- |
| Two backends, SQLite default | `docs/database.md:7`, `:11-16` |
| Six SQLite files / one PostgreSQL database | `docs/database.md:14`, `:22-29` |
| Backend switch precedence | `docs/database.md:49`, `:84` |
| Abstraction package | `downtify/core/db/` (`config.py`, `core.py`, `sql.py`, `dialect.py`, `runtime.py`, `batching.py`, `sqlite_utils.py`) |
| Migration runner / migrator | `downtify/core/db/migrations/runner.py`, `downtify/core/db/migrate_sqlite.py` |
| Schema modules | `downtify/core/db/migrations/schema/*.py` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
