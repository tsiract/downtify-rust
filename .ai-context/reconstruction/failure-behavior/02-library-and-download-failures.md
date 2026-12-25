# Library and download failures

> **Purpose.** This document records what the rebuilt backend must do when the
> **acquisition, tagging, queue, disk-guard and library-upgrade** paths fail: a
> download step, an alternative source, a lyrics/cover provider, an ffmpeg
> conversion, the disk guard, a restart mid-queue or mid-upgrade, and a
> hand-replaced file. It states the observable outcome and recovery, then the
> concrete mechanism with evidence.
>
> Two halves. **Capability layer:** the user-visible result (job failed with a
> code, queue continues; pause not failure; never overwrite a hand-replaced file).
> **Technology record:** the retry/fallback/staging mechanics. Behaviour only.

## Scope

- **In scope:** download-pipeline and queue failures (`CAP-03`), source-provider
  and quality-ladder failures (`CAP-04`), tagging/cover/lyrics/conversion
  failures (`CAP-05`), library-catalog robustness (`CAP-06`), library upgrade and
  audio replacement (`CAP-15`), the disk guard, and the fail-closed destructive
  codes shared with `../security-requirements.md` SEC-16.
- **Out of scope:** monitor/watch backoff and integration outages (see
  `03-monitor-and-integration-failures.md`); auth and streaming (see
  `04-auth-and-streaming-failures.md`); Doctor repairs (see
  `06-doctor-and-repair-failures.md`).

---

## Half 1 — Capability layer

- A **download step** that fails (search, download, convert, tag) fails **that
  job** with a stable code; the queue continues with the next job.
- A **preferred source** that fails makes the quality ladder fall to the next
  acceptable source/quality band instead of failing outright.
- A **disk** that is nearly full **pauses** downloads; it does not fail them.
- A **restart** mid-queue or mid-upgrade **re-queues / resumes**; it does not
  lose or corrupt work.
- A **hand-replaced** file is **never overwritten** by a download or upgrade.

## Half 2 — Technology record

### FAIL-101 — A download step fails

The job is recorded as failed with a stable code and the queue moves on; the rest
of a batch is unaffected. Evidence: `downtify/services/downloads.py`;
`../integration-contracts.md` (queue).

### FAIL-102 — Restart mid-queue re-queues unfinished jobs

The download queue is persistent; on the next start unfinished jobs are restored
and re-queued with a staggered ramp-up. Restore is non-fatal (a failure to
restore is logged and does not stop startup). Evidence:
`downtify/web/app.py:856-862`; `../functional-capabilities.md` RULE-09.

### FAIL-103 — Parallel-download slots exhausted

When the shared download semaphore is full, a job waits for a slot rather than
failing; watch downloads and manual downloads share the same limit. Evidence:
`downtify/web/app.py:649-653,714-715`; `../functional-capabilities.md` RULE-10.

### FAIL-104 — Disk nearly full (pause, not failure)

A disk-guard loop samples free space of the folders Downtify writes to every
`CHECK_SECONDS = 30` and **pauses the queue** when free space drops below
`min_free_space_gb` (0 = off); it resumes once every folder has
`RESUME_MARGIN_GB = 1` above the limit. A manual pause/resume by an admin takes
over until free space recovers once more. Evidence:
`downtify/downloads/disk_guard.py:8-46,96-172`; `../operational-requirements.md`
OPS-06.

### FAIL-105 — A preferred audio source fails (quality ladder)

Sources are tried in descending quality order; a failing preferred source falls
to the next acceptable band. Quality bands: `lossless > high > mid > low > poor >
trash`; step order `normal > last_resort > backup`. Evidence:
`downtify/sources/quality_ladder.py`; `../functional-capabilities.md` RULE-13.

### FAIL-106 — An optional alternative source is offline (slskd / Deemix)

