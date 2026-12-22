# Monitor, Discover and Artists (API-13, API-14, API-15)

**Purpose.** This document specifies three related discovery surfaces. The
**Monitor** half (API-13) watches playlists and artists for new releases, keeps a
catalogue of what each watched artist has released, reports what is missing from
the library, and drives the "wanted" worklist that downloads the missing tracks.
The **Discover** half (API-14) surfaces charts, recommendations, and managed
collections, and records the listens that feed them. The **Artists** half (API-15)
provides artist search/info/similar, artist artwork management, and the artist
profile (bio and social links). The rebuild team needs this because these routes
carry the app's "what should I add next" logic, most of them are powered by
external catalogues (YouTube Music, Deezer, Spotify, MusicBrainz), and their
response shapes are the largest in the system.

Half 1 describes the interfaces in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence.

Evidence base: `downtify/web/routes/monitor.py`, `downtify/web/routes/wanted.py`,
`downtify/web/routes/discover.py`, `downtify/web/routes/artists.py`,
`downtify/monitor/core.py`, `downtify/monitor/artist_catalogue.py`,
`downtify/discovery/discover.py`.

## Scope

- **In scope:** every route registered by `downtify/web/routes/monitor.py` and the
  `wanted` sub-router (`prefix='/api/monitor/wanted'`), by
  `downtify/web/routes/discover.py`, and by `downtify/web/routes/artists.py` (all
  behind the library-only guard), plus the watch/catalogue/recommendation stores
  that shape their responses.
- **Out of scope:** the podcast **watch** kind as a podcast feature
  (`09-podcasts.md`), the download queue the "wanted" worklist feeds
  (`05-downloads-and-queue.md`), and the artist picture proxy internals beyond the
  observable contract.
- **Compatibility target:** the web app's unversioned `/api/...` contract, behind
  the library-only guard. Behaviour, not code; no request/response type is
  invented.

---

## Half 1 — Capability layer

### Capability summary

**Monitor.** A caller can:

1. **Watch** a playlist, an artist (optionally a podcast), with an interval, a set
   of release kinds (album/single/ep), and a "new only" flag.
2. **Browse a watched artist's releases** — its catalogue, the per-release state
   (complete/partly/missing/upcoming/skipped/not_watched/off/not_own), the tracks
   of a release, and whether it is in the library.
3. **Choose per release** — `on` (force), `off` (never), or `''` (follow the watch).
4. **Trigger checks**, **download missing**, **forget failures**, and read
   **stats/progress/provenance**.
5. **Manage artist suggestions** and the **reconcile** log.
6. **Run the wanted worklist** — check-all, download-all, stop, and poll the job.

**Discover.** A caller can:

1. **Get the chart** and **recommendations** (from a library digest).
2. **Get collections** (Spotify/Deezer derived).
3. **Record listens** that feed recommendations; **clear** them.
4. **Block/unblock** recommendation names.

**Artists.** A caller can:

1. **Search** artists, and read **top songs/albums**, **info** and **similar**.
2. **Manage artwork** — read, search, bulk, Spotify candidate, from-URL, upload,
   delete, and the **photo proxy**.
3. **Manage the profile** — read, ensure, fetch/preview/set/delete the bio, and set
   social links; read a Spotify artist's top songs, and top songs from a URL.

### Domain concepts

- **A watch has a kind.** `playlist`, `artist`, or `podcast`; its source is one of
  `spotify`, `youtube_music`, `deezer`, `musicbrainz`, `listenbrainz`. A watch's
  public payload (`to_dict()`) drops the private `baseline_pending`, turns
  `release_types` into a list, and adds `source`. Evidence:
  `downtify/monitor/core.py:300-317,347-348,520,560`.
- **Release state** is computed against the catalogue and the library
  (complete/partly/missing/upcoming/skipped/not_watched/off/not_own); a per-release
  choice is `''`/`on`/`off`. Evidence:
  `downtify/monitor/artist_catalogue.py:55,690,713,729,738`.
- **Recommendations decay.** The discover store weights listens with a half-life of
  `LISTEN_HALF_LIFE_DAYS` = 45 days. Evidence:
  `downtify/discovery/discover.py:84`.
