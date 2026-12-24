# Frontend — design tokens (`TOKEN-*`)

The visual system of the Downtify 3.0 web app, recorded so it can be reproduced from `.ai-context/` alone. Source of truth: `frontend/src/styles/tokens.css` (shared by the web app and the docs site; each consumer brings its own Tailwind and fonts). This is the **deep-dive track** — CSS-like sketches belong here, never in `.ai-context/reconstruction/`.

The system is called **Nocturne**. Three themes share one set of CSS variables: dark (default `:root`), `grey` and `light` are a variable swap on `<html data-theme="grey|light">`. Colours are declared as `--c-*` variables and mapped onto Tailwind utilities by `@theme inline` (so `bg-surface`, `text-muted`, `border-line` exist as utilities). A token is cited by name; its raw value is evidence.

## Colour palette (`TOKEN-C*`)

All values are the dark theme (`:root`); the grey/light overrides are in the theming section below.

| ID | Token | Tailwind name | Dark value | Meaning |
| --- | --- | --- | --- | --- |
| TOKEN-C01 | `--c-bg` | `bg` | `#0b0c0e` | app background |
| TOKEN-C02 | `--c-side` | `side` | `#0f1012` | sidebar |
| TOKEN-C03 | `--c-surface` | `surface` | `#141518` | card/panel surface |
| TOKEN-C04 | `--c-surface-2` | `surface-2` | `#1a1b1f` | second-level surface (also the skeleton base) |
| TOKEN-C05 | `--c-raised` | `raised` | `#25262b` | raised element |
| TOKEN-C06 | `--c-line` | `line` | `#1c1d21` | hairline border |
| TOKEN-C07 | `--c-line-2` | `line-2` | `#1f2025` | second border |
| TOKEN-C08 | `--c-line-3` | `line-3` | `#26272c` | third border (also scrollbar thumb) |
| TOKEN-C09 | `--c-text` | `fg` | `#ecedef` | primary text |
| TOKEN-C10 | `--c-text-2` | `fg-2` | `#d3d5da` | secondary text |
| TOKEN-C11 | `--c-text-3` | `fg-3` | `#b5b8bf` | tertiary text |
| TOKEN-C12 | `--c-muted` | `muted` | `#8b8f98` | muted text |
| TOKEN-C13 | `--c-faint` | `faint` | `#5d616a` | faint text (eyebrows) |
| TOKEN-C14 | `--c-accent` | `accent` | `#1ad05c` | brand accent / focus ring |
| TOKEN-C15 | `--c-accent-hi` | `accent-hi` | `#48dd87` | accent hover |
| TOKEN-C16 | `--c-on-accent` | `on-accent` | `#04140a` | text on accent |
| TOKEN-C17 | `--c-danger` | `danger` | `#f26d6d` | error |
| TOKEN-C18 | `--c-warn` | `warn` | `#e8b04b` | warning |
| TOKEN-C19 | `--c-glass` | `glass` | `rgb(22 23 27 / 0.86)` | frosted-glass fills |
| TOKEN-C20 | `--c-invert` | `invert` | `#ecedef` | inverted surface |
| TOKEN-C21 | `--c-on-invert` | `on-invert` | `#0b0c0e` | text on inverted |
| TOKEN-C22 | `--c-src-ytm` | `src-ytm` | `#ff4e45` | YouTube Music source |
| TOKEN-C23 | `--c-src-yt` | `src-yt` | `#ff7a6b` | YouTube source |
| TOKEN-C24 | `--c-src-slskd` | `src-slskd` | `#5fc0f5` | slskd source |
| TOKEN-C25 | `--c-src-soundcloud` | `src-soundcloud` | `#ff7b33` | SoundCloud source |
| TOKEN-C26 | `--c-spotify` | `spotify` | `#1ed760` | Spotify |
| TOKEN-C27 | `--c-deezer` | `deezer` | `#a238ff` | Deezer |

## Typography (`TOKEN-T*`)

| ID | Token | Value | Meaning |
| --- | --- | --- | --- |
| TOKEN-T01 | `--font-sans` | `'DM Sans Variable', 'Segoe UI', system-ui, sans-serif` | body font |
| TOKEN-T02 | `--font-display` | `'Sora Variable', 'Segoe UI', system-ui, sans-serif` | display/heading font |
| TOKEN-T03 | `.text-display` | `font-family: display; letter-spacing: -0.02em` | display heading treatment |
| TOKEN-T04 | `.tabular` | `font-variant-numeric: tabular-nums` | aligned numerals |
| TOKEN-T05 | `.eyebrow` | `font-size: 11px; weight 600; letter-spacing: 0.08em; uppercase; color faint` | small section label |

