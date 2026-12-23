# Target Architecture 08 — Frontend Target and Migration Path

> **Status: PROPOSED. Not observed, not approved.** A design opinion for
> `~/Projects/downtify-rust`, not a finding about the existing system.
>
> **Purpose.** This sub-document closes the target design in three parts: the
> **frontend target options** (keep the documented Vue SPA as the parity
> reference, or — optionally — build a Rust→WASM SPA), the **suggested migration
> path** from an empty repo to a usable product, and the **explicit non-claims**
> that bound what this whole folder asserts. The team needs this to know that a
> Rust frontend is never a parity requirement, and to sequence the build.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-801 | The documented Vue SPA is the frontend parity reference | proposed |
| TA-802 | A Rust→WASM SPA (Leptos/Dioxus) is optional, never a parity requirement | proposed |
| TA-803 | The frontend contract is the `API-*` surface; UI behaviour is documented in `web-frontend/` | proposed |
| TA-804 | Migration step 1 — skeleton, config, deploy, health, logging | proposed |
| TA-805 | Migration step 2 — persistence and auth | proposed |
| TA-806 | Migration step 3 — the download path with byte-for-byte tag verification | proposed |
| TA-807 | Migration step 4 — serving/WS, then monitor, then Subsonic | proposed |
| TA-808 | Migration step 5 — integrations last, each independent | proposed |
| TA-809 | Non-claim — no performance target is asserted | proposed |
| TA-810 | Non-claim — no state-machine formalization is asserted | proposed |
| TA-811 | Non-claim — this design is not approved | proposed |
| TA-812 | SSG present: `vite-ssg` prerenders the shell route only | observed (rebuild) |
| TA-813 | Shared JSON config generated for both sides; Vue now hydrates it at run time | observed (rebuild, resolved) |
| TA-814 | View Transition API now wired for the shell (route-keyed, reduced-motion aware) | observed (rebuild, resolved) |
| TA-815 | Zoom suppression: full viewport preserved through SSG + coarse-pointer 16px guard | observed (rebuild, resolved) |
| TA-816 | Player: one shared audio element + gesture unlock + Media Session re-assert + one-ahead prefetch | observed (rebuild) |
| TA-817 | Service worker caches images only; audio/streaming stays Range-safe | observed (rebuild) |
| TA-818 | Optimisation posture: long-cached vendor/i18n chunks; config defects fixed | observed (rebuild, resolved) |

## Scope

In scope: the frontend target choice, the migration path, and the non-claims.
Out of scope: the UI behaviour itself (owned by `web-frontend.md` and
`web-frontend/`), the API shapes (sub-document 06, `api-contracts/`) and the
build/host mechanics (sub-document 02).

## Body

### Frontend target options (ta-801…ta-803)

**TA-801 — The Vue SPA is the parity reference.** The rebuild keeps the
**documented Vue SPA** as the parity reference for user-visible behaviour. That UI
is now in scope as a deliverable and is documented in `web-frontend.md` and
`web-frontend/` (shell, navigation/routing, desktop layout, mobile layout,
per-screen inventory, player/now-playing, client state/API map, interaction
patterns). Rebuilding it in Vue — or any stack that reproduces the documented
behaviour — satisfies parity. *Observed baseline:* a Vue 3 SPA built with Vite,
`vue-router` in history mode, module-level reactive singletons (no Pinia/Vuex),
14 locale bundles, PWA-installable. Evidence:
`.ai-context/reconstruction/web-frontend.md:15-35`.

**TA-802 — A Rust→WASM SPA is optional.** A Rust→WASM single-page app (e.g.
Leptos or Dioxus) is a permitted **optional** target only; it is **never required
for parity**. Adopting it changes no contract: the backend still serves a compiled
static bundle the same way (TA-608), and the UI must still reproduce the
`web-frontend/` behaviour. Evidence for the served-bundle shape:
`.ai-context/reconstruction/deployment-architecture.md:68-70,88`.

**TA-803 — The frontend contract.** Whatever the frontend stack, its contract is
the `API-*` surface plus the documented UI behaviour: routing/redirects, the auth
gate, the player/sync behaviour and the interaction vocabulary. The rebuild MUST
NOT change the `API-*` shapes to suit a different UI framework. Evidence:
`.ai-context/reconstruction/web-frontend.md:5-13,50-61`.

### Suggested migration path (ta-804…ta-808)

The path follows dependency order; each step is independently runnable and
testable. It mirrors `rebuild-guide.md` §3.

**TA-804 — Step 1: skeleton, config, deployment.** Stand up the process, the two
volumes (`/downloads`, `/data`), the env precedence, port resolution, the health
endpoint and logging with redaction. Maps to sub-documents 02 and 06 and
`deployment-architecture.md` / `operational-requirements.md`. Evidence:
`.ai-context/reconstruction/rebuild-guide.md:45-48`.

