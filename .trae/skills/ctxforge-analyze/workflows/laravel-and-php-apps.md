# Investigate a Laravel or PHP web application

Use this workflow when `ctxforge extract` reports a `laravel` or `php-composer` platform, or when the user says the project is PHP.

## Confirm the shape

Run `ctxforge extract --tag laravel --tag php [DIRECTORY]`. Record the exact result. A `composer.json` alone does not prove Laravel; look for the console entry point and the framework package in `require`. Record the framework version from the manifest as evidence. Do not run `php artisan` to discover routes unless the user approves running project code; if approved, record that the server was started.

## Where the behavior lives

Read these, in this order. Record evidence paths, not framework tutorials.

1. **Entry and routing.** Route definitions and middleware registration. List each externally reachable URL, its method, who may call it and what it returns.
2. **Controllers or handlers.** One path per action: input, validation, authorization check, domain call, output. Do not copy code, only the behavior.
3. **Domain rules.** Models, policies, events, observers and jobs. Extract rules and state transitions. Names of classes are evidence, not rules.
4. **Data.** Migrations, schema and model relationships. Record uniqueness, nullability, defaults, cascade behavior and retention.
5. **Background work.** Queued jobs, scheduled tasks, events and listeners: trigger, retry policy, idempotency and failure outcome.
6. **Views and forms.** Screens, form fields, validation rules, flash messages and redirects that a user observes.
7. **Configuration and services.** Environment variables (names only), mail, storage, queues, caches, external API clients and their failure handling.
8. **Operations.** Scheduler, worker processes, deployment steps, logs and health checks.

## Typical third-party services in PHP projects

Record each as an `EXT-*` capability plus a technology record: mail or SMTP provider, transactional email API, object storage, relational database, cache or queue service, payment provider, identity provider, error tracking, analytics. For each one write the responsibility, the used feature, the failure behavior and the replacement requirement. See `references/13-third-party-services.md`.

## Traps

- Framework "magic": implicit route model binding, global middleware, events and observers hide behavior. Find them, and write the behavior they produce.
- Artisan commands, tinker scripts and cron entries are real entry points. List them.
- A queue driver that is `sync` in configuration changes failure behavior completely. Record the configured driver as evidence, and say it is a configuration value, not a proven runtime state.
- Do not describe Eloquent as a requirement. Describe the data contract.

## Minimum output

`functional-capabilities.md`, `api-contracts.md`, `business-rules.md`, `data-contracts.md`, `authorization-model.md`, `business-workflows.md`, `failure-behavior.md`, and `acceptance-criteria.md`, plus `external-services.md` when services exist. Record every screen and every scheduled or queued job, even when you did not inspect it, with its status.
