# Settings & integrations API

**Purpose.** This document specifies, in rebuildable behaviour terms, the group of
admin/operator HTTP surfaces that do not belong to playback itself: the server
**Settings** API (read/update settings, browse folders, manage the YouTube
cookies file, run connectivity tests), **storage quotas**, **ListenBrainz**
scrobbling and discovery, **low-bitrate** replacement, **YouTube-upgrade**
(replacing lossy YouTube downloads), **Navidrome star-ratings sync**, **AcoustID**
audio fingerprinting, **backups**, cover **upgrade**, **diagnostics export**,
**notifications**, the **Maintenance** coordinator, the **Spotify companion**
browser bridge, **Aurral** hand-over jobs, the bundled **yt-dlp** manager, and the
**Subwave radio**. Each family is a small set of routes `>= /api/...`; several
test or control exactly one external service.

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence. This document is
behaviour, not code; no request/response type is invented, and every schema not
derivable from the sources is written `unknown, see <file>`.

All paths in each operation are relative to that route module's prefix or given in
full, as noted per operation. Where a route module declares no prefix, the full
path is written out.

## Scope

- **In scope:** every route registered by `downtify/web/routes/settings.py`,
  `acoustid.py`, `navidrome_ratings.py`, `notifications.py`, `backups.py`,
  `diagnostics.py`, `covers.py`, `ytdlp.py`, `aurral.py`,
  `downtify/radio_routes.py`, `spotify_companion.py`, `maintenance.py`,
  `low_bitrate.py`, `youtube_upgrade.py`, `storage_quota.py`, `listenbrainz.py`.
- **Out of scope:** Doctor and Doctor-AI (documented in
  `12-doctor-and-ai.md`), the mobile `/api/v1` API
  (`13-mobile-api.md`), the Trash and Download-policy families
  (`14-trash-and-download-policy.md`), and central auth/middleware
  (`api-contracts.md`).
- **Compatibility target:** the web app's own `/api/...` routes. These are the
  routes the bundled web UI calls; they are addressed by path, not by mobile track
  id.

---

## Half 1 — Capability layer

The families let an operator:

1. **Configure the server** — read settings, list filesystem directories under the
   downloads root, replace the YouTube cookies file, clear what slskd could not
   match, and test Deemix/slskd/Navidrome/outbound-proxy reachability before or
   after saving credentials.
2. **Cap storage** — set a default per-user byte quota and per-user overrides,
   read a user's own usage, and forget a user's downloader accounting without
   deleting anything.
3. **Scrobble and discover** — connect a per-user ListenBrainz token, toggle
   Navidrome sending, and manage "discovery watches" that turn ListenBrainz
   recommendation playlists into monitored playlists.
4. **Replace weak audio** — find library files below a bitrate threshold, ask
   Soulseek (slskd) for better copies, and swap them in; find YouTube-sourced
   lossy files and upgrade them; and (for each) keep a "kept apart" / recheck
   memory so the operator's decisions are not asked again.
5. **Sync ratings** — copy Deezer star-ratings into Navidrome, on demand or on a
   schedule.
6. **Fingerprint** — set the AcoustID API key and test the fingerprint pipeline.
7. **Back up and restore** — snapshot settings, watches and the song library into
   gzip archives, list/restore/download them, and set a schedule.
8. **Upgrade covers** — check playlist/album cover quality and schedule
   replacements, driven by the Maintenance line.
9. **Diagnose** — export a plain-text diagnostic report.
10. **Notify** — configure notification channels/keyword tasks and test one
    channel.
11. **Coordinate heavy jobs** — the Maintenance page that runs one library job at a
    time, shows what runs/waits, lets a run be moved or removed and the whole line
    paused, and offers Focus mode.
12. **Bridge the browser** — hand a signed-in Spotify web session a companion
    extension, poll it for a "read" decision, and report the result.
13. **Hand over to Aurral** — search tracks/albums and hand a chosen download to
    the Aurral app as a job whose files can be fetched.
14. **Manage yt-dlp** — read/refresh the bundled yt-dlp status, repair it, switch
    version source, and restart.
15. **Play Subwave radio** — configure and drive the Subwave radio (settings,
    wake, now-playing, cover, audio stream).

---

## Half 2 — Technology record

**Framework.** Every family is part of the same **FastAPI** (ASGI/Starlette)
application built by `build_app()`. Each module declares an
`APIRouter(prefix=..., dependencies=[...])` or a bare `APIRouter()` and is included
from the ordered router tuple. Responses are JSON unless stated (gzip archives,
`text/plain`, images, audio). Evidence:
`downtify/web/routes/settings.py:89`; `downtify/web/routes/storage_quota.py:33`;
`downtify/web/routes/listenbrainz.py:50`; `downtify/radio_routes.py:24`.

**Guards.** Three guards recur:

- `deps.library_only_guard` — refuses external operations in library-only mode.
  Used router-wide by `settings.py` (`settings.py:89`) and per-route by
  `low_bitrate`, `youtube_upgrade`, `albums` (`:70`, `:53`).
- `admin_user` — from `downtify/web/admin_access.py`; admin-only. Used router-wide
  by `acoustid.py:28`, `navidrome_ratings.py:44`, `notifications.py:48`,
  `ytdlp.py:34`, `covers.py:35`, `maintenance.py:62`, `diagnostics.py:26`.
- No guard (paths are open at the router level and rely on the auth middleware
  rule table) — `storage_quota.py`, `listenbrainz.py`, `backups.py`, `aurral.py`,
  `spotify_companion.py`, `radio_routes.py`.

