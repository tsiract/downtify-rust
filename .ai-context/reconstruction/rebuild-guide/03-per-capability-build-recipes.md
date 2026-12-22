# Per-Capability Build Recipes

> **Purpose.** One recipe per capability area (`CAP-*`) telling the rebuild team
> **what to build** and **which contract documents govern it**. A recipe lists the
> behaviour to reproduce, the documents that are authoritative for it, and the
> parity-critical details a "clean rewrite" is most likely to change. Recipes are
> the unit a rebuild team assigns; the ordered steps that schedule them are in
> `02-build-order.md`, and the tests that accept them are in
> `04-verification-and-acceptance.md`.
>
> Evidence base: `functional-capabilities.md` (`CAP-*`/`RULE-*`),
> `integration-contracts.md` (`RES-*`/`INT-*`), `api-contracts*`, `data-contracts.md`,
> `failure-behavior.md`, `operational-requirements.md`, `security-requirements.md`.

## Scope

- **In scope:** a recipe per capability `CAP-01` … `CAP-15`, each naming its
  governing documents and parity-critical details.
- **Out of scope:** the readiness gates, the build order, the test harness and the
  migration path — those live in `01`, `02`, `04`, `05` respectively.
- **Compatibility target:** reproduce the behaviour and the observable rules
  (`RULE-*`) of each capability; a recipe MAY choose any technology that carries the
  same responsibility.

## Recipe index

| ID | Capability | Band | Primary governing documents |
| --- | --- | --- | --- |
| `RG-RECIPE-01` | `CAP-01` Link & query resolution | core | `functional-capabilities.md` CAP-01; `external-services.md` EXT-04/06/07; `api-contracts/04` |
| `RG-RECIPE-02` | `CAP-02` Audio matching | core | `functional-capabilities.md` CAP-02; `integration-contracts.md` INT-02 |
| `RG-RECIPE-03` | `CAP-03` Download pipeline & queue | core | `functional-capabilities.md` CAP-03; `data-contracts.md`; `operational-requirements.md` OPS-06 |
| `RG-RECIPE-04` | `CAP-04` Source providers & quality ladder | core/opt | `functional-capabilities.md` CAP-04; `integration-contracts.md` INT-02/03 |
| `RG-RECIPE-05` | `CAP-05` Tagging, cover, lyrics, naming, M3U | core | `functional-capabilities.md` CAP-05; `integration-contracts.md` INT-04/05/06 |
| `RG-RECIPE-06` | `CAP-06` Library catalog | core | `functional-capabilities.md` CAP-06; `data-contracts.md` DATA-01 |
| `RG-RECIPE-07` | `CAP-07` Playback streaming & sync | core | `functional-capabilities.md` CAP-07; `api-contracts/16`; `api-contracts/01` (API-30) |
| `RG-RECIPE-08` | `CAP-08` Playlist monitor | recom. | `functional-capabilities.md` CAP-08; `failure-behavior.md` CAP-08; `operational-requirements.md` OPS-08/09 |
| `RG-RECIPE-09` | `CAP-09` Subsonic bridge | recom. | `api-contracts/15-subsonic.md`; `known-deviations.md` DEV-02 |
| `RG-RECIPE-10` | `CAP-10` Accounts, auth, sharing, quotas | core | `authorization-model.md`; `security-requirements.md` |
| `RG-RECIPE-11` | `CAP-11` Doctor (scan/repair/AI) | recom. | `functional-capabilities.md` CAP-11; `integration-contracts.md` INT-15; `api-contracts/12` |
| `RG-RECIPE-12` | `CAP-12` Discovery & artist pages | opt | `functional-capabilities.md` CAP-12; `external-services.md` EXT-06/07 |
| `RG-RECIPE-13` | `CAP-13` Podcasts & stats | opt | `functional-capabilities.md` CAP-13; `api-contracts/09` |
| `RG-RECIPE-14` | `CAP-14` Notifications, backups, diagnostics, maintenance | recom. | `functional-capabilities.md` CAP-14; `integration-contracts.md` INT-11/12/22; `api-contracts/11` |
| `RG-RECIPE-15` | `CAP-15` Library upgrade & audio replacement | recom. | `functional-capabilities.md` CAP-15; `failure-behavior.md` CAP-15; `security-requirements.md` SEC-16 |

---

### `RG-RECIPE-01` — Link & query resolution (`CAP-01`)

