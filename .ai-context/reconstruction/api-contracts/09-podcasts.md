# Podcasts (API-12)

**Purpose.** This document specifies the routes that let a caller subscribe to
podcast shows, browse their episodes, download episodes into the library, and
track per-episode playback position. Podcasts enter the system by URL (an RSS feed
or a Spotify show), are stored in their own tables, and their downloaded audio
lands in the library's `Podcasts/` folder so the rest of the app can play it. The
rebuild team needs this because podcasts are a self-contained subsystem with its
own store, its own feed parsing (RSS/Atom plus an iTunes search fallback), and a
playback-position model distinct from music.

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence.

Evidence base: `downtify/web/routes/podcasts.py`,
`downtify/player/podcasts.py`, `downtify/library/catalog.py`.

## Scope

- **In scope:** every route registered by `downtify/web/routes/podcasts.py`
  (`APIRouter(dependencies=[Depends(deps.library_only_guard)])`, evidence
  `downtify/web/routes/podcasts.py:61`), the podcast store, feed resolution and
  episode download.
- **Out of scope:** the monitor's podcast **watch** kind (a podcast feed can also
  be watched for new episodes; see `10-monitor-discover-artists.md`, API-13), and
  the general download queue (`05-downloads-and-queue.md`).
- **Compatibility target:** the web app's unversioned `/api/...` contract, behind
  the library-only guard. Behaviour, not code; no request/response type is
  invented.

---

## Half 1 — Capability layer

### Capability summary

A caller can:

1. **Resolve a link** — turn a URL (RSS feed or Spotify show) into a show plus its
   episodes, occasionally matching one episode.
2. **Search** for shows by text.
3. **Subscribe** to a feed (with a retention and check interval).
4. **List** shows, read one show, and list its episodes (with dismissed ones
   optionally included).
5. **Update** a subscription (retention, interval, enabled).
6. **Unsubscribe** (optionally deleting downloaded files).
7. **Download** an episode; **remove** a downloaded episode; **save playback
   position**.

### Domain concepts

- **Shows and episodes are stored in dedicated tables** (`podcast_shows`,
  `podcast_episodes`, `podcast_playback`). A show carries its own retention policy
  and a check interval, and each show payload is enriched with the monitor watch's
  fields (`watch_id`, `interval_minutes`, `enabled`, `last_checked`,
  `episode_count`, `downloaded_count`). Evidence:
  `downtify/player/podcasts.py:788,825,839,858`;
  `downtify/web/routes/podcasts.py:116`.
- **Downloaded audio lives in the library's `Podcasts/` folder** and is excluded
  from the ordinary music scan. Evidence: `downtify/library/catalog.py:128`.
- **Feeds are RSS/Atom.** Resolution parses a feed; a Spotify show is resolved to
  its public RSS feed. Evidence: `downtify/player/podcasts.py:339,378`.

---

## Half 2 — Technology record

**Framework.** The router is part of the same **FastAPI** (ASGI/Starlette)
application; responses are JSON. Evidence:
`downtify/web/routes/podcasts.py:1-61`.

**Route guard / scope.** `APIRouter(dependencies=[Depends(deps.library_only_guard)])`
guards every route. Evidence: `downtify/web/routes/podcasts.py:61`.

**Feed parsing.** Feeds are parsed with **feedparser**; shows are searched through
the **iTunes** directory, and a Spotify show link is resolved via Spotify. Evidence:
`downtify/player/podcasts.py:339,378,415`.

**Persistence.** `PodcastStore` owns three tables on the application database:
`podcast_shows`, `podcast_episodes`, `podcast_playback`. Evidence:
`downtify/player/podcasts.py:788,825,839,858`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-12-01 | `POST /api/podcasts/resolve` | library guard | no |
| API-12-02 | `GET /api/podcasts/search` | library guard | no |
| API-12-03 | `POST /api/podcasts/subscribe` | library guard | no |
| API-12-04 | `GET /api/podcasts/shows` | library guard | no |
| API-12-05 | `GET /api/podcasts/shows/{show_id}` | library guard | no |
| API-12-06 | `GET /api/podcasts/shows/{show_id}/episodes` | library guard | no |
| API-12-07 | `PATCH /api/podcasts/shows/{show_id}` | library guard | no |
| API-12-08 | `DELETE /api/podcasts/shows/{show_id}` | library guard | no |
| API-12-09 | `POST /api/podcasts/episodes/{episode_id}/download` | library guard | yes (download) |
| API-12-10 | `DELETE /api/podcasts/episodes/{episode_id}` | library guard | no |
| API-12-11 | `PUT /api/podcasts/episodes/{episode_id}/playback` | library guard | no |

Evidence: `downtify/web/routes/podcasts.py:140,213,221,273,289,300,318,355,389,
454,480`.

### Per-operation detail

#### API-12-01 — `POST /api/podcasts/resolve`

- **Body:** `{url}` — required.
- **Behaviour:** resolves a link to a show plus its episodes and reports whether
  the caller is already subscribed; may match a single episode.
- **Response shape:** `{show: {name, author, description, artwork_url, feed_url,
  source_url}, episodes, matched_episode_guid, already_subscribed}`.
- **Status:** `200`; `400` `url is required`; `404` `"{name}" has no public RSS
  feed...`; `400` `Could not read a podcast feed from that link` / `That link is
  not a podcast RSS feed`.
- Evidence: `downtify/web/routes/podcasts.py:140-210`;
  `downtify/player/podcasts.py:339,378`.

#### API-12-02 — `GET /api/podcasts/search`

- **Params:** `q` (default `''`).
- **Response shape:** `{results}` — shows from the iTunes directory.
- **Status:** `200`.
- Evidence: `downtify/web/routes/podcasts.py:213-218`;
  `downtify/player/podcasts.py:415`.

