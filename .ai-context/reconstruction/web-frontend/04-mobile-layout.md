# Web Frontend — 04 · Mobile Layout

## Purpose

This document describes how the app behaves on a **phone** (below the `md` breakpoint, and
especially as an installed PWA): the bottom tab bar and its "More" sheet that replace the
sidebar, the docked mini-player above it, the full-screen Now playing overlay that slides up
from the bottom, the touch interactions, the safe-area handling and the standalone-launch
metas. The rebuild team needs it because the phone is a first-class target (the manifest is
`standalone`/`portrait`) and its layout is not merely a narrower desktop: whole pieces move,
hide, or are replaced.

## Scope

**Covers**
- The phone shell composition and the mobile top bar.
- The bottom tab bar and the "More" sheet.
- The mobile mini-player placement, size and control set.
- The mobile Now playing overlay (its bottom-sheet entry and single-pane body).
- Mobile substitutes for desktop chrome (maintenance section chips, the Finder column
  swipe view).
- Touch interactions, safe-area insets and the standalone-launch (PWA) behaviour.
- What is hidden or replaced on mobile versus desktop, and at which breakpoint.

**Does not cover**
- The desktop layouts — see `03-desktop-layout.md`.
- Route/navigation mechanics — see `02-navigation-and-routing.md`.
- The shared shell behaviour described once in `01-application-shell.md` (safe-area, theme,
  manifest) — referenced here, not repeated.

## Stable IDs

| ID | Kind | Meaning |
| --- | --- | --- |
| `UI-400` | Screen | Phone shell composition |
| `UIC-401` | Component | Bottom tab bar |
| `UIC-402` | Component | "More" sheet |
| `UIC-403` | Component | Mobile mini-player |
| `UIC-404` | Component | Mobile Now playing overlay |
| `UIC-405` | Behaviour | Mobile top bar |
| `UIC-406` | Behaviour | Mobile page substitutions (section chips, panel pills) |
| `UIC-407` | Behaviour | Finder column swipe view (mobile) |
| `UIC-408` | Behaviour | Standalone / PWA launch on mobile |
| `UIC-409` | Behaviour | Mobile viewport and browser chrome |
| `UIX-410` | Interaction | Touch interactions (tap-to-play, audio unlock) |
| `UIX-411` | Interaction | Gestures found and not found |
| `UIC-412` | Reference | What moves/hides on mobile vs desktop |

## Body

### Phone shell composition (`UI-400`)

Below `md` the shell keeps the same vertical content column (top bar → page → mini-player)
but the left sidebar is gone: the side nav is hidden and a **fixed bottom tab bar** takes
its place. The content column reserves a spacer equal to the tab bar's height
(`4.75rem` + bottom safe-area) so the last of the page is never hidden behind the bar.
Evidence: frontend/src/components/shell/AppShell.vue:5,28,30 (observed).

The page content is full-width with the phone's own padding (`px-4`, `pt-6`), within the
same `max-w-[1680px]` container as desktop but never reaching that width.
Evidence: frontend/src/views/LibraryView.vue:2-4 (observed).

### Mobile top bar (`UIC-405`)

On the phone the top bar is a `64px` row (`h-16`, `md:h-[72px]` from `md`) whose contents
differ from desktop:
- A **logo link to Home**, shown **only below `md`** (`md:hidden`) — it is the phone's only
  top-bar navigation back to the start.
- The **back/forward** buttons are hidden below `md`.
- The **global search box** stretches across the row (`flex-1`); it behaves exactly as on
  desktop (route-synced, link vs query detection; see `02-navigation-and-routing.md`).
- The **keyboard-shortcuts** button is hidden below `lg`; the **theme toggle** is hidden
  below `sm` (so on the narrowest phones the theme is switched from the "More" sheet
  instead).
- The **devices / hand-off** control is always present (self-hiding when there is nothing to
  show).
Evidence: frontend/src/components/shell/TopBar.vue:8-49 (observed);
frontend/src/components/shell/BottomNav.vue:116-134 (observed).

### Bottom tab bar (`UIC-401`)

Below `md`, a fixed bar at the bottom of the viewport holds **four primary tabs** — Home,
Search, Library, Queue — followed by a **"More" button**. Each tab shows a 22 px icon above
a 10 px label; the active tab's icon is tinted with the accent colour and its label is
bolder.
Evidence: frontend/src/components/shell/BottomNav.vue:6-40,183-198,230-232 (observed).

