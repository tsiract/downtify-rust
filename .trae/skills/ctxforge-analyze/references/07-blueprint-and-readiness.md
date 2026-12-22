# Code-free reconstruction blueprint and readiness

## Output contract

Produce a language-independent, standalone behavioral blueprint that an independent implementation team can use without reading the original implementation. Do not provide source snippets, source-derived pseudocode, decompiled algorithms, full source files or implementation-specific call chains in the handoff. Preserve externally required contract terminology and formats only when authorized. If the team must have zero access to source or source identifiers, use opaque IDs in the handoff and keep the source mapping in a separately controlled evidence annex. Verify that source paths, secrets, proprietary implementation identifiers and actual user data are not embedded in handoff artifacts. Describe calculations, decisions and rules in domain terms only when supported; if the exact algorithm is necessary but unavailable, call it a blocker rather than reconstructing it from guesses.

Under `.ai-context/reconstruction/`, create only documents supported by evidence, with explicit coverage, classifications, unknowns and IDs. Suggested artifacts:

- `product-overview.md`: product goals, actors, capability map and scope.
- `functional-capabilities.md`, `business-workflows.md`, `business-rules.md`: per-capability contracts, workflows, constraints and traceability.
- `domain-model.md`, `state-machines.md`, `data-contracts.md`: meaning, invariants, lifecycle, state, data contracts and ownership.
- `api-contracts.md`, `integration-contracts.md`: interfaces, events, provider responsibilities, errors and versioning.
- `authorization-model.md`, `security-requirements.md`: actors/permissions, boundaries, controls and unresolved policies.
- `cicd-and-release.md`, `deployment-architecture.md`, `operational-requirements.md`, `failure-behavior.md`: build, release, environment, monitoring, backup, failure and recovery requirements supported by evidence.
- `non-functional-requirements.md`, `acceptance-criteria.md`: measurable requirements and verification scenarios only where supported; label proposed scenarios separately.
- `target-architecture.md`, `known-deviations.md`: proposed conceptual design and compatibility decisions, explicitly separated from observed and confirmed facts.

Do not create an empty document just to satisfy this list. If the current evidence cannot support a document, record it as not generated and why. Include a document index, inventory of unresolved questions, evidence identifiers and last-checked information. Make citations meaningful without requiring the implementer to view source; keep restricted mapping distinct.

## Reproduction specification template

For each capability include: ID and purpose; actor and permissions; trigger and preconditions; input semantics and validation; rules and invariants; state transitions; result and response; observable side effects; external calls; failure, retry, recovery and audit semantics; acceptance scenarios; dependencies; evidence classifications and unknowns. List incompatible documented/current behavior and open decisions separately. Contracts need versioning, optionality, error behavior and backward compatibility when evidenced. Domain data requires meaning, lifecycle, ownership and constraints. Security/operations requirements must be explicit rather than implied by a library name.

## Readiness gates

Evaluate each dimension as `supported`, `partial`, `unknown` or `not applicable` with rationale and evidence; do not invent percentages: capabilities/workflows; actors/permissions; rules/calculations; API and event contracts; domain data and state transitions; security/privacy; integration contracts; CI/CD and deployment; failure/recovery; operational and nonfunctional requirements; verification scenarios; compatibility/deviation decisions. 'Not applicable' requires evidence or stakeholder confirmation, not simply no results found.

A clean-room recreation is **blocked** when any essential behavior, external contract, authorization, data integrity rule, state transition, failure behavior, compatibility decision or required operational constraint is unknown or contradictory. A reviewer must be able to trace every material requirement to permitted evidence or a clearly attributed human decision. Report separate gates for source-free readability, factual traceability, evidence freshness, acceptance coverage and stakeholder approval. A complete-looking document, broad search, test filenames or arbitrary score cannot clear a gate.

Summarize what can be implemented, open blockers, highest-risk assumptions, verification not performed, evidence access restrictions and next targeted questions. Do not claim a system is reproducible, secure, tested or production-ready until the relevant gates are actually met.
