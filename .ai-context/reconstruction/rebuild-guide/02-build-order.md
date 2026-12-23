# Build Order

> **Purpose.** This document gives the ordered plan for building the rebuild, from
> an empty workspace to a functionally complete service. Each ordered step is
> independently runnable and testable, states what to build, and ends with a
> **parity checkpoint** — the concrete comparison against the contract documents
> that proves the step matches the observed behaviour. The order is
> dependency-driven: a step MUST NOT begin before the parity checkpoint of the step
> it depends on holds.
>
> Evidence base: this reconstruction package (`.ai-context/reconstruction/`),
> principally `deployment-architecture.md`, `data-contracts.md`,
> `authorization-model.md`, `functional-capabilities.md`, `failure-behavior.md`,
> `operational-requirements.md`.

## Scope

- **In scope:** the ordered build sequence (`RG-STEP-01` … `RG-STEP-11`), the phase
  grouping, and the per-step parity checkpoint.
- **Out of scope:** the readiness gates (see `01-scope-and-readiness-gates.md`),
  the per-capability recipes (`03-per-capability-build-recipes.md`), the contract
  tests themselves (`04-verification-and-acceptance.md`) and migration
  (`05-migration-and-cutover.md`).
- **Compatibility target:** the process to be built MUST reproduce the observed
  startup order (`deployment-architecture.md`, "Startup sequence") and the
  in-process loop model (`operational-requirements.md` OPS-01), in the language of
  the rebuild.

## Phases

One line: **skeleton/config/deploy/health/logging → persistence+auth → download →
serving/WS → monitor → subsonic → integrations.**

| Phase | Steps | Outcome |
| --- | --- | --- |
| Foundation | `RG-STEP-01` | Process, config, volumes, health, logging |
| State & identity | `RG-STEP-02`, `RG-STEP-03` | Persistence; accounts, sessions, scopes |
| Core path | `RG-STEP-04`, `RG-STEP-05`, `RG-STEP-06` | Resolve → match → download → tag → catalog |
| Serving | `RG-STEP-07` | File routes, ranges, transcode, WebSocket |
| Automation | `RG-STEP-08` | Playlist monitor + never-give-up backoff |
| Compatibility | `RG-STEP-09` | Subsonic bridge |
| Completion | `RG-STEP-10` | Observability, operations, optional integrations |
| Alignment | `RG-STEP-11` | Rust/server consumes the shared JSON config the frontend hydrates |

Steps `RG-STEP-01` … `RG-STEP-06` are the core path to a usable product; `07` …
`11` complete the behaviour. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:9-208`,
`.ai-context/reconstruction/product-overview.md:36-58`.

## Ordered steps

| ID | Step | Depends on | Governed by |
| --- | --- | --- | --- |
| `RG-STEP-01` | Skeleton, config, deployment, health, logging | — | `deployment-architecture.md`, `operational-requirements.md` |
| `RG-STEP-02` | Persistence | `RG-STEP-01` | `data-contracts.md` |
| `RG-STEP-03` | Auth and authorization | `RG-STEP-02` | `authorization-model.md`, `security-requirements.md` |
| `RG-STEP-04` | Source resolution and match | `RG-STEP-03` | `external-services.md`, `integration-contracts.md` |
| `RG-STEP-05` | Download pipeline and queue | `RG-STEP-04` | `functional-capabilities.md` CAP-03/04, `failure-behavior.md`, `operational-requirements.md` OPS-06 |
| `RG-STEP-06` | Tagging and library catalog | `RG-STEP-05` | `functional-capabilities.md` CAP-05/06, `integration-contracts.md` INT-04 |
| `RG-STEP-07` | Serving, playback, WebSocket | `RG-STEP-06` | `api-contracts.md` API-30, `api-contracts/16-file-routes.md` |
| `RG-STEP-08` | Playlist monitor and backoff | `RG-STEP-07` | `failure-behavior.md` CAP-08, `operational-requirements.md` OPS-08/09 |
| `RG-STEP-09` | Subsonic bridge | `RG-STEP-08` | `api-contracts/15-subsonic.md`, `known-deviations.md` DEV-02 |
| `RG-STEP-10` | Observability, operations, integrations | `RG-STEP-09` | `operational-requirements.md`, `integration-contracts.md` |
| `RG-STEP-11` | Rust/server alignment with the shared config | `RG-STEP-07` | `config/downtify.config.json`, `known-deviations.md` DEV-14, `target-architecture/08` TA-813 |

---

### `RG-STEP-01` — Skeleton, config, deployment, health, logging

**Build.** The process; the two volumes (`/downloads`, `/data`) created at startup;
`.env` loading then env precedence; port resolution and the `/tmp/downtify.port`
write; the health endpoint; the logging sink with redaction of URL secrets.

**Parity checkpoint.** `GET /api/health` answers `{status:"ok",version}` and returns
`503 {status:"database_unavailable"}` **only** for an unreachable configured
PostgreSQL (never for SQLite); port precedence is `--port` → `DOWNTIFY_PORT`/`PORT`
→ `server.json` → `8000`; the two-volume split is a contract; log output redacts
signatures/tickets/tokens. Evidence:
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:211-223`,
`.ai-context/reconstruction/operational-requirements.md:29-37,125-132,153-168`,
`.ai-context/reconstruction/deployment-architecture.md:53-73`.