- **Artist art is sidecar files.** Profile data is JSON under `.metadata/ArtistData/`;
  images under `.metadata/ArtistImage|ArtistBannerImage`; top songs under
  `.metadata/ArtistTopSongs/`. Evidence:
  `downtify/web/routes/artists.py:132-721`.

---

## Half 2 — Technology record

**Framework.** All three routers are part of the same **FastAPI**
(ASGI/Starlette) application; responses are JSON except cover/photo responses,
which are `FileResponse`/`Response`/`RedirectResponse`. Evidence:
`downtify/web/routes/monitor.py:1-134`;
`downtify/web/routes/discover.py:1-77`; `downtify/web/routes/artists.py:1-129`.

**Route guard / scope.** Each router declares
`APIRouter(dependencies=[Depends(deps.library_only_guard)])`; the `wanted`
sub-router adds `prefix='/api/monitor/wanted'`. Discover routes call
`deps.require_discover()`. Evidence: `downtify/web/routes/monitor.py:134`;
`downtify/web/routes/wanted.py:49-52`; `downtify/web/routes/discover.py:77`;
`downtify/web/routes/artists.py:129`.

**External catalogues.** Watches and artist data come from **YouTube Music**,
**Deezer**, **Spotify** and **MusicBrainz**; discovery collections come from
Deezer (related artists) and Spotify (search). Evidence:
`downtify/monitor/core.py:309-317`;
`downtify/discovery/discover.py:1057,1267,1439`.

**Caching.** Monitor playlist covers carry `Cache-Control: private, max-age=3600`;
cached artist photos carry `public, max-age={BROWSER_CACHE_SECONDS}` with an
`ETag`. Evidence: `downtify/web/routes/monitor.py:450`;
`downtify/web/routes/artists.py:205`.

### Operation index — API-13 (Monitor)

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-13-01 | `GET /api/monitor/artist-suggestions` | library guard + user | no |
| API-13-02 | `GET /api/monitor/artist-suggestions/resolve` | library guard + user | no |
| API-13-03 | `GET /api/monitor/playlists` | library guard | no |
| API-13-04 | `GET /api/monitor/playlists/{playlist_id}/cover` | library guard | no |
| API-13-05 | `POST /api/monitor/playlists` | library guard | no |
| API-13-06 | `PATCH /api/monitor/playlists/{playlist_id}` | library guard | no |
| API-13-07 | `PATCH /api/monitor/playlists` | library guard | no |
| API-13-08 | `DELETE /api/monitor/playlists/{playlist_id}` | library guard | no |
| API-13-09 | `GET /api/monitor/playlists/{playlist_id}/releases` | library guard | no |
| API-13-10 | `GET /api/monitor/playlists/{playlist_id}/releases/tracks` | library guard | no |
| API-13-11 | `POST /api/monitor/playlists/{playlist_id}/releases/inventory` | library guard | yes (job) |
| API-13-12 | `POST /api/monitor/playlists/{playlist_id}/releases/download-missing` | library guard | yes (download) |
| API-13-13 | `PATCH /api/monitor/playlists/{playlist_id}/releases` | library guard | no |
| API-13-14 | `POST /api/monitor/playlists/{playlist_id}/check` | library guard | yes (check) |
| API-13-15 | `DELETE /api/monitor/playlists/{playlist_id}/failures` | library guard | no |
| API-13-16 | `GET /api/monitor/playlists/{playlist_id}/tracks` | library guard | no |
| API-13-17 | `GET /api/monitor/stats` | library guard | no |
| API-13-18 | `GET /api/monitor/progress` | library guard | no |
| API-13-19 | `GET /api/monitor/provenance` | library guard | no |
| API-13-20 | `GET /api/monitor/reconcile` | library guard | no |
| API-13-21 | `POST /api/monitor/reconcile/forget` | library guard | no |
| API-13-22 | `POST /api/monitor/reconcile/clear` | library guard | no |
| API-13-23 | `POST /api/monitor/wanted/check-all` | library guard | yes (job) |
| API-13-24 | `POST /api/monitor/wanted/download-all` | library guard | yes (job) |
| API-13-25 | `POST /api/monitor/wanted/stop` | library guard | no |
| API-13-26 | `GET /api/monitor/wanted/job` | library guard | no |
| API-13-27 | `GET /api/monitor/wanted` | library guard | no |

