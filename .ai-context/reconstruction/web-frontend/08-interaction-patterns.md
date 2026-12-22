# Web Frontend — 08 · Interaction Patterns

## Purpose

This document describes the shared interaction vocabulary of the Downtify web app: the
modals, dialogs, menus, toasts, tabs, switches, selects, inputs, skeletons, empty states
and badges that every screen reuses, plus the global behaviours built on them — the global
search box, the keyboard shortcuts, the "What's new" and help dialogs, the default-password
prompt, the sign-in screen, menu placement/flip, motion, and internationalisation. The
rebuild team needs it because these patterns *are* the product's feel: reproducing the same
overlay model (modal vs bottom sheet), the same keyboard contract, the same edge-flipping
menus, the same transition/reduced-motion rules and the same 14-language i18n is what makes
a rebuild indistinguishable from the original.

## Scope

**Covers**
- The shared UI primitives under `frontend/src/components/ui/` and the behaviours they
  standardise (modals, dialogs, menus, toasts, tabs, segmented controls, chips, switches,
  selects, inputs, buttons, progress, skeletons, empty states, badges, icons, cover art).
- The shell interaction components: global search, the help/shortcuts dialog, the
  "What's new" dialog, the default-password prompt and the sign-in screen.
- Keyboard shortcuts and their suppression rules.
- Menu placement and flip behaviour, input classification, motion/transition conventions.
- Internationalisation: the 14 locales, lazy loading, fallback, pluralisation and the
  language picker.
- Desktop-vs-mobile differences in these patterns (centred modal vs bottom sheet, native
  controls, coarse-pointer focus behaviour).

**Does not cover**
- Screen-specific composition (see `05-screens-inventory.md`, `03-desktop-layout.md`,
  `04-mobile-layout.md`) and the shell frame (`01-application-shell.md`).
- Player behaviour and the now-playing panel internals (see `06-player-and-now-playing.md`).
- Where state lives (see `07-client-state-and-api.md`); this document covers the visible
  behaviour of the primitives, not their stores.

## Stable IDs

| ID | Kind | Meaning |
| --- | --- | --- |
| `UIX-800` | Interaction | Overlay idiom: centred modal vs phone bottom sheet |
| `UIX-801` | Interaction | Modal (`UiModal`) |
| `UIX-802` | Interaction | Confirm dialog (`UiDialog`) |
| `UIX-803` | Interaction | Toasts (`UiToasts`) |
| `UIX-804` | Interaction | Menu (`UiMenu`) and its placement/flip |
| `UIX-805` | Interaction | Tabs (`UiTabs`) |
| `UIX-806` | Interaction | Segmented control (`UiSegmented`) |
| `UIX-807` | Interaction | Filter chips (`UiChips`) |
| `UIX-808` | Interaction | Switch (`UiSwitch`) |
| `UIX-809` | Interaction | Select (`UiSelect`) and input (`UiInput`) |
| `UIX-810` | Interaction | Buttons and icon buttons |
| `UIX-811` | Interaction | Progress and skeletons (loading shapes) |
| `UIX-812` | Interaction | Empty state (`UiEmpty`) |
| `UIX-813` | Interaction | Badges and small markers |
| `UIX-814` | Interaction | Icon system |
| `UIX-815` | Interaction | Global search box |
| `UIX-816` | Interaction | Keyboard shortcuts |
| `UIX-817` | Interaction | Help / shortcuts dialog |
| `UIX-818` | Interaction | "What's new" dialog |
| `UIX-819` | Interaction | Default-password prompt |
| `UIX-820` | Interaction | Sign-in screen |
| `UIX-821` | Interaction | Motion and reduced-motion |
| `UIX-822` | Interaction | Internationalisation and language selection |
| `UIC-830` | Shell behaviour | Global overlay stacking order |

## Body

### Overlay idiom: modal vs bottom sheet (`UIX-800`)

App-wide overlays are portalled to `<body>` and animate in with a shared `modal`
transition. The distinguishing rule is responsive: **on phones the panel sits at the bottom
of the screen as a sheet** (`items-end`, top corners rounded), and **from `sm` up it is a
centred card** (`sm:items-center sm:p-4`, fully rounded). The panel is capped at
`max-h-[92dvh]` and scrolls internally, so the page behind never scrolls.
Evidence: frontend/src/components/ui/UiModal.vue:2-57 (observed).

