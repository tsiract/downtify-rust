# Network, Proxy and Egress

> **Purpose.** What a rebuild must guarantee about how the server talks to the
> network: every outbound HTTP(S) request honours one shared, operator-controlled
> egress policy (with a fail-closed *strict* mode), and the server is honest about
> where transport security comes from (TLS is terminated *in front* of Downtify)
> and what it advertises on the local network (LAN discovery).
>
> **Capability layer:** operator control of egress, a truthful trust boundary for
> forwarded client identity, and deliberate LAN exposure. **Technology record:**
> the concrete environment surface (`DOWNTIFY_PROXY`, `DOWNTIFY_PROXY_STRICT`,
> `DOWNTIFY_PROXY_BYPASS`, `DOWNTIFY_TRUSTED_PROXIES`, `DOWNTIFY_DISCOVERY`), the
> accepted proxy schemes, the validation rules, and the mDNS service record.
>
> Evidence: `downtify/core/proxy.py`, `downtify/auth/core.py`,
> `downtify/core/mdns.py`, `downtify/web/app.py`, `downtify/web/routes/auth.py`.

## Scope

In scope: the outbound proxy policy and its precedence/validation, the client
address and `X-Forwarded-Proto` trust boundary, the assumption that TLS is
terminated externally, and LAN discovery exposure. Out of scope: the cookie the
trust boundary feeds (see `02-transport-headers-and-cors.md`), where proxy/OIDC
secrets live (see `03-secrets-and-configuration.md`), and the deployment packaging
(see `../deployment-architecture.md`).

## Records in this file

| Sub-id | Record | Class |
| --- | --- | --- |
| `SEC-17` | All outbound requests resolve through the shared outbound-proxy config | observed |
| `SEC-17a` | Proxy surface: `DOWNTIFY_PROXY` overrides `*_PROXY`/`NO_PROXY`; only `http`/`https`/`socks5`/`socks5h` hosts are accepted | observed |
| `SEC-17b` | Strict mode fails closed: an invalid/boolean proxy value, a missing proxy, or `NO_PROXY=*` stops the process | observed |
| `SEC-17c` | Local addresses are always bypassed so loopback and the bundled services are reachable | observed |
| `SEC-17d` | A configured SOCKS proxy must have its Python support present or startup fails | observed |
| `SEC-17e` | LAN discovery (mDNS) is on by default and advertises server metadata to the local network; `DOWNTIFY_DISCOVERY=false` turns it off | observed |
| `SEC-17f` | TLS is terminated in front of Downtify; forwarded client identity (`X-Forwarded-For`) and scheme (`X-Forwarded-Proto`) are believed only from `DOWNTIFY_TRUSTED_PROXIES` | observed |

`SEC-17` is preserved unchanged; the `*a`–`*f` sub-ids are new, additive, and
describe the network posture the original one-liner summarised. A rebuild MUST
satisfy each; the sub-ids are for traceability only.

## Body

### One egress policy for all outbound calls (`SEC-17`)

Every outbound HTTP client resolves through a single configuration object built
once at startup, so no integration can quietly reach the internet directly
against the operator's wishes. The policy is written back into the process
environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, and lower-case
forms) so that standard proxy-aware libraries (`requests`, `httpx`, `urllib`)
pick it up without each call site opting in; a requests-format helper is also
exposed for the YouTube Music path, preserving `socks5h` remote-DNS semantics.
Evidence: `downtify/core/proxy.py:113-175,178-191`.

**Rebuild obligation.** All outbound HTTP(S) MUST go through the configured egress
policy; a rebuild MUST NOT add an integration that bypasses it. *Class: observed.*

### Proxy surface and validation (`SEC-17a`)

- `DOWNTIFY_PROXY` — one proxy URL applied to every scheme (`http`, `https`,
  `all`). When set it **overrides** the standard environment proxies. Evidence:
  `downtify/core/proxy.py:68-72`.
