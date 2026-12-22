# 05 — Web Frontend Screen Inventory

This document is the complete inventory of **user-visible screens** of the Downtify web frontend, written as behaviour rather than as a component tree. The frontend is a Vue 3 single-page application served by the same process as the backend; every screen below is a client-side route that renders against the backend areas the other reconstruction documents specify. The rebuild team needs this inventory because the backend contract describes what the server *can* do, while this document describes what a user actually *sees and does* per route — the loading, empty, partial and error states, the controls, and the desktop-vs-mobile differences that a faithful rebuild must reproduce. It is deliberately independent of the original Vue files: all obligations are on the rebuilt system, and the modules named here are the ones a rebuild would have to re-create to satisfy the same routes.

## Scope

- **In scope:** the 23 routed screens plus the 7 redirect-only routes of the web SPA, as enumerated in the router. Each screen's route path, route name, who may open it, its loading / empty / partial / error presentations, its main controls, its high-level backend data sources, and its desktop-vs-mobile differences.
- **Out of scope:** the persistent application shell (top navigation, the global player bar, the now-playing overlay, keyboard shortcuts, toasts, dialogs) except where it changes a screen's visible behaviour; visual design tokens; the mobile apps and the Subsonic protocol served to third-party clients (separate surfaces).
- **Framing:** statements are classified `[observed]` (read directly in the SPA under `frontend/src`), `[documented]` (taken from the capability documents in this package), `[inferred]` (derived from observed behaviour), or `unknown` (not determinable from the available material). Every material statement carries an `Evidence:` line or is marked `unknown`.
- **Obligations:** RFC-2119 keywords (MUST / SHOULD / MAY) appear **only** for obligations of the **rebuilt system**, never as descriptions of the original.

## Screen ID registry

One row per screen. IDs are stable and never change.

| UI ID | Route path | Route name | Purpose (one line) |
| --- | --- | --- | --- |
| `UI-HOME` | `/` | `Home` | Paste-a-link / search entry point plus a snapshot of the signed-in user's library and active downloads. |
| `UI-SEARCH` | `/search/:query?` | `Search` | Full results for a free-text search, with per-kind filters, plus recent searches and tips. |
| `UI-LINK` | `/link` | `Link` | Resolve one pasted link (track / album / playlist / artist) and download from it. |
| `UI-TOP-SONGS` | `/link/top-songs` | `TopSongs` | An artist's most popular songs, to pick from before downloading. |
| `UI-QUEUE` | `/queue/:tab(active\|queued\|done\|failed\|missing\|all)?` | `Queue` | The persistent download queue and its history, per status tab, with per-source controls. |
| `UI-MAINTENANCE` | `/maintenance` | `Maintenance` | Admin hub for heavy library jobs (queue board, memory, upgrade, YouTube upgrade, low-bitrate, Doctor, loudness, ratings, artist pictures, AI helper). |
| `UI-LIBRARY` | `/library/:tab(tracks\|albums\|artists\|playlists\|videos)?` | `Library` | Browse the catalog by tab (albums, artists, playlists, tracks, videos) with sort, view mode and selection actions. |
| `UI-LIBRARY-STORAGE` | `/library/storage` | `Storage` | Admin view of library size, growth, sources, download outcomes and cleanup opportunities. |
| `UI-LIBRARY-TRASH` | `/library/trash` | `Trash` | Admin view of songs moved out of the library (restorable until they expire) and download exclusions. |
| `UI-ALBUM` | `/library/album` | `Album` | One album: hero, track list, metadata editing, compilation toggle and "more by artist". |
| `UI-ARTIST` | `/library/artist` | `Artist` | One artist: hero with photo/banner, and albums / tracks / top songs / related / bio / links tabs. |
| `UI-PLAYLIST` | `/library/playlist` | `Playlist` | One playlist: hero, diagnostics, searchable/reorderable track list, sharing and hidden songs. |
| `UI-MONITOR` | `/monitor/:tab(playlists\|artists\|wanted)?` | `Monitor` | Scheduled watches: add/configure, per-status table with bulk actions, where-you-are totals ("wanted"). |
| `UI-MONITOR-WATCH` | `/monitor/watch/:id(\d+)` | `MonitorWatch` | One watch: its tiles, per-period activity, provider breakdown, failures and the songs it brought in. |
| `UI-DISCOVER` | `/discover` | `Discover` | Finder search box on top; Discover's suggestions (artists, albums, playlists) below, or the Finder's results while a query is active. |
| `UI-FINDER-BROWSE` | `/discover/finder/browse` | `FinderBrowse` | Three side-by-side, resizable columns: artist, discography, album tracks, with download. |
| `UI-STATS` | `/stats` | `Stats` | The signed-in account's own listening and download statistics for a chosen period. |
| `UI-STATS-YEAR` | `/stats/year/:year` | `StatsYear` | One calendar year of the account's plays, with a shareable image. |
| `UI-PODCASTS` | `/podcasts` | `Podcasts` | Subscribe to podcasts (by name or URL), and play downloaded episodes from subscribed shows. |
| `UI-PODCAST-SHOW` | `/podcasts/show` | `PodcastShow` | One podcast show: hero, retention/enabled controls, unsubscribe, and the episode list. |
| `UI-CHARTS` | `/charts/:tab(tracks\|albums\|artists\|playlists)?` | `Charts` | Deezer's trending charts, one tab per kind. |
| `UI-SIMILAR` | `/similar` | `Similar` | Tracks similar to one track (artist + track inputs, infinite scroll). |
| `UI-SETTINGS` | `/settings/:section?` | `Settings` | Server and personal settings, split into sections, with an unsaved-changes save bar. |

### Redirect-only routes

These routes never render a screen of their own; they forward to a section or query of another screen and MUST remain resolvable for old bookmarks and the PWA start URL.

| Route path | Forwards to | Covered in |
| --- | --- | --- |
| `/library/upgrade` | `Maintenance` with hash `#library-upgrade` | `UI-MAINTENANCE` |
| `/library/low-bitrate` | `Maintenance` with hash `#low-bitrate` | `UI-MAINTENANCE` |
| `/library/youtube-upgrade` | `Maintenance` with hash `#youtube-upgrade` | `UI-MAINTENANCE` |
| `/settings/doctor` | `Maintenance` with hash `#doctor` | `UI-MAINTENANCE` |
| `/download` | `Queue` (default tab) | `UI-QUEUE` |
| `/player` | `Home` with query `?np=1` (open now-playing) | `UI-HOME` |
| `/:pathMatch(.*)*` (any unknown path) | `Home` | `UI-HOME`, `UI-QUEUE` |

Evidence: `frontend/src/router/index.js:42-61`, `frontend/src/router/index.js:163-166`, `frontend/src/router/index.js:173-175`.

---

## UI-HOME — Home

**Route:** `/` (name `Home`). Evidence: `frontend/src/router/index.js:10`.

**Access:** Any visitor (anonymous, `user`, or `admin`); with authentication disabled the same screen is shown to everyone. `[documented]` the frontend gates admin-only *controls* elsewhere; the Home screen itself is not gated. Evidence: `frontend/src/router/index.js:10`, `frontend/src/views/HomeView.vue:335` (imports the shared input classifier; no admin gate at the view root).

**What it shows.**
- A hero with the signed-in user's greeting, chosen by local hour (night / morning / afternoon / evening). Evidence: `frontend/src/views/HomeView.vue:18`, `frontend/src/views/HomeView.vue:372-377`.
- A hero input that classifies pasted text as a link, a search query, or unsupported. Evidence: `frontend/src/views/HomeView.vue:335`, `frontend/src/views/HomeView.vue:370`.
- A right-hand panel that shows up to three active downloads with progress while downloads are running, otherwise the library statistics (tracks, albums, artists, size, music videos). `[inferred]` the switch between "active downloads" and "library stats" is driven by the presence of active downloads; the summary numbers come from the library model. Evidence: `frontend/src/views/HomeView.vue:171`, `frontend/src/views/HomeView.vue:208`.
- "Jump back in" (favorites) and "Recently added" (albums) shelves, and a "Playlists" shelf of the user's own playlists. Evidence: `frontend/src/views/HomeView.vue:199`, `frontend/src/views/HomeView.vue:229`, `frontend/src/views/HomeView.vue:263-282`.
- First-run onboarding steps when the library has no tracks. Evidence: `frontend/src/views/HomeView.vue:299-303`, `frontend/src/views/HomeView.vue:504`.

