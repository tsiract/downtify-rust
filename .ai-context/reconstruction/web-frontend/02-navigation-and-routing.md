# Web Frontend — 02 · Navigation and Routing

## Purpose

This document describes how the user moves between screens: the complete set of
addresses the app answers to, what each one shows, how the address bar and the browser's
back/forward buttons behave, and how the pages are fetched. The rebuild team needs it
because the route names and paths are the app's deep-link and PWA contract — bookmarks,
shared links, the installed-app start URL and the browser's history all depend on them —
and because the "one page, several tabs" trick (`?np=1`, queue/monitor tabs) is what makes
navigation feel instant.

## Scope

**Covers**
- The full list of routes: path, name, and the screen or redirect each maps to.
- Redirects, legacy 2.x paths and the catch-all.
- Scroll behaviour, including the "opening an overlay must not move the page" rule.
- Lazy loading and idle prefetching of route code.
- Tabbed screens that keep one page mounted while the tab changes.
- The auth gate and the sign-in screen.
- How `?np=1` opens the Now playing overlay and how back/forward drives it.
- The `?panel=` side-panel query and other query/deep-link contracts.

**Does not cover**
- The visual composition of each screen (see `01-application-shell.md`,
  `03-desktop-layout.md`, `04-mobile-layout.md`).
- What each screen *does* once open (download, playback, monitoring logic).
- The navigation *chrome* (side nav items, bottom tabs) — see `01-application-shell.md`;
  this document defines the routes those items point at.

## Stable IDs

| ID | Kind | Meaning |
| --- | --- | --- |
| `UIR-200` | Route | Home |
| `UIR-201` | Route | Search |
| `UIR-202` | Route | Link resolution (`/link`, `/link/top-songs`) |
| `UIR-203` | Route | Queue (tab param) |
| `UIR-204` | Route | Maintenance |
| `UIR-205` | Route | Maintenance-section redirects (`/library/upgrade`, `/library/low-bitrate`, `/library/youtube-upgrade`, `/settings/doctor`) |
| `UIR-206` | Route | Library (tab param) |
| `UIR-207` | Route | Storage |
| `UIR-208` | Route | Trash |
| `UIR-209` | Route | Collection pages (`/library/album`, `/library/artist`, `/library/playlist`) |
| `UIR-210` | Route | Monitor watch (`/monitor/watch/:id`) |
| `UIR-211` | Route | Monitor (tab param) |
| `UIR-212` | Route | Discover |
| `UIR-213` | Route | Discover Finder browse |
| `UIR-214` | Route | Stats |
| `UIR-215` | Route | Stats year recap (`/stats/year/:year`) |
| `UIR-216` | Route | Podcasts |
| `UIR-217` | Route | Podcast show |
| `UIR-218` | Route | Charts (tab param) |
| `UIR-219` | Route | Similar |
| `UIR-220` | Route | Settings (section param) |
| `UIR-221` | Route | Legacy 2.x paths (`/download`, `/player`) |
| `UIR-222` | Route | Catch-all fallback |
| `UIC-230` | Behaviour | Lazy route loading and idle prefetch |
| `UIC-231` | Behaviour | Scroll behaviour on navigation |
| `UIC-232` | Behaviour | Tabbed screens that keep one page mounted (`viewKey`) |
| `UIC-233` | Behaviour | Page remount key and transition trigger |
| `UI-240` | Screen | Sign-in (auth gate) |
| `UIX-250` | Interaction | Now playing overlay via `?np=1` |
| `UIX-251` | Interaction | Side panel via `?panel=` |
| `UIX-252` | Interaction | Browser back/forward navigation |
| `UIX-253` | Interaction | Maintenance deep link by hash |

## Body

### History mode and base (`UIR-200`–`UIR-222`)

The router uses **HTML5 history** mode (real paths, no `#`), created with a base URL taken
from build config (`process.env.BASEURL`, default `''`). Deep links therefore work as plain
paths, and the server must rewrite unknown paths to the app's `index.html`.
Evidence: frontend/src/router/index.js:1,178-180 (observed);
frontend/src/config.js:10 (observed).

### The route table

Every entry below is a real route. Parameterised routes fix their allowed values with an
inline pattern, so an out-of-range value is not a match (it falls through to the catch-all).
Routes that call an `import(...)` are code-split; Home is bundled eagerly.
Evidence: frontend/src/router/index.js:3,9-176 (observed).

