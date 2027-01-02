# API reference

neodysk serves three HTTP surfaces on port `3000`, plus the adapter routes. The machine-readable schema of the JSON API lives at `GET /api/v1/openapi.json` — this page is the overview; treat the schema as the source of truth for parameters. Set `INFINIDYSK_API_DOCS=true` to serve an interactive API browser at `/api/v1/docs` (off by default).

## Authentication

- **UI session** — what the web UI uses (login, `Secure` cookies).
- **Admin API key** — `Authorization: Bearer <key>` or `X-Api-Key`; shown under Settings → System → Access. Full access; treat it like a password.
- For monitoring clients such as Home Assistant, `GET /api/v1/monitoring` is a small payload with a stable, versioned shape: [Monitoring API](Monitoring-API).
- **SABnzbd API key** — what Arr apps use, shown under Settings → Automation → Download client; also accepted as `?apikey=` or `X-Api-Key` on the adapter routes.
- **Profile tokens** — the secret inside the addon and adapter URLs (`/adapters/…`). Treat them like passwords ([Accounts and access](Accounts-and-Access)).

An unknown path under `/api/v1` never reaches `WebDAV`: without credentials it answers a JSON `401` (`{"error":"not signed in"}`), with admin credentials a JSON `404` (`{"error":"not found"}`), for every HTTP method. Neither answer carries a `WWW-Authenticate` challenge.

## Download client (SABnzbd-compatible)

| Route | Purpose |
|---|---|
| `/api?mode=…` | The SABnzbd API the Arrs talk to (queue, history, addurl/addfile, categories, provider statistics, warnings) |
| `/sabnzbd/api?mode=…` | The same API under SABnzbd's default URL base |