#### API-12-03 — `POST /api/podcasts/subscribe`

- **Body:** `{feed_url, name, author, description, artwork_url, source_url,
  retention, interval_minutes}` — `interval_minutes` defaults to 720.
- **Behaviour:** subscribes to the feed and starts tracking episodes.
- **Response shape:** the created show payload (with the monitor watch fields).
- **Status:** `200`; `400` `feed_url and name are required`; `409` `Already
  subscribed to this podcast`.
- Evidence: `downtify/web/routes/podcasts.py:221-270`.

#### API-12-04 — `GET /api/podcasts/shows`

- **Response shape:** the list of subscribed shows (each with the monitor watch
  fields and episode/downloaded counts).
- **Status:** `200`.
- Evidence: `downtify/web/routes/podcasts.py:273-286`;
  `downtify/player/podcasts.py:1030`.

#### API-12-05 — `GET /api/podcasts/shows/{show_id}`

- **Response shape:** one show payload.
- **Status:** `200`; `404` `Show not found`.
- Evidence: `downtify/web/routes/podcasts.py:289-297`;
  `downtify/player/podcasts.py:1005`.

#### API-12-06 — `GET /api/podcasts/shows/{show_id}/episodes`

- **Params:** `include_dismissed` (bool, default false).
- **Response shape:** `{show, episodes}`.
- **Status:** `200`; `404` (show not found).
- Evidence: `downtify/web/routes/podcasts.py:300-315`;
  `downtify/player/podcasts.py:1157`.

#### API-12-07 — `PATCH /api/podcasts/shows/{show_id}`

- **Body:** `{retention, interval_minutes, enabled}`.
- **Behaviour:** updates the subscription's retention, check interval, or enabled
  flag.
- **Response shape:** the updated show payload.
- **Status:** `200`; `404` (show not found).
- Evidence: `downtify/web/routes/podcasts.py:318-352`.

#### API-12-08 — `DELETE /api/podcasts/shows/{show_id}`

- **Params:** `keep_files` (bool, default false).
- **Behaviour:** unsubscribes; unless `keep_files` is set, deletes the downloaded
  episode files.
- **Response shape:** `{ok, show, files_deleted}`.
- **Status:** `200`; `404` (show not found).
- Evidence: `downtify/web/routes/podcasts.py:355-386`;
  `downtify/player/podcasts.py:1092`.

#### API-12-09 — `POST /api/podcasts/episodes/{episode_id}/download`

- **Behaviour:** queues the episode audio for download into `Podcasts/` and marks
  it downloaded.
- **Response shape:** the episode payload; shape
  `unknown, see downtify/player/podcasts.py`.
- **Status:** `200`; `404` `Episode not found` / `Show not found`; `500`
  `Downloader not ready`; `502` `Download failed: {exc}`.
- Evidence: `downtify/web/routes/podcasts.py:389-451`;
  `downtify/player/podcasts.py:691,1188`.

#### API-12-10 — `DELETE /api/podcasts/episodes/{episode_id}`

- **Behaviour:** removes a downloaded episode (and its file).
- **Response shape:** `{ok: true}`.
- **Status:** `200`; `404` (episode not found).
- Evidence: `downtify/web/routes/podcasts.py:454-477`;
  `downtify/player/podcasts.py:1197`.

#### API-12-11 — `PUT /api/podcasts/episodes/{episode_id}/playback`

- **Body:** `{position_seconds, played}`.
- **Behaviour:** saves the per-episode playback position.
- **Response shape:** the saved playback state; shape
  `unknown, see downtify/player/podcasts.py`.
- **Status:** `200`; `404` (episode not found).
- Evidence: `downtify/web/routes/podcasts.py:480-505`;
  `downtify/player/podcasts.py:1213`.

---

## Compatibility & deviations

- **Feed-first.** A subscribe/resolve request MUST carry a feed URL; a Spotify show
  link is resolved to its public RSS feed. Evidence:
  `downtify/player/podcasts.py:339,378`.
- **Store shape.** Shows, episodes and playback positions MUST live in the three
  `PodcastStore` tables. Evidence:
  `downtify/player/podcasts.py:788,825,839,858`.
- **Episode location.** Downloaded audio MUST land under the library's `Podcasts/`
  folder and be excluded from the ordinary music scan. Evidence:
  `downtify/library/catalog.py:128`.
- **Default interval.** `interval_minutes` defaults to 720 in `subscribe`.
  Evidence: `downtify/web/routes/podcasts.py:221-270`.
- **Enriched show payload.** A show response MUST include the monitor watch fields
  (`watch_id`, `interval_minutes`, `enabled`, `last_checked`, `episode_count`,
  `downloaded_count`). Evidence: `downtify/web/routes/podcasts.py:116`.

## Open questions

- `Q-1` — The full episode row shape returned by `GET .../episodes`, download and
  playback is not enumerated: `unknown, see downtify/player/podcasts.py`.
- `Q-2` — The `retention` value space (allowed values) is not captured: `unknown,
  see downtify/player/podcasts.py`.
- `Q-3` — The `Episodes` payload of `resolve` (API-12-01) and how
  `matched_episode_guid` is chosen is summarised, not exhaustively documented:
  `unknown, see downtify/player/podcasts.py:357`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/podcasts.py` | 61, 116, 140-210, 213-218, 221-270, 273-297, 300-315, 318-386, 389-451, 454-505 |
| `downtify/player/podcasts.py` | 339, 357, 378, 415, 691, 788, 825, 839, 858, 946, 1005, 1030, 1092, 1157, 1188, 1197, 1213 |
| `downtify/library/catalog.py` | 128 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