**TA-805 — Step 2: persistence and auth.** A dialect-agnostic store layer with
SQLite default and optional PostgreSQL (sub-document 04), the `DATA-*` stores and
migration markers, then accounts, scrypt hashing, sessions, device tokens, the
ranked scope model, a default-deny route table, and the signed-URL / WS-ticket
mechanics (sub-document 07). Evidence:
`.ai-context/reconstruction/rebuild-guide.md:49-55`.

**TA-806 — Step 3: the download path with byte-for-byte tag verification.** Bring
the acquisition → convert → tag pipeline up with a **fixed test track**, verifying
tags byte-for-byte against the recorded rules (TA-711) and loudness against the
retained `ffmpeg` measurement (TA-712). Evidence:
`.ai-context/reconstruction/rebuild-guide.md:56-62`,
`.ai-context/reconstruction/target-architecture.md:166-172` (pre-expansion §9).

**TA-807 — Step 4: serving, WebSocket, monitor, Subsonic.** Add file serving, the
range/transcode marker and the `API-30` WS events; then the 60 s monitor sweep and
the never-give-up backoff; then the Subsonic bridge with its in-body error
convention. Evidence: `.ai-context/reconstruction/rebuild-guide.md:65-70`.

**TA-808 — Step 5: integrations last.** Add the integrations last; each is
independent per `integration-contracts.md` and off-and-inert until enabled.
Evidence: `.ai-context/reconstruction/rebuild-guide.md:71-74`,
`.ai-context/reconstruction/integration-contracts.md:311-315`.

### Explicit non-claims (ta-809…ta-811)

**TA-809.** No performance target is asserted here;
`non-functional-requirements.md` is **not-yet-investigated**. Evidence:
`.ai-context/reconstruction/index.md:78`.

**TA-810.** No state-machine formalization is claimed; `state-machines.md` is
**not-yet-investigated**. Evidence: `.ai-context/reconstruction/index.md:77`.

**TA-811.** This design is **not approved**. It is a starting hypothesis for the
rebuild team, to be revised against the contract documents. Evidence:
`.ai-context/reconstruction/target-architecture.md:3-8,174-181` (pre-expansion header and §10).

### Implemented rebuild frontend — status record (ta-812…ta-818)

> **Classification note.** The rows below are **observed** on the frontend of the
> actual rebuild repository (`~/Projects/downtify-rust/frontend`), not a
> proposal — the rest of this document stays PROPOSED. They record how the
> shipped Vue frontend answers six feature goals the rebuild team set for it
> (static generation, a shared config, View Transitions, PWA zoom suppression,
> frontend optimisation, and a reliable PWA player). They do **not** relax
> `TA-801`…`TA-811`.

**TA-812 — SSG is present, but shell-only.** The frontend build is
`vite-ssg build`; it prerenders exactly one route — the app shell (`/`) — to
static HTML that carries the hydration marker (`data-server-rendered="true"`),
and every deeper route is client-only, served by the service worker's
`navigateFallback`. Hydration therefore applies to the shell; deeper routes are
an ordinary SPA. Evidence: `frontend/package.json:5-13`,
`frontend/src/main.ts:19-29`, `frontend/dist/index.html:58`,
`frontend/vite.config.ts:89-93` (observed).

**TA-813 — The shared config reaches both Rust and Vue; Vue hydrates it at run
time.** One generator projects `config/downtify.config.json` into
`frontend/src/generated/app-config.ts` and
`crates/downtify-core/src/generated/config.rs`, and a check script fails on a
stale artifact. Rust reads the generated **Rust constants** at compile time. On
the Vue side the generated **TS module is now imported at run time**:
`frontend/src/config.ts` imports `appConfig` and exposes `API_PREFIX`/`WS_PATH`
from it, and `frontend/src/model/api.js`'s `socketURL()` consumes the hydrated
`config.WS_PATH`. `vite.config.ts` still reads the same module for the web-app
manifest and dev-server proxy. The goal's second half ("VueJS shall hydrate that
config" at run time) is therefore **met**. The remaining Rust-side alignment
(server honouring the same shared values) is sequenced as **`RG-STEP-11`** in
`rebuild-guide/02-build-order.md`. Evidence: `scripts/gen-config.mjs:1-23`,
`scripts/check.sh:34`, `frontend/src/config.ts:31-44`,
`frontend/src/model/api.js` (`socketURL`), `frontend/vite.config.ts:8,14`,
`frontend/src/generated/app-config.ts` (observed; resolved).

