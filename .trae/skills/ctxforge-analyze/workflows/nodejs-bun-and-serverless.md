# Investigate a Node.js, Bun or serverless backend

Use this workflow when `ctxforge extract` reports `javascript-package`, `nodejs-backend`, `bun-project`, `aws-lambda`, `aws-cdk`, `aws-sam`, `serverless-framework` or a `serverless`/`deployment` kind, or when the user says the backend is Node.js, Bun, AWS Lambda or another function platform.

## Confirm the shape

Run `ctxforge extract --tag node --tag lambda --tag bun [DIRECTORY]` and record the exact result. Read the manifest before you trust the label:

1. Which package manager and runtime. `packageManager` in `package.json`, `bun.lock`/`bun.lockb`, `pnpm-workspace.yaml`, `yarn.lock`, `package-lock.json`, `engines`.
2. Which framework. HTTP router, full-stack framework, function handler, queue consumer, CLI.
3. Where it runs. Long-lived process, container, function runtime, edge runtime. A handler export is the strongest signal for a function; a `listen` call and a start script for a process.
4. Whether it is one package or many. A monorepo has several deployable units; record each unit separately.

A `package.json` alone proves only that JavaScript or TypeScript is present. It does not prove a server, a deploy target or a runtime.

## Where the behavior lives

1. **Entry points.** Server bootstrap, handler export, scheduled handler, queue consumer, CLI entry. For each: what starts it, which event it accepts, what it returns.
2. **Routes or events.** Every externally reachable URL or event type, its method or shape, who may call it, its input, output and error format.
3. **Middleware and cross-cutting layers.** Authentication, authorization, rate limits, body parsing, error mapping, correlation IDs, CORS. These change behavior for every route.
4. **Domain rules.** Services, use cases, validators, state transitions. Record the rule, not the file that holds it.
5. **Data.** Database access, schema or migrations, transaction boundaries, consistency, retention. Name the database as evidence and the data contract as the requirement.
6. **Background work.** Queues, workers, cron, event rules, retries, dead letters, idempotency keys.
7. **Configuration.** Environment variable names and what each one changes. Never record values. State which settings are per environment.
8. **Build and bundle.** Transpiler, bundler, target runtime version, native modules, bundle size and cold-start relevant setup.

## Serverless specifics

For a function platform, record behavior that a long-lived server hides:

- **Trigger and invocation shape.** Event source, payload format, batch size, ordering, partial-batch failure, whether a response is returned or sent to a queue.
- **Timeout and memory.** Configured limits, what the function does near the limit, what the caller sees on timeout.
- **Retries.** Retry count, backoff, whether a retry can run twice, and what makes the handler safe to repeat.
- **Statelessness.** What the function assumes survives between calls. Anything cached in memory must be treated as possibly absent.
- **Concurrency.** Reserved or provisioned concurrency, throttling behavior, per-tenant limits.
- **Cold start.** What is loaded at start, what is loaded lazily, and what the user sees during a cold start.
- **Permissions.** Execution role scope, which resource the role can reach, and the evidence for it.
- **Edge cases.** Functions that run at the edge have different runtime limits, storage and network access. Record them as a separate shape.

## Typical third-party services in Node, Bun and serverless projects

Write each as an `EXT-*` record plus a technology record, using `references/13-third-party-services.md`: managed database, object storage, queue or event bus, identity provider, email, payments, cache, search, AI or model API, observability and error tracking, feature flags, secret store.

For a cloud function platform, the platform itself is a service record. Record the compute, storage, queue and identity responsibilities separately, because a rebuild may move one and keep the others.

## Traps

- A dependency that is declared but never imported is intent, not behavior. Check the import sites before you write a capability.
- Lockfiles and manifests can disagree. Record both and mark the difference.
- TypeScript types are not runtime validation. Find the code that actually rejects bad input, or record that there is none.
- A script in `package.json` can start a server, run a migration or delete data. Read what the scripts are allowed to do before you run any of them, and never run them without user approval.
- A framework convention such as file-based routing or an injected client hides behavior. Follow one request path to the real handler.
- Serverless logging replaces the call stack for an operator. Record what a request writes to logs, because that is the only failure evidence in production.

## Minimum output

`product-overview.md`, `functional-capabilities.md`, `api-contracts.md`, `business-rules.md`, `data-contracts.md`, `authorization-model.md`, `business-workflows.md`, `integration-contracts.md`, `deployment-architecture.md`, `operational-requirements.md`, `failure-behavior.md`, `acceptance-criteria.md`, plus `external-services.md` when services exist. List every handler, route, event and scheduled job with its status, even if you did not inspect it.
