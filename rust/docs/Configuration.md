# Configuration

neodysk keeps its state in a config directory (`/config` in the container, mounted from `./config` in the quick start). Back it up before upgrading; moving an install means copying the whole config directory.

Only one server may run on a config folder: at startup a server takes an exclusive lock on `infinidysk.lock` in the folder and, when another server still holds it, waits for that server to stop instead of taking over its mount. The lock file is empty and never read; the operating system releases it when the process exits, so a killed server never leaves it behind.

## Environment variables

The container reads `PUID`, `PGID` and `TZ`. The maintenance window follows `TZ`.

Besides the application settings, the server reads a few **process variables** at boot. They are not settings: the UI does not show them and a restart applies a change.

| Variable | Default | What it does |
|---|---|---|
| `INFINIDYSK_CONFIG_DIR` | `/config` | The config directory. Must be an absolute path; neodysk creates it when missing and needs to write in it. |
| `INFINIDYSK_LISTEN` | `0.0.0.0:3000` | The address and port of the web UI and API. The HTTPS and NNTP listeners bind on the same address with their own ports. |
| `INFINIDYSK_DATABASE_URL` | the URL in `database.toml`, else `infinidysk.sqlite` in the config directory | The database. A `postgres://` URL selects PostgreSQL (see [Database](#database)). |
| `INFINIDYSK_METRICS_PATH` | `metrics.sqlite` in the config directory | Where the metrics database lives. |
| `INFINIDYSK_LOG_DIR` | `logs` in the config directory | Where the log files are written. A slow or stalled log folder (NFS, a full disk) no longer blocks playback: lines queue to a writer thread, and a `warn` with `dropped=<n>` marks lines the file is missing. |
| `INFINIDYSK_FFPROBE` | `ffprobe` on `PATH` | The `ffprobe` binary used to probe media. |
| `INFINIDYSK_TRACE_MINUTES` | `0` (off) | Turns on detailed tracing for this many minutes after boot. |
| `INFINIDYSK_API_DOCS` | `false` | Serves the interactive API docs at `/api/v1/docs` (see [API reference](API-Reference)). |
| `INFINIDYSK_ADMIN_USERNAME` and `INFINIDYSK_ADMIN_PASSWORD` | unset | Create the admin account at boot when none exists yet, so nobody can claim a fresh install that is already reachable ([Quick start](Quick-Start#2-first-run)). Set both; the password needs at least 8 characters. Once an admin exists they are ignored. |

Application settings can also be set via environment variables with a double-underscore path separator, e.g.:

```
INFINIDYSK__PROXY__SOCKS5=socks5h://127.0.0.1:1080
INFINIDYSK__PROXY__SOCKS5_BYPASS=*.local,10.0.0.0/8
INFINIDYSK__PLAY__STREAM_MODE=direct
INFINIDYSK__PLAY__ARCHIVE_INSPECT_TIMEOUT_SECONDS=20
INFINIDYSK__PLAY__ARCHIVE_INSPECT_TIMEOUT_SECONDS_PER_GB=2
```

Everything configurable in the UI (Settings page) can be mirrored this way; the env var wins over the stored value for the keys it sets.

## Saving settings

A changed field or switch in a Settings category is a draft until you press **Save changes** in the bar at the bottom; **Discard** goes back to the saved values, and leaving the page with unsaved changes or unfinished strict-category text asks first. A number outside its limits is refused when you save, not changed for you. If a save fails, your edits stay on the page. If the settings were changed elsewhere in the meantime, for example in another browser tab, the first save is refused: the page takes in the other change, keeps your edits and asks you to save again. Lists save each entry on its own: adding, editing, switching or removing a provider, Arr instance, indexer, search profile, webhook or Warden source applies at once. Providers, Arr instances, indexers, profiles, webhooks and media servers are refused the same way when the settings changed elsewhere: the list is read again and you repeat the step. An open provider or Arr editor whose entry was changed or removed elsewhere locks and offers only **Close**, so it cannot overwrite that change. A password or API key you typed there is refused once if any setting changed while the editor was open; save again to replace the stored one.

On the settings pages, typing over a stored required key and emptying the field again restores that stored key; only **Clear saved …** removes it where that button is offered. The SSO client secret stays empty when erased, and the server refuses to save an empty secret while SSO is on. Fork-optional secrets keep their documented empty-turns-this-off behavior. A replacement key warns that the old one stops working after saving. Reveal and Hide use the same button, and a slow reveal or copy cannot bring back a key that was hidden or replaced.

## Providers

Providers are picked from a built-in catalog (`rust/providers/`, one TOML per provider, backbones in `providers/backbones.toml`); hostname, port and backbone come from the picked profile. A custom provider may enter its own hostname/port and pick a backbone, but never invent a new backbone — providers sharing a backbone behave like one group.

Supernews uses its official `news.supernews.com` hostname on port 563, which is the name its TLS certificate covers. A saved or imported Supernews profile that still names `news.us.supernews.com` or `news.eu.supernews.com` resolves to the official hostname automatically; a settings save can store the new name. An imported Supernews server on a custom port stays custom and keeps its Giganews backbone. Other custom providers are unchanged. If you downgrade after the new name was saved, restore the pre-upgrade database backup: older builds reject that name for the Supernews profile, even when the provider is disabled. Restoring only the executable files does not revert settings.

Each provider has:

- a **priority level** — providers with the same priority form one pool; the next level is tried only after the current level misses (cascade routing is always on, edited with a drag-and-drop priority editor in the UI). A provider whose last 20 served workloads of a kind were all misses is asked last within its level for that workload for two minutes, so playback stops paying a round trip to a provider that never serves it
- an optional **download speed limit**
- an optional **download quota** in GB (decimal, as providers sell them), for plans with a data cap: **monthly**, reset at 00:00 UTC on a reset day you pick (shorter months reset on their last day), or **block**, a prepaid block that only resets when you press **Reset usage** on the provider. Usage is tracked either way and shows on the Providers page (`GET /api/v1/provider-usage`, reset with `POST /api/v1/providers/{id}/usage/reset`)

A provider whose quota is used up is skipped, not blamed: missing articles are still
looked for on the other providers, and a provider that answers "not found" or serves a
corrupt copy is believed. Only when every provider that could still have an article is
over its quota does a fetch report that the download quota is spent, which playback
treats as a temporary outage and retries later instead of filling a gap with zeros.

**Saving provider settings** never takes a provider over its connection limit. A save that changes a provider replaces its connection pool: the old sockets finish the requests they are answering, say `QUIT` and close, and the new pool counts them against the provider's limit until they have, so the provider sees no `502 Too many connections` and no limit pause. Requests that were waiting on the old pool follow the new settings, and the warm connections (`min_connections`) are opened again once the old sockets have closed.

## Network / proxy

An optional process-wide **SOCKS5 outbound proxy** covers NNTP, indexer HTTP, Watchtower list and metadata requests **and NZB fetches** (`mode=addurl` from the SAB API and add-by-URL), with a bypass list:

- UI: **Settings → System → Network** (`proxy.socks5`, `proxy.socks5_bypass`)
- env: `INFINIDYSK__PROXY__SOCKS5` / `INFINIDYSK__PROXY__SOCKS5_BYPASS`

Use `socks5h://` for remote DNS resolution at the proxy. Local/private destinations follow the built-in bypass rules unless you add more.

## rclone mount integration

If an external **rclone** mount serves the WebDAV root, neodysk can tell rclone's RC server to forget cached directory listings (`vfs/forget`) whenever they change, so new and removed entries show up before rclone's own cache time expires. Best effort: rclone's cache time stays the fallback. Configure via `rclone_rc.*` (applies after a restart; env: `INFINIDYSK__RCLONE_RC__…`):

- `rclone_rc.enabled` (default off)
- `rclone_rc.url` — the RC server's base URL; `https://`, or `http://` on loopback, without credentials
- `rclone_rc.fs` — the mounted VFS as rclone names it (e.g. `library:`); empty when it serves one
- `rclone_rc.user` / `rclone_rc.password` — RC authentication

## NZB fetch allowlist

Two more settings narrow where the server itself may fetch NZBs from: `mode=addurl` on the SAB API, queue-from-URL, the NZB preview by URL **and the download links indexers return in search results** (Play, preflight, Watchtower and the search NZB proxy). A link to the own host of an enabled indexer is allowed even when private addresses are off (everywhere except `mode=addurl`, which gets no exception), so a LAN indexer keeps working; a link to any other host, and every redirect off that host, follows the rules below. When an indexer or its download goes through a proxy (the per-indexer proxy or the SOCKS5 proxy), the proxy resolves host names, so only literal addresses are checked; host names are checked when neodysk resolves them itself.

- **Only fetch NZBs from allowed hosts** (`network.fetch_allowlist_enabled`, off by default): while on, a fetch whose host is not on the allowlist is refused, and the job lands in history as failed with that reason.
- **Allowed NZB hosts** (`network.fetch_allow_hosts`): one bare host name per entry, such as `indexer.example.com`. A pasted `https://host:9696/api` is saved as `host`, because only the host counts — scheme, port and path do not matter.

The hosts of every **enabled** indexer are always on the allowlist. They are computed live and shown read-only in the panel, so disabling or deleting an indexer takes its host off at once; nothing indexer-derived is stored. Redirects are checked on every hop, so a listed host cannot bounce a fetch to an unlisted one.

The allowlist only narrows the address rules from [Security and responsible use](Security-and-Responsible-Use): link-local and cloud-metadata addresses stay blocked, and loopback/private hosts still need **Fetch NZBs from local addresses** (`network.fetch_allow_private`), except the own host of an enabled indexer as described above. Webhook URLs are not affected. env: `INFINIDYSK__NETWORK__FETCH_ALLOWLIST_ENABLED` / `INFINIDYSK__NETWORK__FETCH_ALLOW_HOSTS`.

## Network limits

A provider's **Connections** is the limit of your plan with it. Entries with the same username and the same catalog profile or hostname log in to one account, so they share one limit: the highest one stated among them, disabled entries included. State the plan's full limit in each of them; an entry with a lower number still keeps to its own. When the account is full, an entry without a connection gets one that another entry gives up, an idle one if there is any; when none can be spared, its requests go to the next provider. **Test connection** counts too.

Two global caps sit on top of the per-provider limits, in **Settings → Platform → Performance**:

- **Download speed limit** (`network.download_limit_mb_per_s`, in MB/s decimal): caps the combined download speed from all providers together, shared by the FUSE mount and WebDAV. While the limit is active, prefetch and background work (imports, health checks, repair) are throttled before active playback reads. Serving files to players is not limited. env: `INFINIDYSK__NETWORK__DOWNLOAD_LIMIT_MB_PER_S`
- **Total provider connections** (`network.max_connections`): caps the connections to all Usenet providers together; each provider's own connection limit still applies on top, and playback keeps a slot ahead of background work. env: `INFINIDYSK__NETWORK__MAX_CONNECTIONS`

## Memory budget

At startup and on every settings save neodysk compares the working set the settings ask for — **Read-ahead memory, all files** (`performance.read_ahead_memory_mb`), the memory cache, the metadata cache, plus a fixed 256 MB process baseline — against 85 % of the memory limit it detects. The limit is the tightest finite cgroup v2 `memory.max` on the way up from neodysk's own cgroup to the visible mount root, or the host's `MemTotal` from `/proc/meminfo` when no cgroup cap is lower; without cgroup v2 (cgroup v1, a non-Linux host) host memory is the limit and only container-level limits are missed.

Above 85 % one warning is logged (at most one per start and per save) naming the estimate, the detected limit and whether a container limit or host memory is the tighter one, and recommends the highest-performance preset that would fit — `max_playback`, `balanced` or `low_resources`. Nothing is changed automatically. Being over the limit does not stop playback, but the kernel may OOM-kill the process under load, so lower the read-ahead memory or the memory cache, or raise the container's memory limit. See [Troubleshooting](Troubleshooting#memory).

## Settings recommendations

**Recommendations** is a page of its own in the sidebar, between **System** and **Settings**. A server-side analyzer (`GET /api/v1/settings/recommendations`) checks the saved settings against best practices and reports each finding with a stable rule id and the exact change that would apply it:

- **Setup** (first-run checks): a provider is configured, every provider can connect (read from the live connection state, no new login), an indexer is configured, the disk cache folder is writable (only while the disk cache is on), the addon URL is set (once a profile exists) and a search profile exists. A passing check stays on the page as **Done**; a missing one is a warning. With an Arr instance configured, a missing indexer or search profile is not reported: Arr-only use needs neither.
- **Security**: an empty SAB API key, admin API key or WebDAV password, sign-in turned off, and password sign-in turned off while no SSO is set up.
- **Providers**: a quota that is 90 % used or more, TLS off (the fix also moves port 119 to 563), a very deep pipeline, a single provider, and all providers on one backbone or one priority.
- **Performance**: the estimated memory use is above the host or container limit (the fix switches the preset), per-provider connection counts far above the default, and a missing or oversized total connection cap. While a provider is itself over the limit the cap waits, so applying one row never leaves another stale.
- recommended-but-off toggles (for example clearing Arr queue entries that can never be imported, or probing STRM imports with ffprobe),
- numeric settings outside a curated range (`LIMITS` in the analyzer: for example `queue.concurrency` above 10, `webdav.idle_timeout_seconds` below 60 or `warden.quorum` below 2), with the default offered back. A setting that is not in the table never gets a finding, and a lowered value inside its range is left alone.

Findings are grouped by area, warnings first. Each one carries a reason, a link to the setting it concerns and a button that names its action (**Enable**, **Reset to default** or **Apply**); when the server refuses a change, its message is shown. **Check again** reruns the analysis and the page shows when it last ran. Each finding shows a before → after preview of what it changes, and the toast after applying it has **Undo**, which saves the old values back. **Apply N safe changes** applies every open finding that only restores a default or switches on a recommended option in one revision-checked `PATCH`. **Ignore** and **Snooze 7 days** (stored on the server, `POST /api/v1/settings/recommendations/ignore`) keep a finding listed but out of the count until **Bring back** (`…/unignore`). `GET /api/v1/settings/recommendations?severity=warning` (or `info`) returns only that severity. A new warning also sends a `recommendation.warning` [notification](Notifications#new-recommendation-warnings). Every finding has a stable `key` (the rule id plus the provider or setting it is about).

The analyzer only reports; it never changes config by itself. The button sends the change through the same revision-checked settings save as the settings page (`PATCH /api/v1/settings`), so applying is always a deliberate click and a stale page is refused instead of overwriting newer changes. A default or automatic value never produces a recommendation.

The findings stay off the settings themselves: the **Settings** page keeps only its own sections and carries a small **Recommendations** button in its header with the number of open findings, and the sidebar entry carries the same count, toned as a warning while at least one finding is a warning. Passing checks are not counted. An empty page says that every checked setting matches the best practice.

## Notifications

Outbound notifications for health, repair, watchtower and import events are configured in **Settings → Extras → Notifications** as a list of webhooks (`notifications.webhooks[]`). Each webhook has a name, URL, format, enable toggle, subscribed events (empty = all except `queue.import.completed`) and an optional secret.

- **Formats**: `generic` (JSON `{event, title, message, timestamp, item?}`), `gotify` (`{title, message, priority}`), `ntfy` (plain text with `Title`), `discord`, `slack`, `telegram` and `pushover` (see [Notifications](Notifications)); `recipient` holds the Telegram chat id or Pushover user key, the URL of `discord`/`slack`/`telegram` and the Pushover user key are treated as secrets
- **Events**: `health.failed`, `health.repaired`, `par2.repair.succeeded`, `par2.repair.failed`, `watchtower.found`, `watchtower.grab.failed`, `queue.import.failed`, `queue.forwarded`, `queue.import.completed`, `media.scan.failed`, `provider.unreachable`, `provider.recovered`, `takedown`, `write.rejected`, `recommendation.warning`, `backup.remote.failed`, `ip.blocked`, `ip.unblocked`, `login.new_device`
- **Secret**: signs generic payloads as `X-Signature: sha256=HMAC(secret, body)`; for ntfy sent as `Authorization: Bearer`, for Pushover it is the application token. Never included in payloads or logs; payloads carry job/file ids only.
- **Delivery**: best-effort, 3 attempts with backoff, never blocks playback or repair; the last attempt per webhook is shown in the UI with a test button. Webhook URLs follow the same SSRF rules as NZB fetches: link-local/cloud-metadata always refused, private/loopback only with `network.fetch_allow_private` (**Settings → System → Network**). The NZB-fetch allowlist does not apply to webhook hosts.
- **Media servers** (`notifications.media_servers[]`): Plex, Jellyfin or Emby servers (`{id, name, type: plex|jellyfin|emby, url, token, scan_mode: full|paths, path_map: [{from, to}]}`, empty by default) asked to rescan after an import completes: `full` (default) rescans everything, at most once per server in 10 minutes; `paths` refreshes only the imported folders, within 30 seconds, with `path_map` rewriting our folder prefixes to the ones the server sees. The token is a secret (masked in the API). See [Notifications → Media server scans](Notifications#media-server-scans). env: `INFINIDYSK__NOTIFICATIONS__MEDIA_SERVERS` (whole list as JSON).
- env: `INFINIDYSK__NOTIFICATIONS__WEBHOOKS` (whole list as JSON), e.g. `INFINIDYSK__NOTIFICATIONS__WEBHOOKS=[{"id":"...","url":"https://...","format":"gotify","enabled":true,"events":[],"secret":""}]`

## Access, accounts and WebDAV

Accounts have **roles** (Settings → System → Access): `admin` (full access, the default for existing accounts after upgrading) **user** (read routes, plus an allow-list of writes: add, pause and delete queue entries, `POST /api/v1/queue/from-url`, re-check and replace files, PAR2 verify and repair, retry a failed download, pin and unpin; 403 on every other mutating route and on `/api/v1/settings/keys/`) and **read-only** (200 on read routes, 403 on mutating routes and on `/api/v1/settings/keys/`). Deleting an account or changing its password ends its sessions fail-closed. The admin API key and the local-network sign-in bypass stay admin-only; SAB API auth is unchanged. SSO role mapping: `auth.oidc.role_claim` + `auth.oidc.admin_role` (+ optional `auth.oidc.user_role`) map a claim (string or list) to a role, failing closed to read-only when no mapping matches.

Media servers can use a dedicated **read-only WebDAV credential** (Settings → Platform → WebDAV): `webdav.read_only_user` / `webdav.read_only_password` (empty user = off). It may browse and stream but gets 403 on `PUT`/`DELETE`/`MKCOL`, with a body that says the share is read-only; every refused write also logs one warning and fires a `write.rejected` notification, at most once per path and client in 10 minutes. env: `INFINIDYSK__WEBDAV__READ_ONLY_USER` / `INFINIDYSK__WEBDAV__READ_ONLY_PASSWORD`.

On the mount, embedded subtitle tracks of MKV/WebM videos are exposed as virtual sibling files next to the video (`Movie.de.srt`, `Movie.en.forced.srt`), and sidecar sub files are served as the separate files they are — so Plex/Jellyfin/Infuse find subtitles during a library scan without downloading the video. Disable with `library.subtitles` (default on, env `INFINIDYSK__LIBRARY__SUBTITLES`). An extracted track is stored under `performance.disk_cache_dir`/`subtitles` (about 100 KB per track, oldest dropped beyond 512 MB), so the first read of a track may answer `503` with `Retry-After` after 5 s while the rest of the video is demuxed in the background and every later read is instant, with a length, `Range` and `HEAD` support.

## Indexers

Indexers (Newznab, or Prowlarr via pull-sync) are managed in **Settings → Extras → Indexers**. Each entry has a name, URL and API key; the settings document (`/api/v1/settings`) additionally carries `indexers.indexers[].skipTlsVerification` (off by default). That flag disables TLS certificate validation for the indexer — a documented [accepted risk](https://github.com/DemianosHB/neodysk/blob/rust/SECURITY.md#accepted-risks) meant only for self-signed indexers on a trusted LAN. When an indexer with an API key has the flag on, the settings page shows a warning and every request to that indexer logs a warning.

## Health rules per category

**Settings → Automation → Health monitoring → Rules per category** (`health.categories`) lets one category check and repair its files its own way, such as keeping rare audiobooks that the global settings would replace or delete. The category is the folder under `/content`, the one the release was downloaded into. A category without a rule, and every field a rule leaves empty, follows the global settings. The Health page marks files of a category with its own rule.

| Field | What it does |
|---|---|
| `category` | The category name, compared without case. |
| `auto_repair` | Off only reports: nothing is replaced, repaired or deleted, and the file moves to **Needs action** until you decide. |
| `unowned_action` | What happens to a broken file no Arr imported: `delete` or `action_needed`. |
| `par2_repair` | `false` turns PAR2 repair off. A rule cannot turn it on. |
| `check_percent` | Share of segments a check reads, 5 to 100. |
| `recheck_days` | Days between checks of a healthy file, instead of by the file's age. It applies from the next check. |

Whether routine checks run at all, the import check and the gap tolerance stay global. In the environment, use `INFINIDYSK__HEALTH__CATEGORIES` as JSON.

## PAR2 repair

PAR2 repair is off by default. Turn it on under **Settings → Automation → Health monitoring → Advanced settings** (`health.par2_repair`) and restart. It rebuilds damaged files from their PAR2 recovery data when no Arr replacement is found; read-ahead repair while streaming also needs it, plus `repair.readahead_enabled` (repair first, provider failover second; see [Features](Features)). Saved repair articles live in `repairs/` inside the config folder, capped at 4 GB. Limits are fixed: one repair runs at a time, with 256 MB working memory, 100 GB decoded source reads and one hour per attempt, and release sets up to 16 GB. A failed attempt retries after six hours, up to three attempts; an attempt cut short by a crash, or because the files changed under it, counts too, while a normal stop costs none. A repair that succeeded runs again for the same library file at most once every six hours, unless you ask for it. neodysk opens the repair folder before it reads from providers, so a folder it cannot use holds the job instead of downloading for nothing; files of other programs in that folder are left alone. A file found damaged beyond repair is not retried, and unsupported compression and missing passwords fail directly. Every reconstructed source passes full checksum verification before neodysk publishes it, and all sets of one job publish together.

How PAR2 repair fits in once it is on: replacement through the Arr comes first, and PAR2 repair is the fallback when no replacement is found; files that health checks find degraded are repaired before they fail. When a repair succeeds after a file was found broken, the file is checked again before the Arr is asked to replace it (a replacement you asked for, or one already under way, goes on). A broken file that no Arr imported and whose release ever had a PAR2 repair is never deleted: it moves to Needs action, also after you turn PAR2 repair off. The **Library health** page lists pending jobs (cancel them there) and the latest 20 results. **Explorer → file details** offers **Check availability** and **Repair with PAR2**, separately from **Repair via Arr**, and the Library health page's **Scan library** runs one availability pass over every file, with progress and a stop button.

When a queued download is imported again, every file with a saved repair of an article its NZB lists is checked as a whole against the PAR2 set the repair was computed from; a file that does not match fails. Saved repairs stay in use, and checked, after PAR2 repair is turned off; no new repair is started. While repair storage cannot be read, such an import waits and retries.

Availability checks use small NNTP `STAT` requests plus first, middle and last article body spot checks: they need no PAR2 proof and never download a whole file to hash it, so an "available" result does not prove every byte is intact. Availability and repair have separate workers, so a reconstruction does not block cheap checks; availability leaves provider connections free, yields when playback starts and resumes without spending an attempt. Playback always keeps priority over repair.

A new repair never removes a repair still in use to make room in `repairs/`: only files that no repair refers to any more are freed, and a batch that does not fit within the 4 GB limit is refused without an automatic retry. If it could fit in an empty store, the refusal also asks for a cleanup soon, so a later request can use the freed room. With the `par2-bucket` experiment, idle cleanup can also free local copies the bucket has verified. A saved SQLite copy (left after a switch to PostgreSQL or a restore undo) keeps the repairs it still references; neodysk only frees repairs no saved copy uses, and pauses cleanup when it cannot read such a copy. Health then shows which copy it is, why it could not be read and how to resolve it (Settings → System → Database or Settings → System → Backups where that screen manages the copy, otherwise by hand on disk); neodysk never deletes a saved copy on its own, and retries every minute while cleanup is paused. Repairs for articles an NZB omits need a saved PAR2 recovery-set identity and trusted byte ranges; repair recovers missing proofs from the original NZB when it can. Backups cover the repair data together with the database (see [Database](#database)); how saved 1.x repair data migrates is in [Upgrade from 1.x](Upgrade-from-1x).

Upgrading from a version where PAR2 repair was the `par2-repair` experiment keeps it on: a choice saved in Settings (or in a backup of it) moves to `health.par2_repair`. While `INFINIDYSK_EXPERIMENTS` or `INFINIDYSK__EXPERIMENTS` names `par2-repair`, it stays on and the switch is locked; set `INFINIDYSK__HEALTH__PAR2_REPAIR=true` and remove the old name. A variable for the whole section (`INFINIDYSK__HEALTH={…}`) replaces the saved choice, so include `"par2_repair": true` in it. After a downgrade, PAR2 repair is off if the settings were saved on the newer version.

## Experiments

Experimental features are toggled in **Settings → System → Experiments** and usually need a restart. All of them are off by default:

| Name | Title | What it does |
|---|---|---|
| `par2-bucket` | Keep PAR2 repairs in S3-compatible storage | Copies committed repairs to your own bucket |
| `weight-large` | Large articles use a whole connection | Articles of 2.1 MB or more count as a full connection's pipeline, so a deep pipeline cannot stack them on one connection. Matters most with a high pipeline depth. |

In detail: **Keep PAR2 repairs in S3-compatible storage** (`par2-bucket`; set up through the `par2_bucket` section in the [Settings reference](Settings-Reference) and the `/health/par2/bucket` API; committed repairs are copied to the bucket and read back, and a repair missing locally is read from the bucket; when the local repair store runs short of room, the least recently read local files whose bucket copy was just read back and verified are removed, the repair itself stays; **detach** (`POST /health/par2/bucket/detach`) restores every repair kept only in the bucket and then unbinds it, leaving the objects in the bucket; SQLite backups fetch bucket-only repairs from the bucket and embed them, so a backup is complete without the bucket (it fails if one cannot be fetched; see [Updates and backups](Updates-and-Backups)); **Settings → Automation → Health monitoring** shows the bucket section while the experiment is on (connection test, keys that are never shown again, pause or resume uploads, detach), the Library health page lists what the bucket references, a file's details show which of its repaired articles sit on disk, in the bucket or both, and Stats counts the bucket's transfers apart from provider traffic; neodysk never deletes objects in the bucket; with **Save recovery data** on, a repair also keeps the PAR2 set index and up to 16 recovery packets per set it read anyway, and a later repair of the same source reads them from the bucket before asking providers; if the bucket cannot be read when a repair needs that data, the job waits and retries with growing pauses instead of failing)).

**Deletions from file managers** (`webdav.client_delete`, **Settings → WebDAV → Advanced settings → Allow deletions**, off by default, applies after a restart) let a client delete a finished download under `/content/<category>/<job>` or a file in it, over WebDAV and on the `mount.fuse` mount, for example from Windows Explorer or the macOS Finder. The tree is read-only otherwise. The former `client-delete` experiment is now this setting: a saved opt-in moves over, and `INFINIDYSK_EXPERIMENTS` or `INFINIDYSK__EXPERIMENTS` naming it keeps deletes on and locked unless `INFINIDYSK__WEBDAV__CLIENT_DELETE` says otherwise. With the setting on:

- `/content` itself and the category folders stay read-only, and so does everything outside `/content`. On the FUSE mount this shows as `0o555` for `/content` and `0o775` for the categories and download folders below it, owned by `PUID`/`PGID`, so the kernel forwards `unlink` and `rmdir` only there.
- A FUSE `rmdir` is never recursive: it answers `ENOTEMPTY` while the folder still holds entries, so `rm -r` unlinks the files one by one and removes the empty folder last. A `rmdir` of a file answers `ENOTDIR`, an `unlink` of a folder `EISDIR`, and a refused delete `EACCES`.
- Categories an Arr downloads into are refused with `403`, including the category a download's history row names, so a renamed category cannot be used as a loophole. While an Arr has not answered its download-client check yet, a delete answers `503` with `Retry-After: 60` instead of guessing.
- A download an Arr imported is refused with `403`, and so is a file that is being streamed right now (`423 Locked`) until the reader lets go.
- Deletes are permanent. Deleting a job folder also removes its history entry; deleting its files one by one keeps the folder and the history entry until the folder itself goes.
- WebDAV must have a login (`webdav.password`): without one anyone who reaches the port could delete, so deletes are refused there. Saved WebDAV passwords are stored as an HMAC, not as text (see [Security](Security-and-Responsible-Use)): the settings page never shows them again, so a lost password is replaced by entering a new one. The FUSE mount is protected by the mount's own permissions (`PUID`/`PGID`).

**Releasing unused memory when idle** is no longer an experiment: on Linux the process returns unused heap pages to the OS once it has been idle for two minutes and the allocator overhead above its live allocations exceeds 64 MB, at most once every ten minutes. It keeps the segment cache and the metadata cache and logs the observed drop in MB; the history is in the support pack (see [Troubleshooting](Troubleshooting#memory)).

## Download history

Finished downloads keep a history entry (the history on the **Queue** page, the Arr download-client answers and the SAB history). **Keep history** in *Settings → Automation → Imports → Advanced settings* (`queue.history_retention_days`, 1 to 3650) sets how long an entry stays after its download finished; the default of 30 days matches earlier releases. The list offers 30 and 90 days, 1 year, **Never expire** and **Custom…**. **Never expire** stores `null` and keeps every entry, which is what a backlog you want to look at weeks later needs — the table then keeps growing.

Only the entry goes: the download files, the files the unlinked-file cleanup records and the handed-off pointers stay, so the "Files reported missing or damaged" and library sweeps keep working with pruned history. Saving a shorter period asks you to confirm it. A shorter window applies at the next daily cleanup run, which prunes in batches of 500 rows; the retry and suspension runs leave the history alone, because the unlinked-file sweep reads it to decide which files sit outside it. NZB retention (`queue.nzb_retention_days`) is a separate setting: it decides how long the NZB of a job nothing references anymore is kept.

**Remove unlinked files** looks at the library folders only and does not follow linked folders inside them. Before it removes anything, it checks where each Arr root folder leads. A root folder that is a link out of the library folders, leads nowhere, or whose library folder is missing stops the run with the reason (a dry run warns). Add the folder the link leads to as a library folder, or put the files inside one.

## Database

SQLite by default, PostgreSQL supported; the UI can move an existing SQLite install to PostgreSQL. After the switch, neodysk keeps the old file as `infinidysk.sqlite.pre-postgres`. Once PostgreSQL works for you, **Settings → System → Database** can delete that copy. The button is blocked while another SQLite file or journal sits in the config folder or `database.toml` does not match the running database. After the delete, a marker file (`infinidysk.sqlite.pre-postgres.retired`) makes neodysk refuse to start empty if `database.toml` is ever lost; restore it, or restore a SQLite database, to continue. Repairs that only the deleted copy referenced can then be cleaned up.

Built-in backup and restore covers **both** databases:

- **SQLite**: the backup job copies the database file as-is. With `maintenance.backup.passphrase` set, the copy is written as an `age` file (`<name>.sqlite.age`) and the plain file is removed; restore decrypts it before the usual check. The PostgreSQL dump is encrypted the same way (`<name>.sql.age`); the `.repairs` folder beside it stays plain.
- **PostgreSQL**: the backup job runs `pg_dump` (the image ships `postgresql-client`) and keeps each dump together with a copy of the `repairs/` folder as a matched pair (`<name>.sql` + `<name>.repairs`), stamped and rotated like SQLite backups. Restore verifies dump and repairs pair, dumps the current database to an undo copy before opening it, loads the backup with `psql --single-transaction`, and swaps the matching `repairs/` folder back; undo reloads the undo copy. The maintenance window schedules PostgreSQL backups like SQLite ones, and the settings panel shows them with a Database column and a pg_dump on/off switch (`maintenance.backup.postgres`, env `INFINIDYSK__MAINTENANCE__BACKUP__POSTGRES`). Missing `pg_dump`/`psql` or a dump/repairs mismatch shows one clear reason plus the next step in the UI.

Missing repair bytes after a restore keep the existing health-recheck semantics: affected files go back to health checks.

**Compact database** reports reclaimable and required sizes in decimal units such as `3.5 GB`, rather than truncating everything to MB. When a folder lacks room for SQLite's `VACUUM` copy, the message says how much more space to free, rounded up so freeing the stated amount is sufficient.

## Reference

- Every setting with its default and environment variable: [Settings reference](Settings-Reference)
- Upstream settings reference: [infinidysk.com/v2/reference/settings](https://www.infinidysk.com/v2/reference/settings/)
- Provider docs: [infinidysk.com/v2/install/providers](https://www.infinidysk.com/v2/install/providers/)