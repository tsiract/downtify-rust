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

**Status (2026-12-25).** **Built — the client-parity gaps below are now closed
except `RG-SUB-08`.** The
bridge exists: `crates/downtify-server/src/subsonic/` (`index`/`params`/`protocol`/
`service`/`views`, ~2.7k lines) plus `crates/downtify-server/src/routes/subsonic.rs`
(~2.5k lines), mounted at `crates/downtify-server/src/lib.rs:407`
(`.merge(routes::subsonic::router())`). It answers `/rest/<method>`, carries the
`API-31` method set, bridges the share family onto the app's public-playlist
sharing (`RG-SUB-03`), and stubs only the podcast/radio/video families to empty
objects (per the contract). The `RG-SUB-*` rows below record the client-parity
work; the only Subsonic-adjacent code *outside* the bridge is the app-password
creation endpoint (`POST /api/auth/subsonic`) in
`crates/downtify-server/src/routes/auth.rs`.

**Client-driven gaps (a real client needs more than the original).** The contract
above (`API-31`, `api-contracts/15-subsonic.md`) records what the **original Python
server** implemented. A first-party Subsonic/OpenSubsonic client — **Substreamer**
(React Native; cloned for reference at `~/Projects/substreamer`) — exercises the
surface more fully, so the rebuild MUST also close these gaps. Each row is a TODO
for `RG-STEP-09`; the `RG-SUB-*` ids are the tracking handles.

