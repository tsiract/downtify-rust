# Operational Integrations

> Purpose-first: this file carries the **technology records** (`INT-*`) for the
> out-of-band operational integrations — reporting, self-repair, discovery,
> proxy, and the AI helper. Capability layer: `RES-10` (report long jobs),
> `RES-11` (YouTube self-repair), `RES-12` (LAN discovery), `RES-13` (outbound
> proxy), `RES-14` (AI/Doctor helper), `RES-16` (update check).
> Technology record: notifications (Discord/ntfy/Gotify/webhook), the Discord
> gateway bot, the MCP server, the GitHub update loop, the yt-dlp updater, the
> mDNS announcer, and the environment proxy policy.
> Companion documents: `external-services.md`, `failure-behavior.md`,
> `operational-requirements.md` (OPS-04/13/18), `security-requirements.md`.
> Evidence: `downtify/integrations/`, `downtify/core/`, `downtify/doctor/`,
> `downtify/sources/ytdlp/`.

## Scope

In scope: notification channels (`INT-11`), the read-only Discord bot (`INT-12`),
the MCP/AI helper (`INT-15`), the update check (`INT-16`), the yt-dlp
self-update/health path (`INT-17`), mDNS announcement (`INT-18`) and the outbound
proxy policy (`INT-19`). Out of scope: the background-loop cadences
(`operational-requirements.md`) and the Doctor repair engine itself.

## Body — technology records

### INT-11 — Notifications

**Responsibility carried:** RES-10. **Technology:** `httpx` to Discord, ntfy,
Gotify or a generic webhook. **Off until an admin turns it on.**

**Contract.** Settings live in `notifications.json` beside `settings.json` (not
inside it) so webhook URLs/tokens are **never returned by `GET /api/settings` or
included in backups**; the page only learns whether each is set. Two message
kinds: *tasks* (the long jobs `doctor, upgrade, ratings, wanted, backup,
loudness, low_bitrate, youtube_upgrade, covers`, with phases
`start|progress|finish|fail`; Discord edits one message in place) and *events*
(one-off; the same kind is grouped for `BATCH_SECONDS`).

**Guarantees.** Secrets are never logged — a failed send logs only the channel and
HTTP status. A failed send is not retried forever.

Evidence: `downtify/integrations/notifications.py:1-71`,
`failure-behavior.md` CAP-14, `external-services.md` EXT-21.

### INT-12 — Discord bot (read-only slash commands)

**Responsibility carried:** RES-10 (interactive variant). **Technology:** a
Discord bot over the gateway WebSocket (via the `websockets` package), answering
`/status`, `/progress`, `/queue`… by reading the live job records.

**Contract / guarantees.** **Read-only:** nothing in Discord can start, stop or
change Downtify. Requests no privileged intents. Answers only to the configured
channel (and, when a user-id allow-list is set, only to those users). The bot
token is a secret, sent to Discord only, never logged; a rejected token stops the
bot with a page-visible error.

Evidence: `downtify/integrations/discord_bot.py:1-18`,
`external-services.md` EXT-22.

### INT-15 — AI helper (MCP)

**Responsibility carried:** RES-14. **Technology:** an on-demand **MCP** server
speaking "Streamable HTTP" in its simplest form — one `POST` per JSON-RPC
message, answered with plain JSON (no event stream, no sessions). Implements only
`initialize`, `ping`, `tools/list`, `tools/call`. Protocol revisions answered
(`2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05`).

**Contract / guarantees.** Off until an admin starts it; state is in-memory only
(a restart turns it off); stops itself after `IDLE_STOP = 2h` without a request;
a new key each start, discarded on stop. All changes go through the Doctor's own
repairs, so its checks/backups/"check again first" locks hold. Path
`/api/doctor/ai/mcp`, registered `public` because it checks its own key.

Evidence: `downtify/doctor/ai.py:1-52`, `downtify/web/routes/doctor_ai.py:28`,
`downtify/auth/core.py:1014-1016`, `external-services.md` EXT-23.

### INT-16 — Update check

**Responsibility carried:** RES-16. **Technology:** GitHub Releases API
(`https://api.github.com/repos/henriquesebastiao/downtify/releases/latest`) on an
hourly background loop (`CHECK_INTERVAL_SECONDS=3600`, `REQUEST_TIMEOUT=10`).

**Guarantees.** The HTTP call never blocks a page load; `GET /api/check_update`
only reads the cached result. Version parsing tolerates `2.11.0`, `v2.11.0`,
`Downtify 2.11.0`.

