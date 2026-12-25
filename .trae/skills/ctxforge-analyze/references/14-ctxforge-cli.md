# Use the Context Forge CLI

The `ctxforge` binary gives you **facts**, not conclusions. It reads file names, small text files, dependency manifests and a bounded set of source files for declared endpoint and schema patterns. It never compiles or executes project code. Use its output as evidence. Do not treat its output as the analysis result.

At startup, find which Context Forge command is available:

1. Look for an installed skill directory: run `ctxforge` from the environment if the command is on PATH.
2. If the `ctxforge` command is missing, say so and continue with manual file inspection. Do not pretend you ran it.
3. Record in the checkpoint the exact command line you ran, its version (`ctxforge version`) and the output path.

Ask the user before you run any command if it reads a path outside the approved roots. Do not pass secrets, credentials or personal data on a command line.

## Command list

| Command | What it gives you | When to use it |
| --- | --- | --- |
| `ctxforge extract [--output FILE] [--max-files N] [--tag NAME] [--no-memory] [DIRECTORY]` | Language-neutral facts: detected platforms, languages, manifests, dependency groups, declared routes and tables (with declared columns, types, keys and constraints for raw SQL DDL and Prisma models), topic signals, documents, config files, totals | First. This is the starting inventory for any language or platform. |
| `ctxforge extract --tag laravel --tag` (repeat `--tag` with commas) | Exit code 1 when a tag has no evidence | To test one expectation, for example "is this really a Laravel app?" |
| `ctxforge share-skill [--repo OWNER/REPO] [--format text\|url\|json] [--submit]` | A prefilled GitHub "new issue" from a redacted skill digest read on stdin, labelled `skill-sharing` | Only when a contributor wants to report a pattern ctxforge missed. It reads the digest from stdin, never stores it, and submits nothing unless `--submit` is given with `gh` authenticated. Defaults to the `tsiract/ctxforge` repository. See `references/22-skill-sharing.md`. |
| `ctxforge search --query TEXT [--limit N] [--no-cache]` | Ranked file paths with a lexical similarity score and cache statistics | To find where a behavior, entity or message lives when you do not know the code. |
| `ctxforge pack [--budget N] [--query TEXT] [--output FILE]` | One Markdown document with selected files, a reason per file and a list of files left out | To start reading a large repository inside a token budget. |
| `ctxforge inventory [--output FILE] [DIRECTORY]` | Every file with a SHA-256 hash and extension label | To compare two scans and to record what you saw. |
| `ctxforge validate --inventory FILE [DIRECTORY]` | Changed, added and deleted files since the saved inventory; exit 1 when it differs | At the end of a session, to state whether the tree changed under you. |
| `ctxforge symbols [DIRECTORY]` | Go package-level declarations and imports | Only for Go code, only as a location hint. Never as a behavior claim. |
| `ctxforge rag upload\|jira\|confluence\|github\|gitlab\|trello\|query` | External knowledge indexing and secure retrieval, with ticket hierarchy classification | To add design docs, wikis and tracker issues to the store, then query them. See `references/16-rag-and-external-knowledge.md`. |
| `ctxforge serve [--host HOST] [--port N] [--key KEY]` | One HTTP server: the web UI, the human API (`/api`), the machine Context API (`/v1`) and MCP over HTTP (`/mcp`) | When another AI tool must retrieve context over HTTP, or when you register `/mcp` as an MCP endpoint. A non-loopback host requires `--key`. |
| `ctxforge mcp` | An MCP server (stdio JSON-RPC) over the knowledge store | When the client launches the process itself. A client that dials HTTP uses `serve`'s `/mcp` instead. |
| `ctxforge agents detect` | Offline executable and configuration evidence for supported agents | To record which agent client the team uses. |
| `ctxforge agents list` / `inspect NAME` | Documented skill locations and limitations per client | To write the client-specific part of the handoff. |
| `ctxforge agents install --agent NAMES --dry-run` | Planned skill paths, no writes | Before installing; show the plan to the user. |
| `ctxforge agents validate --agent NAME` | Whether the installed skill matches the bundle | To confirm the skill the agent loads is the current one. |
| `ctxforge skill list` / `inspect ctxforge-analyze` | The bundled skill and its files | To list what the bundle contains. |
| `ctxforge skill export --output FILE.zip` | Deterministic ZIP of the skill and its checksum | When the user wants the skill outside a project. |
| `ctxforge skills list` / `inspect ID` / `suggest [DIRECTORY]` | The external skills and MCP servers Context Forge recommends (REA, Rust Anything, Figma, Atlassian, GitHub, the Unity, Unreal, Godot and Qt editor servers, Fallow and jscpd for duplicated and dead code, and Dashboard Design and Build Admin Panel for admin and dashboard UI) and which fit this project, with the evidence | To detect and recommend an external option instead of a Context Forge command. It installs nothing; see `references/19-external-skills.md`. |
| `ctxforge init --agent NAME` | Installs the skill in the project | Only when the user asks to install. |
| `ctxforge analyze --agent NAME --yes` | Launches the agent with the skill prompt | Only by the user, with consent. Do not launch an agent from inside an agent session. |
| `ctxforge serve [--host HOST] [--port N] [--key KEY] [--ollama URL]` | Serves the local web UI for uploads, connectors, models, prompts and analysis progress | Only when the user asks for the UI. It is a user-facing command; do not start it from inside an agent session. |

