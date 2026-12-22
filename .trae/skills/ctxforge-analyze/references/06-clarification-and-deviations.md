# Clarifications, contradictions and legacy normalization

## Evidence-driven questions

Only ask about a gap or contradiction actually found during investigation. For each question use a stable local ID and include related capability or component, what was found with evidence IDs, what remains unknown, why it matters to independent recreation, the exact decision requested, priority (blocking or optional), affected documents and status. Prefer one focused question if its answer determines the next step. Ask for a contract or authoritative reference, not a secret, password, private key or access token. Do not ask again for facts already established by source or prior answers unless new evidence changes them.

Examples of question shapes, not generic default questions: a producer is observed but no consumer can be traced in the approved repositories; a declared external API lacks a contract/version; source accepts a value while documentation rejects it; deployment references a secret manager whose provisioning and recovery procedures are absent; a documented permission cannot be traced to a protected operation. Explain precisely what was inspected and avoid claiming that absent evidence proves absence.

Persist questions and answers under `.ai-context/questions/` only with permission and without replacing existing files. Capture question ID, entity IDs, rationale, priority, status (`open`, `answered`, `deferred`, `unknown`, `superseded`, `resolved`), answer, date, respondent/provenance, references, relevant evidence and affected artifacts. An answer is a developer assertion; independently observed behavior requires separate evidence. Support deferral and unknown. If later evidence conflicts, preserve both and mark review needed; do not silently change the answer or promote inference to confirmation.

## Separate representations

Keep four clearly labeled views: (1) current implementation as statically or dynamically observed, with the method; (2) documentation claims; (3) developer-confirmed intended behavior with provenance; (4) proposed target architecture, a recommendation rather than an observation. Add a deviations table connecting conflicting claims, affected behavior, compatibility risk, proposed decision and status. Example categories: documentation vs code, intended vs actual rules, API contract vs behavior, and security policy vs untraced enforcement.

## Assess legacy quality without rewriting history

Investigate duplicated or contradictory rules, unreachable code, coupling, transaction boundaries, authorization gaps, hidden side effects, inconsistent validation, error handling, state ambiguity, fragile integrations and operational weaknesses where evidence permits. Do not label unconventional design defective without explaining evidence and concrete consequence. Separate verified problems from review hypotheses.

Classify each behavior as preserve, change proposed, undecided, or unknown. Unexpected or apparently incorrect behavior may be relied upon by consumers: request a decision before changing it. Recommend target boundaries around domain capabilities, responsibilities, contracts and workflows; do not turn the original directory layout into the target design by default. Explicitly record migration, data compatibility, rollout, reconciliation and rollback decisions as unknown where evidence is absent. Do not claim the target is approved until a stakeholder confirms it.