Evidence: `downtify/core/update_check.py:1-49`, `downtify/web/app.py:759-763`,
`operational-requirements.md` OPS-04, `external-services.md` EXT-19.

### INT-17 — yt-dlp self-update & health

**Responsibility carried:** RES-11. **Technology:** `YtdlpUpdater`
(`downtify/sources/ytdlp/update.py`) with a health monitor
(`downtify/sources/ytdlp/health.py`).

**Contract / guarantees.** When YouTube downloads keep failing and a tested fix is
ready, the updater may **restart the server** — but only when Downtify is "quiet":
nothing queued/downloading and no long job running, or after
`YTDLP_DRAIN_SECONDS` of waiting. The queue is saved and carried on after the
restart. An optional "update yt-dlp by itself" setting gates the repair.

Evidence: `downtify/web/app.py:238-291,764-771`,
`operational-requirements.md` OPS-13, `external-services.md` EXT-01.

### INT-18 — LAN discovery (mDNS / DNS-SD)

**Responsibility carried:** RES-12. **Technology:** `python-zeroconf` (+ `ifaddr`)
registering `_downtify._tcp.local.` with a TXT record (server id, name, version,
API version, port, scheme, path `/`) that the Android app reads before
connecting.

**Contract / guarantees.** `DOWNTIFY_DISCOVERY=false` disables it. Multicast only
reaches the LAN when the server is on it — Docker's default bridge keeps it inside
the container network; `network_mode: host` fixes that. Virtual-bridge adapters
(`docker`, `br-`, `veth`, …) are skipped when choosing the announced address.

Evidence: `downtify/core/mdns.py:1-56`, `downtify/web/app.py:827-837`,
`operational-requirements.md` OPS-18, `external-services.md` EXT-24.

### INT-19 — Outbound HTTP proxy policy

**Responsibility carried:** RES-13. **Technology:** environment-based proxy config
(`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`, upper/lower case; or `DOWNTIFY_PROXY`)
with a `strict` flag (`DOWNTIFY_PROXY_STRICT`), local bypasses
(`localhost, 127.0.0.1, ::1`) and configurable bypass hosts
(`DOWNTIFY_PROXY_BYPASS`/`NO_PROXY`).

**Contract / guarantees.** An `OutboundProxyConfig` is resolved once and applied
to all outbound clients. `socks5h` maps to `socks5` for `httpx`; SOCKS support
requires `socksio`/`socks` or configuration fails loudly. YouTube Music uses a
dedicated helper that maps this config to `requests`-style proxies. A verification
step exists (`integrations/check.py`, `POST /api/proxy/test`).

Evidence: `downtify/core/proxy.py:1-34` (and `:113-171`), `downtify/sources/providers.py:43`.

> Identifier note: `INT-19` is the **observed** outbound-proxy record. The
> rebuild's new cache service is registered as `INT-23`, not `INT-19`, to avoid
> renumbering. See `06-persistence-and-cache-responsibility.md`.

## Compatibility & deviations

- No behavioural deviation recorded; these reproduce the previously published
  `integration-contracts.md` INT-11/INT-12/INT-15/INT-16/INT-17/INT-18/INT-19.
- The rebuild MUST keep the AI helper "only through Doctor" and the Discord bot
  read-only guarantees (`target-architecture.md` §5/§7).

## Open questions

- **Q-05-1** — The concrete model/endpoint and data-handling of the AI/Doctor LLM
  provider were not fully traced. Status: **unknown**.
- **Q-05-2** — Whether every `httpx` client honours the proxy config in all code
  paths. Status: **unknown**.
- **Q-05-3** — Loop failure policy (whether a crashed loop is restarted and after
  what delay) was not fully traced. Status: **unknown** (see
  `operational-requirements.md`).

## Evidence index

| Record | Evidence |
| --- | --- |
| INT-11 | `downtify/integrations/notifications.py:1-71` |
| INT-12 | `downtify/integrations/discord_bot.py:1-18` |
| INT-15 | `downtify/doctor/ai.py:1-52`, `web/routes/doctor_ai.py:28`, `auth/core.py:1014-1016` |
| INT-16 | `downtify/core/update_check.py:1-49`, `downtify/web/app.py:759-763` |
| INT-17 | `downtify/web/app.py:238-291,764-771`, `sources/ytdlp/update.py`, `sources/ytdlp/health.py` |
| INT-18 | `downtify/core/mdns.py:1-56`, `downtify/web/app.py:827-837` |
| INT-19 | `downtify/core/proxy.py:1-34,113-171`, `downtify/sources/providers.py:43` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
