# Authorization — Route Authorization Table

> **Purpose.** This document is the rebuild's authoritative list of which scope a
> route *needs*. It gives the classification algorithm, the exact ordered rule set
> (`(methods, path-regex) → scope`), the "every registered route must appear"
> guarantee, and the first-match-wins/shadowing caveats a rebuild must preserve so
> that adding a route cannot accidentally open it. Companion:
> `02-roles-and-scope-model.md` (what the scopes mean),
> `01-identities-and-credentials.md` (who holds each scope).

Stable ids here: `SEC-AUTH-02` plus sub-ids `SEC-AUTH-02a/b/c`. All `SEC-AUTH-*`
ids are registered in `../authorization-model.md`.

## Scope

In scope: the ordered `RULES` table, the `PROTECTED_PREFIXES` gate, the `classify` /
`rule_for` algorithm, and the enforcement points (HTTP, static mounts, WebSocket).
Out of scope: scope semantics (see 02) and credentials (see 01).

## SEC-AUTH-02 — Default-deny route table

There is one ordered table of rules `(methods, path-regex, needed-scope)`.
Classification scans it top-to-bottom and the **first match wins**. Anything not
matched needs the **`admin`** scope, so a newly added route cannot be left open by
accident. Paths *outside* `PROTECTED_PREFIXES` are the web app's own files (the
sign-in page must load) and are `public`. Evidence:
`downtify/auth/core.py:997-1001,1235-1255`.

### SEC-AUTH-02a — `classify` algorithm and `PROTECTED_PREFIXES`

`classify(method, path)`:
1. If `path` does not start with any of `PROTECTED_PREFIXES`, return `PUBLIC`.
2. Otherwise scan `RULES` in order; the first rule whose method set contains the
   method (or is `*`) and whose regex `search`es the path wins.
3. If nothing matches, return `ADMIN` (default-deny).

`PROTECTED_PREFIXES` = `/api/`, `/downloads/`, `/media/`, `/tracks`, `/list`,
`/playlists`, `/lyrics`, `/cover`, `/playlist-cover`, `/delete`, `/docs`, `/redoc`,
`/openapi.json`, `/rest/`. Evidence: `downtify/auth/core.py:1217-1244`.

**Obligation (MUST):** an unmatched protected path MUST deny (admin), never open.
Evidence: `downtify/auth/core.py:1244`; `SEC-09` in `../security-requirements.md`.

### SEC-AUTH-02b — First-match-wins and deliberate carve-outs

Rules are order-dependent. Client/`user` rules that would otherwise be shadowed by a
broader `admin` catch-all are placed **before** it on purpose. The documented
carve-outs:
- `ALL /api/library/playlist` → `USER` (line 1038) precedes the `admin`
  `/api/library/playlist` (line 1114): a user's own playlist write is a user action.
- Monitor read subsets (`/api/monitor/stats|progress|provenance`, playlist
  tracks/releases/cover, artist-suggestions, wanted) are `USER` (lines 1063-1079)
  before the `admin` `/api/monitor/` write rule (line 1206).
- `/api/auth/ws-ticket` (`CLIENT`, line 1026) and `/api/auth/subsonic` (`USER`,
  line 1023) sit before the `admin` `/api/auth/` catch-all (line 1084).
- `/api/auth/(devices|pairing)` are `USER` (line 1031) before the `admin`
  `/api/auth/` catch-all.
- `/api/library/(albums|artists)` and `/api/library/albums/complete` are `CLIENT`
  (lines 1103-1106) before the `admin` `/api/library/...` block (line 1108).
- `/api/v1/`, `/tracks`, etc. are `CLIENT` before the `admin` tail rules.

Evidence: `downtify/auth/core.py:1023-1038,1063-1079,1103-1114,1206`.

**Obligation (MUST):** a rebuild MUST preserve rule order; reordering may silently
promote or demote routes. Evidence: `downtify/auth/core.py:1241-1244`.

### SEC-AUTH-02c — Enforcement points

`AuthMiddleware` applies `classify` to HTTP routes, static mounts **and the
WebSocket** alike. A WebSocket is classified as if it were a `GET`. A `503` is
returned when the auth service is unavailable. A request that sends a **revoked
device token** is answered `401` even on a `public` route, so an app learns it was
unpaired. After a successful scope check, cookie principals (`session`, `open`)
performing an unsafe method (`POST/PUT/PATCH/DELETE`) or a WebSocket must also pass
a same-origin check, else `403`. Evidence:
`downtify/auth/core.py:1400-1491,1455-1457,1467-1479,1483-1490,1528-1552`.