**Build.** Given a pasted URL or free-text query, classify the target (track /
album / playlist / artist / show / episode / search) and produce normalized
metadata. Accept Spotify, Deezer, YouTube Music, YouTube, SoundCloud, CSV exports
and plain search.

**Governing documents.** `functional-capabilities.md` CAP-01 (`RULE-01` … `RULE-03`);
`external-services.md` EXT-04/05/06/07; `api-contracts/04-search-url-and-preview.md`.

**Parity-critical details.** Resolve Spotify metadata **keyless** from public embed
pages plus anonymous pagination (no credentials, no premium); cap embed playlist
listings and fetch the full list with pagination; re-fetch per-track metadata before
download because embed entries lack release year; accept CSV exports by
case-insensitive column matching within a bounded row count. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:9-27`,
`.ai-context/reconstruction/integration-contracts.md:43-58`,
`.ai-context/reconstruction/external-services.md:42-93`.

---

### `RG-RECIPE-02` — Audio matching (`CAP-02`)

**Build.** Choose the audio item whose recording best matches the source track, and
**reject** rather than download the wrong song.

**Governing documents.** `functional-capabilities.md` CAP-02 (`RULE-04` … `RULE-08`);
`integration-contracts.md` INT-02.

**Parity-critical details.** Accept a result only if its title resembles the source
and shares ≥1 artist; reject version variants (karaoke, cover, instrumental,
sped-up/slowed, live, acoustic, remix, other-language) unless the source is that
version; prefer closest duration with an album-name bonus; retry with swapped word
order then scan the album tracklist; fall back to standard YouTube when YouTube
Music has no acceptable match or is >10 s off (a YouTube result never exceeds 30 s
off; replaces a YT-Music match only when strictly closer); fail the track with a
"Could not find a YouTube match" error when nothing is acceptable. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:31-45`.

---

### `RG-RECIPE-03` — Download pipeline & queue (`CAP-03`)

**Build.** Accept resolved tracks, download with bounded concurrency, survive
restart, allow pause/resume, stream live progress.

**Governing documents.** `functional-capabilities.md` CAP-03 (`RULE-09` … `RULE-12`);
`data-contracts.md` (`pending_downloads`, `failed_downloads`,
`download_queue_state`); `operational-requirements.md` OPS-06; `failure-behavior.md`
CAP-03; `api-contracts/05-downloads-and-queue.md`.

**Parity-critical details.** The queue is database-backed and restored at startup
with staggered ramp-up; concurrency is bounded by a setting with separate
maintenance slots; pause has three sources (queue pause, focus lock, memory guard);
progress is pushed over WebSocket, not polled; disk-near-full pauses rather than
fails; download and monitor jobs share the same semaphore. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:48-60`,
`.ai-context/reconstruction/failure-behavior.md:33-49`,
`.ai-context/reconstruction/operational-requirements.md:54-77`.

---

### `RG-RECIPE-04` — Source providers & quality ladder (`CAP-04`)

**Build.** Try audio sources in descending quality order; keep the source audio
untouched only when asked.

**Governing documents.** `functional-capabilities.md` CAP-04 (`RULE-13`/`RULE-14`);
`integration-contracts.md` INT-02/INT-03; `external-services.md` EXT-01/02/03/16/17.

**Parity-critical details.** Quality bands `lossless > high > mid > low > poor >
trash`, step order `normal > last_resort > backup`; YouTube Music default with
YouTube fallback; SoundCloud/slskd/Deemix opt-in and **off by default**; a Deemix
ARL is never stored and embedded credentials are rejected; bitrate is constrained
`{1,3,9}` for Deemix. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:64-74`,
`.ai-context/reconstruction/integration-contracts.md:76-94`,
`.ai-context/reconstruction/external-services.md:154-169`.

---

### `RG-RECIPE-05` — Tagging, cover art, lyrics, naming, M3U (`CAP-05`)

**Build.** Write title, every credited artist, album artist, compilation flag,
album, year, track number, cover (JPEG), plain + synced lyrics, explicit mark and
optional ReplayGain; name and place the file per settings; emit an M3U per playlist.

**Governing documents.** `functional-capabilities.md` CAP-05 (`RULE-15` … `RULE-18`);
`integration-contracts.md` INT-04/05/06/07; `failure-behavior.md` CAP-05.

