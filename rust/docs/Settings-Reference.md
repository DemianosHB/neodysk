# Settings reference

Every setting of the settings document (`GET /api/v1/settings`), with its default and the environment variable that sets it. The **Settings** page edits all of them; this page is for scripts, compose files and looking a key up. How the layers work (UI, stored value, environment): [Configuration → Environment variables](Configuration#environment-variables).

The search box on the Settings page finds single settings by name, by everyday words (password, umask, timeout, 2FA) and by the key in this table, and jumps to the field. It also finds maintenance jobs and the backup settings, lists whole-word matches first, shows why a result was found when its name does not say so, and opens with Ctrl+K (⌘K on a Mac). Settings most people never change are behind **Advanced settings** on their page; a closed section says how many of them differ from the default.

How to read the tables:

- **Key** is the name in the settings document. Some sections (`play`, `watchtower`, `preflight`, `indexers`, `archives`, `grab`, `warden`, `search`, `profiles`) use camelCase there; the other sections use snake_case.
- **Environment variable** always uses snake_case in upper case: `INFINIDYSK__<SECTION>__<KEY>`. A variable wins over the stored value for the key it sets. Lists and objects take a JSON value, for example `INFINIDYSK__SAB__CATEGORIES='["tv","movies"]'`.
- **Default** *Unset* means the value is derived: the `performance.*` values follow `performance.preset`, the others fall back to the built-in limit named in *What it does*.
- Providers, Arr instances and experiments are lists edited on their own pages and are not repeated here: [Configuration → Providers](Configuration#providers), [Connect Arr apps](Connect-Arr-Apps), [Configuration → Experiments](Configuration#experiments).
- Secret values (API keys, passwords) are masked in the settings document and in support packs ([Security and responsible use](Security-and-Responsible-Use)).

This page is generated from the settings code (`crates/config`, `crates/settings`) and its defaults; when a setting is added or changes its default, update the row in the same PR.

## `sab`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `sab.api_key` | Empty | `INFINIDYSK__SAB__API_KEY` | The SABnzbd API key the Arr apps and other SAB clients use. | [Stremio Addons](Stremio-Addons) |
| `sab.unread_api_key` | Empty | `INFINIDYSK__SAB__UNREAD_API_KEY` | Optional, distinct key for clients that opt their URL submissions into unread cleanup. |  |
| `sab.categories` | `["audio", "software", "tv", "movies"]` | `INFINIDYSK__SAB__CATEGORIES` | The download categories the SAB API offers. |  |
| `sab.manual_category` | `uncategorized` | `INFINIDYSK__SAB__MANUAL_CATEGORY` | Category for NZBs submitted without one, or with `*`. |  |

## `sab_fallback`

Forwards NZBs the streaming import cannot handle to another SABnzbd ([Everyday usage → Forward unstreamable NZBs](Everyday-Usage#forward-unstreamable-nzbs-to-another-sabnzbd)). Forwarding is on only while `url`, `api_key`, both folders and at least one category are set.

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `sab_fallback.url` | Empty | `INFINIDYSK__SAB_FALLBACK__URL` | Base address of the external SABnzbd, for example `http://sabnzbd:8080`. Empty turns forwarding off. | [Everyday usage](Everyday-Usage#forward-unstreamable-nzbs-to-another-sabnzbd) |
| `sab_fallback.api_key` | Empty | `INFINIDYSK__SAB_FALLBACK__API_KEY` | The external SABnzbd's API key. Masked like the other secrets. |  |
| `sab_fallback.categories` | `[]` | `INFINIDYSK__SAB_FALLBACK__CATEGORIES` | Categories whose unstreamable NZBs are forwarded; each must also be in `sab.categories`. The NZB goes to the external SABnzbd under the same category. |  |
| `sab_fallback.completed_dir_remote` | Empty | `INFINIDYSK__SAB_FALLBACK__COMPLETED_DIR_REMOTE` | The external SABnzbd's completed folder as it reports it: the start of the `storage` path of a finished job. |  |
| `sab_fallback.completed_dir_local` | Empty | `INFINIDYSK__SAB_FALLBACK__COMPLETED_DIR_LOCAL` | The same folder as this host sees it (an absolute path). It is also served read-only under `/forwarded`. |  |
| `sab_fallback.poll_interval_s` | `30` | `INFINIDYSK__SAB_FALLBACK__POLL_INTERVAL_S` | Seconds between polls of the external SABnzbd, 10 to 300. | [Configuration](Configuration#settings-recommendations) |

## `feeds`

A list of indexer RSS/Atom feeds, watched per category ([Indexer feeds](Indexer-Feeds)). Edited on the **Feeds** page; at most 50 entries, none by default. Each entry:

| Key | Default | What it does |
|---|---|---|
| `feeds[].id` | Made by the server | Names the feed, so a save that sends the URL masked keeps the stored one. |
| `feeds[].category` | Required | One of the SAB categories. A release enqueued from the feed goes into it. |
| `feeds[].url` | Required | The http(s) address of the feed; it can carry the indexer's API key, so it is masked like the other secrets. |
| `feeds[].poll_interval_minutes` | `15` | Minutes between polls, 5–1440. |
| `feeds[].include_regex` | Empty | Only titles matching this regular expression are listed. Empty lists all. Case is ignored. |
| `feeds[].exclude_regex` | Empty | Titles matching this regular expression are never listed. |

## `watchlists`

A list of Trakt, Simkl, AniList, MDBList or Plex watchlists, or Overseerr/Jellyseerr instances, to watch ([Watchlists](Watchlists)). Edited on the **Watchlists** page; at most 10 entries, none by default. Each entry:

| Key | Default | Meaning |
|---|---|---|
| `watchlists[].id` | Made by the server | Names the watchlist, so a save that sends secrets masked keeps the stored ones. |
| `watchlists[].kind` | Required | `trakt`, `simkl`, `anilist`, `mdblist`, `plex` or `seerr` (Overseerr, Jellyseerr, Seerr). |
| `watchlists[].name` | Required | A label, 1–64 characters. |
| `watchlists[].profile_token` | Required | The [search profile](Search-and-Profiles) used to find releases. |
| `watchlists[].profile_token_4k` | Empty | `seerr`: the search profile for 4K requests. Empty skips 4K requests. It must be an existing profile and should differ from `profile_token`. |
| `watchlists[].seerr_user_profiles` | Empty | `seerr`: a list of `{ "user_id", "profile_token" }`. The requests of a mapped Overseerr/Jellyseerr user are searched with that profile; everyone else uses `profile_token`. A 4K request uses `profile_token_4k`. At most 100 users, one profile each; every profile must exist. |
| `watchlists[].decline_given_up` | `false` | `seerr`: decline a request in Overseerr/Jellyseerr once every title of it gave up for lack of a release. The requester sees the decline; it cannot be undone from neodysk. |
| `watchlists[].action` | `preflight` | `preflight` prepares the title; `enqueue` queues the best release. |
| `watchlists[].enabled` | `true` | Turns the watchlist on or off. |
| `watchlists[].poll_interval_minutes` | `30` | Minutes between runs, 15–1440. |
| `watchlists[].limit_per_run` | `20` | Titles handled per run, 1–100. |
| `watchlists[].category` | Empty | A SAB category; used only by `enqueue`. |
| `watchlists[].backlog` | `false` | Also handle the titles already on the list (`seerr`: the requests already approved) when it is first read. |
| `watchlists[].list` | Empty | Trakt: a list slug (empty for the watchlist). MDBList: `user/name` or id. AniList: the user name. |
| `watchlists[].trakt_client_id` | Empty | Client id of your own Trakt app. |
| `watchlists[].trakt_client_secret` | Empty | Client secret of your own Trakt app; masked like the other secrets. |
| `watchlists[].simkl_client_id` | Empty | Client id of your own Simkl app (AUTH V2). |
| `watchlists[].mdblist_api_key` | Empty | Your MDBList API key; masked like the other secrets. |
| `watchlists[].seerr_url` | Empty | `seerr`: the Overseerr/Jellyseerr address, `http://` or `https://` with the port. Required for `seerr`. |
| `watchlists[].seerr_api_key` | Empty | `seerr`: its API key; masked like the other secrets. Required for `seerr`. |
| `watchlists[].hook_token` | Made by the server | `seerr`: the token its webhook sends in the `Authorization` header; masked like the other secrets. Clearing it makes a new one. |

## `auth`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `auth.api_key` | Empty | `INFINIDYSK__AUTH__API_KEY` | `X-Api-Key` for scripts calling the admin API; separate from the SAB key. | [Stremio Addons](Stremio-Addons) |
| `auth.session_key` | Empty | `INFINIDYSK__AUTH__SESSION_KEY` | Signs UI session cookies; changing it logs everyone out. |  |
| `auth.mode` | `required` | `INFINIDYSK__AUTH__MODE` | Who must sign in to the web UI and admin API. `local` lets clients on loopback, private and link-local addresses skip sign-in; **in Docker, every container on the same bridge network counts as local** and gets admin access without a login, so pin `auth.local_networks` or keep `required`. |  |
| `auth.local_networks` | List (see UI) | `INFINIDYSK__AUTH__LOCAL_NETWORKS` | With `auth.mode = local`: the addresses or CIDR ranges that skip sign-in. Empty means every loopback, private and link-local address. |  |
| `auth.local_login` | On | `INFINIDYSK__AUTH__LOCAL_LOGIN` | Sign in with the admin username and password. Turning it off takes effect only while SSO is set up. |  |
| `auth.ip_block.enabled` | On | `INFINIDYSK__AUTH__IP_BLOCK__ENABLED` | Block an address after repeated failed sign-ins, across restarts. The second line after the sign-in throttle; see [Security and responsible use](Security-and-Responsible-Use). Failed sign-ins are logged either way. |  |
| `auth.ip_block.threshold` | `20` | `INFINIDYSK__AUTH__IP_BLOCK__THRESHOLD` | Failed sign-ins (web login, second-factor code, passkey, WebDAV Basic auth) from one address within `window_minutes` that block it. 1 to 10000. |  |
| `auth.ip_block.window_minutes` | `60` | `INFINIDYSK__AUTH__IP_BLOCK__WINDOW_MINUTES` | The window failures are counted in. 1 to 10080. |  |
| `auth.ip_block.duration_minutes` | `1440` | `INFINIDYSK__AUTH__IP_BLOCK__DURATION_MINUTES` | How long a block lasts. `0` blocks until an admin lifts it. |  |
| `auth.login_alert.enabled` | On | `INFINIDYSK__AUTH__LOGIN_ALERT__ENABLED` | Send the `login.new_device` [notification](Notifications) when an account signs in from an address or browser it has not used before ([Sign-in alerts](Accounts-and-Access#sign-in-alerts)). Off also stops remembering devices. |  |
| `auth.login_alert.known_ip_only` | Off | `INFINIDYSK__AUTH__LOGIN_ALERT__KNOWN_IP_ONLY` | Alert only for a new address, not for a new browser on a known address. |  |
| `auth.login_alert.admins_only` | On | `INFINIDYSK__AUTH__LOGIN_ALERT__ADMINS_ONLY` | Watch the admin account only. Off also watches the other accounts. |  |
| `auth.login_alert.min_interval_seconds` | `300` | `INFINIDYSK__AUTH__LOGIN_ALERT__MIN_INTERVAL_SECONDS` | At most one alert per account in this many seconds. 0 to 86400; `0` sends every alert. |  |
| `auth.oidc` | Object (see UI) | `INFINIDYSK__AUTH__OIDC` | Single sign-on through one OIDC provider. `role_claim` names the ID-token claim; its value `admin_role` signs in as admin and the optional `user_role` as a user (search, queue and fix content, no settings); anything else is read-only. | [Configuration](Configuration) |

## `webdav`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `webdav.user` | `admin` | `INFINIDYSK__WEBDAV__USER` | WebDAV login user name. |  |
| `webdav.password` | Empty | `INFINIDYSK__WEBDAV__PASSWORD` | WebDAV login password; stored as a keyed hash, never shown again. | [Configuration](Configuration) |
| `webdav.read_only_user` | Empty | `INFINIDYSK__WEBDAV__READ_ONLY_USER` | Second, read-only login accepted only on the `WebDAV` router: it may browse and stream but never `PUT`/`DELETE`. Empty user turns it off. | [Configuration](Configuration) |
| `webdav.read_only_password` | Empty | `INFINIDYSK__WEBDAV__READ_ONLY_PASSWORD` | Password of the read-only WebDAV login (stored as a keyed hash). | [Configuration](Configuration) |
| `webdav.hash_key` | Empty | `INFINIDYSK__WEBDAV__HASH_KEY` | Key of the HMAC the two passwords are stored as; made on first start. |  |
| `webdav.download_key` | Empty | `INFINIDYSK__WEBDAV__DOWNLOAD_KEY` | `downloadKey` that `/view` links must carry. |  |
| `webdav.idle_timeout_seconds` | `300` | `INFINIDYSK__WEBDAV__IDLE_TIMEOUT_SECONDS` | Seconds an HTTP response (`WebDAV`, `/view`, play streams) may go unconsumed before the connection closes and its read leaves the active reads; 0 disables. Must exceed how long a player may pause reading with a full buffer (mobile and web players buffer 60-180 s of low-bitrate video). v1 `usenet.streaming-write-timeout-seconds`. | [Troubleshooting](Troubleshooting) |
| `webdav.client_delete` | `false` | `INFINIDYSK__WEBDAV__CLIENT_DELETE` | Allow permanent deletes over `WebDAV` and FUSE in categories no Arr uses. Takes effect after a restart. | [Configuration](Configuration) |

## `rclone_rc`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `rclone_rc.enabled` | Off | `INFINIDYSK__RCLONE_RC__ENABLED` | Tell an external rclone mount to forget changed directory listings. | [Configuration](Configuration) |
| `rclone_rc.url` | Empty | `INFINIDYSK__RCLONE_RC__URL` | Base URL of the RC server: `https://`, or `http://` on loopback. | [Configuration](Configuration) |
| `rclone_rc.fs` | Empty | `INFINIDYSK__RCLONE_RC__FS` | The mounted VFS as rclone names it (e.g. `library:`); empty when it serves one. | [Configuration](Configuration) |
| `rclone_rc.user` | Empty | `INFINIDYSK__RCLONE_RC__USER` | Rclone RC user. | [Configuration](Configuration) |
| `rclone_rc.password` | Empty | `INFINIDYSK__RCLONE_RC__PASSWORD` | Rclone RC password. | [Configuration](Configuration) |

## `par2_bucket`

Needs the `par2-bucket` experiment ([Configuration → Experiments](Configuration#experiments)). Everything is off by default. The two keys are write-only: the API shows them as `********`, and a saved key is reused only for the destination (endpoint, bucket, region, prefix, addressing) and key ID it was saved for.

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `par2_bucket.enabled` | Off | `INFINIDYSK__PAR2_BUCKET__ENABLED` | Store verified PAR2 repairs in the bucket. | [Configuration](Configuration) |
| `par2_bucket.save_recovery` | Off | `INFINIDYSK__PAR2_BUCKET__SAVE_RECOVERY` | Also keep PAR2 recovery data that repair already read. Applies only while the bucket is on. | [Configuration](Configuration) |
| `par2_bucket.endpoint` | Empty | `INFINIDYSK__PAR2_BUCKET__ENDPOINT` | `https://` address of the S3-compatible service, without the bucket, a path, a login, a query or a fragment. | [Configuration](Configuration) |
| `par2_bucket.bucket` | Empty | `INFINIDYSK__PAR2_BUCKET__BUCKET` | Bucket name. | [Configuration](Configuration) |
| `par2_bucket.region` | `us-east-1` | `INFINIDYSK__PAR2_BUCKET__REGION` | The bucket's region; services without regions accept `us-east-1` or `auto`. | [Configuration](Configuration) |
| `par2_bucket.prefix` | `neodysk/` | `INFINIDYSK__PAR2_BUCKET__PREFIX` | Folder for this installation's objects. Give each writer its own. | [Configuration](Configuration) |
| `par2_bucket.path_style` | On | `INFINIDYSK__PAR2_BUCKET__PATH_STYLE` | Put the bucket in the path (`https://host/bucket/key`) instead of the host name. An IP address endpoint needs it. | [Configuration](Configuration) |
| `par2_bucket.access_key_id` | Empty | `INFINIDYSK__PAR2_BUCKET__ACCESS_KEY_ID` | Access key ID. | [Configuration](Configuration) |
| `par2_bucket.secret_access_key` | Empty | `INFINIDYSK__PAR2_BUCKET__SECRET_ACCESS_KEY` | Secret access key; never shown again. | [Configuration](Configuration) |

## `mount`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `mount.dir` | `/mnt/infinidysk` | `INFINIDYSK__MOUNT__DIR` | Where the tree is mounted, as Sonarr/Radarr see it; completed downloads are reported under `<dir>/completed-symlinks`. |  |
| `mount.fuse` | On | `INFINIDYSK__MOUNT__FUSE` | Serve the built-in FUSE mount at `dir`. Off leaves `dir` to an external mount, and is the WebDAV-only mode for hosts that cannot pass `/dev/fuse` into the container. | [Configuration](Configuration) · [WebDAV-only operation](WebDAV-Only) |
| `mount.epoch_times` | Off | `INFINIDYSK__MOUNT__EPOCH_TIMES` | Media files on the mount report 1970 dates, matching an rclone mount that used `--no-modtime`, so media servers that stored those dates do not rescan. |  |

## `performance`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `performance.preset` | `balanced` | `INFINIDYSK__PERFORMANCE__PRESET` | `balanced`, `max_playback` or `low_resources`; every performance value left unset follows it. |  |
| `performance.read_ahead_mb` | Unset | `INFINIDYSK__PERFORMANCE__READ_AHEAD_MB` | Bytes each open file fetches ahead of the reader. An explicit value keeps the window fixed; unset Balanced and Max playback values allow sustained direct reads of large articles to grow within the shared budget. | [Architecture](Architecture#read-ahead-window) |
| `performance.memory_cache_enabled` | Unset | `INFINIDYSK__PERFORMANCE__MEMORY_CACHE_ENABLED` | Keep recently fetched segments in memory. |  |
| `performance.memory_cache_mb` | Unset | `INFINIDYSK__PERFORMANCE__MEMORY_CACHE_MB` | Size of the memory segment cache. |  |
| `performance.meta_cache_mb` | Unset | `INFINIDYSK__PERFORMANCE__META_CACHE_MB` | Decoded metadata of recently opened files, so reopening skips the refetch. |  |
| `performance.disk_cache_enabled` | Unset | `INFINIDYSK__PERFORMANCE__DISK_CACHE_ENABLED` | Keep fetched segments on disk. |  |
| `performance.disk_cache_dir` | Unset | `INFINIDYSK__PERFORMANCE__DISK_CACHE_DIR` | Folder of the disk segment cache. | [Configuration](Configuration) |
| `performance.disk_cache_gb` | Unset | `INFINIDYSK__PERFORMANCE__DISK_CACHE_GB` | Size limit of the disk segment cache. |  |
| `performance.disk_cache_max_age_hours` | Unset | `INFINIDYSK__PERFORMANCE__DISK_CACHE_MAX_AGE_HOURS` | Segments older than this are evicted from the disk cache. |  |
| `performance.pin_cache_gb` | Unset | `INFINIDYSK__PERFORMANCE__PIN_CACHE_GB` | Bytes pinned files may hold in the disk cache; 0 for no separate limit. | [Features](Features) |
| `performance.read_ahead_memory_mb` | Unset | `INFINIDYSK__PERFORMANCE__READ_AHEAD_MEMORY_MB` | Decoded bytes all open files together may hold in flight. | [Configuration](Configuration) |
| `performance.read_ahead_hedges` | Unset | `INFINIDYSK__PERFORMANCE__READ_AHEAD_HEDGES` | Segments ahead of the reader whose stalled provider reply is raced by a second request; 0 turns the races off. |  |
| `performance.fuse_max_readahead_kb` | Unset | `INFINIDYSK__PERFORMANCE__FUSE_MAX_READAHEAD_KB` | Kernel read-ahead the FUSE mount asks for. |  |
| `performance.fuse_max_background` | Unset | `INFINIDYSK__PERFORMANCE__FUSE_MAX_BACKGROUND` | Background requests the kernel may queue on the FUSE mount. The preset default is 256 on Balanced, 128 on Max playback and 32 on Low resources; an explicit value overrides it. Applies after a restart. |  |

## `arr`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `arr.queue_management` | On | `INFINIDYSK__ARR__QUEUE_MANAGEMENT` | Clear downloads whose import is stuck for a known reason from the Arr queues. |  |
| `arr.remove_unimportable` | Off | `INFINIDYSK__ARR__REMOVE_UNIMPORTABLE` | Also clear downloads of an Arr queue the Arr will never import by itself, such as a release it cannot match to an item; these are removed without a blocklist. | [Features](Features) |

## `health`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `health.enabled` | On | `INFINIDYSK__HEALTH__ENABLED` | Run routine checks. Rechecks, playback reports and repairs run regardless. |  |
| `health.check_percent` | `5` | `INFINIDYSK__HEALTH__CHECK_PERCENT` | Share of segments each health check probes, 5 to 100; at least 5 segments. |  |
| `health.import_check_percent` | `5` | `INFINIDYSK__HEALTH__IMPORT_CHECK_PERCENT` | Share of segments an import probes, 5 to 100; at least 5 segments. The probes of all imports share one window that grows with the first priority level's connections (less eight left for playback startup) and falls back to 16 per import while a file plays, so a large provider pool checks faster. |  |
| `health.auto_repair` | On | `INFINIDYSK__HEALTH__AUTO_REPAIR` | Ask the Arr that imported a broken file for a replacement. |  |
| `health.degraded_tolerance` | On | `INFINIDYSK__HEALTH__DEGRADED_TOLERANCE` | Keep serving files with a few small gaps instead of replacing them. |  |
| `health.unowned_action` | `delete` | `INFINIDYSK__HEALTH__UNOWNED_ACTION` | What happens to a broken file not imported by an Arr. |  |
| `health.media_probe` | On | `INFINIDYSK__HEALTH__MEDIA_PROBE` | Analyze each good media file with ffprobe, when it is installed, and again as it ages. |  |
| `health.categories` | Empty list | `INFINIDYSK__HEALTH__CATEGORIES` | What single categories do differently: check share, days between checks, repair on or only report, PAR2 off and unowned files. | [Configuration](Configuration) |
| `health.par2_repair` | Off | `INFINIDYSK__HEALTH__PAR2_REPAIR` | Repair damaged files with their PAR2 recovery data when no replacement is found. Applies after a restart. |  |

## `queue`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `queue.concurrency` | `2` | `INFINIDYSK__QUEUE__CONCURRENCY` | Jobs importing at once, 1 to 10. |  |
| `queue.extra_blocklist` | Empty list | `INFINIDYSK__QUEUE__EXTRA_BLOCKLIST` | Filename globs (`*`, `?`) dropped from imports on top of the built-in list. |  |
| `queue.verify_article_offsets` | Off | `INFINIDYSK__QUEUE__VERIFY_ARTICLE_OFFSETS` | Read whole files during import to verify each article's decoded offset. | [Architecture](Architecture#how-an-import-places-articles) |
| `queue.nzb_retention_days` | `30` | `INFINIDYSK__QUEUE__NZB_RETENTION_DAYS` | Days an NZB is kept after nothing uses it anymore; 0 deletes it at once. | [Configuration](Configuration) |
| `queue.history_retention_days` | `30` | `INFINIDYSK__QUEUE__HISTORY_RETENTION_DAYS` | Days a finished history entry is kept; `None` keeps the history forever. | [Configuration](Configuration) |

## `imports`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `imports.strategy` | `symlinks` | `INFINIDYSK__IMPORTS__STRATEGY` | `symlinks` (Plex and apps on the mount host), `strm` (Emby, Jellyfin, Kodi without the mount; needs `network.public_url`) or `both` (the Arr is handed the symlink folder in the mount and every job's STRM files are also written to `imports.strm_dir`; needs `network.public_url`; the Arr library stays symlinks, so switching between `symlinks` and `both` converts nothing). |  |
| `imports.strm_dir` | `/data/completed-downloads` | `INFINIDYSK__IMPORTS__STRM_DIR` | STRM and `both` modes: where each job's STRM files are written for the Arrs to import. | [Connect Arr Apps](Connect-Arr-Apps) |
| `imports.strm_key` | Empty | `INFINIDYSK__IMPORTS__STRM_KEY` | Signs STRM playback URLs, one key per item. |  |
| `imports.strm_probe` | Off | `INFINIDYSK__IMPORTS__STRM_PROBE` | Analyze each STRM import with ffprobe once it completes, and write the media server's `.nfo` beside the STRM (`imports.strm_probe`). | [Features](Features) |
| `imports.season_pack_split` | On | `INFINIDYSK__IMPORTS__SEASON_PACK_SPLIT` | Name each file of a season pack after its `SxxExx` tag, in Sonarr's `<series>/Season NN` folders (`imports.season_pack_split`). | [Features](Features) |
| `imports.library_dirs` | Empty list | `INFINIDYSK__IMPORTS__LIBRARY_DIRS` | Folders holding the Arrs' libraries, walked when pointers change form. |  |
| `imports.handoff_permissions` | Unset | `INFINIDYSK__IMPORTS__HANDOFF_PERMISSIONS` | Exact chmod for handoff files and the folders made for them, as 3-4 octal digits (e.g. `"664"`, `"2775"`). | [Features](Features) |
| `imports.umask` | Unset | `INFINIDYSK__IMPORTS__UMASK` | Permission bits neodysk's own writes leave out, as 3-4 octal digits (e.g. `"022"`), applied to handoff files, the folders made for them and cached segments. | [Features](Features) |

## `library`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `library.subtitles` | On | `INFINIDYSK__LIBRARY__SUBTITLES` | Expose embedded subtitle tracks (MKV/WebM) and sidecar subs as separate files next to the video on the WebDAV/FUSE mount (`library.subtitles`). | [Configuration](Configuration) |

## `metrics`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `metrics.prometheus` | Off | `INFINIDYSK__METRICS__PROMETHEUS` | Serve Prometheus metrics at `/metrics`, behind the admin API key (`Authorization: Bearer <key>`). | [Metrics and Dashboards](Metrics-and-Dashboards) |

## `network`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `network.trusted_proxies` | List (see UI) | `INFINIDYSK__NETWORK__TRUSTED_PROXIES` | Reverse proxies (addresses or CIDR ranges) whose `X-Forwarded-For` names the client; every local range by default. |  |
| `network.url_base` | `/` | `INFINIDYSK__NETWORK__URL_BASE` | Path prefix for every route when neodysk is reached below a subfolder of a reverse proxy, such as `/neodysk/`. Starts and ends with `/`, no `//`, `.` or `..`. Applies after a restart. | [Remote access](Remote-Access) |
| `network.public_url` | Empty | `INFINIDYSK__NETWORK__PUBLIC_URL` | URL Arrs and browsers use to reach this app, such as the reverse-proxy address; empty when not set. | [Stremio Addons](Stremio-Addons) |
| `network.download_limit_mb_per_s` | Unset | `INFINIDYSK__NETWORK__DOWNLOAD_LIMIT_MB_PER_S` | Cap on the total download speed from all providers together; `None` for no limit. Serving files to players is not limited. | [Configuration](Configuration) |
| `network.max_connections` | Unset | `INFINIDYSK__NETWORK__MAX_CONNECTIONS` | Cap on the total provider connections across all providers together; `None` for no global cap. Each provider's own `max_connections` still applies on top. | [Configuration](Configuration) |
| `network.fetch_allow_private` | Off | `INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE` | Server-side NZB fetches (`addurl`, queue-from-URL) refuse loopback, private and other non-public addresses unless this is on — the opt-in for other hosts on the LAN. The own host of an enabled indexer needs no opt-in, except for `addurl`. Link-local and cloud-metadata addresses are always refused. | [Configuration](Configuration) |
| `network.fetch_allowlist_enabled` | Off | `INFINIDYSK__NETWORK__FETCH_ALLOWLIST_ENABLED` | Server-side NZB fetches (`addurl`, queue-from-URL) only go to hosts on the fetch allowlist while this is on: the manual `fetch_allow_hosts` entries plus the hosts of every enabled indexer. Off by default, so a submitted address reaches any host the address rules allow. | [Configuration](Configuration) |
| `network.security_headers` | `baseline` | `INFINIDYSK__NETWORK__SECURITY_HEADERS` | The HTTP security headers the server adds to every response: `off`, `baseline` or `strict`. See [Security and responsible use](Security-and-Responsible-Use#http-security-headers). Applies at once. |  |
| `network.fetch_allow_hosts` | Empty list | `INFINIDYSK__NETWORK__FETCH_ALLOW_HOSTS` | Bare host names the fetch allowlist accepts, such as `indexer.example.com`; a pasted URL is reduced to its host. Hosts of enabled indexers are added on top and are not stored here. | [Configuration](Configuration) |

## `tls`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `tls.https_enabled` | Off | `INFINIDYSK__TLS__HTTPS_ENABLED` | Also serve the web interface, API and WebDAV over HTTPS on `tls.https_port`, next to plain HTTP. A change applies after a restart. | [HTTPS and certificates](HTTPS-and-Certificates) |
| `tls.https_port` | `3443` | `INFINIDYSK__TLS__HTTPS_PORT` | The HTTPS port, 1–65535. It binds on the address `INFINIDYSK_LISTEN` names. A change applies after a restart. | [HTTPS and certificates](HTTPS-and-Certificates) |
| `tls.cert_file` | Empty | `INFINIDYSK__TLS__CERT_FILE` | PEM file with the certificate chain from a CA, leaf first. Empty uses the certificate neodysk generates. Set together with `tls.key_file`. Read again when the file changes. | [HTTPS and certificates](HTTPS-and-Certificates) |
| `tls.key_file` | Empty | `INFINIDYSK__TLS__KEY_FILE` | PEM file with the private key for `tls.cert_file`. | [HTTPS and certificates](HTTPS-and-Certificates) |
| `tls.names` | Empty list | `INFINIDYSK__TLS__NAMES` | Extra host names and addresses the generated certificate covers, next to `localhost`, the loopback addresses and the host of `network.public_url`. Ignored with `tls.cert_file`. | [HTTPS and certificates](HTTPS-and-Certificates) |

## `nntp_listener`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `nntp_listener.enabled` | Off | `INFINIDYSK__NNTP_LISTENER__ENABLED` | Serve the reader-only NNTP listener for external clients. A change applies after a restart. | [NNTP access](NNTP-Access) |
| `nntp_listener.port` | `1119` | `INFINIDYSK__NNTP_LISTENER__PORT` | The port clients connect to; they can upgrade to TLS with `STARTTLS`. Binds on the address `INFINIDYSK_LISTEN` names. A change applies after a restart. | [NNTP access](NNTP-Access) |
| `nntp_listener.tls_port` | `0` (off) | `INFINIDYSK__NNTP_LISTENER__TLS_PORT` | A second port where every connection starts encrypted (NNTPS, usually `563`). Must differ from `port`. A change applies after a restart. | [NNTP access](NNTP-Access) |
| `nntp_listener.allow_plaintext` | Off | `INFINIDYSK__NNTP_LISTENER__ALLOW_PLAINTEXT` | Let clients sign in on a connection that is not encrypted. Off: `AUTHINFO` answers `483` until the client has used `STARTTLS` or the encrypted port. | [NNTP access](NNTP-Access) |
| `nntp_listener.max_connections` | `20` | `INFINIDYSK__NNTP_LISTENER__MAX_CONNECTIONS` | Most connections open at once across all tokens, 1–1000. Counted apart from the provider connection limits. | [NNTP access](NNTP-Access) |
| `nntp_listener.idle_timeout_seconds` | `120` | `INFINIDYSK__NNTP_LISTENER__IDLE_TIMEOUT_SECONDS` | Seconds a connection may stay silent before it is closed, 5–3600. | [NNTP access](NNTP-Access) |

## `proxy`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `proxy.socks5` | Empty | `INFINIDYSK__PROXY__SOCKS5` | `socks5://host:port` (`socks5h://` is accepted and normalized); empty disables the proxy. | [Configuration](Configuration) |
| `proxy.socks5_bypass` | Empty | `INFINIDYSK__PROXY__SOCKS5_BYPASS` | Comma/whitespace-separated exceptions that connect directly: `*`, a host name (also covering its subdomains), a domain suffix (`.lan` or `*.lan`), an IP address, or a CIDR range. | [Configuration](Configuration) |

## `repair`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `repair.readahead_enabled` | Off | `INFINIDYSK__REPAIR__READAHEAD_ENABLED` | Widen the prefetch window of active streams for ahead-of-playback repair. |  |
| `repair.readahead_window_seconds` | `45` | `INFINIDYSK__REPAIR__READAHEAD_WINDOW_SECONDS` | Read-ahead window in seconds. |  |

## `maintenance`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `maintenance.window` | Object (see UI) | `INFINIDYSK__MAINTENANCE__WINDOW` | Daily window (`start`, `end`, local time per `TZ`) the scheduled maintenance jobs run in. |  |
| `maintenance.scheduled` | `["remove-dead-links"]` | `INFINIDYSK__MAINTENANCE__SCHEDULED` | Jobs that run in the window, once each per window. |  |
| `maintenance.backup` | Object (see UI) | `INFINIDYSK__MAINTENANCE__BACKUP` | Built-in backups: `dir`, `keep` (1–100), `postgres` (`pg_dump` or `off`), `passphrase` (secret; encrypts new backups with age) and `remote` (the off-site target). | [Configuration](Configuration) |
| `maintenance.recovery_download_mb` | `0` | `INFINIDYSK__MAINTENANCE__RECOVERY_DOWNLOAD_MB` | Fetch recovery data: the most Usenet data one run may download, in decimal MB (at least 36; `0` keeps the job from downloading). The job needs the repair bucket with uploads resumed and **Save recovery data** on; it runs last in the window, only while no playback, import or repair is waiting, and stops when its budget is spent. A dry run reads the local catalog only. | [Configuration](Configuration) |
| `maintenance.unread_days` | `30` | `INFINIDYSK__MAINTENANCE__UNREAD_DAYS` | Remove unread downloads: a download goes once none of its files was read through FUSE or `WebDAV` for this many days. A normal stop or update keeps the recording period; only a crash or forced kill starts it over. On a stop, playback over `WebDAV` and play URLs is ended at once and late playback opens get a `503`; two seconds later a playback connection that is stalled or trickling is cut, so its read is closed inside the 5 second drain and the recording period is kept. Other replies, such as the one for an update or restart, are not cut. |  |
| `maintenance.unread_categories` | Empty list | `INFINIDYSK__MAINTENANCE__UNREAD_CATEGORIES` | Remove unread downloads: the category folders under `/content` it may remove from, matched case-insensitively as literal folder names; empty means every eligible folder. |  |

## `search`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `search.exclude_patterns` | Empty | `INFINIDYSK__SEARCH__EXCLUDE_PATTERNS` | One exclude regex per line (bare .NET body or `/body/flags`); matching titles drop. |  |
| `search.user_agent` | `SABnzbd/5.2.0` | `INFINIDYSK__SEARCH__USER_AGENT` | User-Agent for NZB retrieval, added URLs and provider speed tests included; blank sends `SABnzbd/5.2.0`. |  |
| `search.search_user_agent` | `nzbdav/0.0.0` | `INFINIDYSK__SEARCH__SEARCH_USER_AGENT` | User-Agent for indexer search requests . |  |
| `search.resolvers_enabled` | On | `INFINIDYSK__SEARCH__RESOLVERS_ENABLED` | Master switch for the external-ID resolvers (TVmaze/Wikidata/Kitsu/anime-lists). |  |
| `search.merge_identical_releases` | On | `INFINIDYSK__SEARCH__MERGE_IDENTICAL_RELEASES` | List a release that several indexers have only once; the other NZBs are tried first when the listed one fails. | [Search and Profiles](Search-and-Profiles) |
| `search.result_cache_seconds` | `30` | `INFINIDYSK__SEARCH__RESULT_CACHE_SECONDS` | Seconds a search result is reused when the same profile asks for the same type and id again (clamp 0–300; `0` = off). Repeated stream-list requests then cost no indexer API hits. See [Stremio addons](Stremio-Addons). |  |
| `search.tmdb_api_key` | empty | `INFINIDYSK__SEARCH__TMDB_API_KEY` | TMDB API key or read access token. Turns on the [title search](Search-and-Profiles#find-releases-by-title) and the addon's [title catalog](Stremio-Addons#title-catalog-movies-and-series-with-posters); names typed there are sent to TMDB. Empty turns it off. | [Search and profiles](Search-and-Profiles#find-releases-by-title) |
| `search.availability_read` | `false` | `INFINIDYSK__SEARCH__AVAILABILITY_READ` | Ask AvailNZB about a title and order stream lists by the answer. | [Search and profiles](Search-and-Profiles#shared-availability-data) |
| `search.availability_report` | `false` | `INFINIDYSK__SEARCH__AVAILABILITY_REPORT` | Tell AvailNZB which releases were complete or missing. | [Search and profiles](Search-and-Profiles#shared-availability-data) |
| `search.availability_api_key` | empty | `INFINIDYSK__SEARCH__AVAILABILITY_API_KEY` | Your AvailNZB key, needed to read and to report. | [Search and profiles](Search-and-Profiles#shared-availability-data) |
| `search.availability_url` | `https://snzb.stream` | `INFINIDYSK__SEARCH__AVAILABILITY_URL` | Address of the service. | [Search and profiles](Search-and-Profiles#shared-availability-data) |

## `indexers`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `indexers.proxyUrl` | Unset | `INFINIDYSK__INDEXERS__PROXY_URL` | Global HTTP(S) proxy URL applied to indexers without their own. `None` = the process-wide SOCKS5 proxy policy applies (see `http::build_client`). |  |
| `indexers.timeoutSeconds` | Unset | `INFINIDYSK__INDEXERS__TIMEOUT_SECONDS` | Default request timeout for indexers without their own. |  |
| `indexers.searchResultLimit` | Unset | `INFINIDYSK__INDEXERS__SEARCH_RESULT_LIMIT` | Default cap on results per indexer search. |  |
| `indexers.maxResponseBytes` | Unset | `INFINIDYSK__INDEXERS__MAX_RESPONSE_BYTES` | Largest indexer response body read. |  |
| `indexers.indexers` | Empty list | `INFINIDYSK__INDEXERS__INDEXERS` | The Newznab indexers (managed by hand or by Prowlarr sync). An entry with a `username` is an Easynews account, with its password in `apiKey` (experimental). | [Configuration](Configuration) |

## `profiles`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `profiles.profiles` | Empty list | `INFINIDYSK__PROFILES__PROFILES` | The search profiles; each is also a Stremio addon. |  |

## `prowlarr`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `prowlarr.url` | Empty | `INFINIDYSK__PROWLARR__URL` | Prowlarr base URL for the pull-sync. |  |
| `prowlarr.api_key` | Empty | `INFINIDYSK__PROWLARR__API_KEY` | Prowlarr API key. |  |
| `prowlarr.sync_enabled` | Off | `INFINIDYSK__PROWLARR__SYNC_ENABLED` | Pull indexers and profiles from Prowlarr on a schedule. |  |
| `prowlarr.sync_interval_minutes` | `60` | `INFINIDYSK__PROWLARR__SYNC_INTERVAL_MINUTES` | Minutes between automatic syncs; clamped to [`PROWLARR_SYNC_INTERVAL_MINUTES`]. |  |

## `preflight`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `preflight.mode` | `off` | `INFINIDYSK__PREFLIGHT__MODE` | `off` \| `light` \| `standard` \| `full` (default off). | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `preflight.maxAttempts` | `20` | `INFINIDYSK__PREFLIGHT__MAX_ATTEMPTS` | Default 20, clamp 1..=50. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `preflight.ttlSeconds` | `120` | `INFINIDYSK__PREFLIGHT__TTL_SECONDS` | Default 120, clamp 10..=1800. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `preflight.indexerMaxWaitSeconds` | `5` | `INFINIDYSK__PREFLIGHT__INDEXER_MAX_WAIT_SECONDS` | Default 5, clamp 0..=120. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `preflight.parallelChecks` | `3` | `INFINIDYSK__PREFLIGHT__PARALLEL_CHECKS` | Candidates checked side by side per round. Default 3, clamp 1..=10. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `preflight.streamWaitMs` | `2000` | `INFINIDYSK__PREFLIGHT__STREAM_WAIT_MS` | How long a stream list waits for the running check. Default 2000, clamp 0..=5000; `0` answers at once. | [Stremio Addons](Stremio-Addons) |
| `preflight.streamDeadlineMs` | `4000` | `INFINIDYSK__PREFLIGHT__STREAM_DEADLINE_MS` | The latest a stream list answers, from the request's arrival. Default 4000, clamp 1000..=5500. | [Stremio Addons](Stremio-Addons) |

## `play`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `play.streamMode` | `direct` | `INFINIDYSK__PLAY__STREAM_MODE` | `direct` \| `queue` — `direct` streams the winning candidate on demand from the play URL without queueing a download first (default); `queue` downloads the release completely and redirects to the library file (v1 behavior). | [Features](Features) |
| `play.verifyMode` | `none` | `INFINIDYSK__PLAY__VERIFY_MODE` | How a candidate is checked before it plays: `none`, `stat` (NNTP `STAT` samples) or `body` (article body samples). | [Direct play and failover](Direct-play-and-failover) |
| `play.verifySampleCount` | `3` | `INFINIDYSK__PLAY__VERIFY_SAMPLE_COUNT` | Articles sampled per candidate when `play.verifyMode` is not `none`; clamp 1–10. |  |
| `play.totalBudgetSeconds` | `30` | `INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS` | Time one play click may spend finding a playable release; clamp 3–180. | [Direct play and failover](Direct-play-and-failover) |
| `play.archiveInspectTimeoutSeconds` | `20` | `INFINIDYSK__PLAY__ARCHIVE_INSPECT_TIMEOUT_SECONDS` | Cap for the on-the-fly archive header inspection in `direct` mode, default 20, clamp 5..=600. Scales up with `archive_inspect_timeout_seconds_per_gb` and never outlives `total_budget_seconds`. | [Direct play and failover](Direct-play-and-failover) |
| `play.archiveInspectTimeoutSecondsPerGb` | `2` | `INFINIDYSK__PLAY__ARCHIVE_INSPECT_TIMEOUT_SECONDS_PER_GB` | Extra archive inspect time per declared GB of the NZB, default 2, clamp 0..=60. | [Direct play and failover](Direct-play-and-failover) |
| `play.nzbFetchTimeoutSeconds` | `30` | `INFINIDYSK__PLAY__NZB_FETCH_TIMEOUT_SECONDS` | How long a play click waits for a candidate's NZB from the indexer (proxy hop, redirect and download together), clamp 3–120. Capped at `play.totalBudgetSeconds` minus 5 s, so raise both for very large NZBs. | [Direct play and failover](Direct-play-and-failover) |
| `play.maxConnectionsPerStream` | `0` | `INFINIDYSK__PLAY__MAX_CONNECTIONS_PER_STREAM` | Connections one playback session (an open file) may use at once, on top of the global provider pool. `0` means unlimited (the old behavior). With a cap of N one stream never uses more than N connections, so other streams keep pool capacity; read-ahead stays inside the cap and a cap of `1` still streams. Applies to files opened after the change. | [Direct play and failover](Direct-play-and-failover) |
| `play.hedgeDelaySeconds` | `3` | `INFINIDYSK__PLAY__HEDGE_DELAY_SECONDS` | Wait before the next candidate is tried alongside a slow one; a backup that is ready then gives the slow one twice this long before it plays; clamp 1–30. |  |
| `play.maxCandidates` | `3` | `INFINIDYSK__PLAY__MAX_CANDIDATES` | Candidates tried side by side in one batch; clamp 1–10. |  |
| `play.libraryFailoverPerHour` | `0` | `INFINIDYSK__PLAY__LIBRARY_FAILOVER_PER_HOUR` | Searches an hour for another release of the same size when a library file fails while it is read; `0` turns it off. | [Direct play and failover](Direct-play-and-failover#library-files-fail-over-too) |
| `play.maxAttempts` | `10` | `INFINIDYSK__PLAY__MAX_ATTEMPTS` | Candidates one click may try in total; clamp 1–200. |  |
| `play.preferSubtitles` | On | `INFINIDYSK__PLAY__PREFER_SUBTITLES` | Rank releases with subtitles first. |  |
| `play.watchdogEnabled` | On | `INFINIDYSK__PLAY__WATCHDOG_ENABLED` | Fallback across candidates, pre-verification, the negative cache and preparing the backup of a running stream; off plays only the first candidate. Stall failover needs it. | [Direct play and failover](Direct-play-and-failover) |
| `play.prepareNextEpisode` | Off | `INFINIDYSK__PLAY__PREPARE_NEXT_EPISODE` | When 70 % of an episode has been read in a direct play, search the next episode with the same profile and check its release. | [Direct play and failover](Direct-play-and-failover) |
| `play.stallNegativeMarkingEnabled` | Off | `INFINIDYSK__PLAY__STALL_NEGATIVE_MARKING_ENABLED` | Mark a release that stalled, so the next click skips it for `play.stallNegativeMarkingMinutes`. |  |
| `play.stallNegativeMarkingMinutes` | `15` | `INFINIDYSK__PLAY__STALL_NEGATIVE_MARKING_MINUTES` | How long a stall or abandon mark lasts; clamp 1–1440 minutes. | [Direct play and failover](Direct-play-and-failover) |
| `play.abandonMarkingEnabled` | On | `INFINIDYSK__PLAY__ABANDON_MARKING_ENABLED` | A player that reads only the head of a direct stream and gives up, twice in a row, marks the release for `stall_negative_marking_minutes`, so the next click serves the next candidate. Default true; the mark is advisory and fails open. | [Direct play and failover](Direct-play-and-failover) |
| `play.candidateNegativeCacheMinutes` | `5` | `INFINIDYSK__PLAY__CANDIDATE_NEGATIVE_CACHE_MINUTES` | Default 5 min, clamp 1..=1440. | [Direct play and failover](Direct-play-and-failover) |
| `play.resolutionCacheTtlHours` | `168` | `INFINIDYSK__PLAY__RESOLUTION_CACHE_TTL_HOURS` | Default 168 h, clamp 1..=720. | [Direct play and failover](Direct-play-and-failover) |
| `play.geometryCacheTtlSeconds` | `3600` | `INFINIDYSK__PLAY__GEOMETRY_CACHE_TTL_SECONDS` | How long direct play keeps what it learned about a release, a restart included: the posted geometry a provider quorum measured and the archive inspection. Default 3600 s, clamp 60..=86400. | [Direct play and failover](Direct-play-and-failover) |
| `play.excludePatterns` | Empty | `INFINIDYSK__PLAY__EXCLUDE_PATTERNS` | V1 `play.exclude-patterns`, fallback `search.exclude-patterns`. |  |
| `play.baseUrl` | Empty | `INFINIDYSK__PLAY__BASE_URL` | External base URL for addon stream/play URLs, used only when `network.public_url` is empty. Empty by default. | [Features](Features) |
| `play.emitNzbUrl` | Off | `INFINIDYSK__PLAY__EMIT_NZB_URL` | Also list an `nzbUrl` stream variant per candidate, for clients with a native NNTP engine. Off by default, because such clients need their own provider access and every existing client must keep working unchanged. | [Features](Features) |
| `play.bingeGroup` | `resolution` | `INFINIDYSK__PLAY__BINGE_GROUP` | What the `bingeGroup` of a stream is made of, so the player starts the next episode alike: `resolution` (type and resolution), `release_group` (also the release group) or `indexer` (indexer and type, the former value). A `|` in a name is sent as `-`. | [Stremio Addons](Stremio-Addons) |
| `play.nzbUrlSource` | `server` | `INFINIDYSK__PLAY__NZB_URL_SOURCE` | Where the `nzbUrl` variant points. `server` (default) serves the NZB from this app (`/api/search/{token}/nzb/{playToken}.nzb`), so the indexer API key stays here; `indexer` passes the candidate's indexer URL through unchanged and saves the one request, at the cost of handing the client the indexer key. | [Stremio Addons](Stremio-Addons) |

## `archives`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `archives.streamCompressed` | On | `INFINIDYSK__ARCHIVES__STREAM_COMPRESSED` | Whether compressed archive members may stream on demand: ZIP deflate, packed RAR volumes and 7z LZMA/LZMA2 members. When off, they fail the import with the stored-only reason and direct play falls back to the queue path. | [Streaming only](Streaming-Only) |

## `grab`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `grab.stallFailoverEnabled` | On | `INFINIDYSK__GRAB__STALL_FAILOVER_ENABLED` | Default true. |  |
| `grab.stallFailoverWindowSeconds` | `2` | `INFINIDYSK__GRAB__STALL_FAILOVER_WINDOW_SECONDS` | Default 2, clamp 2..=60. |  |
| `grab.stallFailoverCeilingSeconds` | `5` | `INFINIDYSK__GRAB__STALL_FAILOVER_CEILING_SECONDS` | How long a play's queued import may run before the next release is tried; clamp 5..=120. |  |

## `addon`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `addon.require_access_tokens` | Off | `INFINIDYSK__ADDON__REQUIRE_ACCESS_TOKENS` | Refuse the shared profile token in addon, Newznab and play URLs, so only personal access links open them. Turn it on once every person has their own link. | [Stremio Addons](Stremio-Addons#personal-access-links-one-url-per-person) |
| `addon.trakt_client_id` | empty | `INFINIDYSK__ADDON__TRAKT_CLIENT_ID` | Client ID of your own Trakt app. With the secret, an access link can be connected to a Trakt account and its playback is reported there. Empty turns it off. | [Stremio Addons](Stremio-Addons#report-playback-to-trakt-simkl-or-mdblist) |
| `addon.trakt_client_secret` | empty | `INFINIDYSK__ADDON__TRAKT_CLIENT_SECRET` | The secret of that app. Masked like the other secrets. | [Stremio Addons](Stremio-Addons#report-playback-to-trakt-simkl-or-mdblist) |
| `addon.simkl_client_id` | empty | `INFINIDYSK__ADDON__SIMKL_CLIENT_ID` | Client ID of your own Simkl app (AUTH V2). With it, an access link can be connected to a Simkl account and its playback is reported there. Empty turns it off. | [Stremio Addons](Stremio-Addons#report-playback-to-trakt-simkl-or-mdblist) |

## `warden`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `warden.quorum` | `2` | `INFINIDYSK__WARDEN__QUORUM` | Default 2 (>= 1). |  |
| `warden.hideDead` | On | `INFINIDYSK__WARDEN__HIDE_DEAD` | Default true. |  |
| `warden.backboneScope` | On | `INFINIDYSK__WARDEN__BACKBONE_SCOPE` | Default true. |  |
| `warden.maxSourceEntries` | `2000000` | `INFINIDYSK__WARDEN__MAX_SOURCE_ENTRIES` | Default 2,000,000 (> 0). |  |

## `watchtower`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `watchtower.enabled` | Off | `INFINIDYSK__WATCHTOWER__ENABLED` | Run Watchtower's wanted list and automatic grabs. |  |
| `watchtower.profileToken` | Empty | `INFINIDYSK__WATCHTOWER__PROFILE_TOKEN` | The search profile Watchtower resolves with. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.ranking` | `watchdog` | `INFINIDYSK__WATCHTOWER__RANKING` | `watchdog` (default) \| `largest`. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.sizeFloorBytes` | `524288000` | `INFINIDYSK__WATCHTOWER__SIZE_FLOOR_BYTES` | Default 524288000 (500 MiB). | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.sizeCeilingBytes` | `0` | `INFINIDYSK__WATCHTOWER__SIZE_CEILING_BYTES` | Default 0 = no ceiling. |  |
| `watchtower.minGrabs` | `0` | `INFINIDYSK__WATCHTOWER__MIN_GRABS` | Minimum indexer grab count a candidate needs; 0 = no minimum. |  |
| `watchtower.shortlistDepth` | `2` | `INFINIDYSK__WATCHTOWER__SHORTLIST_DEPTH` | Default 2, clamp 1..=5. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.grabCapPerResolve` | `3` | `INFINIDYSK__WATCHTOWER__GRAB_CAP_PER_RESOLVE` | Default 3, clamp 1..=10. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.verifySampleCount` | `3` | `INFINIDYSK__WATCHTOWER__VERIFY_SAMPLE_COUNT` | Default 3, clamp 1..=20. |  |
| `watchtower.verifyTimeoutSeconds` | `10` | `INFINIDYSK__WATCHTOWER__VERIFY_TIMEOUT_SECONDS` | Default 10, clamp 2..=120. |  |
| `watchtower.activeSetCap` | `100` | `INFINIDYSK__WATCHTOWER__ACTIVE_SET_CAP` | Default 100, clamp 1..=100000. |  |
| `watchtower.resolveConcurrency` | `3` | `INFINIDYSK__WATCHTOWER__RESOLVE_CONCURRENCY` | Default 3, clamp 1..=16. |  |
| `watchtower.dailyResolveBudget` | `60` | `INFINIDYSK__WATCHTOWER__DAILY_RESOLVE_BUDGET` | Default 60. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.syncIntervalSeconds` | `3600` | `INFINIDYSK__WATCHTOWER__SYNC_INTERVAL_SECONDS` | Default 3600, clamp 60..=86400. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.listSourceMaxResponseBytes` | `16777216` | `INFINIDYSK__WATCHTOWER__LIST_SOURCE_MAX_RESPONSE_BYTES` | Default: watchtower list source byte cap. |  |
| `watchtower.keepfreshBaseSeconds` | `3600` | `INFINIDYSK__WATCHTOWER__KEEPFRESH_BASE_SECONDS` | V1 keep-fresh bounds. |  |
| `watchtower.keepfreshMaxSeconds` | `86400` | `INFINIDYSK__WATCHTOWER__KEEPFRESH_MAX_SECONDS` | Longest wait before a resolved item is resolved again; the wait grows from `watchtower.keepfreshBaseSeconds` up to this. |  |
| `watchtower.seriesRecentCount` | `3` | `INFINIDYSK__WATCHTOWER__SERIES_RECENT_COUNT` | Default 3, clamp 1..=100. |  |
| `watchtower.seriesMaxEpisodes` | `50` | `INFINIDYSK__WATCHTOWER__SERIES_MAX_EPISODES` | Default 50, clamp 0..=1000. |  |
| `watchtower.seriesCapKeep` | `newest` | `INFINIDYSK__WATCHTOWER__SERIES_CAP_KEEP` | `newest` (default) \| `oldest`. |  |
| `watchtower.seasonBundles` | On | `INFINIDYSK__WATCHTOWER__SEASON_BUNDLES` | Prefer season bundles. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.seasonBundleFallback` | Off | `INFINIDYSK__WATCHTOWER__SEASON_BUNDLE_FALLBACK` | Allow a season-bundle fallback for seasons whose single episodes are parked. |  |
| `watchtower.seasonBundleFallbackScope` | `recent` | `INFINIDYSK__WATCHTOWER__SEASON_BUNDLE_FALLBACK_SCOPE` | Which seasons the bundle fallback covers. |  |
| `watchtower.seasonBundleFallbackRecentCount` | `2` | `INFINIDYSK__WATCHTOWER__SEASON_BUNDLE_FALLBACK_RECENT_COUNT` | How many recent seasons the `recent` fallback scope covers. |  |
| `watchtower.seasonBundleFallbackMaxEpisodes` | `50` | `INFINIDYSK__WATCHTOWER__SEASON_BUNDLE_FALLBACK_MAX_EPISODES` | Largest season (in episodes) the bundle fallback grabs. |  |
| `watchtower.autoThroughput` | Off | `INFINIDYSK__WATCHTOWER__AUTO_THROUGHPUT` | Size resolve batches automatically and ignore `watchtower.dailyResolveBudget`. |  |
| `watchtower.verboseLogging` | Off | `INFINIDYSK__WATCHTOWER__VERBOSE_LOGGING` | Carried over from a 1.x import; 2.x does not use it yet. |  |
| `watchtower.seriesScope` | `latest-season` | `INFINIDYSK__WATCHTOWER__SERIES_SCOPE` | Global series scope: `latest-season` (default) \| `all-aired` \| `first-season` \| `recent` \| `off`. | [Watchtower Warden and Preflight](Watchtower-Warden-and-Preflight) |
| `watchtower.unavailableRetrySeconds` | `21600` | `INFINIDYSK__WATCHTOWER__UNAVAILABLE_RETRY_SECONDS` | Default 21600 (6 h), clamp 600..=604800. |  |

## `notifications`

| Key | Default | Environment variable | What it does | More |
|---|---|---|---|---|
| `notifications.webhooks` | Empty list | `INFINIDYSK__NOTIFICATIONS__WEBHOOKS` | The notification webhooks (JSON list as the env value). | [Configuration](Configuration) |
| `notifications.media_servers` | Empty list | `INFINIDYSK__NOTIFICATIONS__MEDIA_SERVERS` | Plex, Jellyfin and Emby servers (`type`, `url`, `token`, `scan_mode`, `path_map`) asked to rescan after an import: everything at most every 10 minutes (`full`, default), or only the imported folder within 30 seconds (`paths`). | [Notifications](Notifications#media-server-scans) |