---

### `RG-STEP-02` — Persistence

**Build.** A dialect-agnostic store layer with SQLite-default and an optional
PostgreSQL backend, the same logical stores as `DATA-01` … `DATA-06`, the
migration runner and the migration markers.

**Parity checkpoint.** Every `DATA-*` store round-trips; timestamps are UTC text;
secrets are hash-only; the migration markers (`MIGRATED_TO_POSTGRES`,
`MIGRATED_TO_SQLITE`) **warn but never hard-fail** a healthy startup; the content
key — not the path — is the join key between a file and its catalog row. Evidence:
`.ai-context/reconstruction/data-contracts.md:7-104`,
`.ai-context/reconstruction/known-deviations.md:54-64`.

**Decision (PROPOSED, not observed).** The rebuild defaults to embedded SQLite and
treats PostgreSQL as optional; an optional Valkey cache MAY be added and MUST be
behaviourally transparent when absent. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:106-124`.

---

### `RG-STEP-03` — Auth and authorization

**Build.** Accounts with the two roles; scrypt password hashing; the ranked scope
model and a **default-deny** route table; browser sessions, device tokens,
signed URLs, WS tickets, pairing, Subsonic app passwords, and the same-site guard.

**Parity checkpoint.** Scope order is `public < client < user < admin` and access is
`held >= needed`; an unlisted route requires `admin`; the cookie is
`downtify_session` (HttpOnly, sliding 30 days); the device token is
`dtfy_<id>_<secret>` stored SHA-256; a signed URL signs `method + path + sorted
query`; a WS ticket is single-use and short-lived; pairing TTL is 300 s; every
comparison of a secret is constant-time. Evidence:
`.ai-context/reconstruction/authorization-model.md:25-137`,
`.ai-context/reconstruction/security-requirements.md:9-24,39-50,68-81`.

---

### `RG-STEP-04` — Source resolution and match

**Build.** Keyless Spotify-embed metadata resolution; Deezer/iTunes/YouTube-Music
enrichment; URL classification; YouTube Music search/match with version-variant
rejection; the quality ladder.

**Parity checkpoint.** No Spotify credentials are used; a result is accepted only if
its title resembles the source and shares ≥1 artist, version variants are rejected
unless the source is that version, closest duration wins, search is retried with
swapped word order, and **no acceptable match fails the track rather than
downloading the wrong song**; the quality bands are
`lossless > high > mid > low > poor > trash`. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:9-74`,
`.ai-context/reconstruction/integration-contracts.md:43-58,80-94`.

---

### `RG-STEP-05` — Download pipeline and queue

**Build.** A persistent, resumable queue; a bounded-concurrency worker; the three
pause mechanisms (queue pause, focus lock, memory guard); the disk guard; staging
`in-progress/` → `completed/`; live progress over WebSocket.

