# Web Frontend — 01 · Application Shell

## Purpose

This document describes the persistent **frame** that surrounds every screen of the
Downtify web app: the top bar, the side navigation, the bottom tab bar, the docked
mini-player, the route-loading bar and the global overlays. The rebuild team needs it
because this frame is the first thing a user sees and the only part of the UI that is
on screen at all times; getting the layout, the navigation model and the responsive
switch-overs right is a prerequisite for reproducing any individual screen (documents
02–04) correctly.

## Scope

**Covers**
- The overall shell composition and the order of its parts.
- The navigation model: primary navigation items, their order, active-state rules, and
  the secondary blocks (playlists, shared, footer).
- Responsive breakpoints and what is shown/hidden at each.
- The resizable/collapsible sidebar.
- Page-enter/leave motion and the route-progress bar.
- Safe-area insets and PWA/standalone handling.
- Theme application and the dynamic `theme-color`.
- The document title and web-app manifest.

**Does not cover**
- The content of individual screens (see `02-navigation-and-routing.md`,
  `03-desktop-layout.md`, `04-mobile-layout.md`).
- The mini-player's *controls* (see 03/04); only its shell placement is described here.
- Playback, download and API mechanics.

## Stable IDs

| ID | Kind | Meaning |
| --- | --- | --- |
| `UI-100` | Screen | The application shell (frame around every route) |
| `UIC-101` | Shell component | Top bar |
| `UIC-102` | Shell component | Side navigation (desktop/tablet, ≥ `md`) |
| `UIC-103` | Shell component | Bottom tab bar (mobile, < `md`) |
| `UIC-104` | Shell component | Route-progress bar |
| `UIC-105` | Shell component | Devices / hand-off control (top bar) |
| `UIC-106` | Shell component | Docked mini-player placement |
| `UIC-107` | Shell component | Player divider / resize grip |
| `UIC-108` | Shell behaviour | Sidebar width, collapse and drag-to-resize |
| `UIC-109` | Shell behaviour | Page-enter/leave transition |
| `UIC-110` | Shell component | Global overlays: toasts, confirm dialog, modals |
| `UIC-111` | Shell behaviour | Safe-area insets |
| `UIC-112` | Shell behaviour | Theme and dynamic `theme-color` |
| `UIC-113` | Shell behaviour | App identity: document title and web-app manifest |
| `UIC-114` | Shell behaviour | Music-policy gate and first-paint skeleton |
| `UIX-101` | Interaction | Global keyboard shortcuts |

## Body

### Shell frame (`UI-100`)

The root component renders the shell for every route. When the browser is not signed in
(and the server requires sign-in), the shell is replaced entirely by the sign-in screen;
otherwise the shell renders: a route-progress bar, the side navigation, a column that
holds the top bar, the routed page and the mini-player, the bottom navigation, and the
global overlays. The shell is a full-height flex row (`min-h-dvh`) with the app
background and text colours.
Evidence: frontend/src/components/shell/AppShell.vue:2 (observed);
frontend/src/components/shell/AppShell.vue:3-47 (observed).

The content column (`UIC`) is a vertical flex column: top bar (sticky), then `<main>`
(the routed page, with `flex-1` and bottom padding), then the docked mini-player, then a
spacer that reserves room for the bottom nav on mobile only.
Evidence: frontend/src/components/shell/AppShell.vue:6-29 (observed).

The root `<title>` is "Downtify" and the document language is `en`.
Evidence: frontend/index.html:2,21 (observed).

### Top bar (`UIC-101`)

The top bar is a sticky header pinned to the top with a translucent, backdrop-blurred
background and a bottom border. Its inner row is height `64px` (`h-16`) on mobile and
`72px` (`md:h-[72px]`) from `md` up, and is horizontally centred in a container capped at
`1680px` with responsive side padding.
Evidence: frontend/src/components/shell/TopBar.vue:2-7 (observed).

Left-to-right contents:
- A link to Home showing the logo, **visible on mobile only** (`md:hidden`).
  Evidence: frontend/src/components/shell/TopBar.vue:8-14 (observed).
