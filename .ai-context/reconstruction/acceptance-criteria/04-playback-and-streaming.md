# Acceptance Criteria — 04 · Playback and streaming

> **Purpose.** This band states the observable acceptance for hearing music: streaming
> a downloaded library file with seeking, transcoding on demand for size-limited
> clients, streaming a **not-yet-downloaded** song by resolving it to a source and
> caching it (with the client-side length cap), liking songs, and keeping multiple
> signed-in devices in sync with hand-off. Each scenario is source-free and names the
> exact response shape, status code or header a rebuild must reproduce.

## Scope

**Covers**

- Library streaming with range/seek, transcode availability and the transcode header
  (`API-11-01`/`-02`/`-03`, `FAIL-319`…`FAIL-321`).
- Online (not-downloaded) streaming and the `600`-second client cap (`UIP-601`).
- Likes and their broadcast (`API-10-01`…`API-10-03`).
- Playback sync and hand-off (`RULE-23`, `CAP-07`, `WF-07`) and device-drop behaviour
  (`FAIL-322`/`FAIL-323`).

**Does not cover**

- The download pipeline that produces the file (band `AC-3xx`).
- Subsonic `stream`/`download` method rendering (that surface is band `AC-5xx`); this
  band describes the native `/api` playback contract.

**Band.** This file owns `AC-401`–`AC-412`.

## Scenarios

### AC-401 — The stream-URL endpoint returns a URL or a documented error

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `API-11-01`, `RULE-22`
**GIVEN** an authenticated caller and a `video_id` for an online item
**WHEN** it calls `GET /api/stream?video_id=…`
**THEN** it answers `200` with `{url}`; a malformed id answers `400`; an unready
streamer answers `503`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md:141`

### AC-402 — File streaming serves bytes and reports "not ready" as `503`

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `API-11-02`, `FAIL-320`
**GIVEN** an authenticated caller and a resolvable online id
**WHEN** it calls `GET /api/stream/file`
**THEN** it receives the streaming `FileResponse`; when the streaming source is not
ready it answers `503` with reason `Streaming is not ready yet`; a malformed id
answers `400`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md:149-166`

### AC-403 — Prefetch queues a background warm-up

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `API-11-03`, `FAIL-320`
**GIVEN** an authenticated caller and a valid id
**WHEN** it calls `POST /api/stream/prefetch`
**THEN** it answers `200`/`202` indicating `{queued:true}` and warms the cache so the
next play is cached; a malformed id answers `400` and an unready streamer answers
`503`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md:161-166`

### AC-404 — Library files stream with range/seek support

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `CAP-07`, `SEC-10` (exposed headers)
**GIVEN** a downloaded library file
**WHEN** a client requests a byte range
**THEN** the server honours it (`Accept-Ranges: bytes`, `Content-Range`), and the
seek position is reachable; range headers are also in the CORS exposed set (`AC-107`).

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md:34`, `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:160`

### AC-405 — Transcoding announces itself, or is refused explicitly

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `FAIL-321`, `API-11`
**GIVEN** a client requesting a converted stream
**WHEN** transcoding is available
**THEN** the response marks `X-Downtify-Transcoded: {fmt}/{kbps}` over formats
`opus`/`aac`/`mp3` at bitrates 96–320; when the source is served unchanged the header
is `X-Downtify-Transcoded: no`; when unavailable the consuming route answers
`501 Transcoding is not available`; an unknown format answers `400 Unknown format`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md:175-184,204`, `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:135-141`

### AC-406 — Online songs longer than 600 s are refused before playback

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `UIP-601`, `RULE-22`
**GIVEN** a not-yet-downloaded song tapped for playback
**WHEN** the client resolves it
**THEN** it resolves to a source id (a search whose best result must match the
requested duration within a **10-second** tolerance) and requests
`/api/stream/file?video_id=<id>[&duration=<s>]`; a song longer than
**`MAX_STREAM_SECONDS = 600`** seconds is refused locally, before any request; the
transient track is `stream:true, file:''` and is never persisted to the library; and
library-only mode disables streaming and prefetch entirely.

**Source:** Evidence: `.ai-context/reconstruction/web-frontend/06-player-and-now-playing.md:93-119`

### AC-407 — Liking a song updates the list and broadcasts the new count

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `API-10-01`, `API-10-02`, `API-10-03`
**GIVEN** a signed-in client
**WHEN** it likes/unlikes a file
**THEN** `PUT /api/likes` answers `{file, liked, count}` (a bad request `400`, an
unknown file `404`), the likes list `GET /api/likes` answers
`{files, count, playlist}` where `playlist` is the fixed `Downtify Liked Songs`
playlist, and a WebSocket broadcast `{'type':'likes','count':…}` reaches connected
clients; clearing empties the set.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md:102-133`

