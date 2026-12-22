# Cross-Store Invariants and Data Migration

> The rules that hold **across** every store — the join key between a file and the
> catalog, timestamp and blob conventions, secret-storage discipline, retention
> and bounded sizes, and the insertion-order identity mirroring — plus the
> one-shot move from the file backend to the server backend. Capability layer:
> the invariants a rebuild MUST preserve regardless of carrier, and what a data
> migration from an existing install MUST do. Technology record: the concrete
> migrator procedure, its integrity check, its markers and the versioned schema
> runner. Evidence: `downtify/core/db/migrate_sqlite.py`,
> `downtify/core/db/migrations/runner.py`, `docs/database.md`,
> `downtify/core/db/migrations/schema/*.py`.

## Scope

This file defines the `DATA-07` (cross-store invariants) and `DATA-08` (data
migration) records and their sub-ids. It does not restate the per-store tables
(`DATA-01`..`DATA-06`); it states the properties that must hold in every store and
the procedure for moving an existing install from `DATA-00`'s file backend to its
server backend.

## Record register

| Sub-id | Record |
| --- | --- |
| `DATA-07-1` | Content key is the join key |
| `DATA-07-2` | UTC text timestamps |
| `DATA-07-3` | JSON-in-text blobs |
| `DATA-07-4` | Hash-only secret storage |
| `DATA-07-5` | Retention and bounded sizes |
| `DATA-07-6` | Insertion-order identity mirroring |
| `DATA-08-1` | One-shot migrator (file backend → server backend) |
| `DATA-08-2` | Post-copy integrity verification |
| `DATA-08-3` | Markers and re-run safety |
| `DATA-08-4` | Rebuild data-migration obligations |

## Body

### DATA-07-1 — Content key is the join key

**Invariant.** A library track is identified by a **content key** derived from the
audio content, not by its path or filename. The content key is the value that ties
a row in the catalog to the file on disk and to the rows in adjacent stores
(playlist membership, hidden songs, Navidrome mapping). Moving or renaming a file
MUST NOT create a duplicate catalog row; the same content in two places is the same
track. Evidence: `downtify/core/db/migrations/schema/library_a.py:139-149`,
`:27-41`, `:89-105`, `:153-154`.

**Rebuild obligation.** A rebuild MUST keep a content-derived join key. Choosing a
path as the key changes identity semantics and breaks reconcile and de-dup. If the
rebuild changes the *representation* of the key, it MUST preserve the mapping so an
existing install's rows still match their files.

### DATA-07-2 — UTC text timestamps

**Invariant.** Timestamps are stored as UTC. The connection sets a UTC session
timezone so time arithmetic and defaults agree across backends. Evidence:
`downtify/core/db/core.py` (UTC session option),
`downtify/monitor/reconcile_log.py:44-45`,
`downtify/subsonic/credentials.py:47-48`.

**Rebuild obligation.** A rebuild MUST store and compare timestamps in UTC. Local
time MUST NOT be persisted.

### DATA-07-3 — JSON-in-text blobs

**Invariant.** Unstructured payloads (per-user preferences, cached provider
responses, integration state) are stored as JSON text in a text column. Evidence:
`downtify/auth/users.py:232`, `:626-630`.

**Rebuild obligation.** A rebuild MAY change the carrier (for example a JSON
column type), but MUST preserve the column names if a data migration from an
existing install is required, and MUST tolerate an unreadable blob by degrading to
empty rather than failing. Evidence: `downtify/auth/users.py:626-630`.

### DATA-07-4 — Hash-only secret storage

**Invariant.** Secrets are never stored in a form that hands them out.
- Account passwords: scrypt hash only. Evidence: `downtify/auth/core.py:33`.
- Session and paired-device tokens: SHA-256 hash only; the plaintext is shown once
  and never persisted. Evidence: `downtify/auth/core.py:173-174`, `:597`, `:720`.
- Subsonic app passwords: SHA-256 hash **and** a reversible sealed copy, because
  the Subsonic md5 challenge needs the original. The sealing key lives in its own
  file outside the database. Evidence:
  `downtify/subsonic/credentials.py:16-20`.
- Integration secrets (notification webhooks, AcoustID key) live in their own
  files, never in the handed-out settings document. Evidence:
  `downtify/integrations/notifications.py:5-6`,
  `downtify/metadata/acoustid.py:14-16`.

**Rebuild obligation.** A rebuild MUST NOT introduce plaintext storage of
passwords or tokens. Where a protocol requires the original secret, the rebuild
MUST keep the reversible material out of the primary store and behind a separate
key, as observed.

### DATA-07-5 — Retention and bounded sizes

**Invariant.** Several stores are bounded by behaviour, not merely by config:
- Activity log retained for **90 days** (`RETENTION_DAYS`), pruned lazily every
  `_PRUNE_EVERY = 500` appends. Evidence: `downtify/auth/activity.py:36`, `:70`,
  `:250`.
