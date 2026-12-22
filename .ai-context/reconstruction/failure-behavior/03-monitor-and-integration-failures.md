# Monitor and integration failures

> **Purpose.** This document records what the rebuilt backend must do when an
> **external provider or companion service is absent, unreachable or wrong** —
> the Spotify metadata source, YouTube/yt-dlp, the lyrics/cover/identity
> providers, slskd/Deemix, ListenBrainz, Navidrome, notifications, the outbound
> proxy and the smaller companions — and when the **playlist monitor** cannot
> download a watched song. It states the observable outcome and recovery, then
> the concrete retry/fallback mechanics with evidence.
>
> Two halves. **Capability layer:** the user-visible behaviour (one provider's
> absence degrades one enrichment, never the server; a watched song is retried,
> never given up). **Technology record:** the retry/backoff/fallback mechanics.
> Behaviour only; no secrets.

## Scope

- **In scope:** link/match resolution provider failures (`CAP-01`/`CAP-02`); the
  playlist monitor's download-failure handling (`CAP-08`); discovery and artist
  pages (`CAP-12`); podcasts (`CAP-13`); notifications, backups, diagnostics,
  maintenance and the companion integrations (`CAP-14`); the outbound proxy
  policy. Integration records `INT-01`…`INT-22`.
- **Out of scope:** the tagging pipeline's own lyrics/cover failure outcome
  (`FAIL-110`/`FAIL-111`/`FAIL-112` in `02-library-and-download-failures.md`);
  auth and streaming (`04-auth-and-streaming-failures.md`); Doctor repairs
  (`06-doctor-and-repair-failures.md`).

---

## Half 1 — Capability layer

- An **optional provider** that is absent is simply not used; the request
  proceeds on the built-in path or with a partial enrichment.
- A **watched song** that keeps failing is retried on an exponential-style
  backoff and is **never** given up on.
- A **companion integration** that fails keeps its last answer and does not break
  the page that reads it.
- A **notification or backup** that fails is logged/skipped and retried on the
  next scheduled run; it is never retried forever in a tight loop.

## Half 2 — Technology record

### Provider absences (link, search and metadata)

- **FAIL-201 — Spotify metadata provider unavailable.** Link resolution reads
  keyless public Spotify embed pages; a page that no longer parses **degrades to
  whatever fields were obtained** rather than crashing. Because the endpoint is
  undocumented, query hashes are learnt and persisted and calls are throttled.
  Evidence: `downtify/metadata/spotify.py:1-6,28-60`;
  `../integration-contracts.md` INT-01.
- **FAIL-202 — YouTube / yt-dlp provider unhealthy.** Repeatedly failing YouTube
  downloads are reported as a **health signal**; the self-repair path is
  `FAIL-109`. Downloads keep working without cookies as a guest (Premium-only
  songs become invisible). Evidence: `downtify/sources/ytmusic_auth.py:1-7`;
  `../integration-contracts.md` INT-02, INT-17.
- **FAIL-203 — Unrecognized link or no matching track.** The download is reported
  failed for that item and the rest of a batch continues. Evidence:
  `../business-workflows.md` WF-01; `../functional-capabilities.md` CAP-01/02.
- **FAIL-204 — Legacy lyrics provider ids are no-ops.** The ids `genius`,
  `musixmatch`, `azlyrics` are accepted but produce **no lyrics** (`DEV-03`); the
  real providers' fallback outcome is `FAIL-110`. Evidence:
  `downtify/tagging/lyrics.py:10,43-53`; `../known-deviations.md` DEV-03.
- Lyrics, cover and identity provider **fallback outcomes** (total miss leaves no
  lyrics/art, never failing the download; AcoustID skipped when unconfigured) are
  recorded as `FAIL-110`, `FAIL-111`, `FAIL-112` in
  `02-library-and-download-failures.md`.

### Alternative sources (slskd / Deemix / SoundCloud)

- **Alternative source offline.** See `FAIL-106` (doc 02): slskd and Deemix are
  off by default and their outage fails only that source. slskd keeps an outage
  tracker and stores missed searches, so a missed search is not lost. Evidence:
  `downtify/sources/slskd_outage.py`, `downtify/sources/slskd_misses.py`;
  `../integration-contracts.md` INT-03.

### Playlist monitor (watch) failures