- When `DOWNTIFY_PROXY` is unset, the standard `HTTP_PROXY`/`HTTPS_PROXY`/
  `ALL_PROXY` (upper- or lower-case) are read via the platform proxy helper.
  Evidence: `downtify/core/proxy.py:14-17,74-79`.
- A proxy URL MUST use `http`, `https`, `socks5` or `socks5h`, MUST include a
  host, and MUST NOT carry a path, query or fragment; the port (if any) MUST
  parse. Evidence: `downtify/core/proxy.py:37-58`.
- Only the proxy **authority** (hostname) and the number of bypass hosts are
  logged at startup — never the proxy URL, which can embed credentials.
  Evidence: `downtify/core/proxy.py:151-162`.

**Rebuild obligation.** A rebuild MUST accept these variables with the same
precedence and validation, and MUST NOT log a full proxy URL (it may carry user
credentials). *Class: observed.*

### Strict mode fails closed (`SEC-17b`)

`DOWNTIFY_PROXY_STRICT` accepts a boolean (`1/true/yes/on`, `0/false/no/off`); any
other value raises `ProxyConfigurationError`. In strict mode, startup fails when:
there is no proxy at all; the configuration does not cover both `http` and
`https` (or `all`); or `NO_PROXY=*` (blanket bypass) is combined with strict mode.
Evidence: `downtify/core/proxy.py:82-92,104-107,120-126,163-166`.

**Rebuild obligation.** Strict is a fail-closed posture: a configuration that
cannot guarantee all egress is proxied MUST abort startup, never silently fall
through to direct access. *Class: observed.*

### Local bypass and SOCKS support (`SEC-17c`, `SEC-17d`)

When a proxy is configured, the hosts `localhost`, `127.0.0.1` and `::1` are
appended to the bypass list (plus any `NO_PROXY` and `DOWNTIFY_PROXY_BYPASS`
entries), so the bundled/local services stay directly reachable. Evidence:
`downtify/core/proxy.py:18,95-110`. When any configured proxy uses a `socks5`/
`socks5h` scheme, the process checks that the `socksio` and `socks` packages are
importable and fails startup if either is missing (SOCKS support is otherwise
absent from `httpx`). Evidence: `downtify/core/proxy.py:128-140`.

**Rebuild obligation.** Local addresses MUST remain reachable regardless of the
proxy policy; a SOCKS proxy MUST NOT be accepted unless the runtime can actually
dial it. *Class: observed.*

### TLS termination and the transport trust boundary (`SEC-17f`)

The packaged deployment ships **no TLS**: a reverse proxy is assumed external, and
Downtify is meant to sit behind it. Evidence: `../deployment-architecture.md:81-90`,
`downtify/web/app.py:637`. Consequently:

- The client address is the TCP peer by default; `X-Forwarded-For` is believed
  **only** when the TCP peer is inside `DOWNTIFY_TRUSTED_PROXIES` (comma-separated
  IPs/CIDRs), and then only the last hop that is *not* itself a trusted proxy is
  taken. An unset/unparseable value means nobody's header is believed. Evidence:
  `downtify/auth/core.py:374-404`.
- The request scheme is judged HTTPS if the URL scheme is HTTPS, **or** if
  `X-Forwarded-Proto: https` is present **and** the TCP peer is a trusted proxy.
  Evidence: `downtify/web/routes/auth.py:95-104`.

**Rebuild obligation.** A rebuild MUST derive the client address and the HTTPS
flag from the TCP peer unless the peer is an explicitly trusted proxy; believing
forwarding headers from an untrusted peer MUST NOT happen. *Class: observed.*

**Residual risk.** A deployment that terminates TLS in front of Downtify but does
**not** list that proxy in `DOWNTIFY_TRUSTED_PROXIES` will (a) count rate limits
against the proxy's address for every client, and (b) issue a session cookie with
no `Secure` attribute (see `02-transport-headers-and-cors.md`, `SEC-18a`, and
`06-unknowns-and-open-risks.md`).

### LAN discovery exposure (`SEC-17e`)

