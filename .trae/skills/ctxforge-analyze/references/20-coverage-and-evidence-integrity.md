# Coverage audit and evidence integrity

`ctxforge extract` reports **facts, not behavior**. It lists languages, manifests and declared dependency groups, matches route-declaration patterns as text, tags files by path, and picks out documents and config files. It never compiles or runs the project, and it proves nothing about reachability, schema, call graphs, rules or failures. Every behavior statement in the reconstruction is therefore read by hand. This reference covers the surfaces the facts cannot see, how to prove the analysis is complete, and how to keep the evidence honest.

## Surfaces the facts do not cover

Read each one directly and cite it. A declaration, a manifest entry or a file name is not proof.

1. **Persistence schema.** Read migrations, ORM models, DDL and data-access types. Capture tables, columns, types, primary and foreign keys, constraints, indexes and defaults; cite the schema or migration file. `extract` lists the **declared tables** it finds by convention (DDL `CREATE TABLE`, and Prisma, Django, SQLAlchemy, Rails, Laravel, Sequelize, Knex, TypeORM, Ecto and GORM mappings) with their file and line, and for raw SQL DDL and Prisma models it also reads the declared **columns, types, keys and constraints** from the statement text. It is still a signpost, not a resolved schema: it never connects to a database, so the columns and constraints it reports are declarations that may not match what is deployed.
2. **Entry points and reachability.** Trace how routes, handlers and jobs are registered and mounted, and in what order. A matched route pattern is text evidence, not proof the route is mounted, reachable or still used. Record any route that is declared but unreachable.
3. **Event and message surfaces.** WebSocket frames, SSE, webhooks, queues, topics and pub/sub channels. For each channel record its name, direction, frame or message type, payload fields, trigger and consumers. Consolidate a load-bearing frame set into the interface documents instead of leaving it scattered.
4. **Time and background work.** Schedulers, cron entries, sweeps, retries, TTLs and leases: the cadence, the trigger, idempotency, and the state that survives a restart.
5. **Configuration and secret surface.** Every environment variable, config key, documented default and override order, with the file that sets it and the code that reads it. Record **names and locations, never values**.

## Coverage ledger

Keep two lists and reconcile them: the **units** of the system (packages, modules, handlers, workers, schedulers — taken from the tree, not from the documents) and the **documents** you produced. A unit with no document and no open question is a **silent gap**. A large system is investigated over several sessions, so this ledger is how you know what is left.

## Evidence integrity

- Every material statement carries an evidence anchor — a `path`, and a `path:line` or a symbol or route name when a line is unstable — or it is marked **unknown**.
- **Validate every cited path.** A path that does not resolve is a defect, not a citation. Re-check anchors after a rename or refactor, and prefer a symbol or route name over a bare line number.
- **Reconcile contradictions.** When two documents disagree about the same fact, record the contradiction and resolve it; never leave both. In particular, do not let one document call a surface "out of scope" while another says it is "documented in full".
- **Keep a declared-unknown register.** Each open question names the file or person that would answer it, in the same shape as the `.ai-context/` questions. A gap with no question is invisible, so every uncovered surface ends as either a document or an open question.

## Hand-off

State what you inspected, what you ran with permission, what you did not inspect, and what needs human confirmation. Documents existing is not evidence of completeness: list the silent gaps and the unresolved questions. Run `workflows/context-coverage-audit.md` before you claim readiness.
