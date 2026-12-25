# Reconstruction document catalog and generation procedure

This is a specification for the investigating agent. These are **outputs to produce after investigating the user's system**, not pre-filled documents or factual claims about that system. Use `.ai-context/reconstruction/` and the paths below; do not create empty files or unsupported claims. First inspect existing artifacts and ask before replacing authored or modified content. For each output record coverage, IDs, classifications and unknowns. Create a source-free index listing generated, not-applicable (with evidence), not-yet-investigated and blocked outputs, with reasons. A missing document is not evidence that a behavior does not exist.

| Output filename | Evidence-backed content and minimum useful structure |
| --- | --- |
| `index.md` | The source-free wiring layer: a coverage table (every output with status `generated`/`not-applicable`/`not-yet-investigated`/`blocked` and its reason), the stable-ID registry, the evidence map and the open unknowns. See `references/18-context-index-and-wiring.md`. |
| `product-overview.md` | Scope, purpose, actors, capability map, boundaries and key unresolved assumptions. |
| `functional-capabilities.md` | Capability IDs, actors/permissions, triggers, preconditions, inputs, rules, processing, state, outputs, side effects, errors, tests and gaps. |
| `domain-model.md` | Concepts, definitions, identifiers, relationships, invariants, ownership and disputed terms. |
| `business-workflows.md` | Workflow IDs, actors, triggers, stages, alternate/error paths, observable outcomes and evidence. |
| `business-rules.md` | Domain rule IDs, conditions, outcomes, scope, examples only if supported, contradictions and open decisions. |
| `state-machines.md` | State definitions, initial/terminal states, allowed transitions, triggers, guards, side effects and unresolved transitions. |
| `data-contracts.md` | Logical fields, meaning, types, optionality, formats, constraints, versions, lifecycle and ownership. |
| `api-contracts.md` | Interface/operation ID, method or protocol, address or operation, auth, request/response, errors, versioning and uncertainties. |
| `integration-contracts.md` | Responsibility (`RES-*`) first, then the `EXT-*` service record: role, used features, contract, guarantees, limits, auth references, exchanged data categories, failures/retries, lifecycle and open contracts. |
| `authorization-model.md` | Actors, identities, roles, tenant boundaries, permission decisions and traceable protected operations. |
| `security-requirements.md` | Evidence-supported security controls and requirements, classification, affected operations, review needs and unknowns. |
| `cicd-and-release.md` | Configured triggers, build/test/security gates, artifact flow, release and deployment approvals, clearly distinguished from actual runs. |
| `deployment-architecture.md` | Configured environments, applications, compute, networking, data resources, configuration references and unverified runtime dependencies. |
| `operational-requirements.md` | Logging, metrics, tracing, health, alerts, capacity, backup/restore and documented recovery requirements. |
| `failure-behavior.md` | Per capability/integration failure conditions, user-visible effects, partial state, retry, compensation, recovery and unknowns. |
| `non-functional-requirements.md` | Measurable reliability, performance, privacy and scalability requirements only when supported, with provenance and applicable environment. |
| `acceptance-criteria.md` | Source-free Given/When/Then scenarios, initial state, observable results, side effects and evidence IDs; label proposed tests. |
| `target-architecture.md` | Proposed conceptual domains, responsibilities, contracts, constraints and tradeoffs; explicitly not observed or approved unless confirmed. |
| `known-deviations.md` | Contradictions among implementation, documentation, developer intent and proposed design; compatibility risks and decisions. |
| `external-services.md` | One `EXT-*` record per third-party or internal platform service: responsibility served, used features, contract, guarantees, limits, failure behavior, security and data, lifecycle, replacement requirements and unknowns. |
| `web-frontend.md` | The browser, mobile or desktop client as user-visible behavior: rendering model, route table and guards, screen inventory (loading, empty, error, actions), navigation and deep links, client-side state and where it lives, the calls each screen makes, and interaction patterns. Not a component tree. See `workflows/web-front-ends.md`; the visual tokens and motion belong to the deep-dive track (`references/21-code-structure-and-deep-dive.md`). |
| `rebuild-guide.md` | How to rebuild: system kind, build order, responsibility map, what may change, compatibility constraints, verification strategy and readiness per capability. |