**Loading / empty / error.** `[observed]` shelves render skeleton placeholders while the library is not yet loaded (`!library.loaded`), and the onboarding block replaces the shelves when the library is loaded but has zero tracks. Evidence: `frontend/src/views/HomeView.vue:171`, `frontend/src/views/HomeView.vue:208`, `frontend/src/views/HomeView.vue:299-303`. A dedicated error screen for Home is `unknown`.

**Main actions.** Paste a link or type a query and submit (routes to `UI-LINK`, `UI-SEARCH`, or a rejection for unsupported input); import a CSV; open shelves (favorites, recently added, playlists); open the now-playing overlay via `?np=1`. Evidence: `frontend/src/views/HomeView.vue:335`, `frontend/src/views/HomeView.vue:370`, `frontend/src/router/index.js:174`.

**Data sources (high level).** Library catalog (counts, recent albums, own playlists) and the download queue (active items). Evidence: `frontend/src/views/HomeView.vue:171-208`, `frontend/src/views/HomeView.vue:453-454`.

**Desktop vs mobile.** `[observed]` content sits in responsive max-width containers with Tailwind breakpoints (`sm`, `md`, `lg`, `xl`, `2xl`); the right-hand stats/download panel is a side panel on wide screens and stacks on narrow. `[inferred]` from the shared responsive container patterns. Evidence: `frontend/src/views/HomeView.vue:1-10` (responsive container), `frontend/src/views/HomeView.vue:299-303`.

**Capabilities:** `CAP-01` (paste/query resolution), `CAP-03` (queue), `CAP-06` (catalog). Evidence: `.ai-context/reconstruction/functional-capabilities.md:9-15`, `.ai-context/reconstruction/functional-capabilities.md:48-53`, `.ai-context/reconstruction/functional-capabilities.md:96-100`.

## UI-SEARCH — Search

**Route:** `/search/:query?` (name `Search`). Evidence: `frontend/src/router/index.js:11-15`.

**Access:** Any visitor. `[inferred]`.

**What it shows.**
- With no query: search tips and a list of recent searches. Evidence: `frontend/src/views/SearchView.vue:9`, `frontend/src/views/SearchView.vue:23-38`.
- With a query: result sections for songs, albums, artists and videos, with a chip row of per-kind filters (`all`, `songs`, `albums`, `artists`, `videos`). Evidence: `frontend/src/views/SearchView.vue:52-55`, `frontend/src/views/SearchView.vue:256`.
- A music-video preview modal opened from a video result before saving it. Evidence: `frontend/src/views/SearchView.vue:164`, `frontend/src/views/SearchView.vue:199`.

**Loading / empty / error.** `[observed]` skeleton rows while results load; a dedicated empty/no-results state; an error state distinct from empty. Evidence: `frontend/src/views/SearchView.vue:59`, `frontend/src/views/SearchView.vue:66-77`.

**Main actions.** Submit/refine a query; switch the filter chip; play/enqueue a result; open the music-video preview; clear the recent-searches list. Recent searches persist locally (maximum ten, newest first). Evidence: `frontend/src/views/SearchView.vue:230`, `frontend/src/views/SearchView.vue:242-247`.

**Data sources (high level).** Search (online metadata matching) and the library catalog. Evidence: `.ai-context/reconstruction/functional-capabilities.md:9-15`, `.ai-context/reconstruction/functional-capabilities.md:31-44`.

**Desktop vs mobile.** `[observed]` results render in responsive grids; video results are limited to a visible subset with a "show all" affordance at the end of the section. Evidence: `frontend/src/views/SearchView.vue:164-193`.

**Capabilities:** `CAP-02` (matching), `CAP-12` (discovery). Evidence: `.ai-context/reconstruction/functional-capabilities.md:31-44`, `.ai-context/reconstruction/functional-capabilities.md:186-189`.

## UI-LINK — Link

**Route:** `/link` (name `Link`), reached with the pasted value carried in the URL. Evidence: `frontend/src/router/index.js:16-21`.

**Access:** Any visitor. `[inferred]`.

**What it shows.**
- While resolving: a loading indicator ("resolving"). Evidence: `frontend/src/views/LinkView.vue:6`.
- On failure: an error state with a retry. Evidence: `frontend/src/views/LinkView.vue:25-32`.
- On success: a collection hero whose kicker names the source and kind, followed by the resolved tracks / releases. Evidence: `frontend/src/views/LinkView.vue:36`, `frontend/src/views/LinkView.vue:417`.
- A track list with filter modes (all / new / library / queue) and a selection, and — for an artist — a grid of releases. Evidence: `frontend/src/views/LinkView.vue:193-235`.

**Main actions.** Download new / all / selected; "Download as album"; add to an existing playlist; save the link; watch / stop watching (playlists and artists); open the artist's top songs; open the source link; toggle the per-track download state. Evidence: `frontend/src/views/LinkView.vue:77-120`, `frontend/src/views/LinkView.vue:127-171`, `frontend/src/views/LinkView.vue:232-235`, `frontend/src/views/LinkView.vue:312`.

**Loading / empty / error.** See above; a subset with no matching download shows an empty state. Evidence: `frontend/src/views/LinkView.vue:336`.

**Data sources (high level).** Link resolution and the download manager/queue. Evidence: `frontend/src/views/LinkView.vue:429`, `.ai-context/reconstruction/functional-capabilities.md:9-15`.

**Desktop vs mobile.** `[observed]` responsive hero and track list; the watch/save/menu controls collapse on narrow screens. `[inferred]`. Evidence: `frontend/src/views/LinkView.vue:77-171`.

**Capabilities:** `CAP-01`, `CAP-03`, `CAP-08` (watch). Evidence: `.ai-context/reconstruction/functional-capabilities.md:9-15`, `.ai-context/reconstruction/functional-capabilities.md:126-131`.

## UI-TOP-SONGS — TopSongs

**Route:** `/link/top-songs` (name `TopSongs`). Evidence: `frontend/src/router/index.js:22-27`.

**Access:** Any visitor. `[inferred]`.

**What it shows.** An artist's most popular songs as a hero plus a ranked panel, for choosing what to download. Evidence: `frontend/src/views/TopSongsView.vue:141`, `frontend/src/views/TopSongsView.vue:150`.

**Loading / empty / error.** `[observed]` the view classifies the incoming value and shows loading / error states around the fetch, consistent with the sibling Link screen. Evidence: `frontend/src/views/TopSongsView.vue:126`, `frontend/src/views/TopSongsView.vue:141`, `frontend/src/views/TopSongsView.vue:150`.

**Main actions.** Download new / all from the presented top songs. `[inferred]` from the shared download controls. Evidence: `frontend/src/views/TopSongsView.vue:150`.

**Data sources (high level).** Artist top songs (online metadata). Evidence: `frontend/src/views/TopSongsView.vue:150`, `.ai-context/reconstruction/functional-capabilities.md:186-189`.

**Desktop vs mobile.** `unknown` beyond the shared responsive container. Evidence: `frontend/src/views/TopSongsView.vue:1-6`.

**Capabilities:** `CAP-12`, `CAP-01`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

## UI-QUEUE — Queue

**Route:** `/queue/:tab(active|queued|done|failed|missing|all)?` (name `Queue`), tab defaults to the active tab. Evidence: `frontend/src/router/index.js:28-34`.

**Access:** Any visitor sees the queue; pause/resume and the Slskd-misses panel are admin-only. Evidence: `frontend/src/views/QueueView.vue:7` (admin + focus gate), `frontend/src/views/QueueView.vue:256` (Slskd misses).

**What it shows.**
- A tab bar for `active`, `queued`, `done`, `failed`, `missing`, `all`. Evidence: `frontend/src/views/QueueView.vue:147`, `frontend/src/views/QueueView.vue:443`.
- A virtualized list of queue rows (only the rows on screen are rendered). `[inferred]` from the use of a virtual list (`@tanstack/vue-virtual`). Evidence: `frontend/src/views/QueueView.vue:147`.
- Banners: a focus-mode banner and a memory banner; a YouTube-upgrade banner for admins. Evidence: `frontend/src/views/QueueView.vue:54`, `frontend/src/views/QueueView.vue:115`.
- When paused: a paused-state banner with the active count; while draining: a distinct draining presentation. Evidence: `frontend/src/views/QueueView.vue:59-103`.
- Aside panels: download exclusions, playlist batches, watches, sources, CSV import, and (admins) Slskd misses. Evidence: `frontend/src/views/QueueView.vue:163-165`, `frontend/src/views/QueueView.vue:226`, `frontend/src/views/QueueView.vue:256-332`.