The ranked scopes are `public < client < user < admin`; access is `held >= needed`
(`downtify/auth/core.py`). Unless a route-level `admin_user`/`library_only_guard`
says otherwise, a route is reachable per the middleware rule table.

**Async jobs.** Several operations are long-running and answer `202 Accepted`
with a job dict or a `{waiting, position, run_id}` shape; the client then polls the
family's `GET` (e.g. `GET /api/doctor`, `GET /api/library/low-bitrate`, the
maintenance view) or a job-status route. Evidence:
`downtify/web/routes/low_bitrate.py:362,545`;
`downtify/web/routes/youtube_upgrade.py:176,300`.

**Secrets layout.** Credentials are kept outside `settings.json`: the AcoustID key
in `.acoustid_key` (`acoustid.py:30`), cookies in a cookie store file, notification
settings in `notifications.json`, ListenBrainz state in `listenbrainz.json`,
Subwave credentials in an environment variable, and the DeeMix ARL under
`DOWNTIFY_DEEMIX_ARL_FILE`. Evidence: `downtify/web/routes/acoustid.py:30`;
`downtify/radio_routes.py` (settings file `subwave-radio-settings.json`).

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-16-01 | `GET /api/slskd/misses` | library-only | no |
| API-16-02 | `DELETE /api/slskd/misses` | library-only | no |
| API-16-03 | `GET /api/cookies` | library-only | no |
| API-16-04 | `POST /api/cookies` | library-only | no |
| API-16-05 | `POST /api/cookies/check` | library-only | no |
| API-16-06 | `DELETE /api/cookies` | library-only | no |
| API-16-07 | `GET /api/settings` | library-only | no |
| API-16-08 | `GET /api/fs/dirs` | library-only | no |
| API-16-09 | `POST /api/settings/update` | library-only | no |
| API-16-10 | `POST /api/deemix/test` | library-only | no |
| API-16-11 | `POST /api/slskd/test` | library-only | no |
| API-16-12 | `POST /api/navidrome/test` | library-only | no |
| API-16-13 | `POST /api/proxy/test` | library-only | no |
| API-18-01 | `GET /api/me/storage` | user | no |
| API-18-02 | `GET /api/users/storage` | admin | no |
| API-18-03 | `PUT /api/users/storage/default` | admin | no |
| API-18-04 | `PUT /api/users/{user_id}/storage` | admin | no |
| API-18-05 | `POST /api/users/{user_id}/storage/reset` | admin | no |
| API-19-01 | `GET /api/me/listenbrainz` | user | no |
| API-19-02 | `PUT /api/me/listenbrainz/token` | user | no |
| API-19-03 | `PATCH /api/me/listenbrainz` | user | no |
| API-19-04 | `GET /api/me/listenbrainz/discovery` | user | no |
| API-19-05 | `PATCH /api/me/listenbrainz/discovery/{watch_id}` | user | no |
| API-24-01 | `GET /api/library/low-bitrate` | admin | no |
| API-24-02 | `POST /api/library/low-bitrate/search` | admin | yes (202) |
| API-24-03 | `POST /api/library/low-bitrate/replace` | admin | yes (202) |
| API-24-04 | `POST /api/library/low-bitrate/forget` | admin | no |
| API-25-01 | `GET /api/library/youtube-upgrade` | admin | no |
| API-25-02 | `GET /api/library/youtube-upgrade/files` | admin | no |
| API-25-03 | `POST /api/library/youtube-upgrade/start` | admin | yes (202) |
| API-25-04 | `POST /api/library/youtube-upgrade/stop` | admin | no |
| API-25-05 | `POST /api/library/youtube-upgrade/retry` | admin | no |
| API-25-06 | `PUT /api/library/youtube-upgrade/nightly` | admin | no |
| API-25-07 | `GET /api/library/youtube-upgrade/recheck` | admin | no |
| API-25-08 | `POST /api/library/youtube-upgrade/recheck` | admin | yes (202) |
| API-26-01 | `GET /api/navidrome/ratings` | admin | no |
| API-26-02 | `POST /api/navidrome/ratings/run` | admin | yes (202) |
| API-26-03 | `POST /api/navidrome/ratings/cancel` | admin | no |
| API-27-01 | `GET /api/acoustid` | admin | no |
| API-27-02 | `PUT /api/acoustid/key` | admin | no |
| API-27-03 | `POST /api/acoustid/test` | admin | no |
| API-29-01 | `GET /api/backups` | (rule table) | no |
| API-29-02 | `POST /api/backups` | (rule table) | no |
| API-29-03 | `PUT /api/backups/schedule` | (rule table) | no |
| API-29-04 | `POST /api/backups/restore` | (rule table) | no |
| API-29-05 | `GET /api/backups/{name}` | (rule table) | no |
| API-29-06 | `POST /api/backups/{name}/restore` | (rule table) | no |
| API-33-01 | `GET /api/covers/check` | admin | no |
| API-33-02 | `POST /api/covers/check` | admin | yes (202) |
| API-33-03 | `POST /api/covers/check/stop` | admin | no |
| API-34-01 | `GET /api/diagnostics/export` | admin | no |
| API-35-01 | `GET /api/notifications` | admin | no |
| API-35-02 | `PUT /api/notifications` | admin | no |
| API-35-03 | `POST /api/notifications/test/{channel}` | admin | no |
| API-36-01 | `GET /api/maintenance` | admin | no |
| API-36-02 | `POST /api/maintenance/start/{kind}` | admin | yes (202) |
| API-36-03 | `DELETE /api/maintenance/runs/{run_id}` | admin | no |
| API-36-04 | `POST /api/maintenance/runs/{run_id}/move` | admin | no |
| API-36-05 | `POST /api/maintenance/pause` | admin | no |
| API-36-06 | `POST /api/maintenance/focus` | admin | no |
| API-37-01 | `GET /api/companion` | (rule table) | no |
| API-37-02 | `PUT /api/companion` | (rule table) | no |
| API-37-03 | `POST /api/companion/account` | (rule table) | no |
| API-37-04 | `POST /api/companion/extension` | (rule table) | no |
| API-37-05 | `POST /api/companion/agent` | (rule table) | no |
| API-37-06 | `GET /api/companion/agent/{token}/extension.zip` | public (own token) | no |
| API-37-07 | `GET /api/companion/agent/{token}/status` | public (own token) | no |
| API-37-08 | `GET /api/companion/watches` | (rule table) | no |
| API-37-09 | `POST /api/companion/poll` | (rule table) | no |
| API-37-10 | `POST /api/companion/result` | (rule table) | no |
| API-38-01 | `GET /api/aurral` | (rule table) | no |
| API-38-02 | `GET /api/aurral/search/tracks` | (rule table) | no |
| API-38-03 | `GET /api/aurral/search/albums` | (rule table) | no |
| API-38-04 | `POST /api/aurral/jobs` | user | no |
| API-38-05 | `GET /api/aurral/jobs/{job_id}` | (rule table) | no |
| API-38-06 | `GET /api/aurral/jobs/{job_id}/files/{index}` | (rule table) | no |
| API-38-07 | `DELETE /api/aurral/jobs/{job_id}` | (rule table) | no |
| API-38-08 | `POST /api/aurral/key` | user | no |
| API-39-01 | `GET /api/ytdlp` | admin | no |
| API-39-02 | `PUT /api/ytdlp` | admin | no |
| API-39-03 | `POST /api/ytdlp/check` | admin | no |
| API-39-04 | `POST /api/ytdlp/repair` | admin | yes (busy) |
| API-39-05 | `POST /api/ytdlp/use` | admin | no |
| API-39-06 | `POST /api/ytdlp/restart` | admin | no |
| API-40-01 | `GET /api/v1/radio/settings` | (rule table) | no |
| API-40-02 | `POST /api/v1/radio/settings` | (rule table) | no |
| API-40-03 | `POST /api/v1/radio/settings/check` | (rule table) | no |
| API-40-04 | `GET /api/v1/radio` | (rule table) | no |
| API-40-05 | `POST /api/v1/radio/wake` | (rule table) | no |
| API-40-06 | `GET /api/v1/radio/cover/{track_id}` | (rule table) | no |
| API-40-07 | `GET /api/v1/radio/stream` | (rule table) | no |