| ID | Path | Name | Screen / action | Params, tabs, notes |
| --- | --- | --- | --- | --- |
| `UIR-200` | `/` | `Home` | Home screen (eager) | — |
| `UIR-201` | `/search/:query?` | `Search` | Search results | `query` optional |
| `UIR-202` | `/link` | `Link` | Pasted Spotify/YouTube link resolution | `?url=` |
| `UIR-202` | `/link/top-songs` | `TopSongs` | An artist's top songs for picking | `?url=` |
| `UIR-203` | `/queue/:tab(active\|queued\|done\|failed\|missing\|all)?` | `Queue` | Download queue | tab optional; `meta.viewKey: 'queue'` |
| `UIR-204` | `/maintenance` | `Maintenance` | Admin heavy-library jobs | section by `#hash` |
| `UIR-205` | `/library/upgrade` | `Upgrade` | → `Maintenance` `#library-upgrade` | redirect |
| `UIR-205` | `/library/low-bitrate` | `LowBitrate` | → `Maintenance` `#low-bitrate` | redirect |
| `UIR-205` | `/library/youtube-upgrade` | `YoutubeUpgrade` | → `Maintenance` `#youtube-upgrade` | redirect |
| `UIR-205` | `/settings/doctor` | (none) | → `Maintenance` `#doctor` | redirect |
| `UIR-206` | `/library/:tab(tracks\|albums\|artists\|playlists\|videos)?` | `Library` | Library | tab optional (defaults to last-used) |
| `UIR-207` | `/library/storage` | `Storage` | Library storage/usage (admins) | — |
| `UIR-208` | `/library/trash` | `Trash` | Music trash (admins, when enabled) | — |
| `UIR-209` | `/library/album` | `Album` | One album | `?artist=&title=` |
| `UIR-209` | `/library/artist` | `Artist` | One artist | `?name=` |
| `UIR-209` | `/library/playlist` | `Playlist` | One playlist | `?name=` |
| `UIR-210` | `/monitor/watch/:id(\d+)` | `MonitorWatch` | One watch's activity | numeric `id` only |
| `UIR-211` | `/monitor/:tab(playlists\|artists\|wanted)?` | `Monitor` | Monitored lists | tab optional; `meta.viewKey: 'monitor'` |
| `UIR-212` | `/discover` | `Discover` | Discover hub + Finder search | `?q=` while searching |
| `UIR-213` | `/discover/finder/browse` | `FinderBrowse` | Finder column view | `?artist=&album=&track=` (Deezer ids) |
| `UIR-214` | `/stats` | `Stats` | Listening/download stats | — |
| `UIR-215` | `/stats/year/:year` | `StatsYear` | Year-in-music recap | `year` param |
| `UIR-216` | `/podcasts` | `Podcasts` | Podcast library | — |
| `UIR-217` | `/podcasts/show` | `PodcastShow` | One podcast show | query selects the show |
| `UIR-218` | `/charts/:tab(tracks\|albums\|artists\|playlists)?` | `Charts` | Deezer trending charts | tab optional (defaults to last-used) |
| `UIR-219` | `/similar` | `Similar` | Tracks similar to one track | `?artist=&track=` |
| `UIR-220` | `/settings/:section?` | `Settings` | Settings | section optional |
| `UIR-221` | `/download` | (none) | → `Queue` | legacy 2.x |
| `UIR-221` | `/player` | (none) | → `Home` with `?np=1` | legacy 2.x |
| `UIR-222` | `/:pathMatch(.*)*` | (none) | → `Home` | catch-all |

Evidence: frontend/src/router/index.js:5-6,10-176 (observed).

The two `LIBRARY_TABS` / `CHARTS_TABS` pattern strings are defined in one place and reused
in the path templates, so the accepted tab values are exactly the those listed above.
Evidence: frontend/src/router/index.js:5-6,63,152 (observed).

### Redirects and legacy paths (`UIR-205`, `UIR-221`, `UIR-222`)

Four old pages no longer exist as pages but are kept as redirects into Maintenance
sections, matching a route name + `hash`; the Library route is deliberately declared
*after* them so the literal `/library/…` paths are not swallowed by the tab pattern.
Evidence: frontend/src/router/index.js:42-61,162-166 (observed).