### Modal (`UIX-801`)

A modal is `role="dialog"` + `aria-modal`, labelled by its title, with an optional
description, a scrollable body, and an optional footer that stacks on phones and
right-aligns from `sm` up. It closes by the header close button, by a backdrop click, or by
Escape. **A backdrop click only closes if the same press started on the backdrop**, so
selecting text in a field and releasing outside does not dismiss it. While open it locks
document scrolling, pushes itself onto the modal stack (so global shortcuts are suppressed —
see `UIX-816`), and traps Tab focus inside the panel. On open it returns focus to the first
field, else the first button after the close button; **on a coarse pointer (touch) it
focuses the panel itself instead**, so the on-screen keyboard does not pop up. On close it
restores focus to whatever was focused before. These rules are the accessibility contract
and MUST be preserved.
Evidence: frontend/src/components/ui/UiModal.vue:79-156 (observed).

### Confirm dialog (`UIX-802`)

The confirm dialog is a promise-based `role="alertdialog"` used for destructive actions; it
uses the same `modal`/sheet idiom and sits **above** modals in the stack (z-90 vs z-80),
because confirmations are routinely raised from inside an already-open modal. It shows
title, optional body, a cancel (ghost) and a confirm button (danger when the request is
marked danger, else primary); focus moves to the confirm button. It resolves `true`/`false`.
Evidence: frontend/src/components/ui/UiDialog.vue:1-68 (observed);
frontend/src/model/ui.js:24-40 (observed).

### Toasts (`UIX-803`)

Toasts appear in a centred column near the bottom (raised above the mini-player) and sit
**above** both modal (z-80) and dialog (z-90) at z-100, so a save-from-inside-a-modal result
is visible. Each toast has an icon and colour by kind (success/accent, error/danger,
info/muted), an optional text label + action button, and a close button; the container is
`aria-live="polite"`. Toasts auto-dismiss after a default timeout (4500 ms in the store),
and the action, if any, also dismisses the toast before running.
Evidence: frontend/src/components/ui/UiToasts.vue:1-58 (observed);
frontend/src/model/ui.js:9-22 (observed).

### Menu (`UIX-804`)

A menu is a `role="menu"` panel portalled to body, opened from a trigger (a chevron/icon
button) or **at the pointer** for right-click context menus. It renders a flat list of
items; items may be a divider, a heading, or a button (with optional icon, optional
checked tick). Placement is computed to stay on screen: the Y position prefers below the
trigger, else above, else the side with more room, and **caps the height to the available
room** so a long menu scrolls inside instead of running off the screen; the X position
aligns to the trigger's end (or start, or the pointer) and is clamped to the window. Menus
also **grow from the corner that touches their trigger** (transform-origin from
`popoverOrigin`). The menu closes on: an item selection, an outside pointer-down, a window
resize, a page **scroll that is not the menu's own scroll**, Tab, or Escape. Keyboard:
ArrowUp/Down cycle, Home/End jump, and Escape returns focus to the trigger. It is capped at
`min-w-52 max-w-72`.
Evidence: frontend/src/components/ui/UiMenu.vue:1-198 (observed);
frontend/src/lib/menuPlacement.js:1-71 (observed);
frontend/src/lib/motion.js:30-49 (observed).

### Tabs (`UIX-805`)

Tabs are a horizontal scrolling `role="tablist"`; each tab is a `role="tab"` with
`aria-selected`, optionally a `RouterLink` (tab = route) or a button (tab = local state),
and may show a count badge. A single accent underline bar is **stretched and translated**
to the active tab (a transform, not a reflow) so it visibly marks where the page went; it
jumps into place on first paint and animates afterwards (delayed until the web font is
ready, so widths are stable). The list hides its scrollbar and scrolls sideways.
Evidence: frontend/src/components/ui/UiTabs.vue:1-98 (observed).

### Segmented control (`UIX-806`)

A segmented control is a `role="radiogroup"` of `role="radio"` buttons (icon and/or label)
with a single "pill" behind the selected option. The pill **glides** by animating its
`clip-path` to the selected option's box (keeping the pill's corner radius), rather than
moving and stretching; it snaps into place on first paint.
Evidence: frontend/src/components/ui/UiSegmented.vue:1-81 (observed).

### Filter chips (`UIX-807`)

