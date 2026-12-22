# Web Frontend — index

> **Purpose.** This is the stable entry point for the rebuilt **web UI**. It
> describes the bundled single-page application as user-visible behaviour — the
> shell, navigation, the desktop and mobile layouts, every screen, the player,
> the browser-side state and the shared interaction vocabulary — so a rebuild
> team can recreate the interface without the source. The backend contracts it
> calls live in [api-contracts.md](api-contracts.md) and `api-contracts/`.

> **Scope change.** The original reconstruction `index.md` declared the Vue
> `frontend/` out of scope. That exclusion is lifted here: this folder documents
> the SPA itself. Only the compiled static bundle is served by the backend; the
> UI is a first-class deliverable of the rebuild.

## What the web app is (observed)

- A **Vue 3 single-page application** built with Vite, mounted into `#app`, with
  routing by `vue-router` in history mode. Evidence: `frontend/src/main.js`,
  `frontend/src/router/index.js:1`, `frontend/index.html:24-25`.
- **Size:** ~225 Vue components, 24 view sources, ~60 module-level store files
  (`frontend/src/model/`) and ~96 helper clients (`frontend/src/lib/`).
- **State model:** no Pinia/Vuex — state is module-level reactive singletons in
  `frontend/src/model/`, with one central HTTP client and small thin wrappers.
  See `web-frontend/07-client-state-and-api.md` (recorded as `UIS-700`, `UIS-723`).
- **Localisation:** 14 locale bundles under `frontend/src/i18n/locales/`, mounted
  after the saved language loads so the first paint is already translated.
  Evidence: `frontend/src/main.js:8-11`.
- **Installable / PWA:** a `standalone` web-app manifest, Apple standalone metas
  and a `#1ad05c` theme colour. Evidence: `frontend/index.html:9-19`,
  `frontend/public/manifest.json`.
- **Two pages:** the main app and a separate projected **karaoke** page
  (`frontend/karaoke.html`, `frontend/src/karaoke.js`) that never loads the player.
- **Desktop and mobile are distinct compositions**, not one responsive layout:
  the sidebar/bottom-nav switch, mini-player and Now playing all change shape at
  the `md` breakpoint. Documented in `03-desktop-layout.md` and `04-mobile-layout.md`.

## Sub-documents in this folder

| # | Sub-document | Covers | ID ranges |
| --- | --- | --- | --- |
| 01 | [Application shell](web-frontend/01-application-shell.md) | Persistent frame: top bar, side nav, bottom nav, mini-player placement, route progress, safe-area, theme, manifest | `UI-100`, `UIC-101…114`, `UIX-101` |
| 02 | [Navigation and routing](web-frontend/02-navigation-and-routing.md) | Full route table, redirects/legacy paths, scroll behaviour, lazy load/prefetch, tabbed screens, auth gate, `?np=1`/`?panel=` | `UIR-200…222` |
| 03 | [Desktop layout](web-frontend/03-desktop-layout.md) | Content column, page header/hero, tile grid / media list / track table, selection bar, desktop mini-player & Now playing | `UI-300…`, `UIC-303…` |
| 04 | [Mobile layout](web-frontend/04-mobile-layout.md) | Phone shell, bottom tab bar + "More" sheet, docked mini-player, full-screen Now playing, touch, PWA launch | `UI-400…`, `UIC-401…`, `UIX-410` |
| 05 | [Screens inventory](web-frontend/05-screens-inventory.md) | One section per screen (23 screens + redirects): route, access, loading/empty/error, actions, desktop↔mobile | `UI-HOME … UI-SETTINGS` |
| 06 | [Player and Now playing](web-frontend/06-player-and-now-playing.md) | Playback contract, mini-player, Now playing panel, up-next, seek/waveform, lyrics, EQ, like, volume, karaoke, sync/hand-off | `UIP-600…`, `UIC-620…`, `UIX-614` |
| 07 | [Client state and API](web-frontend/07-client-state-and-api.md) | Where state lives (stores/persist/URL/server-cache), session & token, `/api/ws` use, loading/error/retry, module→route-family map | `UIS-700…723` |
| 08 | [Interaction patterns](web-frontend/08-interaction-patterns.md) | Shared primitives (modal/dialog/toast/menu/tabs/…), global search, shortcuts, What's-new, sign-in, placement/flip, motion, i18n | `UIX-800…822`, `UIC-830` |

## Desktop vs mobile at a glance

| Aspect | Desktop (`md` and up) | Mobile (below `md`) |
| --- | --- | --- |
| Primary navigation | Persistent left **side nav** (resizable/collapsible) | **Bottom tab bar** + "More" sheet |
| Mini-player | Dockable/resizable player bar | Compact docked bar above the tab bar |
| Now playing | Side/modal overlay | Full-screen **bottom-sheet** overlay |
| Collection views | Tile grid / media list / track table | Single-column, tap-to-play |
| Multi-device sync / queue | Full controls inline | Condensed into the overlay |

Detail and evidence: `01-application-shell.md`, `03-desktop-layout.md`,
`04-mobile-layout.md`.

## Stable-ID registry (this folder)

| Prefix | Meaning | Owner sub-document(s) |
| --- | --- | --- |
| `UI-*` | Screen / screen-group | 01, 03, 04, 05 |
| `UIR-*` | Route | 02 |
| `UIC-*` | Shell layout / component behaviour | 01, 03, 04, 06, 08 |
| `UIP-*` | Player behaviour | 06 |
| `UIS-*` | Client state store / API-client module | 07 |
| `UIX-*` | Interaction pattern | 01, 04, 06, 08 |

## Compatibility and deviations

- Route paths and **route names** are a deep-link/PWA contract; the rebuild MUST
  keep them (including the legacy 2.x redirects `/download`, `/player`,
  `/settings/doctor`). See `02-navigation-and-routing.md`.
- The frontend has **no component store library**; a rebuilt UI MAY choose a
  store library, but MUST reproduce the observable persistence (localStorage
  keys, URL/query state). See `07-client-state-and-api.md`.
- No global touch gestures (swipe-to-navigate/dismiss, pull-to-refresh) were
  found; only the Finder scroll-snap strip, the lyrics-panel `touchmove`, the
  maintenance settle-abort listeners and the audio-unlock `touchend`. Recorded as
  `unknown, checked frontend/src` in `04-mobile-layout.md`.

## Open questions

- **Q-1** The exact pixel breakpoint — sources describe `md`/`48rem`/`900px` in
  different places; a rebuild MUST match the *behaviour switch*, not a guessed
  number. See `04-mobile-layout.md`.
- **Q-2** Which of the 14 locale bundles are complete vs partial was not audited;
  i18n fallback behaviour is documented at the mechanism level only.
- **Q-3** Animation/motion timings are recorded as tokens; per-interaction
  durations that are not tokenised are `unknown, see frontend/src/styles/motion.css`.

## Evidence index

Folder-level evidence: `frontend/index.html`, `frontend/src/main.js`,
`frontend/src/router/index.js`, `frontend/src/config.js`, `frontend/src/model/*`,
`frontend/src/lib/*`, `frontend/src/components/*`. Per-topic evidence is listed in
each sub-document. Classification: observed, inferred.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify.
