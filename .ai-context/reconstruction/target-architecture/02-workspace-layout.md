# Target Architecture 02 — Workspace Layout

> **Status: PROPOSED. Not observed, not approved.** A design opinion for
> `~/Projects/downtify-rust`, not a finding about the existing system.
>
> **Purpose.** This sub-document fixes the *physical shape* of the Rust codebase:
> one Cargo workspace, two binaries and a set of library crates, each mapped to a
> `RES-*` responsibility boundary from `integration-contracts.md`. The rebuild
> team needs this so that the "responsibility becomes a boundary" principle
> (TA-103) has a concrete landing place, and so provider changes stay local.
> Crate names here are illustrative; the **split**, not the names, is the design.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-201 | Workspace root with two binaries (`downtify-server`, `downtify-cli`) | proposed |
| TA-202 | Crate `downtify-core` — domain types, ids, errors, config, scopes, proxy | proposed |
| TA-203 | Crate `downtify-db` — pools, migrations, dialect abstraction | proposed |
| TA-204 | Crate `downtify-auth` — users, sessions, tokens, tickets, signed URLs, OIDC | proposed |
| TA-205 | Crate `downtify-sources` — link resolution and alternative sources | proposed |
| TA-206 | Crate `downtify-download` — queue, semaphore, disk guard, staging, drivers | proposed |
| TA-207 | Crate `downtify-tagging` — tags, cover, lyrics, naming, M3U, loudness, replaygain | proposed |
| TA-208 | Crate `downtify-library` — catalog, catalog worker, trash, hand-replaced, metadata cache | proposed |
| TA-209 | Crate `downtify-monitor` — watch loop, backoff, reconcile, playlist cache | proposed |
| TA-210 | Crate `downtify-subsonic` — `/rest/<method>` bridge | proposed |
| TA-211 | Crate `downtify-integrations` — listenbrainz, navidrome, notifications, backups, update, mdns | proposed |
| TA-212 | Binary `downtify-server` — axum app, middleware, static SPA, WS, lifespan | proposed |
| TA-213 | Binary `downtify-cli` — `web`, `auth-reset`, `db-migrate`, trash worker | proposed |
| TA-214 | `RES-*` → crate boundary map | proposed |

## Scope

In scope: the workspace tree, the two binaries, the library crates and their
`RES-*` mapping, plus the dependency direction between crates. Out of scope: the
libraries each crate uses (sub-document 03), the storage layer internals
(sub-document 04), the cache component (sub-document 05) and the server wiring
(sub-document 06).

## Body

### Workspace tree (ta-201)

**TA-201 — Workspace root with two binaries.** A single Cargo workspace holds the
two binaries (the server and the CLI) plus the library crates. The split mirrors
the pre-expansion §2 tree. Evidence:
`.ai-context/reconstruction/target-architecture.md:33-56` (pre-expansion §2).

```text
downtify-rust/
  Cargo.toml                 # workspace
  crates/
    downtify-server/         # binary: axum app, middleware, static SPA, WS, lifespan
    downtify-cli/            # binary: subcommands web | auth-reset | db-migrate
    downtify-core/           # domain types, ids, errors, config, scopes
    downtify-db/             # sqlx pools, migrations, dialect abstraction
    downtify-auth/           # users, sessions, device tokens, tickets, signed URLs, OIDC
    downtify-download/       # queue, semaphore, disk guard, staging, yt-dlp/ffmpeg drivers
    downtify-sources/        # spotify embed, ytmusic, slskd, deemix, deezer, itunes
    downtify-tagging/        # tags, cover, lyrics, naming, M3U, loudness, replaygain
    downtify-library/        # catalog, catalog worker, trash, hand-replaced, metadata cache
    downtify-monitor/        # watch loop, backoff, reconcile, playlist cache
    downtify-subsonic/       # /rest/<method> bridge
    downtify-integrations/   # listenbrainz, navidrome, notifications, backups, update, mdns
  Dockerfile
  docker-compose.yml
  .env.example
```

### Crate responsibilities (ta-202…ta-213)

Each record names the crate and the `RES-*` responsibilities it owns. Names are
illustrative.

