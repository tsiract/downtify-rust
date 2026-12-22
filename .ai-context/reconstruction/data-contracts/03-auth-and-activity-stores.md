# Auth and Activity Stores

> **Purpose.** Specify the `DATA-03` auth store (accounts, sessions, paired devices,
> federated identities, Subsonic app passwords) and the `DATA-04` activity store (an
> audit log with a retention window, plus the per-user traffic counters used for quota
> accounting). Two halves per store: the **capability layer** (what the identity and
> audit data must guarantee — **secrets stored only as hashes**, bounded retention) and
> the **technology record** (a SQLite file per store, or the same tables in the single
> PostgreSQL schema, with evidence).

## Scope

- In scope: the **auth group** (`downtify_auth.db`) and the **activity group**
  (`downtify_activity.db`), plus the one counter table that physically lives in the
  library group (`traffic_counters`; see `01-library-store.md` `DATA-01-12`). See
  `00-persistence-abstraction-and-backend-choice.md` §Groups.
- Out of scope: the library and monitor stores, settings. The cross-store invariants
  (hash-only secrets, UTC timestamps, retention) are consolidated in
  `05-cross-store-invariants-and-migration.md`.
- Classification: **observed** unless labelled otherwise.

## Body

### DATA-03 — Auth store (the responsibility)

**Capability layer.** The auth store MUST hold:

- **users** with a role, a per-user preferences blob, and a **password hash** (never a
  password);
- **browser sessions** identified by a **hash** of the session token;
- **paired devices** identified by a **hash** of the device secret;
- **federated (OIDC) identities** mapping an issuer+subject to a user;
- **Subsonic app passwords** — a random per-app secret, one per device;
- miscellaneous **auth configuration** flags.

**Technology record.** One SQLite file `downtify_auth.db` (group `auth`), or the same
tables in the single PostgreSQL schema (module
`downtify/core/db/migrations/schema/auth.py`). Evidence:
`downtify/core/db/config.py:22-29`, `downtify/core/db/migrations/schema/auth.py`,
`downtify/auth/core.py:526-569`, `downtify/auth/users.py:222-252`.

### Table register (Auth)

| Sub-id | Area | Table | Evidence |
| --- | --- | --- | --- |
| `DATA-03-1` | Users & config | `users`, `auth_config` | `schema/auth.py:10-32`, `auth/users.py:225-243` |
| `DATA-03-2` | Sessions | `auth_sessions` | `schema/auth.py:55-64`, `auth/core.py:544-553` |
| `DATA-03-3` | Paired devices | `auth_devices` | `schema/auth.py:42-53`, `auth/core.py:531-542` |
| `DATA-03-4` | Federated identities | `auth_oidc_identities` | `schema/auth.py:33-40`, `auth/users.py:244-251` |
| `DATA-03-5` | Subsonic app passwords | `subsonic_passwords` | `schema/auth.py:66-74`, `auth/core.py:557-568` |

### DATA-03-1 — Users and auth config

- `users` (identity `id`): `username` (unique case-insensitive index), `password_hash`,
  `role` (default `user`), `default_password` flag, `prefs_json`, `created_at`,
  `last_login_at`, `last_login_ip`. Evidence: `schema/auth.py:10-25`,
  `downtify/auth/users.py:225-236`.
- `auth_config` is a `key`/`value` store. Observed keys: a legacy `password_hash`
  (the single sign-in password, migrated into `users`), `require_sign_in`, and
  `accounts_notice`. Evidence: `downtify/auth/users.py:238-243,287,315-343`.

**Password hashing (load-bearing).** `password_hash` is a `scrypt` hash encoded as
`scrypt$N$r$p$<salt>$<hash>` with `N=2¹⁵, r=8, p=1` (the OWASP minimum). Unknown
usernames are checked against a dummy hash so a wrong username takes as long as a wrong
password. A rebuild MUST keep scrypt at the same parameters, or every existing stored
hash becomes unverifiable. Evidence: `downtify/auth/users.py:49,87-116`,
`../target-architecture.md:68` (`SEC-01`).

