# Interfaces, topology and integrations

## Map interfaces before claiming a topology

Search source, API definitions, documentation, configuration, tests, deployment and startup artifacts for HTTP endpoints, GraphQL, WebSocket, gRPC/RPC, TCP/UDP, CLI entry points, webhooks, queue producers/consumers, event topics and schedules. Track whether each interface is implemented, documented, configured external, inferred, dynamically registered or unresolved. A route in a spec is documented; a route registration in source is observed configuration; neither proves reachability in production. For each discovered connection record source, destination, direction, evidence, transport, interface, relevant configuration reference and unresolved details. Distinguish direct calls from indirect queue/event flows and shared storage.

## Contract inventory

For an HTTP operation capture method, path, actor, authorization, relevant middleware, inputs, validation, request and response semantics, status/error behavior, pagination, ordering, idempotency and versioning only when supported. Trace handler-to-domain/data relationships and related tests when evidence permits. For event/queue interfaces capture schema and compatibility, publisher, subscriber, routing/topic, delivery semantics, ordering, acknowledgement, retry, dead-letter and deduplication. For RPC capture service/method/contract; for scheduled jobs capture trigger and time semantics; for CLI capture command, arguments, outputs and exit behavior. Unknowns must remain unknown. Do not invent endpoint paths, defaults, schemas, ports, error codes or authorization requirements.

When describing an interface independently, specify contract terms with neutral domain names and synthetic examples only if those examples are clearly invented illustrations and contain no confidential information. Preserve externally relevant wire names and status codes when authorized; source identifiers are not automatically contract fields. Related code locations belong in a separate restricted evidence annex when the handoff must not reveal source.

## External dependencies

Describe every external dependency twice. First as a responsibility named by the job it does, with its contract, guarantees, limits and failure behavior. Second as a technology record of the concrete provider, its relied-on features, configuration location and lifecycle. Use `11-capability-abstraction.md` and `13-third-party-services.md`. The capability layer must stay correct if the provider is replaced.

Identify providers only from concrete SDK imports, manifests, configuration, network clients, deployment, docs or developer clarification; classify the evidence. For each integration record provider/service, purpose, consuming application, interface and protocol, auth mechanism or secret *reference names*, payload categories, environment, timeouts, errors, retries, rate limits, idempotency, relevant contract and unknowns. Differentiate SDK present, configured, invoked and actually active. Record the provider's name once as evidence, then describe behavior in neutral terms: "processing starts on upload", not "the upload triggers a function". A configured SDK never proves account ownership, connectivity, production use or data transfer. Do not choose a replacement vendor or assume external APIs have equivalent semantics.

Maintain a graph-like relationship table with stable node and edge IDs and evidence for each edge. Generate diagrams only from that table; label inferred relationships and unresolved endpoints, and omit facts unsupported by evidence. Review separate system, application, API/event, data, integration and deployment views as appropriate rather than one speculative diagram.
