# Deep-dive the code structure and build the call graph

Use this workflow when the user wants `.ai-context/` to be a **self-sufficient model of the code** — deeper understanding of a module, the application call graph, design rationale, or controlled pseudocode — so continued work does not require re-reading the source. This produces the **deep-dive track** (`references/21-code-structure-and-deep-dive.md`), which is separate from the clean-room rebuild package in `.ai-context/reconstruction/`.

## Confirm the boundary first

1. State that this track is **internal** and will **not** be shipped as the clean-room handoff. The reconstruction package stays behavior-only.
2. Confirm the modules in scope and, if the source will be deleted, that it is still readable now. Ask before reading outside the approved roots.
3. Inspect any existing `.ai-context/deep-dive/`. Preserve authored content; propose new files or ask before a conflicting replacement.

## Build the module inventory

1. Run `ctxforge extract` and read the file tree to enumerate modules, packages and meaningful file-groups. Record language, role and size; a "module" is a unit of responsibility, not a folder name.
2. Map each module to the `CAP-*` / `RES-*` it serves, and mark modules that map to none — those are the ones the behavior package likely missed.

## Write one dossier per module

For each module create a `MOD-*` dossier using the field table in `references/21-code-structure-and-deep-dive.md`: responsibility, public surface, depends-on / depended-on-by, data, entry points, state, design, invariants, failure, evidence. Fill `depends on` / `depended on by` from real imports and calls, not co-location; label an inferred edge inferred.

## Derive the call graph

1. Identify the roots: process start, route handlers, CLI commands, scheduled jobs.
2. For each edge record a row: from, to, kind (call / import / event / async / schedule / callback), trigger, sync or async, evidence ID, classification.
3. Capture cycles, dynamic dispatch and event or queue edges explicitly. Say where the graph is incomplete.
4. Draw a diagram only from recorded edges; keep the table authoritative. State that the graph is static and proves neither runtime order nor frequency.

## Record designs and controlled pseudocode

1. For any non-obvious structure, write a `DESIGN-*` note (context, forces, decision, status, consequences). Keep observed, intended and proposed apart.
2. Add `PSEUDO-*` blocks only where the logic is non-obvious (ordering, guards, retries, batching, concurrency), following the rules in `references/21-code-structure-and-deep-dive.md`: language-neutral, behavior-level, not a copy, every block labelled `not source` with its evidence ID and the invariant it preserves.

## Hand the visual layer off

For a web or desktop front end, run `workflows/frontend-styling-and-animations.md` to record tokens, layout, states and motion as `TOKEN-*` / `MOTION-*` in the same track.

## Wire and check

1. Create or update `deep-dive/index.md`: coverage table, ID registry, evidence map, open unknowns, change log.
2. Reconcile against `references/20-coverage-and-evidence-integrity.md`: every module has a dossier or an open question; every `PSEUDO-*` and `CALL-*` edge carries evidence; nothing from this track leaked into `.ai-context/reconstruction/`.
3. Do not claim the code is "understood" because a dossier exists. Report which modules are covered, which are partial, and what remains unknown.
