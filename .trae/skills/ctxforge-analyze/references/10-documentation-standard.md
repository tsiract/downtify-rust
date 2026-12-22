# Documentation standard for a rebuild handoff

The code may be deleted. These documents are then the only description of the system. Write them for a team that must build an equivalent system, not for readers browsing the old repository.

The standard borrows its structure from established practice and adapts it to a source-free handoff: the arc42 architecture template (context, building blocks, runtime, deployment, cross-cutting concepts, decisions, quality), the C4 model's levels of abstraction, ADR records for decisions, the Diátaxis split of reference, explanation, how-to and tutorial text, and RFC 2119 keyword usage for requirements. Cite those ideas only as method. Never claim the handoff is certified by them.

## 1. Writing rules

- **Purpose first.** Each file opens with one paragraph: what the system part does and why the rebuild team needs it. Then the content.
- **Behavior, not code.** State what must happen and what an observer sees. Do not describe classes, functions, files, or original identifiers. If a concept exists only because of the implementation, say so and decide whether it is a contract.
- **One term, one meaning.** Define each domain term once in `domain-model.md` and use that term everywhere. Keep external wire names and status codes when they are part of the contract.
- **Requirements use keywords.** Use MUST, SHOULD and MAY only for obligations of the rebuilt system. Do not use them for observations. Every MUST has an evidence ID or an attributed decision ID.
- **Active voice, present tense, short sentences.** Say who does what. Avoid "is handled", "will be processed" and naming the old tool as the subject of a behavior.
- **No unexplained technology.** A vendor or product name may appear once as evidence. The behavior around it must be understandable without knowing that product.
- **Numbers need units and provenance.** Latency, size, retention, timeout, rate and cost figures are requirements only when a source, configuration, contract or attributed decision supports them. Otherwise write the limit as unknown.
- **Examples are labelled.** Say `example, invented` or `example, observed`. Never present invented sample data as a real record.
- **Empty is explicit.** Write "not investigated", "not found in the approved roots" or "unknown, blocks <gate>". Never leave a heading empty and never fill it with guesses.
- **Stable IDs.** Use prefix IDs: `CAP-*` capability, `BR-*` rule, `WF-*` workflow, `ST-*` state machine, `DC-*` data contract, `API-*` interface, `INT-*` integration, `RES-*` responsibility, `EXT-*` external service record, `INF-*` infrastructure, `OPS-*` operational requirement, `NF-*` non-functional requirement, `AC-*` acceptance scenario, `ADR-*` decision, `Q-*` question, `E-*` evidence. IDs must not change when evidence moves.
- **Traceability line.** Every material section ends with a line such as `Evidence: E-12, E-31. Classification: observed, inferred. Unknowns: Q-4.`

## 2. File skeleton

Use the same order in every reconstruction document so readers can scan:

1. Title and one-paragraph purpose.
2. Scope: what this document covers, what it does not.
3. Body: the smallest set of sections that answers the rebuild questions for this subject.
4. Compatibility and deviations, where the rebuilt system must differ from the current one.
5. Open questions with IDs and impact.
6. Evidence index for this document.
7. Last verified: date, inspected state or commit reference, reviewer.

## 3. Structure per subject

- **Capability documents** (`functional-capabilities`, `business-workflows`, `business-rules`): start with the capability index table, then one section per capability. Each section follows the reproduction template in `07-blueprint-and-readiness.md`.
- **Domain documents** (`domain-model`, `state-machines`, `data-contracts`): start with the concept list and glossary, then relationships and invariants, then per-entity contracts and lifecycles. Draw state machines as transition tables; add a diagram only when the evidence supports every edge.
- **Contract documents** (`api-contracts`, `integration-contracts`, `authorization-model`): one operation or integration per section, with request, response, errors, permissions, guarantees and versioning. Behavioural obligations first, transport detail second.
- **Operations documents** (`cicd-and-release`, `deployment-architecture`, `operational-requirements`, `failure-behavior`, `non-functional-requirements`): separate three columns of truth in the text: what is configured, what is documented, and what is verified to run.
- **Decision documents** (`known-deviations`, `target-architecture`, and any `ADR-*`): use context, forces, decision, status, consequences, and what happens to compatibility.
- **`product-overview.md`** is the entry point. It states the purpose, actors, capability map, system context, quality goals and the reading order of the other files.
- **A catalog entry may expand.** When one subject outgrows a single readable document, the top-level file stays as its entry point and concise index, and the subject splits into sibling numbered sub-documents under a folder named after the entry, `{name}/{N}-{title}.md` (zero-padded, stable numbering; lowercase kebab-case titles). The top-level file owns the index: a short summary and a link to every sub-document with its stable IDs and status. A sub-document inherits this standard's structure, voice, stable IDs and evidence rules unchanged. See `09-document-catalog.md`.

## 4. Diagrams

- Diagrams are optional and must be generated from evidence, not drawn from imagination.
- Every node and edge needs an evidence ID in a table near the diagram. Mark inferred edges.
- Keep separate views: system context, building blocks, runtime scenario, data, deployment. Do not merge them into one picture.
- A diagram never replaces the table. If they disagree, the table is the source.

## 5. Decisions and change history

- Record a decision only when the investigation shows a real choice with consequences. A decision made by the old team belongs in the technology record as rationale, with its evidence.
- A decision the rebuild team must make, and cannot yet make, is an open question with the information needed to decide.
- A deviation between documentation, code and intent is preserved as separate entries. Never resolve a contradiction by picking the source that suits the narrative.

## 6. Freshness and ownership

- Each document records when it was last verified and against what state.
- The document index records generated, intentionally not applicable, not investigated and blocked files, with a reason for each.
- Never rewrite a section without saying which evidence changed. Preserve user-authored text; add a labelled note instead of deleting it.
- Delete nothing that someone might rely on. Mark it superseded and say why.

## 7. Review checklist

Before reporting a document as complete:

- Could a team rebuild this part with no access to the source and no questions to the old team?
- Does every MUST, number and contract term trace to evidence or an attributed decision?
- Is every technology named once as evidence and described as a responsibility?
- Are failure, limit and error behavior stated, or explicitly unknown?
- Are contradictions preserved and open questions listed with impact?
- Is anything source-derived, secret or personal present that must not be?