`ctxforge setup` (and `init`) and `ctxforge extract` keep a small local memory of what ctxforge observed at `.ai-context/memory.json`. It holds the same structural facts the extract reports — language, platform and framework names, counts, and the project folder name — and no file path, secret or source text, so it is safe to keep. `ctxforge extract --no-memory` skips the refresh, and a project that was never set up records nothing. To contribute a pattern back, `ctxforge share-skill` reads a **redacted, generalized** digest as JSON on stdin (`title`, `summary`, `details`, optional `category`), which is **never written to disk**, runs a fail-closed redaction check, and builds a prefilled GitHub "new issue" URL (`?title=&body=&labels=skill-sharing`) with the path-free memory attached as context. It opens and submits nothing unless `--submit` is given (which creates the label if the repository lacks it and runs `gh issue create`). The agent authors the digest by following `references/22-skill-sharing.md`; a digest that still carries a path, secret, URL or code fence is refused with exit 1 and the classes to fix. Repairing a wrong detection is a local edit to the analysis, not a change ctxforge makes to the skill itself.

`ctxforge serve` is local-only. It binds to `127.0.0.1` by default with no authentication; a non-loopback bind requires a UI PIN (the browser asks for it) and `--key` (the machine `/v1` and `/mcp` API). The PIN is never a flag — it is read from `CTXFORGE_PIN` in `ctxforge.env` or prompted for, hidden, at startup. Host and port default to the optional `ctxforge.config.json` in the served project directory (both files are written by `ctxforge init`); secrets and overrides come from its optional `ctxforge.env`. The `ctxforge.` prefix keeps these from colliding with a project's own `config.json` or `.env`. Record the exact command line and URL in the checkpoint if the user runs it.

## Safe order of use

1. `ctxforge version` — record the tool version.
2. `ctxforge extract` — capture facts to `.ai-context/evidence/ctxforge-extract.json` when the user approves writing there. The output file must not already exist.
3. Read the facts. For each detected platform, choose the matching workflow. For example `laravel` → `laravel-and-php-apps`; `ios` → `mobile-apps`; a `game` kind or `unity`/`unreal`/`xbox-series` → `game-projects`; `tauri`/`desktop-app`/`qt`/`dotnet` → `desktop-apps`; a `binary-artifact` purpose or a `native-binary`/`binary-package`/`game-archive` id → the platform workflow plus `references/17-reverse-engineering-pattern.md` for the source-less route; `nodejs-backend`/`bun-project`/`aws-lambda`/`serverless` → `nodejs-bun-and-serverless`; `react`/`svelte`/`vue`/`front-end` → `web-front-ends`; `external_tools_evidence` not empty → `design-trackers-and-knowledge-tools`.
4. Use `ctxforge search` to locate the files for one capability, then `ctxforge pack` or plain reading to study them. Read `workflows/unfamiliar-codebase-orientation.md` when nobody on the team knows the code.
5. Investigate behavior by reading code and configuration. The extract cannot see behavior.
6. `ctxforge extract --tag <expected>` to confirm or refute a hypothesis. A missing tag is evidence of absence, not proof of a change.
7. `ctxforge validate --inventory FILE` at the end to report tree stability.

## What the output means

`classification: observed` means the tool saw these files. It does not mean the claim is verified behavior. Every `Platform` entry has:

- `id` — short name, for example `laravel`, `ios`, `tauri`, `godot`, plus `unity`, `unreal`, `qt`, `dotnet`, and the source-less artifact ids `native-binary`, `binary-package`, `game-archive`, `xbox-series`.
- `kind` — `web-application`, `mobile-app`, `desktop-app`, `game`, `system`, `deployment`, `library-or-service`, `binary-artifact`.
- `confidence` — `high` (marker file that exists only for that product), `medium` (a manifest that needs another signal), `low` (a generic manifest or file name).
- `evidence` — the files that caused the detection, with paths from the project root.
- `notes` — what the file does **not** prove.

`frameworks` lists declared frameworks, libraries and toolchains per ecosystem (`node`, `python`, `ruby`, `php`, `go`, `rust`, `jvm`, `dotnet`, `dart`, `swift`). Each entry names the manifest that declares it and a note about what the declaration does not prove. Use it to pick the reading order, not to describe behavior.

`purpose` is an inference about the project shape, with `kind`, `confidence` and `reasons`. Kinds include `web-application`, `mobile-app`, `desktop-app`, `game`, `system`, `cli-tool`, `library`, `monorepo`, `infrastructure`, `multi-platform`, `documentation-only`, `binary-artifact` (only compiled or packaged artifacts were found, so the rebuild is a disassembly/metadata/runtime reverse) and `unknown`. It is a hypothesis. Test it and correct it in `product-overview.md`; never cite it as a fact.

`topics` gives file-name signals only. It tells you where to look, nothing more. `routes` and `tables` are declared endpoints and database tables (or mapped models) read by common framework patterns from a bounded set of source files; each names its file and line. For raw SQL DDL and Prisma models each table also carries the declared `columns` (name, type, `not_null`, `primary_key`, `unique`, `default`, `references`) and `constraints` (primary key, foreign key, unique, index, check) read from the statement text; the other ORM patterns record the table name only. All of it is text evidence: a route is not proof that it is mounted or reachable, and a table, column or constraint is not proof that it exists in a running database or that its schema matches. `documents` and `config_files` are candidate reading lists. `external_tools_evidence` lists design, tracker and wiki reference files such as a design file or a tracker configuration; the tool does not read their content. `totals.truncated` means the scan stopped at `--max-files`; state that the result is partial. `documents` counts every recognised text file, so an in-tree documentation site can dominate it — read those as documented claims, not behavior. The `git` facts are bounded by `git.max_files` and `git.max_commits`, and `git.truncated` true means older history was not walked; state the history is partial instead of citing it as complete.

## Rules for citing tool output

- cite the file path and the tool version, not only the tool name.
- never copy a fact into a document without checking the referenced file. The extract is a signpost.
- a tag or topic hit is not a capability, a rule or a contract. Investigate before you write.
- when the extract contradicts the user, keep both statements and mark the conflict.
- exit code 1 with a text `No evidence for tag` is a normal result. It is not a tool failure.
- exit code 2 means you used the command wrongly. Fix the command; do not write an unknown instead.

## Limits you must state

- The extract reads a bounded set of source files for declared endpoint and schema patterns and can list some routes and tables, but it does not read full source syntax. It cannot find rules, permissions, data meaning or reachability; treat a route as text evidence, not proof that it is mounted, and a table — and, for raw SQL DDL and Prisma models, its declared columns, types, keys and constraints — as read from source text only, never a resolved schema.
- A framework, tool or service declared in a manifest is intent. The extract does not prove it is imported, configured, deployed or correct. Read the import sites and the configuration before you write a capability.
- Design files, tickets and wiki pages are documented claims. Their content is outside the extract and outside the repository; ask before any external access.
- `require`/`dependencies` groups give declared names only. Supported lockfiles are read for pinned versions, but resolution is bounded and transitive dependencies are best-effort.
- Branch, tag, environment and feature-flag differences are not visible.
- Generated and vendored trees are skipped, so code that only exists there is not counted.
- Compiled and packaged artifacts (executables, libraries, installers, game archives) are recorded by file name only; the bytes are not read, so an artifact id is a routing hint for disassembly or extraction, not observed behavior. A folder that contains only artifacts reports the `binary-artifact` purpose.
- Windows, Linux and macOS give the same facts. Paths are reported with `/` separators.
- `search` similarity is lexical: shared words and identifiers only. It cannot match two files that describe the same idea in different words. Report a hit as a lead.
- The search cache is one file, by default `.ai-context/cache/similar.json`. It holds file paths, hashes, sizes and term counts. Delete it freely; it is not evidence. Use `--no-cache` when the user does not want it written.
- `pack` selection is a heuristic over paths, sizes and an optional query. The omitted list is not a list of unimportant files. A pack is a reading start, not a summary of the system.