| ID | Gap | What the client does | Evidence |
| --- | --- | --- | --- |
| `RG-SUB-01` | `updatePlaylist` ignores `public` / `comment` | The playlist Public/Private toggle calls `updatePlaylist({ name, comment, public })`; the `API-31-33` contract documents only add / remove / rename, so the flag is a no-op and a shared playlist never becomes visible to other users. A `public=true` set here MUST update the **same authoritative visibility** the native web surface reads (`DEV-16`). | `substreamer/src/services/subsonicService.ts:874-886`; `substreamer/src/screens/playlist-detail.tsx:368-375` |
| `RG-SUB-02` | `getPlaylists` shows only the caller's (all, for an admin) | Public playlists owned by other users are never listed, so "make public" has no observable effect for peers. Align with the web-app sharing surface (`API-09`) — note the **native web surface also fails to show a public playlist to another ordinary user** (`DEV-16`), so the fix is one authoritative visibility store shared by both surfaces. | `15-subsonic.md` `API-31-30`; `subsonicService.ts:816-822`; `known-deviations.md` `DEV-16` |
| `RG-SUB-03` | Share family stubbed to empty | The spec stubs `getShares` to `{}` and has no `createShare` / `updateShare` / `deleteShare`; the client's Shares screen and Create/Edit-share sheets rely on real Subsonic `share` objects — bridge them to the app's own sharing store. | `15-subsonic.md` `API-31-51` / `Q-3`; `subsonicService.ts:1266-1335`; `serverCapabilityService.ts` (`shares`) |
| `RG-SUB-04` | OpenSubsonic extensions incomplete | The spec advertises only `apiKeyAuthentication`, `formPost`, `songLyrics`. The client also uses `playQueueByIndex` (`getPlayQueueByIndex` / `savePlayQueueByIndex`), `playbackReport` (`reportPlayback`) and `transcodeOffset` (`getTranscodeDecision` / `getTranscodeStream`) for cross-device resume. Implement + advertise them. | `substreamer/modules/subsonic-api/src/index.ts:327-430` |
| `RG-SUB-05` | `getUser` roles drive the client's admin/share UI | The client reads `user.adminRole` / `user.shareRole` and gates Scan and Share on them; ensure both are emitted (and that the UI degrades when absent). | `subsonicService.ts:985-996`; `serverCapabilityService.ts` (`canUserScan`, `canUserShare`) |
| `RG-SUB-06` | `getLyricsBySongId` unreachable for `type="downtify"` | The client's `structuredLyrics` capability keys off server type / API version, not the extension list; `downtify` is unknown and the 1.16.x classic set omits it, so the client falls back to classic `getLyrics`. Guarantee a populated classic `getLyrics`, and consider surfacing structured lyrics so synced lyrics are used. | `serverCapabilityService.ts:26-30,42-61`; `subsonicService.ts:540-594` |
| `RG-SUB-07` | `changePassword` answers `NOT_AUTHORIZED` | The contract keeps account management in the web app (`API-31-47`); confirm the client's account screen degrades gracefully (it does today — the call just returns false). | `15-subsonic.md` `API-31-47`; `subsonicService.ts:939-948` |
| `RG-SUB-08` | Podcasts / internet-radio / video bridges | The spec stubs `getPodcasts` / `getNewestPodcasts` / `getInternetRadioStations` / `getVideos` to empty objects though the web app has podcasts (`API-12`) and music videos. The client SDK supports all three (and gates radio on `internetRadioCrud`). Lower priority: the client surfaces none of them in its UI today. | `15-subsonic.md` `API-31-19`,`API-31-51`; `serverCapabilityService.ts` (`internetRadioCrud`) |
| `RG-SUB-09` | `createPlaylist` collides on a **global** name | Playlist names are keyed globally (`DEV-15`), so a user cannot create a playlist whose name another user already holds; the failed call answers **HTTP 200 + in-body failed status** (`DEV-02`), which the client reads as **success** and then shows nothing. | `15-subsonic.md` `API-31-32`; `known-deviations.md` `DEV-15`/`DEV-02`; `subsonicService.ts` (`createPlaylist` / `updatePlaylistDetails`) |
| `RG-SUB-10` | Playlist listings omit `owner`, so a sharee can delete | The client gates edit/delete on the playlist's `owner`; a **missing** `owner` is treated as "mine", so a playlist shared via Downtify shows a **delete** action to the sharee. Emit `owner` on every playlist **and** enforce `deletePlaylist`/`updatePlaylist` owner-only server-side. A non-owner's `deletePlaylist` is downgraded to a **leave** (drop from that caller's `shared_with_me` only) and recorded as an attributable activity entry so the owner sees **which** user left (`DEV-17` refinement; `SEC-AUTH-10d`, `SEC-12f`). | `known-deviations.md` `DEV-17`; `15-subsonic.md` `API-31-30`/`API-31-34`; `substreamer/src/screens/playlist-detail.tsx:266-270` |
| `RG-SUB-11` | A public playlist's leave is written back as an enumerated `shared` list | Removing a `public` playlist on the caller's side must **not** change the playlist's visibility or enumerate its members; it is a per-user opt-out (`followed:false` / *Show public playlists*), never a non-owner `PUT /visibility`. A `public` playlist MUST stay visible to users added **later**. | `known-deviations.md` `DEV-18`; `13-mobile-api.md` `API-20-13`/`API-20-14`; `07-playlists.md` `API-09-13` |

**Client-gap status (2026-12-25).** **Closed:** `RG-SUB-01` (`updatePlaylist`
honours `public`, writing the authoritative visibility through
`playlists::set_public`), `RG-SUB-02` (`getPlaylists`/`getPlaylist` read the one
shared listing, so a peer sees another's public playlist), `RG-SUB-03` (a
Subsonic **share** is a Downtify **public playlist** — `createShare`/`deleteShare`
flip the authoritative visibility, `getShares` lists the caller's public ones,
`updateShare` acknowledges, and the share `url` is the app's playlist page),
`RG-SUB-04` (`getPlayQueueByIndex`/`savePlayQueueByIndex` implemented and
advertised; `reportPlayback` acknowledged; `transcodeOffset` left
acknowledged-only), `RG-SUB-05` (`getUser` emits `adminRole` and `shareRole`),
`RG-SUB-06` (classic `getLyrics` is populated), `RG-SUB-07` (`changePassword`
answers `NOT_AUTHORIZED`), `RG-SUB-09` (per-owner create refusal), and
`RG-SUB-10`/`RG-SUB-11` (a non-owner's `deletePlaylist` is a self-scoped
**leave** that never rewrites visibility). **Open:** `RG-SUB-08` (podcast /
internet radio / video bridges — lower priority; the client surfaces none of
them). Evidence (rebuild): `crates/downtify-server/src/routes/subsonic.rs`,
`crates/downtify-server/src/routes/playlists.rs` (`set_public`, `leave_named`).

**Observed workaround (maintainer report, 2026-12-24 — unverified).** Turning a
playlist into an **album** makes it appear in a client's **Recently Added**
(`getAlbumList2 type=newest`) — the maintainer leans on this to surface playlists
in Substreamer while `RG-SUB-01`/`RG-SUB-02` are open. This is an **emergent
semantics mismatch** (playlists masquerading as albums), not intended contract;
`RG-STEP-09` must decide the playlist↔album projection explicitly. See
`api-contracts/15-subsonic.md` → "Observed client workaround" and `Q-5`.

**Not gaps (dependencies of `RG-STEP-09`).** The following are already in the
`API-31` contract and only need building, not extending: `ping`, `getLicense`,
`getOpenSubsonicExtensions`, `tokenInfo`, `getScanStatus` / `startScan`,
`getMusicFolders` / `getIndexes` / `getMusicDirectory`, `getArtists` / `getArtist`
/ `getAlbum` / `getSong`, `getGenres`, `getArtistInfo2` / `getAlbumInfo2`,
`getSimilarSongs2`, `getTopSongs`, `getAlbumList2`, `getRandomSongs`,
`getSongsByGenre`, `getNowPlaying`, `getStarred2`, `search` / `search2` /
`search3`, `createPlaylist`, `stream`, `download`, `getCoverArt`, `getLyrics`,
`getLyricsBySongId`, `star` / `unstar`, `setRating`, `scrobble`, `getUser` /
`getUsers`, `getPlayQueue` / `savePlayQueue`.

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

**Status (2026-12-25).** **Done.** The frontend half was completed earlier
(`TA-813`; `DEV-14` resolved on the Vue side). The Rust half now builds every API
route through `routes::api_path`, which prefixes the generated
`config::server::API_PREFIX`, and tests pin the generated
`HEALTH_PATH` / `VERSION_PATH` / `CHECK_UPDATE_PATH` / `WS_PATH` to it;
`GET /api/health` reports `config::app::VERSION`. Follow-up: the request-time
rule tables (`library_only.rs`, `etag.rs`, `core::scopes`) still match literal
`/api/…` and would need to be made runtime-built if the prefix moved.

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
  frontend together. Both halves are done: the frontend hydrates the generated
  TS module and the Rust server builds its routes through
  `routes::api_path` off the generated constants. Evidence:
  `.ai-context/reconstruction/target-architecture/08-frontend-target-and-migration-path.md`
  (`TA-813`), `frontend/src/config.ts:31-44`.
- **The monitor never gives up.** `RG-STEP-08`'s backoff is a deliberate
  never-permanently-fail policy; a rebuild MUST NOT add a give-up cap. Evidence:
  `.ai-context/reconstruction/failure-behavior.md:101-106`.
- **Progress lives in `.checkpoint.md`.** The acting session MUST keep the
  remaining work — the open `RG-STEP-*`, the `RG-SUB-01`…`RG-SUB-11` gaps, the
  `UP-*` guards, and the `RG-VER-16` Python-parity ledger — up to date in the
  git-ignored `.checkpoint.md` at the repo root. Evidence:
  `rebuild-guide/06-python-test-parity.md`, `rebuild-guide/04-verification-and-acceptance.md` `RG-VER-16`.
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