- Back / forward icon buttons, **visible from `md` up** (`hidden … md:flex`), each
  disabled when the browser history has no entry in that direction (read from
  `window.history.state`).
  Evidence: frontend/src/components/shell/TopBar.vue:15-30,70-77 (observed).
- The global search box, which stretches (`flex-1`) with a maximum width at `md` up.
  Evidence: frontend/src/components/shell/TopBar.vue:31 (observed).
- Right-aligned actions: a keyboard-shortcuts button (**`lg` up only**) and a
  light/dark theme toggle (**`sm` up only**).
  Evidence: frontend/src/components/shell/TopBar.vue:32-48 (observed).
- The devices / hand-off control (`UIC-105`), always present (it self-hides when there
  are no other devices).
  Evidence: frontend/src/components/shell/TopBar.vue:49 (observed).

The theme toggle dispatches to the theme store, which cycles light ↔ the last-used dark
theme (dark or grey).
Evidence: frontend/src/components/shell/TopBar.vue:39-47 (observed);
frontend/src/model/theme.js:75-85 (observed).

### Global search (`UIC-101` sub-part)

The global search box is a form that stays visually in sync with the current route: on
the Search route it shows the searched query; on the Link/TopSongs routes it shows the
pasted URL. Typing a link switches the icon and turns the trailing hint into an "open"
submit button; typing a query submits to the Search route; an unsupported link raises an
error toast. It advertises the `⌘K` / `Ctrl K` shortcut when empty and wide.
Evidence: frontend/src/components/shell/GlobalSearch.vue:2-48,75-99 (observed).

### Side navigation (`UIC-102`) — desktop / tablet

The side nav is a sticky, full-height `<aside>` flush to the left, with its own border,
background and a scrollable middle region. It has three parts: the logo/branding at the
top, the scrollable middle (primary navigation + playlists), and the pinned bottom block
(settings, sign-out, collapse, version). Only the middle scrolls; a hairline appears
under the header and above the footer when their content is scrolled against.
Evidence: frontend/src/components/shell/SideNav.vue:5-42,236-243 (observed).

It is **hidden below `md`** and shown from `md` up.
Evidence: frontend/src/components/shell/AppShell.vue:5 (observed).

**Primary navigation items, in order** (icon + label + route): Home, Search, Library,
Queue, Maintenance (admins only), Discover, Stats, Monitor, Podcasts, Charts, Similar.
`Maintenance` is filtered out for non-admins; several items declare additional route
names that also mark them active (Search also covers Link and TopSongs; Library also
covers Album, Artist and Playlist; Discover also covers FinderBrowse; Stats also covers
StatsYear; Monitor also covers MonitorWatch; Podcasts also covers PodcastShow).
Evidence: frontend/src/components/shell/SideNav.vue:484-535 (observed).

**Active state:** an item is active when the current route name equals the item's name or
is listed in its `match` array; the active row gets a raised background and a
bolder label, and its icon is tinted with the accent colour.
Evidence: frontend/src/components/shell/SideNav.vue:47-60,533-535 (observed).

**Badges:** the Queue item shows a count badge of queued + downloading items (grey when
the queue is paused / in focus, accent otherwise); the Maintenance item shows an
accent badge of running/waiting jobs. In the expanded sidebar the badge trails the label
(`ml-auto`); collapsed, it becomes a small dot pinned to the row's top-right corner.
Evidence: frontend/src/components/shell/SideNav.vue:62-91 (observed);
frontend/src/components/shell/navState.js:5-12 (observed).

