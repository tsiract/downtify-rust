# Web Frontend — 03 · Desktop Layout

## Purpose

This document describes how the app is laid out on a **desktop-class window** (roughly
`md` and up, and especially the wide window where the persistent sidebar is expanded): the
content column beside the sidebar, the page header and hero patterns, the three ways a
collection of things is shown (tile grid, media list, track table), the selection bar, and
the desktop forms of the mini-player and the Now playing overlay. The rebuild team needs it
because these are the layouts a desktop user sees at rest, and the density, column counts
and hover affordances are specific and easy to get wrong.

## Scope

**Covers**
- The desktop composition of the content area inside the shell (the frame itself is in
  `01-application-shell.md`).
- The shared page patterns: page header, collection hero, toolbars.
- The tile grid, the media list and the track table, including virtualisation thresholds
  and column counts at each width.
- The selection bar.
- The desktop mini-player and the desktop Now playing layout.
- Pointer/hover affordances and the keyboard-shortcut entry point.

**Does not cover**
- Phone layouts — see `04-mobile-layout.md`.
- Route/navigation mechanics — see `02-navigation-and-routing.md`.
- The shell chrome itself (top bar, side nav, bottom nav) — see
  `01-application-shell.md`.
- What each button does beyond the layout/visibility described here.

## Stable IDs

| ID | Kind | Meaning |
| --- | --- | --- |
| `UI-300` | Screen | Home screen (desktop) |
| `UI-301` | Screen | Library screen (desktop) |
| `UI-302` | Screen | Collection screens: Album / Artist / Playlist (desktop) |
| `UIC-303` | Component | Page header (title + subtitle + action row) |
| `UIC-304` | Component | Collection hero (cover/banner + title + actions) |
| `UIC-305` | Layout | Tile grid |
| `UIC-306` | Layout | Media list (rows) |
| `UIC-307` | Layout | Track table |
| `UIC-308` | Component | Selection bar |
| `UIC-309` | Component | Desktop mini-player |
| `UIC-310` | Component | Desktop Now playing overlay |
| `UIC-311` | Layout | Content container, widths and density |
| `UIX-312` | Interaction | Hover, focus and context-menu affordances |
| `UIX-313` | Interaction | Keyboard-shortcut entry (desktop) |

## Body

### Content container, widths and density (`UIC-311`)

Every page sits in a centred column capped at **1680 px**, with horizontal padding that
steps up (`px-4` → `sm:px-6` → `lg:px-10`) and top padding of `pt-6` (`md:pt-8`). Pages
stack their sections in a vertical flex column: the Library and most pages use `gap-6`;
Home uses `gap-10` for a roomier feel. Card-like panels use a large radius with a
1 px border and a raised surface colour.
Evidence: frontend/src/views/LibraryView.vue:2-4 (observed);
frontend/src/views/HomeView.vue:2-4 (observed);
frontend/src/views/MaintenanceView.vue:3 (observed).

The vocabulary of the design ("Nocturne" tokens) is shared with the shell: display
type scale for headings, an "eyebrow" small-caps label, muted/faint text levels, and a
single accent colour. Cards use `rounded-panel`; controls use `rounded-control`.
Evidence: frontend/src/components/library/PageHeader.vue:6-11 (observed);
frontend/src/components/library/CollectionHero.vue:68-79 (observed);
frontend/src/styles/tokens.css:12-170 (observed).

### Page header (`UIC-303`)

The standard page header is a row that stacks on narrow widths and, from `sm` up, becomes
**title block on the left, action row on the right** (`sm:flex-row sm:items-end
sm:justify-between`). The left block is an optional leading slot (a cover), a title
(`text-3xl` → `sm:text-4xl`, bold) and a muted subtitle line. The right block wraps a set
of buttons/links with a `gap-2`.
Evidence: frontend/src/components/library/PageHeader.vue:1-18 (observed).

On the Library the header's action row carries (admins and context permitting) an upgrade
link, a storage link, a trash link and a refresh button; the visible labels of these
actions collapse to icons below `sm` (`max-sm:sr-only`).
Evidence: frontend/src/views/LibraryView.vue:5-45 (observed).

### Home screen (`UI-300`)

Home is a vertical stack (`gap-10`) of:
1. A **hero row** that is a 2-column grid from `lg` up, `minmax(0,1.6fr)` for the paste/search
   card and `minmax(0,1fr)` for the library-summary card.