Chips are a horizontally scrolling row of pill buttons; the selected one inverts
(fg-on-bg) and is `aria-pressed`, others are neutral surface tones. A chip may carry a
count shown in tabular figures.
Evidence: frontend/src/components/ui/UiChips.vue:1-32 (observed).

### Switch (`UIX-808`)

A switch is a `<label>` wrapping a visually-hidden `role="switch"` checkbox and a track +
knob; the knob slides via a transform (`translate-x-4`), the track tints accent when on, and
focus shows a visible outline. It supports a label, a description, a disabled state, and
`aria-label`/`aria-describedby` for labelling elsewhere.
Evidence: frontend/src/components/ui/UiSwitch.vue:1-49 (observed).

### Select and input (`UIX-809`)

The select is a **native** `<select>` (so phones get their native picker) skinned with an
optional leading icon and a trailing chevron, a hidden label for assistive tech, block or
inline sizing, and `sm`/`md` sizes. The text input is a bordered container with an optional
label, leading icon, suffix, error text (border turns danger, `aria-invalid`), hint text
(linked by `aria-describedby`), readonly styling, and a password reveal toggle; number
inputs coerce to numbers. Both emit `update:modelValue`.
Evidence: frontend/src/components/ui/UiSelect.vue:1-58 (observed);
frontend/src/components/ui/UiInput.vue:1-108 (observed).

### Buttons and icon buttons (`UIX-810`)

Buttons come in variants (primary, secondary, ghost, danger, invert, photo, plain) and
sizes (sm/md/lg); they render as a `<button>`, a router link (`to`) or an external anchor
(`href`, opening in a new tab with `rel="noopener"`). A `loading` state swaps the leading
icon for a spinner with an out-in transition and sets `aria-busy`/`aria-disabled`; disabled
buttons dim. All buttons carry a shared `press` motion. Icon buttons are the square
icon-only variant used throughout chrome (menu triggers, close buttons, transport).
Evidence: frontend/src/components/ui/UiButton.vue:1-96 (observed);
frontend/src/components/ui/UiIconButton.vue (observed).

### Progress and skeletons (`UIX-811`)

Progress bars are `role="progressbar"` with 0–100 ARIA values; a determinate bar is a
full-width fill **translated** back by the remaining percentage (so its rounded end keeps
its shape), and an indeterminate mode runs a moving indicator. Skeletons stand in for
loading content and **only appear if the wait lasts** (the sheen is held back so a quick
load never flashes); a `glass` variant is used on the dark Now-playing surface. Reusable
skeletons exist for a panel (`UiPanelSkeleton`), a page (`PageSkeleton`) and rows
(`UiSkeletonRows`). On-demand parts of a page (a settings section, a now-playing panel) are
loaded through `lazyComponent`, which shows `UiPanelSkeleton` while the chunk loads with
`delay: 0` (the skeleton self-delays).
Evidence: frontend/src/components/ui/UiProgress.vue:1-39 (observed);
frontend/src/components/ui/UiSkeleton.vue:1-17 (observed);
frontend/src/components/ui/lazy.js:1-10 (observed).

### Empty state (`UIX-812`)

An empty state is a dashed-border panel with a circular icon, a title (required), optional
body text and a default slot for actions (e.g. a call-to-action button), centred with a max
text width.
Evidence: frontend/src/components/ui/UiEmpty.vue:1-28 (observed).

### Badges and small markers (`UIX-813`)

`UiBadge` is a small pill with tones (accent, warn, danger, neutral, spotify, ytm —
`ytm` marks a YouTube-Music source) and an optional icon. Smaller specific markers include
`SourceBadge` (where a song came from), `ExplicitBadge`, `ExperimentalBadge`, and `EqBars`
(the animated "now playing" equalizer glyph). Cover art renders through `CoverArt`.
Evidence: frontend/src/components/ui/UiBadge.vue:1-31 (observed);
frontend/src/components/ui/{SourceBadge,ExplicitBadge,ExperimentalBadge,EqBars,CoverArt}.vue (observed).

### Icon system (`UIX-814`)

Icons come from one registry (`icons.js`) that maps a name to an SVG path set, so components
reference icons by name (`<AppIcon name="x" />`) with a size and stroke width. This is the
single source of iconography across the UI.
Evidence: frontend/src/components/ui/icons.js (observed);
frontend/src/components/ui/AppIcon.vue (observed).