**Maintenance sub-entries:** when expanded, for admins, a chevron toggles a folder-style
list of maintenance sections under the Maintenance item (each navigating to
`Maintenance` with that section's hash). A section with a running/waiting job shows an
accent dot.
Evidence: frontend/src/components/shell/SideNav.vue:93-138,539-551 (observed);
frontend/src/model/maintenanceSections.js:9-34 (observed).

**Recent playlists block:** up to six the user owns (liked-songs first, then newest),
each a cover + title + track count, with a "see all" link to the Library playlists tab.
**Shared block:** up to four playlists shared with the user / followed public playlists,
newest first, each with a "new" dot.
Evidence: frontend/src/components/shell/SideNav.vue:142-232,557-574 (observed).

**Footer block:** an "update available" link (when the server reports one), a
collapse/expand button, a Settings link (highlighted when on Settings), a sign-out button
(with the username) when signed in and auth is enabled, a second collapse button on wide
windows, and the version string when known (hidden while version is `0.0.0`).
Evidence: frontend/src/components/shell/SideNav.vue:236-315,479-482 (observed).

### Bottom tab bar (`UIC-103`) — mobile

Below `md`, a fixed bottom navigation bar replaces the side nav (and `.md:hidden` hides
it from `md` up). It has a fixed height (`4.75rem`) plus the bottom safe-area inset,
translucent background and a top border.
Evidence: frontend/src/components/shell/BottomNav.vue:2-6 (observed);
frontend/src/components/shell/AppShell.vue:30 (observed).

It has **four primary tabs** — Home, Search, Library, Queue (the same names/routes/active
rules as the side nav, minus the admin-only and secondary items) — followed by a **"More"
button**. The Queue tab carries the same pending-count badge. The "More" button opens a
bottom sheet (see below) and shows a small accent dot when an update is available.
Evidence: frontend/src/components/shell/BottomNav.vue:6-62,183-198,230-234 (observed).

**"More" sheet:** a bottom sheet (Teleported to `<body>`, only below `md`) with a drag
handle. It lists, in order: an update link (when available), then Discover, Stats,
Monitor, Podcasts, Charts, Similar, Maintenance (admins only), Settings, then a theme
toggle and a sign-out button (when signed in and auth enabled). Links close the sheet on
navigation; navigating anywhere closes it.
Evidence: frontend/src/components/shell/BottomNav.vue:65-155,199-239 (observed).

### Devices / hand-off control (`UIC-105`)

A top-bar icon button that appears only while another device of the account is online or
a sync group exists. It opens a dropdown panel (max height bounded, scrollable) whose
content depends on state: a "join this device" prompt when the browser blocked audio; a
card + transport for the current sync group; the group's member rows (name, play-here,
per-device volume, sound on/off); independent devices playing on their own; a
folded-away settings block (sync delay, device name, automatic sync, leave/stop); and a
device-picker for starting a group when two or more candidates exist. An empty state is
shown when nothing can be synced.
Evidence: frontend/src/components/shell/ContinueHere.vue:2-16,42-97,99-312,314-362,364-471 (observed).

### Docked mini-player placement (`UIC-106`)

The mini-player is placed sticky at the bottom of the content column (so it floats over
the page but aligns with the content beside the sidebar). Its bottom offset, horizontal
margin and corner radius differ by breakpoint: on mobile it sits above the bottom nav
(`bottom-[calc(5.25rem+env(safe-area-inset-bottom))]`, `mx-2`), on `md` up it sits nearer
the viewport bottom (`md:bottom-5`, `md:mx-6`). A spacer of `4.75rem` + bottom safe-area
is reserved on mobile only so the last content is not hidden behind the bottom nav.
Evidence: frontend/src/components/shell/AppShell.vue:23-28 (observed).

The mini-player only shows when a track is loaded **and** the full-screen Now playing
overlay is closed; it is an `<aside>`-like floating glass bar.
Evidence: frontend/src/components/shell/MiniPlayer.vue:5,348 (observed).

Its controls and its wide/phone layouts are described in `03-desktop-layout.md` and
`04-mobile-layout.md`.

### Player divider / resize grip (`UIC-107`)

A reusable divider component backs the draggable edges between the mini-player's
sections (and is reused as a grip elsewhere). When editable it is exposed as a vertical
separator (`role="separator"`, `tabindex=0`, ARIA min/max/now, `aria-controls`) and shows
an accent hairline; when not editable it renders as inert spacing.
Evidence: frontend/src/components/shell/PlayerDivider.vue:2-19 (observed).

### Sidebar width, collapse and drag-to-resize (`UIC-108`)

Defaults and limits are constants: default width `248px`, minimum `200px`, maximum
`400px`, drag-collapse threshold `140px`, keyboard step `16px`; the maximum is also
capped at 40 % of the viewport width, with the minimum always honoured. Non-numeric or
damaged saved values fall back to the default.
Evidence: frontend/src/components/shell/sidebarWidth.js:6-40 (observed).

