# Accounts, users, activity and playback sync

**Purpose.** This document specifies the endpoints that describe and manage who
uses the server and what their players are doing: a signed-in caller reading and
changing their own account (username, password, preferences, signing out
everywhere), an admin managing every account and reading the activity log, every
player reporting what it plays, and the "Continue here" / remote-control /
synchronised-playback surface built on those reports. The rebuild team needs this
contract to reproduce the account model (roles, the last-admin invariant, the
preference set) and the playback-coordination model (sessions and sync groups) that
the WebSocket channel (`API-30`) relays.

Half 1 describes the interface in domain terms (the capability layer); Half 2 names
the concrete technology once, with evidence.

Evidence base: `downtify/web/routes/accounts.py`, `downtify/auth/users.py`,
`downtify/auth/activity.py`, `downtify/services/playback_sync.py`,
`downtify/player/sync.py`, `downtify/auth/core.py`.

## Scope

- **In scope:** the group `API-03` operations — `/api/me*` (own account and
  preferences), `/api/users*` (admin account management and usage stats),
  `/api/activity*` (activity log, who-is-playing-now, playback reports) and
  `/api/playback/*` (sessions, transfer, command, and the sync group).
- **Out of scope:** how a caller becomes signed in, sessions, devices and pairing
  (`API-02`); the WebSocket frames these routes push (`API-30`, referenced here);
  storage-quota reads for the caller (`GET /api/me/storage`, a separate group);
  every other operation group.
- **Compatibility target:** HTTP/JSON over one origin; this router declares no
  prefix. Where a response schema is not derivable it is marked
  `unknown, see <file>`.

---

## Half 1 — Capability layer

The account and playback surface lets a caller:

1. **Read who they are** — their public account row, their preferences, and
   whether playlist sharing is on.
2. **Change their own account** — rename themselves, change their password
   (keeping other sessions), edit their preferences, and sign out everywhere.
3. **Manage every account (admins)** — list, create, rename/re-role/re-password,
   delete, and read per-account usage statistics.
4. **Read the activity log (admins)** — a newest-first, filterable, paginated
   history of what users did, and a live "who is playing what right now" list.
5. **Report playback** — every browser tab and app posts what it plays; reports
   feed both the admin live list and the caller's own sessions.
6. **Continue playback elsewhere** — list the caller's own players, hand a song
   from one to another ("Continue here"), and drive one player from another.
7. **Play in sync** — group the caller's own players, one leading (giving the
   tempo), with handover when a leader leaves, output selection, and a
   leader-takeover request.

Domain model:

- A **user** is an account with one of two roles: `admin` or `user`. An admin may
  reach every setting and every account; a user may only touch their own.
- **Ownership is enforced per route**, on top of the scope check: every route here
  only ever returns or changes the caller's own data, except the admin routes and
  the admin's wider view of devices/activity.
- A **player** is any browser tab or app instance, identified by a stable,
  caller-supplied id; a **session** is a player's last report. Sessions and sync
  groups live **in memory only** and expire when a player stops reporting.

---

## Half 2 — Technology record

**Framework.** FastAPI handlers on the app built by `build_app()`; this router
declares no prefix. Evidence: `downtify/web/routes/accounts.py:59`.

**The user store.** Accounts are rows in an auth database; passwords are
**scrypt** hashes. Evidence: `downtify/auth/users.py`.

- Two roles only: `ROLE_ADMIN='admin'`, `ROLE_USER='user'`. Evidence:
  `users.py:55-56`.
- The public user row returned everywhere is
  `{id, username, role, default_password, created_at, last_login_at,
  last_login_ip}` — never the password hash. Evidence: `users.py:173-184`.
- `default_password` is a flag (still on the first-run password) cleared by
  `set_password`. Evidence: `users.py:581-591`.
- Usernames match `^[A-Za-z0-9._-]{3,32}$`; passwords are 8–256 characters.
  Evidence: `users.py:47,63,133-151`.