"Needs" reflects the route-level guard observed in the source; `(rule table)` means
the router declares no guard and access is decided by the auth middleware rules.

### Per-operation detail

#### API-16 — Settings & integration tests (`settings.py`)

Router-level guard `library_only_guard` (`settings.py:89`). Group id **API-16**
(from `api-contracts.md`); operations `API-16-01..13`.

- **API-16-01 `GET /api/slskd/misses`** — the stored summary of downloads slskd
  could not match. Admin-only by a handler check (`403` for non-admin). Response:
  `store.summary()`, or the empty shape `{total: 0, since, reasons, fallbacks,
  recent}` when no store. Evidence: `settings.py:92-110`.
- **API-16-02 `DELETE /api/slskd/misses`** — forget the misses. Response
  `{removed}`. Evidence: `settings.py:111-127`.
- **API-16-03 `GET /api/cookies`** — the YouTube cookies status. `503` with
  `"Cookie storage is not ready yet"` when the store is absent, else
  `store.status()` (fields e.g. set/size/locked — exact fields
  `unknown, see downtify/.../cookie store`). Evidence: `settings.py:129-138`.
- **API-16-04 `POST /api/cookies`** — replace the cookies file. Body: the raw
  request body (the file contents). `409` when the store is locked
  (`DOWNTIFY_COOKIES_FILE` set), `413` when over `MAX_COOKIES_BYTES`, `400`
  `InvalidCookiesFile`, `500` on `OSError`. Response `{**store.status(),
  'warnings': warnings}`; a cookie-refresh task is spawned. Evidence:
  `settings.py:139-176`.
- **API-16-05 `POST /api/cookies/check`** — revalidate the cookies (runs
  `cookie_refresh.refresh_cookies`). Response `store.status()`. Evidence:
  `settings.py:177-186`.
- **API-16-06 `DELETE /api/cookies`** — remove the cookies. `409` when locked,
  `500` on `OSError`. Response `{**store.status(), 'deleted': deleted}`. Evidence:
  `settings.py:187-207`.
- **API-16-07 `GET /api/settings`** — the current settings object. Query
  `client_id`. Response `state.settings`. Evidence: `settings.py:208-212`.
- **API-16-08 `GET /api/fs/dirs`** — list subdirectories of a path. Query `path`.
  Response `{dirs}`. Evidence: `settings.py:213-232`.
- **API-16-09 `POST /api/settings/update`** — validate and save settings. Query
  `client_id`. Body: the settings object. Validation refusals (all `400` unless
  noted): `memory_budget_gb`; `slskd.ladder`; the deemix block; navidrome block;
  `library_only` (`409` when external operations are running or an upgrade is
  busy); `external_library` must be `<= 20` folders (`400`); `avoid_formats`. On
  success logs `settings_changed` and broadcasts `music_policy_changed`. Response:
  `state.settings`. Evidence: `settings.py:233-575`.
- **API-16-10 `POST /api/deemix/test`** — test DeeMix. Body: a deemix settings
  object, or empty to test the saved one. Response `check_deemix(cfg)`. Evidence:
  `settings.py:576-583`.