The bar is translucent (blurred, top border) and is `4.75rem` tall plus the bottom
safe-area inset as padding. The Queue tab carries the same **pending-count badge** as the
sidebar (queued + downloading), grey when the queue is paused/in focus and accent otherwise,
with a title explaining the state. The Search, Library and their sub-pages are also marked
active through the same `match` lists as the sidebar (Search covers Link/TopSongs; Library
covers Album/Artist/Playlist).
Evidence: frontend/src/components/shell/BottomNav.vue:2-6,25-39,183-198 (observed);
frontend/src/components/shell/navState.js:5-12 (observed).

The "More" button shows a small accent dot when an update is available and is marked active
whenever any of the "More" destinations is the current page.
Evidence: frontend/src/components/shell/BottomNav.vue:41-62,234 (observed).

### "More" sheet (`UIC-402`)

Tapping "More" opens a **bottom sheet** (only below `md`), anchored to the bottom, with a
grab handle at the top and bottom padding for the safe area. It slides up and its backdrop
fades in (a modal-edge transition, fast ≈300 ms with reduced motion).
Evidence: frontend/src/components/shell/BottomNav.vue:65-76 (observed);
frontend/src/components/shell/BottomNav.vue:179 (observed).

Contents, in order: an **update** link (when available), then **Discover, Stats, Monitor,
Podcasts, Charts, Similar, Maintenance (admins only), Settings**, then a **theme toggle**
row (label switches between the resolved-to-light and to-light text) and a **sign-out** row
(when signed in and auth enabled) showing the username. Tapping a link closes the sheet;
navigating anywhere (any path change) also closes it.
Evidence: frontend/src/components/shell/BottomNav.vue:77-155,226-239 (observed).

The Maintenance row shows the same running/waiting job count badge as the sidebar.
Evidence: frontend/src/components/shell/BottomNav.vue:105-109 (observed).

### Mobile mini-player (`UIC-403`)

On the phone the mini-player is a **`64px`-tall** floating glass bar docked just above the
bottom tab bar (`bottom-[calc(5.25rem+env(safe-area-inset-bottom))]`, `mx-2`), narrower
radius/padding than desktop. It is placed in the content column (so it lines up with the
page), and it only shows while a track is loaded and Now playing is closed.
Evidence: frontend/src/components/shell/AppShell.vue:25-27 (observed);
frontend/src/components/shell/MiniPlayer.vue:5,8,348 (observed).

Phone differences from the desktop bar:
- **Progress** is a thin **hairline** across the bar's bottom edge (animated from the smooth
  clock only while it is the one on screen), because the desktop seek bar below the bar is
  `hidden md:block` and absent on the phone.
- There is **no utility section** on the phone (`md:flex`); the row ends with an optional
  close (X) button and a **"More" menu** into which the controls that do not fit move.
- The **heart** (like) button sits *beside* the button that opens Now playing (not inside
  it), so tapping the heart never opens the overlay.
- Controls are chosen by a size plan for phones; the play button is the standard inline
  control (the desktop black circle is `md:` only).
Evidence: frontend/src/components/shell/MiniPlayer.vue:13-19,162-176,193-195,21-72,112-119,453-463,491-499 (observed).

A **transition** swaps the title text as the track changes, and the bar animates in/out as a
floating bar.
Evidence: frontend/src/components/shell/MiniPlayer.vue:2,43-64 (observed).

### Mobile Now playing overlay (`UIC-404`)

Now playing (`?np=1`) is a full-screen overlay on the phone too, but its **entry animation
is a bottom-sheet slide**: below 48 rem (768 px) it comes up from `translateY(100%)` with a
drawer ease (and leaves downward), while from `md` up it fades and rises. The overlay pads
for the top and bottom safe-area insets.
Evidence: frontend/src/styles/motion.css:304-316 (observed);
frontend/src/components/shell/NowPlaying.vue:24-30 (observed).