Evidence: `downtify/web/routes/monitor.py:371,412,433,450,480,578,659,724,823,837,
871,922,966,1007,1305,1325,1134,1169,1223,1405,1414,1430`;
`downtify/web/routes/wanted.py:320,327,335,350,359`.

### Operation index — API-14 (Discover)

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-14-01 | `GET /api/discover/chart` | library guard | no |
| API-14-02 | `POST /api/discover` | library guard | no |
| API-14-03 | `POST /api/discover/collections` | library guard | no |
| API-14-04 | `POST /api/discover/collections/deezer` | library guard | no |
| API-14-05 | `POST /api/discover/collections/spotify` | library guard | no |
| API-14-06 | `POST /api/discover/listens` | library guard | no |
| API-14-07 | `DELETE /api/discover/listens` | library guard | no |
| API-14-08 | `GET /api/discover/blocked` | library guard | no |
| API-14-09 | `POST /api/discover/blocked` | library guard | no |
| API-14-10 | `DELETE /api/discover/blocked` | library guard | no |

Evidence: `downtify/web/routes/discover.py:80,119,146,182,213,251,294,309,320,336`.

### Operation index — API-15 (Artists)

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-15-01 | `GET /api/artists/search` | library guard | no |
| API-15-02 | `GET /api/artists/top_songs` | library guard | no |
| API-15-03 | `GET /api/artists/top_albums` | library guard | no |
| API-15-04 | `GET /api/artists/info` | library guard | no |
| API-15-05 | `GET /api/artists/similar` | library guard | no |
| API-15-06 | `GET /api/artists/art` | library guard | no |
| API-15-07 | `GET /api/artists/photo-proxy` | library guard | no |
| API-15-08 | `POST /api/artists/art/bulk` | library guard | no |
| API-15-09 | `GET /api/artists/art/search` | library guard | no |
| API-15-10 | `GET /api/artists/art/spotify_candidate` | library guard | no |
| API-15-11 | `POST /api/artists/art/from_url` | library guard | no |
| API-15-12 | `POST /api/artists/art/upload` | library guard | no |
| API-15-13 | `DELETE /api/artists/art` | library guard | no |
| API-15-14 | `GET /api/artists/profile` | library guard | no |
| API-15-15 | `GET /api/artists/top_songs/spotify` | library guard | no |
| API-15-16 | `GET /api/artists/top_songs/url` | library guard | no |
| API-15-17 | `POST /api/artists/profile/ensure` | library guard | yes (sharpen job) |
| API-15-18 | `POST /api/artists/profile/bio` | library guard | no |
| API-15-19 | `POST /api/artists/profile/bio/preview` | library guard | no |
| API-15-20 | `DELETE /api/artists/profile/bio` | library guard | no |
| API-15-21 | `PUT /api/artists/profile/bio` | library guard | no |
| API-15-22 | `PUT /api/artists/profile/social` | library guard | no |

Evidence: `downtify/web/routes/artists.py:132,141,148,155,160,186,205,273,293,313,
375,401,427,439,446,681,492,518,538,564,573,586`.

### Per-operation detail — API-13 (Monitor)

#### API-13-01 — `GET /api/monitor/artist-suggestions`

- **Auth:** requires a signed-in user; otherwise `401` `Sign in required`.
- **Params:** `listening_offset` (int ≥0), `library_offset` (int ≥0), `limit`
  (int ≥1, ≤100, default 20).
- **Response shape:** the suggestion list; shape
  `unknown, see downtify/monitor/core.py`.
- **Status:** `200`; `401` `Sign in required`.
- Evidence: `downtify/web/routes/monitor.py:371-409`.

#### API-13-02 — `GET /api/monitor/artist-suggestions/resolve`

- **Auth:** requires a signed-in user.
- **Params:** `name` (required, 1–200 chars).
- **Response shape:** `artist_candidates(name, providers.search_artists(name,
  limit=10))`; shape `unknown, see downtify/monitor/core.py`.