- The **last-admin invariant**: an update that would demote the only admin, or a
  delete of the only admin, is refused (`The last admin must stay an admin` /
  `The last admin cannot be deleted`). Evidence: `users.py:541-579,601-615`.
- `default_password` on the first-run account and the upgrade notice are covered
  under `API-02` (sign-in status).

**Preferences.** A fixed, typed set is stored per user and merged on write;
unknown keys are ignored, strings are clipped to 32 characters. Evidence:
`users.py:67-76,154-170,619-640`.

| Preference | Type |
| --- | --- |
| `theme` | string |
| `locale` | string |
| `show_lyrics` | bool |
| `play_videos` | bool |
| `normalize_volume` | bool |
| `search_albums` | bool |
| `show_public_playlists` | bool |

Evidence: `downtify/auth/users.py:67-76`.

**Activity log.** An append-only history in its own database, with a fixed set of
entry kinds and a 90-day retention. Evidence: `downtify/auth/activity.py`.

- Kinds: `login`, `login_failed`, `logout`, `playback`, `download`, `like`,
  `unlike`, `delete`, `audio_replaced`, `album_compilation`, `lyrics_offset`,
  `library_hidden`, `library_shown`, `device_paired`, `device_unpaired`,
  `user_created`, `user_updated`, `user_deleted`, `password_changed`,
  `settings_changed`. Evidence: `activity.py:47-68`.
- An entry is `{id, at, user_id, username, kind, summary, detail, client, ip}`,
  newest first. Evidence: `activity.py:232-248`.
- Retention `RETENTION_DAYS = 90`; page size capped at `MAX_PAGE = 200`.
  Evidence: `activity.py:36-40,207`.

**Now playing.** An in-memory registry of what each player is playing, keyed by
`(user_id, player key)` where the key is `"<device_id>:<player>"`; an entry older
than `NOW_PLAYING_TIMEOUT = 90` seconds is dropped. Evidence:
`downtify/auth/activity.py:258-435`, `downtify/web/routes/accounts.py:587-590`.

**Playback sync.** Sync groups live in memory, one per user, in
`now_playing`-independent state (`SyncGroups`). A group is `{id, leader, members}`;
each member is `{id, player, output}`. Timing constants:
`MIN_DEVICES = 2`, `LEADER_SILENCE = 4.0`s, `LEADER_GRACE = 5.0`s,
`FORGOTTEN_AFTER = 600.0`s. Evidence: `downtify/player/sync.py:43-54,97-125`.
Groups also form automatically when a present `auto_sync` device starts playing.
Handover carries `{from, queue, state, reason}` (reasons `gone`, `leave`, `take`,
`claim`, `output`). Evidence: `downtify/player/sync.py:77-90,128-175`.
Clock and state travel over `WS /api/ws` (`API-30`); the relay is documented in
`downtify/services/playback_sync.py`.

### Scope anchors

- `GET /api/me` → `CLIENT`; every other `/api/me(/|$)` → `USER`. Evidence:
  `downtify/auth/core.py:1027-1030`.
- `POST /api/activity/playback` → `CLIENT`. Evidence: `core.py:1165`.
- `GET /api/playback/sessions`, `POST /api/playback/transfer`,
  `POST /api/playback/command`, `/api/playback/sync` and its sub-actions →
  `CLIENT`. Evidence: `core.py:1167-1171`.