**Obligation (MUST):** the same rule table MUST guard HTTP, static mounts and the
WebSocket; a cookie-authenticated unsafe request MUST be same-origin-checked.
Evidence: `downtify/auth/core.py:37-40,1483-1490`.

## The rule set (ordered; first match wins)

Legend: `READ` = `GET`/`HEAD`; `ALL` = any method; `*` = `ALL`. Scope is the
`needed` scope. This is the full `RULES` list in order; a rebuild MUST treat it as
the rule set (or regenerate it — see "How to regenerate"). Evidence for every row:
`downtify/auth/core.py:1001-1213`.

| # | Methods | Path regex | Scope |
| --- | --- | --- | --- |
| 1 | READ | `^/api/health$` | public |
| 2 | READ | `^/api/version$` | public |
| 3 | READ | `^/api/server/info$` | public |
| 4 | READ | `^/api/auth/status$` | public |
| 5 | READ | `^/api/auth/oidc(/callback)?$` | public |
| 6 | POST | `^/api/auth/login$` | public |
| 7 | POST | `^/api/auth/logout$` | public |
| 8 | POST | `^/api/auth/pair$` | public |
| 9 | POST | `^/api/auth/token$` | public |
| 10 | GET,POST,DELETE | `^/api/doctor/ai/mcp$` | public |
| 11 | GET,POST | `^/rest/[A-Za-z0-9]+(\.view)?$` | public |
| 12 | ALL | `^/api/auth/subsonic$` | user |
| 13 | POST | `^/api/auth/ws-ticket$` | client |
| 14 | READ | `^/api/me$` | client |
| 15 | READ | `^/api/me/storage$` | client |
| 16 | ALL | `^/api/me(/|$)` | user |
| 17 | ALL | `^/api/auth/(devices|pairing)(/|$)` | user |
| 18 | DELETE | `^/(delete|delete/batch)$` | user |
| 19 | ALL | `^/api/library/playlist` | user |
| 20 | ALL | `^/api/library/saved-links$` | user |
| 21 | READ | `^/api/stats(/year)?$` | user |
| 22 | POST,DELETE | `^/api/stats/listens$` | user |
| 23 | POST | `^/api/library/archive` | user |
| 24 | READ | `^/api/library/archive/` | user |
| 25 | POST | `^/api/library/lyrics/offset$` | user |
| 26 | DELETE | `^/api/queue` | user |
| 27 | READ | `^/api/queue/missing$` | user |
| 28 | POST | `^/api/likes/clear$` | user |
| 29 | POST | `^/api/download/csv$` | user |
| 30 | POST | `^/api/playlist/m3u$` | user |
| 31 | POST,DELETE | `^/api/playlists/(incomplete|batches)` | user |
| 32 | DELETE | `^/api/discover/listens$` | user |
| 33 | POST | `^/api/podcasts/subscribe$` | user |
| 34 | PATCH,DELETE | `^/api/podcasts/shows/\d+$` | user |
| 35 | DELETE | `^/api/podcasts/episodes/\d+$` | user |
| 36 | POST,PATCH,DELETE | `^/api/monitor/playlists` | user |
| 37 | READ | `^/api/monitor/(stats|progress|provenance)$` | user |
| 38 | READ | `^/api/monitor/playlists/\d+/(tracks|releases|releases/tracks|cover)$` | user |
| 39 | READ | `^/api/monitor/artist-suggestions(/resolve)?$` | user |
| 40 | READ | `^/api/monitor/wanted(/job)?$` | user |
| 41 | POST | `^/api/monitor/wanted/(check-all|download-all|stop)$` | user |
| 42 | READ | `^/api/monitor/reconcile$` | admin |
| 43 | POST | `^/api/monitor/reconcile/(forget|clear)$` | admin |
| 44 | ALL | `^/api/auth/` | admin |
| 45 | ALL | `^/api/server(/port)?$` | admin |
| 46 | ALL | `^/api/settings` | admin |
| 47 | ALL | `^/api/backups(/.*)?$` | admin |
| 48 | ALL | `^/api/notifications(/.*)?$` | admin |
| 49 | READ | `^/api/fs/dirs$` | admin |
| 50 | ALL | `^/api/cookies(/check)?$` | admin |
| 51 | ALL | `^/api/(slskd|navidrome|deemix)/test$` | admin |
| 52 | ALL | `^/api/acoustid(/key|/test)?$` | admin |
| 53 | ALL | `^/api/ytdlp(/check|/repair|/use|/restart)?$` | admin |
| 54 | ALL | `^/api/slskd/misses$` | admin |
| 55 | ALL | `^/api/proxy/test$` | admin |
| 56 | ALL | `^/api/similar/test$` | admin |
| 57 | READ | `^/api/library/summary$` | client |
| 58 | READ | `^/api/library/loudness$` | client |
| 59 | ALL | `^/api/library/loudness/` | admin |
| 60 | READ | `^/api/library/(albums|artists)$` | client |
| 61 | READ | `^/api/library/albums/complete$` | client |
| 62 | POST | `^/api/library/lookup$` | client |
| 63 | ALL | `^/api/library/(upgrade|low-bitrate|reconcile|archive|replace|external|visibility|usage|compilation|youtube-upgrade|song-details)` | admin |
| 64 | ALL | `^/api/library/playlist` | admin |
| 65 | ALL | `^/(delete|delete/batch)$` | admin |
| 66 | ALL | `^/(docs|redoc|openapi\.json)` | admin |
| 67 | ALL | `^/api/v1/` | client |
| 68 | ALL | `^/api/ws$` | client |
| 69 | READ | `^/(tracks|list|playlists|lyrics|cover|playlist-cover)$` | client |
| 70 | READ | `^/(downloads|media)/` | client |
| 71 | READ | `^/api/(songs|albums|artists)/search$` | client |
| 72 | READ | `^/api/discover/chart$` | client |
| 73 | READ | `^/api/finder/` | client |
| 74 | READ | `^/api/similar/` | client |
| 75 | READ | `^/api/artists/` | client |
| 76 | POST | `^/api/artists/(art/bulk|profile/ensure)$` | client |
| 77 | READ | `^/api/(song/url|url|url/resolve|preview|stream|buy)$` | client |
| 78 | READ | `^/api/stream/file$` | client |
| 79 | READ | `^/api/music-video(/file|/poster)?$` | client |
| 80 | READ | `^/api/music-videos$` | client |
| 81 | READ | `^/api/music-video/(search|preview|song)$` | client |
| 82 | POST | `^/api/music-video/download$` | client |
| 83 | POST | `^/api/stream/prefetch$` | client |
| 84 | POST | `^/api/download/(url|batch|album)$` | client |
| 85 | READ | `^/api/queue(/state)?$` | client |
| 86 | READ | `^/api/playlists/(batches|incomplete)` | client |
| 87 | READ | `^/api/likes$` | client |
| 88 | PUT | `^/api/likes$` | client |
| 89 | POST | `^/api/discover(/collections(/deezer|/spotify)?|/listens)?$` | client |
| 90 | ALL | `^/api/discover/blocked$` | client |
| 91 | READ | `^/api/podcasts/` | client |
| 92 | POST | `^/api/podcasts/(resolve|episodes/\d+/download)$` | client |
| 93 | PUT | `^/api/podcasts/episodes/\d+/playback$` | client |
| 94 | POST | `^/api/activity/playback$` | client |
| 95 | READ | `^/api/playback/sessions$` | client |
| 96 | POST | `^/api/playback/transfer$` | client |
| 97 | POST | `^/api/playback/command$` | client |
| 98 | GET,HEAD,POST,DELETE | `^/api/playback/sync$` | client |
| 99 | POST | `^/api/playback/sync/(leave|lead|output)$` | client |
| 100 | READ | `^/api/monitor/playlists$` | client |
| 101 | READ | `^/api/check_update$` | client |
| 102 | POST | `^/api/aurral/key$` | admin |
| 103 | READ | `^/api/aurral(/.*)?$` | client |
| 104 | POST | `^/api/aurral/jobs$` | client |
| 105 | DELETE | `^/api/aurral/jobs/[^/]+$` | client |
| 106 | POST | `^/api/companion/(poll|result)$` | client |
| 107 | READ | `^/api/companion/watches$` | client |
| 108 | READ | `^/api/companion/agent/[A-Za-z0-9_-]{20,}/(extension\.zip\|status)$` | public |
| 109 | ALL | `^/api/companion(/.*)?$` | admin |
| 110 | POST,PUT,DELETE | `^/api/artists/(art\|profile)` | admin |
| 111 | POST | `^/api/download/csv$` | admin |
| 112 | POST | `^/api/playlist/m3u$` | admin |
| 113 | POST,DELETE | `^/api/playlists/` | admin |
| 114 | DELETE | `^/api/queue` | admin |
| 115 | POST | `^/api/queue/(pause\|resume)$` | admin |
| 116 | POST | `^/api/likes/clear$` | admin |
| 117 | DELETE | `^/api/discover/listens$` | admin |
| 118 | POST,PATCH,DELETE | `^/api/podcasts/` | admin |
| 119 | POST,PATCH,DELETE | `^/api/monitor/` | admin |
| 120 | ALL | `^/api/(users|activity)(/\|$)` | admin |
| 121 | ALL | `^/api/maintenance(/\|$)` | admin |
| 122 | ALL | `^/api/covers(/\|$)` | admin |
| 123 | ALL | `^/api/diagnostics(/\|$)` | admin |