Each document has two halves. Write the capability half in domain terms without vendor names. Write the technology half as a separate, linked record. Read `10-documentation-standard.md` for structure and voice, and `13-third-party-services.md` for service records.

## Expanding a document

The table above fixes the top-level outputs. It is not a cap on how much evidence a topic may hold. A topic that outgrows one readable document expands into a sibling folder; no top-level entry is added, renamed or moved.

- Each catalog entry (for example `product-overview.md`) is the **stable entry point** and index for its topic. It always exists and stays a concise overview that links to its expansions. Its name never changes.
- When a topic's evidence exceeds a single readable document, split it into a sibling folder named after the entry without the extension, holding numbered sub-documents: `{name}/{N}-{title}.md`.
- Numbering is zero-padded and stable; a number is never reused or reordered. Titles are lowercase kebab-case.
- The top-level file becomes the index: a short summary plus a table or bullet list linking every sub-document, each with its stable IDs and status.
- Do not create empty sub-documents. Each sub-document obeys the same evidence, classification and provenance rules as a top-level document.
- A sub-document may expand one level deeper with the same `{name}/{N}-{title}.md` pattern when justified, never deeper than needed. A folder name must never collide with a catalog name.
- The `index.md` coverage table lists both the top-level document and every expanded sub-document.

Worked example, `product-overview`:

```
product-overview.md                  # stable entry point: summary + links
product-overview/
  01-scope-and-actors.md
  02-capability-map.md
  03-boundaries.md
```

Worked example, `integration-contracts` (whose `EXT-*` records also feed `external-services.md`):

```
integration-contracts.md             # stable entry point: summary + links
integration-contracts/
  01-res-payment-capture.md
  02-ext-stripe.md
  03-ext-ses.md
  04-open-contracts.md
```

Worked example, `web-frontend` (one sub-document per cohesive area of the client):

```
web-frontend.md                      # stable entry point: summary + links
web-frontend/
  01-application-shell.md
  02-navigation-and-routing.md
  03-desktop-layout.md
  04-mobile-layout.md
  05-screens-inventory.md
  06-player-and-now-playing.md
  07-client-state-and-api.md
  08-interaction-patterns.md
```

## Supporting artifacts

When supported and authorized, maintain `.ai-context/project.md`, `architecture.md`, `business-rules.md`, `verification.md`, `history.md`, application/module summaries, topology relationship data, integration/security/CI-CD/deployment/operations notes, questions and evidence records. Distinguish restricted evidence mapping from code-free handoff. Do not fabricate context layers, endpoint relationships, scores, diagrams or fresh hashes. Build diagrams from evidenced relationships and label inferred edges. For each output keep owner/provenance and last verified state where available.

## Generation and review

1. Select an output from the catalog based on actual investigation, not an assumption that every project has every dimension. Read its associated workflow and evidence reference.
2. Gather material claims with source/evidence IDs and classifications; resolve supported content into independent behavior. Put implementation identifiers and paths in a separately controlled annex when required. Never include source code, proprietary implementation-derived pseudocode, secret values or actual sensitive records.
3. Populate the named document with substantive supported sections, explicit unknowns and traceability. Do not use the table above as filler or treat templates as findings. Preserve contradictions and developer answer provenance.
4. Cross-link related capabilities, contracts, security, data, operations and acceptance criteria. Mark proposed target architecture and proposed acceptance cases separately from observed or confirmed behavior.
5. Check freshness, user ownership, conflicts, gaps and clean-room restrictions; record any not-generated document and its blocking question. Report what was generated, not generated and not verified.
