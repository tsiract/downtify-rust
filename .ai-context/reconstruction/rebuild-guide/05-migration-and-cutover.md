# Migration and Cutover

> **Purpose.** How to move an existing Downtify install to the rebuilt service:
> migrate the datastore (SQLite↔PostgreSQL), move the non-relational state
> (`settings.json` and the JSON state files beside it), carry the auth secrets and
> the two-volume filesystem, and cut over without data loss. This is the path for
> an operator who already runs the observed system and replaces it with the
> rebuild.
>
> Evidence base: `data-contracts.md` (`DATA-*`), `deployment-architecture.md`,
> `known-deviations.md` (`DEV-*`), `security-requirements.md` (`SEC-*`),
> `integration-contracts.md` (INT-20/INT-22), `operational-requirements.md`.

## Scope

- **In scope:** the datastore migration and its markers (`RG-MIG-01` … `RG-MIG-03`);
  the `settings.json` and JSON-state migration (`RG-MIG-04`); the secrets and
  filesystem carry-over (`RG-MIG-05`); the cutover procedure (`RG-MIG-06`).
- **Out of scope:** the readiness gates (`01`), the build order (`02`), the recipes
  (`03`) and acceptance testing (`04`).
- **Compatibility target:** a restored/rebuilt install reconstitutes the same
  observable state (library, playlists, watches, accounts, settings) as the source
  install, with no plaintext secret stored and no data silently dropped.

## Migration records

| ID | Record | Governed by |
| --- | --- | --- |
| `RG-MIG-01` | Datastore backends and the marker semantics | `data-contracts.md` DATA-00, `known-deviations.md` DEV-05 |
| `RG-MIG-02` | SQLite → PostgreSQL data migration | `data-contracts.md` DATA-00, `docs/database.md` |
| `RG-MIG-03` | PostgreSQL → SQLite / fresh-install path | `deployment-architecture.md`, `known-deviations.md` DEV-05 |
| `RG-MIG-04` | `settings.json` and JSON state files | `data-contracts.md` DATA-06, `security-requirements.md` SEC-11 |
| `RG-MIG-05` | Secrets and the two-volume filesystem | `deployment-architecture.md`, `security-requirements.md` SEC-11 |
| `RG-MIG-06` | Cutover, rollback and restore | `integration-contracts.md` INT-22, `operational-requirements.md` |

---

### `RG-MIG-01` — Datastore backends and marker semantics

**Build.** Exactly one backend is active, chosen at startup: SQLite (default, six
`.db` files under `DATABASE_DIR`, WAL mode) or PostgreSQL (`DATABASE_URL` /
`POSTGRES_*` set, one database with versioned migrations under a lock). A completed
migration leaves a marker: `MIGRATED_TO_POSTGRES` (or the mirrored
`MIGRATED_TO_SQLITE`), checked at startup.