- **API-16-11 `POST /api/slskd/test`** — test slskd. Response
  `{ok, server, checks: [{id, status, code, detail}]}`. Evidence: `settings.py:584-601`.
- **API-16-12 `POST /api/navidrome/test`** — same response shape as API-16-11.
  Evidence: `settings.py:602-618`.
- **API-16-13 `POST /api/proxy/test`** — test the outbound proxy. No body. Response
  `check_outbound_proxy`. Evidence: `settings.py:619-...`.

#### API-18 — Storage quotas (`storage_quota.py`)

Bare `APIRouter()` (`storage_quota.py:33`); operations `API-18-01..05`. When the
quota service or sign-in is not ready, routes answer `503` (`"Quotas are not
ready"` / `"Sign-in is not ready"`).

- **API-18-01 `GET /api/me/storage`** — the caller's own usage. `401` when no user.
  Response `quota.storage_status(user_id, is_admin=...)`:
  `{used, limit, remaining, unlimited, exceeded, source, own}`. Evidence:
  `storage_quota.py:71-103`.
- **API-18-02 `GET /api/users/storage`** — every user's usage. Response
  `{default, users: [{id, username, role, used, limit, remaining, unlimited,
  exceeded, source, own}]}`; `default` is `null` when none is set. Evidence:
  `storage_quota.py:104-112`.
- **API-18-03 `PUT /api/users/storage/default`** — set the default quota. Body
  `{quota_bytes}`; `null` or `-1` means no limit. `400` on `QuotaError`. Response
  the "everyone" view (`_everyone()`). Evidence: `storage_quota.py:113-141`.
- **API-18-04 `PUT /api/users/{user_id}/storage`** — set a user's quota. `404` when
  the user is unknown; `400` on `QuotaError`; `-1` unlimited, `null` default.
  Response that user's status. Evidence: `storage_quota.py:142-185`.
- **API-18-05 `POST /api/users/{user_id}/storage/reset`** — forget the user's
  downloader accounting (deletes nothing). `404` when unknown. Response the user's
  status. Evidence: `storage_quota.py:186-...`.

#### API-19 — ListenBrainz (`listenbrainz.py`)

Bare `APIRouter()` (`listenbrainz.py:50`). `_store_and_user` answers `401` `"Sign
in required"` / `503` `"ListenBrainz is not ready yet"`. Operations
`API-19-01..05`.

- **API-19-01 `GET /api/me/listenbrainz`** — status. Response `store.status(user_id)`:
  `{enabled, navidrome_sends, token_set, token_hint, server, default_server,
  user_name, refused, sending, sent, last_sent, last_error, pending}`. Evidence:
  `listenbrainz.py:67-72`.
- **API-19-02 `PUT /api/me/listenbrainz/token`** — set/verify the token. `400`
  `"token must be text"`; `400` server must start `http(s)://`; `400` `"That does
  not look like a user token"`; `400` `"ListenBrainz refused the token"`
  (`InvalidToken`); `502` `ListenBrainzError`. An empty token removes it and clears
  waiting plays. Response the status. Evidence: `listenbrainz.py:73-112`.
- **API-19-03 `PATCH /api/me/listenbrainz`** — toggle a boolean field. `400`
  `"{name} must be true or false"`. Response the status. Evidence:
  `listenbrainz.py:113-132`.
- **API-19-04 `GET /api/me/listenbrainz/discovery`**
  — discovery watches. Response `{user_name, playlists: [{kind, name, url, watch}],
  interval_minutes (720), trash_on, admin, navidrome_on, last_run}`. Constant
  `DISCOVERY_INTERVAL_MINUTES = 720`. Evidence: `listenbrainz.py:133,191-196`.
- **API-19-05 `PATCH /api/me/listenbrainz/discovery/{watch_id}`** — edit a watch.
  `503` `"Not ready yet"`; `404` `"No such discovery watch"`; `400` mode is one of
  `keep|unless_kept|unless_played`; `400` weeks `1-52`. Response the discovery
  view. Evidence: `listenbrainz.py:197-...`.

#### API-24 — Low-bitrate replacement (`low_bitrate.py`)

Router-level guard `admin_user` (`low_bitrate.py:70-72`). Constants `MAX_FILES =
50`, `SEARCH_PARALLEL = 2`, `SEARCH_TTL_SECONDS = 6*3600`. Models: `Files{files:
list[str] (1..MAX_FILES), include_lossless: bool = false}`,
`Choice{file (1..4096), candidate (1..64)}`, `Choices{items: (1..MAX_FILES)}`.
Operations `API-24-01..04`.

- **API-24-01 `GET /api/library/low-bitrate`** — Query `threshold` (default
  `lb.DEFAULT_THRESHOLD_KBPS`). Response `{threshold, tracks, total, size,
  finished, slskd, trash}`. Evidence: `low_bitrate.py:288-...`.
- **API-24-02 `POST /api/library/low-bitrate/search`** — `202`; `409`
  `slskd_off`; otherwise the maintenance gate may answer `202` `{waiting, position,
  run_id}`. Response `{queued}`. Evidence: `low_bitrate.py:362-...`.
- **API-24-03 `POST /api/library/low-bitrate/replace`** — `202`; `503`
  `not_ready`; `409` `trash_off`; plus per-item refusals. Response
  `{started: [{file, job_id}], refused: [{file, code, detail}]}`. Evidence:
  `low_bitrate.py:545-...`.
- **API-24-04 `POST /api/library/low-bitrate/forget`** — forget decisions. Response
  `{forgotten}`. Evidence: `low_bitrate.py:928-...`.