**TA-202 — `downtify-core`.** Shared primitives every other crate depends on:
domain types, stable ids, the error taxonomy, configuration/env loading, the
ranked scope definitions and the outbound-proxy policy (`RES-13`). It depends on
no sibling crate, so it sits at the bottom of the dependency graph. *Observed
baseline:* proxy resolution is a single shared config applied to all outbound
clients. Evidence: `.ai-context/reconstruction/integration-contracts.md:273-282`.

**TA-203 — `downtify-db`.** The dialect-aware persistence boundary (`RES-15`,
`DATA-00`): connection pools, placeholder translation, migration runner, the
file-per-store resolution, and the SQLite→PostgreSQL migrator. Detail in
sub-document 04. Evidence: `.ai-context/reconstruction/data-contracts.md:7-23`.

**TA-204 — `downtify-auth`.** Users, sessions, device tokens, WS tickets, pairing
codes, signed URLs and OIDC (`SEC-AUTH-*`). Owns the credential hashing/comparison
mechanics and the scope-resolution primitives used by the server's auth layer.
Evidence: `.ai-context/reconstruction/authorization-model.md:10-23`.

**TA-205 — `downtify-sources`.** Resolving a pasted link into metadata (`RES-01`)
and the alternative audio sources slskd / Deemix / SoundCloud (`RES-09`), plus
the Spotify companion provider surface (`RES-17`). One module per provider so a
provider change is local (TA-103). Evidence:
`.ai-context/reconstruction/integration-contracts.md:20-39,78-95,218-228`.

**TA-206 — `downtify-download`.** The download pipeline: the queue, the parallel
download semaphore, the disk guard, the `in-progress/` → `completed/` staging,
and the yt-dlp/ffmpeg drivers (`RES-02`, `RES-11`). It owns the acquisition
responsibility and the yt-dlp self-repair path. Evidence:
`.ai-context/reconstruction/integration-contracts.md:60-74,253-262`,
`.ai-context/reconstruction/failure-behavior.md:33-49`.

**TA-207 — `downtify-tagging`.** Conversion and tagging (`RES-03`), the lyrics
provider chain (`RES-04`), cover-art selection (`RES-05`), recording identity /
ISRC (`RES-06`), naming, M3U, loudness and ReplayGain. The tag-frame and loudness
parity risks live here (sub-document 07). Evidence:
`.ai-context/reconstruction/integration-contracts.md:96-139`.

**TA-208 — `downtify-library`.** The catalog, the catalog worker, the trash,
hand-replaced-file protection and the metadata cache (`CAP-06`). Owns the content
key identity semantics (`DATA-01`). Evidence:
`.ai-context/reconstruction/data-contracts.md:25-45`,
`.ai-context/reconstruction/failure-behavior.md:77-86`.

**TA-209 — `downtify-monitor`.** The watch loop, the retry backoff that never
gives up, the slower reconcile sweep and the playlist cache (`CAP-08`). Evidence:
`.ai-context/reconstruction/operational-requirements.md:68-84`,
`.ai-context/reconstruction/failure-behavior.md:101-118`.

**TA-210 — `downtify-subsonic`.** The `/rest/<method>` bridge that speaks the
Subsonic convention (HTTP 200 + in-body status), self-authenticating because of
that convention. Evidence:
`.ai-context/reconstruction/api-contracts/15-subsonic.md`,
`.ai-context/reconstruction/known-deviations.md:21-32`.

**TA-211 — `downtify-integrations`.** The optional external integrations:
ListenBrainz (`RES-07`), Navidrome (`RES-08`), notifications (`RES-10`), the
self-contained backup writer, the GitHub update check (`RES-16`) and mDNS
announcement (`RES-12`). Each is off-and-inert until enabled. Evidence:
`.ai-context/reconstruction/integration-contracts.md:141-166,244-309`.

**TA-212 — `downtify-server` (binary).** The axum application: the layered
router, the middleware chain, the static SPA mount, the WebSocket endpoint and
the process lifespan (startup/shutdown). Detail in sub-document 06. Evidence:
`.ai-context/reconstruction/target-architecture.md:81-106` (pre-expansion §4).