**TA-814 — The View Transition API is now used for the shell.** A new
`frontend/src/router/viewTransition.js` wires `document.startViewTransition`
around route changes: `installViewTransitions(router)` (called from `main.ts`
after hydration) registers a `router.beforeResolve` guard that starts a
transition **only when the route's `viewKey` changes**, sets
`document.documentElement.dataset.viewTransition = 'on'`, and resolves on
`nextTick()`. It honours `prefers-reduced-motion` (skips entirely) and no-ops
where `document.startViewTransition` is unsupported. `frontend/src/styles/motion.css`
adds the cross-fade keyframes and neutralises the JS `page-*` transition while the
native one runs (via `html[data-view-transition='on']`). The Vue `<Transition>`
keyed on `viewKey` remains the fallback. The PWA-grade route/cross-document View
Transition is therefore **present**. Evidence:
`frontend/src/router/viewTransition.js`, `frontend/src/main.ts:29-41`,
`frontend/src/styles/motion.css` (view-transitions section) (observed; resolved).

**TA-815 — Zoom suppression is intact end-to-end.** The source document requests
`viewport-fit=cover, maximum-scale=1, user-scalable=no`, and the PWA layer
additionally blocks iOS `gesture*` events and multi-touch pinches. The SSG path
now **preserves the full viewport**: the app mounts with `ViteSSG(..., { useHead:
false })`, so vite-ssg installs no head manager and the prerendered
`dist/index.html` emits `index.html`'s head verbatim —
`frontend/dist/index.html:10` carries `content="width=device-width,
initial-scale=1, viewport-fit=cover, maximum-scale=1, user-scalable=no"`. A
second, independent guard in `frontend/src/styles/pwa.css` gives every form field
a 16px minimum under `@media (pointer: coarse)`, so a tapped input cannot
auto-zoom even where a browser ignores the viewport directives. Recorded as the
resolved defect **DEV-13**. Evidence: `frontend/index.html:12-15`,
`frontend/dist/index.html:10`, `frontend/src/pwa/ios.ts:10-41`,
`frontend/src/main.ts:29-41`, `frontend/src/styles/pwa.css:55-69` (observed;
resolved).

**TA-816 — The player is designed against the original's flakiness.** One shared
`<audio>` element for the whole app; audio unlocked on the first user gesture
(so a device told to sound by another device is not refused); Media Session
metadata and action handlers re-asserted whenever the app returns to the
foreground; the next stream resolved one track ahead with the server stream
cache warmed; a failed resolve skipped with a bounded failure count before
erroring; explicit playing/buffering/error state. Evidence:
`frontend/src/model/player.js:120-180,482-562,838-855,946-1040,1043-1104`,
`frontend/src/pwa/audio-lock.ts:16-21`,
`frontend/src/pwa/media-session.ts:15-28` (observed). See
`web-frontend/06-player-and-now-playing.md` for the behaviour contract.

**TA-817 — Streaming is Range-safe by construction.** The service worker caches
**only** image requests (`CacheFirst`, bounded) and deliberately has **no**
catch-all rule, so audio served with HTTP Range requests is never cached and
seeking/streaming cannot break; session persistence likewise refuses to store a
queue that holds an ephemeral stream URL. Evidence:
`frontend/vite.config.ts:99-116`, `frontend/src/model/player.js:1043-1055`
(observed).

**TA-818 — Optimisation posture and its choke points.** Framework code and the
bundled fallback locale are split into long-cached chunks (`vendor`, `i18n`);
other locales are per-locale lazy chunks; only the shell is prerendered; the
router is in history mode. Two inefficiencies were found and are now fixed.
(1) The build used to blank `process.env` (`define: { 'process.env': {} }`),
which made `config.ts`'s documented build-time overrides (`process.env.PROTOCOL`,
`BACKEND`, `PORT`, …) dead; `define` now injects the actually-set values (empty
otherwise), so the overrides are live. (2) `WS_PROTOCOL` was parsed with a
precedence bug (`a || b ? x : y`) that forced `wss:` whenever the env var was
truthy; it is now parenthesised —
`process.env.WS_PROTOCOL || (locationIsHttps() ? 'wss:' : 'ws:')`. Both are
recorded as the resolved **DEV-14**. The `vite-ssg` "still running after 15 s —
force exit" warning was also observed and remains an **open** choke point (the
build still succeeds). Evidence: `frontend/vite.config.ts` (`define`),
`frontend/src/config.ts:31-44` (observed; resolved, one open warning).

### Feature-goal scorecard (observed)

