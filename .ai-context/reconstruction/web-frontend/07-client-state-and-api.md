# Web Frontend — 07 · Client State and API

## Purpose

This document describes where the Downtify web app keeps its state, how that state is
persisted, and how the client talks to the backend. The rebuild team needs it because the
app has **no** state-management library: authoritative client state lives in module-level
reactive stores under `frontend/src/model/`, pure logic lives in `frontend/src/lib/`, and
every HTTP call and the single WebSocket go through **one** client in `frontend/src/model/api.js`.
Reproducing the same state locations, the same persistence keys and the same request
surface is what makes the rebuilt UI behave identically (resume-on-reload, deep-linkable
state, live progress, device session/coding).

## Scope

**Covers**
- The absence of Pinia/Vuex and the module-level-store architecture.
- The `model/` stores grouped by responsibility, what each owns, and whether it is
  in-memory only, persisted locally, URL-backed, or a cache of server state.
- `localStorage`/persisted preference keys and what each holds.
- The central HTTP client: configuration, session id, the 401/403 interceptors, and the
  second standalone client for Monitor.
- The WebSocket `/api/ws`: lifecycle, reconnect/backoff, the event kinds it carries
  (progress/live updates, presence, playback sync), and the send path.
- Loading / error / retry / cancellation / offline conventions.
- How session and token are stored and attached.
- A map from each backend-facing module to the backend route family it calls.
- The main entry (`main.js`) and build config (`config.js`).

**Does not cover**
- The player's own behaviour and models (see `06-player-and-now-playing.md`); here only
  the player store's *state location* is described.
- The backend routes' payload schemas (see the API contract documents).
- Shared UI primitives and interaction patterns (see `08-interaction-patterns.md`).

## Stable IDs

| ID | Kind | Meaning |
| --- | --- | --- |
| `UIS-700` | Client state | Architecture: module-level reactive stores, no Pinia/Vuex |
| `UIS-701` | Client state | Central HTTP client (`model/api.js`) and build config |
| `UIS-702` | Client state | Session id, sign-in gate and the 401/403 interceptors |
| `UIS-703` | Client state | WebSocket `/api/ws` client |
| `UIS-704` | Client state | Persistence: `localStorage` keys and preference stores |
| `UIS-705` | Client state | URL/query-backed state |
| `UIS-706` | Client state | Server-state caches |
| `UIS-707` | Client state | Auth and account stores |
| `UIS-708` | Client state | Theme store |
| `UIS-709` | Client state | UI store (toasts, confirm dialog, modals, now-playing) |
| `UIS-710` | Client state | i18n / locale store |
| `UIS-711` | Client state | Library store |
| `UIS-712` | Client state | Download queue store |
| `UIS-713` | Client state | Player store (state location only; see `06`) |
| `UIS-714` | Client state | Player preferences store |
| `UIS-715` | Client state | Settings store |
| `UIS-716` | Client state | Discover store |
| `UIS-717` | Client state | Monitor store (standalone client) |
| `UIS-718` | Client state | Likes store |
| `UIS-719` | Client state | Playlists store and share actions |
| `UIS-720` | Client state | Maintenance and Doctor stores |
| `UIS-721` | Client state | Update check and "What's new" |
| `UIS-722` | Client state | Conventions: loading/error/retry/cancel/offline |
| `UIS-723` | Client state | Backend-facing module → route-family map |

## Body

### Architecture: module-level stores (`UIS-700`)

The app uses **Vue 3 with no Pinia or Vuex**. State is held in plain module-level values —
`ref`, `shallowReactive`, `computed` — created once per module and returned through a
`useX()` accessor; because ES modules are singletons, every importer shares the same state.
Components import the store module and destructure the accessor. Server state and UI state
are the same kind of object: a reactive value plus functions that mutate it.
Evidence: frontend/src/model/auth.js:1-77 (observed);
frontend/src/model/theme.js:1-99 (observed);
frontend/src/model/ui.js:1-119 (observed).

`model/` holds state and orchestration; `lib/` holds pure, mostly side-effect-free helpers
(parsing, formatting, math). Several `lib/` modules are unit-tested (files ending
`.test.js`), which is why business rules live there rather than in components.
Evidence: frontend/src/lib/songDetails.test.js (observed);
frontend/src/lib/trash.test.js (observed).

### Central HTTP client and build config (`UIS-701`)