**Parity checkpoint.** The queue is persistent and restored at startup with
staggered ramp-up; concurrency is bounded by a setting with separate maintenance
slots; downloads pause (never fail) when free space drops below the configured
limit; a half-finished file is never inside the music folder; progress is pushed,
not polled. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:48-60`,
`.ai-context/reconstruction/operational-requirements.md:54-60`,
`.ai-context/reconstruction/deployment-architecture.md:62-65`.

---

### `RG-STEP-06` — Tagging and library catalog

**Build.** Tags, cover art, lyrics provider chain, naming/organization, M3U; the
library index, metadata cache, visibility rules, reconcile, and the catalog worker.

**Parity checkpoint.** Tag frames match the documented containers (ID3 / Vorbis /
MP4), **no MusicBrainz IDs are written**, lyrics fall through lrclib → NetEase →
Kugou, filenames come from a template with invalid characters stripped, the catalog
is keyed by the content key, admin-hidden items stay hidden across moves, and the
`in-progress/` → `completed/` staging guarantees no partial file enters the library.
Evidence: `.ai-context/reconstruction/functional-capabilities.md:78-108`,
`.ai-context/reconstruction/integration-contracts.md:96-127`,
`.ai-context/reconstruction/target-architecture.md:124-131`.

---

### `RG-STEP-07` — Serving, playback, WebSocket

**Build.** Library file routes outside `/api` with byte ranges; online-audio caching
with seeking; on-the-fly transcode; the single WebSocket at `/api/ws` carrying
library/queue/device pushes and playback-sync signalling.

**Parity checkpoint.** File responses carry `Accept-Ranges` and support seeking; the
transcoded marker header is `X-Downtify-Transcoded` and is disclosed in CORS
expose-headers; the ETag middleware conditionally caches the five named list paths;
a denied WebSocket is closed `4401` before accept. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:112-122`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:76-78,148-167,181-189`.

---

### `RG-STEP-08` — Playlist monitor and backoff

**Build.** The 60 s monitor sweep; watch scheduling (interval, daily+ anchored at a
local time); per-track re-fetch; artist catalogue completeness; the failure backoff;
the reconcile sweep; "wanted" surfacing.

**Parity checkpoint.** The sweep wakes every 60 s; whole-day intervals snap to
`DOWNTIFY_MONITOR_SYNC_TIME`; a failing song waits
`(time failing) / 4`, clamped to `MIN_WAIT = 1 h` .. `MAX_WAIT = 7 days`, and is
**never given up on**; a changed condition (new Downtify/yt-dlp version, different
sources) resets all waits; the reconcile log is persisted **before** the sweep.
Evidence: `.ai-context/reconstruction/operational-requirements.md:68-84`,
`.ai-context/reconstruction/failure-behavior.md:101-118`.

---

### `RG-STEP-09` — Subsonic bridge

**Build.** The `/rest/<method>` catch-all; the three sign-in modes; the response
envelope (XML/JSON/JSONP); the id scheme; the per-account store; the media routes.

**Parity checkpoint.** Errors are **HTTP 200 with an in-body failed status**;
`version="1.16.1"` and `openSubsonic=true`; the account password is rejected (only
the app password works); `apiKey` conflicts with `u`/`p`; failed sign-ins are
limited to 20 per 300 s; `getOpenSubsonicExtensions` is the only public method.
Evidence: `.ai-context/reconstruction/api-contracts/15-subsonic.md:97-155`,
`.ai-context/reconstruction/known-deviations.md:21-32`.

---

### `RG-STEP-10` — Observability, operations, integrations

**Build.** The update check; scheduled backups with restore; notifications;
maintenance coordinator with focus mode; mDNS; and each optional integration
(ListenBrainz, Navidrome, slskd, Deemix, Aurral, companion, Discord bot, AI/MCP).

**Parity checkpoint.** Every loop is an in-process task that is started after the
stores open and cancelled on shutdown; a loop failure never stops the server;
optional integrations are **off-and-inert** until enabled; a failed notification
logs only the channel and HTTP status; backups keep at least two good copies; all
outbound calls honour the proxy policy. Evidence:
`.ai-context/reconstruction/operational-requirements.md:11-27,101-124,184-189`,
`.ai-context/reconstruction/integration-contracts.md:180-242,311-327`.

---

### `RG-STEP-11` — Rust/server alignment with the shared config

**Build.** Make the Rust server consume the **generated shared config** —
`crates/downtify-core/src/generated/config.rs`, projected from
`config/downtify.config.json` by `scripts/gen-config.mjs` — instead of hand-coded
literals, so the backend serves exactly the mount points and paths the Vue
frontend **hydrates at run time**: the API prefix (`server.apiPrefix`, default
`/api`), the single WebSocket path (`server.wsPath`, default `/api/ws`), and the
app/version metadata (`app.version`). Keep the same `.env`-then-env precedence
established in `RG-STEP-01`, so a value set in the environment still wins over
the JSON default on **both** sides.

**Parity checkpoint.** The generated Rust constants equal the JSON source — the
`scripts/gen-config.mjs --check` gate passes; the server mounts the API under
`server.apiPrefix` and the single WebSocket under `server.wsPath`, matching the
prefix and path the frontend hydrates (`frontend/src/config.ts` →
`frontend/src/model/api.js`'s `socketURL()`); `GET /api/health` reports
`app.version`; editing `config/downtify.config.json` regenerates **both** the TS
and the Rust module, with no hand-edited literal drifting from the JSON. Evidence:
`scripts/gen-config.mjs:1-23`, `config/downtify.config.json`,
`crates/downtify-core/src/generated/config.rs`, `frontend/src/config.ts:31-44`,
`.ai-context/reconstruction/target-architecture/08-frontend-target-and-migration-path.md`
(`TA-813`).

**Status (2026-12-24).** **Open — Rust side.** The frontend half is complete
(`TA-813`; `DEV-14` resolved on the Vue side). This step is the Rust work the
maintainers asked to be recorded as `RG-STEP-{NN}`; it MUST NOT be started by
editing `.rs` files from the frontend task — it is a discrete server task.

## Compatibility & deviations

- **Order is semantic, not cosmetic.** The startup resumptions MUST run in order
  (ownership backfill → liked-songs → library upgrade → download queue → YouTube
  upgrade), and the reconcile log MUST be seeded before the sweep. Evidence:
  `.ai-context/reconstruction/deployment-architecture.md:157-197`.
- **Steps 1–6 are the core path.** A rebuild MAY stop after `RG-STEP-06` for a
  usable downloader, but MUST NOT claim equivalence to the observed system without
  `RG-STEP-07` … `RG-STEP-11`.
- **One config, both sides.** The shared JSON config is a **two-sided contract**:
  `RG-STEP-11` requires the Rust server to read the generated constants, so a
  single edit to `config/downtify.config.json` moves the API prefix, the WS path
  and the version on the backend and (via the hydrated TS module, `TA-813`) on the
  frontend together. The frontend half is done; the Rust half is `RG-STEP-11`
  (**open**). Evidence:
  `.ai-context/reconstruction/target-architecture/08-frontend-target-and-migration-path.md`
  (`TA-813`), `frontend/src/config.ts:31-44`.
- **The monitor never gives up.** `RG-STEP-08`'s backoff is a deliberate
  never-permanently-fail policy; a rebuild MUST NOT add a give-up cap. Evidence:
  `.ai-context/reconstruction/failure-behavior.md:101-106`.
- **The external tools stay external.** yt-dlp/ffmpeg/Deno remain subprocesses
  under the rebuild (PROPOSED decision, not observed); their version pinning and
  self-repair path MUST be reproduced. Evidence:
  `.ai-context/reconstruction/target-architecture.md:77,132-142`,
  `.ai-context/reconstruction/operational-requirements.md:119-123`.

## Open questions

- `Q-1` — Whether `RG-STEP-02` MUST reproduce the SQLite **file-per-store** layout
  or MAY collapse it is unresolved; PostgreSQL collapses the stores into one
  database. Evidence: `.ai-context/reconstruction/data-contracts.md:23`.
- `Q-2` — The supervision/restart policy for a crashed background loop (started at
  `RG-STEP-10`) is `unknown`; a rebuild MUST choose and document one. Evidence:
  `.ai-context/reconstruction/operational-requirements.md:184-189`.
- `Q-3` — Whether the optional Valkey cache (PROPOSED) is adopted is a program
  decision; if adopted it MUST be transparent when absent. Evidence:
  `.ai-context/reconstruction/deployment-architecture.md:11-22`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/deployment-architecture.md` | 53-73, 106-124, 157-197 |
