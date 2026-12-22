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

## Compatibility & deviations

- This sub-document preserves the pre-expansion §9 (migration path) and §10
  (non-claims) and adds the frontend target options.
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

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 3-8, 164-181 |
| `.ai-context/reconstruction/web-frontend.md` | 5-35, 50-61 |
| `.ai-context/reconstruction/rebuild-guide.md` | 45-74 |
| `.ai-context/reconstruction/deployment-architecture.md` | 68-70, 88 |
| `.ai-context/reconstruction/integration-contracts.md` | 311-315 |
| `.ai-context/reconstruction/index.md` | 15-16, 77-78, 118 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