- **Status:** `200`; `401`; `400` `Artist name required`.
- Evidence: `downtify/web/routes/monitor.py:412-430`.

#### API-13-03 — `GET /api/monitor/playlists`

- **Response shape:** a list, one row per watch: `{**playlist.to_dict(),
  'read_failure': ...}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/monitor.py:433-447`;
  `downtify/monitor/core.py:560`.

#### API-13-04 — `GET /api/monitor/playlists/{playlist_id}/cover`

- **Behaviour:** serves the watch's cover; if not local, redirects to the remote.
- **Response shape:** image bytes (`image/jpeg`) with `Cache-Control: private,
  max-age=3600`, or a `302` redirect.
- **Status:** `200`; `302`; `404` `No cover`.
- Evidence: `downtify/web/routes/monitor.py:450-477`.

#### API-13-05 — `POST /api/monitor/playlists`

- **Body:** `{url, interval_minutes (default 60), release_types, new_only}`.
- **Behaviour:** creates a watch from a URL; artist watches require at least one
  release kind.
- **Response shape:** `to_dict()` of the created watch.
- **Status:** `200`; `409` `This artist is already being watched` / `This playlist
  is already being monitored`; `400` `Choose at least one kind of release: album,
  single or ep`.
- Evidence: `downtify/web/routes/monitor.py:480-575`.

#### API-13-06 — `PATCH /api/monitor/playlists/{playlist_id}`

- **Body:** `{url, interval_minutes, enabled, musicbrainz_kinds, release_types,
  new_only}`.
- **Response shape:** the updated watch `to_dict()`.
- **Status:** `200`; `404` `Monitored playlist not found`; `400` `This watch
  follows an artist; paste an artist URL` / `This watch follows a playlist; paste a
  playlist URL` / `"{name}" is already being watched` / `Release kinds only apply
  to artist watches` / `Release filters only apply to artist watches` /
  `musicbrainz_kinds is a list of: ...`.
- Evidence: `downtify/web/routes/monitor.py:578-656`.

#### API-13-07 — `PATCH /api/monitor/playlists`

- **Body:** `{ids: [...], interval_minutes, enabled}` — bulk update.
- **Limits:** at most `MONITOR_BULK_LIMIT` (5000) watches.
- **Response shape:** `{updated, missing}`.
- **Status:** `200`; `400` `ids is a non-empty list of watch ids` / `At most 5000
  watches at once` / `interval_minutes is a positive number of minutes` / `Nothing
  to change: send interval_minutes or enabled`.
- Evidence: `downtify/web/routes/monitor.py:659-721,656`.

#### API-13-08 — `DELETE /api/monitor/playlists/{playlist_id}`

- **Response shape:** `{deleted: true, id}`.
- **Status:** `200`; `404` (watch not found).
- Evidence: `downtify/web/routes/monitor.py:724-776`.

#### API-13-09 — `GET /api/monitor/playlists/{playlist_id}/releases`

- **Behaviour:** lists a watched artist's releases with their state, plus
  inventory/missing/checking info.
- **Response shape:** `{watch, kinds, kinds_default, available_kinds, musicbrainz,
  releases, counts, inventory, missing, checking}`.
- **Status:** `200`; `404`; `400` `Only an artist watch has releases`.
- Evidence: `downtify/web/routes/monitor.py:823-834,789`;
  `downtify/monitor/artist_catalogue.py:690,713,729,738`.

#### API-13-10 — `GET /api/monitor/playlists/{playlist_id}/releases/tracks`

- **Params:** `album_id` (repeatable).
- **Response shape:** `{album_id, tracks: [{position, name, artists, duration,
  file}]}`.
- **Status:** `200`; `404`.
- Evidence: `downtify/web/routes/monitor.py:837-868`.

#### API-13-11 — `POST /api/monitor/playlists/{playlist_id}/releases/inventory`

- **Behaviour:** starts an inventory pass over the release list.
- **Response shape:** `{inventory: {running, done, total, checked, failed,
  started_at, finished_at}}`.
- **Status:** `200`; `404`.
- Evidence: `downtify/web/routes/monitor.py:871-919`.