**Collapse model:** there are two independent memories. On wide windows (≥ `1280px`) the
sidebar is expanded by default and its collapse state is stored in
`downtify-sidebar-collapsed`. Below `1280px` the sidebar starts **collapsed (icons only)**
and its open/closed state is stored separately in `downtify-sidebar-open-narrow`; the
collapse button then toggles that separate state.
Evidence: frontend/src/components/shell/SideNav.vue:395-410 (observed).

**Collapsed appearance:** width `72px` with icon-only rows; labels are hidden. When
expanded, the width is the stored/clamped value; the width change animates (slow
duration, soft ease) unless a drag is in progress.
Evidence: frontend/src/components/shell/SideNav.vue:5-14,553-555 (observed).

**Resize behaviour:** the expanded sidebar has a right-edge grip (a vertical separator,
focusable). Pointer-drag moves the width; dragging most of the way in (below the collapse
threshold) folds the sidebar to icons and keeps the previous width for next time. A
double-click restores the default width. With the keyboard, ←/→ nudge by one step and
Home/End jump to the minimum/maximum. The chosen width is stored in
`downtify-sidebar-width`.
Evidence: frontend/src/components/shell/SideNav.vue:317-343,414-460 (observed).

### Page transition (`UIC-109`)

Routed pages swap with `<Transition name="page" mode="out-in">` keyed on the route's
`viewKey` (or path) plus the library-only flag, so tab changes inside one page do not
remount it. The leaving page fades out fast (instant duration, soft ease-in); the
entering page fades in over the base duration and rises a few pixels over the slow
duration.
Evidence: frontend/src/components/shell/AppShell.vue:9-21,132-134 (observed);
frontend/src/styles/tokens.css:311-327 (observed).

Reduced-motion users get all animations and transitions reduced to ~1 ms in their final
state (a global rule), and the looping skeleton/progress animations are replaced by still
versions.
Evidence: frontend/src/styles/tokens.css:340-353 (observed);
frontend/src/styles/motion.css:430-441 (observed).

### Route-progress bar (`UIC-104`)

A hairline bar pinned to the very top of the viewport (`z-[110]`, height `0.5`), drawn by
a small timer "machine". It only appears if a navigation takes longer than a delay
(`150 ms` default), then fills quickly to about 90 %, ticks toward a cap, and on arrival
fills to 100 %, holds, then fades out and rewinds invisibly. Opening Now playing or
changing only a tab's query does **not** start it (path unchanged).
Evidence: frontend/src/components/shell/RouteProgress.vue:2-36 (observed);
frontend/src/lib/routeProgress.js:14-79 (observed).

### Global overlays (`UIC-110`)

The shell mounts, once, the global UI layer: toasts, the confirm dialog (`UiDialog`), the
shortcut help dialog, and the shared modals used app-wide (create playlist, rename
playlist, playlist share, add-tracks, playlist destination, default-password prompt,
"What's new", replace-audio and song-details for admins, buy links, track origin). A
`UiToasts` region shows short messages with optional actions.
Evidence: frontend/src/components/shell/AppShell.vue:33-46 (observed);
frontend/src/model/ui.js:6-88 (observed).

Each raised modal is also registered so the global shortcuts can be suppressed and Escape
closes the topmost surface (modal → confirm dialog → shortcuts dialog).
Evidence: frontend/src/components/shell/AppShell.vue:174-191 (observed);
frontend/src/model/ui.js:42-62 (observed).

### Music-policy gate and skeleton (`UIC-114`)

The shell loads the library and starts the music policy on mount, and fetches the
most-used routes' code ahead while idle. Until the policy is loaded, the routed slot
renders a page-shaped skeleton instead of the page, so the first paint is never blank.
The `libraryOnly` flag is part of the page key, so a change to it remounts the page.
Evidence: frontend/src/components/shell/AppShell.vue:12-20,106-127,144 (observed).

Once a user is signed in, the shell also starts the account, playback-reporting,
hand-off and sync subsystems; a forbidden API response raises an "admins only" error
toast.
Evidence: frontend/src/components/shell/AppShell.vue:148-161 (observed).