| # | Goal | Status |
| --- | --- | --- |
| 1 | SSG (+ hydration) | Met, shell-only by design — `vite-ssg` prerenders `/` (hydrated); deeper routes are SPA served by the SW `navigateFallback` (`TA-812`) |
| 2 | Centralised JSON config, both sides, Vue hydrates it | Met — generated for both; Rust consumes it at compile time, Vue now hydrates it at run time (`TA-813`); Rust-server alignment pending as `RG-STEP-11` |
| 3 | View Transition API (especially for the PWA) | Met — `startViewTransition` wired route-keyed, reduced-motion aware, with the `page` transition as fallback (`TA-814`) |
| 4 | PWA disable zoom / no input autozoom | Met — full viewport preserved through SSG + coarse-pointer 16px field guard (`TA-815`, `DEV-13` resolved) |
| 5 | Vue optimisation / choke points | Good; both config defects fixed (`TA-818`, `DEV-14` resolved); one open build-timing warning |
| 6 | Reliable PWA music player | Strong — single audio element, gesture unlock, Media Session re-assert, prefetch, Range-safe SW, stream-safe persistence (`TA-816`, `TA-817`) |

## Compatibility & deviations

- This sub-document preserves the pre-expansion §9 (migration path) and §10
  (non-claims) and adds the frontend target options and the observed
  implemented-frontend status record (`TA-812`…`TA-818`).
- The implemented-frontend rows are **observations of the rebuild repository**,
  not of the original system and not of the proposed design; they exist so the
  team does not re-derive the current frontend's feature posture from source.
- As of 2026-12-24 the frontend-side fixes recorded as `DEV-13` and `DEV-14` are
  **resolved** and `TA-813`/`TA-814`/`TA-815`/`TA-818` were revised accordingly
  (Vue hydrates the shared config, View Transitions are wired, the full viewport
  is preserved, the config defects are gone). The Rust-server alignment with the
  same shared config remains **open** and is sequenced as `RG-STEP-11`.
- The optional Rust→WASM SPA does not relax any contract; the backend bundle
  serving (TA-608) and the `API-*` surface are unchanged whichever frontend is
  chosen.
- The Vue SPA is in scope as of the package's v0.3; the mobile apps remain out of
  scope (only the backend contract they consume is captured).
  Evidence: `.ai-context/reconstruction/index.md:15-16`.

## Open questions

- **Q-8101.** Which frontend stack will the rebuild actually ship — keep Vue, or a
  Rust→WASM option? Both satisfy parity; the choice is free (TA-120). *unknown* —
  no team decision recorded.
- **Q-8102.** If a Rust→WASM SPA is chosen, does it reproduce the documented
  desktop/mobile compositions and the player/now-playing behaviour exactly? The
  behavioural target is fixed by `web-frontend/`; feasibility was not assessed.
- **Q-8103.** Are the 14 locale bundles complete enough to be a parity artifact, or
  must the rebuild re-translate? The package records locale completeness as an
  open item. Evidence: `.ai-context/reconstruction/index.md:118`.
- **Q-8104.** Will the two implemented-frontend defects be fixed — the stripped
  viewport directives (`DEV-13`) and the dead build-time config overrides plus the
  `WS_PROTOCOL` precedence bug (`DEV-14`) — and will the shared config be hydrated
  at run time (`TA-813`)? **Resolved** on the Vue side (2026-12-24, rebuild):
  `DEV-13` fixed and verified in the shipped `dist/index.html`; `DEV-14` fixed;
  the generated TS config is now imported at run time (`TA-813`). *Still open:*
  the **Rust-side** alignment with the same shared config, sequenced as
  `RG-STEP-11` (`rebuild-guide/02-build-order.md`).

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 3-8, 164-181 |
| `.ai-context/reconstruction/web-frontend.md` | 5-35, 50-61 |
| `.ai-context/reconstruction/rebuild-guide.md` | 45-74 |
| `.ai-context/reconstruction/deployment-architecture.md` | 68-70, 88 |
| `.ai-context/reconstruction/integration-contracts.md` | 311-315 |
| `.ai-context/reconstruction/index.md` | 15-16, 77-78, 118 |
| `~/Projects/downtify-rust/frontend` (implemented rebuild) | `package.json:5-13`, `src/main.ts:19-41`, `vite.config.ts:8,14,89-138`, `src/config.ts:31-44`, `src/model/api.js` (`socketURL`), `src/router/viewTransition.js`, `src/styles/motion.css`, `src/styles/pwa.css:55-69`, `src/generated/app-config.ts`, `src/model/player.js:120-180,482-562,838-855,946-1104`, `src/pwa/{index,ios,audio-lock,media-session}.ts`, `dist/index.html:10,58` |

Last verified: 2026-12-24 — implemented-frontend status (`TA-812`…`TA-818`) read
from `~/Projects/downtify-rust/frontend`, including the resolved `DEV-13`/`DEV-14`
fixes and the new View Transitions wiring; proposed sections still trace to repo
`/Users/daisoncarino/Projects/downtify` (2026-12-23).