### Global search box (`UIX-815`)

The search box is a `role="search"` form that **classifies what is typed** into: empty, a
search query, a supported link (Spotify / YouTube / Deezer / SoundCloud → track, album,
playlist or artist), or an unsupported link. For a supported link the icon becomes a link
icon, the field border tints accent, and a green "Open" submit button appears; for a query,
submitting navigates to the Search route; for an unsupported link, submitting raises an
error toast. It shows a clear button when non-empty, and the `⌘K`/`Ctrl K` hint when empty
and wide. It stays in sync with the current route (reflecting the searched query, or the
pasted URL on the Link/TopSongs routes) and exposes a focus hook (used by the shortcut).
Evidence: frontend/src/components/shell/GlobalSearch.vue:1-106 (observed);
frontend/src/lib/input.js:1-126 (observed).

### Keyboard shortcuts (`UIX-816`)

A single global `keydown` handler drives playback and navigation: Space play/pause; ←/→ seek
(±5 s, Shift for previous/next); ↑/↓ volume (±5 %); M mute; S shuffle; R repeat; L lyrics
(hidden when lyrics are off); Q queue; E equalizer; `/` and `Ctrl/⌘ K` focus search; `?`
help; Escape closes Now playing (or, when a modal is open, closes the top modal). Two-key
`G` sequences jump to a route (G then L/D/H/M/S → Library/Queue/Home/Monitor/Settings)
within a short window. Shortcuts are ignored while typing in a field and while any modal is
open (Escape/close still work); `Ctrl/⌘ F` is handled by the playlist page itself.
Evidence: frontend/src/components/shell/shortcuts.js:1-166 (observed).

### Help / shortcuts dialog (`UIX-817`)

Pressing `?` opens a `role="dialog"` listing the keyboard shortcuts in a two-column grid
of key/description rows with `kbd` chips; it appears instantly (no transition, because it
is opened straight from a key press). It lists only the shortcuts that apply (e.g. the
lyrics shortcut is omitted when lyrics are off) and moves focus to its close button on open.
Evidence: frontend/src/components/shell/ShortcutsDialog.vue:1-70 (observed);
frontend/src/components/shell/shortcuts.js:29-32 (observed).

### "What's new" dialog (`UIX-818`)

After an update, the first signed-in visit opens a dialog with the release's highlights
(each a bullet with a sparkle icon), an intro line naming the version, a "star the repo"
nudge, and footer buttons to the changelog (external) and "Got it". When the release has no
written highlights it shows a fallback line and just the changelog link. It is opened either
automatically (once per new version, gated so it never stacks with the password prompt) or
by hand from Settings → About, and closing marks the version seen.
Evidence: frontend/src/components/shell/WhatsNewDialog.vue:1-82 (observed);
frontend/src/model/whatsNew.js:1-54 (observed); frontend/src/lib/whatsNew.js:1-100 (observed).

### Default-password prompt (`UIX-819`)

When someone is signed in with the shipped default password, a modal suggests changing it,
once per browser session and until it is changed; its buttons are "Later" and "Change
password" (the latter routes to Settings → General). It is scheduled so it does not appear
at the same time as the "What's new" dialog.
Evidence: frontend/src/components/shell/DefaultPasswordPrompt.vue:1-42 (observed).

### Sign-in screen (`UIX-820`)

While this browser is not signed in, the whole app is replaced by a centred sign-in card:
logo, title, body, and — depending on server capabilities — a local username/password form
(with a password-reveal input, submit disabled until both fields are filled, error and rate
limit ("too many") messages) and/or an OIDC button. A server upgraded from a version without
accounts shows a one-time notice modal with the generated credentials; an `auth_error=oidc`
query shows an OIDC failure line. Sign-in success reloads the page so every store restarts.
Evidence: frontend/src/components/shell/SignIn.vue:1-170 (observed);
frontend/src/model/auth.js:36-55 (observed).

### Motion and reduced motion (`UIX-821`)