- `ALL /api/(users|activity)(/|$)` → `ADMIN`. Evidence: `core.py:1207`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-03-01 | `GET /api/me` | client | no |
| API-03-02 | `PATCH /api/me` | user | no |
| API-03-03 | `PUT /api/me/password` | user | no |
| API-03-04 | `GET /api/me/preferences` | user | no |
| API-03-05 | `PUT /api/me/preferences` | user | no |
| API-03-06 | `POST /api/me/sign-out-everywhere` | user | no |
| API-03-07 | `GET /api/users` | admin | no |
| API-03-08 | `POST /api/users` | admin | no |
| API-03-09 | `PATCH /api/users/{user_id}` | admin | no |
| API-03-10 | `DELETE /api/users/{user_id}` | admin | no |
| API-03-11 | `GET /api/users/stats` | admin | no |
| API-03-12 | `GET /api/activity` | admin | no |
| API-03-13 | `GET /api/activity/now` | admin | no |
| API-03-14 | `POST /api/activity/playback` | client | no |
| API-03-15 | `GET /api/playback/sessions` | client | no |
| API-03-16 | `POST /api/playback/transfer` | client | no |
| API-03-17 | `POST /api/playback/command` | client | no |
| API-03-18 | `GET /api/playback/sync` | client | no |
| API-03-19 | `POST /api/playback/sync` | client | no |
| API-03-20 | `POST /api/playback/sync/leave` | client | no |
| API-03-21 | `POST /api/playback/sync/lead` | client | no |
| API-03-22 | `POST /api/playback/sync/output` | client | no |
| API-03-23 | `DELETE /api/playback/sync` | client | no |

### Per-operation detail

#### API-03-01 — `GET /api/me`
- **Needs:** `client`.
- **Behaviour:** readable by a browser session or a paired app. Requires a
  principal that carries a user id, else `401 Sign in required`.
- **Response:** `{user, preferences, playlist_sharing}` — `user` is the public user
  row (API-03 form), `preferences` the merged preference object,
  `playlist_sharing` whether the admin allows users to share playlists.
- **Status:** `200`; `401` when no user is behind the caller or the row is gone.
- Evidence: `downtify/web/routes/accounts.py:118-132`; `core.py:1027`.

#### API-03-02 — `PATCH /api/me`
- **Needs:** `user`.
- **Body:** `{username}`.
- **Behaviour:** renames the caller; refused when accounts are turned off
  (`DOWNTIFY_DISABLE_AUTH`).
- **Response:** `{user}`.
- **Status:** `200`; `400` on an invalid/taken username; `409 Accounts are turned
  off (DOWNTIFY_DISABLE_AUTH)`.
- Evidence: `downtify/web/routes/accounts.py:135-155,72-80`.

#### API-03-03 — `PUT /api/me/password`
- **Needs:** `user`.
- **Body:** `{current_password, new_password}`.
- **Behaviour:** changes the caller's own password; other sessions and paired apps
  stay signed in. Rate-limited per client address by the shared sign-in limiter.
- **Response:** `{user}`.
- **Status:** `200`; `403 The current password is wrong`; `429` with `Retry-After`;
  `400` when the new password breaks the length rules; `409` when accounts are off.
- Evidence: `downtify/web/routes/accounts.py:158-196`.

#### API-03-04 — `GET /api/me/preferences`
- **Needs:** `user`.
- **Response:** the caller's merged preferences object (the typed key set above).
- Evidence: `downtify/web/routes/accounts.py:199-201`.

#### API-03-05 — `PUT /api/me/preferences`
- **Needs:** `user`.
- **Body:** any subset of the typed preference keys.
- **Behaviour:** merges the given keys into the caller's preferences; unknown keys
  ignored.
- **Response:** the resulting preferences object.
- Evidence: `downtify/web/routes/accounts.py:204-215`;
  `downtify/auth/users.py:632-640`.

#### API-03-06 — `POST /api/me/sign-out-everywhere`
- **Needs:** `user`.
- **Behaviour:** unpairs every device of the caller, ends all of their sessions
  (this one included), and forgets their now-playing entries; clears the session
  cookie.
- **Response:** `{revoked: true}`.
- **Status:** `200`; `409` when accounts are off.
- Evidence: `downtify/web/routes/accounts.py:218-231,102-113`.

#### API-03-07 — `GET /api/users`
- **Needs:** `admin`.
- **Behaviour:** every account, each row augmented with `devices` (how many apps it
  paired) and, once it has a download folder, `folder`.
- **Response:** a list of `{...public user row, devices, folder?}`.
- **Status:** `200`; `409` when accounts are off.
- Evidence: `downtify/web/routes/accounts.py:237-261`.