| `.ai-context/reconstruction/operational-requirements.md` | 11-27, 29-37, 54-60, 68-84, 101-132, 153-189 |
| `.ai-context/reconstruction/authorization-model.md` | 25-137 |
| `.ai-context/reconstruction/security-requirements.md` | 9-24, 39-50, 68-81 |
| `.ai-context/reconstruction/functional-capabilities.md` | 9-208 |
| `.ai-context/reconstruction/failure-behavior.md` | 101-118 |
| `.ai-context/reconstruction/integration-contracts.md` | 43-94, 96-127, 180-242, 311-327 |
| `.ai-context/reconstruction/external-services.md` | 15-26 |
| `.ai-context/reconstruction/data-contracts.md` | 7-104 |
| `.ai-context/reconstruction/known-deviations.md` | 21-32, 54-64, 149-197 |
| `.ai-context/reconstruction/target-architecture/08-frontend-target-and-migration-path.md` | `TA-813` (shared-config runtime hydration) |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 76-78, 148-167, 181-189, 211-223 |
| `.ai-context/reconstruction/api-contracts/15-subsonic.md` | 97-155 |
| `.ai-context/reconstruction/target-architecture.md` | 77, 124-142 |
| `.ai-context/reconstruction/product-overview.md` | 36-58 |
| `config/downtify.config.json` (rebuild) | shared config source of truth |
| `scripts/gen-config.mjs` (rebuild) | 1-23 (generator; `--check` gate) |
| `crates/downtify-core/src/generated/config.rs` (rebuild) | generated Rust constants |
| `frontend/src/config.ts`, `frontend/src/model/api.js` (rebuild) | 23-33; `socketURL()` (runtime hydration) |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-24 — repo at /Users/daisoncarino/Projects/downtify;
`RG-STEP-11` added for the Rust/server shared-config alignment
(`target-architecture/08` TA-813, `known-deviations.md` DEV-14).