slskd and Deemix are off by default; when unreachable, they are simply
unavailable and other sources carry the request. Their Settings test buttons
report failure **without echoing exception text**. A failing **Navidrome** call
is recorded separately (`FAIL-210`). Evidence: `../external-services.md` EXT-16/17;
`../security-requirements.md` SEC-11; `../integration-contracts.md` INT-03.

### FAIL-107 — A source needs credentials it lacks

A source that requires credentials it does not have is **skipped** for that
request, not surfaced as a crash. Deemix never stores an ARL and rejects embedded
credentials in a base URL; a signed-in YouTube session is optional (guest
downloads still work, Premium-only songs become invisible). Evidence:
`downtify/sources/deemix.py:1,19-27,34-60`; `../integration-contracts.md` INT-02,
INT-03.

### FAIL-108 — No acceptable audio match (interactive download)

Matching **rejects** rather than downloading the wrong song: no result whose
title resembles the source and shares ≥1 artist (and that is not a rejected
version) means the track fails with "Could not find a YouTube match". RULE-07/08
govern the YouTube-Music → YouTube fallback. For a **watch**, the retry backoff
applies instead (`FAIL-203`); for an interactive request the single request is
understood to fail with a reported error — **partially `unknown`** (see
`../failure-behavior.md` Q-2). Evidence: `docs/how-it-works.md:30,34-41`;
`../functional-capabilities.md` CAP-02.

### FAIL-109 — yt-dlp breaks (YouTube change)

A self-repair path (`YtdlpUpdater` + health monitor) may replace the yt-dlp
binary; a binary swap may **restart the server only when quiet** (nothing
queued/downloading and no long job running, or after `YTDLP_DRAIN_SECONDS`),
after saving the queue. Repeatedly failing YouTube downloads are surfaced as a
**health signal**. An optional setting gates the self-repair. Evidence:
`downtify/web/app.py:238-291,764-771`; `../integration-contracts.md` INT-17.

### FAIL-110 — A lyrics provider fails

Providers are walked in order (lrclib → NetEase → Kugou); a failing provider
falls to the next. A **total miss leaves no lyrics without failing the download**.
Legacy ids `genius`/`musixmatch`/`azlyrics` are accepted but are **no-ops**
(`DEV-03`). Evidence: `downtify/tagging/lyrics.py:10,43-53`;
`../integration-contracts.md` INT-05; `../known-deviations.md` DEV-03.

### FAIL-111 — A cover source fails

Cover sources are queried concurrently; a failing source does not fail the
download. A **total miss leaves the track untagged with art**, not failed.
Evidence: `../external-services.md` EXT-09; `../integration-contracts.md` INT-06.

### FAIL-112 — AcoustID not configured

AcoustID is opt-in and off by default; when not configured (no admin key), the
AcoustID step is **skipped**. Confident-or-nothing, and no MusicBrainz IDs are
ever written. Evidence: `../integration-contracts.md` INT-07;
`../security-requirements.md` SEC-11.

### FAIL-113 — ffmpeg conversion fails

The job is failed for that track; **no partial file enters the library** — the
`in-progress/` → `completed/` staging guarantees a half-finished file is never
inside the music folder. Evidence: `downtify/core/paths.py:20-23`;
`../deployment-architecture.md` ("Volumes and filesystem contract").

### FAIL-114 — Library-upgrade disk-full pause

Downloads and upgrades share the disk policy; when free space drops below the
limit the disk guard pauses the upgrade too. Evidence:
`../operational-requirements.md` OPS-06; `FAIL-104`.

### FAIL-115 — Restart mid-upgrade resumes

The library upgrade is a resume step at startup: it continues where it stopped
(skipped entirely in library-only mode). Non-fatal on failure. Evidence:
`downtify/web/app.py:846-855`; `../functional-capabilities.md` CAP-15.

### FAIL-116 — A hand-replaced file is never overwritten

A download or upgrade MUST NOT overwrite a file the operator hand-replaced;
hand-replaced files are recorded and protected. Evidence:
`downtify/upgrade/hand_replaced.py`; `../security-requirements.md` SEC-16;
`../data-contracts.md` DATA-01 (`hand_replaced_files`).

