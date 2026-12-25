# Audit coverage and close silent gaps

Use this when a reconstruction is nearly done, or when a rebuild is about to start from the documents alone, to find what the analysis missed before the source is gone. The facts tool cannot see behavior, so completeness is proven by reading, not by the extract.

1. Build the **unit list from the filtered first-party tree** — packages, modules, handlers, workers, schedulers — not from the documents. Exclude generated, vendored and build output and the in-tree documentation site, and record what you excluded and why.
2. Build the **document list from `.ai-context/reconstruction/index.md`** and its wiring.
3. Map units to documents. Mark every unit with **no document and no open question** as a silent gap.
4. For each silent gap, either write the document or record an open question that names the file which would answer it. Prefer the question when evidence is missing; never invent a document to fill a template.
5. Re-audit the five surfaces in `references/20-coverage-and-evidence-integrity.md` — schema, reachability, events, time and background, config and secrets — since these are exactly what `ctxforge extract` cannot report.
6. Validate that every evidence anchor resolves; fix the path or mark the claim unknown. Reconcile contradictions between documents.
7. Update the index wiring so each new document and ID is linked, and record what remains un-inspected.
8. Report the silent gaps and the unresolved questions in the hand-off. Do not claim readiness because a file exists.