There is exactly **one** shared HTTP client for the whole app, an `axios` instance created
in `frontend/src/model/api.js`. Its `baseURL` is
`${PROTOCOL}//${BACKEND}:${PORT}${BASEURL}`, all four taken from the build-time config in
`frontend/src/config.js`, which itself defaults each value to the current page's
`window.location` (`protocol`/`hostname`/`port`) when no `process.env.*` value is set, and
defaults `BASEURL` to `''`. `WS_PROTOCOL`/`WS_PORT` derive a matching websocket scheme/port.
Evidence: frontend/src/model/api.js:12-14 (observed);
frontend/src/config.js:1-12 (observed).

The client exports a large, flat set of named request functions (one per endpoint) plus a
few value exports (`clientId`, `versionReady`, `onMessage`, `send`, `onOpen`). It exposes
low-level websocket subscription helpers (`ws_onmessage`, `ws_onerror`) that adapt raw
socket events to axios-like shapes for callers written against axios.
Evidence: frontend/src/model/api.js:1748-2071 (observed).

`frontend/src/main.js` mounts the app only after the saved language has loaded
(`localeReady`) and after importing `model/theme` for its side effect of applying the
theme; it installs the router. There is no global store registration step, because there
are no stores to register.
Evidence: frontend/src/main.js:1-11 (observed).

### Session id, sign-in gate and interceptors (`UIS-702`)

A single per-tab **session id** (a UUID v4, `sessionID`) is minted when the API module
loads and is used as the websocket `client_id` and passed to a few endpoints that need it
(`download` rate attribution, `settings`, `suggestDirs`, `getPlaybackSessions`). It is
in-memory only and changes on every page load.
Evidence: frontend/src/model/api.js:16,70-73,349 (observed).

A response interceptor watches for **401** (any URL not under `/api/auth/`) and notifies
listeners registered via `onUnauthorized`; and for **403** whose `data.detail` is exactly
`"This needs an admin"` and whose request was not marked `quiet`. The auth store subscribes
to `onUnauthorized` to flip its `mustSignIn` flag, which the shell uses to swap the whole
UI for the sign-in screen. There is no bearer token in `Authorization` headers: session is
**cookie-based**, so the browser attaches it automatically; the client only reacts to the
server's verdict.
Evidence: frontend/src/model/api.js:18-51 (observed);
frontend/src/model/auth.js:32-34 (observed).

### WebSocket client (`UIS-703`)

A single WebSocket connects at load to
`${WS_PROTOCOL}//${BACKEND}[:PORT]${BASEURL}/api/ws?client_id=${sessionID}`. On open it
resets the retry delay to **1 s**; on close it reconnects after a delay that doubles up to
a **30 s** cap, so a backend restart recovers on its own. Inbound frames are JSON-parsed
(parse errors are dropped) and fanned out to subscribers registered via `onMessage`;
`onOpen` subscribers run on every (re)connection. The send path returns `false` when the
socket is not open rather than throwing.
Evidence: frontend/src/model/api.js:63-124 (observed).

The socket carries the app's live updates: download/queue progress (the Queue and
Library views subscribe and append rows), presence for the devices/sync UI, and playback
sync frames (`playback_sync`, `presence`, `clock_pong`, `sync_state`) consumed by the
sync and hand-off models. Each consumer filters the frames it cares about.
Evidence: frontend/src/model/sync.js (observed); frontend/src/model/handoff.js (observed).

### Persistence — `localStorage` keys and preference stores (`UIS-704`)

Preferences and small bits of identity persist in `localStorage`; server-state caches do
not. Keys are normally prefixed `downtify-`. The observed keys:

