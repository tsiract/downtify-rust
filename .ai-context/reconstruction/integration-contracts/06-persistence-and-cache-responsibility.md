# Persistence and Cache Responsibility

> Purpose-first: this file carries the **technology records** (`INT-*`) for how
> Downtify keeps durable state and for the **new** responsibility of caching
> derived data and coordinating ephemeral cross-session state. Capability layer:
> `RES-15` (persist all state) and `RES-19` (cache and ephemeral coordination).
> Technology record: the dialect-aware database abstraction (SQLite/PostgreSQL),
> the self-contained backup writer, and — as a **PROPOSED** rebuild decision —
> **Valkey** for cache and ephemeral-coordination duties.
> Companion documents: `data-contracts.md` (`DATA-*`), `deployment-architecture.md`,
> `target-architecture.md`, `operational-requirements.md` (OPS-07),
> `01-responsibility-model.md`.
> Evidence: `downtify/core/db/`, `downtify/core/backup.py`,
> `downtify/web/etag.py`, `downtify/tagging/`, `downtify/playlists/`,
> `downtify/monitor/`, `downtify/auth/core.py`, `downtify/player/`.

## Scope

In scope: the durable persistence boundary (`INT-20`), the backup boundary
(`INT-22`), and the new cache/ephemeral-coordination responsibility `RES-19` with
its proposed carrier `INT-23` (Valkey). Out of scope: the store list and
invariants (see `data-contracts.md`) and the concrete interface operations that
read/write state (`api-contracts/`).

## Body — technology records

### INT-20 — Persistence boundary

**Responsibility carried:** RES-15. **Technology:** a dialect-aware database
abstraction (`downtify/core/db/`) over **SQLite** (default, file-per-store) or
**PostgreSQL** (`DATABASE_URL` / `POSTGRES_HOST`). `db_target('<name>', dir)`
resolves each logical store.

**Contract / guarantees.** On SQLite `healthcheck()` is `None`; only PostgreSQL
gets a `select 1` liveness. PostgreSQL collapses all logical groups into one
database; SQLite keeps one file per store. Durable state — the library catalog,
watches, users/sessions, activity/traffic, doctor caches, settings — lives here;
see `data-contracts.md` (`DATA-00`..`DATA-06`) for the store list and invariants.

Evidence: `downtify/core/db/`, `downtify/web/app.py:48,611,657`, `system.py:58-72`,
`deployment-architecture.md` ("Database backends"), `data-contracts.md`.

### INT-22 — Backups (self-contained, not external)

**Responsibility carried:** RES-15 (durability). Not an external service but a
boundary worth recording: a backup is one gzip-compressed JSON file (settings,
every watch with options, one record per library song). **Music files are not in
a backup**; the song list lets a restored install re-queue missing songs.

**Guarantees.** Writing never leaves fewer than two good copies: write to a temp
name, flush, read back and verify, then rename; the oldest is then deleted so the
newest two remain.

Evidence: `downtify/core/backup.py:1-15`, `downtify/web/routes/backups.py`,
`operational-requirements.md` OPS-12.

### INT-23 — Valkey (cache and ephemeral coordination) — **PROPOSED**

**Responsibility carried:** RES-19. **Status: PROPOSED (not observed, not
approved).** Valkey is a Redis-wire-compatible in-memory data store. The rebuild
target adopts it to carry Downtify's caching and short-lived "ephemeral
coordination" duties, and to host WebSocket pub/sub and the buffered traffic
counters. It is **optional**: with no Valkey configured the rebuild MUST fall
back to the current built-ins (in-process maps, on-disk files, SQLite tables).

> Identifier note: this record is registered as **`INT-23`** (not `INT-19`)
> because `INT-19` is already the observed outbound-proxy contract
> (`05-operational-integrations.md`). Stable identifiers are never renumbered.

**Which caches/state move to Valkey (PROPOSED).** The following duties exist in
the observed system and are the proposed Valkey tenants. For each row, the
observed carrier and its evidence are real; the Valkey mapping is proposed.