- Activity page size capped at `MAX_PAGE = 200`; play queue capped at
  `MAX_QUEUE = 500`; "now playing" reporting times out after
  `NOW_PLAYING_TIMEOUT = 90` seconds. Evidence: `downtify/auth/activity.py:38-42`.
- Monitor reconcile log keeps `KEEP = 500` forgotten songs and holds a sweep at
  `HOLD_MIN = 50` / `HOLD_SHARE = 0.10`. Evidence:
  `downtify/monitor/reconcile_log.py:34-41`.
- Batched writes commit in short transactions (batching layer, `DATA-00`).
  Evidence: `downtify/core/db/batching.py`.

**Rebuild obligation.** A rebuild MUST keep these as enforced behaviour: the 90-day
retention and the bounded queue/page/log sizes are correctness properties, not just
UI limits. Evidence: `downtify/auth/activity.py:250`.

### DATA-07-6 — Insertion-order identity mirroring

**Invariant.** Some tables are ordered by insertion order. On the file backend this
is the implicit rowid; on the server backend each such table carries a synthetic
identity column (`id ... GENERATED BY DEFAULT AS IDENTITY`) that mirrors the
rowid, and value assignment is done in rowid order so the identity order matches.
Evidence: `downtify/core/db/migrations/schema/library_a.py:110`,
`downtify/core/db/migrate_sqlite.py:271-274`,
`downtify/core/db/dialect.py` (`insertion_order_col`).

**Rebuild obligation.** A rebuild MUST preserve insertion-order semantics wherever
the product relies on it (download log, event history, activity), across whichever
backend it uses.

### DATA-08-1 — One-shot migrator (file backend → server backend)

**Responsibility.** Move an existing install's data from the file backend to the
server backend exactly once, without modifying the source.

**Procedure (observed).**
1. The six source database files under the data directory are discovered and opened
   **read-only**; they are never written. Evidence:
   `downtify/core/db/migrate_sqlite.py:101-117`,
   `docs/database.md:143`.
2. The server schema is brought up to date by the versioned runner before copying.
   Evidence: `downtify/core/db/migrate_sqlite.py:558`.
3. Tables are loaded **parents before children**, in the order the target foreign
   keys require; ties break by name so runs are repeatable. Evidence:
   `downtify/core/db/migrate_sqlite.py:186-208`.
4. Each table is copied with a streaming bulk copy in batches of
   `BATCH_SIZE = 5000` rows; identity columns are assigned in rowid order. Evidence:
   `downtify/core/db/migrate_sqlite.py:35`, `:275-289`.
5. The whole load runs in **one transaction**: any failure rolls it back and leaves
   the target as it was. Evidence: `downtify/core/db/migrate_sqlite.py:579-592`,
   `docs/database.md:144`.
6. Identity sequences and the library sync sequence are advanced past the copied
   maximum so later inserts do not collide. Evidence:
   `downtify/core/db/migrate_sqlite.py:291-313`.

**Orphan handling.** The file backend never enforced foreign keys, so old installs
may hold orphan child rows. A `playlist_tracks` row whose playlist is missing is
**skipped and counted**; rows without a playlist name are kept. This is the only
orphan rule observed. Evidence: `downtify/core/db/migrate_sqlite.py:38-43`,
`:220-239`, `docs/database.md:146`.

### DATA-08-2 — Post-copy integrity verification

**Responsibility.** Prove the copy matches the source before declaring success.

**Method (observed).** For each table the migrator compares the row count and an
**order-independent digest**: the sum, modulo 2²⁵⁶, of a SHA-256 of each row, so the
two sides need not agree on sort order (the file backend sorts binary, the server
backend by locale). Verification streams in batches. On a mismatch with equal row
counts it additionally names the first differing column. A verification mismatch
does **not** raise; it is recorded in the report whose `ok` flag becomes false.
Evidence: `downtify/core/db/migrate_sqlite.py:343-395`, `:415-464`, `:498-534`.

**Deviation.** `docs/database.md:145` describes the checksum as "over the primary
key (or over every column when a table has no primary key)". The code digests
**every column** for every table. The documentation understates the check; the code
is the observed behaviour. Evidence: `downtify/core/db/migrate_sqlite.py:390-395`
versus `docs/database.md:145`.

**Rebuild obligation.** A rebuild's migration MUST verify counts and content
independently of sort order, and MUST report rather than silently pass.

### DATA-08-3 — Markers and re-run safety

**Invariant.** On success the migrator writes a marker file `MIGRATED_TO_POSTGRES`
(containing the migration time) into the source data directory. The command refuses
to run again when the marker exists, or when the target already holds rows, unless
`force` is given; `force` truncates the target tables first. Evidence:
`downtify/core/db/migrate_sqlite.py:34`, `:548-567`, `:596-606`,
`docs/database.md:147-151`.