Job kinds `low_bitrate_find`, `low_bitrate_replace` (the latter `after=
('low_bitrate_find',)`, `section='low-bitrate'`). Evidence: `low_bitrate.py:70-80`.

#### API-25 — YouTube upgrade (`youtube_upgrade.py`)

Router-level guard `admin_user` (`youtube_upgrade.py:53-55`). `RECHECK_WHICH =
('all', 'before', 'different')`. Models: `Retry{reasons?: <=50}`, `Nightly{on:
bool}`, `Recheck{which <=20, before?: <=64}`. Operations `API-25-01..08`.

- **API-25-01 `GET /api/library/youtube-upgrade`** — Response `{counts, reasons,
  no_copy: {total, different, unknown}, settings, running, recheck, current,
  waiting_for_downloads, nightly, slskd, trash, analysing: {done, total},
  analysis_off, last_stop}`. Evidence: `youtube_upgrade.py:122-145`.
- **API-25-02 `GET /api/library/youtube-upgrade/files`** — Query `status`, `limit`
  (`1-1000`, default `200`), `reason`. `400` `bad_status`. Response `{status,
  files}`. Evidence: `youtube_upgrade.py:146-175`.
- **API-25-03 `POST /api/library/youtube-upgrade/start`** — `409`
  `slskd_off`/`trash_off`/`library_only`; `202` when waiting. Response `{started,
  ...status}`. Evidence: `youtube_upgrade.py:176-200`.
- **API-25-04 `POST /api/library/youtube-upgrade/stop`** — Response the status.
  Evidence: `youtube_upgrade.py:201-219`.
- **API-25-05 `POST /api/library/youtube-upgrade/retry`** — Response `{marked}`.
  Evidence: `youtube_upgrade.py:220-227`.
- **API-25-06 `PUT /api/library/youtube-upgrade/nightly`** — Body `{on}`. Response
  the status. Evidence: `youtube_upgrade.py:228-282`.
- **API-25-07 `GET /api/library/youtube-upgrade/recheck`** — `400` `bad_which` /
  `bad_date`. Response `{count}`. Evidence: `youtube_upgrade.py:283-299`.
- **API-25-08 `POST /api/library/youtube-upgrade/recheck`** — `400` `bad_which` /
  `bad_date`; `409` `recheck_running` / `nothing_to_recheck`; `202` when waiting.
  Response `{started, ...status}`. Evidence: `youtube_upgrade.py:300-...`.

Job kinds `youtube_upgrade`, `youtube_recheck` (`unique`, `merge=_newest`,
`section='youtube-upgrade'`); `_refuse_busy` answers `409` `youtube_upgrade_busy`.
Evidence: `youtube_upgrade.py:53-120`.

#### API-26 — Navidrome ratings (`navidrome_ratings.py`)

Router-level guard `admin_user` (`navidrome_ratings.py:44-46`). Model `RunRequest`
`{preview: bool = false, skip_rated?: bool, skip_starred?: bool, grading?: str}`.
Constant `SAVE_EVERY = 25`. Operations `API-26-01..03`.

- **API-26-01 `GET /api/navidrome/ratings`** — Response `{job, last, next_run_at}`.
  Evidence: `navidrome_ratings.py:329-361`.
- **API-26-02 `POST /api/navidrome/ratings/run`** — runs through the maintenance
  gate `run('ratings', options={'preview','options','trigger':'manual'})`; `409`
  `ratings_busy`; `400` `navidrome_not_configured`; `409` in library-only mode.
  Evidence: `navidrome_ratings.py:362-384`.
- **API-26-03 `POST /api/navidrome/ratings/cancel`** — Response the public job
  (`_public_job()`, dropping `cancel` and `albums_done`). Evidence:
  `navidrome_ratings.py:385-...`.

Job: `jobs.register(JobSpec('ratings', 'Star ratings', 'Maintenance', 'ratings',
'Star ratings', section='ratings', build=_build_ratings, merge=lambda waiting,
new: dict(new)))`. A schedule loop checks hourly (`interval: float = 3600`).
Evidence: `navidrome_ratings.py:160,316`.

#### API-27 — AcoustID (`acoustid.py`)

Router-level guard `admin_user`; prefix `/api/acoustid` (`acoustid.py:28`). Key
file `KEY_FILE = '.acoustid_key'`. Model `KeyRequest{key: str = ''}`. Operations
`API-27-01..03`.

- **API-27-01 `GET ''` (`GET /api/acoustid`)** — Response `{enabled, key_set,
  key_hint, fingerprinter, ready}` where `fingerprinter` is `fpcalc`, `ffmpeg`, or
  `''`. Evidence: `acoustid.py:56-60`.
- **API-27-02 `PUT /key`** — `400` `"That does not look like an API key"`; `500`
  `"Could not save the key"`. Response the status. Evidence: `acoustid.py:61-77`.
- **API-27-03 `POST /test`** — Response `{ok, detail}`, plus `reason:
  'invalid_key'` on `acoustid.InvalidKey`; `{ok: false, detail: 'No API key is
  saved'}` when none. Evidence: `acoustid.py:78-...`.

#### API-29 — Backups (`backups.py`)

Bare router prefix `/api/backups` (`backups.py:41`). `SCHEDULE_CHECK_SECONDS =
600`. Backups live in a `backups` folder beside `settings.json`; when there is no
data folder, routes answer `503` `"No data folder"`. Query flags `settings`,
`watches`, `songs` (default on; `_flag` treats `0/false/''` as off). Operations
`API-29-01..06`.

- **API-29-01 `GET ''`** — Response `{interval_hours, intervals, keep, running,
  folder, last_error, backups}`. Evidence: `backups.py:312-326`.