Transitions are token-driven (`--dur-fast/base/slow`, soft easings) and applied via `press`
and `transition-press` utilities and named Vue transitions (`modal`, `menu`, `toast`,
`swap`, `list`, page transition). Components that animate children (a modal, whose overlay
stays while backdrop/panel animate) pass an explicit transition duration via
`useMotionDuration`, because Vue only reads the root's own transition. Under the system's
**reduced-motion** setting, durations collapse to zero (CSS ends every transition at once)
and the JS helpers report the reduce state so components can suppress decorative motion
(the equalizer bars, the launcher pulse, menu origin animation, etc.).
Evidence: frontend/src/lib/motion.js:1-49 (observed);
frontend/src/styles/motion.css (observed); frontend/src/styles/tokens.css (observed).

### Internationalisation and language selection (`UIX-822`)

The UI ships **14 locales** — English, Spanish, Portuguese (BR), Greek, French, Turkish,
Hungarian, Bulgarian, German, Korean, Russian, Chinese (Simplified), Chinese (Traditional)
and Italian — with English as the in-bundle fallback; every other locale is fetched lazily
the first time it is shown. The chosen language persists under `downtify-locale` and sets
the document's `lang`. The translator `t(key, params)` resolves dotted keys, applies
`Intl` number formatting to numeric params, and supports plural messages via
`Intl.PluralRules` (picking from the `zero/one/two/few/many/other` forms); a missing key
falls back to English and then to the key itself. On load, the app defers mounting until the
saved language is on screen (so the first paint is already localised); switching keeps the
previous language visible until the new one is fetched, then swaps — never flashing English.
The language picker lists all 14 by native name.
Evidence: frontend/src/i18n/index.js:1-169 (observed);
frontend/src/main.js:9-11 (observed).

### Global overlay stacking order (`UIC-830`)

Portalled overlays follow a fixed stacking order that the behaviour depends on: menus at z-70,
modals at z-80, confirm dialogs at z-90, and toasts at z-100 (above everything, so a result
toasted from inside a modal is visible). The help dialog also sits at z-80.
Evidence: frontend/src/components/ui/UiMenu.vue:15 (observed);
frontend/src/components/ui/UiModal.vue:6 (observed);
frontend/src/components/ui/UiDialog.vue:9 (observed);
frontend/src/components/ui/UiToasts.vue:5 (observed).

## Desktop vs mobile (summary)

| Aspect | Phone | From `sm` (640) up |
| --- | --- | --- |
| Modal / dialog (`UIX-800`) | Bottom sheet (`items-end`, top-rounded) | Centred card (`sm:items-center sm:p-4`) |
| Modal footer | Stacked (`flex-col-reverse`) | Right-aligned row |
| Modal initial focus (coarse pointer) | Panel itself (no keyboard pop-up) | First field, else first button |
| Select (`UIX-809`) | Native `<select>` picker | Same control, styled |
| Toasts / shortcuts grid | Single column | Shortcuts grid becomes two columns |
| Search shortcut hint | Hidden | Shown from `lg` up |

Evidence: frontend/src/components/ui/UiModal.vue:6,50,144-151 (observed);
frontend/src/components/ui/UiSelect.vue:16-30 (observed);
frontend/src/components/shell/ShortcutsDialog.vue:26 (observed);
frontend/src/components/shell/GlobalSearch.vue:36-39 (observed).

## Compatibility & deviations

- The rebuilt UI MUST keep the modal accessibility contract: `role="dialog"`/`alertdialog`,
  `aria-modal`, labelled title, focus trap, focus restoration, body-scroll lock, and the
  "backdrop closes only if the press started on it" rule. These are the behaviours assistive
  tech and touch users rely on.
  Evidence: frontend/src/components/ui/UiModal.vue:79-156 (observed).
- The rebuilt UI MUST keep the fixed overlay stacking order (menu 70 < modal 80 < dialog 90 <
  toast 100); confirmations raised from inside modals and toasts raised from inside modals
  depend on it.
  Evidence: frontend/src/components/ui/{UiMenu,UiModal,UiDialog,UiToasts}.vue (observed).
- The rebuilt UI SHOULD keep the edge-flipping, height-capped, trigger-anchored menu
  placement; anchored drift is a visible regression and the cap is a documented fix.
  Evidence: frontend/src/lib/menuPlacement.js:1-71 (observed).
- The rebuilt UI MUST keep the keyboard contract and its suppression rules (no shortcuts
  while typing or while a modal is open; `/` and `Ctrl/⌘ K` focus search; `?` opens help;
  `G` sequences). Users and the help dialog document exactly these.
  Evidence: frontend/src/components/shell/shortcuts.js:1-166 (observed).