`mode=addfile` and `POST /api/v1/queue` take one NZB, a gzip or bzip2 one, or a ZIP, RAR or 7z archive holding NZBs: every `.nzb` member becomes its own job, named after the member, and the answer carries one entry per queued job (`nzo_ids` for the SAB route, `ids` for the admin route). A member that does not parse is recorded as failed in the history and listed separately in the admin answer's `rejected`, never among the queued `ids`. An upload that stops part-way after queuing some NZBs keeps those ids in the answer and carries the reason in the admin answer's `error` (and in the SAB answer's `error` beside its `nzo_ids`); one NZB that health asked an Arr to replace answers its id, as before archives were accepted.

`mode=server_stats` answers bytes per provider for today, this week (from Monday) and this month,
counted like SABnzbd in the server's local time (`TZ`; a container without it runs in UTC), with
an all-time `total` and per-day bytes and article counts for the last 30 days, all from the
metrics history, and `mode=warnings` the newest health, repair, import and provider events
(see [Notifications](Notifications)). Set `INFINIDYSK_API_DOCS=true` and open `/api/v1/docs` for
the field-by-field reference of every mode.

See [Connect Arr apps](Connect-Arr-Apps).

## Admin JSON API (`/api/v1/…`)

| Group | Routes |
|---|---|
| Status & system | `/status`, `/overview`, `/restart`, `/support-pack`, `/release-notes`, `/openapi.json`, `/events`, `/live`, `/catalog` |
| Auth & users | `/auth`, `/auth/login`, `/auth/login/passkey/start`, `/auth/login/passkey/finish`, `/auth/login/totp`, `/auth/logout`, `/auth/passkeys`, `/auth/passkeys/register/start`, `/auth/passkeys/register/finish`, `/auth/passkeys/{id}`, `/auth/password`, `/auth/setup`, `/auth/totp`, `/auth/totp/setup`, `/auth/totp/confirm`, `/auth/users`, `/auth/users/{username}`, `/auth/users/{username}/totp`, `/security/ip-blocks`, `/security/ip-blocks/{address}` |
| Settings | `/settings` (GET/PATCH), `/settings/recommendations` (GET, optional `?severity=warning` or `info`), `/settings/recommendations/ignore`, `/settings/recommendations/unignore`, `/settings/checklist` (GET, the getting-started list), `/settings/keys/{name}` |
| Files & pinning | `/files`, `/files/{id}`, `/files/{id}/pin` (POST/DELETE), `/files/{id}/pin-folder` (POST/DELETE), `/files/{id}/analyze`, `/files/{id}/check`, `/files/{id}/verify`, `/files/{id}/repair`, `/files/{id}/par2` (jobs, plus where the file's repaired articles are kept: on disk, in the bucket or both), `/files/{id}/removal`, `/files/{id}/reads`, `/files/{id}/nzb` |
| Queue & history | `/queue`, `/queue/{id}`, `/queue/actions` (POST: `retry`, `pause`, `resume` or `remove_queued` for up to 1000 ids, answered per id), `/queue/from-url`, `/queue/paused`, `/queue/forward-deletes`, `/queue/{id}/paused`, `/queue/{id}/nzb`, `/history`, `/history/plays`, `/history/remove` (POST, admin: up to 1000 ids), `/history/{id}`, `/history/{id}/retry`, `/history/{id}/nzb` |
| Health | `/health`, `/health/summary`, `/health/action-needed`, `/health/action-needed/ids`, `/health/rejected`, `/health/par2` (jobs, local repair storage, referenced bucket storage), `/health/par2/bucket` (status), `/health/par2/bucket/uploads` (pause or resume), `/health/par2/bucket/check` (connection test; needs the `par2-bucket` experiment), `/health/par2/bucket/estimate` (what uploads, detaching and backups would move, from the local catalog alone; works without the experiment), `/health/par2/bucket/detach` (POST; brings repairs kept only in the bucket back to disk, then unbinds it; `expand_repairs=true` lets local storage grow past its normal size; objects in the bucket are never deleted), `/health/par2-jobs/{id}`, `/health/schedule`, `/health/scan` (GET/POST/DELETE) |
| Library & links | `/library`, `/library/preview`, `/library/check`, `/library/confirm`, `/library/cancel`, `/library/keys/revoke`, `/library/legacy/stop`, `/library/altmount/paths/stop`, `/library/altmount/strm/stop`, `/library/decypharr/paths/stop` (POST; stops accepting imported Decypharr symlinks and retires their rollback mappings), `/library/decypharr/strm/stop` (POST; stops accepting signed Decypharr STRM links), `/links` |
| Arr | `/arr/status`, `/arr/test`, `/arr/{id}/download-client` (POST, admin), `/arr/{id}/webhook` (POST; the address neodysk registers in the Arr for its events), `/arr/discover`, `/arr/reconcile`, `/arr/reconcile/{instance}/{at}`, `/arr/reconcile/{instance}/{at}/confirm`, `/arr/queue/remove-unimportable` |
| Providers | `/providers/status`, `/providers/check` (answers `error`, a sentence with a next step, and `detail`, the system's own words where they differ), `/providers/{id}/speed-test`, `/providers/{id}/tune-connections`, `/providers/{id}/retry`, `/providers/{id}/usage/reset`, `/providers/tune-pipeline`, `/provider-tests`, `/provider-tests/{id}`, `/provider-usage` |
| Backups & database | `/backups`, `/backups/{name}`, `/backups/{name}/file`, `/backups/{name}/restore`, `/backups/{name}/verify`, `/backups/upload`, `/backups/remote/test` (POST; uploads and removes a probe file using the saved off-site settings), `/backups/undo`, `/backups/last-restore`, `/backups/legacy`, `/database`, `/database/check`, `/database/cutover`, `/database/migration`, `/database/rollback/{revision}` (DELETE) |
| Maintenance | `/maintenance`, `/maintenance/{job}/run`, `/maintenance/cancel`, `/maintenance/{job}/report`, `/maintenance/{job}/report/confirm`, `/maintenance/{job}/report/search` |
| HTTPS certificate | `/tls`, `/tls/certificate` |
| Indexer feeds | `/feeds`, `/feeds/matches`, `/feeds/{guid}/enqueue` |
| Watchlists | `/watchlists`, `/watchlists/test` (POST), `/watchlists/seerr-users` (POST), `/watchlists/{id}/run`, `/watchlists/{id}/items`, `/watchlists/{id}/retry`, `/watchlists/{id}/decline` (POST), `/watchlists/{id}/connect` (POST, DELETE), `/watchlists/{id}/connect/poll`; `/watchlists/{id}/hook` (Overseerr/Jellyseerr webhook, token instead of the admin key) |
| Addon access tokens | `/addon/tokens` (GET list, POST create; the secret is returned once), `/addon/tokens/{id}/revoke`, `/addon/tokens/{id}` (PUT `{"label", "max_streams", "max_mb_per_sec", "monthly_gb", "expires_at"}`, 0 or omitted meaning no limit; DELETE); scrobble logins of a token (#1381), `{service}` being `trakt`, `simkl` or `mdblist`: `/addon/tokens/{id}/{service}/connect` and `/connect/poll` (POST, Trakt and Simkl), `/addon/tokens/{id}/mdblist/key` (POST `{"api_key"}`), `/addon/tokens/{id}/{service}` (PUT `{"enabled"}`, DELETE) |
| NNTP tokens | `/nntp/tokens`, `/nntp/tokens/{id}`, `/nntp/tokens/{id}/revoke` |
| Notifications | `/notifications`, `/notifications/test`, `/notifications/media-servers/test` |
| Sessions, traces, reads | `/sessions`, `/sessions/{id}`, `/playback` (who is watching now, as the configured Plex, Jellyfin and Emby servers report it), `/cold-starts`, `/traces`, `/traces/{id}`, `/traces/{id}/export`, `/reads`, `/tracing`, `/logs`, `/performance` |
| Title search | `/titles` (GET `q`, optional `language`), `/titles/releases` (GET `kind`, `id`, `profile`, and `season`/`episode` for a series; the releases the addon would list), `/titles/poster/{file}`; needs `search.tmdb_api_key` (else 409) |
| NZB tools | `/nzb/preview`, `/nzb/inspect` |
| Upgrade (1.x import) | `/upgrade/status`, `/upgrade/report`, `/upgrade/report/seen`, `/upgrade/retry`, `/upgrade/leftovers`, `/upgrade/leftovers/scan`, `/upgrade/leftovers/dismiss` |

(All prefixed with `/api/v1`.)

`POST /providers/{id}/speed-test` takes a JSON body with `budget_bytes` and the `revision` of the preview returned by `GET /provider-tests`; `allow_block` and `ignore_download_limit` are optional and default to false. Because the test measures on the production workers, whose connections carry the shared download limiter, `ignore_download_limit: true` is refused with a budget error. `DELETE /provider-tests/{id}` stops only that job, while `DELETE /provider-tests` stops the current one.

`GET /health/summary` answers `{ "states": [...], "adhoc": {...} }`: library files per health
state, plus the direct-play reads, which are not library files and so have no health state of
their own ([Direct play and failover](Direct-play-and-failover) → Health and visibility).

`POST /indexers/test` takes an indexer entry as the settings document stores it and answers `{ "outcome", "reachable", "keyAccepted", "detail" }`, where `outcome` is `ok`, `unreachable`, `timed_out`, `key_refused`, `not_newznab` or `failed`. A masked `apiKey` is resolved from the saved indexer of the same name. It saves nothing, and `detail` never carries the key or the address.

## Fork routes (API-key gated)

| Route | Purpose |
|---|---|
| `/api/search-indexers` | Search the configured indexers: `q`, `limit` (100, at most 500), optional `profile` (token: only its indexers, exclusions and order; unknown: 400) and `quality=1` (adds `resolution`) |
| `/api/search/{token}/lookup`, `/api/search/{token}/nzb/{file}`, `/api/search/{token}/play/{file}` | Profile-token search, NZB and play routes |
| `/api/get-watchtower`, `/api/watchtower-mutate`, `/api/watchtower-discover-catalogs` | Watchtower list and sources ([Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight)) |
| `/api/get-warden`, `/api/warden-import`, `/api/warden-export`, `/api/warden-sources`, `/api/warden-source-add`, `/api/warden-source-remove`, `/api/warden-source-update`, `/api/warden-sources-import`, `/api/warden-sources-export` | Warden dead-release list and sources |
| `/api/get-watchdog-entries`, `/api/clear-watchdog-entries` | Watchdog play log |
| `/api/prowlarr-sync` | Pull indexers and profiles from Prowlarr |

## Adapter routes (profile token)

| Route | Purpose |
|---|---|
| `/adapters/addon/{token}/manifest.json` | Stremio addon manifest |
| `/adapters/addon/{token}/stream/{type}/{id}.json` | Stream list |
| `/adapters/addon/{token}/catalog/{type}/{file}` | Searchable catalog |
| `/adapters/addon/{token}/subtitles/{type}/{id}.json` | Subtitle list |
| `/adapters/addon/{token}/play/{file}` | Direct play stream (`{nzbToken}.{container}`, the release's own container or `.mkv`, or `{nzbToken}/<name>` for a sidecar subtitle of the same release) |
| `/adapters/addon/{token}/configure`, `/configure/profiles`, `/configure/selection` | Configure page (pick a profile while installing) |
| `/adapters/addon/{token}/failover_order` | The failover order of the installation |
| `/adapters/newznab/{token}/api` | Newznab adapter for Prowlarr |

See [Stremio addons](Stremio-Addons) for the behavior behind them.

## Files and health probe

| Route | Purpose |
|---|---|
| `/` , `/content`, `/nzbs`, `/completed-symlinks`, `/.ids` | The virtual library over WebDAV ([WebDAV-only operation](WebDAV-Only)) |
| `/view/{path}` | One file as an HTTP stream with `Range` support (GET, HEAD) |
| `/healthz` | Container health probe: `status` and the state of the mount. Always at the root, also with a [URL base](Remote-Access) |

## Metrics

`GET /metrics` — Prometheus text format, off by default (`metrics.prometheus`), admin API key as bearer token. See [Metrics and dashboards](Metrics-and-Dashboards).
