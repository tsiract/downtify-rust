# Documenting third-party services

Every external service the system relies on is a responsibility the rebuild team must provide. Do not write a vendor manual. Record what the service does for this system, what the system relies on, and what happens when it fails.

## 1. Two records for each service

Each external service gets one `EXT-*` record and one or more `RES-*` responsibilities in `11-capability-abstraction.md`. Write the `EXT-*` record in `integration-contracts.md` or in the technology annex. Use the same fields for every provider.

| Field | Content |
| --- | --- |
| ID and name | `EXT-04`; product and service name when evidenced, plus environment and account scope by reference, not by value |
| Responsibility | the `RES-*` IDs it implements and the job done in plain words |
| Role in the system | what the system uses it for, in one sentence, in domain words |
| Used features | only the features actually relied on, with evidence and which component uses them |
| Contract | inputs, outputs, formats, units, validation, versioning, what the system must send and expects back |
| Guarantees | delivery, ordering, durability, availability, latency, as claimed by the provider or proven by use; say which |
| Limits and quotas | rate, size, concurrency, retention, timeout, retries; unknown when unevidenced |
| Failure behavior | errors the system handles, what it retries, what the user sees, what state remains, how it recovers |
| Security and data | identity method, secret reference names, data categories sent, data residency and classification as evidenced |
| Lifecycle | setup or provisioning steps, configuration location, environments, rotation, disable or replace procedure |
| Cost and contract | plan, contract, support or compliance obligation, only when documented |
| Unknowns | what must be verified before a rebuild can depend on it |

## 2. Rules

- The capability layer names the responsibility, for example "payment capture", not the product. The product name appears in the `EXT-*` record and in the evidence annex.
- Never state provider behavior from memory. Mark pricing, quotas, SLAs and regional availability as unknown unless a document, contract or configuration shows them.
- Distinguish SDK present, configured, called, and provably used in production. Only the last counts as a dependency.
- Record the provider's exit path: what the system must do if the service is cancelled, replaced or unavailable for a long time. If unknown, make it an open question.
- Never include credential values, account numbers, endpoint secrets or customer payloads. Use reference names and locations.
- One service used by several capabilities is recorded once, then referenced by `RES-*` ID from each capability.

## 3. Moving between concrete and neutral wording

| Concrete statement | Neutral requirement | Keep in the technology record |
| --- | --- | --- |
| Runs on AWS Lambda, triggered by S3 events | "On each accepted upload, a processing step MUST start within the documented delay and be retried on failure" | Lambda function, S3 event rule, memory and timeout setting, retry configuration |
| Sends email through SES | "The user MUST receive a confirmation with the documented content within the documented time" | SES identity, templates, bounce handling, sandbox status |
| Stores files in S3 | "Uploaded files MUST be durable, retrievable by ID and removed after the retention period" | bucket, lifecycle rules, encryption setting, region |
| Uses Postgres with a specific extension for search | "Records MUST be findable by text with the documented ranking rules" | database, extension, version, index definitions, tuning |
| Calls an LLM API to summarize | "A summary MUST be produced from the input in the documented format; a failure MUST not lose the input" | provider, model name, sampling and token limits, prompt references |
| Uses CloudWatch alarms | "An operator MUST be alerted when the documented thresholds are crossed" | alarm names, thresholds, routing targets |

The right side is what the rebuild team acts on. The left side is evidence for the maintainers.

## 4. Replacement analysis

When the service is central enough, add a short replacement section:

1. Which recorded requirements depend on this service.
2. What the system relies on that is specific to it: behavior, format, limit, guarantee, side effect.
3. What a replacement must provide to keep the documented behavior.
4. What changes in the system if replaced: configuration, contracts, data migration, retries, observability.
5. What stays unknown until someone tests or reads a contract.

Do not recommend a vendor. State the requirements and let the rebuild team choose.

## 5. Self-hosted and internal services

Treat an internal platform service the same way. It is a service with a contract and reliability, even when the team owns it. Record owner, versioning, deprecation policy and contact route if evidenced. Do not assume that owning the service means it has no failure mode.

## 6. Recording services in the inventory

The project keeps an Inventory of third-party services as a project file at `.ai-context/inventory/services.json`. Each entry records `id`, `service` (display name), `responsibility` (what it does for this system), `source` (where the analysis found it, for example the `EXT-*` record), `note` (the user's own decision), `replacement` (the vendor the user prefers) and `updatedAt`.

- Whenever the investigation identifies a third-party or platform service — the `EXT-*` records — record it in the inventory with its `id`, `service`, `responsibility` and `source`, alongside writing the `EXT-*` record. The service list and the inventory stay consistent.
- The USER owns `note` and `replacement`. The analysis never invents a replacement or a decision: it leaves them empty and may phrase the open question so the user can answer it.
- The user's decisions are first-class context for any rebuild: a "Re-write to" migration and the hand-off `BRIEF.md` must honour them. A `replacement` is a constraint on the rebuild, not a recommendation from the tool.
- The rule in §4 still holds: the analysis does not recommend a vendor; it only records what the user decided.
- Do not include credential values, endpoints or account identifiers in the inventory, the same as the `EXT-*` record.