| Key | Owner | Holds | Evidence |
| --- | --- | --- | --- |
| `downtify-theme` | theme store | mode: `dark`\|`grey`\|`light`\|`system` | frontend/src/model/theme.js:5,9,31 (observed) |
| `downtify-theme-dark` | theme store | the dark theme the toggle returns to (`dark`\|`grey`) | frontend/src/model/theme.js:8,32-36 (observed) |
| `downtify-locale` | i18n | the chosen language code | frontend/src/i18n/index.js:29,49 (observed) |
| `downtify-device-name` | device name helper | the user's name for this browser (≤ 40 chars) | frontend/src/lib/deviceName.js:5-6 (observed) |
| `downtify-show-lyrics` | player prefs | show lyrics (default true) | frontend/src/model/playerPrefs.js (observed) |
| `downtify-normalize-volume` | player prefs | loudness normalisation on/off (default false) | frontend/src/model/playerPrefs.js (observed) |
| `downtify-normalization-level` | player prefs | `normal`\|`louder`\|`maximum` | frontend/src/model/playerPrefs.js (observed) |
| `downtify-now-playing-up-next` | player prefs | show the Up-next column (default true) | frontend/src/model/playerPrefs.js (observed) |
| `downtify-play-videos` | player prefs | show music videos (default true) | frontend/src/model/playerPrefs.js (observed) |
| `downtify-mini-player-layout` | player prefs | three-part bar split (validated, sums to 1) | frontend/src/model/playerPrefs.js (observed) |
| `downtify-equalizer` | equalizer store | bands, preamp, enabled, preset | frontend/src/model/equalizer.js:1 (observed) |
| `downtify-sync-delay` | sync store | manual per-device delay (ms) | frontend/src/model/sync.js (observed) |
| `downtify-sync-auto` | sync store | auto-sync flag | frontend/src/model/sync.js (observed) |
| `downtify-browser-id` | sync store | stable per-browser id for presence | frontend/src/model/sync.js (observed) |
| `downtify-karaoke-host` | karaoke stage | the host window id | frontend/src/model/karaokeStage.js:1 (observed) |
| `downtify-whats-new-seen` | what's new | last version whose notes were shown | frontend/src/lib/whatsNew.js:6 (observed) |
| `version` | api client | last version this browser loaded | frontend/src/lib/whatsNew.js:9; frontend/src/model/api.js:152-167 (observed) |

The player's queue and current position are also persisted so playback resumes across
reloads (see `06`). Reads are defensive: a stored value not in the allowed set falls back
to the default, and every `localStorage` access is wrapped so a blocked store (private
mode) degrades silently.
Evidence: frontend/src/model/theme.js:14-29 (observed);
frontend/src/i18n/index.js:47-55 (observed);
frontend/src/model/playerPrefs.js (observed).

Shared preference stores use `@vueuse/core`'s `useLocalStorage` (with the object
serializer where a structured value is stored); a cross-tab `storage` event keeps the
equalizer in step between tabs.
Evidence: frontend/src/model/playerPrefs.js (observed);
frontend/src/model/equalizer.js (observed).

### URL/query-backed state (`UIS-705`)

Some state lives in the address bar so it survives a reload and is shareable:
tab selections on tabbed screens (`/queue/:tab`, `/library/:tab`, `/monitor/:tab`,
`/charts/:tab`, `/settings/:section`), the search query (`/search/:query?`), the Now
playing overlay (`?np=1`) and the selected side panel (`?panel=`). The UI store's
`useNowPlaying()` reads `?np=1` from the route and pushes/replaces the query, so the
browser back button closes the overlay.
Evidence: frontend/src/model/ui.js:90-118 (observed);
frontend/src/router/index.js (observed).

### Server-state caches (`UIS-706`)

Several stores keep small, bounded caches of server answers rather than refetching: the
player keeps one resolved track ahead; loudness profiles are cached with a 10-minute TTL
and a bounded size; music-video lookups cache misses for 30 s; lyrics are cached per file;
cover palettes are cached per cover URL. Caches are in-memory only (dropped on reload)
unless noted.
Evidence: frontend/src/model/normalization.js (observed);
frontend/src/model/musicVideo.js (observed); frontend/src/model/lyrics.js (observed);
frontend/src/model/coverPalette.js (observed).

### `model/` stores by responsibility

**Auth and account (`UIS-707`).** The auth store holds the server's auth status
(`signed_in`, `auth_disabled`, the user object), a `mustSignIn` flag and a `loaded` flag;
it derives `isAdmin` and `authDisabled`. `signIn`/`signOut` reload the whole page on
success so every model and the socket start over. The account store mirrors the signed-in
user's preferences (e.g. the lyrics/videos toggles follow the account, not only this
browser).
Evidence: frontend/src/model/auth.js:1-77 (observed); frontend/src/model/account.js (observed).

**Theme (`UIS-708`).** Holds mode + resolved theme, persists to `downtify-theme`/
`downtify-theme-dark`, follows the system `prefers-color-scheme`, and applies
`<html data-theme=…>` plus the `theme-color` meta on change.
Evidence: frontend/src/model/theme.js:1-99 (observed).

**UI (`UIS-709`).** Appl-wide ephemeral UI state: the toast list, the confirm dialog
promise, the stack of open modals (used to suppress global shortcuts and to route Escape),
and a registered global-search focus function. The Now-playing open/close helpers live
here too.
Evidence: frontend/src/model/ui.js:1-119 (observed).

