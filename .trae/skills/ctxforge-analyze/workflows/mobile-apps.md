# Investigate a mobile application

Use this workflow when `ctxforge extract` reports `ios`, `android`, `flutter`, `apple-bundle` or another `mobile-app` kind, or when the user says the project is an iOS or Android app.

## Confirm the shape

Run `ctxforge extract --tag mobile-app [DIRECTORY]`. Record which markers were found: Xcode project or workspace, `Info.plist`, `AndroidManifest.xml`, Flutter manifest, Swift package. A bundle property list alone does not prove iOS. Record the declared target platforms and minimum OS versions from the manifests.

Record the native or cross-platform technology once, as evidence. The rebuild team may choose another. The requirement is the behavior on the device, not the framework.

## Where the behavior lives

1. **Launch and lifecycle.** App entry, startup sequence, cold and warm start, restore of saved state, background entry and exit.
2. **Navigation map.** Every screen, how a user reaches it, what it shows, what it requires, and what happens when it is unreachable.
3. **Permissions and platform capabilities.** Camera, location, contacts, notifications, biometrics, files, network state. For each: when it is requested, what happens on denial, and what the app does without it.
4. **Data on the device.** Local database, files, key-value storage, caches. Record what is stored, why, when it is deleted, and what is encrypted.
5. **Sync and network.** Every remote call, offline behavior, retry, conflict resolution, token refresh and logout.
6. **Identity.** Sign-in options, session lifetime, account switching and sign-out cleanup.
7. **Notifications and deep links.** Push, local notifications, links that open a specific screen, and their failure behavior.
8. **Release and operations.** Signing, provisioning, store configuration, feature flags, crash reporting, analytics and remote configuration.

## Typical third-party services in mobile projects

Record as `EXT-*` plus technology record: identity or social sign-in, push notification service, crash reporting, analytics, remote configuration, payments or in-app purchase, maps, storage and sync, ad networks, email or SMS. For in-app purchase, record the store rules: entitlement, restore, refund and expiry. For each service, write the responsibility and the replacement requirement.

## Traps

- Platform behavior is part of the specification: back navigation, permission dialogs, background limits, and OS version differences.
- Do not treat a framework's state container as the requirement. Describe what the user sees.
- Store rules and policy checks are external contracts. Record them as constraints, not as your own design.
- Simulator-only paths (test data, fake tokens) are common. Mark them as development configuration, not production behavior.

## Minimum output

`product-overview.md`, `functional-capabilities.md`, `business-workflows.md`, `data-contracts.md`, `integration-contracts.md`, `authorization-model.md`, `failure-behavior.md`, `acceptance-criteria.md`, and `external-services.md`. Add `non-functional-requirements.md` only where the platform or store imposes a measurable limit.