**Rollback semantics.** Going back to the file backend means unsetting the server
connection; the file backend then holds the data as it was before the migration, and
any changes made on the server backend are NOT copied back. The server-side dump is
the source for those. Evidence: `docs/database.md:167-169`.

**Rebuild obligation.** A rebuild MUST make the migration idempotency-safe (a marker
or an equivalent guard) and MUST state clearly that rolling back does not
synchronize the two sides.

### DATA-08-4 — Rebuild data-migration obligations

**Invariant.** The versioned schema runner applies pending migrations in one
transaction under an advisory lock so concurrent starters queue rather than race;
applied versions are recorded in `schema_migrations`, and the runner is a no-op on
the file backend (whose schema each store creates on first use). Evidence:
`downtify/core/db/migrations/runner.py:90-113`, `:26-34`,
`docs/database.md:16`, `:35`.

**Rebuild obligations.** When migrating data from an existing Downtify install, a
rebuild MUST:
1. preserve the `DATA-07` invariants (content-key identity, UTC timestamps,
   JSON-in-text column names, hash-only secrets, retention/bounded sizes,
   insertion-order ordering);
2. treat the source read-only and copy in one transaction;
3. load parents before children and skip and count only the known orphan case
   unless the rebuild's schema enforces the foreign key earlier;
4. verify counts and an order-independent content digest and report mismatches;
5. write a re-run guard marker and refuse a second unforced run;
6. advance identity sequences past the copied maximum;
7. document that rollback does not merge the two sides.

**Open deviation to confirm in the rebuild.** Whether a reverse marker
(`MIGRATED_TO_SQLITE`) is ever written is `unknown`; only the forward marker is
observed. Evidence: `downtify/core/db/migrate_sqlite.py:34`.

## Compatibility & deviations

- **Documentation understates the integrity check.** See `DATA-08-2`; the code
  digests every column, the docs say primary key.
- **Single orphan rule.** Only `playlist_tracks` has an orphan rule; other
  child tables are assumed consistent. If a rebuild tightens foreign keys, it MUST
  decide what to do with pre-existing orphan rows in those tables. Evidence:
  `downtify/core/db/migrate_sqlite.py:38-43`.
- **Reverse migration marker is unknown.** Only `MIGRATED_TO_POSTGRES` is observed.

## Open questions

- `Q-DATA07-1`: Does any product behaviour depend on the *exact* content-key
  derivation, such that a rebuild must reproduce it bit-for-bit to keep an existing
  install's identity? Evidence:
  `downtify/core/db/migrations/schema/library_a.py:139-149`.
- `Q-DATA08-1`: Is a reverse migration (server backend → file backend) ever written
  or required, and is there a `MIGRATED_TO_SQLITE` marker anywhere? Evidence:
  `downtify/core/db/migrate_sqlite.py:34`.
- `Q-DATA08-2`: Should the rebuild tighten foreign keys, and if so how are the
  orphan rows that only `playlist_tracks` handles today to be treated in the other
  child tables? Evidence: `downtify/core/db/migrate_sqlite.py:38-43`.
- `Q-DATA08-3`: Must the rebuild reproduce the order-independent digest exactly for
  cross-tool verification, or is any order-independent check sufficient? Evidence:
  `downtify/core/db/migrate_sqlite.py:343-357`.

## Evidence index

| Statement | Evidence |
| --- | --- |
| Content key in catalog and adjacency | `downtify/core/db/migrations/schema/library_a.py:27-41`, `:89-105`, `:139-154` |
| UTC timestamps / session timezone | `downtify/core/db/core.py`, `downtify/monitor/reconcile_log.py:44-45` |
| JSON-in-text column | `downtify/auth/users.py:232`, `:626-630` |
| Hash-only secrets | `downtify/auth/core.py:33`, `:173-174`, `:597`, `:720`, `downtify/subsonic/credentials.py:16-20` |
| Retention / bounds | `downtify/auth/activity.py:36-42`, `:70`, `:250`, `downtify/monitor/reconcile_log.py:34-41` |
| Identity mirroring | `downtify/core/db/migrations/schema/library_a.py:110`, `downtify/core/db/migrate_sqlite.py:271-274` |
| Migrator procedure | `downtify/core/db/migrate_sqlite.py:1-14`, `:101-117`, `:186-208`, `:275-313`, `:579-592` |
| Orphan skipping | `downtify/core/db/migrate_sqlite.py:38-43`, `:220-239`, `docs/database.md:146` |
| Integrity verification | `downtify/core/db/migrate_sqlite.py:343-464`, `:498-534`, `docs/database.md:145` |
| Marker / re-run safety | `downtify/core/db/migrate_sqlite.py:34`, `:548-567`, `:596-606`, `docs/database.md:147-151` |
| Rollback semantics | `docs/database.md:167-169` |
| Versioned runner | `downtify/core/db/migrations/runner.py:26-34`, `:90-113`, `docs/database.md:16`, `:35` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