**Parity-critical details.** Tag frames depend on the container (ID3 / Vorbis /
MP4); lyrics attach as `SYLT`/`USLT` (MP3), `LYRICS` (FLAC/Vorbis/Opus) or the
`©lyr` atom (M4A); ISRC as `TSRC`/`ISRC`; **no MusicBrainz IDs are ever written**;
lyrics providers fall through lrclib → NetEase → Kugou (legacy ids are no-ops);
filenames come from a template (`{artists} - {title}`) with invalid characters
stripped; "organize by artist" files under the album artist. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:78-92`,
`.ai-context/reconstruction/integration-contracts.md:96-127`,
`.ai-context/reconstruction/known-deviations.md:34-42`.

---

### `RG-RECIPE-06` — Library catalog (`CAP-06`)

**Build.** Map downloaded files to a searchable catalog; support external folders;
admin visibility rules; reconcile on-disk state with the database after moves.

**Governing documents.** `functional-capabilities.md` CAP-06 (`RULE-19` … `RULE-21`);
`data-contracts.md` DATA-01; `failure-behavior.md` CAP-06;
`api-contracts/06-library-catalog-and-tools.md`, `api-contracts/16-file-routes.md`.

**Parity-critical details.** The catalog is keyed by a **content key**, not a path —
a move MUST NOT create a duplicate row; external folders are scanned in place and
de-duplicated; admin-hidden items stay invisible to non-admins and survive moves;
reconcile rescans disk, refreshes playlist paths, syncs to Navidrome and regenerates
M3U; an unreadable file is skipped, not fatal. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:96-108`,
`.ai-context/reconstruction/data-contracts.md:25-45`.

---

### `RG-RECIPE-07` — Playback streaming & cross-device sync (`CAP-07`)

**Build.** Stream library audio with range/seeking; stream online (not-yet-downloaded)
audio by caching it; transcode on the fly; keep multiple signed-in devices in sync
with transfer between devices.

**Governing documents.** `functional-capabilities.md` CAP-07 (`RULE-22`/`RULE-23`);
`api-contracts/16-file-routes.md`; `api-contracts/01` (API-30);
`api-contracts/08-likes-and-streaming.md`; `failure-behavior.md` CAP-07.

**Parity-critical details.** Online streaming downloads into a bounded LRU cache
with seeking and also offers a direct URL; sync groups are coordinated over
`/api/ws` with the leader pushing `sync_state`; transcoded responses carry
`X-Downtify-Transcoded` (a CORS-exposed header); file responses carry
`Accept-Ranges`. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:112-122`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:76-78,160-167,181-189`.

---

### `RG-RECIPE-08` — Playlist monitor (`CAP-08`)

**Build.** On a schedule, check watched Spotify/Deezer/YouTube Music playlists and
artists for new items and download only the new ones; track per-artist discography
completeness; surface "wanted" songs.

**Governing documents.** `functional-capabilities.md` CAP-08 (`RULE-24` … `RULE-26`);
`failure-behavior.md` CAP-08; `operational-requirements.md` OPS-08/09;
`api-contracts/10-monitor-discover-artists.md`.

**Parity-critical details.** The 60 s sweep; interval and daily-or-longer schedules
anchored at `DOWNTIFY_MONITOR_SYNC_TIME` with `TZ`; failures are recorded with
attempt counts and retried on a backoff that **never gives up** (see the backoff
checks in `04-verification-and-acceptance.md`); a Deezer-link playlist can be
downloaded but not watched. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:126-137`,
`.ai-context/reconstruction/operational-requirements.md:68-84`,
`.ai-context/reconstruction/failure-behavior.md:101-118`.

---

### `RG-RECIPE-09` — Subsonic bridge (`CAP-09`)

**Build.** Expose the library, likes, playlists and play history over
Subsonic/OpenSubsonic `/rest/<method>` so third-party clients work unchanged; expose
online (YouTube Music) results in search and stream them.

**Governing documents.** `api-contracts/15-subsonic.md` (authoritative);
`functional-capabilities.md` CAP-09 (`RULE-27` … `RULE-29`);
`known-deviations.md` DEV-02/DEV-11; `failure-behavior.md` CAP-09.

**Parity-critical details.** Advertise `version="1.16.1"`, `openSubsonic=true`,
extensions `apiKeyAuthentication v1`/`formPost v1`/`songLyrics v1`; auth via
`apiKey`, `u`+`p` (plain or `enc:` hex), or `u`+`t`+`s`; errors are **HTTP 200 with
an in-body failed status**; `getOpenSubsonicExtensions` is the only public method;
starring an online song queues it for download; `/rest/` is `public` in the table
but self-authenticates inside the handler. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:141-153`,
`.ai-context/reconstruction/api-contracts/15-subsonic.md:97-155`,
`.ai-context/reconstruction/known-deviations.md:21-32`.