The body is a **single centred column**: the large cover (which shrinks slightly when
paused), the title/artist block, a like button and a "more" menu. When a **side panel is
open on the phone** (`mobilePanel`), the panel **replaces the artwork** (the artwork block
is `max-lg:hidden`) rather than sitting beside it — there is no room for both.
Evidence: frontend/src/components/shell/NowPlaying.vue:181-265,685 (observed).

The phone picks the panel with a row of **pills** in the footer's "phone extras" area
(shown only below `lg`), each a rounded button with an icon and a label; tapping the open
one again closes it. Labels collapse to icons on the narrowest phones (below `xs` = 400 px
for the open one; below `md` for the rest). The phone extras row also carries the podcast
speed and sleep-timer menus.
Evidence: frontend/src/components/shell/NowPlaying.vue:484-555,706-713 (observed).

The transport row is a wide, `lg:hidden` layout: podcast skip-back/forward (15 s / 30 s)
replace the similar and repeat buttons for podcasts, and the control row is spread across
the width rather than centred.
Evidence: frontend/src/components/shell/NowPlaying.vue:315-436 (observed).

The karaoke panel takes the whole phone screen (the playing track moves into the header).
Evidence: frontend/src/components/shell/NowPlaying.vue:44-71,99-114,253-258 (observed).

### Mobile page substitutions (`UIC-406`)

**Maintenance section chips.** The sidebar's Maintenance sub-entries do not fit in the
bottom nav, so below `xl` the Maintenance page shows a **horizontally scrolling row of
chips** (one per sub-section) that navigate to the section's `#hash` and mark the current
section; a chip with a running/waiting job shows a small accent dot.
Evidence: frontend/src/components/maintenance/SectionChips.vue:2-27 (observed);
frontend/src/components/maintenance/SectionChips.vue:31-38 (observed).

**Library tabs.** The Library's five tabs are a horizontally scrollable tab strip on the
phone; the toolbar (filter, format chips, sort, grid/list toggle) wraps to fit the narrow
width, and the tile grid drops to 2–3 columns (see `UIC-412`).
Evidence: frontend/src/views/LibraryView.vue:47,53-97,120-139 (observed).

### Finder column swipe view (`UIC-407`)

The Discover Finder browser is a three-column "Finder" view on desktop. Below `lg`
(`min-width: 1024px` for the wide form) the columns are placed **side by side in a
horizontally scrollable, scroll-snap container** — one full column at a time, a **swipe
apart** — with a fixed tall height (`calc(100dvh - 17rem)`, min 480 px). The desktop
column-resize grips are hidden below `lg` (`lg:flex`), and column re-selection scrolls the
target column into the middle of the strip (never scrolling the page).
Evidence: frontend/src/views/FinderBrowseView.vue:37-93,664 (observed);
frontend/src/views/FinderBrowseView.vue:846-857 (observed).

### Touch interactions (`UIX-410`)

- **Tap a track row to play.** `TrackList` reads `window.matchMedia('(pointer: coarse)')`:
  on a coarse pointer, a single tap plays the row (there is no double-click on touch). On a
  fine pointer, single clicks do not play — double-click does (desktop behaviour).
