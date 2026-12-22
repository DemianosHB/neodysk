# Watchtower, Warden and Preflight

Three fork features work together to keep your library fresh and your plays reliable: **Watchtower** grabs releases for a wanted list, **Preflight** verifies search candidates in the background, and **Warden** remembers releases that are dead. The **Watchdog** log records every play attempt. All four exist only in this fork — upstream 2.x does not plan them (see [Fork vs upstream](Fork-vs-Upstream)).

## Watchtower — automatic grabs

Watchtower keeps a **wanted list** and grabs releases for it automatically:

- **List sources** feed the wanted list: Stremio catalogs and URL lists, plus items you add yourself. A background loop syncs the sources, expands a bare series into its episode rows, and resolves due items — search, verify, shortlist — into the states *ready*, *unavailable* and *parked*, and keeps ready items fresh with backoff.
- A **resolve** searches the profile's indexers, verifies the candidates and grabs the best release — capped per resolve and per day, so a long list cannot flood your providers.
- Watchtower is **off by default**. Enable it and pick its search profile (by name; unset means the first one) under **Settings → Extras → Watchtower**, or turn it on from the notice on the Watchtower page.

Key settings (all under **Settings → Extras → Watchtower**). The page takes sizes in MB or GB and times in minutes; the settings store bytes and seconds, and budgets and timings sit under **Advanced settings**.

| Setting | Default | Meaning |
|---|---|---|
| `watchtower.profile_token` | — | The search profile Watchtower resolves with |
| `watchtower.ranking` | `watchdog` | How candidates rank (`watchdog` or `largest`) |
| `watchtower.size_floor_bytes` / `size_ceiling_bytes` | 500 MiB / off | Size window a candidate must fit |
| `watchtower.shortlist_depth` | 2 | How many candidates stay in the shortlist |
| `watchtower.grab_cap_per_resolve` | 3 | Grabs per resolve |
| `watchtower.daily_resolve_budget` | 60 | Resolves per day |
| `watchtower.series_scope` | `latest-season` | Which episodes of a series the list tracks (`latest-season`, `all-aired`, `first-season`, `recent` or `off`) |
| `watchtower.season_bundles` | on | Prefer season bundles |
| `watchtower.sync_interval_seconds` | 3600 | How often list sources sync |

The **Watchtower** page in the UI shows what was found and grabbed; the `watchtower.found` and `watchtower.grab.failed` notifications report the same to your phone (see [Notifications](Notifications)).

Watchtower waits up to 60 seconds for a candidate's NZB from the indexer, so a large release (remux, UHD, season pack) is grabbed and verified instead of failing on a slow download. A fetch that still fails logs a warning with `reason`, `elapsed_ms` and `budget_seconds`.

Every release that lands in an item's shortlist is warmed for direct play, not just the winner: its NZB is cached, its verification is recorded in the preflight cache, and its posted geometry is pre-measured in the background — so a play click on any of them, including a stall-failover swap onto a backup, starts pre-healed (see [Direct play and failover](Direct-play-and-failover) › Healed geometry).

Once a warmed release's geometry is measured, Watchtower also reads its first and last 64 KB (two to a few segment reads, through a read that is no playback and shows on no Sessions page) and keeps the `OpenSubtitles` hash of the video file in memory, so the addon can send it as `behaviorHints.videoHash` (see [Stremio addons](Stremio-Addons)). A release that is packed in an archive, or a video under 128 KiB, gets none. Building a stream list never reads a segment for this.

Admin routes (API-key gated, see [API reference](API-Reference)): `GET /api/get-watchtower`, `POST /api/watchtower-mutate`, `POST /api/watchtower-discover-catalogs`.

## Preflight — background verification

After a profile search, Preflight verifies the top candidates in the background: it fetches the NZB and probes sample segments on your Usenet providers (STAT/BODY), so the play path can skip dead releases. It checks them in rounds of `preflight.parallelChecks` (default 3) side by side. A round with an available candidate ends the check; a round where all are dead moves on to the next one. Dead releases near the top are therefore found in one round, not one after another, and are left out of the stream list (see [Stremio addons](Stremio-Addons) › Dead releases are left out of the stream list). The NZB fetch may take up to 60 seconds, so large releases are verified too, and a failed fetch logs a warning with `reason`, `elapsed_ms` and `budget_seconds`. Each candidate gets a verdict — *available*, *dead* or *timeout* — and dead candidates feed Warden's fingerprints. The `Ready`/`Verified` markers on streams and search results come from Preflight's cache (see [Stremio addons](Stremio-Addons)).