---

### `RG-RECIPE-10` — Accounts, auth, sharing, quotas (`CAP-10`)

**Build.** Multiple users; password or OIDC sign-in; mobile pairing; Subsonic app
passwords; per-user quotas; playlist sharing/collaboration; an activity log.

**Governing documents.** `authorization-model.md` (authoritative);
`security-requirements.md`; `functional-capabilities.md` CAP-10 (`RULE-30` …
`RULE-32`); `api-contracts/02-authentication-and-sessions.md`,
`api-contracts/03-accounts-users-and-playback-sync.md`.

**Parity-critical details.** First-run `admin`/`downtify` flagged as default; sign-in
is always required unless `DOWNTIFY_DISABLE_AUTH` (the old require-sign-in switch is
dead); scrypt (`N=2^15,r=8,p=1`) and SHA-256 token storage with constant-time
compare; the ranked default-deny route table; playlist visibility
`private`/`shared`/collaborative; quotas enforced by counting served bytes; the last
admin cannot be deleted or demoted. Evidence:
`.ai-context/reconstruction/authorization-model.md:25-179`,
`.ai-context/reconstruction/security-requirements.md:9-24,68-81`,
`.ai-context/reconstruction/known-deviations.md:10-19`.

---

### `RG-RECIPE-11` — Doctor (scan / repair / AI) (`CAP-11`)

**Build.** Scan library health and offer surgical repairs (duplicates, format issues,
broken/incomplete files, incomplete albums, cover/lyric/tag upgrades, Navidrome link
repair, slskd leftovers); plus an AI helper that inspects the library over MCP.

**Governing documents.** `functional-capabilities.md` CAP-11 (`RULE-33`/`RULE-34`);
`integration-contracts.md` INT-15; `api-contracts/12-doctor-and-ai.md`;
`failure-behavior.md` CAP-11; `data-contracts.md` DATA-05.

**Parity-critical details.** Admin "keep apart" duplicate decisions persist; the AI
helper is an MCP endpoint with its own per-start key, off until started, in-memory
only, self-stopping after idle, and it changes the library only through Doctor's own
repairs; a heavy job that cannot start must not block downloads the focus was meant
to hold. Evidence:
`.ai-context/reconstruction/functional-capabilities.md:174-183`,
`.ai-context/reconstruction/integration-contracts.md:230-242`,
`.ai-context/reconstruction/failure-behavior.md:146-153`.

---

### `RG-RECIPE-12` — Discovery & artist pages (`CAP-12`)

**Build.** Browse Deezer charts; discover artists/albums not yet owned; similar
songs; artist top songs/albums/bios/photos; "where to buy" links.

**Governing documents.** `functional-capabilities.md:186-189`; `external-services.md`
EXT-06/07; `api-contracts/10-monitor-discover-artists.md`; `failure-behavior.md`
CAP-12.

**Parity-critical details.** Deezer keyless endpoints for charts/search/related;
bio/social requires the internal undocumented `pipe.deezer.com` GraphQL with an
anonymous token (fragile — isolate behind the responsibility boundary); related
artists still work when bio fails. Evidence:
`.ai-context/reconstruction/external-services.md:68-93`,
`.ai-context/reconstruction/known-deviations.md:102-115`.

---

### `RG-RECIPE-13` — Podcasts & stats (`CAP-13`)

**Build.** Subscribe to podcasts by RSS/Spotify link/name; download episodes; resume
playback; per-user listening stats and a shareable "year in music".

**Governing documents.** `functional-capabilities.md:191-194`;
`api-contracts/09-podcasts.md`; `failure-behavior.md` CAP-13; `data-contracts.md`
DATA-01 (`podcast_shows`, `podcast_episodes`, `play_history`).

**Parity-critical details.** Podcast feeds are parsed best-effort — a feed that
fails to parse fails only its own refresh. Evidence:
`.ai-context/reconstruction/failure-behavior.md:161-164`.

---

### `RG-RECIPE-14` — Notifications, backups, diagnostics, maintenance (`CAP-14`)

**Build.** Notify on Discord/ntfy/Gotify/webhook; scheduled backups with restore; a
diagnostics export; a coordinator that serialises heavy jobs behind one queue with
focus mode.