| # | Duty (observed) | Observed carrier | Evidence | Proposed Valkey role |
| --- | --- | --- | --- | --- |
| 1 | Large JSON listing ETag / response reuse | Body-hash ETag computed in the ASGI middleware; no stored state | `downtify/web/etag.py:18,64-79`; registered `downtify/web/app.py:947-956` | Optional server-side **response/listing cache** keyed by path+principal; the ETag digest itself stays computed per response |
| 2 | Embedded cover art (`/cover`) | On-disk `CoverArtCache`, keyed by content key + file mtime/size | `downtify/tagging/cover_cache.py:18-95`; init `downtify/web/app.py:479-481` | Bytes cached under `downtify:cover:<content_key>`, invalidated on mtime/size change |
| 3 | Cover thumbnails by size | On-disk `CoverThumbs`, keyed by resolved path + size + mtime; ffmpeg scaling | `downtify/tagging/cover_thumbs.py:30-34,58-103`; init `downtify/web/app.py:475-477` | Thumb bytes under `downtify:cover_thumb:<hash>:<size>`; sizes 150/300/600 |
| 4 | Lyrics lookups (hit/miss per provider) | DB table `lyrics_lookups` (SQLite/PG); miss TTL 30 days | `downtify/tagging/lyrics_cache.py:23,60-129` | `downtify:lyrics:<song_key>:<provider>` with a miss TTL (`DEFAULT_MISS_TTL_DAYS = 30`) |
| 5 | Spotify playlist metadata | `PlaylistSpotifyCache` persisted in the library DB | `downtify/playlists/spotify_cache.py:1-60` | `downtify:spotify:playlist:<id>` cache with a bounded TTL |
| 6 | Monitor reconcile result / playlist cache | `ReconcileLog` in `<data>/monitor_reconcile.json` (a note beside the DBs; safe to lose) | `downtify/monitor/reconcile_log.py:1-40` | Reconcile summary under `downtify:monitor:reconcile` (durable copy still in the DB/log) |
| 7 | Rate limiting (sign-in/Subsonic) | In-process `RateLimiter` (thread-safe deque per key) | `downtify/auth/core.py:339-371` | `downtify:rl:<scope>:<key>` counters with the window TTL |
| 8 | WebSocket tickets | In-process `TicketStore`, single-use, TTL 60 s | `downtify/auth/core.py:310-334,117` | `downtify:ticket:<sha256>` with `WS_TICKET_TTL_SECONDS = 60` |
| 9 | Device pairing sessions | In-process `PairingStore`, TTL 300 s, single-use | `downtify/auth/core.py:211-308,115` | `downtify:pair:<id>` with `PAIRING_TTL_SECONDS = 300` |
| 10 | Device presence (auto-sync groups) | In-process `Presence`, timeout 90 s, heartbeat 30 s ("Memory only") | `downtify/player/presence.py:27-29,57-64` | `downtify:presence:<user>:<client>` with `PRESENCE_TIMEOUT = 90 s` |
| 11 | Checked session/token trust window | In-process cache, 30 s | `downtify/auth/core.py:110-113` | Optional `downtify:signin:<token_hash>` with `SIGN_IN_CACHE_SECONDS = 30` |

**Deliberately NOT moved to Valkey (PROPOSED).** Caches that hold large binary or
durable content stay on their observed carrier, because moving them gains little
and risks data loss:

- **Stream cache** and **music-video preview cache** — on-disk LRU of audio/video
  files (`DEFAULT_STREAM_CACHE_MB = 1024`, `DEFAULT_VIDEO_PREVIEW_CACHE_MB = 512`).
  Evidence: `downtify/player/stream.py:152-158,234-261`.
- **Library metadata cache** — per-file display metadata, a SQLite/PG table
  (`META_VERSION = 9`). Evidence: `downtify/library/metadata_cache.py:1-33`.
- **Library paths/listing snapshot** — in-memory + SQLite snapshot used by the UI.
  Evidence: `downtify/library/paths_cache.py:1-40`.

**TTL / keyspace guidance (PROPOSED).** Use a single `downtify:` key prefix with a
per-area second segment (`cover`, `cover_thumb`, `lyrics`, `spotify`, `monitor`,
`rl`, `ticket`, `pair`, `presence`, `signin`). Prefer event-driven invalidation
(content key + mtime/size) for derived art; use explicit TTLs for the ephemeral
duties at the values in the table above (they already match the observed
constants). The `@<principal>`/`@<user>` discriminator MUST appear in any key
whose value differs per account so two accounts never share a cached row
(observed rule: "two accounts that see different rows never share one",
`downtify/web/etag.py:6`).