- **FAIL-205 — A watched song keeps failing.** It is retried on an
  exponential-style backoff: `wait = (time failing) / WAIT_SHARE`, with
  `WAIT_SHARE = 4`, clamped to `MIN_WAIT = 1 hour` … `MAX_WAIT = 7 days`. **It is
  never given up on.** Evidence: `downtify/monitor/retry_backoff.py:11-13,35-39,116`.
- **FAIL-206 — Conditions that could change the outcome change.** A new Downtify
  or yt-dlp version, or different audio sources, makes all waits **start over**
  (a `fingerprint()` of the two versions): every failing song is tried on the
  next check. Evidence: `downtify/monitor/retry_backoff.py:15-19,74-80,155-161`.
- **FAIL-207 — Operator override.** A watch's **Check now** tries every failing
  song immediately; **Forget failures** drops the failure rows (and the waits).
  Evidence: `downtify/monitor/retry_backoff.py:18-19,83-91,142-152`.
- **FAIL-208 — A failure list cannot be read.** It is treated as "waiting for
  nothing" (best effort), so a corrupt history never blocks a check. Evidence:
  `downtify/monitor/retry_backoff.py:142-152`.
- **FAIL-209 — Restart mid-sweep.** The reconcile result is persisted **before**
  the sweep, so nothing is lost. Evidence: `../operational-requirements.md`
  OPS-09; `downtify/web/app.py:660-663`.
- **FAIL-210 — A vanished file is forgotten.** A slower hourly reconcile sweep
  removes a downloaded-track record once its file is gone, with a persisted
  reconcile log so the result survives a restart. Evidence:
  `../operational-requirements.md` OPS-09; `downtify/monitor/core.py:4248`.

### Scrobble / sync integrations

- **FAIL-211 — ListenBrainz send fails.** Plays queue in
  `<data>/listenbrainz.json` and are sent oldest-first when the network returns;
  a `401` **stops the account until a new token**; a `400` drops only that listen;
  anything else retries (`RETRY_SECONDS = 60,300,900,3600`). Evidence:
  `downtify/integrations/listenbrainz.py:1-62`; `../integration-contracts.md`
  INT-08.
- **FAIL-212 — Navidrome integration fails.** A failing integration **keeps its
  last answer and never breaks Discover**; playlist sync batches to avoid HTTP 414
  from oversized GET query strings; Subsonic code 40 = wrong credentials.
  Evidence: `downtify/integrations/navidrome_listens.py:17-19`;
  `../integration-contracts.md` INT-09.
- **FAIL-213 — MusicBrainz rate-limit (503).** The client honours ≤ 1 request/s
  process-wide; a `503` means slow down and the request is retried. Evidence:
  `downtify/metadata/musicbrainz.py:1-27`; `../integration-contracts.md` INT-10.

### Operator-facing integrations

- **FAIL-214 — A notification send fails.** Only the **channel and HTTP status**
  are logged (no payload/secret); the event is **not retried forever** — the loop
  moves on. Evidence: `downtify/integrations/notifications.py:22-28`;
  `../security-requirements.md` SEC-12.
- **FAIL-215 — Notifications disabled.** The loop runs but sends nothing; no
  error. Evidence: `../operational-requirements.md` OPS-12.
- **FAIL-216 — A scheduled backup fails.** The next scheduled run retries;
  existing backups are kept (writing never leaves fewer than two good copies).
  Evidence: `../operational-requirements.md` OPS-12;
  `../integration-contracts.md` INT-22.
- **FAIL-217 — Aurral hand-over job after restart.** Hand-over jobs are in-memory
  and never outlive a restart — they reset (404 until re-created) and Aurral moves
  on. Evidence: `downtify/integrations/aurral.py:1-30`;
  `../integration-contracts.md` INT-13.
- **FAIL-218 — Update check fails.** The hourly GitHub Releases check never blocks
  a page; `GET /api/check_update` reads only the cached result. Evidence:
  `downtify/core/update_check.py:1-49`; `../operational-requirements.md` OPS-04.
- **FAIL-219 — A podcast feed fails to parse.** That feed's refresh fails; other
  feeds continue (best effort). Evidence: `../external-services.md` EXT (feedparser);
  `downtify/player/podcasts.py`.
- **FAIL-220 — Discovery cleanup / artist-art sharpen fails.** A failed discovery
  cleanup is retried on the next hourly run and the watch is not lost; a failed
  artist-art sharpen is logged and the existing art is kept. Evidence:
  `../operational-requirements.md` OPS-10, OPS-12.