Two **2.x paths** are kept so old bookmarks and the PWA start URL still work: `/download`
redirects to the Queue, and `/player` redirects to Home **with `?np=1`** (so an old
"player" link opens the Now playing overlay). Any other unknown path falls through the
**catch-all** to Home.
Evidence: frontend/src/router/index.js:172-175 (observed).

The rebuilt UI MUST keep these redirects and MUST keep the redirects declared before the
Library tab route; otherwise `/library/upgrade`, `/library/low-bitrate` and
`/library/youtube-upgrade` would be interpreted as Library tabs instead of redirects.
Evidence: frontend/src/router/index.js:44-61 (observed).

### Lazy loading and idle prefetch (`UIC-230`)

Every screen except Home is loaded **on demand** through a dynamic `import(...)`; Home is
bundled into the initial payload.
Evidence: frontend/src/router/index.js:3,10-171 (observed).

Once the app is mounted and the browser is idle, the most-used routes are fetched ahead,
**one at a time**, so opening them later is instant. The prefetch list, in order, is:
Library, Queue, Search, Album, Artist, Playlist, Discover, Monitor, Settings — with the
**Now playing overlay's own code fetched first** as an explicit "extra". Prefetching is
skipped entirely when the connection asks to save data (`navigator.connection.saveData`)
or reports a 2G effective type.
Evidence: frontend/src/components/shell/AppShell.vue:106-120,126 (observed);
frontend/src/lib/prefetch.js:6-10,32-50 (observed).

Idle scheduling uses `requestIdleCallback` with a 4 s timeout, falling back to a 200 ms
`setTimeout` where unavailable.
Evidence: frontend/src/lib/prefetch.js:20-26 (observed).

### Scroll behaviour (`UIC-231`)

On navigation the window scroll is governed by three rules:
1. If only the **query or hash changed on the same path** (`to.path === from.path`), the
   scroll position is left untouched (returns `false`).
2. Otherwise, if the browser supplies a saved position (back/forward), that saved position
   is restored.
3. Otherwise the page scrolls to the **top**.
Evidence: frontend/src/router/index.js:181-185 (observed).

Rule 1 is what lets the Now playing overlay (`?np=1`) and the side panel (`?panel=`) open
and close without the page jumping. Note that the Queue and Monitor **tabs are path
segments**, so switching those tabs is a path change and therefore scrolls to the top,
even though the page component itself is kept mounted (see `UIC-232`).
Evidence: frontend/src/router/index.js:181-185,28-34,102-108 (observed).

Maintenance section deep links bypass rule 3's "top" for the target's sake: the page reads
the `#hash`, waits a tick for the section to exist, scrolls it into view smoothly, then
keeps it in place for up to 3 s while sections above finish loading and growing — aborting
that hold on the reader's first wheel/touch/pointer/key event. A link to the hash the page
is already on (a duplicated navigation) is re-handled by an `afterEach` hook.
Evidence: frontend/src/views/MaintenanceView.vue:338-406 (observed).

### Tabbed screens that keep one page mounted (`UIC-232`, `UIC-233`)

The Queue (`viewKey: 'queue'`) and Monitor (`viewKey: 'monitor'`) routes declare a
`meta.viewKey`. The shell keys the routed component on that `viewKey` (falling back to the
path) plus a `libraryOnly` flag, so **switching a tab inside those pages changes only the
address and does not remount the page** (the mounted queue list / typed input survives).
Screens without a `viewKey` are keyed by path, so a tab in the path (Library, Charts)
remounts.
Evidence: frontend/src/router/index.js:28-34,102-108 (observed);
frontend/src/components/shell/AppShell.vue:9-21,130-134 (observed).

The same key is what drives the page-enter/leave transition: an out-in transition keyed on
`viewKey` (or path) `+ ':' + libraryOnly`. Until the music policy has loaded, a page-shaped
skeleton is shown in the routed slot instead of the page.
Evidence: frontend/src/components/shell/AppShell.vue:9-21,144 (observed).

Tab screens that default a missing tab: Library and Charts replace the address with the
last-used tab (stored per browser) when the tab param is absent; the Queue defaults to
"active" when something is in progress, else "all", and jumps to "active" when a download
starts. Monitor's `sourceKind` maps the tab to a kind.
Evidence: frontend/src/views/LibraryView.vue:392-400 (observed);
frontend/src/views/ChartsView.vue:123-128 (observed);
frontend/src/views/QueueView.vue:426-441 (observed);
frontend/src/views/MonitorView.vue:1050-1052 (observed).

