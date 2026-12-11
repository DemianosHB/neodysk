> [!NOTE]
> **This is NeoDysk**, the DemianosHB fork of [infinidysk/infinidysk](https://github.com/infinidysk/infinidysk).
> This tree is the fork's Rust 2.x line, vendored from upstream `main` and developed further here —
> see [PORTING.md](PORTING.md) for the porting plan and status. The 1.x (C#) line is archived on this repo's
> [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag.

<p align="center">
  <img src="ui/public/logo.svg" width="128" alt="neodysk logo" />
</p>

<h1 align="center">neodysk</h1>

<p align="center"><strong>Your media library, streamed from Usenet.</strong></p>

<p align="center">
  <a href="https://github.com/DemianosHB/neodysk/releases"><img alt="Latest release" src="https://img.shields.io/github/v/release/DemianosHB/neodysk?include_prereleases&filter=v2*&label=2.x" /></a>
  <a href="https://github.com/DemianosHB/neodysk/pkgs/container/neodysk-rust"><img alt="Docker image" src="https://img.shields.io/badge/ghcr.io-demianoshb%2Fneodysk--rust-blue?logo=docker&logoColor=white" /></a>
  <a href="https://github.com/DemianosHB/neodysk/actions/workflows/rust-ci.yml?branch=rust"><img alt="CI status" src="https://img.shields.io/github/actions/workflow/status/DemianosHB/neodysk/rust-ci.yml?branch=rust&label=CI" /></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/github/license/DemianosHB/neodysk" /></a>
</p>

<p align="center">
  <a href="https://github.com/DemianosHB/neodysk/wiki">Wiki</a> ·
  <a href="https://www.infinidysk.com/">Docs (upstream)</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="https://github.com/DemianosHB/neodysk/wiki/Upgrade-from-1x">Upgrade from 1.x</a> ·
  <a href="https://github.com/DemianosHB/neodysk/issues">Issues</a>
</p>

neodysk is a Usenet-backed virtual filesystem. Sonarr, Radarr and other Arr apps add it as a SABnzbd download client. It never downloads the release: your media server reads the files over a native FUSE mount or WebDAV, and neodysk streams them from your Usenet providers on demand.

This is neodysk **2.0**, rewritten in Rust. On the C# 1.x line? See [Looking for 1.x?](#looking-for-1x)

> [!WARNING]
> **Moving from 1.x to 2.x is a breaking change.** Changing the image name alone is not an upgrade. Follow [Upgrade from 1.x](docs/Upgrade-from-1x.md), and check [what is not in 2.x yet](https://www.infinidysk.com/v2/whats-new/#feature-comparison).

## Why neodysk

- **No download.** The library streams straight from your Usenet providers, so it takes no disk space.
- **One container.** A single Rust binary with a built-in FUSE mount. There is no rclone sidecar.
- **Drop-in SABnzbd replacement.** Arr apps add it as a SABnzbd download client. No plugin is needed.
- **Files stay playable.** Health checks and PAR2 repair find and fix damaged files over time.
- **Playback first.** Throughput and prefetch have priority over memory usage.
- **Problems you can fix from the UI.** A failure shows one clear reason and a next step, and a read trace shows where playback stalled.

## Quick start

A new install. Coming from 1.x? Follow [Upgrade from 1.x](docs/Upgrade-from-1x.md) instead, so your library and history carry over.

```bash
mkdir -p neodysk && cd neodysk
curl -fsSLO https://raw.githubusercontent.com/DemianosHB/neodysk/rust/rust/deploy/docker-compose.yml
# set PUID/PGID to the uid/gid your media server runs as, and TZ to your time zone
docker compose up -d
```

The template [deploy/docker-compose.yml](deploy/docker-compose.yml) carries everything the container needs (the four volumes above included), explains each variable in a comment and keeps `restart: unless-stopped`. Its image tag defaults to `latest`, which every release moves; pin a release with `NEODYSK_TAG`, for example `NEODYSK_TAG=v2.5.0 docker compose up -d` — the current version is in [version.txt](version.txt).

Open `http://<host>:3000`, follow the first-run wizard to create the admin account, then add your providers. Do this before exposing the port to an untrusted network: until an admin exists, anyone who reaches the page can create one. Everything the container stores lives in `./config`, so recreating the container keeps settings, database and history.

| | |
|---|---|
| **Port** | `3000`, shared by the UI, the SABnzbd API and WebDAV |
| **Mount** | The library is mounted at `/mnt/infinidysk` |
| **Image** | `ghcr.io/demianoshb/neodysk-rust`, for Linux x64 and arm64 |
| **Tags** | Semver tags cut by release-please: stable `v2.0.2` and up, pre-releases `v2.0.2-beta.0`-style (see [Release versioning](#release-versioning)); each published tag also moves `latest`. A manual workflow run on the `rust` branch publishes `rust-dev`. Upstream keeps `ghcr.io/infinidysk/infinidysk-next`. |

Next steps in the wiki:

1. [Connect Arr apps](docs/Connect‐Arr‐Apps.md) — Sonarr, Radarr & Co. as a SABnzbd download client
2. [Search and profiles](docs/Search-and-Profiles.md) — indexers, Prowlarr, search profiles
3. [Stremio addons](docs/Stremio‐Addons.md) — Nuvio, Streamio, AiOStreams
4. [Watchtower, Warden and Preflight](docs/Watchtower-Warden-and-Preflight.md) — automatic grabs, dead releases, verification

Upstream docs: [Run with Docker](https://www.infinidysk.com/v2/install/docker/) · [Providers](https://www.infinidysk.com/v2/install/providers/) · [Connect your Arr apps](https://www.infinidysk.com/v2/install/connect-arr/) · [Settings](https://www.infinidysk.com/v2/reference/settings/)

The [admin API](https://www.infinidysk.com/v2/reference/api/) behind the UI is open to scripts with the admin API key; its OpenAPI spec is at `/api/v1/openapi.json`. Set `INFINIDYSK_API_DOCS=true` to add an API browser at `/api/v1/docs`. The fork's HTTP surfaces are overviewed in [API reference](docs/API-Reference.md).

## Release versioning

[release-please](https://github.com/googleapis/release-please) cuts the releases on the `rust`
branch (`.release-please-config.json`, `.release-please-manifest.json` and
`.github/workflows/rust-release-please.yml`): on pushes to `rust` the bot opens a release PR
that bumps `version.txt` and prepends `CHANGELOG.md` from the merged Conventional-Commit PR
titles, and once that PR is merged the bot creates the tag and the GitHub release. Crate
versions stay `0.0.0`; release-please owns only the product version in `version.txt`.

Tags drive the image builds (the Docker workflow triggers on the `v2*` glob):

- **Bump rules are standard SemVer** (`versioning: default` in the config): `feat` commits bump
  minor (`v2.1.0`), `fix`/`perf` bump patch (`v2.0.6`), a `BREAKING CHANGE` (or `!`) bumps major.
- **Tags are semver:** stable `v2.0.2`, `v2.0.3`, …, and pre-releases `v2.0.2-beta.0`,
  `v2.0.2-beta.1`, … (release-please `prerelease-type: beta`; the GitHub release is marked
  pre-release automatically). The short `v2-beta.NN` tags and `v2.0.0-beta.11-DemianosN`
  predate release-please and stay as they are.
- A `v2*` tag builds and pushes `ghcr.io/demianoshb/neodysk-rust:<tag>` (multi-arch
  amd64/arm64) plus `latest`. A manual workflow run on the `rust` branch publishes `rust-dev`.
- The tag build stamps the tag into the binary (`INFINIDYSK_VERSION`, shown on the system page
  and in `/api/v1/status`) and embeds the release notes of every `v2*` tag — each tag's PRs
  merged since the previous `v2*` tag, newest tag first — ahead of the upstream changelog in
  `/api/v1/release-notes`, so every build serves the full fork release history instead of only
  the newest tag's. `version.txt` stays the fallback for local builds without a stamp.

## Status

2.0 is a from-scratch rewrite, so it does not have every 1.x feature yet.

**In 2.x now**

- Streaming over the built-in FUSE mount and WebDAV, with one memory and disk segment cache shared by both; individual files can be pinned to the disk cache ("keep on disk")
- Subtitles without downloading the video: sidecar `.srt`/`.ass` files and embedded MKV/WebM subtitle tracks are served as separate files on the mount (`Movie.de.srt` next to `Movie.mkv`), a subtitle read streams its cues as they are demuxed instead of waiting for the first one, and the extracted track is cached so a repeat read has a length and instant bytes, and the Stremio addon offers a `subtitles` resource (`library.subtitles`, default on)
- Search from inside the player: the Stremio addon advertises a `catalog` resource (`neodysk-<token>`, extras `search` and `skip`), so Stremio/Nuvio can search the profile's indexers and play the results through the same stream route
- Indexer search and profiles: Newznab indexers — managed by hand or pulled from Prowlarr — searched through token-addressable profiles with quality/language sorting, exclude patterns and fallback queries ([Search and profiles](docs/Search-and-Profiles.md))
- Stremio addon and direct play: every profile is exposed as a Stremio-compatible addon for Nuvio, Streamio and AiOStreams; a play click streams the verified release straight from Usenet, with stall failover ([Stremio addons](docs/Stremio‐Addons.md), [Direct play and failover](docs/Direct-play-and-failover.md))
- Watchtower, Preflight and Warden: a wanted list with automatic grabs, background candidate verification and a shared dead-release list ([Watchtower, Warden and Preflight](docs/Watchtower-Warden-and-Preflight.md))
- SABnzbd API for Sonarr, Radarr, Lidarr, Whisparr, Sportarr and Chaptarr, and for other SABnzbd clients such as mobile apps: provider statistics (`mode=server_stats`), the recent event list (`mode=warnings`) and per-provider connections and rates in `mode=status` are answered too
- Uploads that are a ZIP, RAR or 7z of NZBs are unpacked, one queue job per NZB (the SAB `addfile` route and the Queue page), as SABnzbd does
- Symlink or STRM import: symlinks for Plex and other apps on the mount host, STRM files for Emby, Jellyfin and Kodi without the mount — a season pack arrives episode by episode as `<series>/Season NN/<series> SxxEyy`, the layout Sonarr expects (`imports.season_pack_split`, default on), and `imports.umask` decides the permission bits of everything neodysk writes, so a media group can manage the files
- NZBs with plain files, multipart files and stored RAR4, RAR5 and 7z members, including encrypted members when the NZB name or metadata carries the password
- NZB preview before importing: `POST /api/v1/nzb/preview` shows what an import would publish (planned file list with sizes, archive layout with encryption and stored/packed state, stream support) from an uploaded NZB or an indexer URL, asks the providers about a bounded sample of articles only when the request asks (`?probe=1`), and stores nothing; the queue's upload area and the search results open it as an overlay
- Providers picked from a built-in catalog with backbones, priority levels, a download speed limit and per-provider quotas, plus per-provider speed tests and connection/pipeline auto-tune (port/security and connection sweep; unsupported ports are skipped) that pause queue, health and watchtower work while they run
- Optional process-wide SOCKS5 outbound proxy for NNTP, indexer and NZB-fetch traffic, with a bypass list — **Settings → System → Network** (`proxy.socks5`, `proxy.socks5_bypass`), or via `INFINIDYSK__PROXY__SOCKS5` / `INFINIDYSK__PROXY__SOCKS5_BYPASS`
- Health checks with media analysis, replacement through the Arr, and PAR2 repair as an experiment. Automatic Arr replacements are capped at 3 per episode, movie, album or book per Arr in any 14 days — at the limit the file stays and moves to Needs action on the Health page (which shows the count, pages through the list and updates it live), and **Repair via Arr** allows one more attempt past it. When a replacement is imported, its first conclusive health check is reported in the replaced file's history
- Arr queue management, webhooks and a daily library reconciliation
- Outbound notifications to Gotify, ntfy or any webhook receiver for health, repair, watchtower, import and refused-write events — **Settings → Extras → Notifications** (`notifications.webhooks`), or via `INFINIDYSK__NOTIFICATIONS__*`
- SQLite and PostgreSQL, with a move from SQLite to PostgreSQL in the UI
- Accounts with roles (admin vs read-only), single sign-on (OIDC) with claim-based role mapping, an optional sign-in bypass for local networks, and a dedicated read-only WebDAV login for media servers
- Backup and restore for SQLite, scheduled maintenance jobs and Prometheus metrics at `/metrics` (series reference and scrape config: [docs/Metrics-and-Dashboards.md](docs/Metrics-and-Dashboards.md))
- Read traces and support packs for playback problems
- A one-time import of your 1.x config, library and history

**Fork status**

The v1-only features are ported in this fork: indexer search, Prowlarr sync, search profiles, the Stremio addon and Newznab adapter routes, on-demand play, Watchtower, Preflight, Warden, the SOCKS5 proxy and read-ahead PAR2 repair — see [Fork vs upstream](docs/Fork-vs-Upstream.md) and [Features](docs/Features.md). Readarr is no longer supported. Upstream's [feature comparison](https://www.infinidysk.com/v2/whats-new/#feature-comparison) lists what upstream 2.x itself does not plan.

Stored (uncompressed) members of RAR, 7z and ZIP archives stream on demand, as do deflate-compressed ZIP members, LZMA2-compressed 7z members and packed RAR members (`archives.stream_compressed`, on by default). An archive that itself sits inside an encrypted archive member opens like any other: its stored members import as one file, joined from the encrypted pieces they are spread over. A member that is compressed or encrypted on top of its encrypted volume, and other compressed archives, cannot be streamed; neodysk detects them and fails the import with a clear reason.

### PAR2 repair

PAR2 repair is an experiment: enable it in **Settings → System → Experiments**, then restart. It has no other settings. Replacement through the Arr comes first. PAR2 repair is the fallback when no replacement is found, and files that health checks find degraded are repaired before they fail. Health lists pending jobs and the latest 20 results; cancel pending jobs there. Explorer file details offer **Check availability** and **Repair with PAR2**, separately from **Repair via Arr**. The scheduled health checks cover the existing library over time; the Health page also has a manual **Scan library** action that runs one availability pass over every file, with progress and a stop button.

Availability checks use small NNTP STAT requests plus first, middle and last article body spot checks. They need no PAR2 proof and do not download a whole file to hash it. An available result does not prove every byte is intact. Availability and repair have separate workers, so reconstruction does not block cheap checks. Availability leaves provider connections free and yields when playback starts, then resumes without consuming an attempt. Playback keeps priority over repair.

Limits are fixed — one repair at a time with bounded memory, source reads and time, retries with backoff, and full checksum verification before anything is published — and are documented in [Configuration → Experiments](docs/Configuration.md#experiments).

Saved repair articles live in `repairs/` inside your config folder (`/config/repairs` by default), up to 4 GB. When a new repair needs room, the least recently read repairs are removed and their files go back to health checks. Backups and restores cover the repair data together with the database — SQLite backups include verified repair bytes, and PostgreSQL dumps are kept as a matched pair with a copy of the repair directory — see [Configuration → Database](docs/Configuration.md#database) and [Updates and backups](docs/Updates-and-Backups.md).

Repairs for articles omitted from an NZB require a saved PAR2 recovery-set identity and trusted byte ranges. Repair recovers missing proofs from the original NZB when possible. How saved 1.x repair data migrates — candidates verified before they become active repairs, and the old reader retiring after a rewrite pass — is described in [Upgrade from 1.x](docs/Upgrade-from-1x.md).

### Unread downloads in shared SAB categories

To remove unread downloads that a streaming client adds to a category an Arr also uses, set an **Unread cleanup key** in **Settings → Automation → Download client** (or `INFINIDYSK__SAB__UNREAD_API_KEY`). It must differ from the API key. Enter it as the streaming client's SAB API key and keep the Arrs on the regular key. The unread cleanup key can add URLs and read the queue and history, nothing else.

Enable **Remove unread downloads** and choose the retention window and category folders. Consent applies to new downloads added with the unread cleanup key. A regular submission of the same queued NZB keeps that job protected in a shared category. Library pointers, Arr ownership, recent reads and active playback still protect the download.

## Reporting problems

Open an issue on [github.com/DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues). See [Troubleshooting](docs/Troubleshooting.md) and [Support](docs/Support.md), or upstream's [Reporting a bug](https://www.infinidysk.com/v2/help/reporting/): the image tag, a support pack from the System page, and for playback problems a read trace. Never post provider passwords or API keys. Release names are not needed; describe the file instead (for example "stored RAR5 episode").

## Security

Report vulnerabilities privately — see [SECURITY.md](../SECURITY.md). The accepted risks (known, deliberate trade-offs, all off by default) are documented there as well. Currently the only one is the per-indexer `skip_tls_verification` flag (`indexers.indexers[].skipTlsVerification`), which disables TLS certificate validation for one indexer's traffic and so exposes its API key to a network man-in-the-middle; keep it off for any indexer reachable over an untrusted network. The settings page shows a warning when an indexer with an API key has the flag on.

The published image is rescanned weekly for HIGH and CRITICAL fixes in its base image and packages (Trivy), and the Rust crates against the RustSec advisory database (`cargo audit`); findings land in this repository's Security tab.

## Development

The 1.x line is archived on the [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag and no longer receives fixes; all work targets `rust`. Read [AGENTS.md](AGENTS.md) for the project rules and [DESIGN.md](DESIGN.md) before changing the UI.

Requires [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

With `/dev/fuse` and mount permission, run `cargo test -p infinidysk --test repair_mount -- --ignored` to check repair publication through the kernel.

With `par2` installed, run `cargo run --release --locked -p infinidysk-bench -- --scenario par2-` to measure playback with idle, active, cancelled, and failed repairs on loopback NNTP. The benchmark uses `par2` to generate the fixture before timing.

The published 2.x vs 1.x performance comparison, with the exact commands to reproduce it, is in [docs/performance.md](docs/performance.md).

The untrusted-input parsers (NZB, indexer XML, yEnc, archive headers) are fuzzed with cargo-fuzz targets in [`fuzz/`](fuzz); see [docs/Development.md](docs/Development.md#fuzzing) for the local commands and the nightly CI runs.

The workspace is a set of crates under [`crates/`](crates/). The product binary is [`crates/infinidysk`](crates/infinidysk); it embeds the web UI from `ui/dist`. The other crates are libraries (NNTP, yEnc, streaming, archives, PAR2, queue, health, Arr client, VFS, FUSE, WebDAV, database, 1.x importer), and dependencies point downward only.

To work on the UI, run the backend and the Vite dev server side by side. Vite proxies API calls to `http://127.0.0.1:3000`; set `BACKEND_URL` to point it elsewhere.

```sh
INFINIDYSK_CONFIG_DIR="$PWD/scrap/config" cargo run -p infinidysk
cd ui && npm ci && npm run dev
```

## Looking for 1.x?

1.x (the C# version) is archived on this repo's [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag and published `ghcr.io/demianoshb/neodysk`. Upstream 1.x docs are at [infinidysk.com/v1](https://www.infinidysk.com/v1/).

## License

MIT
