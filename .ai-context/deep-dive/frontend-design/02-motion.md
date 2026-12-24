# Frontend — motion (`MOTION-*`)

The app's transitions, skeletons and loaders, recorded so they can be reproduced from `.ai-context/` alone. Sources: `frontend/src/styles/motion.css` (transitions, skeletons, loaders) and the motion tokens + keyframes in `frontend/src/styles/tokens.css`. Deep-dive track; CSS sketches belong here.

**Motion rules the code states** (`motion.css` header): entries are opacity + a short lift + a blur that sharpens; exits are faster and smaller than entries; anything done all day long (page change, menu, play/pause, keyboard) is fast or not animated; only `opacity`, `transform`/`translate`/`scale`, `filter` and `clip-path` move — **never** `width`, `height`, `top` or `left`.

## Motion tokens (reference)

| Token | Value | Note |
| --- | --- | --- |
| `--ease-out-soft` | `cubic-bezier(0.22, 1, 0.36, 1)` | arrivals (fast start, gentle stop) |
| `--ease-in-soft` | `cubic-bezier(0.55, 0, 1, 0.45)` | departures |
| `--ease-in-out-soft` | `cubic-bezier(0.65, 0, 0.35, 1)` | on-screen changes and loops |
| `--ease-drawer` | `cubic-bezier(0.32, 0.72, 0, 1)` | edge-sliding sheets (the iOS sheet curve) |
| `--dur-instant` | `100ms` | |
| `--dur-fast` | `150ms` | press/hover |
| `--dur-base` | `200ms` | menu |
| `--dur-slow` | `300ms` | dialog/toast |
| `--dur-sheet` | `420ms` | a sheet sliding from an edge |

Rule of thumb the file states: smaller/more frequent things are faster; an exit uses the step below its enter. The bare `ease`/`ease-in-out` are never used.

## Ambient animations (keyframes)

| ID | Name | What it animates | Duration / easing | Loop | Reduced-motion | Meaning |
| --- | --- | --- | --- | --- | --- | --- |
| MOTION-01 | `rise` (`--animate-rise`) | a section arriving with the page: opacity + `translateY(10px)`→none | 360ms `--ease-out-soft`, `both` | no | global 1ms override | entrance (meaningful) |
| MOTION-02 | `reveal` (`--animate-reveal`) | what replaces a skeleton: opacity + `translateY(4px)`→none | 280ms `--ease-out-soft`, `both` | no | global 1ms | entrance (meaningful) |
| MOTION-03 | `materialize` (`--animate-materialize`) | a small surface coming into focus: opacity + `translateY(6px)` + `blur(4px)`→none | 320ms `--ease-out-soft`, `both` | no | global 1ms | entrance (meaningful) |
| MOTION-04 | `eq` (`--animate-eq`) | equaliser bars `scaleY(0.35↔1)` | 1s `--ease-in-out-soft` | infinite | global 1ms | playing indicator (meaningful) |
| MOTION-05 | `shimmer` (`--animate-shimmer`) | a sheen `background-position 200%→-200%` | 1.6s `linear` | infinite | global 1ms | loading (decorative) |

`rise` deliberately has **no blur** (it can be the whole page; blurring that much is costly on a phone) — evidence: `tokens.css` `@keyframes rise` comment.

## Component transitions

Each is a Vue `<Transition>` class set (a `-enter-active`/`-leave-active` pair plus `-enter-from`/`-leave-to`), not a keyframe loop unless noted. "Meaningful" = carries a state change; "decorative" = polish only.