When discovery is enabled (the default; `DOWNTIFY_DISCOVERY=false` disables it),
the server registers an mDNS/DNS-SD service `_downtify._tcp.local.` whose TXT
record advertises server id, name, version, API version, port, scheme and path —
so the mobile apps can be found without a typed address. Evidence:
`downtify/core/mdns.py:33,38-40,51-64`, `downtify/web/app.py:827-837`. The
announced addresses are the bound host, or (when bound to all interfaces) every
non-loopback IPv4 adapter except container/VM bridges (`docker`, `br-`, `veth`,
`virbr`, `cni`, `flannel`). Evidence: `downtify/core/mdns.py:35,67-86,109-123`.

The announcement carries **no authentication or secret** — it is discovery
metadata — but it is visible to anyone on the local network who can receive
multicast, and multicast only leaves the container when the operator uses host
networking. Evidence: `downtify/core/mdns.py:1-18`.

**Rebuild obligation.** LAN discovery MUST be on by default and MUST be
disableable via `DOWNTIFY_DISCOVERY=false`; the advertisement MUST reveal only the
listed non-secret metadata. *Class: observed.*

## Compatibility & deviations

- The proxy config mutates `os.environ` globally. A rebuild that keeps the same
  "one process, standard proxy env" shape MUST apply the same variables before any
  outbound client is constructed. Evidence: `downtify/core/proxy.py:142-148`.
- `socks5h` is preserved as remote-DNS for the `requests` path but mapped to
  `socks5` for the `httpx`-format environment. A rebuild MUST keep remote-DNS
  resolution for SOCKS proxies so hostnames are not resolved locally. Evidence:
  `downtify/core/proxy.py:61-65,178-191`.
- No reverse proxy or TLS certificate handling is part of the image; TLS is an
  operator concern. See `../deployment-architecture.md` (`Q-20`). Evidence:
  `downtify/web/app.py:637`.
- mDNS is off-safe only by environment variable; there is no UI toggle observed in
  the network path traced here. Evidence: `downtify/core/mdns.py:38-40`.

## Open questions

- **Q-09** — Whether any outbound call path constructs its own client in a way that
  escapes the shared policy (e.g. a library that ignores proxy env) was not traced
  for every integration. Class: unknown. Evidence:
  `downtify/core/proxy.py:113-175`; contrast `../deployment-architecture.md`
  (egress topology).
- **Q-10** — Whether `DOWNTIFY_TRUSTED_PROXIES` accepts hostnames or only
  IPs/CIDRs: parsing uses `ip_network(..., strict=False)` and warns on anything
  else, so only IP/CIDR forms are honoured. Class: observed (limited). Evidence:
  `downtify/auth/core.py:374-387`.
- **Q-11** — Whether the mDNS advertisement can be restricted to specific
  interfaces (only the bound-host / all-non-loopback behaviour was seen). Class:
  unknown. Evidence: `downtify/core/mdns.py:67-86`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/core/proxy.py:14-20` | env names, schemes, local bypass list |
| `downtify/core/proxy.py:37-65` | proxy URL validation, `socks5h` handling |
| `downtify/core/proxy.py:68-110` | `DOWNTIFY_PROXY`/`_STRICT`/`_BYPASS` + standard env |
| `downtify/core/proxy.py:113-175` | configure/validate, strict fail-closed, safe logging |
| `downtify/core/proxy.py:178-191` | requests-format proxy map (YouTube Music) |
| `downtify/auth/core.py:374-404` | trusted-proxy parsing + client address |
| `downtify/web/routes/auth.py:95-104` | HTTPS determination via `X-Forwarded-Proto` |
| `downtify/core/mdns.py:33-64` | service type + TXT record |
| `downtify/core/mdns.py:67-86,109-123` | announced addresses, server name |
| `downtify/web/app.py:827-837` | announcer started when discovery enabled |
| `../deployment-architecture.md:81-90` | no packaged TLS; reverse proxy external |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