### AC-408 — Playback syncs: a leader pushes state and devices follow

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `RULE-23`, `CAP-07`, `WF-07`
**GIVEN** two signed-in devices in a sync group
**WHEN** the leader plays
**THEN** it pushes `sync_state` over the WebSocket and the follower(s) follow; the
leader role and presence are tracked over the same socket.

**Source:** Evidence: `.ai-context/reconstruction/functional-capabilities.md:112-124`, `.ai-context/reconstruction/business-workflows.md:56-60`

### AC-409 — Hand-off transfers playback to another signed-in device

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `WF-07`, `RULE-23`
**GIVEN** playback on device A and a signed-in device B
**WHEN** the user transfers playback (via the transfer endpoint or by joining a sync
group)
**THEN** playback resumes/continues on B, optionally in sync across devices; a
command whose target is offline is delivered when it returns rather than erroring
(`FAIL-323`).

**Source:** Evidence: `.ai-context/reconstruction/business-workflows.md:56-60`, `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:146-150`

### AC-410 — A client disconnect mid-stream is not an error

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `FAIL-319`
**GIVEN** a streaming range request
**WHEN** the client disconnects mid-stream
**THEN** the request simply ends; no error is raised and no failure is recorded.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:125-128`

### AC-411 — A device dropping cleans up presence

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `FAIL-322`
**GIVEN** a device or companion with an open WebSocket
**WHEN** it drops
**THEN** its socket closes and presence is updated; other devices keep working (one
device's drop degrades only that device).

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md:142-145`

### AC-412 — The Now-playing panel is reachable by deep link

**Provenance:** derived-from-observation · **Band:** 04
**Verifies:** `UIX-614`, `RG-VER-13`
**GIVEN** the web UI
**WHEN** it is opened at `?np=1` (optionally with a side panel query)
**THEN** the full Now-playing overlay opens on top of the current view; closing
returns to the underlying view.

**Source:** Evidence: `.ai-context/reconstruction/web-frontend/06-player-and-now-playing.md:338-340,447-452`

## Compatibility & deviations

- **`MAX_STREAM_SECONDS = 600`** is enforced **client-side, before the request**
  (`AC-406`); the backend cache does not enforce it, so the two must stay in step.
  Evidence: `.ai-context/reconstruction/web-frontend/06-player-and-now-playing.md:450-452`.
- **The transcode header vocabulary** (`{fmt}/{kbps}` or `no`) is part of the observable
  contract (`AC-405`).
- **A disconnected client is a non-event** (`AC-410`); recording it as a failure
  would diverge.

## Open questions

- `Q-9` (`bounds`) — Whether `POST /api/stream/prefetch` has a bounded return beyond
  the queue acknowledgement is `unknown`. Evidence:
  `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md:213`.
- `Q-3` (`schema`) — The exact `{url}`/likes response field sets are asserted
  behaviourally where only a builder is visible.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/api-contracts/08-likes-and-streaming.md` | 34, 102-133, 141-166, 175-213 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 160 |
| `.ai-context/reconstruction/functional-capabilities.md` | 112-124, 149 |
| `.ai-context/reconstruction/failure-behavior/04-auth-and-streaming-failures.md` | 125-150 |
| `.ai-context/reconstruction/web-frontend/06-player-and-now-playing.md` | 93-119, 338-340, 447-452 |
| `.ai-context/reconstruction/business-workflows.md` | 56-60 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