#### API-13-12 — `POST /api/monitor/playlists/{playlist_id}/releases/download-missing`

- **Behaviour:** queues the missing releases/tracks for download.
- **Response shape:** `{started, missing}`.
- **Status:** `200`; `500` `Downloader not ready`; `409` `This artist is being
  checked right now`.
- Evidence: `downtify/web/routes/monitor.py:922-963`.

#### API-13-13 — `PATCH /api/monitor/playlists/{playlist_id}/releases`

- **Body:** `{album_ids: [...], choice: 'on'|'off'|''}`.
- **Response shape:** the refreshed releases list.
- **Status:** `200`; `400` `Send album_ids and a choice: 'on', 'off' or ''`; `404`
  `The watch lists no such release`.
- Evidence: `downtify/web/routes/monitor.py:966-1004`;
  `downtify/monitor/artist_catalogue.py:55`.

#### API-13-14 — `POST /api/monitor/playlists/{playlist_id}/check`

- **Behaviour:** triggers an immediate check of the watch.
- **Response shape:** `{status: 'check_started'|'companion_queued', id}`.
- **Status:** `200`; `404`; `500`.
- Evidence: `downtify/web/routes/monitor.py:1007-1131`.

#### API-13-15 — `DELETE /api/monitor/playlists/{playlist_id}/failures`

- **Behaviour:** clears recorded failures for the watch.
- **Response shape:** `{removed}`.
- **Status:** `200`; `404`.
- Evidence: `downtify/web/routes/monitor.py:1305-1322`.

#### API-13-16 — `GET /api/monitor/playlists/{playlist_id}/tracks`

- **Response shape:** `{watch, tracks, missing, failures}`.
- **Status:** `200`; `404`.
- Evidence: `downtify/web/routes/monitor.py:1325-1402`.

#### API-13-17 — `GET /api/monitor/stats`

- **Params:** `days`.
- **Response shape:** `watch_stats(...)`; shape
  `unknown, see downtify/monitor/watch_stats.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/monitor.py:1134-1166`.

#### API-13-18 — `GET /api/monitor/progress`

- **Response shape:** `{watches, totals: {artist, playlist}}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/monitor.py:1169-1220`.

#### API-13-19 — `GET /api/monitor/provenance`

- **Params:** `file` (default `''`).
- **Response shape:** `{file, origin, watches, others}`.
- **Status:** `200`; `400` `A file is required`.
- Evidence: `downtify/web/routes/monitor.py:1223-1302`.

#### API-13-20 — `GET /api/monitor/reconcile`

- **Response shape:** the reconcile status; shape
  `unknown, see downtify/monitor/reconcile_log.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/monitor.py:1405-1411`.

#### API-13-21 — `POST /api/monitor/reconcile/forget`

- **Response shape:** `{...status, forgotten}`.
- **Status:** `200`; `503` `Monitor not ready`.
- Evidence: `downtify/web/routes/monitor.py:1414-1427`.

#### API-13-22 — `POST /api/monitor/reconcile/clear`

- **Response shape:** the cleared reconcile status; shape
  `unknown, see downtify/monitor/reconcile_log.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/monitor.py:1430-1435`.

#### API-13-23 — `POST /api/monitor/wanted/check-all`

- **Behaviour:** starts a job that checks every wanted release.
- **Status:** `200`; `409` a busy job (`{'code': 'wanted_busy'}`).
- Evidence: `downtify/web/routes/wanted.py:320-324,271`.

#### API-13-24 — `POST /api/monitor/wanted/download-all`

- **Behaviour:** starts a job that downloads every missing wanted track.
- **Status:** `200`; `409` `{'code': 'wanted_busy'}`; `500` `Downloader not ready`.
- Evidence: `downtify/web/routes/wanted.py:327-332,271`.

#### API-13-25 — `POST /api/monitor/wanted/stop`

- **Behaviour:** stops the running wanted job.
- **Status:** `200`; `404` `{'code': 'no_job'}`.
- Evidence: `downtify/web/routes/wanted.py:335-347`.

#### API-13-26 — `GET /api/monitor/wanted/job`