2. Optional **personal shortcut shelves** (recent / favourites), side by side at `lg`.
3. A **run of shelves**: "Recently added" and "Playlists", each a title + a "see all" link
   and a tile grid.
4. A **first-run** section of three numbered onboarding steps (3 columns at `md`), shown
   only when the library is empty.

Evidence: frontend/src/views/HomeView.vue:2-4,6-8,182-204,229-313 (observed).

The **paste/search card** holds a greeting (chosen by time of day), a one-line lead, a
labelled input whose leading icon and border change when the text is recognised as a link,
a large primary submit button (label/icon switch between "get it" and "search"), an
inline unsupported-link error, and a row of source hints (Spotify/YouTube/Deezer/SoundCloud)
plus a CSV-import button.
Evidence: frontend/src/views/HomeView.vue:9-101,372-390 (observed).

The **library-summary card** shows, when downloads are running, up to three active
downloads (cover, name, source badge, progress bar) and a "waiting" count, else a 2-column
stat grid (tracks, albums, artists, size — plus music-video counts when present), each
value shimmering until the library has loaded.
Evidence: frontend/src/views/HomeView.vue:103-179,409-448 (observed).

The **shelves** reuse the same responsive tile grid as the Library (see `UIC-305`).
Evidence: frontend/src/views/HomeView.vue:244-260,278-294 (observed).

### Collection hero (`UIC-304`) — Album / Artist / Playlist