**Loading / empty / error.** `[observed]` the "still missing" panel and the failed list have their own empty states; a failed-items grouping by source can be toggled. Evidence: `frontend/src/views/QueueView.vue:165`, `frontend/src/views/QueueView.vue:163`.

**Main actions.** Switch tab; (admin) pause / resume the queue; enter/leave focus mode; retry failed items; clear done; clear all; toggle "failed by source" grouping; open a watch; import a CSV. Evidence: `frontend/src/views/QueueView.vue:7-22`, `frontend/src/views/QueueView.vue:163`, `frontend/src/views/QueueView.vue:332`, `frontend/src/views/QueueView.vue:418`.

**Data sources (high level).** The persistent download queue and its state (pause / focus / memory), watches, and the still-missing set. Evidence: `frontend/src/views/QueueView.vue:386-392`, `frontend/src/views/QueueView.vue:400`, `.ai-context/reconstruction/functional-capabilities.md:48-60`.

**Desktop vs mobile.** `[observed]` the queue list is virtualized (performance-critical) and aside panels sit beside the list on wide screens and stack on narrow. `[inferred]`. Evidence: `frontend/src/views/QueueView.vue:147`, `frontend/src/views/QueueView.vue:226-332`.

**Redirect:** `/download` (a 2.x path) forwards here. Evidence: `frontend/src/router/index.js:173`.

**Capabilities:** `CAP-03`, `CAP-04`, `CAP-08`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:48-60`, `.ai-context/reconstruction/functional-capabilities.md:64-74`.

## UI-MAINTENANCE — Maintenance

**Route:** `/maintenance` (name `Maintenance`). Evidence: `frontend/src/router/index.js:35-41`.

**Access:** Admin only; a non-admin sees a locked empty state. Evidence: `frontend/src/views/MaintenanceView.vue:23-24`, `frontend/src/views/MaintenanceView.vue:341`.

**What it shows.** A section-chip navigation and the selected section: the heavy-job queue board, the memory panel (save budget), interrupted jobs, startable jobs, and the sections `#library-upgrade`, `#youtube-upgrade`, `#low-bitrate`, `#doctor`, `#loudness`, `#ratings`, `#artist-pictures` and `#ai-helper`. `[observed]` sections open from the URL hash and the view scrolls to and reveals the target section. Evidence: `frontend/src/views/MaintenanceView.vue:21`, `frontend/src/views/MaintenanceView.vue:190-216`, `frontend/src/views/MaintenanceView.vue:6-19`.

**Loading / empty / error.** `[observed]` state is kept fresh by a fast poll (every few seconds) while the page is open. Evidence: `frontend/src/views/MaintenanceView.vue:216`.

**Main actions.** Move/remove items in the job board; pause; set focus mode; save a memory budget; start a job; open a section by hash. Evidence: `frontend/src/views/MaintenanceView.vue:21-24`, `frontend/src/views/MaintenanceView.vue:190-216`.

**Data sources (high level).** The maintenance coordinator (job queue + memory guard + focus), and the repair/upgrade tools. Evidence: `.ai-context/reconstruction/functional-capabilities.md:196-200`, `.ai-context/reconstruction/functional-capabilities.md:202-204`.

**Redirects:** `/library/upgrade` → `#library-upgrade`; `/library/low-bitrate` → `#low-bitrate`; `/library/youtube-upgrade` → `#youtube-upgrade`; `/settings/doctor` → `#doctor`. Evidence: `frontend/src/router/index.js:42-61`, `frontend/src/router/index.js:163-166`.

**Desktop vs mobile.** `[observed]` section chips wrap/scroll horizontally on narrow screens; the board and panels stack. `[inferred]`. Evidence: `frontend/src/views/MaintenanceView.vue:6-24`.

**Capabilities:** `CAP-11` (Doctor, including the AI helper), `CAP-14` (maintenance coordinator), `CAP-15` (upgrade). Evidence: `.ai-context/reconstruction/functional-capabilities.md:172-183`, `.ai-context/reconstruction/functional-capabilities.md:196-204`.

## UI-LIBRARY — Library

**Route:** `/library/:tab(tracks|albums|artists|playlists|videos)?` (name `Library`); the last-used tab is remembered locally. Evidence: `frontend/src/router/index.js:62-66`, `frontend/src/views/LibraryView.vue:392`.

**Access:** Any visitor; the Upgrade / Storage / Trash header buttons and wipe/hide/show selection actions are admin-only. Evidence: `frontend/src/views/LibraryView.vue:8-24`, `frontend/src/views/LibraryView.vue:184-185`.

**What it shows.**
- A tab bar: `albums`, `artists`, `playlists`, `tracks`, `videos`. Evidence: `frontend/src/views/LibraryView.vue:47`, `frontend/src/views/LibraryView.vue:386`, `frontend/src/views/LibraryView.vue:498`.
- A summary subtitle and, per tab, either a grid or a list view (per-tab view mode and sort are persisted locally). Evidence: `frontend/src/views/LibraryView.vue:5`, `frontend/src/views/LibraryView.vue:224-294`, `frontend/src/views/LibraryView.vue:465-477`.
- A filter box and, on the tracks tab, format chips (shown when more than two formats exist). Evidence: `frontend/src/views/LibraryView.vue:57-62`, `frontend/src/views/LibraryView.vue:67-69`.
- On the playlists tab: saved links, shared playlists and public playlists, alongside owned playlists with batch progress. Evidence: `frontend/src/views/LibraryView.vue:278`, `frontend/src/views/LibraryView.vue:299-313`.
- Tracks with a selection bar. Evidence: `frontend/src/views/LibraryView.vue:180`.

**Loading / empty / error.** `[observed]` skeleton/loading placeholders while the active tab loads; distinct "no items", "no matches" and per-kind empty states. Evidence: `frontend/src/views/LibraryView.vue:35-47`, `frontend/src/views/LibraryView.vue:141-176`.

**Main actions.** Switch tab; refresh; change view (grid/list) and sort; filter; select items and (play / enqueue as zip / delete / hide / show / add to playlist); create a playlist; open an item; (admin) open Upgrade / Storage / Trash. Artist photos are fetched in bulk for the artists tab. Evidence: `frontend/src/views/LibraryView.vue:184-185`, `frontend/src/views/LibraryView.vue:47`, `frontend/src/views/LibraryView.vue:436-440`.

**Data sources (high level).** Library catalog (albums, artists, playlists, tracks, videos), visibility rules and artist art. Evidence: `frontend/src/views/LibraryView.vue:392-440`, `.ai-context/reconstruction/functional-capabilities.md:96-108`.

**Desktop vs mobile.** `[observed]` grid vs list per tab, virtualized grids (only on-screen rows rendered), and artist tiles use round covers. Evidence: `frontend/src/views/LibraryView.vue:116`, `frontend/src/views/LibraryView.vue:224-294`, `frontend/src/views/LibraryView.vue:338`.

**Capabilities:** `CAP-06`, `CAP-07` (play/enqueue), `CAP-10` (sharing). Evidence: `.ai-context/reconstruction/functional-capabilities.md:96-108`, `.ai-context/reconstruction/functional-capabilities.md:157-168`.

## UI-LIBRARY-STORAGE — Storage

**Route:** `/library/storage` (name `Storage`). Evidence: `frontend/src/router/index.js:67-73`.

**Access:** Admin only; a non-admin sees a locked empty state. Evidence: `frontend/src/views/StorageView.vue:10`, `frontend/src/views/StorageView.vue:20-21`, `frontend/src/views/StorageView.vue:915`.