- **Response shape:** `{job}` — the public job fields are `id, kind, running,
  stopping, done, total, current, failed, skipped, stopped, started_at,
  finished_at` (private fields `cancel`, `user_id`, `watch_ids` are not exposed).
- **Status:** `200`.
- Evidence: `downtify/web/routes/wanted.py:350-356`.

#### API-13-27 — `GET /api/monitor/wanted`

- **Response shape:** the wanted view plus the current `job`:
  `{artists: [{watch, releases, upcoming, missing, unchecked, checking}],
  totals: {tracks, releases, artists, unchecked, unchecked_releases, upcoming}}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/wanted.py:359-369,73`.

### Per-operation detail — API-14 (Discover)

#### API-14-01 — `GET /api/discover/chart`

- **Params:** `limit` (int, ≥1, ≤50, default 25).
- **Response shape:** the chart; shape `unknown, see downtify/discovery/discover.py`.
- **Status:** `200`; `502` on a provider `ValueError`.
- Evidence: `downtify/web/routes/discover.py:80-116`.

#### API-14-02 — `POST /api/discover`

- **Body:** `{library: [{name, tracks, liked}]}`.
- **Behaviour:** computes recommendations from the caller's library digest.
- **Response shape:** the recommendation result (see
  `downtify/discovery/discover.py:972`).
- **Status:** `200`; `400` `library is required`.
- Evidence: `downtify/web/routes/discover.py:119-143`.

#### API-14-03 — `POST /api/discover/collections`

- **Body:** the API-14-02 body plus `albums: [{artist, title}]` and `playlist_ids`.
- **Response shape:** the collections result (see
  `downtify/discovery/discover.py:1057`).
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/discover.py:146-179`.

#### API-14-04 — `POST /api/discover/collections/deezer`

- **Body:** the API-14-02 body plus `playlist_names`.
- **Response shape:** Deezer collections (see
  `downtify/discovery/discover.py:1267`).
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/discover.py:182-210`.

#### API-14-05 — `POST /api/discover/collections/spotify`

- **Body:** the API-14-02 body plus `shown`.
- **Behaviour:** in library-only mode returns `{source: 'library', albums: [],
  more_albums: [], playlists: [], partial: false}` without calling Spotify.
- **Response shape:** Spotify collections (see
  `downtify/discovery/discover.py:1439`), or the library-only stub.
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/discover.py:213-248`.

#### API-14-06 — `POST /api/discover/listens`

- **Body:** `{artist, track_id, played_at, play_id, title, album, genre, duration,
  file}`.
- **Behaviour:** records a listen that feeds recommendations (half-life 45 days).
- **Response shape:** `unknown, see downtify/discovery/discover.py`.
- **Status:** `200`; `400` `artist is required`.
- Evidence: `downtify/web/routes/discover.py:251-291`;
  `downtify/discovery/discover.py:84`.

#### API-14-07 — `DELETE /api/discover/listens`

- **Behaviour:** clears recorded listens.
- **Response shape:** `{cleared}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/discover.py:294-306`.

#### API-14-08 — `GET /api/discover/blocked`

- **Response shape:** the blocked-names list.
- **Status:** `200`.
- Evidence: `downtify/web/routes/discover.py:309-317`.

#### API-14-09 — `POST /api/discover/blocked`

- **Body:** `{name}`.
- **Status:** `200`; `400` `name is required`.
- Evidence: `downtify/web/routes/discover.py:320-333`.

#### API-14-10 — `DELETE /api/discover/blocked`

- **Params:** `name`.
- **Response shape:** `{name, removed}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/discover.py:336-347`.

### Per-operation detail — API-15 (Artists)

#### API-15-01 — `GET /api/artists/search`

- **Params:** `query` (default `''`).
- **Behaviour:** in library-only mode searches the local catalogue (`limit` 10);
  otherwise searches the providers (`limit` 10).
- **Response shape:** provider/artist search results; shape
  `unknown, see downtify/web/routes/artists.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:132-138`.

#### API-15-02 — `GET /api/artists/top_songs`

- **Params:** `channel_id`.
- **Response shape:** top songs for a provider channel; shape
  `unknown, see downtify/web/routes/artists.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:141-145`.

#### API-15-03 — `GET /api/artists/top_albums`

- **Params:** `channel_id`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:148-152`.