Collection screens open with a hero header. With **no banner** it is a tinted gradient
(from a hue derived from the item's name) over a large square cover beside a kicker, a
big title (`text-4xl` → `sm:text-5xl` → `xl:text-[64px]`), a subtitle slot and an action
row. With a **banner image** it becomes a tall photo header (min-heights `300px`/`sm:380px`/
`lg:440px`) under a dark gradient, without the square cover; the title/kicker/subtitle turn
white. Below `md` the text block is centred; from `md` the cover and text sit side by side
and align to the bottom.
Evidence: frontend/src/components/library/CollectionHero.vue:1-90 (observed).

Editing affordances (artist photo/banner pickers) appear as hover overlays: a pencil on the
cover and a pencil button top-right on a banner, each shown only when the corresponding
setting is editable.
Evidence: frontend/src/components/library/CollectionHero.vue:22-64,111-119 (observed).

### Tile grid (`UIC-305`)

The tile grid shows albums, artists, playlists (and Home shelves) as equal squares. It is
**virtualised by row** using the window as the scroll container: only the rows on screen
(plus a 3-row overscan) are mounted, so a library of thousands of albums does not mount
every tile. Rows are re-measured when the column count or width changes.
Evidence: frontend/src/components/library/VirtualGrid.vue:1-99 (observed).

Column count is width-driven: 2 (below 640), 3 (≥640), 4 (≥768), 5 (≥1024), 6 (≥1536),
7 (≥1900). Horizontal tile gap is `gap-x-4` (`xs:gap-x-5`); the grid class also encodes the
breakpoint names used by the stylesheet, and the library's column helper must agree with it.
Evidence: frontend/src/components/library/VirtualGrid.vue:45-47 (observed);
frontend/src/lib/virtualGrid.js:8-16 (observed).

Each tile (`MediaTile`) is a cover (square, optional rounded/round for artists) linking to
the item, a title and a subtitle line. It shows a **"Playing" pill** when it is the current
queue context, a "hidden from users" pill for admins when the item is hidden, an optional
badge (e.g. a playlist's missing count), and an optional overlay control slot (the admin
"more" menu, rendered outside the link so clicking it does not open the tile).
Evidence: frontend/src/components/library/MediaTile.vue:1-58 (observed).

A round, accent **play button** floats over the tile's bottom-right
(`bottom-[4.25rem]`; nudged for round tiles) and appears on **hover or keyboard focus** of
the tile (fades/rises in). Rich "empty"/"no matches"/"load failed" states replace the grid
when appropriate.
Evidence: frontend/src/components/library/MediaTile.vue:33-42 (observed);
frontend/src/index.css:28-40 (observed);
frontend/src/views/LibraryView.vue:141-176 (observed).

### Media list (`UIC-306`)

The alternative to the grid is a **list of rows** (one item per row), also window-
virtualised (row height 72). Each row is a `72px`-tall rounded row with a cover, a title
line (with an "eq bars" indicator when it is the currently-playing context and a hidden
marker for admins), a subtitle line, an optional meta slot, a right-aligned aside
(e.g. a playlist length), and an actions area with a play button. The play button is always
visible on touch, and on `lg` appears on **hover or focus**.
Evidence: frontend/src/components/library/MediaRow.vue:1-59 (observed);
frontend/src/views/LibraryView.vue:263-295 (observed).

### Track table (`UIC-307`)

Tracks are shown as a **semantic table** (`role="table"` / `row` / `columnheader`) with a
sticky-looking header row (uppercase, 11 px, faint) and `56px`-tall rows. On desktop the
column set depends on the context and the breakpoint (each combination is a literal grid
template): a selection checkbox, a row number (swaps to a play button on hover), title,
album (`lg`+), format (`xl`+), added (`xl`+), release date (`xl`+), duration, and a
like + "more" menu cell. Row states: selected (accent tint), currently playing (raised
background), hover (raised background).
Evidence: frontend/src/components/library/TrackList.vue:1-67,74-97,305-324 (observed).

Lists longer than **120 rows** are virtualised by the window (row height 56, overscan 12);
shorter lists render in full. A single row's "more" menu can open the metadata editor.
Desktop interaction: a **double-click plays** a row; single clicks do not (single-click
play is reserved for coarse pointers); Ctrl/⌘/Shift-click selects; a right-click opens the
row menu; rows are draggable onto playlists.
Evidence: frontend/src/components/library/TrackList.vue:326-361,390-430 (observed);
frontend/src/components/library/TrackList.vue:88-96 (observed).

### Selection bar (`UIC-308`)

When tracks are selected, a **floating selection bar** appears: it is **sticky** just below
the top bar (`top-[76px]`, `md:top-[84px]`), a blurred raised panel showing the selected
count, a "select all" affordance while not everything is selected, and an action row:
Play, Add to queue, Add to playlist, Download as ZIP, (admins) Hide/Show from users, a
Delete/Move-to-trash button and a clear-selection X. Button labels collapse to icons below
`sm`.
Evidence: frontend/src/components/library/SelectionBar.vue:1-118 (observed).

### Desktop mini-player (`UIC-309`)

The mini-player docks at the bottom of the content column (see `01-application-shell.md`,
`UIC-106`). On desktop it is a **`76px`-tall** glass bar (`md:h-[76px]`, larger radius and
padding than the phone's). Its content falls into three sections separated by draggable
dividers.
Evidence: frontend/src/components/shell/MiniPlayer.vue:8,292-301 (observed).

**Adaptive layout.** When the bar is at least **900 px wide**, it switches to its
**adjustable desktop layout** (`display: grid`): the three sections (track, transport,
utility) are sized as a grid with two dividers and a fixed-width trailing control area;
controls grow slightly with the space. Below 900 px (and on phones) it falls back to a
single flex row whose controls are chosen by a size plan (what does not fit moves into the
"more" menu). A lock/unlock button toggles the draggable dividers; a reset button restores
the default proportions. The chosen proportions are persisted.
Evidence: frontend/src/components/shell/MiniPlayer.vue:9,88-96,193-197,275-290,592-658 (observed);
frontend/src/components/shell/miniPlayerLayout.js:4-65,135-146 (observed).

**Sections.** Track section: cover + title (with explicit badge and animated eq bars) +
artist·album, plus a like button (which moves to the "more" menu when room runs out).
Transport section: like/similar, shuffle, previous, play/pause (with a buffering spinner),
next, repeat, download-or-check, and (desktop) nothing else here. Utility section (desktop):
the current/total clock, a lyrics button, an "up next" button, a sleep-timer menu, a volume
control (inline slider when wide, else a compact button), an expand button that opens Now
playing, a close button, and a "more" menu for overflow.
Evidence: frontend/src/components/shell/MiniPlayer.vue:23-273,375-499 (observed).

**Desktop extras.** A full **seek bar with a time tooltip sits below the bar** from `md` up
(the phone instead gets a thin progress hairline inside the bar). The track title shows the
animated eq bars from `md` up. The clock reserves a fixed width so controls do not shift as
the time gains a digit.
Evidence: frontend/src/components/shell/MiniPlayer.vue:13-19,292-301,200-213 (observed).

**Resizing.** With the layout unlocked, each divider is a focusable vertical separator
(ARIA min/max/now + `aria-controls`) dragged with the pointer to move width between adjacent
sections; the keyboard nudges by 8 px and Home/End jump to the limits; Escape cancels a drag.
Evidence: frontend/src/components/shell/PlayerDivider.vue:1-19 (observed);
frontend/src/components/shell/miniPlayerLayout.js:76-138 (observed).

The mini-player only shows when a track is loaded and the Now playing overlay is closed;
it hides itself otherwise and animates in/out as a floating bar.
Evidence: frontend/src/components/shell/MiniPlayer.vue:2,5,348 (observed).

### Desktop Now playing overlay (`UIC-310`)

Now playing is a **full-screen overlay** (`fixed inset-0`, dark `#07080b`, above everything)
opened by adding `?np=1` (see `02-navigation-and-routing.md`, `UIX-250`). Its header holds a
close button (chevron-down), the "playing from" context (a link to the source when one
exists), the **panel tabs** (lyrics / karaoke / queue / details / equalizer, `lg`+), an
optional "hide up-next" toggle and, on smaller widths, an overflow "more" menu.
Evidence: frontend/src/components/shell/NowPlaying.vue:6-12,33-178 (observed).

Body composition steps up with width:
- Below `lg`: a single centred column — artwork + title, with a panel replacing the artwork
  when one is open (phone behaviour; see `04-mobile-layout.md`).
- At `lg`: two columns — artwork+title on the left, the chosen panel on the right
  (`lg:grid-cols-[auto_minmax(0,1fr)]`).
- At `xl`: a third **"Up next" column** is added on the right
  (`minmax(220px,340px)`), shown unless the main panel is the queue itself or karaoke (or
  the viewer hid it).
Evidence: frontend/src/components/shell/NowPlaying.vue:181-273,686-692 (observed).

The **karaoke** panel takes the whole screen: the playing track moves into the header and
its own up-next panel appears at `xl`, and it can be cast to another window.
Evidence: frontend/src/components/shell/NowPlaying.vue:44-114,253-258 (observed).

Footer transport: a seek bar with elapsed/total times, then a control row that on `lg`
centres the controls and puts a format/size block on the left and (for podcasts) speed,
plus a sleep-timer menu and a volume control on the right; the phone extras row is hidden at
`lg`. The play button is a large circular white button; shuffle/repeat are tinted with the
accent when active.
Evidence: frontend/src/components/shell/NowPlaying.vue:277-556,438-482 (observed).

Opening the overlay locks document scrolling and focuses the close button; closing restores
scrolling (see `02-navigation-and-routing.md`, `UIX-250`).
Evidence: frontend/src/components/shell/NowPlaying.vue:883-897 (observed).

### Hover, focus and context-menu affordances (`UIX-312`)

Desktop-only affordances (hidden on coarse pointers / phones, revealed on hover or focus):
- Tile play buttons fade/rise in on tile hover or focus-within.
- Row/list play buttons appear on hover/focus at `lg`.
- Track rows show a play button in place of the row number on hover, and reveal a right-click
  context menu; a row's single-click does not play (double-click does).
- Artist photo/banner edit affordances appear on hover.
Evidence: frontend/src/index.css:28-40 (observed);
frontend/src/components/library/MediaRow.vue:50-57 (observed);
frontend/src/components/library/TrackList.vue:119-127,421-423 (observed);
frontend/src/components/library/CollectionHero.vue:53-63 (observed).

Tracks can be **dragged** (with a drag image and drop-target highlighting) onto playlists;
drop targets show a dashed outline and non-targets fade back, and holding a drag over the
Library's Playlists tab reveals that tab.
Evidence: frontend/src/index.css:42-49 (observed);
frontend/src/components/library/TrackList.vue:427-429 (observed);
frontend/src/views/LibraryView.vue:516-523 (observed).

### Keyboard-shortcut entry (`UIX-313`)

The keyboard-shortcut help dialog is opened from a top-bar button that is **shown only at
`lg` and up** (and from the `?` key). The shortcut set itself (playback, go-to, search focus,
help) is defined once and is in `01-application-shell.md` (`UIX-101`); it applies to the
whole desktop shell.
Evidence: frontend/src/components/shell/TopBar.vue:32-48,79-81 (observed).

## Desktop vs phone summary (what this document adds to the shell)

| Concern | Desktop (`md` and up) | Phone |
| --- | --- | --- |
| Navigation | Persistent side nav; back/forward buttons in top bar | Bottom tab bar + "More" sheet |
| Top-bar extras | back/forward (`md`+), shortcuts button (`lg`+), theme toggle (`sm`+) | logo only |
| Tile grid columns | up to 6 (`2xl`) / 7 (`≥1900px`) | 2–3 |
| Track rows | double-click plays; full column set at `xl` | tap plays |
| Mini-player | `76px`, grid layout ≥900 px wide, seek bar below | `64px`, single row, progress hairline |
| Now playing | two columns (`lg`), + up-next column (`xl`) | single column, panel replaces artwork |
| Selection bar | sticky below the 84 px top bar | sticky below the 76 px top bar |

Evidence: frontend/src/components/shell/TopBar.vue:8-48 (observed);
frontend/src/lib/virtualGrid.js:8-16 (observed);
frontend/src/components/shell/MiniPlayer.vue:8,292-301 (observed);
frontend/src/components/shell/NowPlaying.vue:181-273 (observed);
frontend/src/components/library/SelectionBar.vue:5 (observed).

## Compatibility & deviations

- The rebuilt UI MUST reproduce the **virtualisation thresholds** (tile grid always; track
  table over 120 rows) and the window-as-scroll-container behaviour, or large libraries
  will not perform.
- The rebuilt UI MUST keep the desktop mini-player's switch to its adjustable grid layout at
  ~900 px, and the persist-the-proportions behaviour; the lock/unlock affordances are part
  of the desktop experience.
- The rebuilt UI SHOULD keep the hover-revealed play/edit affordances and the double-click-
  to-play track behaviour; they are the desktop interaction contract and differ from touch.
- Deviation worth noting: the "add to queue / add to playlist" ordering inside a track's
  menu is adjusted at runtime (items spliced relative to the queue icon), so menu layouts
  are context-dependent rather than fixed.
  Evidence: frontend/src/components/library/TrackList.vue:445-489 (observed).

## Open questions

- **Q-1. `MediaTile` play-button hover on touch desktops.** The tile play button is hover/
  focus-gated; on a large touch device with no hover it may be hard to reveal. Impact: low
  for classic desktop. (inferred) — no explicit coarse-pointer override was observed in
  `frontend/src/index.css:28-40`.
- **Q-2. Exact breakpoint pixels.** The desktop switch-overs use the framework's named
  breakpoints (`sm`/`md`/`lg`/`xl`/`2xl`) and the custom `min-[1900px]`; pixel values are
  the framework defaults. Impact: low. (inferred)
  Evidence: frontend/src/components/library/VirtualGrid.vue:46-47 (observed).
- **Q-3. Right-to-left desktop layout.** No RTL handling observed in the desktop grid
  layouts (all spacing is physical left/right). Impact: medium only if an RTL locale is
  expected. unknown, checked `frontend/src/components/library/*` and
  `frontend/src/views/LibraryView.vue`; nothing observed.

## Evidence index

- frontend/src/views/HomeView.vue:1-315 — Home layout.
- frontend/src/views/LibraryView.vue:1-321 — Library layout, tabs, toolbar, states.
- frontend/src/views/MaintenanceView.vue:3 — content container pattern.
- frontend/src/components/library/PageHeader.vue:1-25 — page header.
- frontend/src/components/library/CollectionHero.vue:1-128 — collection hero.
- frontend/src/components/library/VirtualGrid.vue:1-100 — virtualised tile grid / list.
- frontend/src/lib/virtualGrid.js:8-16 — column counts by width.
- frontend/src/components/library/MediaTile.vue:1-86 — tile.
- frontend/src/components/library/MediaRow.vue:1-89 — media row.
- frontend/src/components/library/TrackList.vue:1-546 — track table, columns, virtualisation,
  interactions.
- frontend/src/components/library/SelectionBar.vue:1-122 — selection bar.
- frontend/src/components/shell/MiniPlayer.vue:1-658 — desktop mini-player.
- frontend/src/components/shell/miniPlayerLayout.js:1-184 — mini-player layout math.
- frontend/src/components/shell/PlayerDivider.vue:1-19 — resize grip.
- frontend/src/components/shell/NowPlaying.vue:1-898 — Now playing overlay (desktop).
- frontend/src/components/shell/TopBar.vue:8-81 — desktop top-bar extras.
- frontend/src/index.css:28-49 — tile play hover, drag-drop affordances.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify.