- **API-29-02 `POST ''`** — make a backup now. `409` `"A backup is running"`; `500`
  `"Backup failed"`. Response the new backup info dict. Evidence:
  `backups.py:327-340`.
- **API-29-03 `PUT /schedule`** — body `{interval_hours}`; `400` `"Unknown
  interval"`. Response the status. Evidence: `backups.py:341-358`.
- **API-29-04 `POST /restore`** — restore from an uploaded file. Body: the raw
  upload. `400` `"No backup file sent"`; `413` over `backup.MAX_UPLOAD_BYTES`;
  `400` `BackupError`; `503` `"Downloader not ready"` / `"Monitor not ready"`.
  Response `{created_at, settings, watches_added, watches_present, songs_checked,
  songs_missing, songs_queued}`. Evidence: `backups.py:359-372`.
- **API-29-05 `GET /{name}`** — download a backup. `404` `"No such backup"`.
  Response a `FileResponse` of type `application/gzip`. Evidence:
  `backups.py:373-382`.
- **API-29-06 `POST /{name}/restore`** — restore a named backup. `404`; `400`
  `BackupError`. Evidence: `backups.py:383-...`.

#### API-33 — Covers (`covers.py`)

Router-level guard `admin_user`; prefix `/api/covers` (`covers.py:35`). Operations
`API-33-01..03`.

- **API-33-01 `GET /check`** — Response `cover_upgrade.check.status()`. Evidence:
  `covers.py:169-173`.
- **API-33-02 `POST /check`** — body `{look_only: bool}` (default `true`);
  `refuse_if_running` gives `409` `"A cover check is already running"`; the starter
  can give `409` (`ValueError`). Runs through the maintenance gate
  `run('cover_upgrade', starter(look_only), options={'look_only': look_only},
  on_loop=False)`; the answer may be `202`. Evidence: `covers.py:174-188`.
- **API-33-03 `POST /check/stop`** — Response the status. Evidence:
  `covers.py:189-...`.

Job: `jobs.register(JobSpec('cover_upgrade', 'Upgrade playlist and album covers',
'Maintenance', 'covers', 'Covers', section='doctor', build=_build_cover_upgrade,
on_loop=False))`. Evidence: `covers.py:35-...`.

#### API-34 — Diagnostics (`diagnostics.py`)

Router-level guard `admin_user`; prefix `/api/diagnostics`
(`diagnostics.py:26-28`). Operation `API-34-01`.

- **API-34-01 `GET /export`** — a plain-text diagnostic report. Response a
  `PlainTextResponse` with `Content-Disposition: attachment;
  filename="<diagnostics.filename(now)>"` and `Cache-Control: no-store`. Evidence:
  `diagnostics.py:88-...`.

#### API-35 — Notifications (`notifications.py`)

Router-level guard `admin_user`; prefix `/api/notifications`
(`notifications.py:48`). Models: `SaveRequest{settings: dict, clear: list[str] =
[]}`, `TestRequest{channel: dict = {}}`. Operations `API-35-01..03`.

- **API-35-01 `GET ''`** — Response `_view()`: `{settings, errors, bot, tasks,
  phases, events, progress_choices}`. Evidence: `notifications.py:1024-1028`.
- **API-35-02 `PUT ''`** — body `SaveRequest`. `500` `{code: 'save_failed'}`.
  Response the view. Evidence: `notifications.py:1029-1043`.
- **API-35-03 `POST /test/{channel}`** — body `TestRequest`. `404` `{code:
  'unknown_channel'}`; `400` `{code: 'send_failed'}`. Response `{ok: true}`.
  Evidence: `notifications.py:1044-...`.

The module wires eight task sources (`doctor, ratings, wanted, upgrade, loudness,
low_bitrate, youtube_upgrade, covers`) and a `MAINTENANCE_SOURCES` map that adds
`low_bitrate_replace, replace_audio, artist_art`; it also implements Discord bot
commands. Evidence: `notifications.py:690,771,1003-1044`.

#### API-36 — Maintenance (`maintenance.py`)

Router-level guard `admin_user`; prefix `/api/maintenance`
(`maintenance.py:62-65`). Constants `FILE_NAME = 'maintenance.json'`, `LOOP_SECONDS
= 3`, `SONG_COUNT_SECONDS = 600`, `SECTION_COUNT_SECONDS = 5.0`, and `STARTABLE_NOW
= ('doctor_health','doctor_broken','doctor_formats','loudness','ratings',
'artist_art_sharpen','cover_upgrade')`. Operations `API-36-01..06`. A `_require()`
helper answers `503` `"Starting up"`.

- **API-36-01 `GET ''`** — Response `_view()`: `{checked_at, memory, recommendation,
  usage, paused, held, focus, running, waiting, interrupted, history, startable,
  sections}` (plus `sections['ai-helper']`). Evidence: `maintenance.py:550-558`.
- **API-36-02 `POST /start/{kind}`** — `404` `"Unknown job"`; doctor refusals
  (`409`/`400`); loudness, ratings, artist_art (`409` `already_running`), and covers
  refusals. Response `gate.run(kind, options={})` (a job dict, or `202`).
  Evidence: `maintenance.py:559-583`.
- **API-36-03 `DELETE /runs/{run_id}`** — `404` `"No such run"`. Response
  `{removed}`. Evidence: `maintenance.py:584-599`.
- **API-36-04 `POST /runs/{run_id}/move`** — body `{position}`; `404` `"No such
  waiting run"`. Response `{moved}`. Evidence: `maintenance.py:600-607`.
- **API-36-05 `POST /pause`** — body `{paused}`. Response `{paused}`. Evidence:
  `maintenance.py:608-622`.