#### API-15-04 — `GET /api/artists/info`

- **Params:** `channel_id`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:155-157`.

#### API-15-05 — `GET /api/artists/similar`

- **Params:** `channel_id`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:160-183`.

#### API-15-06 — `GET /api/artists/art`

- **Params:** `name`.
- **Response shape:** `{photo_url, banner_url, photo_version, banner_version}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:186-202`.

#### API-15-07 — `GET /api/artists/photo-proxy`

- **Params:** `name`, `url` (base64url-encoded source URL, default `''`).
- **Behaviour:** proxies/fetches an artist photo, using the local cache when
  available. Saved local photos are returned as a `FileResponse` with a `no-cache`
  header.
- **Response shape:** image bytes with `Cache-Control: public,
  max-age={BROWSER_CACHE_SECONDS}` and an `ETag` (quoted sha1).
- **Status:** `200`; `400` on a bad `url` (`ValueError`); `404` (cached miss, with
  `public, max-age={BROWSER_CACHE_SECONDS}`); `503` (`no-store`) when the photo is
  unavailable.
- Evidence: `downtify/web/routes/artists.py:205-270`.

#### API-15-08 — `POST /api/artists/art/bulk`

- **Body:** `{names: [...]}`.
- **Response shape:** `{<name>: {photo_url, banner_url, photo_version,
  banner_version}}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:273-290`.

#### API-15-09 — `GET /api/artists/art/search`

- **Params:** `name`.
- **Response shape:** a list of `{source, name, image_url}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:293-310`.

#### API-15-10 — `GET /api/artists/art/spotify_candidate`

- **Params:** `file`, `kind` (default `photo`), `name`.
- **Response shape:** `{source: 'spotify', name, image_url}` or `{}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:313-372`.

#### API-15-11 — `POST /api/artists/art/from_url`

- **Body:** `{name, kind, image_url, source}`.
- **Response shape:** `{url}`.
- **Status:** `200`; `400` `Invalid request`.
- Evidence: `downtify/web/routes/artists.py:375-398`.

#### API-15-12 — `POST /api/artists/art/upload`

- **Params:** `name`, `kind`, `source` (default `''`). **Body:** raw image bytes.
- **Response shape:** `{url}`.
- **Status:** `200`; `400` `Invalid kind`; `413` `File is too large`.
- Evidence: `downtify/web/routes/artists.py:401-424`.

#### API-15-13 — `DELETE /api/artists/art`

- **Params:** `name`, `kind`.
- **Response shape:** `{removed}`.
- **Status:** `200`; `400` `Invalid kind`.
- Evidence: `downtify/web/routes/artists.py:427-436`.

#### API-15-14 — `GET /api/artists/profile`

- **Params:** `name`.
- **Response shape:** the artist profile; shape
  `unknown, see downtify/web/routes/artists.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/artists.py:439-443`.

#### API-15-15 — `GET /api/artists/top_songs/spotify`

- **Params:** `name`.
- **Response shape:** the saved Spotify artist's top songs plus `stale`.
- **Status:** `200`; `400` `Invalid request`; `404` `No Spotify artist saved for
  this artist`; `502`.
- Evidence: `downtify/web/routes/artists.py:446-489`.

#### API-15-16 — `GET /api/artists/top_songs/url`

- **Params:** `url`.
- **Behaviour:** resolves top songs from a Spotify/YouTube Music/Deezer artist URL
  (YouTube limited to `YOUTUBE_TOP_SONGS_LIMIT` = 50).
- **Response shape:** `{source, artist_id, name, cover_url, songs}`.
- **Status:** `200`; `400` `A Spotify, YouTube Music or Deezer artist URL is
  required`; `404` (a `ValueError`); `502`.
- Evidence: `downtify/web/routes/artists.py:681-721,605`.

#### API-15-17 — `POST /api/artists/profile/ensure`

- **Body:** `{name, lang (default 'en'), track_files}`.
- **Behaviour:** ensures a profile exists; may register the `artist_art_sharpen`
  job.
- **Status:** `200`; `400`; `409` library-only (`library_only.DETAIL`) or
  `{'code': 'artist_pictures_off'}`.
