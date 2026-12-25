# Scale, continuity and freshness

## Work in bounded slices

For large monorepos and multiple related repositories, first enumerate approved roots and candidate applications. Build a capability and integration frontier, then choose a bounded slice by business importance, risk, dependencies and available evidence. Explicitly distinguish not yet examined from examined and not found. Establish a coverage ledger per application and capability: boundaries, entry points, contracts, domain/data, auth, integrations, failure behavior, tests, CI/CD, operations, owner, evidence IDs and investigation state. Identify cross-repository contracts before assuming a missing implementation does not exist.

Keep a lightweight project investigation checkpoint under `.ai-context/` if authorized: scope and exclusions, current phase, facts established, source/evidence inventory, unresolved contradictions, pending questions and answers, tool permissions, last reviewed hashes/versions when available, artifacts and ownership, exact next actions and limitations. Never store credentials, raw secrets, personal data or unrelated source in it. Resume by reading the checkpoint, reconciling it with actual files and prior developer answers, and inspecting relevant changes; treat the repository as authoritative over stale checkpoint claims.

## Incremental maintenance

Where version control or file hashes are available, compare the prior scope to the current state, including additions, modifications, removals and renames where supported. Map changes to affected claims, contracts, nodes, questions, acceptance scenarios and documents. Re-check evidence and invalidate or flag stale claims instead of assuming they remain true. Preserve historical developer assertions and note when newer implementation evidence contradicts them. Remove or supersede obsolete relationships only after verifying their provenance; do not discard user-authored knowledge. Record what was and was not reevaluated.

This is an agent workflow, not a guarantee that Context Forge performs automatic graph-aware incremental analysis. If no reliable change or dependency graph is available, state that limitation and perform a scoped review or propose a full re-analysis. Request approval before rewriting any existing artifact, especially when ownership or concurrent modifications are uncertain. Make updates reviewable and avoid broad replacement of unrelated sections.

## Read the fact set on a large tree

On a large tree the extract is a **bounded sample, not a census**. Before you cite its numbers, read the tool's own limits (`references/14-ctxforge-cli.md`):

- **Scan truncation.** `totals.truncated` true, or `files scanned` at the `--max-files` cap, means the scan stopped early. Raise `--max-files`, or slice the tree per application, and state the result is partial.
- **History truncation.** `git.truncated` true, with its `git.max_files` / `git.max_commits` caps, means older creation and change facts were not walked. Never present a truncated history as complete.
- **A dominant corpus.** `documents` counts every recognised text file, so an in-tree documentation site or changelog can be most of the list. Those are **documented claims** to read, not behavior and not coverage. Filter them out before you count units.
- **Signals, not coverage.** Path-based `topics` hits (a large `tests-and-fixtures` or `data-model-or-migrations` count) are routing signals and a size estimate. A high count is not coverage; a zero count is not absence.
- **One shape per tree, not per app.** `purpose` and each `Platform` entry are reported **once per marker**, so a repository holding a backend, a front end and a docs site reports a single shape. Frame each candidate application separately and give each its own slice, coverage ledger and index section (see `workflows/unfamiliar-codebase-orientation.md`, step 6).

## Large output and resource discipline

Summarize evidence progressively rather than loading whole repositories into context. Read minimal relevant excerpts in the agent session; never duplicate whole files into generated output. Treat huge/generated/vendor artifacts and unbounded graphs carefully, document exclusions and limitations, and seek confirmation before time-consuming execution or accessing external tooling. For each slice, ship a coherent behavior-focused artifact and a list of missing neighboring slices. A project cannot be called fully reconstructed merely because a selected slice is complete.