No full type scale (a named step ladder) is declared in `tokens.css`; sizes come from Tailwind's default scale plus the `.eyebrow` 11px and the `.text-display` treatment. A named type-scale token family is **unknown** in this file set.

## Radii (`TOKEN-R*`)

| ID | Token | Value | Meaning |
| --- | --- | --- | --- |
| TOKEN-R01 | `--radius-control` | `10px` | buttons, inputs, controls |
| TOKEN-R02 | `--radius-cover` | `12px` | artwork |
| TOKEN-R03 | `--radius-panel` | `18px` | panels, dialogs (also the settings-found highlight) |

## Shadows (`TOKEN-S*`)

| ID | Token | Dark value | Meaning |
| --- | --- | --- | --- |
| TOKEN-S01 | `--sh-float` | `0 20px 50px rgb(0 0 0 / 0.5)` | floating bars (mini player, selection bar) |
| TOKEN-S02 | `--sh-cover` | `0 10px 30px rgb(0 0 0 / 0.35)` | artwork |

## Breakpoints (`TOKEN-B*`)

| ID | Token / query | Value | Effect |
| --- | --- | --- | --- |
| TOKEN-B01 | `--breakpoint-xs` (`@theme`) | `400px` | extra-small breakpoint token |
| TOKEN-B02 | `@media (width < 40rem)` | `640px` | `.modal-sheet` becomes a bottom sheet (see `MOTION-*`) |
| TOKEN-B03 | `@media (width < 48rem)` | `768px` | `.now-playing-*` becomes a full bottom sheet (see `MOTION-*`) |

Base-layer layout facts (evidence, not token-ladder): `body { min-height: 100dvh }`; scrollbars are thin with a `--c-line-3` thumb on transparent.

## Spacing scale and z-layers

`tokens.css` declares **no** named spacing scale and **no** z-layer tokens; both are `unknown` here (spacing comes from Tailwind's default scale; stacking is set locally per component). Recorded as open unknowns `DD-2` / `DD-3` rather than guessed.

## Focus and selection (`TOKEN-F*`)

| ID | Rule | Value | Meaning |
| --- | --- | --- | --- |
| TOKEN-F01 | `:focus-visible` | `outline: 2px solid var(--c-accent); outline-offset: 2px` | visible focus ring |
| TOKEN-F02 | `::selection` | `background: color-mix(in srgb, accent 35%, transparent)` | text selection |
| TOKEN-F03 | `button:disabled` | `cursor: not-allowed` | disabled control |

## Theming (`TOKEN-TH*`)

Themes are a variable swap on `<html data-theme="…">`; dark is the default (`:root`). Two overrides exist:

- **grey** (`:root[data-theme='grey']`, `color-scheme: dark`) — the dark layout on mid greys with softer text, for long sessions. E.g. `--c-bg #2b2d31`, `--c-surface #313338`, `--c-text #e0e1e4`, `--c-accent #2bd468`, `--c-glass rgb(49 51 56 / 0.88)`. The file states text stays above 4.5:1 contrast.
- **light** (`:root[data-theme='light']`, `color-scheme: light`) — e.g. `--c-bg #f6f7f8`, `--c-side #ffffff`, `--c-text #0e0f11`, `--c-accent #0e9f48`, `--c-on-accent #ffffff`, `--c-glass rgb(255 255 255 / 0.88)`, shadows reduced (`--sh-float 0 16px 40px rgb(16 24 40 / 0.12)`).

What each theme overrides: the same full `--c-*` set (backgrounds, surfaces, lines, text, accent, semantics, glass, invert, source colours) plus the two shadows. The token **names** are identical across themes — one term, one meaning; only values change. A theme that overrides anything outside this set is not evidenced.

## Evidence

`frontend/src/styles/tokens.css` (observed, read in full). Every value above is the declared value. Values not declared in this file (spacing scale, type scale ladder, z-layers, container widths) are `unknown` and registered as `DD-2`/`DD-3`.
