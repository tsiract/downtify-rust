# Integration Responsibility Model

> Purpose-first: this file defines the **capability layer** of Downtify's
> integrations — the technology-free responsibilities (`RES-*`) the server
> delegates to other systems, and the policy that governs them. It does **not**
> name concrete providers; each `RES-*` is carried by one or more `INT-*`
> technology records in the sibling sub-documents.
> Companion documents: `external-services.md` (`EXT-*`, the services
> themselves), `failure-behavior.md` (per-capability degradation), and the
> sub-documents of this folder.
> Evidence: `downtify/integrations/`, `downtify/sources/`, `downtify/metadata/`,
> `downtify/tagging/`, `downtify/discovery/`, `downtify/core/`,
> `downtify/doctor/`.

## Scope

In scope: the responsibility catalogue, the optionality policy, and the
cross-cutting rules that every integration must follow. Out of scope: the
concrete provider contracts (sub-documents 02–06), the wire interfaces
(`api-contracts/`), the durable persistence model (`data-contracts.md`), and
the security controls (`security-requirements.md`).

## Responsibility catalogue (`RES-*`)

Every entry is a **boundary**: Downtify delegates the responsibility to some
external system or provider and must tolerate that system being absent, slow or
wrong. All integrations are **optional unless noted**; Downtify degrades to its
built-in defaults (YouTube-based) when an optional provider is off.

| id | Responsibility | Default provider | Optionality | Carried by |
| --- | --- | --- | --- | --- |
| RES-01 | Resolve a pasted link into song/album/artist metadata | Spotify public embed pages (keyless) | required | INT-01 |
| RES-02 | Find and fetch the audio for a song | YouTube via `yt-dlp` (+ YouTube Music search) | required | INT-02 |
| RES-03 | Convert audio to the user's format/bitrate and write tags | `ffmpeg` + `mutagen` | required | INT-04 |
| RES-04 | Produce synchronized or plain lyrics for a file | lrclib → NetEase → Kugou (keyless) | optional-enrichment | INT-05 |
| RES-05 | Find the best available cover art for a release | Spotify/iTunes/YouTube Music/Deezer | required-enrichment | INT-06 |
| RES-06 | Establish a recording's identity (ISRC / fingerprint) | Deezer search; AcoustID (opt-in) | optional-enrichment | INT-07 |
| RES-07 | Send a user's plays to their own scrobble profile | ListenBrainz (per-user token) | optional | INT-08 |
| RES-08 | Keep an external music server in sync (playlists, ratings, plays, index) | Navidrome over Subsonic | optional | INT-09 |
| RES-09 | Acquire tracks from alternative sources when YouTube fails | slskd (Soulseek), Deemix (Deezer), SoundCloud | optional | INT-03 |
| RES-10 | Tell an operator what the long jobs are doing | Discord / ntfy / Gotify / webhook | optional | INT-11, INT-12 |
| RES-11 | Detect and self-repair a broken YouTube download path | yt-dlp self-update + health monitor | built-in | INT-17 |
| RES-12 | Let a phone find the server on the LAN without an address | mDNS / DNS-SD announcement | optional | INT-18 |
| RES-13 | Route all outbound HTTP through a proxy when configured | env-based outbound proxy | optional | INT-19 |
| RES-14 | Allow an AI assistant to inspect and suggest Doctor repairs | MCP server (Streamable HTTP) | optional | INT-15 |
| RES-15 | Persist all state | SQLite (default) or PostgreSQL, file-per-store | required | INT-20 |
| RES-16 | Check for a newer Downtify release | GitHub Releases API (hourly, non-blocking) | built-in | INT-16 |
| RES-17 | Read a signed-in user's personal Spotify mixes | browser companion extension | optional | INT-14 |
| RES-18 | Serve a companion-style radio feature (SUB/WAVE) | built-in radio routes | built-in | INT-21 |
| RES-19 | Cache derived data and coordinate ephemeral cross-session state | in-process / on-disk today; **Valkey (PROPOSED)** for the rebuild | required-with-built-in-fallback | INT-23 |

Evidence: `external-services.md` (service-dependency summary),
`downtify/metadata/spotify.py`, `downtify/sources/providers.py`,
`downtify/tagging/lyrics.py`, `downtify/tagging/cover_sources.py`,
`downtify/metadata/isrc.py`, `downtify/metadata/acoustid.py`,
`downtify/integrations/listenbrainz.py`, `downtify/integrations/navidrome.py`,
`downtify/sources/slskd.py`, `downtify/integrations/notifications.py`,
`downtify/sources/ytdlp/update.py`, `downtify/core/mdns.py`,
`downtify/core/proxy.py`, `downtify/doctor/ai.py`, `downtify/core/db/`,
`downtify/core/update_check.py`, `downtify/integrations/spotify_companion.py`,
`downtify/radio_routes.py`.

`RES-19` is **new in this pass** and is **documented as a decision, not an
observation**: the observed system already caches derived data and holds
ephemeral coordination state in process memory; the rebuild adopts a cache
service for it. See `06-persistence-and-cache-responsibility.md`. The other
`RES-*` rows are **observed**.

## Policy — "optional unless noted / degrade to built-ins"

