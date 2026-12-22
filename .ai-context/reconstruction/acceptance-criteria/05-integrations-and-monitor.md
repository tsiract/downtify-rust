# Acceptance Criteria — 05 · Integrations and monitor

> **Purpose.** This band states the observable acceptance for everything Downtify
> talks to that is **not** the bundled web UI: the Subsonic/OpenSubsonic bridge
> (including the mandated "HTTP 200 with in-body `status=failed`" parity), the playlist
> monitor that watches and auto-downloads, the metadata/lyrics/cover/identity
> providers, external music servers (ListenBrainz, Navidrome, Spotify companion,
> radio), and notifications. The governing rule is degradation: one optional
> integration failing degrades one capability and never the server. Each scenario is
> source-free and cites the contract it verifies.

## Scope

**Covers**

- The Subsonic bridge: the error-document convention (`AC-501`, hard parity),
  protocol advertisement, formats and limits (`API-31`), and the credentials consumed
  (credential mechanics are `AC-211`).
- The playlist monitor and its retry/backoff (`CAP-08`, `FAIL-205`/`-206`).
- Provider absences and fallbacks (`FAIL-201`…`FAIL-224`) and the integration records
  `INT-01`…`INT-21`.

**Does not cover**

- Library streaming mechanics (band `AC-4xx`); Subsonic `stream` bytes are a subset of
  that behaviour, asserted here only as protocol dispatch.
- The credentials themselves (`AC-211`).

**Band.** This file owns `AC-501`–`AC-516`.

## Scenarios

### AC-501 — Subsonic failures use HTTP 200 with `status="failed"` — HARD PARITY

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `RG-VER-07`, `API-31`, `DEV-02`, `SEC-AUTH-08`
**GIVEN** any Subsonic `/rest/<method>` call that fails
**WHEN** the server renders the error
**THEN** the response is **HTTP `200`** with a document whose `status` is `"failed"`
and an `error {code, message}`; `WRONG_CREDENTIALS` is 40, `CONFLICTING_AUTH` 43,
`NOT_AUTHORIZED` 50, `MISSING_PARAMETER` 10, `INVALID_API_KEY` 44, `GENERIC` 0, and
`NOT_FOUND` 70; a native `HTTPException` is translated (`404`→`NOT_FOUND`,
`401`/`403`→`NOT_AUTHORIZED`, anything else→`GENERIC`); an unknown method is `GENERIC`
(0); the account password is **rejected** (only the app password works); and
`getOpenSubsonicExtensions` is the **only** method answered without signing in. This
is the single most likely "clean fix" to break real Subsonic apps.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/15-subsonic.md:100-112,127-149,222,302-311`, `.ai-context/reconstruction/known-deviations.md:21-32`, `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:93-123`

### AC-502 — Subsonic advertises version 1.16.1 plus OpenSubsonic extensions

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `RULE-27`, `API-31`, `DEV-11`
**GIVEN** a `ping`/version-bearing Subsonic response
**WHEN** a client reads the header
**THEN** it reports `version:"1.16.1"`, `type:"downtify"`, `serverVersion`,
`openSubsonic:true`, and the extensions `apiKeyAuthentication v1`, `formPost v1`,
`songLyrics v1`; the stated version is a declared target, not a certified
conformance claim.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/15-subsonic.md:27-28,87`, `.ai-context/reconstruction/functional-capabilities.md:147`

