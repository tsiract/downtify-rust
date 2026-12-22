# Logging and Observability

> How the running service records what it does, and what it deliberately keeps
> out of the record. Capability layer: one unified log stream plus a small set of
> operator-visible counters and job records, with a redaction guarantee over
> everything emitted. Technology record: the Loguru configuration, the two
> sinks and their rotation budget, the redaction patcher, and the startup-timing
> lines. Parent: `../operational-requirements.md`. Cross-links:
> `../security-requirements.md` (secrets), `../failure-behavior.md` (surfacing
> failures). Evidence: `downtify/core/log.py`, `downtify/core/telemetry.py`,
> `downtify/cli.py:157-217`, `downtify/core/startup_timing.py`.

## Scope

In scope: log levels, the file/stderr sinks and rotation budget, the redactor,
startup timings, and what is intentionally not logged. Out of scope: the loops
that produce the messages (`01-background-loops-and-cadences.md`) and the health
endpoint (`02-health-and-readiness.md`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `OPS-15` | Logging is unified through one sink with redaction | below |
| `OPS-16` | Every log message is redacted before it is emitted | below |
| `OPS-19` | Traffic and connectivity are operator-visible | below |
| `OPS-25` | Startup timings are logged, step by step | below |

`OPS-15`/`16`/`19` are preserved from the pre-expansion file; `OPS-25` is added.

## Body

### OPS-15 — Logging is unified through one sink with redaction

Logging is Loguru for everything; stdlib `logging` (uvicorn, httpx, fastapi) is
intercepted by an `InterceptHandler` and routed into it. Two sinks: a colored
`stderr` sink and a rotating file under the data dir (`logs/downtify.log`).
(observed) Evidence: `downtify/core/log.py:1-126`, `downtify/cli.py:157-165`.

- **File sink format:** `YYYY-MM-DD HH:mm:ss | LEVEL    | name - message`. File
  rotation at `LOG_ROTATE_BYTES = 5_000_000`, `retention=1` (one older file
  kept, ~10 MB max), UTF-8, `enqueue=True`, and **`diagnose=False`** so
  tracebacks omit each frame's local variable values (which can carry
  passwords/keys) in a file shared in bug reports. (observed) Evidence:
  `downtify/core/log.py:41-77`.
- **Level:** default `info`, set by `--log-level` / `DOWNTIFY_LOG_LEVEL`.
  (observed) Evidence: `downtify/core/log.py:89-110`, `downtify/cli.py:78,165,215`,
  `entrypoint.sh:3`.
- **Access logs:** `uvicorn.access` is `WARNING` unless level is `DEBUG`;
  `httpx`/`httpcore` are pinned to `WARNING`. (observed) Evidence:
  `downtify/core/log.py:121-125`.
- **One-off modes:** `auth-reset` and `db-migrate` log to the terminal only, so
  two processes never rotate the same file. (observed) Evidence:
  `downtify/cli.py:150-165`.
- If the log file cannot be written, logging falls back to the terminal only
  with a warning (never fatal). (observed) Evidence: `downtify/core/log.py:78-86`.
- A process start timestamp (`STARTED_AT`) is kept for the diagnostics export.
  (observed) Evidence: `downtify/core/log.py:37-38`.

**Requirement.** A rebuild must keep logging non-fatal and redacted; losing the
file sink must never stop the server.

### OPS-16 — Every log message is redacted before it is emitted

A global Loguru patcher (`_redact`) runs `redact_url_secrets` on every message
before it reaches any sink, and the stdlib intercept handler applies the same
redaction to records it forwards (request lines can carry a signed-URL signature
or a WebSocket ticket). The redactor masks credential query values: `sig`,
`ticket`, `code`, `token`, `password` on any URL, and, for a Subsonic link
(one containing `u=`), its `t`, `s`, `p` and `apiKey` values — each replaced with
`<redacted>`. (observed) Evidence:
`downtify/core/log.py:14,30-34,56-57,99`, `downtify/core/telemetry.py:17-38`.