### DATA-03-2 — Sessions

`auth_sessions` keys on `id_hash` — a **SHA-256 of the session token**, never the token
itself — with `created_at`, `expires_at`, `touched_at`, `ip`, `user_agent`, `user_id`.
A sliding expiry is applied on access. Evidence: `schema/auth.py:55-64`,
`downtify/auth/core.py:585-600`, `../authorization-model.md:97` (`SEC-AUTH` ids hashed,
compared constant-time).

### DATA-03-3 — Paired devices

`auth_devices` keys on `id` with `name`, `platform`, `token_hash` (**SHA-256 of the
device secret**), timestamps and `revoked_at`, `user_id`. The device token is
`dtfy_<device id>_<secret>` and only the secret's hash is stored; comparison is
constant-time. A Subsonic app password is also a paired device (platform `Subsonic`).
Evidence: `schema/auth.py:42-53`, `downtify/auth/core.py:531-542,713-722`,
`downtify/subsonic/credentials.py:9-14,142-164`, `../authorization-model.md:102-108`.

### DATA-03-4 — Federated identities

`auth_oidc_identities` keys on `(issuer, subject)` with a `UNIQUE (user_id)`, mapping
an OIDC identity to exactly one user. Evidence: `schema/auth.py:33-40`,
`downtify/auth/users.py:244-251`.

### DATA-03-5 — Subsonic app passwords

`subsonic_passwords` keys on `device_id` (one per Subsonic device) with `user_id`,
`secret_hash` (unique), `secret_box`, `created_at`. Evidence:
`schema/auth.py:66-74`, `downtify/auth/core.py:557-568`.

**Nuanced secret storage (load-bearing).** Unlike sessions and device tokens, the
Subsonic app password is stored **two ways**: `secret_hash` is a SHA-256 of the
password (answers the plain-`p` and `apiKey` paths), and `secret_box` is a **reversible
sealed copy** (an HMAC-SHA256 keystream plus a tag) that the server must be able to
open to answer the Subsonic `t = md5(password + salt)` challenge. The sealing key lives
in a **separate file** `<data>/.subsonic_secret` (outside the database, mode 0600), so
the database alone does not reveal the password. Evidence:
`downtify/subsonic/credentials.py:16-20,70-134,142-164`.

Rebuild obligation: a rebuild MUST keep both the hash and the sealed copy (the md5
challenge needs the plaintext), and MUST keep the sealing key **outside** the database.
Evidence: `downtify/subsonic/credentials.py:70-91,104-134`.

### DATA-04 — Activity store (the responsibility)

**Capability layer.** The activity store MUST hold:

- an **audit log** of notable per-user events (who, what, when, from where), with a
  **bounded retention window** (privileged audit data, not permanent);
- the **per-user traffic counters** used for quota accounting.

**Technology record.** `activity` lives in `downtify_activity.db` (group `activity`);
`traffic_counters` lives in `downtify_library.db` (group `library`). Both are grouped in
the PostgreSQL module `downtify/core/db/migrations/schema/activity.py`. Evidence:
`downtify/core/db/migrations/schema/activity.py:1-8,12-38`,
`downtify/auth/activity.py`, `downtify/auth/traffic.py`.

### Table register (Activity)

| Sub-id | Area | Table | Group | Evidence |
| --- | --- | --- | --- | --- |
| `DATA-04-1` | Audit log | `activity` | `activity` | `schema/activity.py:12-28`, `auth/activity.py:134-194,250-255` |
| `DATA-04-2` | Traffic counters | `traffic_counters` | `library` | `schema/activity.py:30-38`, `auth/traffic.py:53-81` |

### DATA-04-1 — Audit log and retention (load-bearing)