### AC-503 — Subsonic format/limit conventions hold

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `API-31`
**GIVEN** a Subsonic request
**WHEN** the client varies the response format and list size
**THEN** XML is the default and JSON (`f=json`) / JSONP are supported; every answer is
`Cache-Control: no-store`; list size/count parameters are clamped to `[0, 500]`
(`MAX_LIST`); there is exactly one music folder `{id:1, name:'Music'}`; and ids use
the documented prefixes (`t…`, `al-`, `ar-`, `yt-`, `pl-`).

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/15-subsonic.md:78,149`

### AC-504 — The monitor checks watched playlists on schedule and downloads only new items

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `CAP-08`, `WF-04`, `RULE-01`, `RULE-02`
**GIVEN** a watched Spotify/Deezer/YouTube Music playlist or artist
**WHEN** the scheduled check runs
**THEN** new items are fetched, each new track's metadata is re-fetched **per track**
(embed listings lack per-track year and reuse the playlist cover), matched, and
enqueued; already-owned items are not re-downloaded; for artists the release catalogue
is updated with completeness states and "wanted" songs can be downloaded in bulk.

**Source:** Evidence: `.ai-context/reconstruction/business-workflows.md:34-40`, `.ai-context/reconstruction/functional-capabilities.md:17-18,126-137`

### AC-505 — A failing watched song is retried on a never-give-up backoff

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `FAIL-205`, `FAIL-206`, `RULE-25`
**GIVEN** a watched song whose download keeps failing
**WHEN** the monitor retries
**THEN** the wait is `failing / WAIT_SHARE` (÷4), clamped to 1 h … 7 days, and when a
condition that could change the outcome changes (e.g. a new Downtify version) the wait
is reset.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:78-82`

### AC-506 — ListenBrainz sends queue and retry without blocking

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-08`, `FAIL-211`
**GIVEN** the ListenBrainz integration enabled
**WHEN** a send fails
**THEN** plays are queued (`BATCH=100`, `MAX_PENDING=5000`) and retried on
`RETRY_SECONDS=(60,300,900,3600)`; a `401` stops the account's sending; a `400` drops
just the offending play, never the whole queue.

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/04-external-music-servers.md:23-30`, `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:102-107`

### AC-507 — Navidrome integration batches requests and keeps the last answer on failure

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-09`, `FAIL-212`
**GIVEN** the Navidrome integration over Subsonic
**WHEN** it must send a batch of song ids
**THEN** it batches (80 ids per request) to avoid HTTP `414` from oversized GET query
strings; and a failing integration **keeps its last answer** rather than returning
empty.

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/04-external-music-servers.md:42-50`, `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:108-112`

### AC-508 — MusicBrainz requests are rate-limited and `503` means slow down

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-10`, `FAIL-213`
**GIVEN** the watched-artist catalogue source
**WHEN** the MusicBrainz web service answers `503`
**THEN** the client treats it as "slow down" and retries, honouring ≤ 1 request/s.

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/02-metadata-and-audio-sources.md:119-125`, `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:113-118`

### AC-509 — Lyrics providers fall through lrclib → NetEase → Kugou; legacy ids are no-ops

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-05`, `DEV-03`, `RULE-18`
**GIVEN** the lyrics step
**WHEN** a provider fails
**THEN** the next is tried in order lrclib → NetEase → Kugou; naming a legacy
provider (`genius`/`musixmatch`/`azlyrics`) is accepted but is a **no-op** — it does
not produce lyrics.

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/03-lyrics-cover-and-identity.md:22-27`, `.ai-context/reconstruction/known-deviations.md:34-42`

### AC-510 — Cover sources are queried concurrently; a total miss is untagged, not failed

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-06`
**GIVEN** the cover step
**WHEN** it queries Spotify/iTunes/YouTube Music/Deezer
**THEN** the sources are queried concurrently and the first hit wins; a total miss
leaves the file **untagged** and the download succeeds (`AC-309`).

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/03-lyrics-cover-and-identity.md:40`

### AC-511 — ISRC/AcoustID are opt-in and confident-or-nothing; no MusicBrainz IDs are written

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-07`, `RG-VER-08`
**GIVEN** the identity step
**WHEN** ISRC lookup and AcoustID fingerprinting run
**THEN** AcoustID is off by default and uses a Chromaprint fingerprint; a match is
accepted only when confident ("confident-or-nothing"); and **no MusicBrainz IDs are
ever written** to files (a rebuilt-system obligation).

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/03-lyrics-cover-and-identity.md:58-70,82-84`

