# Scalability

> **Purpose.** How far the observed system scales and how that was rehearsed. The
> default carrier is **SQLite, one file per store, in WAL mode**; a networked
> **PostgreSQL** backend is **optional**, selected at startup. A dedicated
> **100 000-track migration rehearsal** fills every store and migrates it to
> PostgreSQL, and a **write-contention benchmark** exercises the stores' write
> bundles on SQLite or a throwaway PostgreSQL schema. This file records exactly
> what those rehearsals *assert and print*, and states plainly the limits: **no
> measured PostgreSQL contention numbers are recorded anywhere in this package**.
>
> **Capability layer:** the same data model must run on an embedded file backend
> (default) and a networked backend (optional), with identical identity and
> invariants, and a one-shot file→server migration for scale-out. **Technology
> record:** SQLite + WAL, PostgreSQL with versioned migrations and a marker, the
> migration runner, and the two standalone rehearsal scripts.
>
> Parent: `../non-functional-requirements.md`. Cross-links:
> `../data-contracts.md` (`DATA-*`), `../deployment-architecture.md` (`DEP-20`…`DEP-24`),
> `../integration-contracts.md` (`RES-15` persistence),
> `../failure-behavior/05-startup-and-database-failures.md`. Evidence:
> `downtify/core/db/config.py`, `downtify/core/db/sqlite_utils.py`,
> `benchmarks/migrate_scale.py`, `benchmarks/db_contention.py`, `docs/database.md`,
> `index.md`.

## Scope

