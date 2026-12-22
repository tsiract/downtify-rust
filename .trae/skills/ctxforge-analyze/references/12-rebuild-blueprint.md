# The rebuild blueprint: write as if the code will be deleted

Assume that one year after this investigation, the source code, the vendor contracts and the original team are gone. Only these documents remain. Someone must build the system again from them. That is the bar for every file.

Rewrite readiness does not mean "the documents exist". It means a competent team can read them and act without asking the old team a question they cannot answer.

## 0. Recreate into a new folder; never revamp the source

A rebuild produces a **new** project, never an edit of the old one. Read the source for facts only. Every artifact you write goes into a new location: the reconstruction document set under `.ai-context/reconstruction/`, and a recreated project under `.ai-context/rewrite/out/<target>/` once a "Re-write to" card is handed off to you (the brief is in that folder). Never modify, move or delete a file in the original project. A rewrite that edits the source has failed both this rule and the delete test below.

## 1. The delete test

Apply this test to every material statement:

1. Could a builder implement the described behavior without seeing the source? If the statement needs a source file to make sense, rewrite it.
2. Could a builder replace the technology and keep the behavior? If the statement names a product where it should name a responsibility, move the product into the `EXT-*` record.
3. Could a builder be held to the statement? A testable statement has inputs, an outcome, and a failure rule.
4. Is the statement true? It has an evidence ID, an attributed decision ID, or it is marked unknown.

A statement that passes all four belongs in the capability layer. A statement that fails only point 2 belongs in the technology record.

## 2. Rebuild order

Structure the package so a team can build in this order. Each stage depends only on the earlier ones.

1. **Purpose and actors.** Who uses the system, what it achieves, and what is out of scope.
2. **Domain and data.** Terms, identifiers, invariants, ownership and lifecycle. A builder cannot write rules without these.
3. **Capabilities and rules.** Each capability with trigger, permission, validation, rules, state changes, outputs and failures.
4. **Interfaces and contracts.** How the outside world talks to the system and how the system reaches other systems.
5. **Responsibilities and technologies.** What each external service or platform provides, its contract, limits and failure mode.
6. **Operations.** Delivery, deployment, configuration, observability, backup, recovery and operational limits.
7. **Verification.** Acceptance scenarios that prove the rebuilt system behaves like the old one.
8. **Decisions and deviations.** Where the rebuild may differ, and the evidence behind each decision.

## 3. What "a system" covers

Use the same method for every kind of system, and record what kind it is at the start: a web application, a back-office application, a command-line tool, a service or API, a batch pipeline, a data platform, a scheduler, a library, a mobile or desktop client, a firmware image, an operating-system kernel, a device driver or an embedded controller.

The dimensions change with the kind, the method does not. Use the table to choose which questions matter most.

| Kind | Contracts | State and data | Failure and safety | Operations |
| --- | --- | --- | --- | --- |
| Web or back-office app | screens, routes, sessions, forms, status and error pages | persisted entities, drafts, retention, audit trail | partial writes, retries, duplicate submissions, recovery | deploy, rollback, feature flags, monitoring |
| Service or API | operation, method, payload, status, versioning, rate | idempotency keys, persisted state, cache | timeouts, retry, backpressure, degradation | scaling, quotas, alerting |
| Batch pipeline or data platform | dataset schema, partition, lineage, freshness | authoritative source, derived data, recompute rules | partial runs, reruns, late data, poison records | schedules, backfill, capacity |
| CLI or library | commands, options, output, exit status, versioning | files or memory, configuration precedence | error messages, partial output, interruption | install, upgrade, compatibility |
| Mobile or desktop client | local state, sync protocol, version compatibility | cache, offline changes, conflict resolution | network loss, conflict, migration | release channels, update path |
| Kernel, driver or firmware | hardware interface, syscalls or commands, memory and timing contracts | on-disk or flash layout, boot state, recovery state | fault handling, watchdog, panic, thermal and power limits | flash, rollback, field update |

## 4. Kernel and platform subsystems

For low-level systems, write the specification in the same layers, with a hardware boundary instead of a vendor API:

- **Hardware contract.** Which device or interface the code talks to, the registers, commands, interrupts, timing limits and error signals. Record these as external contract, not as an implementation detail.
- **Service contract.** The operations the subsystem provides upward: system calls, driver entry points, message formats, memory ownership, concurrency rules.
- **State and layout.** Boot state, on-disk or flash layout, versions, migration between layouts, recovery state, what a power loss may leave behind.
- **Resource limits.** Memory, stack, interrupt latency, throughput, thermal and power limits, with evidence.
- **Fault model.** What must happen on a malformed request, a device error, a watchdog expiry or a corrupted image.
- **Update and rollback.** How the running image is replaced and how it returns to a known good state.

Keep hardware names as concrete evidence as you would a cloud vendor. State what the subsystem requires of the hardware, so the board or device can change.

## 5. Worked example: one capability, both layers

**Capability layer** (`functional-capabilities.md`, `CAP-07` submit expense claim):

- Actor: employee with an active role. Trigger: submit from the claim form or the API.
- Preconditions: claim is in draft, at least one item, currency allowed by policy `BR-12`.
- Validation: amount greater than zero; receipt attached for amounts above the policy threshold; date not in the future.
- Rules: totals are recalculated server-side; the approver is selected by cost centre and amount band `BR-13`.
- Effects: claim moves to submitted, an approval task is created, the submitter is notified, an audit record is written.
- Failure: if notification fails, the claim still moves to submitted and the notification is retried; if the approval task cannot be created, the claim stays in draft and the submitter sees an error.
- Limits: submission MUST be rejected for a claim already submitted by a concurrent request.
- Acceptance: `AC-31`, `AC-32`, `AC-33`.
- Evidence: `E-201`, `E-202`. Unknowns: `Q-19` (approval rule for missing cost centre).

**Technology record**:

- `RES-04` persistence — relational database, table group `claims`, transaction per submission.
- `RES-06` notification — message queue and email provider `EXT-02`, template reference, retry policy in configuration file, at-least-once.
- `RES-07` approval workflow — managed workflow service `EXT-05`, process definition identifier and version, task creation API, client-side timeout.

An implementer can build `CAP-07` from the first half. A maintainer can re-provision or replace the second half.

## 6. Final review

- Read the package as the only available source. Note every question you cannot answer. Each one becomes an open question or a blocker, not a silent gap.
- Confirm that every technology appears once as a named record and everywhere else as a responsibility.
- Confirm that every capability has at least one failure scenario and one acceptance scenario, or a stated reason why not.
- Confirm that the operations section lets someone deploy, observe and recover the rebuilt system.
- State plainly which parts are ready to rebuild, which are partial, and which block.