| ID | Transition name | Trigger | Enter | Leave | Reduced-motion | Meaning |
| --- | --- | --- | --- | --- | --- | --- |
| MOTION-06 | `.skeleton` + `::after` | content still loading | `skeleton-in` 200ms `--ease-out-soft` **delayed 120ms**; sweep `skeleton-sweep` 1.6s `--ease-in-out-soft` | — | `::after { display: none }` (still skeleton) | loading (decorative) |
| MOTION-07 | `.progress-indeterminate` | a bar of unknown length | `translateX(-100%)→250%`, 1.4s `--ease-in-out-soft`, infinite (40% segment) | — | `width:100%; animation:none; opacity:0.4` | loading (meaningful) |
| MOTION-08 | `page` | route change | opacity `--dur-base` + transform `--dur-slow` `--ease-out-soft`; from `opacity:0; translateY(6px)` | opacity `--dur-instant` `--ease-in-soft` | global 1ms | route change (meaningful) |
| MOTION-09 | `fade` | generic show/hide | opacity `--dur-base` `--ease-out-soft` | opacity `--dur-fast` `--ease-in-soft` | global 1ms | (meaningful) |
| MOTION-10 | `reveal` (class set) | skeleton → content | opacity + `translateY(4px)` `--dur-slow` | `display:none` (instant, no shared frame) | global 1ms | content arrival (meaningful) |
| MOTION-11 | `modal` (backdrop + panel) | dialog open | backdrop opacity `--dur-slow`; panel opacity+transform+filter `--dur-slow` `--ease-out-soft`; from `translateY(8px) scale(0.97) blur(4px)` | backdrop `--dur-base`; panel `--dur-fast` `--ease-in-soft`; to `scale(0.98) blur(2px)` | global 1ms | modal (meaningful) |
| MOTION-12 | `modal-edge` / `modal-sheet` | bottom sheet | `translateY(calc(100%+1rem))`, `--dur-sheet` `--ease-drawer` | `--dur-slow` `--ease-drawer` | global 1ms | sheet open/dismiss (meaningful) |
| MOTION-13 | `menu` | menu/popover open (dozens/session) | opacity `--dur-fast` + transform `--dur-base` `--ease-out-soft`; from `scale(0.95)`, transform-origin at the trigger | opacity+transform `--dur-instant` `--ease-in-soft`; to `scale(0.98)` | global 1ms | menu (meaningful) |
| MOTION-14 | `toast` (+ `toast-move`) | notification | opacity `--dur-slow` + transform `--dur-sheet` + filter `--dur-slow`; from `translateY(12px) scale(0.97) blur(4px)` | `--dur-fast` `--ease-in-soft`; to `scale(0.97) blur(2px)` | global 1ms | notification (meaningful) |
| MOTION-15 | `float-bar` | mini player / selection bar | opacity `--dur-slow` + transform `--dur-sheet`; from `translateY(16px)` | `--dur-base` `--ease-in-soft`; to `translateY(8px)` | global 1ms | bar appear (meaningful; **no blur** — they are frosted glass) |
| MOTION-16 | `now-playing` | now-playing screen | opacity `--dur-slow` + transform `--dur-sheet`; from `translateY(24px) scale(0.98)`; on phones `<48rem` transform-only `--dur-sheet` `--ease-drawer` from `translateY(100%)` | `--dur-base` `--ease-in-soft`; phone `--dur-slow` `--ease-drawer` | global 1ms | screen open (meaningful) |
| MOTION-17 | `list` (+ `list-move`) | row added/removed in a short list | opacity+transform `--dur-base`; from `translateY(-4px)` | `--dur-fast` `--ease-in-soft`; to `scale(0.98)` | global 1ms | list change (meaningful) |
| MOTION-18 | `swap` | one icon becomes another (`mode="out-in"`) | opacity+transform+filter `--dur-fast`; from `scale(0.8) blur(2px)` | `--dur-instant` `--ease-in-soft` | global 1ms | state change (meaningful) |
| MOTION-19 | `text-swap` | a line of text replaced | opacity+transform+filter `--dur-base`; from `translateY(4px) blur(2px)` | `--dur-instant` `--ease-in-soft`; to `blur(2px)` | global 1ms | label change (meaningful) |
| MOTION-20 | `collapse` | something opens below its header | opacity+transform `--dur-base`; from `translateY(-4px)` | `--dur-instant` `--ease-in-soft` | global 1ms | expand (meaningful) |

### Shared mechanics

- **`@utility press`** — `:active:not(:disabled,[aria-disabled='true']) { scale: 0.97 }`: tactile press feedback.
- **`@utility transition-press`** — transitions `color, background-color, border-color, opacity, box-shadow, scale` at `--dur-fast` `--ease-out-soft`; the colour changes of a hover plus the press.
- **MOTION-11 modal** uses an explicit `:duration` (lib/motion.js → `useMotionDuration`) on the overlay root, because the overlay itself does not move — its `.modal-backdrop` fades while `.modal-panel` comes in.
- **One-shot highlight (`MOTION-21`)** — `.setting-found` runs `setting-found` 2s `ease-out`: tints the panel with `accent @16%` + an inset 2px accent ring, then clears; the setting a search result leads to lights up. Meaningful (search result); not override-looped, uses the global 1ms.

## View Transitions API (`MOTION-22`)

When the browser supports it and `router/viewTransition.js` sets `data-view-transition="on"` on `<html>`, the browser's View Transitions API **replaces** the JS `page` transition — the two must not run together. `motion.css` turns the `page-*` classes into no-ops (`transition: none`, final state) and drives `::view-transition-old(root)` (`view-transition-out`, `--dur-instant` `--ease-in-soft`) and `::view-transition-new(root)` (`view-transition-in`, `--dur-base` `--ease-out-soft`, from `translateY(6px)`) instead. The new page rises as it fades in, matching the JS transition. Meaningful (route change).

## Reduced motion (`MOTION-23`)

Two layers:

1. **Global** (`tokens.css`): `@media (prefers-reduced-motion: reduce)` sets on everything `animation-duration: 1ms`, `animation-iteration-count: 1`, `transition-duration: 1ms`, `scroll-behavior: auto`, all `!important` — animations/transitions end at once in their final state, so nothing moves but every layout lands where it should.
2. **Loop replacements** (`motion.css`): `.skeleton::after { display: none }` (a plain skeleton, no sweep); `.progress-indeterminate { width: 100%; animation: none; opacity: 0.4 }` (a dimmed full bar, no travel).

Every animation above has a reduced-motion path (the global rule, plus these loop swaps where a loop would otherwise run).

## Evidence

`frontend/src/styles/motion.css` (observed, read in full) and `frontend/src/styles/tokens.css` (observed, read in full). Durations, easings and keyframe values are the declared values. The reduced-motion behaviour is the declared rule, not an observed run. Triggers are read from the file's own component comments; where a comment is absent the trigger is the transition's name and is labelled by context.