### Global keyboard shortcuts (`UIX-101`)

Shortcuts are ignored while typing in an input/textarea/select/contenteditable, and while
a modal or dialog is open (only Escape, which closes the topmost surface, applies then).
The documented set: Space = play/pause; ←/→ = seek; Shift+←/→ = previous/next;
↑/↓ = volume; M = mute; S = shuffle; R = repeat; L = open lyrics (when enabled);
Q = open up-next; E = open equalizer; Ctrl/Cmd+K = focus search; Ctrl+F = find-in-playlist
(handled by the Playlist page); `g` then l/d/h/m/s = go to Library/Queue/Home/Monitor/
Settings (within 1200 ms); `/` = focus search; `?` = open the shortcut help dialog;
Escape = close Now playing.
Evidence: frontend/src/components/shell/shortcuts.js:8-27,60-160 (observed);
frontend/src/components/shell/shortcuts.js:29-32 (observed).

The shortcut help dialog is opened from the top bar's keyboard button (which synthesises
a `?` keydown) and from `?`.
Evidence: frontend/src/components/shell/TopBar.vue:79-81 (observed).

### Safe-area insets (`UIC-111`)

Bottom safe-area inset (`env(safe-area-inset-bottom)`) is added to: the bottom nav's
bottom padding, the mobile mini-player's bottom offset and the reserved spacer, and the
Now playing overlay's padding. The Now playing overlay also pads for the top
safe-area inset.
Evidence: frontend/src/components/shell/BottomNav.vue:3 (observed);
frontend/src/components/shell/AppShell.vue:26,28 (observed);
frontend/src/components/shell/NowPlaying.vue:24-30 (observed).

### Theme and dynamic `theme-color` (`UIC-112`)

Four modes exist: dark, grey, light and system. The resolved theme is written to
`<html data-theme="…">`, which swaps the CSS-variable palette (the "Nocturne" design
tokens). The `<meta name="theme-color">` is updated to the resolved theme's background
colour (dark `#0b0c0e`, grey `#2b2d31`, light `#f6f7f8`) so the mobile browser bar
matches. Dark is the default and the document ships `color-scheme: dark`.
Evidence: frontend/src/model/theme.js:1-61 (observed);
frontend/src/styles/tokens.css:12-170 (observed);
frontend/index.html:11 (observed).

### App identity: title and manifest (`UIC-113`)

The document declares favicons (`favicon.ico`, 32/16 png), an Apple touch icon, the
manifest link, a `theme-color` meta defaulting to `#1ad05c`, and Apple-specific meta tags
so an iOS home-screen launch runs standalone (`apple-mobile-web-app-capable`,
`black-translucent` status bar, title "Downtify") — because iOS ignores the manifest's
`display`/`theme-color`.
Evidence: frontend/index.html:5-19 (observed).

The web-app manifest is named/short-named "Downtify", starts at `/` with scope `/`,
`display: standalone`, `orientation: portrait`, background `#181818`, theme `#1ad05c`,
and a large set of maskable icons from 16 px to 1024 px.
Evidence: frontend/public/manifest.json:2-181 (observed).

## Responsive breakpoints (summary)

| Breakpoint | Width (px) | What changes in the shell |
| --- | --- | --- |
| `xs` | 400 | Custom token; knobs a couple of dense layouts (in-page) |
| `sm` | 640 | Theme toggle appears in the top bar |
| `md` | 768 | Side nav appears and bottom nav disappears; mini-player takes desktop offsets |
| `lg` | 1024 | Shortcut button appears in the top bar; Now playing switches to its split layout |
| `xl` | 1280 | Sidebar defaults to expanded (wide mode); Now playing adds its Up-next column |

The `xs` breakpoint (400 px) is defined as a token (`--breakpoint-xs: 400px`); `sm`/`md`/
`lg`/`xl`/`2xl` are the framework defaults (640/768/1024/1280/1536 px) and are **inferred**
from their standard values, as the classes reference the names rather than the pixels.
Evidence: frontend/src/styles/tokens.css:169 (documented);
frontend/src/components/shell/TopBar.vue:32,37 (observed);
frontend/src/components/shell/AppShell.vue:5,30 (observed);
frontend/src/components/shell/SideNav.vue:402 (observed);
frontend/src/components/shell/NowPlaying.vue:187 (observed).