#### API-03-08 — `POST /api/users`
- **Needs:** `admin`.
- **Body:** `{username, password, role}` (`role` defaults to `user`).
- **Response:** the created public user row.
- **Status:** `200`; `400` on invalid username/password/role or a taken username;
  `409` when accounts are off.
- Evidence: `downtify/web/routes/accounts.py:264-284`;
  `downtify/auth/users.py:523-539`.

#### API-03-09 — `PATCH /api/users/{user_id}`
- **Needs:** `admin`.
- **Body:** any of `{username, role, password}`.
- **Behaviour:** changes an account. A new password signs that user out of every
  **browser** (keeping the caller's own session when it is their own account) but
  leaves their paired apps paired. Refuses to demote the last admin.
- **Response:** the updated public user row.
- **Status:** `200`; `400` (bad username/role, taken username, last-admin);
  `404 User not found`; `409` when accounts are off.
- Evidence: `downtify/web/routes/accounts.py:287-329`.

#### API-03-10 — `DELETE /api/users/{user_id}`
- **Needs:** `admin`.
- **Behaviour:** deletes an account; its apps are unpaired and its browsers signed
  out, its library ownership/likes/playlists/history/etc. are released (files stay
  on disk, now admin-visible). Refuses self-deletion and the last admin.
- **Response:** `{id, deleted: true}`.
- **Status:** `200`; `400 You cannot delete your own account` or a last-admin
  refusal; `404 User not found`; `409` when accounts are off.
- Evidence: `downtify/web/routes/accounts.py:332-355,442-477`.

#### API-03-11 — `GET /api/users/stats`
- **Needs:** `admin`.
- **Response:** `{users: [{id, username, role, tracks, bytes, likes, playlists,
  downloads, traffic_in, traffic_out}], totals: {users, tracks, bytes, likes,
  playlists, downloads, traffic_in, traffic_out}}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/accounts.py:358-439`.

#### API-03-12 — `GET /api/activity`
- **Needs:** `admin`.
- **Query:** `limit` (int, 1–200, default 100), `before` (int ≥ 0, default 0 —
  the previous page's `next`), `user_id` (int ≥ 0, default 0 = all), `kind`
  (comma-separated kinds, filtered to the known set).
- **Response:** `{entries: [entry], next}` — newest first; `next` is the id to
  pass as `before` for the next page, or `0` at the end.
- **Status:** `200`; `503 Starting up` while the log is not initialised.
- Evidence: `downtify/web/routes/accounts.py:483-500`;
  `downtify/auth/activity.py:196-230`.

#### API-03-13 — `GET /api/activity/now`
- **Needs:** `admin`.
- **Response:** a list of `{user_id, username, client, ip, track, paused,
  position, started_at, seconds_ago}`, playing ones first.
- **Status:** `200`.
- Evidence: `downtify/web/routes/accounts.py:503-508`;
  `downtify/auth/activity.py:330-352`.

#### API-03-14 — `POST /api/activity/playback`
- **Needs:** `client`.
- **Body:** `{player, state, track, position}` required; `queue`, `device_name`,
  `volume` optional. `state` ∈ `playing|paused|stopped`; `track` carries
  `title, artist, album, file | track_id, duration, cover`; `queue` is
  `{items, index}`; `volume` is 0–1; `device_name` is at most 40 characters.
- **Behaviour:** records the report; `stopped` removes the player. A report starts
  a new song only when the track id/file changed (that is logged). Every report is
  pushed to the user's sockets as `playback_state` and fed to the sync engine.
  A `paused`/`stopped` report without a track is allowed; otherwise a track is
  required.
- **Response:** `{ok: true}`.
- **Status:** `200`; `400 Unknown state` or `track is required`; `401` when no user.
- Evidence: `downtify/web/routes/accounts.py:511-581`; `core.py:1165`.

#### API-03-15 — `GET /api/playback/sessions`
- **Needs:** `client`.
- **Query:** `player` (string, default `''`) — the caller's own player id, marked
  `current`.
- **Response:** a list of `{id, player, client, track, paused, position, queue,
  started_at, seconds_ago, current}` and `volume` (0–1) once reported; `queue` is
  `{items, index}` or `null`. Never another user's players.
- **Status:** `200`.
- Evidence: `downtify/web/routes/accounts.py:593-614`;
  `downtify/auth/activity.py:354-435`.

#### API-03-16 — `POST /api/playback/transfer`
- **Needs:** `client`.
- **Body:** `{id}` (a session id of API-03-15); optional `device_name`.
- **Behaviour:** marks "this device took over that player's song"; pushes
  `{type: 'playback_transferred', id, player, to}` to the user's sockets; the
  source player pauses.
- **Response:** `{ok: true}`.
- **Status:** `200`; `404 No such player`.
- Evidence: `downtify/web/routes/accounts.py:617-643`.

#### API-03-17 — `POST /api/playback/command`
- **Needs:** `client`.
- **Body:** `{id, action, position?, queue?, level?}`. `action` ∈ `play`, `pause`,
  `next`, `previous`, `seek` (needs `position`, seconds), `load` (needs
  `queue {items, index}`, optional `position`), `volume` (needs `level` 0–1).
- **Behaviour:** drives one of the user's own players; pushes
  `{type: 'playback_command', id, player, action, from}` plus `position`/`queue`/
  `level` where they apply. `volume` also accepts the id of a connected device
  that plays nothing.
- **Response:** `{ok: true}`.
- **Status:** `200`; `400 Unknown action`, `position is required (seconds)`,
  `Bad position`, `queue is required`, or `level is required (0 to 1)`;
  `404 No such player`.
- Evidence: `downtify/web/routes/accounts.py:646-746`.

#### API-03-18 — `GET /api/playback/sync`
- **Needs:** `client`.
- **Response:** the user's sync group `{id, leader, members}` (each member
  `{id, player, output}`) or `null`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/accounts.py:752-763`.

#### API-03-19 — `POST /api/playback/sync`
- **Needs:** `client`.
- **Body:** `{leader, members: [id, ...]}` (session ids of API-03-15).
- **Behaviour:** makes the user's players play in sync, the leader giving the
  tempo; replaces any existing group; pushes `{type: 'playback_sync', group}`.
- **Response:** the group.
- **Status:** `200`; `404` for an id that is not one of the user's players;
  `400` for fewer than two devices.
- Evidence: `downtify/web/routes/accounts.py:765-794`;
  `downtify/player/sync.py:43-44,65-67`.

#### API-03-20 — `POST /api/playback/sync/leave`
- **Needs:** `client`.
- **Body:** `{id}`.
- **Behaviour:** that member leaves; if the leader leaves, the next member takes
  over (the push then carries `handover`); the group ends below two members. Pushes
  `{type: 'playback_sync', group, handover?}`.
- **Response:** the group as it stands, or `null` when it ended.
- **Status:** `200`.
- Evidence: `downtify/web/routes/accounts.py:797-813`.

#### API-03-21 — `POST /api/playback/sync/lead`
- **Needs:** `client`.
- **Body:** `{id, take?, claim?}`.
- **Behaviour:** a member asks to lead. Granted only when the leader relayed
  nothing for 4 s while playing, or is no longer one of the user's players;
  `take: true` grants at once whatever the leader does (the touched device leads),
  and the old leader stays a member (follower). `claim: true` grants only when the
  leader is a forgotten device (paused over 10 minutes, or gone). A granted change
  pushes a `playback_sync` frame with `handover`.
- **Response:** the group with that member leading.
- **Status:** `200`; `404` for an id outside the user's group; `409` while the
  leader still gives the tempo.
- Evidence: `downtify/web/routes/accounts.py:816-852`;
  `downtify/player/sync.py:45-54,73-74`.

#### API-03-22 — `POST /api/playback/sync/output`
- **Needs:** `client`.
- **Body:** `{ids: [member id, ...] | "all"}`.
- **Behaviour:** only the listed members sound; the others follow silently. The
  leader always sounds: when it is not listed, the first listed member leads and
  the push carries a `handover` (`reason: 'output'`).
- **Response:** the group.
- **Status:** `200`; `404` for an id outside the group or when there is no group;
  `400` for an empty list.
- Evidence: `downtify/web/routes/accounts.py:855-885`;
  `downtify/player/sync.py:69-70`.

#### API-03-23 — `DELETE /api/playback/sync`
- **Needs:** `client`.
- **Behaviour:** ends the user's group; pushes
  `{type: 'playback_sync', group: null}`.
- **Response:** `{ok: true}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/accounts.py:888-896`.

---

## Compatibility & deviations

- **Ownership is checked in the route, not the scope table.** The scope only
  decides `client`/`user`/`admin`; a rebuilt implementation MUST additionally
  check the caller owns the row/player/group it names, because several `client`
  routes are otherwise reachable by any paired app. Evidence:
  `downtify/web/routes/accounts.py:83-87,626-630,708-723`;
  comment at `downtify/auth/core.py:1032-1036`.
- **`GET /api/me` vs the rest of `/api/me`.** `GET /api/me` MUST stay `client`
  (so a paired app can read its identity) while all other `/api/me` verbs stay
  `user`; the two rules are order-sensitive. Evidence:
  `downtify/auth/core.py:1027-1030`.
- **`POST /api/activity/playback` is `client`,** placed before the admin
  `activity` rule, so any paired app can report playback while
  `GET /api/activity*` stays admin-only. Evidence: `downtify/auth/core.py:1165,1207`.
- **Password change scope.** API-03-03 MUST keep other sessions and all paired
  apps of the caller signed in; API-03-09's admin password change MUST sign the
  target user's browsers out (but not their paired apps, and not the caller's own
  session when it is the caller's account). Evidence:
  `downtify/web/routes/accounts.py:158-162,306-313`.
- **Last-admin invariant.** A rebuilt implementation MUST refuse any change that
  leaves the server with no admin (update, delete, OIDC role sync). Evidence:
  `downtify/auth/users.py:461-470,561-567,606-607`.
- **In-memory state.** Sessions and sync groups are process-local and MUST NOT be
  expected to survive a restart; only the activity log and accounts persist.
  Evidence: `downtify/auth/activity.py:258-265`;
  `downtify/player/sync.py:1-8`.

## Open questions

- `Q-1` — The exact `GET /api/me/storage` shape belongs to a separate group and is
  not restated: `unknown, see downtify/web/routes/storage_quota.py`.
- `Q-2` — The rate-limiter window/limit shared with `login`/`token` for
  `PUT /api/me/password` is not captured: `unknown, see downtify/auth/core.py`
  (`app_state.state.login_limiter`).
- `Q-3` — The precise handover payload delivered to the new leader over
  `WS /api/ws` (fields of `queue`/`state`) is summarised, not fully enumerated:
  `unknown, see downtify/player/sync.py` (`_take`, `check`).
- `Q-4` — `activity_service.client_label`'s full derivation of the `client`
  string (`device_name` vs User-Agent vs host name) is not restated:
  `unknown, see downtify/services/activity.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/accounts.py` | 59, 72-132, 135-231, 237-355, 358-439, 442-500, 503-581, 587-614, 617-643, 646-746, 752-896 |
| `downtify/auth/users.py` | 47, 55-63, 67-76, 133-170, 173-184, 403-434, 461-470, 523-615, 619-640 |
| `downtify/auth/activity.py` | 36-68, 196-248, 258-435 |
| `downtify/services/playback_sync.py` | 27-32, 64-93, 114-133, 136-168, 196-223, 294-337 |
| `downtify/player/sync.py` | 1-8, 43-54, 65-90, 97-125, 128-175, 193-217 |
| `downtify/auth/core.py` | 1027-1030, 1165-1171, 1207 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
