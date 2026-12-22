# Security, delivery and operational reconstruction

## Security posture and requirements

Investigate identity/session establishment, authorization at protected operations, role and tenant isolation, authentication tokens, credential lifecycle, secret references, encryption and key references, validation/encoding, SQL/command injection surfaces, uploads, CSRF/CORS/security headers, rate limits, audit logging and administrative functions where applicable. Trace controls to the operation they protect; a dependency or middleware declaration alone does not establish enforcement. Separate implemented, configured, documented, inferred and unknown controls. A security finding must state component, impact, severity rationale, evidence, confidence and whether verification is needed. Never claim that a heuristic is an exploitable vulnerability. Never print a secret value, certificate private key, token, user record or source excerpt containing one.

Inspect supply-chain controls such as dependency update configuration, SAST, SCA, secret scans, image/IaC scans, SBOMs, signing and provenance. A workflow declaration is configuration, not proof that checks ran or branches are protected. Record permissions and third-party action pinning as observed, and avoid unsubstantiated 'missing control' claims when policy settings or external tools are inaccessible. Recommend review or rotation for credible exposure without revealing the value.

## Build and delivery

Identify build tools, lockfiles, toolchains, commands *as documented/configured*, tests, quality gates, CI systems, triggers, jobs and dependencies, artifact production and registries, release conventions, approvals and deployment jobs. Trace configured flow from source to artifact to environment; record credentials by name/reference only. Distinguish manual steps, unknown settings and unverified runtime. Do not execute build or CI scripts without explicit approval. Never claim a pipeline is active or a release succeeded from configuration alone.

## Infrastructure and runtime requirements

Inspect available container, orchestrator, infrastructure-as-code, PaaS, environment and gateway definitions. Record configured compute, ingress, DNS/TLS, dependencies, data stores, health checks, scaling, secret managers and environment references, along with evidence and unknowns. Identify which application and environment each concerns only where evidence supports it. Desired configuration is not evidence of deployed resources, connectivity, region or actual health. Never assume an environment exists because its name appears in a file.

## Operability and failure

Investigate logs, metrics, traces, alerts, health/readiness, on-call guidance, recovery, migrations, backups/restores, rollback, capacity and reliability requirements. Separate documented objectives from observed settings; never invent SLAs, RPO/RTO, retention, latency, retry behavior or failover guarantees. Identify missing supporting runbooks or access as gaps, not proof that the organization has none. Record partial failure, retries, compensation and recovery for each integration and workflow where supported. Translate verified behavioral and operational requirements into language-independent acceptance and deployment constraints, separate from target design recommendations.