### Auth gate and sign-in (`UI-240`)

Before the shell renders, the app loads the auth status. When the server requires sign-in
and nobody is signed in (or any request returns 401), the shell is replaced **entirely** by
the sign-in screen; there is no navigation chrome and none of the normal routes are
reachable until signed in.
Evidence: frontend/src/model/auth.js:1-34 (observed);
frontend/src/components/shell/AppShell.vue:2 (observed).

The sign-in screen is a single centred card: the logo, a title, a one-line explanation, a
username + password form with a primary submit (disabled until both fields are non-empty),
an "or" divider and an SSO button when both local and OIDC login are enabled, an
OIDC-only body when local login is off, and a short "forgot password" hint. A wrong
password or a rate-limit (429) shows an inline error; an OIDC failure is read from the
`?auth_error=oidc` query. A one-time modal announces the default account created when a
server is upgraded from a version without accounts, pre-filling its username and password.
Evidence: frontend/src/components/shell/SignIn.vue:1-169 (observed).

Signing in (or out) reloads the page so every model and the WebSocket start fresh.
Evidence: frontend/src/model/auth.js:37-55 (observed).

### Now playing overlay via `?np=1` (`UIX-250`)

The Now playing view is not a route of its own; it is an **overlay driven by the `?np=1`
query on whatever page is open**, so the browser's back button (and the phone's back
gesture) closes it, and the page underneath is never remounted. Opening pushes a new
history entry with `np=1` (plus `panel` when a panel was requested); closing goes **back**
in history when there is a previous entry, otherwise it removes the `np`/`panel` query in
place. Opening a panel while already open only replaces the query.
Evidence: frontend/src/model/ui.js:90-118 (observed);
frontend/src/components/shell/AppShell.vue:130-142 (observed).

Consequences the rebuilt UI MUST preserve:
- The overlay is opened by adding `np=1` to the *current* address, not by navigating to a
  dedicated page (the legacy `/player` redirect relies on this).
- Leaving the overlay with a context link (album/artist) must first drop the query and then
  push the destination, so the destination is not opened "under" the overlay.
- When the queue empties while the overlay is open, it closes itself.
- The overlay locks document scrolling while open and returns focus to its close button.
Evidence: frontend/src/components/shell/NowPlaying.vue:879-897,797-800 (observed).

### Side panel via `?panel=` (`UIX-251`)

The side panel inside Now playing is selected by the `?panel=` query with values
`lyrics`, `karaoke`, `queue`, `details`, `equalizer`. A request for a panel that is not on
offer (lyrics turned off, a podcast, a streamed track without details) falls back to the
default (lyrics when available, else the queue) rather than an empty tab.
Evidence: frontend/src/lib/panels.js:4-48 (observed);
frontend/src/components/shell/NowPlaying.vue:669-692 (observed).

The lyrics tab is offered only while lyrics are shown and never for a podcast or a
streamed track; details is never offered for a streamed track; karaoke is the karaoke
lyrics tab. The karaoke tab is special-cased to give the words the whole screen.
Evidence: frontend/src/lib/panels.js:17-27 (observed);
frontend/src/components/shell/NowPlaying.vue:253-258,689-692 (observed).

### Deep links and back/forward (`UIX-252`, `UIX-253`)

- **Back/forward** are plain browser history navigation; the shell's back and forward
  buttons (top bar, desktop) are enabled only when history has an entry in that direction,
  read from `window.history.state`.
  Evidence: frontend/src/components/shell/TopBar.vue:15-30,70-77 (observed).
- **Restoring a saved scroll position** on back/forward is described in `UIC-231`.
- **Legacy deep links** `/download` and `/player` are honoured (see `UIR-221`), and the
  PWA start URL is `/` (see `01-application-shell.md`, `UIC-113`).
- **Maintenance section deep links** are `#`-fragment addresses (see `UIX-253`,
  `UIR-205`); the old page addresses redirect to the matching fragment.
- The **global search box stays visually in sync** with the address: on Search it shows the
  searched query, on Link/TopSongs the pasted URL, so a reload or a shared link reproduces
  the same view.
  Evidence: frontend/src/components/shell/GlobalSearch.vue:2-48,75-99 (observed).