For structured payloads, a companion helper `redact_sensitive_mapping` walks a
nested object and replaces any key whose case-folded name contains `token`,
`secret`, `password`, `authorization` or `cookie` with `<redacted>`, caps depth
at `28` and long lists at 120 items; `json_log_blob` serialises for logs and
truncates past 16000 chars. (observed) Evidence:
`downtify/core/telemetry.py:9-15,49-90`.

**Requirement.** URL secrets (signatures, tickets, tokens) must never appear
verbatim in logs or in an exported diagnostics bundle.

### OPS-19 — Traffic and connectivity are operator-visible

- The activity log and traffic counters are queryable and back the usage pages.
  (observed) Evidence: `../data-contracts.md` DATA (activity),
  `downtify/auth/traffic.py:1-168`.
- Outbound failures are surfaced per integration: the Settings test buttons
  report success/failure **without echoing exception text** (see also
  `OPS-16` and `../security-requirements.md` SEC-11). (observed) Evidence:
  `../security-requirements.md` SEC-11, `downtify/integrations/check.py`.

### OPS-25 — Startup timings are logged, step by step

Because the page answers only once every pre-`yield` startup step is done, each
named step is timed. A step that takes at least `SLOW_STEP_SECONDS = 1.0` s gets
its own `Start-up: <name> took N.N s` line (a failed step logs
`Start-up: <name> failed after N.N s`); when the server is ready one summary
line names the `SUMMARY_STEPS = 5` slowest steps at or above
`SUMMARY_MIN_SECONDS = 0.05`: `Start-up finished in T s; slowest: …`. (observed)
Evidence: `downtify/core/startup_timing.py:18-77`, `downtify/web/app.py:645-870`.

### What is intentionally not logged

- **Local variable values in tracebacks** — disabled by `diagnose=False` on the
  file sink so a shared bug-report log cannot leak secrets. (observed) Evidence:
  `downtify/core/log.py:69-72`.
- **URL credential query values** — masked on every message (see `OPS-16`).
- **Notification secrets** — a failed send logs only the channel and the HTTP
  status, never the payload or webhook URL/token. (observed) Evidence:
  `../failure-behavior.md` CAP-14, `downtify/integrations/notifications.py:22-28`.
- **Integration exception text** — Settings test results report success/failure
  only. (observed) Evidence: `../security-requirements.md` SEC-11.
- **No metrics endpoint, Prometheus target or distributed tracing** was observed;
  assumed absent. Marked **unknown / assumed absent**.

## Compatibility & deviations

- The default level is `info`; the container entrypoint forwards
  `DOWNTIFY_LOG_LEVEL` (default `info`) to `--log-level`. Uvicorn's own log
  level is set to `None` in the CLI config, because `setup_logging` owns per
  logger levels, including quiet access logs. (observed) Evidence:
  `entrypoint.sh:3-9`, `downtify/cli.py:191-198`.
- The file sink uses `enqueue=True`, so messages are written from a background
  thread; a rebuild replacing Loguru with a synchronous sink may change
  ordering and shutdown-flush behaviour. (inferred) Evidence:
  `downtify/core/log.py:76`.

## Open questions

- **Q-OPS-25:** Whether the diagnostics export includes the raw log file or a
  redacted copy was not traced end to end. The redactor runs at emit time, so a
  read-back of the file should already be redacted. Partially **unknown**.

## Evidence index

- `downtify/core/log.py:1-126` — sink setup, rotation, redaction patcher, intercept handler.
- `downtify/core/telemetry.py:9-95` — `redact_url_secrets`, `redact_sensitive_mapping`, `json_log_blob`.
- `downtify/cli.py:150-217` — one-off modes, `setup_logging` invocation, uvicorn log config.
- `downtify/core/startup_timing.py:18-77` — startup-timing lines.
- `downtify/auth/traffic.py:1-168` — traffic counters, flush.
- `downtify/integrations/notifications.py:22-28` — send-failure logging without secrets.
- `downtify/integrations/check.py` — integration test results.
- `entrypoint.sh:3-9` — log level forwarded to the server.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