- **API-36-06 `POST /focus`** — body `{on}`; `500` `"Could not save Focus mode"`.
  Response the focus view. Evidence: `maintenance.py:623-...`.

#### API-37 — Spotify companion (`spotify_companion.py`)

Bare router prefix `/api/companion` (`spotify_companion.py:51`). Constants
`EXTENSION_DIR`, `TICK_SECONDS = 60`, `MAX_ITEMS = 2000`. Operations
`API-37-01..10`. The `/agent/{token}/...` routes are addressed only by the agent's
own token.

- **API-37-01 `GET ''`** — Response `{config, ...summary}`. Evidence:
  `spotify_companion.py:152-164`.
- **API-37-02 `PUT ''`** — body the companion config; response the status. Evidence:
  `spotify_companion.py:165-171`.
- **API-37-03 `POST /account`** — reconnect the account; response the status.
  Evidence: `spotify_companion.py:172-219`.
- **API-37-04 `POST /extension`** — `401` `"Sign in required"`. Response a ZIP
  (`application/zip`, `Content-Disposition: attachment;
  filename="downtify-companion.zip"`, `Cache-Control: no-store`). Evidence:
  `spotify_companion.py:220-248`.
- **API-37-05 `POST /agent`** — body `{address}`; response `{instructions,
  expires_at}`. Evidence: `spotify_companion.py:249-285`.
- **API-37-06 `GET /agent/{token}/extension.zip`** — `404` `"This setup link has
  expired…"` / `"No such account"`. Response a ZIP as API-37-04. Evidence:
  `spotify_companion.py:286-313`.
- **API-37-07 `GET /agent/{token}/status`** — `404`. Response `{status, message,
  last_check_in, extension_version, personal_mixes, read_today}`. Evidence:
  `spotify_companion.py:314-337`.
- **API-37-08 `GET /watches`** — Response `{enabled, status, watches}`. Evidence:
  `spotify_companion.py:338-368`.
- **API-37-09 `POST /poll`** — body the poll request; response `{...decision,
  enabled}`. Evidence: `spotify_companion.py:369-384`.
- **API-37-10 `POST /result`** — `409` `"That read is not the one asked for"`.
  Response `{ok, songs}`. Evidence: `spotify_companion.py:385-...`.

#### API-38 — Aurral (`aurral.py`)

Bare router prefix `/api/aurral` (`aurral.py:42`). `_require_on` answers `409`
`OFF_DETAIL` when the integration is off; `_require_downloads` answers `409`
(library-only) or `503` `"Downloader not ready"`. Operations `API-38-01..08`. Jobs
reset at boot.

- **API-38-01 `GET ''`** — Response `{enabled, version, library_only, format,
  bitrate}`. Evidence: `aurral.py:101-113`.
- **API-38-02 `GET /search/tracks`** — query `artist`, `title`, `album`. Response a
  list. Evidence: `aurral.py:114-145`.
- **API-38-03 `GET /search/albums`** — query `artist`, `title`. Response a list.
  Evidence: `aurral.py:146-191`.
- **API-38-04 `POST /jobs`** — body `{song}` or `{album_url}`; `400` `"A song is
  needed"`; `400` `"Only YouTube Music album links work here"`; `404` `"Album not
  found or has no tracks"`. Response `job.to_dict()`. Evidence:
  `aurral.py:192-229`.
- **API-38-05 `GET /jobs/{job_id}`** — `404` `"No such hand-over job"`. Response
  `to_dict()`. Evidence: `aurral.py:230-235`.
- **API-38-06 `GET /jobs/{job_id}/files/{index}`** — `409` `"Not finished yet"`;
  `404` `"No such file"`. Response a `FileResponse` of type
  `application/octet-stream`. Evidence: `aurral.py:236-250`.
- **API-38-07 `DELETE /jobs/{job_id}`** — Response `{id, dropped: true}`. Evidence:
  `aurral.py:251-257`.
- **API-38-08 `POST /key`** — `401` `"Sign in required"`. Response `{token,
  device}`. Evidence: `aurral.py:258-...`.

#### API-39 — yt-dlp (`ytdlp.py`)

Router-level guard `admin_user`; prefix `/api/ytdlp` (`ytdlp.py:34`). Models:
`Switches{enabled?: bool, auto_restart?: bool}`, `UseRequest{version:
Literal['previous','image','clients']}`. Operations `API-39-01..06`.

- **API-39-01 `GET ''`** — `503` `"Not ready yet"`. Response the status plus
  `youtube` and `can_restart`. Evidence: `ytdlp.py:64-68`.
- **API-39-02 `PUT ''`** — body `Switches`; response the status. Evidence:
  `ytdlp.py:69-79`.
- **API-39-03 `POST /check`** — response the status. Evidence: `ytdlp.py:80-86`.
- **API-39-04 `POST /repair`** — response `{..., 'busy': true}`. Evidence:
  `ytdlp.py:87-96`.
- **API-39-05 `POST /use`** — body `UseRequest`; `409` `UpdateError`. Response the
  status. Evidence: `ytdlp.py:97-106`.
- **API-39-06 `POST /restart`** — `409` `"Downtify cannot restart itself here"`.
  Response `{restarting: true}`. Evidence: `ytdlp.py:107-...`.

#### API-40 — Radio (`radio_routes.py`)