**What it shows.**
- A period segmented control (persisted locally, defaulting to 30 days). Evidence: `frontend/src/views/StorageView.vue:28-33`, `frontend/src/views/StorageView.vue:612-613`.
- Statistic tiles: library size, music-video size (when present), added in period, growth rate, free disk (with days-left tone), downloads completed with skipped/failed, and cleanup total. Evidence: `frontend/src/views/StorageView.vue:46-71`, `frontend/src/views/StorageView.vue:646-727`.
- A forecast widget and a library-size-over-time chart with a hover tooltip and a screen-reader table. Evidence: `frontend/src/views/StorageView.vue:73`, `frontend/src/views/StorageView.vue:76-200`.
- "Where the audio came from" (by provider) and "Where it is, and in which format" (by location and format) breakdowns with bars. Evidence: `frontend/src/views/StorageView.vue:238-306`, `frontend/src/views/StorageView.vue:783-803`.
- A downloads panel: outcome bars (completed / skipped / failed) and a downloaded-by-source breakdown, with a log note. Evidence: `frontend/src/views/StorageView.vue:310-403`, `frontend/src/views/StorageView.vue:806-837`.
- A cleanup panel: expandable duplicate / working-copy / leftover-temporary / orphaned-sidecar cards with example lists. Evidence: `frontend/src/views/StorageView.vue:406-486`, `frontend/src/views/StorageView.vue:850-903`.
- A folders panel from an on-demand disk scan (`GET /api/library/usage/scan`), with per-kind sizes and a rescan action. Evidence: `frontend/src/views/StorageView.vue:488-562`, `frontend/src/views/StorageView.vue:929-941`.

**Loading / empty / error.** `[observed]` a six-tile skeleton grid while the report loads; the folders panel shows a scanning placeholder until the scan resolves; the report and the scan have separate error lines. Empty breakdowns fall back to an "empty library"/"no downloads" message. Evidence: `frontend/src/views/StorageView.vue:39-44`, `frontend/src/views/StorageView.vue:271-273`, `frontend/src/views/StorageView.vue:391-393`, `frontend/src/views/StorageView.vue:503-509`.

**Main actions.** Change period; refresh (report + rescan); rescan folders. It reads data only and deletes nothing. Evidence: `frontend/src/views/StorageView.vue:9-17`, `frontend/src/views/StorageView.vue:494-501`, `frontend/src/views/StorageView.vue:568-573`.

**Data sources (high level).** `GET /api/library/usage` and `GET /api/library/usage/scan`. Evidence: `frontend/src/views/StorageView.vue:920`, `frontend/src/views/StorageView.vue:934`, `frontend/src/views/StorageView.vue:568-573`.

**Desktop vs mobile.** `[observed]` the tile grid is 2 columns on small screens, 3 at `sm`, and 6 at `xl`; the breakdown panels are a single column on small screens and two columns at `lg`. Evidence: `frontend/src/views/StorageView.vue:39-47`, `frontend/src/views/StorageView.vue:236`, `frontend/src/views/StorageView.vue:314`.

