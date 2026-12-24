# Deep-dive knowledge base — index

> **Internal. Not for clean-room handoff.** This package is the maintaining AI's and team's working model of the **code** — module structure, call graph, design rationale, controlled pseudocode and the front-end visual system. It deliberately contains code-derived material, internal identifiers and CSS. An independent implementer receives only `.ai-context/reconstruction/` and its evidence annex, **never** this package. Never copy material from here into `.ai-context/reconstruction/`; a reconstruction document may *link* to a deep-dive ID (for example "implementation shape: `MOD-14`") but must not inline it.

Track definition: `references/21-code-structure-and-deep-dive.md` in the `ctxforge-analyze` skill. Wiring pattern: `references/18-context-index-and-wiring.md`. Coverage/evidence rules: `references/20-coverage-and-evidence-integrity.md`.

## Packages in this knowledge base

| Package | Path | Status |
| --- | --- | --- |
| Download pipeline (backend subsystem) | `download-pipeline/` | sample, modules + call graph + designs/pseudocode complete |
| Frontend design system | `frontend-design/` | sample, tokens + motion complete; spacing/type-scale/z-layer unknowns registered |

## Coverage table

| Area | Files | IDs | Status |
| --- | --- | --- | --- |
| Download pipeline — modules | `download-pipeline/01-modules.md` | `MOD-01`–`MOD-12` | 12 dossiers, 11 fully read, 1 partial (`MOD-08`) |
| Download pipeline — call graph | `download-pipeline/02-call-graph.md` | `CALL-01`–`CALL-27`, roots `R1`–`R5` | static map; edges labelled `observed`/`inferred` |
| Download pipeline — designs & pseudocode | `download-pipeline/03-designs-and-pseudocode.md` | `DESIGN-01`–`DESIGN-11`, `PSEUDO-01`–`PSEUDO-05` | all designs `observed`; every pseudocode block `not source` |
| Frontend — design tokens | `frontend-design/01-design-tokens.md` | `TOKEN-C*`, `-T*`, `-R*`, `-S*`, `-B*`, `-F*`, `-TH*` | tokens observed; spacing/type-scale/z-layers `unknown` |
| Frontend — motion | `frontend-design/02-motion.md` | `MOTION-01`–`MOTION-23` | observed |

No dossier maps to zero capabilities; every module dossier cites at least one `DESIGN-*` or `FAIL-*`/`RULE-*` and carries an evidence line.

## ID registry

| Prefix | Meaning | Where defined |
| --- | --- | --- |
| `MOD-NN` | module / package / file-group dossier | `download-pipeline/01-modules.md` |
| `CALL-NN` | one call-graph edge | `download-pipeline/02-call-graph.md` |
| `R N` | call-graph root (real entry point) | `download-pipeline/02-call-graph.md` |
| `DESIGN-NN` | design note (ADR-style) | `download-pipeline/03-designs-and-pseudocode.md` |
| `PSEUDO-NN` | controlled pseudocode block (`not source`) | `download-pipeline/03-designs-and-pseudocode.md` |
| `TOKEN-*` | design token family | `frontend-design/01-design-tokens.md` |
| `MOTION-NN` | one motion record | `frontend-design/02-motion.md` |
| `DD-N` | deep-dive open unknown | this file |

Reconstruction IDs (`CAP-*`, `API-*`, `DATA-*`, `RULE-*`, `FAIL-*`, `RES-*`, `RG-STEP-*`, `INT-*`, `OPS-*`, `TA-*` …) are defined in `.ai-context/reconstruction/`; the deep-dive links to them and does not redefine them.

## Evidence map

| Source read | Feeds |
| --- | --- |
| `crates/downtify-download/src/{staging,pause,slots,disk_guard,progress,queue}.rs` | `MOD-01`–`MOD-06`, `DESIGN-01`–`DESIGN-04`, `DESIGN-09`–`DESIGN-11`, `PSEUDO-01`–`PSEUDO-04` |
| `crates/downtify-download/src/{driver.rs (header), still_missing.rs (header)}` | `MOD-07`, `MOD-08` (partial) |
| `crates/downtify-server/src/{downloader,state,lib}.rs` | `MOD-09`–`MOD-12`, call-graph roots `R1`–`R5` |
| `crates/downtify-server/src/routes/{downloads,queue,subsonic}.rs`, `monitor_engine.rs` | call-graph roots `R2`/`R4`, edges `CALL-06`–`CALL-08` |
| `frontend/src/styles/tokens.css` | `TOKEN-*`, motion tokens, `MOTION-01`–`MOTION-05`, `MOTION-21`, `MOTION-23` (global) |
| `frontend/src/styles/motion.css` | `MOTION-06`–`MOTION-22`, `MOTION-23` (loops) |

Every value in this package is cited to a file that was read. Classifications use the shared vocabulary: `observed` (read directly), `inferred` (a reading of documentation or a signature, not the body), `unknown` (not read — listed as an open unknown, never guessed).

## Open unknowns

| ID | Unknown | Where it would be resolved |
| --- | --- | --- |
| `DD-1` | `still_missing` merge body (`MOD-08`): how watch failures and failed jobs are merged, deduped and ordered into rows. Only the module contract (`MissingFailure` + header) was read. | `crates/downtify-download/src/still_missing.rs` body |
| `DD-2` | Named **spacing scale** for the front end. `tokens.css` declares none; spacing comes from Tailwind defaults. | `frontend/src/index.css` / Tailwind config |
| `DD-3` | Named **z-layer** tokens and named **type-scale** ladder. Neither is declared in `tokens.css`. | `frontend/src/index.css` / component styles |

This is the declared-unknown register required by `references/20-coverage-and-evidence-integrity.md`: a dossier with no evidence and no open question would be a silent gap.

## What this package does not prove

The call graph is **static**. It does not prove runtime order, call frequency, that any edge executes in a given run, or timing; a route being present in a table does not prove it is mounted or reachable. Runtime claims require runtime evidence. The motion records describe **declared** CSS; the reduced-motion behaviour is the declared rule, not an observed device run.

## Change log

| Date | Change |
| --- | --- |
| 2026-12-25 | Package created. Download-pipeline sample (`MOD-01`–`12`, `CALL-01`–`27`, `DESIGN-01`–`11`, `PSEUDO-01`–`05`) and frontend-design sample (`TOKEN-*`, `MOTION-01`–`23`). Open unknowns `DD-1`–`DD-3` registered. |

## How to keep it current

- Re-run `ctxforge inventory` and `ctxforge validate` against the source; record what changed in the change log.
- When a module body moves, update its dossier and any call-graph edge that names it, then re-check the "Where the graph is incomplete" section.
- Close an open unknown by reading the cited source, replacing the `unknown` classification with `observed`/`inferred`, and moving the entry out of the register.