- **Tap a tile's play button** to play a collection; the tile link opens the item.
- **Audio unlock.** Because browsers refuse sound before a user gesture, the first
  `pointerdown` / `keydown` / `touchend` anywhere in the page silently "unlocks" the audio
  element (and the equalizer's audio context), so a device told by another device to start
  sounding is not refused.
- **Drag tracks** (from a track list) onto a playlist target; drop targets highlight.
Evidence: frontend/src/components/library/TrackList.vue:410-419 (observed);
frontend/src/lib/audioUnlock.js:1-67 (observed);
frontend/src/index.css:42-49 (observed).

### Gestures found and not found (`UIX-411`)

**Found:**
- Horizontal **column swipe** in the Finder browse strip (scroll-snap) below `lg` — see
  `UIC-407`.
- **Lyrics panel scroll** in the lyrics panel (`@touchmove.passive="userScrolled"`).
- The Now playing overlay **closes on the browser/phone back gesture** because it is driven
  by the `?np=1` history entry (see `02-navigation-and-routing.md`, `UIX-250`).
Evidence: frontend/src/views/FinderBrowseView.vue:37-93 (observed);
frontend/src/components/player/LyricsPanel.vue:114-115,333 (observed) — `@touchmove.passive`;
frontend/src/model/ui.js:90-118 (observed).

**Not found:** a global **swipe-to-navigate**, **swipe-to-dismiss the mini-player**, or
**pull-to-refresh** gesture. No implementation of these was observed; unknown, checked
`frontend/src/components/shell/*.vue`, `frontend/src/components/shell/*.js`,
`frontend/src/views/*.vue`, `frontend/src/lib/*.js`, `frontend/src/__tests__/*`. (The only
touch listeners found are the lyrics panel's touchmove, the Finder strip's built-in scroll,
the Maintenance settle-abort listeners, and the audio-unlock `touchend`.)

### Standalone / PWA launch (`UIC-408`)

The web-app manifest declares `display: standalone`, `orientation: portrait`, start URL `/`,
scope `/`, background `#181818`, theme `#1ad05c`, and a full set of maskable icons
(16 px–1024 px). Because iOS ignores the manifest's `display` and `theme-color`, the
document also ships Apple-specific metas (`apple-mobile-web-app-capable`,
`black-translucent` status bar, title "Downtify"). The running app updates the
`<meta name="theme-color">` to the resolved theme's background, so the browser bar matches.
Evidence: frontend/public/manifest.json:2-181 (observed);
frontend/index.html:5-19 (observed);
frontend/src/model/theme.js:12 (observed).

**Safe-area insets** are applied to the bottom nav's padding, the mobile mini-player's
bottom offset and the reserved spacer, and the Now playing overlay (top and bottom). See
`01-application-shell.md` (`UIC-111`) for the shared rule.
Evidence: frontend/src/components/shell/BottomNav.vue:3 (observed);
frontend/src/components/shell/AppShell.vue:26,28 (observed);
frontend/src/components/shell/NowPlaying.vue:24-30 (observed).

### Mobile viewport and browser chrome (`UIC-409`)

The viewport meta sets `width=device-width, initial-scale=1.0`. The document ships
`color-scheme: dark` and a default `theme-color`, so the phone's browser chrome is dark by
default and then follows the chosen theme. Heights use the dynamic viewport unit
(`min-h-dvh`, `100dvh`) so the layout adapts as the mobile browser bar shows/hides.
Evidence: frontend/index.html:10-11 (observed);
frontend/src/components/shell/AppShell.vue:3 (observed);
frontend/src/views/FinderBrowseView.vue:52-53 (observed).

### Scroll restoration on mobile (`UIX-413`)

Scroll on navigation follows the same router rule as desktop (see
`02-navigation-and-routing.md`, `UIC-231`): a same-path query/hash change (opening/closing
the `?np=1` overlay) leaves the position untouched, back/forward restores the saved position
(including the phone's back gesture), and a path change scrolls to the top.
Evidence: frontend/src/router/index.js:181-185 (observed).

### What moves/hides on mobile vs desktop (`UIC-412`)

| Concern | Breakpoint | Mobile (below) | Desktop (at/above) |
| --- | --- | --- | --- |
| Navigation | `md` | Bottom tab bar + "More" sheet | Persistent side nav |
| Top-bar logo link | `md` | Shown | Hidden |
| Back / forward buttons | `md` | Hidden | Shown |
| Theme toggle (top bar) | `sm` | Hidden (theme via "More" sheet) | Shown |
| Shortcuts button | `lg` | Hidden | Shown |
| Mini-player size / layout | (width) | `64px`, single row, hairlines | `76px`, grid layout ≥900 px, seek bar below |
| Now playing body | `lg` | Single column; panel replaces artwork | Two columns; + up-next column at `xl` |
| Now playing entry | `48rem` | Slides up from the bottom (sheet) | Fades + rises |
| Tile grid columns | (width) | 2–3 | up to 6–7 |
| Track-row play | (pointer) | Single tap | Double-click |
| Finder columns | `lg` | Horizontal scroll-snap strip | Side-by-side grid with resize grips |
| Maintenance sub-nav | `xl` | Chip row | Sidebar sub-entries |

Evidence: frontend/src/components/shell/AppShell.vue:5,28,30 (observed);
frontend/src/components/shell/TopBar.vue:8-48 (observed);
frontend/src/components/shell/MiniPlayer.vue:8,292-301,453-463 (observed);
frontend/src/components/shell/NowPlaying.vue:181-273 (observed);
frontend/src/styles/motion.css:304-316 (observed);
frontend/src/lib/virtualGrid.js:8-16 (observed);
frontend/src/components/library/TrackList.vue:410-419 (observed);
frontend/src/views/FinderBrowseView.vue:48-93,664 (observed);
frontend/src/components/maintenance/SectionChips.vue:2-4 (observed).

## Compatibility & deviations

- The rebuilt UI MUST keep the **bottom tab bar** (four tabs + "More") and the **"More"
  sheet** as the phone's navigation; the sidebar is genuinely absent on phones.
- The rebuilt UI MUST keep the Now playing overlay's **sheet-style entry below 48 rem** and
  its **single-pane body** where an open panel replaces the artwork; a two-pane phone layout
  would not fit.
- The rebuilt UI SHOULD keep the safe-area handling and the Apple-specific metas; the
  manifest alone does not produce a standalone launch on iOS.
- The rebuilt UI SHOULD keep **tap-to-play** (coarse pointer) distinct from **double-click**,
  or touch users will lose the primary "play this song" gesture.
- Deviation worth noting: the manifest's `orientation: portrait` locks an installed app to
  portrait, even though the layouts themselves are responsive.
  Evidence: frontend/public/manifest.json:9 (observed).

## Open questions

- **Q-1. Gesture set.** No pull-to-refresh, swipe-to-navigate or swipe-to-dismiss was found
  in the source. Impact: low if the rebuild does not add them; medium if parity with the
  browser's own pull-to-refresh is required on iOS. unknown, checked
  `frontend/src/components/shell/*`, `frontend/src/views/*`, `frontend/src/lib/*`,
  `frontend/src/__tests__/*` (see `UIX-411`).
- **Q-2. Mobile-specific tests.** No dedicated mobile test file was found.
  Impact: low (behaviour was read from source). unknown, checked
  `frontend/src/__tests__/*mobile*` (no match); the closest touch-related tests are
  `syncGesture.test.js` (a sync-state prompt, not a UI swipe) and `audioUnlock.test.js`.
- **Q-3. Exact breakpoint pixels.** The mobile switch-overs use named breakpoints
  (`sm`/`md`/`lg`/`xl`) and a `48rem` media query; values are the framework defaults and
  48 rem = 768 px. Impact: low. (inferred)
- **Q-4. Hover-gated affordances on touch.** Some play/edit affordances are revealed on
  hover/focus; on a touch-only large screen (a tablet ≥ `md`) they may be latent. Impact:
  medium for tablets. (inferred) — no coarse-pointer override was observed for
  `frontend/src/index.css:28-40`.

## Evidence index

- frontend/src/components/shell/AppShell.vue:3-30 — phone shell, mini-player dock, spacer.
- frontend/src/components/shell/TopBar.vue:8-49 — mobile top bar contents.
- frontend/src/components/shell/BottomNav.vue:1-239 — bottom tabs, badges, "More" sheet.
- frontend/src/components/shell/navState.js:5-12 — pending-count badge.
- frontend/src/components/shell/MiniPlayer.vue:1-499, 592-658 — phone mini-player form.
- frontend/src/components/shell/NowPlaying.vue:1-898 — phone Now playing form.
- frontend/src/styles/motion.css:286-316 — Now playing entry/leave, phone sheet variant.
- frontend/src/lib/audioUnlock.js:1-67 — first-gesture audio unlock.
- frontend/src/lib/virtualGrid.js:8-16 — grid columns by width.
- frontend/src/components/library/TrackList.vue:404-419 — coarse-pointer tap-to-play.
- frontend/src/components/maintenance/SectionChips.vue:1-38 — maintenance chip row.
- frontend/src/views/FinderBrowseView.vue:37-93,664,846-857 — column swipe strip / resize.
- frontend/src/views/LibraryView.vue:47,53-97,120-139 — mobile library toolbar/tabs.
- frontend/src/model/ui.js:90-118 — overlay driven by `?np=1` (back-gesture close).
- frontend/index.html:5-19 — viewport, theme-color, Apple metas, title.
- frontend/public/manifest.json:2-181 — standalone/portrait manifest, icons, theme.
- frontend/src/router/index.js:181-185 — scroll behaviour.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify.
