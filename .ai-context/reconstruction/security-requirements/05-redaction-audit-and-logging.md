# Redaction, Audit and Logging

> **Purpose.** What a rebuild must guarantee about what it writes down: every log
> line is passed through a global redactor before it reaches the terminal or the
> log file, structured dumps are redacted by sensitive field name, and a
> separate activity trail records *who did what* without ever containing a secret.
> A credentials leak must not be possible through the log or the audit trail, in
> normal operation or in a bug report.
>
> **Capability layer:** non-leaking observability and an attributable activity
> trail. **Technology record:** the loguru global patcher, the stdlib-logging
> interception, the URL/parameter and mapping redactors, the file-sink options,
> and the activity schema.
>
> Evidence: `downtify/core/log.py`, `downtify/core/telemetry.py`,
> `downtify/services/activity.py`, `downtify/auth/activity.py`,
> `downtify/integrations/notifications.py`, `downtify/integrations/check.py`.

## Scope

In scope: the log redaction pipeline (message patcher + stdlib interception +
URL/mapping redactors), log-file options, the activity/audit trail, and what is
deliberately **not** logged. Out of scope: where secrets are *stored* (see
`03-secrets-and-configuration.md`) and the diagnostic-export scrubbing (recorded
there as `SEC-11e`).

## Records in this file

| Sub-id | Record | Class |
| --- | --- | --- |
| `SEC-12` | Sensitive values are redacted in telemetry/logs | observed |
| `SEC-12a` | Every log message, ours or a library's, passes through one global redactor before terminal/file | observed |
| `SEC-12b` | Standard-library logging (uvicorn, httpx, …) is intercepted and redacted too | observed |
| `SEC-12c` | Credential query values in a URL are masked (`sig`, `ticket`, `code`, `token`, `password`, and Subsonic `u`/`t`/`s`/`p`/`apiKey`) | observed |
| `SEC-12d` | Structured dumps are redacted by field name; known noise keys are dropped; depth/size are bounded | observed |
| `SEC-12e` | The log file is written **without** frame-local variable values (`diagnose=False`), rotated at 5 MB, one backup kept | observed |
| `SEC-12f` | An activity trail records the actor, the action, the client and the address; recording never fails the request | observed |
| `SEC-12g` | Failure paths log the channel/HTTP status or the exception **type** only — never a token-bearing URL or message | observed |

`SEC-12` is preserved unchanged; the sub-ids are new and additive. A rebuild MUST
satisfy each; the sub-ids are for traceability only.

## Body

### One global redactor for every log line (`SEC-12`, `SEC-12a`, `SEC-12b`)

Logging is centralised on loguru, and a single patcher (`_redact`) rewrites every
record's `message` through `redact_url_secrets` **before** it is formatted — so
both the terminal sink and the file sink see masked text. Evidence:
`downtify/core/log.py:56-57,96-111`. Standard-library loggers are *not* left to
print raw: an `InterceptHandler` forwards `logging` records into loguru (applying
the same URL redaction, because uvicorn access lines can carry a signed URL's
signature or a WebSocket ticket), and `uvicorn`/`uvicorn.error`/`uvicorn.access`/
`fastapi` are pinned to that handler; `httpx`/`httpcore` are lowered to `WARNING`.
Evidence: `downtify/core/log.py:17-34,112-125`.

**Rebuild obligation.** No log message MUST reach a sink without passing through
the shared redactor; stdlib/third-party logging MUST be captured by it rather than
printed raw. *Class: observed.*

### What the redactors remove (`SEC-12c`, `SEC-12d`)

- **URL query values** that carry a credential are replaced with `<redacted>`:
  `sig`, `ticket`, `code`, `token`, `password`; and for a Subsonic link (one that
  has a `u=`), `t`, `s`, `p`, `apiKey`. Evidence:
  `downtify/core/telemetry.py:17-38`.
- **Structured mappings**: any key whose lower-cased name contains `token`,
  `secret`, `password`, `authorization` or `cookie` becomes `<redacted>`;
  Spotify sentry/correlation keys are dropped; recursion is depth-capped (28) and
  long lists truncated (first 120 + a count). Evidence:
  `downtify/core/telemetry.py:9-15,42-75`.
- `json_log_blob` serialises an already-redacted object and truncates very large
  blobs (16 000 chars) so a log line stays bounded. Evidence:
  `downtify/core/telemetry.py:78-90`.

**Rebuild obligation.** A rebuild MUST mask credential query parameters and
redact by sensitive field name, and MUST bound log/structured-dump size. *Class:
observed.*

### The log file (`SEC-12e`)

