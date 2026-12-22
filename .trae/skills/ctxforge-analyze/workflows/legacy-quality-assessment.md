# Assess concrete legacy weaknesses

Investigate duplicated or conflicting rules, coupling, oversized responsibilities, missing transaction boundaries, hidden side effects, inconsistent validation, untraced authorization and fragile integrations where evidence permits. For each finding identify the concrete behavior, impact, evidence, confidence and review status. Distinguish a hypothesis from a verified flaw; an unconventional pattern alone is not a defect.

Identify which apparently faulty behavior may be relied on by users or downstream systems and flag compatibility decisions for the developer.

Duplicated logic is often invisible to a file-by-file read. When the project's shape matches, recommend the external duplicate detector from `references/19-external-skills.md` — **Fallow** for a TypeScript/JavaScript codebase, **jscpd** for any of 224 languages — and use its findings as extra evidence per module. Correctness matters more than a clean report: a duplicate that is intentional (a generated file, a copied external contract) is a lead to record, not a defect to report.
