# Context index and wiring

The reconstruction package is only useful if an AI (or a person) can navigate it without guessing. Guessing is where hallucination starts: the agent invents a capability, links two documents that were never meant to connect, or fills a gap that was never investigated. This reference defines the **index and wiring pattern** that makes every statement reachable from a stable ID and forbids invented links.

## Why a wiring layer is required

A pile of Markdown files is not a knowledge base. Without an index:

- the agent cannot tell which output covers a topic, so it re-derives or invents one;
- a claim cannot be traced back to evidence, so an inference looks like a fact;
- a gap (not-investigated dimension) is invisible and quietly filled.

The wiring layer fixes this with two artifacts:

1. **`index.md`** — the single source-free entry point. It lists every output, its status, its stable IDs and the evidence behind it.
2. **Stable IDs** — the join keys that let one document reference another without restating content.

## The index file (`index.md`)

Create `.ai-context/reconstruction/index.md` (source-free) and keep it current. It contains, at minimum:

- **Coverage table** — one row per catalog output: filename, status (`generated` / `not-applicable` / `not-yet-investigated` / `blocked`), reason for a non-generated status, and the IDs it defines.
- **ID registry** — the list of stable IDs with a one-line meaning and the document that owns each.
- **Evidence map** — for each ID, the evidence IDs (`EV-*`) backing it and each claim's label (`observed` / `inferred` / `unknown`).
- **Open unknowns** — every named gap and the smallest question that would close it.
- **Change log** — what changed since the last pass and whether the tree changed (use `ctxforge validate --inventory`).

The index never contains source code, secrets or proprietary pseudocode. It is a map, not a copy.

## Stable IDs (the join keys)

Assign IDs once and reuse them everywhere. Never renumber.

| Prefix | Meaning | Owner document |
| --- | --- | --- |
| `CAP-*` | Capability | `functional-capabilities.md` |
| `WF-*` | Business workflow | `business-workflows.md` |
| `RULE-*` | Business rule | `business-rules.md` |
| `STATE-*` | State machine / state | `state-machines.md` |
| `DATA-*` | Data entity / field group | `data-contracts.md` |
| `API-*` | Interface operation | `api-contracts.md` |
| `INT-*` | Integration contract | `integration-contracts.md` |
| `RES-*` | Responsibility (capability layer) | `integration-contracts.md` |
| `EXT-*` | External-service record | `external-services.md` |
| `SEC-*` | Security control / requirement | `security-requirements.md` |
| `OPS-*` | Operational requirement | `operational-requirements.md` |
| `NFR-*` | Non-functional requirement | `non-functional-requirements.md` |
| `AC-*` | Acceptance criterion / scenario | `acceptance-criteria.md` |
| `DEV-*` | Known deviation | `known-deviations.md` |
| `EV-*` | Evidence record | evidence annex |

`RES-*` and `EXT-*` are the two halves of the same responsibility: the capability layer links to the technology record by a shared responsibility ID, as required by `SKILL.md` and `references/11-capability-abstraction.md`.

## The wiring rules (anti-hallucination)

1. **Every claim carries an ID and a label.** A statement with no `EV-*` is marked `unknown`, not written as fact.
2. **Every cross-document reference uses an ID**, e.g. "`RULE-04` (owner `business-rules.md`) constrains `CAP-02`". Do not copy the rule text into the second document; link the ID.
3. **The index is the only place that enumerates.** Documents describe; the index lists what exists and what does not. An id absent from the index does not exist.
4. **A gap is a first-class entry.** Not-yet-investigated and blocked outputs appear in the coverage table with their blocking question — never silently omitted.
5. **No invented links.** Only write a relationship (capability → rule, operation → data, flow → state) when an evidence record supports it. Label an inferred edge as inferred.
6. **Diagrams are built from evidenced links.** Label inferred edges; do not fabricate nodes or edges.

## Building it incrementally

The index is built as you investigate, in the same small increments as `SKILL.md` step 1 ("Frame and inventory") and `references/08-large-repository-maintenance.md`:

1. After framing, create `index.md` with the coverage table stubbed and statuses `not-yet-investigated`.
2. Each time you generate or revise a document, add or update its row, register its IDs and link its evidence.
3. Before you finish, reconcile: every catalog output has a status, every `EV-*` is referenced by at least one ID, every open unknown has a question.
4. Re-run `ctxforge validate --inventory FILE` and record tree stability in the change log.

## How RAG and the external API feed the index

The vector store and the Context API/MCP server (see `references/16-rag-and-external-knowledge.md`) are the machine-readable half of the wiring:

- `ctxforge rag query` returns hits with `DocumentID`, `source`, `type`, `metadata` and a `Score` — use these as the `EV-*` citations for external knowledge, including ticket hierarchy (`kind: epic|parent|subtask|task`).
- `ctxforge serve` (MCP over HTTP at `/mcp`) and `ctxforge mcp` (MCP over stdio) expose the same store so another AI can pull context on demand and cite the same IDs.
- When a document is rewritten from the store, cite the source document ID so the rewrite stays traceable.

An agent that follows this pattern can move from a question, to an ID, to a document, to evidence, and back — without inventing any of it.
