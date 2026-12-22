# RAG and External Knowledge

This reference defines how to use the `ctxforge rag` system to augment your investigation with external documentation, design artifacts, and tracker data — and how the same knowledge store doubles as a retrieval source for other AI tools.

## Command Overview

Use `ctxforge rag` to bridge the gap between source code and external knowledge bases.

- `rag upload --file PATH [--type TYPE] [--scope ID:ROLE,...]`
  Indexes a local file. Supports `pdf` (text extraction) and `image` (OCR).
- `rag jira --key KEY [--scope ID:ROLE,...]`
  Fetches and indexes a Jira issue.
- `rag confluence --id ID [--scope ID:ROLE,...]`
  Fetches and indexes a Confluence page.
- `rag github --ref OWNER/REPO#N [--scope ID:ROLE,...]`
  Fetches and indexes a GitHub issue.
- `rag gitlab --ref GROUP/PROJECT#IID [--scope ID:ROLE,...]`
  Fetches and indexes a GitLab issue.
- `rag trello --card CARD_ID [--scope ID:ROLE,...]`
  Fetches and indexes a Trello card.
- `rag query --text TEXT [--roles ROLE,...]`
  Performs secure vector search across indexed content.

## Multi-Modal Extraction

### PDF and OCR
When `ctxforge extract` reports PDF documents or images, use `rag upload` to make them searchable.
- PDFs are processed via `pdftotext`.
- Images are processed by a local LLM's vision model (e.g., `llava`), or by an opt-in paid cloud vision provider that speaks an OpenAI-compatible chat-completions API. Ensure the local LLM URL (`OLLAMA_URL`) is configured.

### External Connectors
Trackers and wikis provide the critical "why" context that source alone cannot.

- Use `rag jira`, `rag github`, `rag gitlab` or `rag trello` for requirements, bug reports and historical decisions.
- Use `rag confluence` for architecture diagrams, meeting notes and technical specs.

Each connector writes a normalized record with metadata keys: `provider`, `key`, `kind`, `state`, `url`, `parent`, `epic`, `project`, `labels` and `children`. This lets the agent cite provenance instead of paraphrasing a ticket from memory.

## Ticket hierarchy (epic vs parent vs subtask)

Tracker hierarchies differ per provider, so the connectors classify every ticket into one **provider-neutral** kind and store it in `metadata.kind`:

- `epic` — the issue is an epic (a container of work).
- `parent` — it has children (sub-issues, subtasks, child cards).
- `subtask` — it belongs to a parent or is an explicit sub-task; `metadata.parent` (and `metadata.epic` when known) point upward.
- `task` — a standalone work item.

How each provider is read:

- **Jira** — `issuetype.name` (`Epic` → epic; `Sub-task`/`Subtask` → subtask); `parent.key` and `parent.fields.issuetype.name` give the parent and epic.
- **GitHub** — issue `type.name == "Epic"`, or an `epic` label; `parent_issue_url` → subtask; `sub_issues_summary.total > 0` → parent. Pull requests are rejected.
- **GitLab** — `type` (epic/task), the `epic` label, and `epic.iid` (parent epic).
- **Trello** — the `epic` label, an `[EPIC]`/`EPIC:` title marker, or a `Parent:` line in the description.

**Use this when rebuilding:** treat an `epic`/`parent` as a capability or workstream and its `subtask`/`task` children as the concrete capabilities or scenarios under it. Never flatten a subtask into a top-level capability without its parent, and cite the `url` and `key`.

## Secure Retrieval and Scoping

The RAG system enforces **Role-Based Access Control (RBAC)** at the chunk level.

1. **Scoping**: When indexing, assign a scope and required roles (e.g., `internal:admin`).
2. **Authorized Querying**: Use the `--roles` flag during `rag query` to specify the current user's permissions.
3. **Evidence Citation**: When citing RAG hits, include the `DocumentID`, `source`, `type`, `metadata` and `Score` as evidence. These fields are attached to every search hit.

## Use the store from your own AI (external API and MCP)

`ctxforge` is not only for one-off analysis. The same local knowledge store is exposed so other AI tools can retrieve project context on demand.

- `ctxforge serve [--host HOST] [--port N] [--key KEY] [--ollama URL] [--store FILE]`
  Runs one **HTTP server** (defaults to `127.0.0.1:7717`; host and port come from the optional `ctxforge.config.json` in the served project directory). It serves the web UI, the human API (`/api`), the machine **Context API** under `/v1` (`GET /v1/health`, `GET /v1` (describe), `GET /v1/documents`, `GET /v1/documents/{id}`, `GET /v1/tickets`, `POST /v1/search`, `POST /v1/index`) and **MCP over HTTP** at `POST /mcp`. A non-loopback host requires `--key`; clients then send it as `Authorization: Bearer <KEY>` or `X-API-Key: <KEY>`, and the same key guards `/mcp`. It also requires a UI PIN, which is never a flag: read from `CTXFORGE_PIN` in `ctxforge.env` or prompted for, hidden, at startup. `/v1/health` is always open. `GET /v1` returns a machine-readable description of the endpoints and auth so a client can discover how to call the API.
- `ctxforge mcp [--store FILE] [--api URL] [--ollama URL] [--model NAME]`
  Runs an **MCP server** (JSON-RPC 2.0 over stdio), for a client that launches the process itself. It exposes tools `search_context`, `list_documents`, `get_document`, `ticket_index` and `context_api`, and its instructions tell the connected AI **how to call the Context API for more project context**, including the base URL and endpoint list. `--api` sets the base URL it advertises (default `http://127.0.0.1:7717`).

A client that dials HTTP can register `http://127.0.0.1:7717/mcp` instead of launching `ctxforge mcp`; both reach the same store and the same MCP dispatcher. Use `--key` on `serve` and point the MCP `context_api` tool at the same base URL when both are running.

## Investigation Workflow

1. Identify external resources via `ctxforge extract`.
2. Index critical design docs and tickets using `rag upload`, `rag jira`, `rag github`, `rag gitlab` and `rag trello`.
3. Use `rag query` to find non-code behavioral requirements; read `metadata.kind` to place each ticket at the right level of the hierarchy.
4. Integrate findings into the Technology-Neutral Rebuild documents and cite hits by `DocumentID` (see `references/18-context-index-and-wiring.md`).