### AC-512 — The Spotify companion is browser-only and degrades when absent

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-14`, `FAIL-223`
**GIVEN** the optional Spotify companion (personal mixes)
**WHEN** it is absent or not paired
**THEN** the related feature degrades; sign-in happens only in the browser (seats/slots
are managed by the companion), and the rest of the server is unaffected.

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/04-external-music-servers.md:62`, `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:152-156`

### AC-513 — Unreadable radio settings answer `503`

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-21`
**GIVEN** the radio connector
**WHEN** its settings cannot be read
**THEN** `/api/v1/radio` answers `503` with `Radio settings unavailable`.

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/04-external-music-servers.md:82-91`

### AC-514 — A failed notification is logged with status only, not retried forever

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `FAIL-214`, `FAIL-215`
**GIVEN** a notification send to Discord/ntfy/Gotify/webhook
**WHEN** it fails
**THEN** only the channel and HTTP status are logged (no exception text is echoed), and
the send is not retried indefinitely; when notifications are disabled the loop runs but
sends nothing.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:119-128`

### AC-515 — A rejected Discord bot token is visible in the UI

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `FAIL-222`
**GIVEN** the read-only Discord bot configured with a token
**WHEN** the token is rejected (`401`)
**THEN** the read-only bot stops and the failure is surfaced to the page — unlike a
silent integration.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:148-151`

### AC-516 — The Aurral hand-over is off until enabled and keeps no bookkeeping

**Provenance:** derived-from-observation · **Band:** 05
**Verifies:** `INT-13`, `FAIL-217`
**GIVEN** the external-library hand-over
**WHEN** it is not enabled
**THEN** it is inert; when enabled it hands files over without bookkeeping, and its
hand-over jobs are in-memory — so after a restart a job reference answers `404`.

**Source:** Evidence: `.ai-context/reconstruction/integration-contracts/02-metadata-and-audio-sources.md:138-159`, `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:129-132`

## Compatibility & deviations

- **The Subsonic 200-error convention** (`AC-501`) and **"no MusicBrainz IDs written"**
  (`AC-511`) are hard-parity obligations a rewrite most often breaks. Evidence:
  `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:138-162`.
- **Legacy lyrics ids** are accepted but no-op (`AC-509`); a config naming one silently
  yields no lyrics. Evidence: `.ai-context/reconstruction/known-deviations.md:34-42`.
- **"Declared, not certified"** — the `1.16.1` claim is a target, not an audited
  conformance result (`AC-502`). Evidence:
  `.ai-context/reconstruction/known-deviations.md:117-121`.
- **Live provider shapes** were recorded from code, not verified against the live
  services (`Q-5`), so these scenarios assert behaviour, not byte-exact payloads.

## Open questions

- `Q-5` (`environment`) — Live external-service contracts were not verified against the
  live services. Evidence: `.ai-context/reconstruction/index.md:168`.
- `Q-2` (`coverage`) — A few Subsonic methods' parameter edge cases remain `unknown`.
  Evidence: `.ai-context/reconstruction/api-contracts.md:106-108`.
- `Q-10` (`proxy`) — Whether every Navidrome call path honours the outbound proxy is
  `unknown`. Evidence:
  `.ai-context/reconstruction/integration-contracts/04-external-music-servers.md:110`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/api-contracts/15-subsonic.md` | 27-28, 78, 87, 100-149, 205-222, 266, 302-311 |
| `.ai-context/reconstruction/api-contracts.md` | 106-108 |
| `.ai-context/reconstruction/functional-capabilities.md` | 17-18, 126-149 |
| `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md` | 78-157 |
| `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md` | 93-123 |
| `.ai-context/reconstruction/integration-contracts/02-metadata-and-audio-sources.md` | 99-159 |
| `.ai-context/reconstruction/integration-contracts/03-lyrics-cover-and-identity.md` | 22-101 |
| `.ai-context/reconstruction/integration-contracts/04-external-music-servers.md` | 23-120 |
| `.ai-context/reconstruction/known-deviations.md` | 21-42, 117-121 |
| `.ai-context/reconstruction/business-workflows.md` | 34-47 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