Router prefix `/api/v1/radio` (`radio_routes.py:24`). Constants `TRACK_ID =
re.compile(r'[A-Za-z0-9_-]{1,100}')`, `PROFILES = {'short': (4, False), 'steady':
(10, True), 'long': (16, True)}`, `NO_CACHE = {'Cache-Control': 'private,
no-store', 'X-Accel-Buffering': 'no'}`. The station URL comes from
`DOWNTIFY_SUBWAVE_URL`, credentials from `DOWNTIFY_SUBWAVE_CREDENTIALS`, settings
from `subwave-radio-settings.json`. Model `RadioChange{enabled?, transition?}`.
`_require_admin` answers `403` `"Radio requires an administrator"` when the
principal kind is not session/device/bearer; a write additionally needs header
`X-Downtify-Radio: 1`, else `403` `"Radio request rejected"`. Operations
`API-40-01..07`.

- **API-40-01 `GET /settings`** — Response `{endpoint, enabled, transition,
  pending}`. Evidence: `radio_routes.py:150-155`.
- **API-40-02 `POST /settings`** — `403`; `409` `"Set DOWNTIFY_SUBWAVE_URL first"`.
  Response the settings view. Evidence: `radio_routes.py:156-169`.
- **API-40-03 `POST /settings/check`** — `403`; `503`. Response `{state:
  'connected'}`. Evidence: `radio_routes.py:170-242`.
- **API-40-04 `GET ''`** — Response `{online, title, artist, theme, cover_id,
  track_id, track_started_at, transition_wait_ms}`. Evidence:
  `radio_routes.py:243-267`.
- **API-40-05 `POST /wake`** — `403`; `404` `"Radio unavailable"`. Response
  `{state: 'on'}`. Evidence: `radio_routes.py:268-276`.
- **API-40-06 `GET /cover/{track_id}`** — `404` `"Cover unavailable"`. Response an
  image (`image/jpeg` | `image/png` | `image/webp` | `image/avif`). Evidence:
  `radio_routes.py:277-298`.
- **API-40-07 `GET /stream`** — `503` `"Radio stream unavailable"`. Response a
  `StreamingResponse` of type `audio/mpeg`. Evidence: `radio_routes.py:299-...`.

---

## Compatibility & deviations

- **Guards.** `settings.py` applies `library_only_guard` to the whole router, so
  even read routes can be refused in library-only mode; the operations tests
  (`/api/*/test`) live under the same guard. Evidence: `settings.py:89`.
- **Secrets outside settings.** The rebuilt system MUST keep the AcoustID key in
  `.acoustid_key` and the cookies in their own store, not in `settings.json`.
  Evidence: `acoustid.py:30`.
- **Async.** Long operations (`low-bitrate search/replace`, `youtube-upgrade
  start/recheck`, `covers check`, `maintenance start`) MAY answer `202` and MUST be
  pollable from the family's `GET`. Evidence: `low_bitrate.py:362,545`;
  `youtube_upgrade.py:176,300`; `covers.py:174`.
- **Radio write guard.** Radio writes MUST require both an admin principal and the
  `X-Downtify-Radio: 1` header. Evidence: `radio_routes.py` (guard)
  `:24-149`.
- **Backup format.** Backups are gzip (`application/gzip`) and restored via upload
  or by name. Evidence: `backups.py:373`.
- **Guard naming.** `low_bitrate`, `youtube_upgrade`, `covers`, `maintenance`,
  `notifications`, `ytdlp`, `acoustid`, `navidrome_ratings`, `diagnostics` are
  admin-only (router-level `admin_user`); this is a stable obligation of the
  rebuilt system, not an incidental choice.

## Open questions

- `Q-1` — The exact field set of the YouTube cookie store status (`GET /api/cookies`)
  is not enumerated: `unknown, see downtify/web/routes/settings.py` and the cookie
  store module.
- `Q-2` — The `check_deemix`, `check_outbound_proxy` and slskd/Navidrome test
  implementations are referenced but not reproduced: `unknown, see
  downtify/web/routes/settings.py:576-628`.
- `Q-3` — The discovery-watch object shape returned by ListenBrainz is taken from
  the route's response construction; deeper fields: `unknown, see
  downtify/web/routes/listenbrainz.py`.
- `Q-4` — The companion config/summary shape (`GET /api/companion`) and the poll
  request/decision bodies are not fully enumerated: `unknown, see
  downtify/web/routes/spotify_companion.py`.
- `Q-5` — The Aurral search result and `job.to_dict()` shapes are delegated to the
  Aurral module: `unknown, see downtify/web/routes/aurral.py`.
- `Q-6` — The `_view()` "sections" object of the Maintenance page is large and not
  reproduced field-by-field: `unknown, see downtify/web/routes/maintenance.py:550-558`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/settings.py` | 89-232, 233-575, 576-628 |
| `downtify/web/routes/acoustid.py` | 28-30, 33, 56-78 |
| `downtify/web/routes/navidrome_ratings.py` | 44-46, 56, 160, 316, 329-385 |
| `downtify/web/routes/storage_quota.py` | 33, 71-... |
| `downtify/web/routes/notifications.py` | 48, 690, 771, 1003-1044 |
| `downtify/web/routes/backups.py` | 41, 44, 165, 312-383 |
| `downtify/web/routes/ytdlp.py` | 34-107 |
| `downtify/web/routes/aurral.py` | 42-44, 101-258 |
| `downtify/web/routes/maintenance.py` | 62-71, 98, 215, 550-623 |
| `downtify/web/routes/low_bitrate.py` | 70-80, 191-201, 288-928 |
| `downtify/web/routes/youtube_upgrade.py` | 53-120, 122-300 |
| `downtify/radio_routes.py` | 24-149, 150-299 |
| `downtify/web/routes/spotify_companion.py` | 51-61, 152-385 |
| `downtify/web/routes/covers.py` | 35, 169-189 |
| `downtify/web/routes/listenbrainz.py` | 50, 67-197 |
| `downtify/web/routes/diagnostics.py` | 26-28, 88 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
