# Support — where to get help

## Before you ask

1. Check the [FAQ](FAQ) and [Troubleshooting](Troubleshooting).
2. Make sure you run a published image tag (`latest`, `vX.Y.Z`, or a `vX.Y.Z-beta.N` pre-release), not `rust-dev`, unless you are testing a development build.
3. Gather the details a report needs (below).

## Where to report

| Topic | Where |
|---|---|
| neodysk fork features (search, Stremio addons, Watchtower, …) and anything on the `rust` branch | [github.com/DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues) |
| Upstream infinidysk 2.x behavior | [github.com/infinidysk/infinidysk/issues](https://github.com/infinidysk/infinidysk/issues) |
| Documentation mistakes or missing pages (like this wiki) | An issue on [DemianosHB/neodysk](https://github.com/DemianosHB/neodysk) — wiki pages live in `rust/docs/` and are synced on merge |

## What to include in a bug report

- The **image tag** (shown on the System page and in `/api/v1/status`).
- A **support pack** downloaded from the System page.
- For playback problems: a **read trace** covering the stall (System page → **Read traces**).
- Steps to reproduce, and what you expected to happen.

For a memory question, the support pack carries `status/memory.json`: the process's own memory
from `/proc/self/status`, the glibc allocator counters behind `mallinfo2`, the signed
`anon_minus_in_use_bytes` delta, the bytes in flight in decoder buffers, the read-ahead budget,
the segment and metadata caches, transparent-hugepage state, thread names by count and the
recent idle trims. On Linux glibc it also carries `status/malloc-info.xml`, the raw per-arena
allocator report.

For a "the server itself was too slow" question, the pack carries `status/runtime.json`: the
load of the primary Tokio runtime over the last 10 minutes, one sample per 2 s — the busy
share of its threads, the task count, the shared queue depth and how late a 250 ms timer
task ran (the scheduler lag). Its `notes` field says what each number can miss. The same
numbers are in Prometheus as the `infinidysk_runtime_*` series, and a scheduler lag of 1 s
or more during playback logs one warning.

> [!CAUTION]
> **Never post provider passwords, API keys, cookies, tokens or signed URLs** — not in issues, logs, screenshots or support packs. Redact them first. Release names are not needed either; describe the file generically (e.g. "stored RAR5 episode").
>
> Log events come with credential values already replaced by `[REDACTED]` — a URL query parameter such as `apikey`, `token` or `key`, a URL login and a `Basic`/`Bearer` value — in the log view, in the log files, in the container output and in a support pack. The rest of the line stays: hosts, paths, settings and release names, so read a log once before you attach it.

## Other resources

- This wiki: start at [Home](Home) or [Quick start](Quick-Start).
- Upstream documentation and help: [infinidysk.com](https://www.infinidysk.com/) · [upstream help](https://www.infinidysk.com/v2/help/).
- Feature ideas and votes: [Roadmap](Roadmap) and the issue tracker.
