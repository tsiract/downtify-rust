# Behavioral reconstruction and acceptance

## Capability discovery

Derive capabilities from user-facing entry points, commands, event consumers, scheduled jobs, documentation and tests. Group by domain goal rather than controller, package or filename. Do not infer a business purpose solely from an identifier. Record discovered capability, purpose, actor, trigger, application, evidence and confidence, and distinguish observed from documented behavior and intended behavior. An application may provide several roles and a capability may span multiple applications.

For each material capability document, where evidence exists:

1. Actors, identities, roles, tenant boundaries, permissions and authorization decisions.
2. Trigger, preconditions, input meaning, required/optional fields, formats, units and validation rules, including ordering and boundary cases.
3. Business decisions, invariants and calculations expressed in domain language; explicitly specify rounding, time zones and ordering when evidenced. Avoid translating original code or inventing a formula.
4. Stepwise observable processing and state transitions; transactional boundaries and consistency only if supported. Describe what must happen, not internal method calls.
5. Results and externally observable response semantics, status and errors, data changes, events, notifications, audit records and external side effects.
6. Concurrency, duplicate requests, retries, idempotency, partial failure, compensation, timing constraints and recovery where supported. Otherwise list them as unknown, not absent.
7. Source-free acceptance criteria, related contract IDs, evidence IDs, known contradictions and outstanding questions.

## Trace a workflow end to end

Start with an observed trigger. Follow routing/dispatch to authentication and authorization, validation, decision points, domain operations, transaction/persistence, integrations/events, response and error handling. Trace branches rather than only a happy path. Search related tests and specifications. Record each hop separately; do not assert control flow beyond the inspected evidence. Asynchronous queues, scheduled tasks and asynchronous side effects require their own producer/consumer boundaries and failure semantics; do not infer a missing consumer is nonexistent.

Include a compact trace table: step | actor/component role | observable operation | evidence ID | classification | uncertainty. Keep implementation-specific symbols and paths in the evidence annex; the blueprint references opaque IDs. If dynamic dispatch, reflection, plugins or generated code prevent tracing, identify precisely where the chain ends.

## Acceptance scenario design

Create evidence-backed, implementation-independent Given/When/Then scenarios for each significant behavior: happy path, invalid inputs, missing permissions, boundary values, duplicates, concurrency, failures of external systems and recovery, as applicable. Each scenario should state initial state, actor/permission, stimulus, observable response, resulting durable state, side effects and evidence/uncertainty. Do not create expected results unsupported by evidence; label a proposed test or open decision explicitly as proposed. Existing tests can corroborate a scenario but are not themselves an acceptance criterion for a different implementation.

## Completeness checks

For each capability ask: could a team reproduce the same externally visible behavior, including failures, without source? If an input schema, rule, ordering, policy, side effect, state transition or error outcome is unknown, list it as a blocker or explain why not required. Distinguish behavior preservation from replicating internal flaws. Do not silently correct apparently wrong behavior that consumers might rely on.