**Capabilities:** `CAP-06`, `CAP-14` (cleanup/diagnostics), `CAP-15`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:96-108`, `.ai-context/reconstruction/functional-capabilities.md:196-204`.

## UI-LIBRARY-TRASH — Trash

**Route:** `/library/trash` (name `Trash`). Evidence: `frontend/src/router/index.js:74-80`.

**Access:** Admin only, and only when the server has the trash capability enabled. Evidence: `frontend/src/views/TrashView.vue:24-34`, `frontend/src/views/TrashView.vue:288-290`.

**What it shows.**
- A view segmented control: `trash` (in trash) and `exclusions`. Evidence: `frontend/src/views/TrashView.vue:38`, `frontend/src/views/TrashView.vue:291-294`.
- On `trash`: a summary line of count and size, a search box, and paged (50 per page) rows with title, artist, format, size, file, state badge, an "kept until" date for trashed items, an error line for errored items, and per-row Restore / Retry. Evidence: `frontend/src/views/TrashView.vue:39-51`, `frontend/src/views/TrashView.vue:67-167`, `frontend/src/views/TrashView.vue:263`.
- On `exclusions`: rows of excluded items with an "allow download" action. Evidence: `frontend/src/views/TrashView.vue:170-211`.

**Loading / empty / error.** `[observed]` a skeleton is shown while the capability is first checked; then skeleton rows while the first page loads; empty states distinguish "search has no match" from "trash is empty". The expired-but-excluded case is explained by an icon. Evidence: `frontend/src/views/TrashView.vue:217-230`, `frontend/src/views/TrashView.vue:71-84`, `frontend/src/views/TrashView.vue:174-186`.

**Main actions.** Switch view; search (debounced); select and restore (selected or single); retry errored trashing; allow a download for an excluded item (with a confirmation); page previous/next. The list refreshes every few seconds while the tab is visible. Evidence: `frontend/src/views/TrashView.vue:52-60`, `frontend/src/views/TrashView.vue:349-364`, `frontend/src/views/TrashView.vue:366-381`.

**Data sources (high level).** `GET /api/v1/library/trash` (list), exclusions, restore, retry and allow-download endpoints; library reload after a mutation. Evidence: `frontend/src/views/TrashView.vue:309-364`, `frontend/src/views/TrashView.vue:234-239`.

**Desktop vs mobile.** `[observed]` the search box takes a full row on small screens and is capped on `sm`; rows wrap. Evidence: `frontend/src/views/TrashView.vue:39-51`, `frontend/src/views/TrashView.vue:89-93`.

**Capabilities:** `CAP-06`, `CAP-15` (replacement/removal history). Evidence: `.ai-context/reconstruction/functional-capabilities.md:96-108`, `.ai-context/reconstruction/functional-capabilities.md:202-204`.

## UI-ALBUM — Album

**Route:** `/library/album` (name `Album`), reached with `?artist=&title=`. Evidence: `frontend/src/router/index.js:81-85`.

**Access:** Any visitor; the compilation toggle and Edit-metadata action are admin-only. Evidence: `frontend/src/views/AlbumView.vue:50`, `frontend/src/views/AlbumView.vue:254-256`.

**What it shows.** A detail-state wrapper (loaded / not-found) around a collection hero (play / shuffle / enqueue, compilation mark/unmark, edit metadata, and a menu with play-next, add-to-playlist, download zip, buy, complete album, search more, visibility and delete), the album track list, and a "more by artist" grid. Evidence: `frontend/src/views/AlbumView.vue:3`, `frontend/src/views/AlbumView.vue:9-115`, `frontend/src/views/AlbumView.vue:116-122`.

**Loading / empty / error.** `[observed]` the shared detail-state component distinguishes loading, found and missing (not found). Evidence: `frontend/src/views/AlbumView.vue:3`, `frontend/src/views/AlbumView.vue:115`.

**Main actions.** Play / shuffle / enqueue; mark or unmark as a Various-Artists compilation; edit metadata (modal); complete album (modal); download zip; buy; search more; change visibility; delete; open "more by artist". Evidence: `frontend/src/views/AlbumView.vue:36-63`, `frontend/src/views/AlbumView.vue:116-122`, `frontend/src/views/AlbumView.vue:254-288`.

**Data sources (high level).** Library catalog (album + tracks), metadata editing, and album completion (download the missing tracks). Evidence: `frontend/src/views/AlbumView.vue:122`, `.ai-context/reconstruction/functional-capabilities.md:96-108`.

**Desktop vs mobile.** `[observed]` responsive hero and track list. `[inferred]`. Evidence: `frontend/src/views/AlbumView.vue:1-9`.

**Capabilities:** `CAP-06`, `CAP-03` (complete album download), `CAP-05` (tags/cover). Evidence: `.ai-context/reconstruction/functional-capabilities.md:78-92`, `.ai-context/reconstruction/functional-capabilities.md:96-108`.

## UI-ARTIST — Artist

**Route:** `/library/artist` (name `Artist`), reached with `?name=`; tab and related state carried in the query. Evidence: `frontend/src/router/index.js:86-90`.

**Access:** Any visitor; inline photo/banner editing is available to the owner/admin via the artist-art modal. `[inferred]`. Evidence: `frontend/src/views/ArtistView.vue:9-71`, `frontend/src/views/ArtistView.vue:609`.

**What it shows.** A detail-state wrapper around a hero with editable photo/banner, then tabs: albums, tracks, top songs, related, bio and links (tab selected by query). Evidence: `frontend/src/views/ArtistView.vue:3-71`, `frontend/src/views/ArtistView.vue:123-138`.

**Loading / empty / error.** `[observed]` the detail-state component covers loaded / found / missing; the top-songs tab has its own empty state (and polls a saved list while it is stale). Evidence: `frontend/src/views/ArtistView.vue:123-138`, `frontend/src/views/ArtistView.vue:665-687`.

**Main actions.** Play / shuffle / enqueue; open Find more; watch the artist; open the more menu; edit the photo/banner; switch tabs; open a related artist. Profile, bio and links are ensured on open. Evidence: `frontend/src/views/ArtistView.vue:9-71`, `frontend/src/views/ArtistView.vue:609`.

**Data sources (high level).** Library catalog, artist profile/art, and top songs (online). Evidence: `frontend/src/views/ArtistView.vue:609-687`, `.ai-context/reconstruction/functional-capabilities.md:186-189`.

**Desktop vs mobile.** `[observed]` responsive hero and grids across the tabs. `[inferred]`. Evidence: `frontend/src/views/ArtistView.vue:9-187`.

**Capabilities:** `CAP-12`, `CAP-06`, `CAP-08` (artist watch). Evidence: `.ai-context/reconstruction/functional-capabilities.md:126-138`, `.ai-context/reconstruction/functional-capabilities.md:186-189`.

## UI-PLAYLIST — Playlist

**Route:** `/library/playlist` (name `Playlist`), reached with `?name=`. Evidence: `frontend/src/router/index.js:91-95`.

**Access:** Any visitor; some actions depend on ownership/sharing (edit, reorder, hide). Evidence: `frontend/src/views/PlaylistView.vue:642-649`, `frontend/src/views/PlaylistView.vue:741-758`.

**What it shows.**
- A detail-state wrapper around a collection hero carrying the playlist batch status, play/shuffle, download-missing, add-songs, cover upload/remove, rename, follow/save-copy/share/detach and more menu. Evidence: `frontend/src/views/PlaylistView.vue:3-141`, `frontend/src/views/PlaylistView.vue:29`.
- A diagnostics panel (Spotify batches). Evidence: `frontend/src/views/PlaylistView.vue:29`.
- A search box, view chips (all / missing / failed / provider:* / navidrome) and, when allowed, reorder; missing and failed song lists; the main track list; a "add from library" section for held songs; and a hidden-songs panel. Evidence: `frontend/src/views/PlaylistView.vue:222-260`, `frontend/src/views/PlaylistView.vue:329-395`.

**Loading / empty / error.** `[observed]` the detail-state component covers loaded/found/missing; the track list has empty states for the filtered subsets. Ctrl/Cmd+F focuses the search box. Evidence: `frontend/src/views/PlaylistView.vue:329-352`, `frontend/src/views/PlaylistView.vue:707-718`.

**Main actions.** Play / shuffle; download missing; add songs (modal) and add from library; upload/remove cover; rename (inline); follow / save a copy / share / detach; download zip; reorder; change view chip; search; share; hide/unhide songs. Evidence: `frontend/src/views/PlaylistView.vue:88-120`, `frontend/src/views/PlaylistView.vue:222-260`, `frontend/src/views/PlaylistView.vue:364-379`.

**Data sources (high level).** Library playlists, playlist sharing/collaboration, provider-based download sources, and diagnostics. Evidence: `.ai-context/reconstruction/functional-capabilities.md:157-168`, `.ai-context/reconstruction/functional-capabilities.md:48-60`.

**Desktop vs mobile.** `[observed]` the hero action set hides on small screens (`max-sm:hidden`) and moves into a menu; the search box and chips wrap. Evidence: `frontend/src/views/PlaylistView.vue:134`, `frontend/src/views/PlaylistView.vue:222-260`.

**Capabilities:** `CAP-06`, `CAP-10` (sharing), `CAP-08` (batch/diagnostics). Evidence: `.ai-context/reconstruction/functional-capabilities.md:96-108`, `.ai-context/reconstruction/functional-capabilities.md:157-168`.

## UI-MONITOR — Monitor

**Route:** `/monitor/:tab(playlists|artists|wanted)?` (name `Monitor`), plain `/monitor` opens a default tab. Evidence: `frontend/src/router/index.js:102-108`, `frontend/src/views/MonitorView.vue:1044-1052`.

**Access:** Any visitor sees their watches; add/edit controls apply to the signed-in account. Evidence: `frontend/src/views/MonitorView.vue:7-76`.

**What it shows.**
- Tabs: `playlists`, `artists`, `wanted`. Evidence: `frontend/src/views/MonitorView.vue:1211-1224`.
- A global queue control (compact) and a per-tab progress ring with totals and a period segmented control (persisted locally, default 30). Evidence: `frontend/src/views/MonitorView.vue:15`, `frontend/src/views/MonitorView.vue:913`, `frontend/src/views/MonitorView.vue:951`.
- An add-watch form (URL or artist name + interval) with artist-name search, a Spotify-user link dialog and release filters, on the relevant tabs. Evidence: `frontend/src/views/MonitorView.vue:23-76`, `frontend/src/views/MonitorView.vue:888`.
- A table of watches with resizable/hideable columns (layout persisted locally) and a persisted sort, with bulk selection actions (set interval, pause, resume, check, stop) and per-row actions (check, edit, menu). Evidence: `frontend/src/views/MonitorView.vue:128`, `frontend/src/views/MonitorView.vue:1059`, `frontend/src/views/MonitorView.vue:103`.
- On `wanted`: the releases the watched artists are missing. Evidence: `frontend/src/views/MonitorView.vue:756-757`.

**Loading / empty / error.** `[observed]` a loading state before the first rows and an empty state when no watches exist in a tab. Evidence: `frontend/src/views/MonitorView.vue:112-122`, `frontend/src/views/MonitorView.vue:381-390`.

**Main actions.** Add / edit / pause / resume / stop a watch; check all; set an interval in bulk; change sort and column layout; change period; open a watch's page. Photos for watched artists are fetched in one call when the artists tab opens. Evidence: `frontend/src/views/MonitorView.vue:103`, `frontend/src/views/MonitorView.vue:1173-1195`.

**Data sources (high level).** Monitor stats, the watch store, and the global queue. Evidence: `frontend/src/views/MonitorView.vue:913`, `.ai-context/reconstruction/functional-capabilities.md:126-138`.

**Desktop vs mobile.** `[observed]` the watch table has user-resizable, hideable columns on wide screens and collapses to cards/segments on narrow. Evidence: `frontend/src/views/MonitorView.vue:1059`, `frontend/src/views/MonitorView.vue:128`.

**Capabilities:** `CAP-08`, `CAP-03`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:126-138`.

## UI-MONITOR-WATCH — MonitorWatch

**Route:** `/monitor/watch/:id(\d+)` (name `MonitorWatch`). Evidence: `frontend/src/router/index.js:96-101`.

**Access:** Any visitor with access to the watch. Evidence: `frontend/src/views/WatchView.vue:24-34`.

**What it shows.**
- A not-found empty state, then a header and tiles (songs, downloaded, linked, unique, shared, failing) with notes. Evidence: `frontend/src/views/WatchView.vue:24-31`, `frontend/src/views/WatchView.vue:110`, `frontend/src/views/WatchView.vue:477`.
- An activity panel with a period segmented control (persisted locally, default 30), rates and bars; a provider breakdown; and a failures list with clear. Evidence: `frontend/src/views/WatchView.vue:141-187`, `frontend/src/views/WatchView.vue:227`, `frontend/src/views/WatchView.vue:246-263`, `frontend/src/views/WatchView.vue:451`.
- For artist watches: an artist-releases panel. Evidence: `frontend/src/views/WatchView.vue:299`.
- The songs the watch brought in, with filters and a selection bar. Evidence: `frontend/src/views/WatchView.vue:311`, `frontend/src/views/WatchView.vue:358`.

**Loading / empty / error.** `[observed]` a not-found state; the failures panel has an empty/cleared state. Evidence: `frontend/src/views/WatchView.vue:24-31`, `frontend/src/views/WatchView.vue:246`, `frontend/src/views/WatchView.vue:437`.

**Main actions.** Change period; clear failures; play/enqueue the watch's songs; open the artist releases. Evidence: `frontend/src/views/WatchView.vue:147-154`, `frontend/src/views/WatchView.vue:258`, `frontend/src/views/WatchView.vue:311`.

