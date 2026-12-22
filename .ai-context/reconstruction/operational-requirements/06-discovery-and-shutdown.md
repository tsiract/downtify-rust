# Discovery and Shutdown

> What the running service announces about itself on the network, and how it
> stops. Capability layer: optional zero-config LAN discovery so a companion app
> finds the server without an address, and an ordered, bounded shutdown that
> closes live connections before releasing the process. Technology record: the
> mDNS/DNS-SD announcer and the lifespan exit sequence. Parent:
> `../operational-requirements.md`. Cross-links: `../deployment-architecture.md`
> (networking, startup sequence), `../integration-contracts.md` (INT-18),
> `02-health-and-readiness.md` (port/restart). Evidence: `downtify/core/mdns.py`,
> `downtify/web/app.py:827-881`, `downtify/services/state.py:502-557`,
> `downtify/cli.py:186-254`.

## Scope

In scope: the mDNS announcement (when it starts, what it publishes, how it is
disabled), and the graceful-shutdown ordering and its bounds. Out of scope: the
loops that shutdown cancels (`01-background-loops-and-cadences.md`) and the
in-process restart that may follow (`05-update-and-self-repair.md`,
`02-health-and-readiness.md`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `OPS-18` | The service is discoverable on the LAN | below |
| `OPS-32` | The mDNS service record and interface selection | below |
| `OPS-33` | The announcement follows a rename | below |
| `OPS-17` | Shutdown is graceful and ordered | below |
| `OPS-31` | Shutdown is bounded, idempotent, and releases the process | below |

`OPS-17`/`18` are preserved from the pre-expansion file; `OPS-31`…`33` are added.

## Body

### OPS-18 — The service is discoverable on the LAN

When discovery is enabled and a server identity exists, an mDNS announcer is
started at the end of startup and advertises `_downtify._tcp.local.` with
version, host and port so a companion app finds it without an address. Discovery
is on unless `DOWNTIFY_DISCOVERY` is `0`/`false`/`no`/`off`. The announcer is
started only after a successful `start()`; a failure is logged and the server
keeps running. (observed) Evidence: `downtify/core/mdns.py:38-56,89-144`,
`downtify/web/app.py:827-837`, `../integration-contracts.md` INT-18.

### OPS-32 — The mDNS service record and interface selection

The service is registered as `<instance>._downtify._tcp.local.` with server host
`downtify-<id8>.local.` and a TXT record: `id`, `name`, `version`, `api`
(API version), `port`, `scheme`, `path`. The instance label strips dots and is
truncated to 63 bytes. Addresses are the bound host, or — bound to
`0.0.0.0`/`::` — every non-loopback IPv4 address, skipping container/VM bridges
(`docker`, `br-`, `veth`, `virbr`, `cni`, `flannel`) and `127.*` / `169.254.*`.
Uses `python-zeroconf` plus `ifaddr`. (observed) Evidence:
`downtify/core/mdns.py:33-35,43-86,109-123`.

**Requirement.** Multicast only reaches the LAN when the server is on it; in
Docker's default bridge network the announcement stays inside the container
network, and `network_mode: host` is required to reach phones. A discovery
failure must never stop the server. (observed / documented) Evidence:
`downtify/core/mdns.py:13-17,125-144`, `../integration-contracts.md` INT-18.

### OPS-33 — The announcement follows a rename

After the server is renamed, the announcer re-registers: it unregisters the old
service, rebuilds the record and registers again; a failure is logged and the
previous registration is left as it was. (observed) Evidence:
`downtify/core/mdns.py:146-160`.

### OPS-17 — Shutdown is graceful and ordered

On lifespan exit the app: clears the maintenance coordinator singleton; clears
the maintenance gate's loop; stops the mDNS announcer (`state.discovery`); runs
`shutdown_resources()` (which closes WebSockets and cancels background tasks);
then shuts down the database runtime (closing every PostgreSQL pool). (observed)
Evidence: `downtify/web/app.py:872-881`, `downtify/services/state.py:502-557`,
`downtify/core/db/runtime.py:56-63`.

`shutdown_resources()` order: log the start; close the loudness analyzer (off the
event loop); `connections.close_all()` to close every tracked WebSocket with code
`1012` ("service restart"); cancel the tracked background tasks and wait up to
`_SHUTDOWN_TASK_TIMEOUT_SECONDS = 1.0` s for them; pause the library upgrade
runner; stop the catalog worker; flush the traffic counters off the event loop.
(observed) Evidence: `downtify/services/state.py:463,502-557`.

### OPS-31 — Shutdown is bounded, idempotent, and releases the process

- **Bounded:** background tasks are given 1.0 s to finish cancelling; tasks still
  running are logged (`Shutdown: N background task(s) still running, continuing`)
  and shutdown proceeds. The default executor is shut down with the same 1.0 s
  bound. (observed) Evidence: `downtify/services/state.py:517-554`.
- **Idempotent:** `shutdown_resources()` guards with a one-shot flag, so lifespan
  and the CLI's `finally` may both call it. (observed) Evidence:
  `downtify/services/state.py:419,507-510`.
- **Releases the process:** after shutdown the CLI calls `release_thread_pools()`
  (`DOWNLOAD_EXECUTOR.shutdown(wait=False, cancel_futures=True)` plus disabling
  CPython's ThreadPoolExecutor atexit joins, so an in-flight yt-dlp/ffmpeg worker
  cannot keep the interpreter alive), shuts down the DB runtime, and then either
  `os.execv`s itself (when a restart was requested and exit code is `0`) or
  `os._exit`s with the exit code. uvicorn is configured with
  `timeout_graceful_shutdown=1` and `workers=1`. (observed) Evidence:
  `downtify/services/state.py:463-500`, `downtify/cli.py:186-199,235-254`.

**Requirement.** A rebuild must give live connections a bounded time to close,
must not hang on in-flight media workers, and must be safe to run the shutdown
routine more than once.

## Compatibility & deviations

- Two shutdown routines exist (lifespan exit and the CLI `finally`); they rely on
  the idempotency guard so the second is a no-op. (observed) Evidence:
  `downtify/services/state.py:419,507-510`, `downtify/cli.py:235-245`.
- WebSockets are closed with `1012` on shutdown but `4401` when a user/device is
  signed out; a rebuild must keep the restart code distinct so clients reconnect
  rather than treat it as an auth failure. (observed) Evidence:
  `downtify/services/state.py:284-300,205-233`.

## Open questions

- **Q-OPS-30:** Whether the covered interfaces (`_VIRTUAL_PREFIXES`) are complete
  for every container runtime was not verified. Marked **unknown**. Evidence:
  `downtify/core/mdns.py:35,77`.
- **Q-OPS-31:** Whether a re-announce also fires on a port change (vs only a
  rename) was not traced; the announcer captures the port at construction.
  Marked **unknown**. Evidence: `downtify/core/mdns.py:92-123,146-160`.

## Evidence index

- `downtify/core/mdns.py:1-172` — announcer, TXT record, addresses, enable switch.
- `downtify/web/app.py:827-881` — announcer start; lifespan shutdown order.
- `downtify/services/state.py:284-300,419,463-557` — WebSocket close, idempotency, shutdown routine.
- `downtify/core/db/runtime.py:56-63` — `shutdown()` closes PostgreSQL pools.
- `downtify/cli.py:186-199,235-254` — uvicorn config; restart/exit.
- `../integration-contracts.md` INT-18 — discovery responsibility.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