- Evidence: `downtify/web/routes/artists.py:492-515,711`.

#### API-15-18 — `POST /api/artists/profile/bio`

- **Body:** `{name, lang, source (default 'auto')}`.
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/artists.py:518-535`.

#### API-15-19 — `POST /api/artists/profile/bio/preview`

- **Body:** `{name, lang, source}`.
- **Response shape:** `{bio}`.
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/artists.py:538-561`.

#### API-15-20 — `DELETE /api/artists/profile/bio`

- **Params:** `name`.
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/artists.py:564-570`.

#### API-15-21 — `PUT /api/artists/profile/bio`

- **Body:** `{name, bio}`.
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/artists.py:573-583`.

#### API-15-22 — `PUT /api/artists/profile/social`

- **Body:** `{name, social}`.
- **Status:** `200`; `400`.
- Evidence: `downtify/web/routes/artists.py:586-681`.

---

## Compatibility & deviations

- **Library-only guard on all three families.** Every route MUST be refused in
  library-only mode; discover additionally goes through `require_discover()`.
  Evidence: `downtify/web/routes/monitor.py:134`;
  `downtify/web/routes/discover.py:77`; `downtify/web/routes/artists.py:129`.
- **Watch kinds/sources.** A watch MUST carry a kind (`playlist`/`artist`/`podcast`)
  and a source; `to_dict()` MUST drop the private `baseline_pending`. Evidence:
  `downtify/monitor/core.py:300-317,560`.
- **Per-release choice.** Release control MUST accept only `''`, `on`, `off`.
  Evidence: `downtify/monitor/artist_catalogue.py:55`.
- **Recommendation decay.** The discover store MUST weight listens with a 45-day
  half-life. Evidence: `downtify/discovery/discover.py:84`.
- **Wanted job.** The public job fields are exactly `id, kind, running, stopping,
  done, total, current, failed, skipped, stopped, started_at, finished_at`;
  `cancel`, `user_id`, `watch_ids` MUST stay private. Evidence:
  `downtify/web/routes/wanted.py:271,350`.
- **Caching.** Cover responses MUST carry `private, max-age=3600`; cached artist
  photos MUST carry `public, max-age={BROWSER_CACHE_SECONDS}` with an `ETag`.
  Evidence: `downtify/web/routes/monitor.py:450`;
  `downtify/web/routes/artists.py:205`.

## Open questions

- `Q-1` — Artist top_songs/top_albums/info/similar/search response shapes
  (API-15-01..05, 14) are not enumerated: `unknown, see downtify/web/routes/artists.py`.
- `Q-2` — The suggestion, stats, progress and reconcile response shapes
  (API-13-01..02, 17, 18, 20) are summarised from their builders only: `unknown,
  see downtify/monitor/core.py`, `downtify/monitor/watch_stats.py`,
  `downtify/monitor/reconcile_log.py`.
- `Q-3` — The discover recommendation/collections/chart/listens response shapes
  (API-14-01..06) are not captured: `unknown, see downtify/discovery/discover.py`.
- `Q-4` — The exact `PROVIDER` error bodies (e.g. the discover `502` and the
  artists `502`) are not restated: `unknown, see downtify/web/routes/discover.py`,
  `downtify/web/routes/artists.py`.
- `Q-5` — The `lang`/`source` accepted values for the bio endpoints (API-15-18..21)
  are not enumerated: `unknown, see downtify/web/routes/artists.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/monitor.py` | 134, 371-447, 450-776, 789-834, 837-1131, 1134-1435 |
| `downtify/web/routes/wanted.py` | 49-52, 73, 271, 320-369 |
| `downtify/web/routes/discover.py` | 77, 80-347 |
| `downtify/web/routes/artists.py` | 129, 132-721 |
| `downtify/monitor/core.py` | 300-317, 347-348, 520, 560 |
| `downtify/monitor/artist_catalogue.py` | 55, 690, 713, 729, 738 |
| `downtify/discovery/discover.py` | 84, 259, 972, 1057, 1267, 1439 |
| `downtify/monitor/watch_stats.py` | — |
| `downtify/monitor/reconcile_log.py` | — |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