**Optional-with-fallback rule (PROPOSED, rebuilt-system obligation).** Valkey is
OPTIONAL. If it is unset or unreachable the rebuild MUST:
- **MUST** keep serving with the built-in fallbacks (in-process maps, on-disk
  files, SQLite tables) listed above — a missing cache degrades performance, not
  correctness;
- **MUST NOT** lose durable state — everything in `data-contracts.md` stays in
  SQLite/PostgreSQL regardless of Valkey;
- **SHOULD** log the fallback once, not per request;
- **MUST** treat cached entries as disposable (safe to lose, like
  `monitor_reconcile.json` is today).

**Single-container deviation.** Adopting Valkey adds a second service and is
therefore a **deliberate deviation** from the observed "one container, no
sidecars" topology. The observed deployment states "There is no separate worker,
queue process, scheduler or reverse proxy in the packaged deployment"
(`deployment-architecture.md:20-21`), and the Rust target's first design
principle is "One binary, one process, one container. No new services, brokers or
sidecars" (`target-architecture.md` §1). `INT-23` is the one approved exception,
and only because it is optional. See `target-architecture.md` and the
`index.md` coverage table for where this deviation must be reconciled.

## Compatibility & deviations

- **INT-20 / INT-22** reproduce the previously published records with no
  behavioural deviation.
- **INT-23 is a PROPOSED deviation from the observed topology** (one container,
  no sidecars). It is optional-with-fallback; durable state remains in the
  database (`data-contracts.md`) — the cache service carries only disposable
  data and short-lived coordination state.
- The rebuild MUST NOT relocate durable state (`data-contracts.md` `DATA-*`) into
  Valkey; that would break the backup/restore and migration contracts.

## Open questions

- **Q-06-1** — Should `RES-19` be required or optional in the rebuild? This file
  proposes **optional**; confirm with the rebuild team. Status: **PROPOSED**.
- **Q-06-2** — Whether Valkey should also carry the buffered traffic counters
  (`OPS-07`) and WebSocket pub/sub, or only the cache/ephemeral duties listed
  here. Status: **PROPOSED / unresolved**.
- **Q-06-3** — Exact TTLs for the Spotify-playlist cache (`#5`) and the listing
  response cache (`#1`) are not pinned by any observed constant. Status:
  **unknown**.
- **Q-06-4** — Whether the observed `sign_in_cache` (`#11`) is worth moving at a
  30 s window. Status: **inferred**.

## Evidence index

| Claim | Evidence |
| --- | --- |
| INT-20 persistence boundary | `downtify/core/db/`, `downtify/web/app.py:48,611,657`, `system.py:58-72`, `data-contracts.md` |
| INT-22 backups | `downtify/core/backup.py:1-15`, `downtify/web/routes/backups.py` |
| ETag middleware (#1) | `downtify/web/etag.py:18,64-79`, `downtify/web/app.py:947-956` |
| Cover cache (#2) | `downtify/tagging/cover_cache.py:18-95`, `downtify/web/app.py:479-481` |
| Cover thumbs (#3) | `downtify/tagging/cover_thumbs.py:30-34,58-103`, `downtify/web/app.py:475-477` |
| Lyrics cache (#4) | `downtify/tagging/lyrics_cache.py:23,60-129` |
| Spotify playlist cache (#5) | `downtify/playlists/spotify_cache.py:1-60` |
| Reconcile cache (#6) | `downtify/monitor/reconcile_log.py:1-40` |
| Rate limiter (#7) | `downtify/auth/core.py:339-371` |
| Tickets (#8) | `downtify/auth/core.py:310-334,117` |
| Pairing (#9) | `downtify/auth/core.py:211-308,115` |
| Presence (#10) | `downtify/player/presence.py:27-29,57-64` |
| Stream/video caches (excluded) | `downtify/player/stream.py:152-158,234-261` |
| Metadata / listing caches (excluded) | `downtify/library/metadata_cache.py:1-33`, `downtify/library/paths_cache.py:1-40` |
| Single-container deviation | `deployment-architecture.md:20-21`, `target-architecture.md` §1 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