- The rebuilt UI SHOULD keep the 14-locale list, the `downtify-locale` key, the lazy loading,
  the English fallback and the plural rules; a different locale set or key changes the i18n
  contract.
  Evidence: frontend/src/i18n/index.js:11-26 (observed).
- The rebuilt UI SHOULD keep honouring reduced-motion by collapsing durations and suppressing
  decorative animation.
  Evidence: frontend/src/lib/motion.js:12-28 (observed).
- **Deviation from a component-library assumption:** these are hand-built primitives
  (Tailwind classes + a small amount of JS), not a third-party design-system library. A
  rebuild MAY use a library only if it reproduces the same visible behaviour and the same
  ARIA contract.
  Evidence: frontend/src/components/ui/ (directory listing) (observed).

## Open questions

- **Q-1. Full transition token values.** The `--dur-*`/easing token values live in
  `styles/tokens.css`/`motion.css`; only their usage is described here. Impact: low — a
  rebuild may pick any values that read the same. (documented in the styles; not transcribed
  here.)
- **Q-2. Focus-visible ring system.** A consistent focus-visible treatment was observed on
  individual controls (switch, buttons) but a single global focus-ring rule was not
  established. Impact: medium for accessibility. (unknown.)
- **Q-3. Menu/modal RTL behaviour.** No RTL logic was found in the primitives; whether an RTL
  locale is expected is unknown. Impact: medium if RTL is required. (unknown.)
- **Q-4. i18n missing-key reporting.** `t()` returns the key when a translation is missing
  but no dev-time warning was observed. Impact: low. Evidence:
  frontend/src/i18n/index.js:119-134 (observed).
- **Q-5. Toast maximum count.** The store does not cap the number of live toasts; whether a
  cap exists in practice (e.g. by callers) is unknown. Impact: low.
  Evidence: frontend/src/model/ui.js:13-18 (observed).

## Evidence index

- frontend/src/components/ui/UiModal.vue:1-157 — modal/sheet, focus, scroll lock, backdrop.
- frontend/src/components/ui/UiDialog.vue:1-68 — confirm dialog.
- frontend/src/components/ui/UiToasts.vue:1-58 — toasts.
- frontend/src/components/ui/UiMenu.vue:1-198 — menu, placement, keys.
- frontend/src/components/ui/UiTabs.vue:1-98 — tabs and sliding underline.
- frontend/src/components/ui/UiSegmented.vue:1-81 — segmented control.
- frontend/src/components/ui/UiChips.vue:1-32 — filter chips.
- frontend/src/components/ui/UiSwitch.vue:1-49 — switch.
- frontend/src/components/ui/UiSelect.vue:1-58, frontend/src/components/ui/UiInput.vue:1-108 —
  select and input.
- frontend/src/components/ui/UiButton.vue:1-96, frontend/src/components/ui/UiIconButton.vue —
  buttons.
- frontend/src/components/ui/UiProgress.vue:1-39, frontend/src/components/ui/UiSkeleton.vue:1-17,
  frontend/src/components/ui/{UiPanelSkeleton,PageSkeleton,UiSkeletonRows}.vue,
  frontend/src/components/ui/lazy.js:1-10 — progress and loading shapes.
- frontend/src/components/ui/UiEmpty.vue:1-28 — empty state.
- frontend/src/components/ui/UiBadge.vue:1-31 and the marker components.
- frontend/src/components/ui/icons.js, frontend/src/components/ui/AppIcon.vue — icons.
- frontend/src/components/shell/GlobalSearch.vue:1-106, frontend/src/lib/input.js:1-126 —
  global search and input classification.
- frontend/src/components/shell/shortcuts.js:1-166 — shortcuts; ShortcutsDialog.vue:1-70 — help.
- frontend/src/components/shell/WhatsNewDialog.vue:1-82 — what's new.
- frontend/src/components/shell/DefaultPasswordPrompt.vue:1-42 — password prompt.
- frontend/src/components/shell/SignIn.vue:1-170 — sign-in screen.
- frontend/src/lib/menuPlacement.js:1-71 — menu placement/flip.
- frontend/src/lib/motion.js:1-49 — motion helpers and reduced motion.
- frontend/src/i18n/index.js:1-169 — locales, loading, `t()`, plural.
- frontend/src/model/ui.js:1-119 — toast/confirm/modal stores.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
