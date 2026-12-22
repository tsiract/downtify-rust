# Orient yourself in a codebase you do not know

Use this workflow when the request is "we must replace, migrate or rebuild this project, and nobody on the team knows the code". The goal of this pass is **orientation**, not conclusions. You produce a map that says what the system is, where its behavior lives, and what still has no evidence.

Permission rules from `SKILL.md` apply. Do not run project code. Do not install anything. Do not send code to a provider without consent.

## 1. Facts before reading

1. Run `ctxforge version` and record it.
2. Run `ctxforge extract`. Write the JSON to `.ai-context/evidence/ctxforge-extract.json` only with approval.
3. Read `purpose`, `frameworks`, `platforms`, `languages`, `manifests`, `documents` and `topics` first. These fields exist so you do not start from a random file.

`purpose` is an **inference** with reasons. Treat it as a hypothesis to test in step 3, then correct it in `product-overview.md`. Common labels: `web-application`, `monorepo`, `cli-tool`, `library`, `mobile-app`, `desktop-app`, `game`, `system`, `infrastructure`, `multi-platform`, `documentation-only`, `unknown`.

`frameworks` lists declared frameworks and toolchains with the manifest path and a note about what the declaration does not prove. A declared framework is intent. Find the import sites, the configuration and the entry point before you write anything about it.

If `purpose.kind` is `unknown` or the confidence is `low`, stop and ask the owner one question: "what does this system do for its users, and what must keep working after the rebuild?" Do not guess.

## 2. Find where a behavior lives

`ctxforge search` ranks files by lexical similarity to a phrase. Use the words the users use: `invoice`, `refund`, `tenant`, `timeout`, `retry`, `approve`.

1. Run `ctxforge search --query "<words from the user or the ticket>" --limit 20`.
2. Read the top hits. Note the file paths in the coverage ledger.
3. Repeat for each capability, entity, external service and error message you must understand.
4. Search for the identifier a user recognizes: a screen title, an email subject, a status value, a CSV column, a log message.

The index is one local cache file, by default `.ai-context/cache/similar.json`. It is a cache: delete it any time. Use `--no-cache` when the user does not want files written. A cache hit for an unchanged file is reused; a changed file is re-indexed.

**Limit you must state.** Similarity here is lexical: shared words and identifiers. It does not understand meaning. A file can rank high because of a comment, and a relevant file can rank low because it uses different words. Report search results as leads, never as findings.

## 3. Bootstrap the reading

`ctxforge pack` writes one bounded context document from the repository: documentation, manifests, entry points, then shallow files, or the files that best match a `--query`.

1. Run `ctxforge pack --budget 200000 --output .ai-context/evidence/context-pack.md` when the user approves the path. The output file must not already exist.
2. Read the pack. It is a starting point for questions, not a summary of the system.
3. For a specific question, run `ctxforge pack --query "<phrase>" --budget 80000` and read only that.
4. Record in the coverage ledger which files you read and which you did not.

Never present a context pack as evidence of behavior. Each selected file has a `Reason`, and each reason is a heuristic: "dependency manifest", "possible entry point", "possible test". The pack also lists the files that did not fit the budget. Those files are not unimportant.

## 4. Map the system in a fixed order

Work from the outside in. Each step produces content for the documents in `references/09-document-catalog.md`.

1. **Boundary.** What starts and what talks to what: processes, containers, servers, scheduled jobs, clients, external services. Evidence: manifests, `Dockerfile`, `Procfile`, `serverless.yml`, `cdk.json`, CI configuration, deployment files.
2. **Entrances.** Every way behavior starts: HTTP routes, CLI commands, message consumers, cron entries, UI screens, webhooks, startup hooks. Evidence: route tables, controller names, `main` functions, screen files.
3. **One full path.** Follow a single request or action end to end: input, validation, authorization, decision, state change, external call, response, error. Write it as a capability slice with `references/11-capability-abstraction.md`.
4. **State.** What the system stores, where, who owns it, how it changes, how long it lives. Evidence: migrations, schema files, model names, storage configuration.
5. **Rules.** What must be true, what must be refused and what makes the system reject or compensate. Write acceptance scenarios that do not mention the current implementation.
6. **Time and failure.** Retries, timeouts, duplicates, partial failure, rollback, recovery, expiry, idempotency.
7. **Operations.** Configuration names, secret locations (never values), environments, release steps, monitoring, backup, restore.

For each step, write the evidence path and the label: `observed`, `documented`, `inferred`, `developer-confirmed` or `unknown`.

## 5. Produce the orientation map first

Create `.ai-context/reconstruction/product-overview.md` before any other document, with these sections:

- Purpose, in one paragraph, with its evidence label.
- Actors and their goals.
- Main capabilities, each with an ID and one sentence.
- System boundary diagram in text: clients, services, data stores, external providers.
- Technology record: declared stack, declared frameworks, deploy shape, each with the manifest path.
- What is confirmed, what is inferred, what is unknown.
- The reading ledger: which areas you covered and which you did not.
- The first three questions for the owner, each tied to evidence.

Then continue with the remaining documents as the investigation allows. A short honest map beats a complete-looking package with invented rules.

## 6. Checkpoints for a long migration

- After each pass, update `.ai-context/checkpoint.md`: commands run, files read, decisions taken, open questions, next step.
- Keep one line per capability with status: `mapped`, `partly mapped`, `blocked`.
- Use `ctxforge validate --inventory FILE` at the end of a session to show whether the tree changed while you worked.
- If the project is a monorepo, split the work per deployable unit and repeat steps 1 to 4 for each unit. The extract reports one platform entry per marker, not one per workspace.

## 7. Stop conditions

Stop and ask when:

- two sources disagree about a rule and both look current;
- a capability has no visible entry point or no visible storage;
- the rebuild depends on a service you cannot inspect;
- a behavior looks intentional but undocumented and the owner is unavailable;
- the tree changes under you while you read it.

Write the stop reason in the checkpoint. Never fill the gap with a plausible design.