**i18n (`UIS-710`).** Holds the chosen locale (persisted to `downtify-locale`), the
currently shown locale (they differ while a newly chosen language is still fetching), and a
catalog cache; `t()` resolves dotted keys with plural handling and English fallback; only
English ships in the bundle, every other locale is fetched lazily on first use.
Evidence: frontend/src/i18n/index.js:1-169 (observed).

**Library (`UIS-711`).** Owns the browsing state and caches for songs, albums, artists,
playlists and videos (paged lists, filters, sort, view mode), visibility filtering for
users, and metadata editing entry points.
Evidence: frontend/src/model/library.js (observed); frontend/src/model/visibility.js (observed).

**Download queue (`UIS-712`).** Owns the download queue and its status tabs, subscribes to
websocket progress to append/update rows, exposes per-source controls, and tracks
"still missing" and slskd misses; queue pause/resume is a shared control.
Evidence: frontend/src/model/download.js (observed); frontend/src/model/stillMissing.js (observed);
frontend/src/model/queuePause.js (observed); frontend/src/model/globalQueueControls.js (observed).

**Player (`UIS-713`).** The player store owns the shared audio element and its reactive
state (current track, playing, position, rate, volume, queue, sleep timer). Its state
location matters here only in that it is one module-level singleton; its behaviour is in
`06`.
Evidence: frontend/src/model/player.js:1-1168 (observed).

**Player preferences (`UIS-714`).** The persisted player/now-playing preferences listed in
the key table above, exposed as a validated store (invalid stored values fall back).
Evidence: frontend/src/model/playerPrefs.js (observed).

**Settings (`UIS-715`).** Owns the settings draft/form state, the section model, the
connection-test results, and the unsaved-changes save bar; settings sections are filtered
by role and by whether accounts are disabled.
Evidence: frontend/src/model/settings.js (observed);
frontend/src/lib/auth.js:20-26 (observed).

**Discover (`UIS-716`).** Owns the Discover suggestions, the Finder columns, blocked
artists, previews and listen reporting.
Evidence: frontend/src/model/discover.js (observed); frontend/src/model/finder.js (observed).

**Monitor (`UIS-717`).** Owns the watch list, per-watch stats, and the check actions; it
uses its **own** axios instance (see below), not the central one.
Evidence: frontend/src/model/monitor.js:1-6 (observed).

**Likes (`UIS-718`).** Owns the liked-songs set and idempotent like/unlike.
Evidence: frontend/src/model/likes.js (observed); frontend/src/lib/likes.js (observed).

**Playlists and shares (`UIS-719`).** Playlist actions (edit, reorder, rename, cover,
visibility/sharing, follow) and imported-playlist tracking.
Evidence: frontend/src/model/playlistActions.js (observed); frontend/src/model/savedLinks.js (observed).

**Maintenance and Doctor (`UIS-720`).** Owns the maintenance queue board and the Doctor's
per-section job state (broken files, formats, slskd, duplicates, playlists, incomplete
albums, AI helper), including the running/job state fed by websocket progress.
Evidence: frontend/src/model/maintenance.js (observed); frontend/src/model/maintenanceSections.js (observed);
frontend/src/model/doctorEvents.js (observed); frontend/src/model/upgrade.js (observed).

**Update check and "What's new" (`UIS-721`).** The API client fetches the running version
at load and, when it differs from the last one stored under `version`, reloads the page
(a new backend ships a new bundle). The "What's new" store opens the notes dialog once per
new version.
Evidence: frontend/src/model/api.js:152-167 (observed); frontend/src/model/whatsNew.js:1-54 (observed);
frontend/src/lib/whatsNew.js:1-100 (observed).

### Conventions: loading, error, retry, cancellation, offline (`UIS-722`)