When a data directory is known, a file sink writes `<data>/logs/downtify.log`. It
is added with `diagnose=False` — tracebacks are recorded **without** each frame's
variable values, precisely because those can hold passwords/keys and the file is
shared in bug reports — with UTF-8, 5 000 000-byte rotation, one retained backup,
and `enqueue=True`. Evidence: `downtify/core/log.py:37-86`. A sink that cannot be
created only warns and falls back to terminal-only logging. Evidence:
`downtify/core/log.py:78-86`.

**Rebuild obligation.** The on-disk log MUST NOT contain frame-local values in
tracebacks, and MUST be bounded by rotation/retention. *Class: observed.*

### The activity / audit trail (`SEC-12f`)

A separate activity store records each user action with `kind`, `user_id`,
`username`, a one-line `summary`, a `detail` object, the `client` label, and the
`ip`. Entries are clipped (`kind` 32, `summary` 300, `detail_json` 4 000 chars).
Evidence: `downtify/auth/activity.py:143-183`. `log_activity` runs the recording in
a worker thread and **swallows any error** (logging a warning), so the trail must
never fail the request it describes. Evidence: `downtify/services/activity.py:88-114`.

The `client` label is resolved in order: a paired app's stored device name; the
name a web user gave the player; the network's host name for the address; or a
description of the User-Agent (e.g. "Firefox on Linux"). The `ip` comes from the
trusted-proxy-aware client address (`client_ip`). Evidence:
`downtify/services/activity.py:27-74`, `downtify/auth/activity.py:81`,
`downtify/auth/core.py:390-404`.

**Rebuild obligation.** A rebuild MUST keep an attributable activity trail and MUST
MUST NOT let a trail-write failure break the request. *Class: observed.*

### What is deliberately NOT logged (`SEC-12g`)

- **Integration checks** return a structured `{id, status, code, detail}` whose
  `detail` is a short fact (a path, a state name, an HTTP status); nothing from an
  exception message is passed on (it can embed a token-bearing URL), and a failed
  check logs only `type(exc).__name__`. Evidence:
  `downtify/integrations/check.py:1-14`; see `03-secrets-and-configuration.md`
  (`SEC-11d`).
- **Notification sends** log only the channel and the HTTP status on failure —
  never the webhook/token. Evidence: `downtify/integrations/notifications.py:1-7,27-29`.
- **Settings changes** are recorded as names only (no secret values) in the
  activity entry. Evidence: `downtify/web/routes/settings.py:552-563`.

**Rebuild obligation.** A rebuild MUST NOT log tokens, cookies or keys verbatim,
and MUST NOT echo external exception text where it can carry a URL with a
credential. *Class: observed.*

## Compatibility & deviations

- Redaction is applied by a **global loguru patcher**, not by discipline at each
  call site; a rebuild MUST keep the redaction centralised so a new call site
  inherits it. Evidence: `downtify/core/log.py:96-99`.
- The activity trail is separate from the log file and is intentionally
  actor-attributable (usernames/addresses kept). This is a deliberate record, not
  a leak; secrets are the only thing excluded. Evidence:
  `downtify/auth/activity.py:143-183`, `downtify/services/activity.py:88-114`.

## Open questions

- **Q-12** — Whether a third-party library that writes directly to a file
  descriptor (bypassing `logging`/loguru) would escape redaction was not traced;
  only the `logging`-based path is intercepted. Class: unknown. Evidence:
  `downtify/core/log.py:17-34,112-125`.
- **Q-13** — Whether any activity `detail` object has ever been observed to carry
  a secret value: the settings path is names-only, but not every `log_activity`
  caller was traced. Class: unknown. Evidence:
  `downtify/web/routes/settings.py:552-563`, `downtify/services/activity.py:88-114`.
- **Q-14** — The exact `redact_url_secrets` coverage for schema-less or
  percent-encoded credential parameters (only the literal `?`/`&name=` form was
  seen). Class: inferred. Evidence: `downtify/core/telemetry.py:19-38`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/core/log.py:17-34` | `InterceptHandler` (redacts stdlib records) |
| `downtify/core/log.py:37-57` | log path/rotation, `_redact` patcher |
| `downtify/core/log.py:60-86` | file sink options (`diagnose=False`, rotate, retention) |
| `downtify/core/log.py:96-125` | global patcher + uvicorn/httpx logger wiring |
| `downtify/core/telemetry.py:9-38` | sensitive substrings + URL/Subsonic masking |
| `downtify/core/telemetry.py:42-90` | mapping redaction + bounded JSON blob |
| `downtify/services/activity.py:27-114` | client label, ip, never-fail recording |
| `downtify/auth/activity.py:81,143-183` | UA description, activity schema, clipping |
| `downtify/integrations/notifications.py:1-7,27-29` | secrets never logged (channel + status) |
| `downtify/integrations/check.py:1-14` | failure logs exception type only |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