**Data sources (high level).** `getWatchTracks` (the watch, its tracks, failures and missing) and `getMonitorStats`. Evidence: `frontend/src/views/WatchView.vue:615`, `frontend/src/views/WatchView.vue:635`.

**Desktop vs mobile.** `[observed]` responsive tiles and panels. `[inferred]`. Evidence: `frontend/src/views/WatchView.vue:110-311`.

**Capabilities:** `CAP-08`, `CAP-06`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:126-138`.

## UI-DISCOVER — Discover (hub)

**Routes:** `/discover` (name `Discover`) renders the hub; it composes the `DiscoverView` (suggestions) and the Finder (`FinderResults`). Evidence: `frontend/src/router/index.js:109-116`, `frontend/src/views/DiscoverHubView.vue:7-17`, `frontend/src/views/DiscoverHubView.vue:36`.

**Access:** Any visitor; suggestions require a non-empty library (a message is shown otherwise). Evidence: `frontend/src/views/DiscoverView.vue:36`, `frontend/src/views/DiscoverView.vue:315`.

**What it shows.**
- A Finder search bar on top with recent searches. When a query (`?q=`) or an artist (`?artist=`) is active, the Finder results replace the Discover suggestions; otherwise the Discover suggestions show below. Evidence: `frontend/src/views/DiscoverHubView.vue:7-17`, `frontend/src/views/DiscoverHubView.vue:36`.
- Discover suggestions: a Refresh action, a Hidden modal (block/unblock artists by name, clear listens), a grid of suggested artists (first twelve, with "show all"), and album / more / playlist shelves (Deezer, then Spotify pending), with partial/collections-failed notices and a powered-by note. Evidence: `frontend/src/views/DiscoverView.vue:17`, `frontend/src/views/DiscoverView.vue:35-57`, `frontend/src/views/DiscoverView.vue:315`.

**Loading / empty / error.** `[observed]` a library-required message when there are no artists to base suggestions on; partial-failure notices when some shelves fail. Evidence: `frontend/src/views/DiscoverView.vue:36-44`, `frontend/src/views/DiscoverView.vue:392`.

**Main actions.** Search in the Finder; clear the search; refresh suggestions; open the Hidden modal; block/unblock an artist; open a suggestion. Evidence: `frontend/src/views/DiscoverHubView.vue:7`, `frontend/src/views/DiscoverView.vue:17`.

**Data sources (high level).** Discovery suggestions (Deezer; Spotify results while pending) and the library (to seed suggestions). Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`, `frontend/src/views/DiscoverView.vue:315`.

**Desktop vs mobile.** `[observed]` responsive shelves and grids. `[inferred]`. Evidence: `frontend/src/views/DiscoverView.vue:5-57`.

**Capabilities:** `CAP-12`, `CAP-06`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

## UI-FINDER-BROWSE — FinderBrowse

**Route:** `/discover/finder/browse` (name `FinderBrowse`), with `?artist=&album=&track=` (Deezer ids). Evidence: `frontend/src/router/index.js:117-125`.

**Access:** Any visitor. `[inferred]`.

**What it shows.**
- A path bar (back to the search, then the artist and the open album). Evidence: `frontend/src/views/FinderBrowseView.vue:5-31`.
- A three-column view: the artist, then the discography, then the open album's tracks, side by side on a wide screen. Evidence: `frontend/src/views/FinderBrowseView.vue:36`, `frontend/src/views/FinderBrowseView.vue:72`.
- Each open column has a drag/arrow-key grip on its right edge to resize it; a double click resets the width. Evidence: `frontend/src/views/FinderBrowseView.vue:48-59`, `frontend/src/views/FinderBrowseView.vue:57-58`.
- On the artist column: the artist identity, top songs (with covers), related artists; on the album column: the album's tracks; a release-type chip row; an album download action and a Deezer link. Evidence: `frontend/src/views/FinderBrowseView.vue:103-249`.

**Loading / empty / error.** `[observed]` each column has its own loading and error states (e.g. the artist column shows loading, then an error with its message, then a not-yet-selected state). Evidence: `frontend/src/views/FinderBrowseView.vue:168`, `frontend/src/views/FinderBrowseView.vue:182`, `frontend/src/views/FinderBrowseView.vue:191`, `frontend/src/views/FinderBrowseView.vue:201`.

**Main actions.** Move between artists without remounting the page (one path, columns update); resize/reset a column; download an album; open the Deezer link; play the picked popular track's album; pick a track from the album-queue list. Column widths are **not** persisted. Evidence: `frontend/src/views/FinderBrowseView.vue:48-59`, `frontend/src/router/index.js:117-125`.

**Data sources (high level).** Deezer artist / album / track data via the Finder. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

**Desktop vs mobile.** `[observed]` the multi-column layout is for wide screens; the resize grips are `hidden` below `lg`. On narrow screens the columns become a sequence (one column after another). Evidence: `frontend/src/views/FinderBrowseView.vue:36-59`.

**Capabilities:** `CAP-12`, `CAP-01`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

## UI-STATS — Stats

**Route:** `/stats` (name `Stats`). Evidence: `frontend/src/router/index.js:126-131`.

**Access:** The signed-in account's own statistics. `[inferred]` from the purpose statement ("the signed-in account's own"). Evidence: `frontend/src/router/index.js:126-131`.

**What it shows.**
- A header with a period segmented control (persisted locally, default 30) and recap-year cards linking to `UI-STATS-YEAR`. Evidence: `frontend/src/views/StatsView.vue:5`, `frontend/src/views/StatsView.vue:72-79`, `frontend/src/views/StatsView.vue:395`.
- Tiles (plays / time / songs / artists / downloads / disk), activity bars (plays + downloads), top lists (artists / songs / albums), genres, and a downloads section. Evidence: `frontend/src/views/StatsView.vue:113`, `frontend/src/views/StatsView.vue:134-135`, `frontend/src/views/StatsView.vue:261-264`, `frontend/src/views/StatsView.vue:300-301`, `frontend/src/views/StatsView.vue:435-568`.
- A "tracked since" note. Evidence: `frontend/src/views/StatsView.vue:350`.

**Loading / empty / error.** `[observed]` a "no play recorded yet" empty state that also notes downloads go back further. Evidence: `frontend/src/views/StatsView.vue:56`.

**Main actions.** Change period; clear statistics (a destructive delete of listens); open a year recap. Evidence: `frontend/src/views/StatsView.vue:72-79`, `frontend/src/views/StatsView.vue:364`.

**Data sources (high level).** `GET /api/stats`; clear via `DELETE /api/stats/listens`. Evidence: `frontend/src/views/StatsView.vue:364`, `.ai-context/reconstruction/functional-capabilities.md:191-194`.

**Desktop vs mobile.** `[observed]` the recap cards are one column on small screens and two columns at `md` when there are several years. Evidence: `frontend/src/views/StatsView.vue:72-79`.

**Capabilities:** `CAP-13`, `CAP-07` (play history). Evidence: `.ai-context/reconstruction/functional-capabilities.md:191-194`.

## UI-STATS-YEAR — StatsYear (Year recap)

**Route:** `/stats/year/:year` (name `StatsYear`). Evidence: `frontend/src/router/index.js:132-138`.

**Access:** The signed-in account's own year. `[inferred]`. Evidence: `frontend/src/router/index.js:132-138`.

**What it shows.** A back link to Stats, a year selector and (when there are plays) a share button; a minutes hero; tiles; top lists (with covers via bulk artist art); genres; a months bar chart; and highlights (busiest day, streak, first song, new artists). Evidence: `frontend/src/views/YearRecapView.vue:13-29`, `frontend/src/views/YearRecapView.vue:515`.

**Loading / empty / error.** `[observed]` a skeleton while loading and not yet having a report; a "no plays" empty state that lists other available years; an error line. Evidence: `frontend/src/views/YearRecapView.vue:13`, `frontend/src/views/YearRecapView.vue:57-70`.

**Main actions.** Pick a year; open the share modal, which renders a year card in the browser; switch format (story / square, persisted locally); share or save the image. Evidence: `frontend/src/views/YearRecapView.vue:13-29`, `frontend/src/views/YearRecapView.vue:824`.

**Data sources (high level).** `GET /api/stats/year`. Evidence: `frontend/src/views/YearRecapView.vue:515`, `.ai-context/reconstruction/functional-capabilities.md:191-194`.