**Parity-critical details.** A backend/marker mismatch MUST **warn, not hard-fail**:
starting on SQLite with a `MIGRATED_TO_POSTGRES` marker present warns that the
SQLite files are stale but keeps running. The rebuild MUST NOT hard-fail a healthy
startup in a way that loses availability, and MUST NOT silently mix data from two
backends. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:104-124`,
`.ai-context/reconstruction/known-deviations.md:54-64`.

**Decision (PROPOSED, not observed).** The rebuild keeps **embedded SQLite as the
default** and PostgreSQL as an optional backend; an optional Valkey cache MAY be
added and MUST be behaviourally transparent when absent (it holds no state of
record). Evidence:
`.ai-context/reconstruction/deployment-architecture.md:106-124`.

---

### `RG-MIG-02` — SQLite → PostgreSQL data migration

**Build.** A one-shot migrator that copies every logical store from the six SQLite
files into the single PostgreSQL database, with **row-count + checksum
verification** and **orphan skipping**; the migration runs under an advisory lock
and writes `MIGRATED_TO_POSTGRES` on success.

**Parity-critical details.** The migrator's copying semantics — orphan skipping and
checksums — are documented but were **not executed** (`RG-UNK-07`); a rebuild MUST
reproduce the same verification posture (never migrate silently on a checksum
mismatch) and MUST be exercised end-to-end before cutover. Store names and column
names the migrator relies on are in `data-contracts.md`; if a rebuild renames them,
it MUST adjust the migrator, not the data. Evidence:
`.ai-context/reconstruction/data-contracts.md:7-23,96-104`,
`.ai-context/reconstruction/index.md:117`.

---

### `RG-MIG-03` — PostgreSQL → SQLite / fresh-install path

**Build.** The reverse and fresh-install paths: start with no connection set →
SQLite files created per store on startup; or start on SQLite while a
`MIGRATED_TO_SQLITE` marker is present (the mirror of `RG-MIG-01`). The writer of
the `MIGRATED_TO_SQLITE` marker was **not traced**; its reference is `unknown`.

**Parity-critical details.** A fresh install starts with one admin `admin`/`downtify`
flagged as still using the default password. The initial data surface (users,
settings defaults) is created idempotently on first run. Evidence:
`.ai-context/reconstruction/authorization-model.md:79-90`,
`.ai-context/reconstruction/deployment-architecture.md:104-124,223-231`.

---

### `RG-MIG-04` — `settings.json` and JSON state files

**Build.** Migrate the application settings store: a JSON file
`{data_dir}/settings.json` written atomically, merged with a code-defined default
set and validated/clamped on load. Carry the JSON state files that live beside it
(monitor reconcile log, radio settings, notifications, Spotify companion state,
ListenBrainz per-account state).

**Parity-critical details.** Per-user preferences do **not** live in
`settings.json` — they live in `users.prefs_json` (auth store), so they migrate with
the auth store, not the settings file. Secret material lives in **separate** files
outside `settings.json` (see `RG-MIG-05`). Unknown or legacy keys MUST be tolerated
(the loader validates/clamps rather than rejecting). Evidence:
`.ai-context/reconstruction/data-contracts.md:84-94`,
`.ai-context/reconstruction/security-requirements.md:83-99`.

---

### `RG-MIG-05` — Secrets and the two-volume filesystem

**Build.** Carry the secret material and the operator's filesystem:

- The two volumes are a contract: `/downloads` (`DOWNLOAD_DIR`) holds the music
  library; `/data` (`DATABASE_DIR`) holds databases, `yt-dlp` work area, secrets and
  backups. `/data` is the **only stateful location to back up**; `/downloads` is
  user data the operator already manages.
- Secrets to carry straight across (never re-generate if they must keep working):
  auth signing key `<data>/.auth_secret`, Subsonic secret `<data>/.subsonic_secret`,
  AcoustID key `<data>/.acoustid_key`, notification webhooks (`notifications.json`),
  ListenBrainz tokens (`listenbrainz.json`).

**Parity-critical details.** The rebuild MUST NOT write state into the image layer;
MUST keep secrets out of `settings.json` and backups; and MUST NOT introduce
plaintext token storage. A Deemix ARL is **never stored** — do not migrate one.
Evidence: `.ai-context/reconstruction/deployment-architecture.md:53-73`,
`.ai-context/reconstruction/security-requirements.md:83-99`,
`.ai-context/reconstruction/integration-contracts.md:311-320`.

---

### `RG-MIG-06` — Cutover, rollback and restore

**Build.** The cutover plan and its rollback:

1. **Freeze** the source install (stop the container) so no writer races the copy.
2. **Back up `/data`** (databases + secrets) and take a portable backup artifact. A
   backup is one gzip-compressed JSON file (settings, every watch with options, one
   record per library song) with **no music files**; the song list lets a restored
   install re-queue missing songs. Writing keeps at least two good copies (write to
   a temp name, flush, read back and verify, rename, then delete the oldest).
   Evidence: `.ai-context/reconstruction/integration-contracts.md:301-309`.
3. **Migrate** the datastore per `RG-MIG-01` … `RG-MIG-03` and move the
   `settings.json`/JSON state per `RG-MIG-04`, secrets per `RG-MIG-05`.
4. **Start the rebuild**, then verify with `04-verification-and-acceptance.md`
   (`RG-VER-04` persistence round-trip, `RG-VER-05` startup resumption).
5. **Confirm resumption**: the download queue, library upgrade and YouTube upgrade
   resume without loss and the reconcile log is seeded before the sweep.
6. **Rollback** by restoring the `/data` backup and starting the source install
   again; the markers (`RG-MIG-01`) let a restore-on-the-other-backend warn rather
   than silently mix data.

**Parity-critical details.** The cutover MUST preserve startup idempotence and
resumability; a restored install re-queues missing songs from the backup's song
list; the port and probe (`/api/health`, `/tmp/downtify.port`) behave as before.
Evidence: `.ai-context/reconstruction/deployment-architecture.md:157-197`,
`.ai-context/reconstruction/operational-requirements.md:29-37,125-132`,
`.ai-context/reconstruction/integration-contracts.md:301-309`.

## Compatibility & deviations

- **The markers warn, they do not block.** `DEV-05` MUST be preserved: a backend
  that is not the one the data was migrated to is allowed, with a warning. A rebuild
  MUST NOT turn this into a hard failure or a silent mix. Evidence:
  `.ai-context/reconstruction/known-deviations.md:54-64`.
- **The file-per-store layout may be an implementation detail.** Whether SQLite's
  six-file layout is a compatibility requirement or an implementation detail is
  unresolved (`Q-1`); a rebuild that collapses it MUST keep the same logical stores
  and the same migrator inputs. Evidence:
  `.ai-context/reconstruction/data-contracts.md:23`.
- **Hash-only secret storage survives migration.** A migrated auth store MUST remain
  hash-only; migrating to a plaintext store is a deviation. Evidence:
  `.ai-context/reconstruction/security-requirements.md:17-24,83-99`.
- **Backups carry no music.** A backup is portable metadata, not the library; the
  operator's `/downloads` is carried separately. Evidence:
  `.ai-context/reconstruction/integration-contracts.md:301-309`.

## Open questions

- `Q-1` — Whether the SQLite file-per-store layout MUST be reproduced on migration
  is unresolved. Evidence: `.ai-context/reconstruction/data-contracts.md:23`.
- `Q-2` — The writer of the `MIGRATED_TO_SQLITE` marker was not traced; its exact
  semantics are `unknown`. Evidence:
  `.ai-context/reconstruction/deployment-architecture.md:229-231`.
- `Q-3` — The migrator's orphan-skipping and checksum semantics were documented but
  never executed; a rebuild MUST exercise them end-to-end before cutover (`RG-UNK-07`).
  Evidence: `.ai-context/reconstruction/index.md:117`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/data-contracts.md` | 7-23, 84-104 |
| `.ai-context/reconstruction/deployment-architecture.md` | 53-73, 104-124, 157-197, 223-231 |
| `.ai-context/reconstruction/known-deviations.md` | 44-64 |
| `.ai-context/reconstruction/security-requirements.md` | 17-24, 83-99 |
| `.ai-context/reconstruction/integration-contracts.md` | 284-327 |
| `.ai-context/reconstruction/operational-requirements.md` | 29-37, 125-132 |
| `.ai-context/reconstruction/authorization-model.md` | 79-90 |
| `.ai-context/reconstruction/index.md` | 117 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