Preflight is **off by default**. Settings under **Settings → Playback & streaming → Preflight** (the last four of the timing settings are under **Advanced settings** there):

| Setting | Default | Meaning |
|---|---|---|
| `preflight.mode` | `off` | `off`, `light`, `standard` or `full` |
| `preflight.max_attempts` | 20 | Candidates verified per search |
| `preflight.ttl_seconds` | 120 | How long a verdict stays valid |
| `preflight.indexer_max_wait_seconds` | 5 | Per-indexer wait during a search |
| `preflight.parallel_checks` | 3 | Candidates checked side by side per round (1–10). Each check downloads one NZB from the indexer |
| `preflight.stream_wait_ms` | 2000 | How long a stream list waits for the running check (0–5000; 0 answers at once) |
| `preflight.stream_deadline_ms` | 4000 | The latest a stream list answers, counted from the request (1000–5500) |

## Warden — the dead-release list

Warden remembers releases that are known to be dead (missing articles) and hides them from search results, so neither you nor Watchtower keep grabbing them. An entry is a **fingerprint** of a release, not its name. The list can be **shared from remote sources** and imported/exported, so several installs can keep one list.

Manage it on the **Warden** page and under **Settings → Extras → Warden**. The admin routes (API-key gated): `GET /api/get-warden`, the `warden-import`/`warden-export` pair, and the `warden-source-*` routes for remote sources (see [API reference](API-Reference)).

## Watchdog — the play log

Every play click lands in the **Watchdog** log with its own click id and outcome — the server-side counterpart of a player's diagnostics. The **Watchdog** page lists recent attempts and can clear the log; live and recent streaming sessions are on **System → Sessions** (see [Stremio addons](Stremio-Addons)).

The page groups the attempts of one play click, so you see which release was requested, which candidates were checked, in what order, and how it ended. A short legend above the list explains the words:

- **Requested** is the release that was selected for the click.
- **Candidate** is a source Watchdog checked or tried for it. Attempts are numbered in the order they ran.
- **Winner** is the candidate Watchdog selected (it streamed, or its queue job completed). It does not prove that a player played it: the log records what the server did, not what the client did.

Each click has a header with the requested release, whether a winner was selected, how many attempts failed, and when the click began. A click without a winner, and one whose winner came after failed candidates, show as they are. An attempt without a click id stands alone; Watchdog never joins attempts by title or time. Each attempt shows its outcome and the failure reason exactly as the server wrote it. **Details** opens the rest: the absolute time, the full release names, indexer, size, duration, provider and its host, and the click id. On a phone, and on any window narrower than 1280 px, attempts are cards whose text wraps; wider windows show a table, and its **Details** button opens the same facts in a row below.

Two controls sit above the list. They only change what the page shows, never the log:

- **Only failures** shows the clicks with at least one failed attempt, and shows each of them whole, winner included. An attempt failed when it was found dead (*Pre-check: unavailable*), its queue job or enqueue failed, or it ran out of time (*Pre-check: timed out*, *Out of time budget*). *Cancelled* and *Excluded by pattern* are decisions and not failures, and neither are successes.
- **Pause refresh** stops the automatic reload every five seconds, also when you return to the tab. The page keeps what it shows, and a status line says "Refresh paused". Turn it off and the page reloads at once.

## How they work together

A search returns candidates → Preflight verifies the top ones and marks them `Verified` → Warden hides the ones known dead → Watchtower grabs only verified candidates for its wanted list → the Watchdog log records what each play attempt did. Every piece can run without the others; none of them is required for normal playback.

Play marks also feed back into Watchtower: when the play path marks a release as stalled or as head-only-abandoned (see [Direct play and failover](Direct-play-and-failover)), Watchtower demotes it in every wanted shortlist that holds it and promotes a backup at the item's next keep-fresh, and it skips play-marked candidates on new resolves. These marks stay advisory — only a provider answer may call a release dead — so the release is never added to Warden from a play mark.
