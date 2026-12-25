# Domain model, state and data lifecycle

## Discover concepts and ownership

Use terminology from product documents, interfaces, schemas, code and developer interviews. Map synonyms and conflicting definitions instead of merging them by name. For each concept capture meaning, owners, relationships, identifiers, lifecycle and evidence. Mark unknown cardinalities and invariants. A database table does not automatically equal a business entity; a shared database does not establish a single owner.

Inspect migration definitions and constraints, schema specifications, queries and data access patterns where available; record database dialect or schema versions as observed configuration. Seed this from `ctxforge extract`: for raw SQL DDL and Prisma models it lists each declared table with its file and line plus the declared columns, types, keys and constraints, and for the other ORM patterns it lists the declared table name only. Treat that as a citation-ready starting list, not proof — it never connects to a running database, so confirm each entry against the file. Identify persistence systems, logical datasets, producers, consumers, migration order, indexes and constraints when relevant to externally required semantics. Do not copy actual customer records, secrets, sensitive sample data, source queries or proprietary schemas into a clean-room handoff without authorization.

## Specify independently of storage technology

For each entity or value record domain description, logical fields and data types, units, requiredness, null vs missing behavior, defaults, uniqueness and scope, valid ranges, invariants, associations, ordering and deletion effects. Separate contract fields from implementation-only storage details. State if observed field representations are wire/storage encodings rather than semantic meaning. Avoid presenting inferred defaults or constraints as confirmed. If storage engine-specific behavior affects users, document the observable compatibility requirement separately from any target technology recommendation.

For stateful concepts define states, allowed transitions, triggering actors/events, guards, side effects, invariants, failure behavior and evidence. Explicitly flag unknown initial/terminal states, forbidden transitions and concurrency. If state is implicit, document the evidence and inference rather than inventing an enum. Identify atomicity, isolation, consistency and conflict-resolution requirements only if supported; transactions in source indicate configured behavior, not proof of every runtime outcome.

## Data lifecycle and integration

Trace creation, reading, update, deletion, retention, archival, export/import, ownership transfer and reprocessing where evidenced. Record source of truth, authoritative producers and permitted consumers, schema versions, migration/compatibility requirements, audit needs, sensitive classifications and access boundaries. Treat reference data and file/object storage as data domains too. Capture temporal semantics: event time vs processing time, time zone, precision, ordering and retention when supported.

For data shared across applications, distinguish direct calls, replicated copies, events and common storage. A source-to-consumer connection needs evidence, not mere co-location. Record the contract and data meaning, not actual payloads. Note missing external schemas, dashboards, migration histories or access as explicit unknowns and targeted questions. Never infer legal retention periods or encryption guarantees.