(The `\|` in the last rows is a literal alternative inside the regex, rendered
escaped for the table; the source regex uses `|`.) Evidence:
`downtify/auth/core.py:1207-1212`.

## The "every registered route must appear" guarantee

A test enumerates **every registered route** across the app and every included
router (API routers, auth, accounts, mobile `/api/v1`, trash, download policy,
wanted, notifications), fills path parameters with a plausible value, and asserts
that any route that classifies to something other than `public` also matches an
explicit `rule_for` rule. If not, the test prints the unlisted routes with the hint
"Add these routes to `downtify.auth.core.RULES` (admin if unsure)". Evidence:
`tests/test_auth.py:706-743`.

**Obligation (MUST):** the rebuilt system MUST include an equivalent check so that a
new route cannot be shipped without a deliberate classification. Evidence:
`tests/test_auth.py:731-743`; `SEC-09` in `../security-requirements.md`.

A companion table-driven test asserts `classify(method, path)` for a broad set of
representative `(method, path, scope)` triples (including
`POST /api/something-new → ADMIN`), and a separate test asserts the scope ranking.
Evidence: `tests/test_auth.py:575-687`.

## How to regenerate

1. Enumerate registered routes (`app.routes` plus each included router's `.routes`,
   including `APIWebSocketRoute` as `GET` and `Mount` as `path + '/x'`).