- **FAIL-221 — Egress proxy misconfiguration.** All outbound HTTP resolves
  through the shared proxy policy; a `strict` flag and local bypasses apply, and a
  verification step exists. A provider that cannot be reached through the
  configured egress degrades per `FAIL-002`. Evidence: `downtify/core/proxy.py:1-34`;
  `../security-requirements.md` SEC-17; `../integration-contracts.md` INT-19.
- **FAIL-222 — Discord bot token rejected.** The read-only bot stops with a
  **page-visible error**; the token is never logged. Evidence:
  `downtify/integrations/discord_bot.py:1-18`; `../integration-contracts.md`
  INT-12.
- **FAIL-223 — Spotify companion absent / not paired.** The optional companion
  extension is the only reader of personal Spotify mixes; when it is absent the
  feature is unavailable (the user's Spotify sign-in never leaves the browser).
  Evidence: `downtify/integrations/spotify_companion.py:1-30`;
  `../integration-contracts.md` INT-14.
- **FAIL-224 — LAN discovery absent behind a Docker bridge.** mDNS/DNS-SD
  multicast does not reach the LAN on Docker's default bridge; a first-party app
  simply does not auto-discover the server. `network_mode: host` fixes it.
  Evidence: `downtify/core/mdns.py:1-56`; `../integration-contracts.md` INT-18.

---

## Compatibility & deviations

- **Never give up on a watch.** A rebuilt monitor MUST retry a failing watched
  song indefinitely with the documented clamp; it MUST NOT mark it permanently
  failed. Evidence: `downtify/monitor/retry_backoff.py:11-13,35-39,116`.
- **Keep the last good answer.** Navidrome-backed surfaces MUST keep their last
  answer on failure. Evidence: `downtify/integrations/navidrome_listens.py:17-19`.
- **Bound the retry of one-off events.** Notifications MUST NOT retry forever;
  scheduled backups MUST retry only on their next cadence. Evidence:
  `downtify/integrations/notifications.py:22-28`.
- **Legacy lyrics ids stay no-ops.** See `DEV-03`. Evidence:
  `downtify/tagging/lyrics.py:10,43-53`.
- **All egress honours the proxy policy** (`SEC-17`); no integration may bypass
  it. Evidence: `downtify/core/proxy.py:1-34`.

## Open questions

- `Q-1` — **Per-integration HTTP timeout/retry.** Beyond ListenBrainz and
  MusicBrainz, individual timeouts/retries were not traced for every integration.
  Partially `unknown, see ../integration-contracts.md` ("Not yet investigated").
- `Q-2` — **Notification event durability** across restart (whether un-sent
  events are replayed). `unknown, see downtify/integrations/notifications.py`.
- `Q-3` — **Radio upstream (SUB/WAVE).** The upstream provider and its failure
  behaviour were not identified. `unknown, see ../integration-contracts.md` INT-21.
- `Q-4` — **Companion/agent protocol failures.** `spotify_companion_agent.py` and
  the extension message protocol were not traced end to end. `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/metadata/spotify.py` | 1-6, 28-60 |
| `downtify/sources/ytmusic_auth.py` | 1-7 |
| `downtify/monitor/retry_backoff.py` | 11-19, 35-39, 74-91, 116, 142-161 |
| `downtify/monitor/core.py` | 4248 |
| `downtify/integrations/listenbrainz.py` | 1-62 |
| `downtify/integrations/navidrome_listens.py` | 17-19 |
| `downtify/integrations/notifications.py` | 1-71 |
| `downtify/integrations/aurral.py` | 1-30 |
| `downtify/integrations/discord_bot.py` | 1-18 |
| `downtify/integrations/spotify_companion.py` | 1-30 |
| `downtify/metadata/musicbrainz.py` | 1-27 |
| `downtify/core/update_check.py` | 1-49 |
| `downtify/core/proxy.py` | 1-34 |
| `downtify/core/mdns.py` | 1-56 |
| `downtify/tagging/lyrics.py` | 10, 43-53 |
| `../integration-contracts.md` | INT-01…INT-22 |
| `../operational-requirements.md` | OPS-04, OPS-09, OPS-10, OPS-12 |

Classification: observed; `unknown` for `Q-1`…`Q-4`.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