**Desktop vs mobile.** `[observed]` the top-list area is a single column on small screens and three columns at `lg`; the share card has a story format sized for mobile. Evidence: `frontend/src/views/YearRecapView.vue:13-29`.

**Capabilities:** `CAP-13`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:191-194`.

## UI-PODCASTS — Podcasts

**Route:** `/podcasts` (name `Podcasts`). Evidence: `frontend/src/router/index.js:139-143`.

**Access:** Any visitor. `[inferred]`.

**What it shows.**
- An add panel: find by name, or resolve a URL / Navi feed, then a preview card with retention and interval selects and a Subscribe button (or an "already subscribed" note). Evidence: `frontend/src/views/PodcastsView.vue:5`, `frontend/src/views/PodcastsView.vue:77-135`, `frontend/src/views/PodcastsView.vue:275-290`.
- A grid of subscribed shows (media tiles) whose downloaded episodes play into the player's podcast context. Evidence: `frontend/src/views/PodcastsView.vue:157`, `frontend/src/views/PodcastsView.vue:168`.

**Loading / empty / error.** `[observed]` a find-error line; a search-results list before preview; empty state when no shows. Evidence: `frontend/src/views/PodcastsView.vue:157`, `frontend/src/views/PodcastsView.vue:251`.

**Main actions.** Search by name; resolve a URL/feed; pick a result; set retention and interval; subscribe; play downloaded episodes. Default retention is "all" and default interval 360. Evidence: `frontend/src/views/PodcastsView.vue:216-230`, `frontend/src/views/PodcastsView.vue:251-290`.

**Data sources (high level).** `searchPodcasts`, `resolvePodcast`, `listPodcastEpisodes`. Evidence: `frontend/src/views/PodcastsView.vue:251`, `frontend/src/views/PodcastsView.vue:275`, `frontend/src/views/PodcastsView.vue:308`.

**Desktop vs mobile.** `[observed]` the add form is a column on small screens and a row from `sm`. Evidence: `frontend/src/views/PodcastsView.vue:5-30`.

**Capabilities:** `CAP-13`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:191-194`.

## UI-PODCAST-SHOW — PodcastShow

**Route:** `/podcasts/show` (name `PodcastShow`), reached with `?id=`. Evidence: `frontend/src/router/index.js:144-148`.

**Access:** Any visitor. `[inferred]`.

**What it shows.** A detail-state wrapper around a collection hero (play downloaded episodes, retention select, enabled switch, and an unsubscribe menu offering to keep files or remove them), then the episode list with per-episode play/download, resume position, a played mark and a per-episode menu. Evidence: `frontend/src/views/PodcastShowView.vue:3-119`, `frontend/src/views/PodcastShowView.vue:189`.

**Loading / empty / error.** `[observed]` the detail-state component covers loading / found / missing; an empty state when the show has no episodes. Evidence: `frontend/src/views/PodcastShowView.vue:3`, `frontend/src/views/PodcastShowView.vue:49`.

**Main actions.** Play the show; change retention; toggle enabled; unsubscribe (keep or remove files); play/download an episode; resume; mark played. Evidence: `frontend/src/views/PodcastShowView.vue:9-40`, `frontend/src/views/PodcastShowView.vue:189`.

**Data sources (high level).** `listPodcastEpisodes`, `downloadPodcastEpisode`, `deletePodcastEpisode`, `setPodcastPlayback`. Evidence: `frontend/src/views/PodcastShowView.vue:189`.

**Desktop vs mobile.** `[observed]` responsive hero and episode rows. `[inferred]`. Evidence: `frontend/src/views/PodcastShowView.vue:3-119`.