The route-progress bar is driven only by **path** changes: opening Now playing or changing
only a tab's query does not start it. Because the Queue/Monitor tabs are path segments,
switching them *does* go through navigation and may start the bar.
Evidence: frontend/src/lib/routeProgress.js:14-79 (observed);
frontend/src/components/shell/RouteProgress.vue:2-36 (observed).

## Compatibility & deviations

- The rebuilt UI MUST reproduce the exact route **names and paths** in the table above:
  internal links, redirects and tests use names (`{ name: '…' }`), and the legacy/PWA
  contracts use paths.
- The rebuilt UI MUST keep the "overlay in the query string" model for Now playing
  (`?np=1`); a separate route would break the legacy `/player` redirect and the
  back-button-closes behaviour.
- The rebuilt UI MUST keep the tabbed-page `viewKey` behaviour; without it, switching
  Queue/Monitor tabs would remount the page and lose the mounted list and typed input.
- The rebuilt UI SHOULD keep the idle prefetch list and order, and the save-data/2G skip;
  this is a perceived-performance property, not a correctness one.
- Deviation worth noting: `MaintenanceView` performs its own hash scrolling and a 3 s
  "keep in place" hold; the generic router scroll rule alone would send a section link to
  the top of the page.
  Evidence: frontend/src/views/MaintenanceView.vue:338-382 (observed).

## Open questions

- **Q-1. Exact `BASEURL` deployment value.** The router base is read from build config; the
  default is `''` (served at the domain root). Impact: medium — a deployment under a
  sub-path must set it, or every route breaks. (inferred)
  Evidence: frontend/src/config.js:10 (observed).
- **Q-2. Server-side rewrite requirement.** History mode implies the server must serve the
  app for unknown paths (catch-all to `index.html`); this is a deployment concern recorded
  elsewhere. Impact: high if not configured (deep links 404). (inferred) — the frontend
  cannot enforce it; unknown, checked `frontend/src/router/index.js` only.
- **Q-3. `PodcastShow` / `FinderBrowse` query contracts.** These screens read their
  selection from the query string, but the exact key set is defined in those views and is
  not a stable external contract for this document. Impact: low. (documented)
  Evidence: frontend/src/router/index.js:117-125,144-148 (observed).
- **Q-4. Scroll on same-path hash change.** Rule 1 leaves scroll untouched when only the
  hash changes on the same path; Maintenance then scrolls explicitly. For any future
  hash-based screen the rebuilt UI MUST scroll itself. Impact: low. (inferred)

## Evidence index

- frontend/src/router/index.js:1-186 — history mode, base, the full route table, redirects,
  legacy paths, catch-all, scroll behaviour.
- frontend/src/config.js:1-11 — `BASEURL`.
- frontend/src/lib/prefetch.js:1-50 — idle prefetch, save-data/2G skip, `extra` order.
- frontend/src/components/shell/AppShell.vue:9-21,106-142,144 — prefetch list, page key,
  viewKey, Now playing loading.
- frontend/src/lib/routeProgress.js:14-79 — progress timing (path-only trigger).
- frontend/src/components/shell/RouteProgress.vue:2-36 — progress bar.
- frontend/src/model/ui.js:90-118 — Now playing open/close via `?np=1`.
- frontend/src/lib/panels.js:1-64 — which panels are offered / defaulted.
- frontend/src/components/shell/NowPlaying.vue:253-258,669-692,797-800,879-897 — panel
  query, context navigation, scroll lock, empty-queue close.
- frontend/src/model/auth.js:1-55 — auth status, gate, sign-in/out reload.
- frontend/src/components/shell/SignIn.vue:1-169 — sign-in screen.
- frontend/src/components/shell/TopBar.vue:15-30,70-77 — back/forward buttons.
- frontend/src/components/shell/GlobalSearch.vue:2-99 — route-synced search box.
- frontend/src/views/LibraryView.vue:392-400 — default library tab.
- frontend/src/views/ChartsView.vue:123-128 — default charts tab.
- frontend/src/views/QueueView.vue:426-441 — default queue tab and auto-jump.
- frontend/src/views/MonitorView.vue:1050-1052 — monitor tab → kind.
- frontend/src/views/MaintenanceView.vue:338-406 — hash deep link scroll + settle.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify.