### FAIL-117 — A library file's metadata is unreadable

During a scan the file is skipped/logged rather than aborting the scan. Evidence:
`../functional-capabilities.md` CAP-06.

### FAIL-118 — Catalog worker failure

The warm-listing runs on a **daemon thread** and the app still starts; a missing
warm cache only delays the first listing. Evidence:
`downtify/web/app.py:645-647,691-695`; `../functional-capabilities.md` CAP-06.

### Destructive-operation failure codes (fail closed)

These share the fail-closed rule of `FAIL-004`. They are a *guard* surface: when
a trash move or restore cannot be proven safe, it is refused and reported, never
forced.

- **Trash misconfiguration stops the server** rather than silently reverting to
  permanent deletion. Evidence: `downtify/web/app.py:439-458`;
  `../security-requirements.md` SEC-16.
- **Stable, private codes** — `root_unavailable`, `nas_marker_missing` /
  `nas_marker_changed`, `unsafe_symlink`, `file_changed`,
  `restore_collision`, `trash_file_changed`, `atomic_move_unsupported` — never
  expose private paths. Evidence: `downtify/library/trash.py:170,174,176,202,227,
  287,321,325,331,383,396`.
- **Delete/restore collisions are reported, never overwritten.** Evidence:
  `downtify/library/trash.py:321` (`restore_collision`).

---

## Compatibility & deviations

- **Staging is the guarantee.** No partial file may ever sit inside the music
  folder; only `in-progress/` → `completed/` staging satisfies `FAIL-113`. A
  rebuild MUST keep an equivalent staging boundary. Evidence:
  `downtify/core/paths.py:20-23`.
- **Pause precedes failure.** A full disk MUST pause, not fail, downloads and
  upgrades. Evidence: `downtify/downloads/disk_guard.py:8-46`.
- **Legacy lyrics ids are no-ops.** `genius`/`musixmatch`/`azlyrics` MUST NOT be
  treated as working providers (`DEV-03`). Evidence:
  `downtify/tagging/lyrics.py:10,43-53`.
- **Hand-replaced protection is a contract.** An unapproved overwrite of a
  hand-replaced file is a defect. Evidence: `downtify/upgrade/hand_replaced.py`.

## Open questions

- `Q-1` — **Interactive total-source outage.** See `../failure-behavior.md` Q-2
  (`FAIL-108`); the interactive fail-closed behaviour is not fully traced.
- `Q-2` — **Temp/leftover cleanup on crash.** Whether `in-progress/` leftovers
  from a crash are always reclaimed was not traced end to end. `unknown, see
  downtify/sources/ytdlp/`.
- `Q-3` — **Upgrade batch sizing on resume.** The exact batch/checkpoint policy of
  the resume step (`downtify/web/app.py:846-855`) was not traced in full.
  `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/app.py` | 238-291, 439-458, 645-647, 649-653, 691-695, 714-715, 764-771, 846-855, 856-862 |
| `downtify/downloads/disk_guard.py` | 8-46, 96-172 |
| `downtify/services/downloads.py` | (download pipeline) |
| `downtify/sources/quality_ladder.py` | (quality bands) |
| `downtify/sources/deemix.py` | 1, 19-27, 34-60 |
| `downtify/tagging/lyrics.py` | 10, 43-53 |
| `downtify/core/paths.py` | 20-23 |
| `downtify/upgrade/hand_replaced.py` | (protection) |
| `downtify/library/trash.py` | 170, 174, 176, 202, 227, 287, 321, 325, 331, 383, 396 |
| `docs/how-it-works.md` | 30, 34-41 |
| `../integration-contracts.md` | INT-02, INT-03, INT-05, INT-06, INT-07, INT-17 |
| `../functional-capabilities.md` | CAP-02, CAP-03, CAP-04, CAP-05, CAP-06, CAP-15 |

Classification: observed; `unknown` for `Q-1`…`Q-3`.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
