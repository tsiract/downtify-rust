# The deep-dive track: code structure, call graphs, designs and controlled pseudocode

The clean-room rebuild package is deliberately **behavior-only**: it excludes code, implementation-derived pseudocode and internal symbols so an independent team can rebuild the system without the source. That rule is correct for a handoff, but it leaves the people and the AI who still hold the source without a **navigable model of the code itself**. This reference defines the second, separate package that carries that model.

## Two packages under one `.ai-context/`

Every investigation produces **two distinct, non-interchangeable packages**. Keep them apart; never merge them.

| Package | Path | Audience | May contain |
| --- | --- | --- | --- |
| Clean-room rebuild package | `.ai-context/reconstruction/` | an independent team with **no** access to the source | behavior specifications only: **no** code, **no** implementation-derived pseudocode, no unnecessary internal identifiers (the rule in `SKILL.md`) |
| Deep-dive knowledge base | `.ai-context/deep-dive/` | the maintaining AI and team, working with the source present (or just after deletion) | module dossiers, the application call graph, design notes, **controlled pseudocode**, and front-end styling and motion records |

Hard boundaries:

- The reconstruction package is the artifact that must survive the source. The deep-dive track is the working model of the code that lets investigation continue without re-reading everything.
- **Never copy deep-dive material into `.ai-context/reconstruction/`.** Code, pseudocode, internal identifiers and styling live only in the deep-dive track. The reconstruction package may *link* to a deep-dive ID (for example "implementation shape: `MOD-14`") but must not inline it.
- An independent implementer receives only the reconstruction package and its evidence annex. The deep-dive index must state that it is **internal and not for clean-room handoff**.
- Default to the reconstruction package. Run this track only when the user asks for a self-sufficient code model — "we should not need the source anymore", deeper module understanding, a call graph, design rationale, or styling and animation documentation.

## When the deep-dive track earns its cost

Build it when the system stays alive and someone must keep working on it: a large code base investigated over several sessions, logic that is non-obvious (ordering, guards, retries, batching, concurrency), a UI whose visual fidelity must be reproduced, or an AI that must answer questions about the code without loading it whole. Do not build it as a second copy of the behavior documents: a dossier describes **structure**, a capability describes **behavior**.

## Module dossiers (`MOD-*`)

Write one dossier per module, package, or meaningful file-group. A dossier is the unit the call graph is built from.

| Field | Content |
| --- | --- |
| ID and name | `MOD-NN`, the module name, and its path(s) (path only in the evidence annex for a clean-room split) |
| Responsibility | One line: what this module is for |
| Public surface | The operations or exports it provides, described neutrally — what it offers, not verbatim signatures |
| Depends on / depended on by | Module IDs (`MOD-*`); these are the edges of the call graph |
| Data | The state or stores it owns or touches (link `DATA-*`) |
| Entry points | The `CAP-*` / `WF-*` triggers it participates in |
| State and lifecycle | Anything it holds between calls, and when it is created and released |
| Design | Intent, patterns and constraints it embodies (link `DESIGN-*`) |
| Invariants and failure | What must always hold, and how it fails (link `FAIL-*`) |
| Evidence | Evidence IDs, classification (`observed` / `inferred` / `unknown`), open questions |

## The call graph (`CALL-*`)

Record the application's call graph as **edges in a table**, one row per relationship, then draw a diagram only if needed.

- **Nodes** are modules (`MOD-*`) and notable functions or handlers. **Edges** are call, import, event or message, async task or schedule, and callback.
- **Roots** are the real entry points: process start, route handlers, CLI commands and scheduled jobs.
- Each edge row records: from, to, kind, trigger, sync or async, evidence ID, classification.
- Capture cycles, dynamic dispatch (late binding, reflection, dependency injection) and event or queue edges explicitly, and say where the graph is incomplete.
- The table is authoritative; a diagram never replaces it, and inferred edges are labelled.
- **State what the graph does not prove.** It is a static structural map. It does not prove runtime order, call frequency, whether an edge executes in a given run, or timing. Runtime claims need runtime evidence.

## Design notes (`DESIGN-*`)

Record a design the way an ADR records a decision: context, forces, the decision, its status, and its consequences. Keep **observed** design (what the code does) apart from **intended** design (what a reader infers it meant to do) and from the **proposed** target design. A design note explains *why* a structure exists; a capability explains *what* the system must do.

## Controlled pseudocode (`PSEUDO-*`)

Pseudocode is allowed **only in the deep-dive track**, and only where behavior is non-obvious. Rules:

- Language-neutral and behavior-level: it describes the algorithm, not the original syntax. It is **not** a copy or a mechanical translation of the source.
- One block per non-obvious algorithm, ordering, guard, retry, batch, cache or state transition — never a paste of a whole file.
- Every block carries: the `PSEUDO-*` ID, the evidence ID, a **`not source`** label, the `CAP-*`/`MOD-*` it serves, and the invariant it preserves.
- A reader must be able to reproduce the behavior from the block plus its dossier, with no access to the original file.
- Never include secrets, real data, or verbatim identifiers the reconstruction package must not carry.

## Front-end styling, layout and motion

A front end's visual system is behavior a rebuild must reproduce, and it has no home in the behavior documents. Record it as part of the deep-dive track (its own file set, or within `web-frontend` deep-dive dossiers):

- **Design tokens (`TOKEN-*`)** — colour, spacing scale, type scale, radii, shadows, z-layers, breakpoints.
- **Layout** — grid and flex usage, container widths, breakpoints, and what changes at each one.
- **Component states** — default, hover, focus, active, disabled, loading, error, empty.
- **Motion (`MOTION-*`)** — transitions, keyframes, durations, easings, what triggers each, and the reduced-motion alternative.
- **Theming** — light and dark (or theme) variants, using one term with one meaning.

CSS-like sketches (token tables, transition snippets) are allowed **here**, not in the reconstruction package. Cite evidence and mark an unobserved value `unknown` rather than guessing it.

## Wiring and freshness

- Own the deep-dive track with its own `deep-dive/index.md`, using the same wiring pattern as `references/18-context-index-and-wiring.md`: a coverage table, an ID registry (`MOD-*`, `CALL-*`, `DESIGN-*`, `PSEUDO-*`, `TOKEN-*`, `MOTION-*`), an evidence map, open unknowns and a change log.
- Apply the coverage-ledger and evidence-integrity rules from `references/20-coverage-and-evidence-integrity.md`, including the declared-unknown register.
- Keep it current with `ctxforge inventory` and `ctxforge validate`, and record what changed. A dossier with no evidence and no open question is a silent gap.
