# External Music Servers

> Purpose-first: this file carries the **technology records** (`INT-*`) for the
> optional external music services Downtify talks to — scrobbling, an external
> Subsonic server, the Spotify companion extension, and the built-in radio
> connector. Capability layer: `RES-07` (scrobble to own profile), `RES-08`
> (external server sync), `RES-17` (personal Spotify mixes), `RES-18` (radio).
> Technology record: ListenBrainz, Navidrome over Subsonic, browser companion
> extension, SUB/WAVE-style radio routes.
> Companion documents: `external-services.md`, `failure-behavior.md`,
> `api-contracts/15-subsonic.md`, `01-responsibility-model.md`.
> Evidence: `downtify/integrations/`, `downtify/radio_routes.py`.

## Scope

In scope: scrobbling (`INT-08`), the Navidrome/Subsonic integration (`INT-09`),
the Spotify companion (`INT-14`) and the radio connector (`INT-21`). Out of scope:
the Subsonic **server** bridge Downtify exposes (`api-contracts/15-subsonic.md`)
— that is an interface, not an outbound integration.

## Body — technology records

### INT-08 — ListenBrainz scrobbling

**Responsibility carried:** RES-07. **Technology:** `httpx` against the official
`https://api.listenbrainz.org` (a self-hosted equivalent may be set). Each account
has its own token, switch and queue.

**Contract (constants observed).** `BATCH=100`, `MAX_PENDING=5000`,
`RETRY_SECONDS=(60,300,900,3600)`, `TIMEOUT_SECONDS=20`, `MAX_TOKEN_LENGTH=200`,
`MAX_TEXT=500`, `CLIENT_NAME='Downtify'`.

**Guarantees.** Plays queue in `<data>/listenbrainz.json` and are sent
oldest-first when the network returns; a `401` stops the account until a new
token; a `400` drops only that listen; anything else retries. A per-account
`navidrome_sends` switch suppresses Downtify's sending because Navidrome
scrobbles for that user.

Evidence: `downtify/integrations/listenbrainz.py:1-62`;
`external-services.md` EXT-14.

### INT-09 — Navidrome integration

**Responsibility carried:** RES-08. **Technology:** Navidrome over the **Subsonic
API**, via `httpx`.

**Contract.** Uses: playlist sync (create via form POST in batches
`_PLAYLIST_SONG_ID_BATCH=80` to avoid HTTP 414 from oversized GET query strings),
ratings copy, plays/stars into Discover (`getAlbumList2` *frequent* and
`getStarred2`), an index of Navidrome ids, and configuration checks. Subsonic
error code 40 = wrong credentials.

**Guarantees.** A failing integration keeps its last answer and never breaks
Discover.

Evidence: `downtify/integrations/navidrome.py:1-17,36-53`;
`downtify/integrations/navidrome_ratings.py`;
`downtify/integrations/navidrome_listens.py:1-20`;
`downtify/integrations/navidrome_index.py`;
`downtify/integrations/check.py`; `external-services.md` EXT-15.

### INT-14 — Spotify companion (personal mixes)

**Responsibility carried:** RES-17. **Technology:** an optional browser extension
(`downtify/integrations/companion_extension/`) running in a browser *the user* is
signed in to Spotify in.

**Contract.** The user's Spotify sign-in never leaves that browser; Downtify sees
only song lists plus the account name (to detect when the browser signed in to
someone else). Downtify drives the schedule: time slots with **seats** (reads
allowed), each slot optionally limited to mix **kinds**; one read out at a time,
spread evenly over the slot with jitter and a minimum gap. Server side: a store
plus a loop started at boot, and the `spotify_companion_agent.py`.

**Failure behavior.** Signed-out (generic) lists only. Evidence:
`external-services.md` EXT-05.

Evidence: `downtify/integrations/spotify_companion.py:1-30`;
`downtify/integrations/spotify_companion_agent.py`;
`downtify/web/app.py:709-713`.

### INT-21 — Radio (SUB/WAVE-style)

**Responsibility carried:** RES-18. **Technology:** a built-in router at
`/api/v1/radio` with settings, a `wake` action and a stream endpoint, included
before the main routers. Reads an optional `DOWNTIFY_SUBWAVE_URL` station and
persists `subwave-radio-settings.json` beside `settings.json`; responses are
served `private, no-store` with buffering disabled for streaming.

**Failure behavior.** Radio settings that cannot be read return `503`
`Radio settings unavailable`. The details of the upstream station protocol were
**not investigated** — see open questions.

Evidence: `downtify/radio_routes.py:24`, `downtify/web/app.py:1071-1073`.

## Compatibility & deviations

- No behavioural deviation recorded; these reproduce the previously published
  `integration-contracts.md` INT-08/INT-09/INT-14/INT-21.
- The rebuild MUST keep the Subsonic **outbound** client and the Subsonic
  **bridge** separate (`target-architecture.md` §5).

## Open questions

- **Q-04-1** — The **radio** upstream/provider protocol was not identified
  (only the Downtify-side routes were read). Status: **unknown**.
- **Q-04-2** — `integrations/spotify_companion_agent.py` and the extension's
  message protocol were not traced end to end; `navidrome_index.py` record shape
  and `check.py` catalogue were read only at header level. Status: **inferred**.
- **Q-04-3** — Whether every Navidrome call path honours the outbound proxy
  policy. Status: **unknown**.

## Evidence index

| Record | Evidence |
| --- | --- |
| INT-08 | `downtify/integrations/listenbrainz.py:1-62` |
| INT-09 | `downtify/integrations/navidrome.py:1-17,36-53`, `navidrome_listens.py:1-20`, `navidrome_ratings.py`, `navidrome_index.py` |
| INT-14 | `downtify/integrations/spotify_companion.py:1-30`, `companion_extension/`, `web/app.py:709-713` |
| INT-21 | `downtify/radio_routes.py:24`, `downtify/web/app.py:1071-1073` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