2. Substitute `{param}` templates with a plausible value.
3. For each `(method, path)`, if it is not `public`, require an explicit rule.
   Evidence: `tests/test_auth.py:706-743`.

## Compatibility and deviations

- `/rest/<method>(.view)?` is `public` at the middleware, deliberately: Subsonic
  apps sign in with Subsonic credentials checked by the route itself and expect
  Subsonic errors (HTTP `200` + failed status). See `05-subsonic-authorization.md`.
  Evidence: `downtify/auth/core.py:1017-1020`.
- `/api/doctor/ai/mcp` is `public` but key-gated by the route (an assistant has no
  account). Evidence: `downtify/auth/core.py:1014-1016`.
- `/api/auth/logout` is `public` (a sign-out must work even with a stale session).
  Evidence: `downtify/auth/core.py:1011`.
- The companion agent setup link (`/api/companion/agent/<token>/(extension.zip|status)`)
  is `public`; its long, day-long ticket *is* the key. Evidence:
  `downtify/auth/core.py:1187-1193`.

## Open questions

- **Q-01** Whether every route family is represented in the sample `test_classify`
  table was not exhaustively cross-checked against the route inventory; the
  guarantee test is the authoritative coverage check. Marked `unknown`.
- **Q-02** `POST /api/finder/search` classifies to `ADMIN` (a `CLIENT` rule is
  `GET`-only), which mirrors the observed tests but its product intent is unclear.
  Evidence: `tests/test_auth.py:626` and `downtify/auth/core.py:1126-1128`. Recorded,
  not resolved.

## Evidence index

- `downtify/auth/core.py:997-1001,1001-1213,1217-1255,1400-1552` — rules,
  prefixes, classification, middleware.
- `tests/test_auth.py:575-743` — classification samples, ranking, coverage test.
- `../security-requirements.md` `SEC-09` — default-deny requirement.
- Classification: observed.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