**TA-213 — `downtify-cli` (binary).** The subcommands `web`, `auth-reset`,
`db-migrate` and the trash worker, including the graceful in-process restart
(`DEV-12`). Evidence: `.ai-context/reconstruction/known-deviations.md:123-127`,
`.ai-context/reconstruction/operational-requirements.md:125-132`.

### RES → crate boundary map (ta-214)

**TA-214.** Every `RES-*` responsibility from `integration-contracts.md` maps to
exactly one owning crate. This is the operational form of TA-103.

| `RES-*` | Responsibility | Owning crate |
| --- | --- | --- |
| RES-01 | Resolve a pasted link into metadata | `downtify-sources` |
| RES-02 | Find and fetch the audio | `downtify-download` |
| RES-03 | Convert audio and write tags | `downtify-tagging` |
| RES-04 | Produce lyrics | `downtify-tagging` |
| RES-05 | Find cover art | `downtify-tagging` |
| RES-06 | Recording identity (ISRC / fingerprint) | `downtify-tagging` |
| RES-07 | Scrobble plays (ListenBrainz) | `downtify-integrations` |
| RES-08 | Keep an external music server in sync (Navidrome) | `downtify-integrations` |
| RES-09 | Alternative audio sources (slskd/Deemix/SoundCloud) | `downtify-sources` |
| RES-10 | Operator notifications (Discord/ntfy/Gotify/webhook) | `downtify-integrations` |
| RES-11 | Detect and self-repair the YouTube path | `downtify-download` |
| RES-12 | LAN discovery (mDNS) | `downtify-integrations` |
| RES-13 | Route outbound HTTP through a proxy | `downtify-core` |
| RES-14 | AI assistant over MCP | `downtify-integrations` |
| RES-15 | Persist all state | `downtify-db` |
| RES-16 | Check for a newer release | `downtify-integrations` |
| RES-17 | Read a user's personal Spotify mixes | `downtify-sources` |
| RES-18 | Serve the companion radio feature | `downtify-server` |

Evidence for the responsibilities and their default providers:
`.ai-context/reconstruction/integration-contracts.md:20-39`.

### Dependency direction

The intended direction is `server` and `cli` → feature crates → (`auth`, `db`,
`core`) → `core`. No feature crate depends on `downtify-server`. This keeps the
binaries thin and the responsibility crates independently testable, matching the
package's contract-based verification strategy (each `RES-*` boundary testable on
its own). Evidence: `.ai-context/reconstruction/rebuild-guide.md:76-97`.

## Compatibility & deviations

- The workspace split is **illustrative**; a rebuild MAY choose different crate
  names or fewer crates, provided each `RES-*` boundary (TA-214) stays a local
  change (TA-103, TA-120).
- `RES-18` (radio) is owned by `downtify-server` in this proposal because the
  package records the radio upstream/provider as **not investigated**; if a
  concrete provider is later identified, ownership may move to
  `downtify-integrations`. Evidence:
  `.ai-context/reconstruction/integration-contracts.md:294-299`.

## Open questions

- **Q-2101.** Should `downtify-auth`, `downtify-db` and `downtify-core` be one
  crate or three? The split is proposed for boundary clarity only; nothing in the
  contract documents requires it.
- **Q-2102.** Where does the Doctor / audio-hash cache live — a dedicated crate or
  under `downtify-library`? The package records the Doctor stores (`DATA-05`) but
  not a crate boundary for them. *unknown*.
- **Q-2103.** Does the radio feature (`RES-18`) have an upstream provider that
  warrants its own module? Recorded as **not investigated** in the package.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 33-56, 81-106 |
| `.ai-context/reconstruction/integration-contracts.md` | 20-39, 60-95, 96-166, 218-228, 244-309 |
| `.ai-context/reconstruction/data-contracts.md` | 7-45 |
| `.ai-context/reconstruction/authorization-model.md` | 10-23 |
| `.ai-context/reconstruction/operational-requirements.md` | 68-84, 125-132 |
| `.ai-context/reconstruction/failure-behavior.md` | 33-49, 77-86, 101-118 |
| `.ai-context/reconstruction/known-deviations.md` | 21-32, 123-127 |
| `.ai-context/reconstruction/rebuild-guide.md` | 76-97 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
