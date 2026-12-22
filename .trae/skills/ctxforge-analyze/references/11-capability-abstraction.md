# From implementation to capability: technology-neutral descriptions

Any system can be described twice. First as what it does for its actors. Second as how the current stack does it. The rebuild team needs the first. The maintainers need the second. This reference explains how to produce both without mixing them.

The method is structural: describe the behavior, keep the responsibilities separate, and let technology be an implementation detail behind a named responsibility.

## 1. Capability slices

A capability is a unit of behavior with a trigger, actors, rules, observable results and failure effects. Build the spec as a set of slices, not as a description of folders or layers.

Find slices by asking what a user or another system achieves: submit an order, approve a refund, synchronize a catalogue, issue a monthly invoice, accept an upload, notify a subscriber. Group files, screens, tables and services under the slice they serve. One file may serve several slices. One slice spans several files, jobs and services.

For each slice record:

- purpose, actor, trigger, and the observable result;
- inputs with meaning, units and validation;
- rules, invariants and calculations in domain language;
- state changes and stored effects;
- responsibilities it depends on (see section 2);
- failure behavior, limits and who is affected;
- acceptance scenarios that a rebuilt system can be tested against.

Order the slices by business importance and risk, not by size.

## 2. Responsibilities instead of code

A responsibility is a job the capability needs done, named by what it achieves: "store customer records durably", "deliver notifications", "verify the caller identity", "charge a card", "process the uploaded document", "schedule the monthly run", "search documents by text".

For each responsibility record:

| Field | Content |
| --- | --- |
| ID and name | `RES-03` deliver notifications; neutral, verb-first name |
| Contract | what the caller supplies, what it gets back, in what order, with what guarantee |
| Rules and limits | validation, size, rate, retry, idempotency, timing constraints, as evidenced |
| Guarantees | durability, ordering, delivery, consistency, at-least-once or at-most-once, all only when proven |
| Error behavior | what the capability does when the responsibility fails |
| Security | who may use it, data classification, secrets by reference name |
| Current implementation | `EXT-*` record identifiers that implement it |
| Unknowns | what must be asked before a rebuilt system can rely on it |

Name responsibilities as ports owned by the capability, not as products. "Notification delivery" is a port. "Email provider X" is an implementation of it. A rebuild team may keep X, use Y, or deliver notifications internally. Every choice must satisfy the same recorded contract.

## 3. Abstraction ladder

Describe each subject at the level a decision needs, and stop:

1. **System context** — actors, neighbouring systems, and what crosses the boundary.
2. **Capability** — behaviors the system provides and the responsibilities they use.
3. **Responsibility** — contracts, rules and guarantees, technology independent.
4. **Implementation record** — the concrete technology, configuration location, relied-on features, version, and evidence.

Anything below level 4 (modules, functions, tables, libraries) is useful only to explain the current implementation. Mention it in the evidence annex, not as the design.

## 4. Rewriting observations into specifications

| Observed in the system | Capability-layer sentence |
| --- | --- |
| A handler validates a token against a provider SDK | Callers MUST present an identity that the identity responsibility accepts; an expired or unverifiable identity is rejected before any state change |
| A cron entry runs a worker at 03:00 UTC | Every day, the system MUST recalculate balances once for all active accounts; the run is idempotent for the day |
| A database trigger updates a counter column | Each accepted record changes the account total by the record amount within the same transaction; readers see either the old or the new total |
| An upload is written to object storage, then a queue event triggers a parser | An upload is accepted only if it is complete and of an allowed type; processing may be delayed; a failure is retried and becomes visible to the uploader after N attempts or as unknown |

Keep the concrete technology in the technology record, linked by ID. Do not translate algorithms from source: if a rule is not evidenced, mark it a blocker.

## 5. Vocabulary

- Use domain words the stakeholders use, plus the terms the contracts use.
- Keep two vocabularies side by side when they differ: `system term` and `external contract term`. Map them once.
- Drop implementation words: names of classes, tables, directories, environment suffixes, internal service names. If a client sees one, keep it as an external term and say so.
- Avoid technology words as subjects: "the queue retries the job" becomes "processing retries the job up to N times; retries survive a restart only if evidenced".

## 6. Common failures

- **Vendor-first description.** A section that reads like the vendor's documentation and says nothing about how the system uses it.
- **Code-shaped spec.** Responsibilities named after modules, so a different decomposition is impossible.
- **Hidden dependency.** A service used through a wrapper and never recorded, so the rebuild team cannot size or replace it.
- **Invented guarantee.** Claiming exactly-once delivery, encryption or availability without configuration or a contract.
- **Guessed defaults.** Filling timeouts, retries or limits with plausible numbers. Mark them unknown and ask.