In scope: the storage carriers and their scaling story, the migration/scale
rehearsal, its parity assertions, the write-contention benchmark, and the honest
limits. Out of scope: the logical data model
(`../data-contracts/`), the database-failure behaviour
(`../failure-behavior/05-startup-and-database-failures.md`), and the storage
*decision* for a Rust rebuild (`../target-architecture/`, `../deployment-architecture/05-…`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `NFR-27` | SQLite file-per-store + WAL is the default carrier | below |
| `NFR-28` | PostgreSQL is an optional, startup-selected carrier | below |
| `NFR-29` | A 100 000-track migration rehearsal exists and is the documented scale target | below |
| `NFR-30` | The migration rehearsal asserts parity (counts, checksum, spot checks) | below |
| `NFR-31` | A write-contention benchmark measures the stores on SQLite or PostgreSQL | below |
| `NFR-32` | Peak memory (RSS) is measured during the scale rehearsal | below |
| `NFR-33` | Honest limit: no measured PostgreSQL contention numbers are recorded | below |

`NFR-27`…`NFR-33` are new ids allocated by this expansion. (observed) Evidence:
this table.

## Body

### Capability layer

Two backends, one model: an **embedded file backend** (six `.db` files, the
default) for single-user / small-library installs, and a **networked backend**
(one database, one schema) for parallel downloads + monitor + many clients.
Exactly one is active, chosen at startup; the schema is created automatically
(SQLite: each store on startup; PostgreSQL: versioned migrations). A one-shot,
read-only-on-source file→server migration supports scale-out. A rebuild MUST keep
both selectable with identical identity/invariants, and MUST keep the migration
verify-and-refuse semantics. (observed / documented) Evidence:
`../deployment-architecture/05-database-backends-and-topology.md` `DEP-20`…`DEP-23`.

### Technology record

**SQLite default — `NFR-27`.** Six files under the data dir, one per group:
`downtify_library.db`, `downtify_monitor.db`, `downtify_auth.db`,
`downtify_activity.db`, `doctor/audio_hashes.db`, `doctor/duplicates.db`; every
file runs in **WAL mode** (`PRAGMA journal_mode=WAL`). (observed) Evidence:
`downtify/core/db/config.py:22-29`; `downtify/core/db/sqlite_utils.py:44`;
`../deployment-architecture/05-database-backends-and-topology.md` `DEP-20`/`DEP-22`.
WAL lets readers proceed while a writer holds the write lock — the mechanism that
keeps UI reads off the writer's back (the catalog listing "keeps reading the last
cached snapshot without taking that writer lock", `docs/catalog-performance.md:14-16`).

**PostgreSQL optional — `NFR-28`.** PostgreSQL is selected when `DATABASE_URL`,
`DATABASE_URL_FILE`, or a `POSTGRES_*` set (with `POSTGRES_HOST`) is present; the
precedence is `DATABASE_URL` → `DATABASE_URL_FILE` → `POSTGRES_*`. One database
holds everything; the schema is created by versioned migrations on startup, under
a lock, and a `MIGRATED_TO_POSTGRES` marker records completion. (observed /
documented) Evidence: `downtify/core/db/config.py:111-129,132-145`;
`../deployment-architecture/05-database-backends-and-topology.md` `DEP-21`/`DEP-23`.

**100 000-track migration rehearsal — `NFR-29`.** `benchmarks/migrate_scale.py`
builds a synthetic install (**every store**, the same list the schema-parity test
uses), fills it with `--tracks` library rows (**default `100000`**, per the help
text and the docstring example) plus the rows that go with them (playlists, likes,
owners, download log, caches, activity, history) using raw SQL, then runs
`migrate` into a fresh PostgreSQL schema and prints per-table counts, timings and
peak memory. Everything lives under a temporary directory and the PostgreSQL schema
is dropped at the end, even on failure. (observed) Evidence:
`benchmarks/migrate_scale.py:1-15,88-133,543-607,616-631,745-761,764-810`.

**Migration parity assertions — `NFR-30`.** After migrating, the rehearsal prints
a per-table report (source rows, skipped, copied, target rows, and an `ok`/`MISMATCH`
checksum column), the report's overall `ok`, and then runs **spot checks** that
compare concrete store lookups on the migrated PostgreSQL database against the
same lookups on the SQLite originals — `LibrarySync.cursor`, `LibrarySync.row_for`,
`LibrarySync.ids_for_paths`, `LikedTracks.count`, `LikedTracks.rows`,
`PlaylistCatalog.list_playlist_names`, `PlaylistCatalog.list_tracks` (first and
last), and `PlaylistCatalog.playlists_for_track`. Overall success requires both
`report.ok` and all spot checks matching. (observed) Evidence:
`benchmarks/migrate_scale.py:659-742,797-803`.

**Write-contention benchmark — `NFR-31`.** `benchmarks/db_contention.py` builds the
real store objects, then runs worker threads performing a "finished download"
write **bundle** (one write per store: `TrackOwners`, `LibrarySync`,
`DownloadLog`, `FileProviders`, `ActivityLog`) plus one monitor thread driving
`DownloadPolicy` begin/finish. It runs on **SQLite (a temporary directory)** or on
**PostgreSQL (a fresh throwaway schema, dropped afterwards)**, with defaults
`--seconds 10.0`, `--threads 6`, and a `--compare` mode that runs both and prints a
verdict. It prints a plain-text summary: `ops_per_s`, `p50_ms`, `p95_ms`, `errors`,
`database_is_locked`, and (PostgreSQL only) `pg_conflicts` (deadlock 40P01 /
serialization 40001 retries). (observed) Evidence:
`benchmarks/db_contention.py:1-8,129-161,199-257,260-343,346-381`.

**Peak-memory measurement — `NFR-32`.** The scale rehearsal prints the process peak
RSS ("peak RSS", `ru_maxrss`, normalised for macOS bytes vs Linux KiB) after
generation and again as "Migration peak RSS (process so far)" after the migration,
so the rehearsal reports a memory envelope alongside the timings. (observed)
Evidence: `benchmarks/migrate_scale.py:634-640,784-795`.

**Honest limit — `NFR-33`.** **No measured PostgreSQL contention numbers are
recorded in this package.** The top-level index lists "Runtime behaviour under
PostgreSQL contention" as a blocking/high-value open unknown ("the code supports PG
but behaviour was only read statically"), and the deployment record leaves the
"are the pool defaults (2/20/10) the correct sizing for the many-clients case"
question open. The benchmark *exists* (so the measurement is repeatable), but no
result is captured here — a rebuild MUST treat PG contention sizing as
**uncharacterised**. (unknown) Evidence: `index.md:166`;
`../deployment-architecture/05-database-backends-and-topology.md` Q-13;
`benchmarks/db_contention.py`.

## Compatibility & deviations

- **Both backends remain selectable** and must behave the same at the contract
  level (same groups, ownership, identity, invariants); a rebuild MUST keep the
  migration marker semantics and the "SQLite always healthy / PG 503" health rule.
  (observed) Evidence:
  `../deployment-architecture/05-database-backends-and-topology.md` (Compatibility).
- **The rehearsal is a *script*, not a CI gate.** Like the other benchmarks, its
  timing output is reported, not thresholded; its *assertion* is parity (report
  ok + spot checks). (observed) Evidence: `NFR-30`, `benchmarks/migrate_scale.py:797-803`.
- **File-per-store is not proven externally load-bearing.** Whether outside tools
  depend on the six separate files is `unknown`; the server backend collapses all
  groups into one database. (unknown) Evidence: `../data-contracts.md` (Compatibility),
  `../deployment-architecture/05-database-backends-and-topology.md` Q-14.
- **PROPOSED storage decision (not observed).** A Rust rebuild proposes an
  embedded-SQLite default with optional PostgreSQL — a target decision recorded in
  `../deployment-architecture/05-database-backends-and-topology.md` `DEP-26`; it is
  **not** an observed property and does not change the observed facts here.

## Open questions

- **Q-NFR-15** — What are the real PostgreSQL ops/s, p50/p95 latencies, conflict
  counts and error counts at the documented "many clients" scale? The benchmark can
  produce them; no result is recorded. Class: **unknown**. Evidence:
  `benchmarks/db_contention.py`, `../deployment-architecture/05-database-backends-and-topology.md` Q-13.
- **Q-NFR-16** — Whether the migration's row-copy throughput scales linearly (or
  degrades) past 100 000 tracks; only the default target was seen. Class:
  **unknown**. Evidence: `benchmarks/migrate_scale.py:747-761`.
- **Q-NFR-17** — Whether concurrent UI reads during a heavy writer (WAL readers vs
  a write burst) hold their latency target is not measured in the package. Class:
  **unknown**. Evidence: `docs/catalog-performance.md:14-16`, `benchmarks/db_contention.py`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/core/db/config.py:22-29,111-145` | six files, backend selection precedence |
| `downtify/core/db/sqlite_utils.py:44` | `PRAGMA journal_mode=WAL` |
| `benchmarks/migrate_scale.py:1-15,88-133,616-761,764-810` | 100k-track rehearsal, report, spot checks, peak RSS |
| `benchmarks/db_contention.py:1-8,129-161,199-343,346-381` | write bundle, SQLite/PG, ops/s + p50/p95 + conflicts |
| `docs/database.md:18-56,98-101,141-153` | SQLite set, PG connection forms, pool, migration |
| `../deployment-architecture/05-database-backends-and-topology.md` `DEP-20`…`DEP-24` | carrier records and pool |
| `index.md:166` | open unknown: PG contention unmeasured |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