**Governing documents.** `functional-capabilities.md:196-200`;
`integration-contracts.md` INT-11/12/22; `api-contracts/11-settings-and-integrations.md`;
`security-requirements.md` SEC-11; `operational-requirements.md` OPS-05/12.

**Parity-critical details.** Notifications are off until enabled and log only channel
and HTTP status on failure; the Discord bot is read-only; a backup is one
gzip-compressed JSON of settings + watches + one record per song with **no music
files**, written so at least two good copies always remain; webhook URLs/tokens live
outside `settings.json`. Evidence:
`.ai-context/reconstruction/integration-contracts.md:180-228,301-309`,
`.ai-context/reconstruction/security-requirements.md:83-99`.

---

### `RG-RECIPE-15` — Library upgrade & audio replacement (`CAP-15`)

**Build.** Upgrade existing files in place (bigger covers, missing lyrics, tags);
replace audio when a song matched the wrong version; replace low-bitrate files; keep
a per-file history of provenance.

**Governing documents.** `functional-capabilities.md:202-206`;
`failure-behavior.md` CAP-15; `security-requirements.md` SEC-16;
`api-contracts/06-library-catalog-and-tools.md`,
`api-contracts/14-trash-and-download-policy.md`.

**Parity-critical details.** A hand-replaced file MUST NOT be overwritten by a
download or an upgrade; the disk guard pauses upgrades as it pauses downloads; an
upgrade resumes where it stopped after restart (skipped in library-only mode).
Evidence: `.ai-context/reconstruction/failure-behavior.md:180-188`,
`.ai-context/reconstruction/security-requirements.md:135-143`.

## Compatibility & deviations

- **Optional means off-and-inert.** The opt-in capabilities (`RG-RECIPE-04`
  alternative sources, `RG-RECIPE-12`, `RG-RECIPE-13`, the AI helper in
  `RG-RECIPE-11`) MUST make no outbound connection until enabled. Evidence:
  `.ai-context/reconstruction/integration-contracts.md:311-327`.
- **Secrets stay outside `settings.json`.** Every recipe that touches a credential
  (Subsonic app password, ListenBrainz token, AcoustID key, notification webhook,
  auth/Subsonic secret) MUST keep it out of `settings.json` and backups. Evidence:
  `.ai-context/reconstruction/security-requirements.md:83-99`,
  `.ai-context/reconstruction/integration-contracts.md:311-320`.
- **Provider isolation is the point.** Undocumented providers (Spotify embed,
  `pipe.deezer.com`, Apple Music `amp-api`, iTunes) MUST sit behind the
  responsibility boundary so a provider change is a one-module fix. Evidence:
  `.ai-context/reconstruction/known-deviations.md:102-115`,
  `.ai-context/reconstruction/integration-contracts.md:311-327`.
- **RFC-2119 posture.** "MUST reproduce" applies to the observable behaviour and the
  `RULE-*` rules; the technology that carries a responsibility MAY change.

## Open questions

- `Q-1` — `RG-RECIPE-11` AI provider and data handling are `unknown`; a rebuild
  MUST choose a provider and document its data handling. Evidence:
  `.ai-context/reconstruction/index.md:116`.
- `Q-2` — `RG-RECIPE-12` and the radio feature depend on undocumented endpoints whose
  live contract is unverified; a failure here degrades one capability only. Evidence:
  `.ai-context/reconstruction/external-services.md:242-249`.
- `Q-3` — The complete per-endpoint response schemas for aggregate listings and job
  documents are `unknown` (builder functions only). Evidence:
  `.ai-context/reconstruction/api-contracts.md:101-111`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/functional-capabilities.md` | 9-208 |
| `.ai-context/reconstruction/integration-contracts.md` | 43-94, 96-127, 230-242, 301-327 |
| `.ai-context/reconstruction/external-services.md` | 42-93, 154-169, 242-249 |
| `.ai-context/reconstruction/authorization-model.md` | 25-179 |
| `.ai-context/reconstruction/security-requirements.md` | 9-24, 68-99, 135-143 |
| `.ai-context/reconstruction/data-contracts.md` | 7-104 |
| `.ai-context/reconstruction/failure-behavior.md` | 33-49, 101-118, 146-188 |
| `.ai-context/reconstruction/operational-requirements.md` | 54-84 |
| `.ai-context/reconstruction/known-deviations.md` | 10-42, 102-115 |
| `.ai-context/reconstruction/api-contracts.md` | 101-111 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 76-78, 160-189 |
| `.ai-context/reconstruction/api-contracts/15-subsonic.md` | 97-155 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