**Capabilities:** `CAP-13`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:191-194`.

## UI-CHARTS — Charts

**Route:** `/charts/:tab(tracks|albums|artists|playlists)?` (name `Charts`); the last-used tab is remembered locally. Evidence: `frontend/src/router/index.js:149-155`, `frontend/src/views/ChartsView.vue:121`.

**Access:** Any visitor. `[inferred]`.

**What it shows.** A header, a tab bar (tracks / albums / artists / playlists), and either a track down/play list (tracks tab) or a grid of chart tiles (the release tabs). Evidence: `frontend/src/views/ChartsView.vue:5`, `frontend/src/views/ChartsView.vue:34-68`, `frontend/src/views/ChartsView.vue:121`.

**Loading / empty / error.** `[observed]` separate loading, empty and error empty-states. Evidence: `frontend/src/views/ChartsView.vue:34-68`.

**Main actions.** Switch tab; play / download chart entries. Evidence: `frontend/src/views/ChartsView.vue:34-68`.

**Data sources (high level).** Deezer trending charts. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

**Desktop vs mobile.** `[observed]` a responsive tile grid. `[inferred]`. Evidence: `frontend/src/views/ChartsView.vue:34-68`.

**Capabilities:** `CAP-12`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

## UI-SIMILAR — Similar

**Route:** `/similar` (name `Similar`), reached with `?artist=&track=`. Evidence: `frontend/src/router/index.js:156-161`.

**Access:** Any visitor. `[inferred]`.

**What it shows.** Artist and track inputs, then a list of similar tracks. Query values fill the inputs and trigger a search on arrival. Evidence: `frontend/src/views/SimilarView.vue:15-25`, `frontend/src/views/SimilarView.vue:126-141`.

**Loading / empty / error.** `[observed]` loading, an empty/no-results state, and a tips state when no inputs are given. Evidence: `frontend/src/views/SimilarView.vue:36-47`.

**Main actions.** Type artist/track and submit (updates the query, then searches); scroll for more (an intersection observer calls `loadMore`); playing to the end of the current batch extends the list. Evidence: `frontend/src/views/SimilarView.vue:155-165`, `frontend/src/views/SimilarView.vue:176-179`, `frontend/src/views/SimilarView.vue:221`.

**Data sources (high level).** Similar tracks via YouTube Music's radio mix. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

**Desktop vs mobile.** `[observed]` the two inputs sit side by side on wider screens and stack on narrow; the results list scrolls infinitely. Evidence: `frontend/src/views/SimilarView.vue:15-25`.

**Capabilities:** `CAP-12`, `CAP-02`. Evidence: `.ai-context/reconstruction/functional-capabilities.md:186-189`.

## UI-SETTINGS — Settings

**Route:** `/settings/:section?` (name `Settings`); an unknown section falls back to `general`. Evidence: `frontend/src/router/index.js:167-171`, `frontend/src/views/SettingsView.vue:1788-1793`.

**Access:** Role-dependent. Non-admin (`user`) sees General, Apps and About; the server sections are admin-only. With authentication disabled the visible sections change accordingly. Evidence: `frontend/src/views/SettingsView.vue:1728-1786`, `frontend/src/views/SettingsView.vue:50-51`, `frontend/src/views/SettingsView.vue:1348-1355`.

**Sections.** `general`, `sources`, `files`, `tags`, `navidrome`, `library`, `users`, `activity`, `notifications`, `server`, `apps` (marked experimental), `about`. Evidence: `frontend/src/views/SettingsView.vue:1734-1782`.

**What it shows.**
- A settings search box (when loaded) that opens a section and scrolls to / highlights a matching setting. Evidence: `frontend/src/views/SettingsView.vue:6-10`, `frontend/src/views/SettingsView.vue:1800-1821`.
- A section navigation (sticky on wide screens) with experimental badges. Evidence: `frontend/src/views/SettingsView.vue:15-39`.
- The selected section's groups and rows (toggles, segmented controls, inputs, selects, path pickers, connection tests). A few sections are lazy-loaded behind a skeleton. Evidence: `frontend/src/views/SettingsView.vue:41`, `frontend/src/views/SettingsView.vue:1628-1648`.
- Examples of contents: sources (provider order, slskd, Deemix, yt-dlp cookies), files (format/bitrate, template, organization, M3U, music videos, pacing), tags (cover art, lyrics, ids), navidrome, library (per-user library, reconcile, external library), users (users + hidden library), activity, notifications, server (port, backups), apps, about (version, update, diagnostics export, support links). Evidence: `frontend/src/views/SettingsView.vue:199-363`, `frontend/src/views/SettingsView.vue:366-975`, `frontend/src/views/SettingsView.vue:979-1127`, `frontend/src/views/SettingsView.vue:1128-1245`, `frontend/src/views/SettingsView.vue:1248-1345`, `frontend/src/views/SettingsView.vue:1348-1375`, `frontend/src/views/SettingsView.vue:1378-1519`.

**Loading / empty / error.** `[observed]` a panel skeleton while the settings manager has not loaded; a required-field error on inputs; a save-error message in the save bar. Evidence: `frontend/src/views/SettingsView.vue:41`, `frontend/src/views/SettingsView.vue:1840-1842`, `frontend/src/views/SettingsView.vue:1536-1541`.

**Main actions.** Navigate sections; search for a setting; toggle/enter values; save (with a sticky save bar that appears only when there are unsaved changes or a save error); discard; run library reconcile; open the shortcuts dialog; leave the page (a confirmation when there are unsaved changes). Evidence: `frontend/src/views/SettingsView.vue:1524-1557`, `frontend/src/views/SettingsView.vue:1883-1893`, `frontend/src/views/SettingsView.vue:1903-1934`, `frontend/src/views/SettingsView.vue:1936-1946`.

**Data sources (high level).** The settings manager (load/save of the server's settings.json) plus account, theme, player preferences, and the update check. Evidence: `frontend/src/views/SettingsView.vue:1608-1625`, `.ai-context/reconstruction/functional-capabilities.md:157-168`.

**Desktop vs mobile.** `[observed]` the section navigation is a horizontal scroll strip on small screens and a sticky vertical sidebar at `lg`; the save bar floats above the player with a larger bottom offset when a track is playing. Evidence: `frontend/src/views/SettingsView.vue:15-39`, `frontend/src/views/SettingsView.vue:1526-1533`.

**Capabilities:** `CAP-10` (accounts/settings), `CAP-05` (tags/naming), `CAP-14` (backups/diagnostics), `CAP-06` (reconcile). Evidence: `.ai-context/reconstruction/functional-capabilities.md:78-92`, `.ai-context/reconstruction/functional-capabilities.md:96-108`, `.ai-context/reconstruction/functional-capabilities.md:157-168`, `.ai-context/reconstruction/functional-capabilities.md:196-200`.

---

## Compatibility & deviations

- **Route stability.** The rebuilt system MUST keep every path and route name in the registry above resolvable, including the redirect-only routes, so existing bookmarks and the PWA start URL continue to work. Evidence: `frontend/src/router/index.js:172-175`.
- **Same-path navigation.** Opening/closing the now-playing overlay (`?np=1`) on the Home route MUST NOT move the page or remount it; scroll restoration applies only when the path changes. Evidence: `frontend/src/router/index.js:181-185`.
- **Mounted state across tabs.** The Queue and Monitor screens MUST keep their mounted state (and typed input) across tab switches, expressed in the original as a `viewKey` meta. Evidence: `frontend/src/router/index.js:32`, `frontend/src/router/index.js:106`.
- **Tab/param constraints.** The Queue tab MUST be one of `active|queued|done|failed|missing|all`; the Library tab one of `tracks|albums|artists|playlists|videos`; the Charts tab one of `tracks|albums|artists|playlists`; the Monitor tab one of `playlists|artists|wanted`; the watch id MUST be numeric. Evidence: `frontend/src/router/index.js:5-6`, `frontend/src/router/index.js:28-34`, `frontend/src/router/index.js:62-66`, `frontend/src/router/index.js:96-108`, `frontend/src/router/index.js:149-155`.
- **Admin gating is server-side authoritative.** The SPA hides or locks admin-only screens (Storage, Trash, Maintenance) and admin-only controls, but the rebuild MUST enforce the same authorization on the server, not rely on the client gate. Evidence: `frontend/src/views/MaintenanceView.vue:23-24`, `frontend/src/views/StorageView.vue:20-21`, `frontend/src/views/TrashView.vue:24-28`, `.ai-context/reconstruction/product-overview.md:25-27`.
- **Persisted UI state.** Several screens persist view preferences locally (tab, sort, view mode, period, table layout, failed-by-source, secret card format). A faithful rebuild SHOULD preserve equivalent persistence so the experience survives reloads. Evidence: `frontend/src/views/LibraryView.vue:392`, `frontend/src/views/ChartsView.vue:121`, `frontend/src/views/MonitorView.vue:1059`, `frontend/src/views/StatsView.vue:395`, `frontend/src/views/WatchView.vue:451`, `frontend/src/views/SettingsView.vue:612-613`, `frontend/src/views/YearRecapView.vue:824`.
- **Deviations to watch.** The `apps` settings section is explicitly marked experimental in the UI. Evidence: `frontend/src/views/SettingsView.vue:1776-1781`. Old 2.x paths (`/download`, `/player`) are retained only as redirects. Evidence: `frontend/src/router/index.js:172-174`.

## Open questions

- `Q-1` — Are anonymous visitors allowed to open every non-admin screen, or does the deployment require sign-in for some (e.g. Stats, Podcasts)? The client shows no gate; the server's rules are the authority. `unknown`.
- `Q-2` — For `UI-HOME`, exactly when does the right-hand panel switch between "active downloads" and "library stats", and what is shown when neither applies? `unknown`.
- `Q-3` — Does `UI-STATS` / `UI-STATS-YEAR` scope to the signed-in account only, or can admins view others? The routes are described as the account's own; the server contract was not read here. `unknown`.
- `Q-4` — `UI-TOP-SONGS` and `UI-CHARTS` mobile layouts beyond the shared responsive container were not confirmed line-by-line. `unknown`.
- `Q-5` — Which exact persisted-UI keys are considered part of the compatibility contract versus incidental implementation detail? `unknown`.
- `Q-6` — The `apps` (AppsSettings) section's real capabilities are marked experimental; its final scope is `unknown`. Evidence: `frontend/src/views/SettingsView.vue:1776-1781`.
- `Q-7` — Whether the Finder's column widths are intentionally non-persisted (observed) is a deliberate design choice or a gap. Evidence: `frontend/src/views/FinderBrowseView.vue:48-59`.

## Evidence index

All paths are relative to the repository root `/Users/daisoncarino/Projects/downtify`.

Routing (all screens): `frontend/src/router/index.js:1-188`.

Screen sources:

- `UI-HOME`: `frontend/src/views/HomeView.vue`
- `UI-SEARCH`: `frontend/src/views/SearchView.vue`
- `UI-LINK`: `frontend/src/views/LinkView.vue`
- `UI-TOP-SONGS`: `frontend/src/views/TopSongsView.vue`
- `UI-QUEUE`: `frontend/src/views/QueueView.vue`
- `UI-MAINTENANCE`: `frontend/src/views/MaintenanceView.vue`
- `UI-LIBRARY`: `frontend/src/views/LibraryView.vue`
- `UI-LIBRARY-STORAGE`: `frontend/src/views/StorageView.vue`
- `UI-LIBRARY-TRASH`: `frontend/src/views/TrashView.vue`
- `UI-ALBUM`: `frontend/src/views/AlbumView.vue`
- `UI-ARTIST`: `frontend/src/views/ArtistView.vue`
- `UI-PLAYLIST`: `frontend/src/views/PlaylistView.vue`
- `UI-MONITOR`: `frontend/src/views/MonitorView.vue`
- `UI-MONITOR-WATCH`: `frontend/src/views/WatchView.vue`
- `UI-DISCOVER`: `frontend/src/views/DiscoverHubView.vue`, `frontend/src/views/DiscoverView.vue`
- `UI-FINDER-BROWSE`: `frontend/src/views/FinderBrowseView.vue`
- `UI-STATS`: `frontend/src/views/StatsView.vue`
- `UI-STATS-YEAR`: `frontend/src/views/YearRecapView.vue`
- `UI-PODCASTS`: `frontend/src/views/PodcastsView.vue`
- `UI-PODCAST-SHOW`: `frontend/src/views/PodcastShowView.vue`
- `UI-CHARTS`: `frontend/src/views/ChartsView.vue`
- `UI-SIMILAR`: `frontend/src/views/SimilarView.vue`
- `UI-SETTINGS`: `frontend/src/views/SettingsView.vue`

Cross-referenced capability documents: `.ai-context/reconstruction/product-overview.md`, `.ai-context/reconstruction/functional-capabilities.md`.

`Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify`