## Compatibility & deviations

- The rebuilt UI MUST reproduce the shell layout and the navigation model above, because
  deep links and the PWA start URL depend on the route names and hashes (see
  `02-navigation-and-routing.md`).
- The rebuilt UI MUST keep the two independent sidebar memories (wide vs narrow) and the
  drag-to-collapse behaviour; otherwise the documented persistence keys change.
- The rebuilt UI SHOULD keep the safe-area handling and the iOS-specific meta tags, since
  the manifest alone does not produce a standalone launch on iOS.
- The theme-color meta is **documented here as theme-derived**, but the shipped static
  default in `index.html` is the accent green (`#1ad05c`) while the runtime value is the
  theme background — a deviation between the initial HTML value and the applied value.
  Evidence: frontend/index.html:11 (observed); frontend/src/model/theme.js:12 (observed).

## Open questions

- **Q-1. Exact `sm/md/lg/xl` pixel values.** The classes use the framework's named
  breakpoints, not literal pixels; the values reported are the framework defaults.
  Impact: low — a rebuild that uses any framework with the same defaults is compatible;
  a non-default config would shift every switch-over. (inferred)
- **Q-2. Right-to-left support.** No RTL handling was found in the shell (the side nav is
  a physical left `<aside>`). Impact: medium if an RTL locale is expected — unknown,
  checked `frontend/src/components/shell/*` and `frontend/index.html`; nothing observed.
- **Q-3. `libraryOnly` semantics.** The shell keys pages on a `libraryOnly` flag from the
  music-policy model, but the value's server source is not documented here. Impact: low
  for the shell (it only affects remount-keying). Evidence: frontend/src/components/shell/AppShell.vue:14,56 (observed).

## Evidence index

- frontend/index.html:2,5-21 — document title, icons, manifest link, meta tags.
- frontend/public/manifest.json:2-181 — web-app manifest.
- frontend/src/main.js:11 — app mounts after the saved locale is ready.
- frontend/src/App.vue:2-6 — root renders the shell.
- frontend/src/components/shell/AppShell.vue:2-47 — shell frame, layout, overlays.
- frontend/src/components/shell/AppShell.vue:106-127,144,148-161,174-191 — prefetch, policy, subsystems, shortcuts wiring.
- frontend/src/components/shell/TopBar.vue:2-81 — top bar contents and breakpoints.
- frontend/src/components/shell/GlobalSearch.vue:2-99 — global search behaviour.
- frontend/src/components/shell/SideNav.vue:2-344,347-574 — side nav, items, badges, width model.
- frontend/src/components/shell/BottomNav.vue:2-239 — bottom tabs and More sheet.
- frontend/src/components/shell/ContinueHere.vue:2-475 — devices / hand-off control.
- frontend/src/components/shell/MiniPlayer.vue:5,348 — mini-player visibility.
- frontend/src/components/shell/PlayerDivider.vue:2-19 — resize grip.
- frontend/src/components/shell/RouteProgress.vue:2-36 — progress bar component.
- frontend/src/lib/routeProgress.js:14-79 — progress timing machine.
- frontend/src/lib/prefetch.js:1-50 — idle prefetching.
- frontend/src/components/shell/sidebarWidth.js:6-40 — width constants/limits.
- frontend/src/components/shell/navState.js:5-12 — Queue badge count.
- frontend/src/components/shell/shortcuts.js:8-160 — shortcut definitions + handler.
- frontend/src/model/ui.js:6-88 — toasts/dialog/modals.
- frontend/src/model/theme.js:1-98 — theme modes and theme-color.
- frontend/src/model/maintenanceSections.js:9-34 — maintenance sections.
- frontend/src/styles/tokens.css:12-353 — palette, motion tokens, page transition, reduced motion.
- frontend/src/styles/motion.css:1-441 — press/skeleton/modal/floating-bar motion.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify.