The following rules are **rebuilt-system obligations**. Unless a `RES-*` is
marked `required` or `built-in`, the rebuild MUST treat it as optional and MUST
run correctly with it disabled.

- **Optional means off-and-inert.** An optional integration makes no connection
  until an operator or user enables it (notifications, Aurral, Discord bot, AI
  helper, slskd, Deemix, Navidrome features, companion, AcoustID). Evidence:
  `integration-contracts.md#INT-11`..`INT-22` (see sub-documents), `failure-behavior.md`.
- **Degrade to the built-in default.** When an optional provider is off or
  failing, the system MUST fall back to its built-in path — the YouTube-based
  download flow — rather than failing the capability. Evidence:
  `external-services.md` (service-dependency summary, "Fallback" column),
  `failure-behavior.md`.
- **Required means the core flow depends on it.** `RES-01` (link resolution),
  `RES-02` (audio acquisition), `RES-03` (conversion/tagging) and `RES-15`
  (persistence) are load-bearing for the default experience; they have no
  fallback provider, only degraded/partial output. Evidence:
  `failure-behavior.md` CAP-01/CAP-02/CAP-03.
- **`built-in` means the responsibility is served by Downtify itself**, not an
  external service (yt-dlp self-repair `RES-11`, the SUB/WAVE radio routes
  `RES-18`, the update loop `RES-16`). Evidence: `downtify/sources/ytdlp/update.py`,
  `downtify/radio_routes.py`, `downtify/core/update_check.py`.

### Cross-cutting rules (observed)

- **Secrets live outside `settings.json`:** the AcoustID key
  (`<data>/.acoustid_key`), notification webhooks (`notifications.json`), the
  auth secret (`<data>/.auth_secret`), the Subsonic secret
  (`<data>/.subsonic_secret`), ListenBrainz tokens (`listenbrainz.json`), and
  the Deemix ARL (never stored). This keeps `GET /api/settings` and backups
  credential-free. Evidence: `downtify/metadata/acoustid.py`,
  `downtify/integrations/notifications.py`, `downtify/sources/deemix.py`.
- **Polite rate limiting is a contract:** Spotify (throttle + learnt hashes),
  MusicBrainz (1 req/s), AcoustID (3 req/s), iTunes (`_MIN_INTERVAL = 0.35 s`),
  ListenBrainz (batch + backoff), slskd (bounded search). Evidence:
  `downtify/metadata/spotify_throttle.py`, `downtify/metadata/musicbrainz.py`,
  `downtify/metadata/acoustid.py`, `downtify/metadata/itunes.py`,
  `downtify/integrations/listenbrainz.py`, `downtify/sources/slskd.py`.
- **Read-only or isolated where the blast radius matters:** the Discord bot is
  read-only; Aurral hand-over is an isolated folder with no bookkeeping; the AI
  helper changes state only through Doctor. Evidence:
  `downtify/integrations/discord_bot.py`, `downtify/integrations/aurral.py`,
  `downtify/doctor/ai.py`.
- **Every outbound call goes through the shared proxy policy** (`RES-13` /
  INT-19). Evidence: `downtify/core/proxy.py`.

## Compatibility & deviations

- **No deviation from the observed responsibility model.** The `RES-01`..`RES-18`
  catalogue matches the previously published `integration-contracts.md`.
- **`RES-19` is an addition, not an observation.** It is introduced by the
  rebuild decision to adopt Valkey (PROPOSED). Its technology record is
  registered as **`INT-23`**, not `INT-19`, because `INT-19` was already the
  observed outbound-proxy contract and identifiers MUST NOT be renumbered.
  See `06-persistence-and-cache-responsibility.md`.
- The `<data>` placeholder means the `DATABASE_DIR` volume (`/data` by default);
  see `deployment-architecture.md`.

## Open questions

- **Q-RES-1** — Is `RES-05` (cover art) truly *required-enrichment*, or should it
  be optional? Observed: covers are fetched by default; a total miss leaves the
  track untagged rather than failing. Evidence: `failure-behavior.md` CAP-05.
  Status: **inferred**.
- **Q-RES-2** — Should `RES-19` be optional-with-fallback or required? The
  rebuild proposal marks it optional (graceful in-process fallback). Status:
  **unknown** until the rebuild team decides. See
  `06-persistence-and-cache-responsibility.md`.

## Evidence index

| Claim | Evidence |
| --- | --- |
| Responsibility catalogue | `integration-contracts.md` (previous revision); sub-documents 02–06 |
| Optionality / degrade-to-built-in | `external-services.md` (summary), `failure-behavior.md` |
| Secrets outside `settings.json` | `downtify/metadata/acoustid.py:1-30`, `downtify/integrations/notifications.py:1-71`, `downtify/sources/deemix.py:19-27` |
| Rate limiting is a contract | `downtify/metadata/musicbrainz.py:1-27`, `downtify/metadata/acoustid.py:1-30`, `downtify/metadata/itunes.py`, `downtify/sources/slskd.py:51-58` |
| Proxy policy applies to all outbound | `downtify/core/proxy.py:113-171` |
| `RES-19` / `INT-23` decision | `06-persistence-and-cache-responsibility.md` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