`activity` (identity `id`) holds `at`, `user_id`, `username`, `kind`, `summary`,
`detail_json`, `client`, `ip`, with an index on `(user_id, id)`. Evidence:
`schema/activity.py:12-28`, `downtify/auth/activity.py:134-147`.

**Retention.** Entries older than **90 days** (`RETENTION_DAYS`) are pruned with a
`DELETE ... WHERE at < cutoff`; pruning runs once at start-up and every
`_PRUNE_EVERY = 500` recorded entries thereafter. The retention window is **behaviour**,
not just configuration — a rebuild MUST bound the log. Evidence:
`downtify/auth/activity.py:35-36,70,129-132,188-194,250-255`.

Page and queue bounds are also behaviour: a page returns at most `MAX_PAGE = 200`
entries; a player's queue keeps at most `MAX_QUEUE = 500` songs around the current one;
a player that has not reported within `NOW_PLAYING_TIMEOUT = 90 s` is no longer "playing".
Evidence: `downtify/auth/activity.py:36-42`.

### DATA-04-2 — Traffic counters

`traffic_counters` keys on `(user_id, direction)` (one row per user per direction,
`in`/`out`) with a running `total_bytes` and `updated_at`, upserted. Counters are added
**in memory** and flushed periodically (a middleware runs on every response, so a
database write there would stall requests); the `totals` view includes not-yet-flushed
bytes. Deleting an account drops its rows. Evidence:
`schema/activity.py:30-38`, `downtify/auth/traffic.py:1-19,41-81,98-135`.

**Placement note.** Despite living in the activity DDL module, the counters are written
to the **library** database (so the per-user usage queries join the library store). A
rebuild MUST keep them queryable where quota accounting expects them. Evidence:
`downtify/auth/traffic.py:54-57`, `schema/activity.py:4-8`.

## Compatibility & deviations

- **`traffic_counters` group mismatch** (documented-vs-code): grouped with `activity`
  in the schema module, physically in `downtify_library.db`. See `01-library-store.md`.
  Evidence: `downtify/auth/traffic.py:57`, `schema/activity.py:4-8`.
- **`auth_config` legacy keys**: `password_hash` and `require_sign_in` are leftovers
  from the single-password era and are removed once accounts exist; a fresh install
  need not create them. Evidence: `downtify/auth/users.py:287,315-321`.
- **OIDC client secret location** — `unknown`: whether the OIDC client secret is stored
  in `auth_config`, an environment variable, or elsewhere was not confirmed here.
- **Session cookie attributes** (SameSite/Secure) were not confirmed in the original
  and must be an explicit rebuild choice. Evidence: `../target-architecture.md:133-135`
  (`SEC-18`).

## Open questions

- **`Q-DATA03-1`** — Is `auth_config` still used for anything beyond the observed keys,
  and may it ever hold a secret that would then need the slide-out treatment
  `subsonic_passwords` has?
- **`Q-DATA03-2`** — Does session expiry slide on every access, and what is the exact
  window (reported as 30 days elsewhere — confirm)?
- **`Q-DATA04-1`** — Is the 90-day retention a product guarantee (a compliance claim)
  or an implementation choice?
- **`Q-DATA04-2`** — Are traffic counters reset on a schedule (per month) or only
  accumulate for the account's lifetime?

## Evidence index

| Ref | Evidence |
| --- | --- |
| Auth schema | `downtify/core/db/migrations/schema/auth.py:10-74` |
| Auth stores | `downtify/auth/core.py:526-600,713-722`, `downtify/auth/users.py:49,87-116,222-343`, `downtify/subsonic/credentials.py:16-20,70-164` |
| Activity schema | `downtify/core/db/migrations/schema/activity.py:12-38` |
| Activity store | `downtify/auth/activity.py:35-42,70,129-194,250-255` |
| Traffic store | `downtify/auth/traffic.py:1-135` |
| Docs | `docs/database.md:22-27` |
| Cross-links | `../authorization-model.md`, `../security-requirements.md` (`SEC-01/02/03`), `../target-architecture.md:68-70` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