- **Loading:** each store sets its own `loading`/`busy` flags and the view renders its
  skeleton or empty state accordingly; there is no global loading store.
  Evidence: frontend/src/model/*.js (observed).
- **Error:** stores catch and surface errors as toasts (via the UI store) or as inline
  state; the interceptor promotes 401/403 to app-level signals rather than throwing raw.
  Evidence: frontend/src/model/api.js:22-39 (observed); frontend/src/model/ui.js:13-18 (observed).
- **Retry:** websocket reconnect uses 1 s → 30 s backoff; specific long operations (e.g.
  trash preview) poll with fixed intervals and a bounded attempt count.
  Evidence: frontend/src/model/api.js:94-98 (observed); frontend/src/model/api.js:472-490 (observed).
- **Cancellation:** race guards on async flows (e.g. streaming resolution checks the
  resolving key before applying); request timeouts are set per call where relevant
  (`getTrackLoudness` 1.5 s, notification test 30 s, backups/upload `timeout: 0`).
  Evidence: frontend/src/model/stream.js:75-85 (observed); frontend/src/model/api.js:611-617 (observed).
- **Quiet requests:** a `quiet: true` flag on the config suppresses the admin-403 toast for
  background/optional calls (sync, playback sessions, maintenance poll).
  Evidence: frontend/src/model/api.js:30-36,952-953,1613 (observed).
- **Offline / stale:** the app does not block on an unreachable server (auth `load()` fails
  silently); version falls back to `0.0.0`; the "What's new" dialog checks whether the
  version is a real release before showing. The connection type gates idle prefetching.
  Evidence: frontend/src/model/auth.js:19-29 (observed);
  frontend/src/model/api.js:163-166 (observed); frontend/src/lib/prefetch.js:5-10 (observed).

### Backend-facing module → route-family map (`UIS-723`)

The client is **not** organised as one thin per-area client in `lib/`; almost all HTTP
calls go through the single central client in `model/api.js`, and `model/*` stores call
those functions. Only three `lib/` modules hold a reference to the central client, and one
`model/` module (Monitor) has its own axios instance. The table below maps each
backend-facing module to the route family it uses.

| Module | Route family / endpoints |
| --- | --- |
| `model/api.js` (central) | Everything: `/api/auth/*`, `/api/me/*`, `/api/users*`, `/api/library/*`, `/list`, `/tracks`, `/playlists`, `/delete*`, `/lyrics`, `/api/songs|albums|artists/*`, `/api/download/*`, `/api/queue*`, `/api/settings*`, `/api/stream*`, `/api/playback/*`, `/api/podcasts/*`, `/api/discover*`, `/api/finder/*`, `/api/stats*`, `/api/doctor/*`, `/api/maintenance*`, `/api/music-video*`, `/api/v1/*` (trash, playlists, radio, download-policy, library), `/api/backups*`, `/api/notifications*`, `/api/ytdlp*`, `/api/acoustid*`, `/api/companion*`, `/api/version`, `/api/ws`. Evidence: frontend/src/model/api.js:169-1746 (observed) |
| `model/monitor.js` | Own axios instance; `/api/monitor/playlists*`, `/api/monitor/artist-suggestions*`, `/api/monitor/stats`, `/api/monitor/watches*`. Evidence: frontend/src/model/monitor.js:4-59 (observed) |
| `lib/trash.js` | Music trash via central client: `/api/v1/library/trash/*`. Evidence: frontend/src/lib/trash.js:4 (observed) |
| `lib/spotifyCompanion.js` | Spotify companion via central client: `/api/companion*`. Evidence: frontend/src/lib/spotifyCompanion.js:4 (observed) |
| `lib/navidromeRatings.js` | Navidrome ratings via central client: `/api/navidrome/ratings*`. Evidence: frontend/src/lib/navidromeRatings.js:3-8 (observed) |

Every other `lib/*` module is a **pure helper** (parsing, formatting, math, labels, pure
planning) and issues no requests itself; the raw socket event adapters live in the central
client. Examples: `lib/format.js`, `lib/lrc.js`, `lib/volume.js`, `lib/wave.js`,
`lib/playhead.js`, `lib/equalizer.js`, `lib/sync.js`, `lib/handoff.js`, `lib/panels.js`,
`lib/menuPlacement.js`, `lib/motion.js`, `lib/input.js`, `lib/prefetch.js`.
Evidence: frontend/src/lib/ (directory listing) (observed);
frontend/src/lib/prefetch.js:1-50 (observed).

## Compatibility & deviations

- The rebuilt UI MUST keep the single-shared-client model and the exact `baseURL`
  derivation (config defaults to the current page origin), or deployment behind a path
  prefix / non-default host:port breaks.
  Evidence: frontend/src/model/api.js:12-14 (observed); frontend/src/config.js:1-12 (observed).
- The rebuilt UI MUST keep cookie-based session handling and the 401/403 semantics: a 401
  on any non-auth URL means "show the sign-in screen"; a 403 with `detail == "This needs an
  admin"` (and not `quiet`) is surfaced to the user. A token-in-header redesign would
  change the server contract.
  Evidence: frontend/src/model/api.js:22-39 (observed).
- The rebuilt UI MUST keep the websocket URL shape (`/api/ws?client_id=…`) and the
  reconnect backoff, and MUST keep accepting the sync/presence/clock frame kinds, because
  multi-device sync depends on them.
  Evidence: frontend/src/model/api.js:63-124 (observed).
- The rebuilt UI SHOULD keep the documented `localStorage` keys verbatim; several are
  cross-tab or cross-version contracts (equalizer `storage` events, `version` reload,
  `whats-new-seen`).
  Evidence: frontend/src/model/equalizer.js (observed); frontend/src/model/api.js:152-167 (observed).
- **Deviation from a per-area-client assumption:** the codebase does **not** have one thin
  API client per backend area under `lib/`. There is one central client (`model/api.js`),
  one standalone Monitor client, and three `lib/` modules that reuse the central client.
  A rebuild MAY organise clients differently as long as the routes, the session handling
  and the key storage match.
  Evidence: frontend/src/model/api.js (observed); frontend/src/model/monitor.js:4-6 (observed).

## Open questions

- **Q-1. Complete `localStorage` inventory.** The table lists the keys found in the modules
  read directly; other modules may read/write additional `localStorage` keys that were not
  exhaustively enumerated. Impact: medium — missing a key breaks persistence parity.
  (unknown; a full audit of all `model/`/`lib/` storage access is not complete.)
- **Q-2. Presence/sync frame schemas.** The exact field shape of `playback_sync`,
  `presence`, `clock_pong` and `sync_state` is defined by the server; the client's handling
  is observed but the schemas belong to the API documents. Impact: medium.
  (documented elsewhere.)
- **Q-3. Request-retry policy.** No general request-level retry/backoff for HTTP was found
  beyond the websocket and the trash-preview poll; whether other views retry is not
  established. Impact: low. (unknown.)
- **Q-4. `localStorage` key prefix rule.** Most keys are `downtify-*`, but `version` is
  not (a legacy key). Whether any other un-prefixed keys exist is not established.
  Impact: low. Evidence: frontend/src/lib/whatsNew.js:9 (observed).
- **Q-5. Service-worker / offline cache.** No service worker was observed, so "offline"
  means "the in-memory caches plus whatever HTTP caches exist"; the presence of any SW is
  unknown. Impact: medium for a PWA-faithful rebuild. (unknown.)

## Evidence index

- frontend/src/config.js:1-12 — build-time config defaults.
- frontend/src/main.js:1-11 — entry, locale-gated mount.
- frontend/src/model/api.js:1-2071 — central HTTP + WS client, endpoints, interceptors,
  version handling.
- frontend/src/model/monitor.js:1-59 — standalone Monitor client.
- frontend/src/model/auth.js:1-77 — auth status, gate, sign-in/out.
- frontend/src/lib/auth.js:1-94 — pure auth/pairing helpers, settings filtering.
- frontend/src/model/account.js, frontend/src/model/settings.js — account/preferences and
  settings stores.
- frontend/src/model/theme.js:1-99 — theme store and persistence.
- frontend/src/model/ui.js:1-119 — toasts, confirm, modals, now-playing.
- frontend/src/i18n/index.js:1-169 — locale registry, loading, `t()`.
- frontend/src/model/playerPrefs.js — persisted player preferences.
- frontend/src/model/equalizer.js, frontend/src/model/normalization.js,
  frontend/src/model/musicVideo.js, frontend/src/model/lyrics.js,
  frontend/src/model/coverPalette.js — caches.
- frontend/src/model/library.js, frontend/src/model/download.js,
  frontend/src/model/stillMissing.js, frontend/src/model/queuePause.js,
  frontend/src/model/discover.js, frontend/src/model/finder.js, frontend/src/model/likes.js,
  frontend/src/model/playlistActions.js, frontend/src/model/savedLinks.js,
  frontend/src/model/maintenance.js, frontend/src/model/doctorEvents.js,
  frontend/src/model/upgrade.js — feature stores.
- frontend/src/model/whatsNew.js:1-54, frontend/src/lib/whatsNew.js:1-100 — update notes.
- frontend/src/lib/deviceName.js:1-47 — device-name persistence.
- frontend/src/lib/prefetch.js:1-50 — idle route prefetch gating.
- frontend/src/lib/{trash,spotifyCompanion,navidromeRatings}.js — lib clients on the
  central API client.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
