<p align="center">
  <img src="rust/ui/public/logo.svg" width="128" alt="neodysk logo" />
</p>

<h1 align="center">neodysk</h1>

<p align="center"><strong>Your media library, streamed from Usenet — plus search, a Stremio addon and watchlists in the same container.</strong></p>

<p align="center">
  <a href="https://github.com/DemianosHB/neodysk/releases"><img alt="Latest release" src="https://img.shields.io/github/v/release/DemianosHB/neodysk?include_prereleases&filter=v*" /></a>
  <a href="https://github.com/DemianosHB/neodysk/actions/workflows/rust-ci.yml?branch=rust"><img alt="CI status" src="https://img.shields.io/github/actions/workflow/status/DemianosHB/neodysk/rust-ci.yml?branch=rust&label=CI" /></a>
  <a href="https://github.com/DemianosHB/neodysk/pkgs/container/neodysk-rust"><img alt="Docker image" src="https://img.shields.io/badge/ghcr.io-demianoshb%2Fneodysk--rust-blue?logo=docker&logoColor=white" /></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/github/license/DemianosHB/neodysk" /></a>
</p>

<p align="center">
  <a href="https://neodysk.stream">Website</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="https://github.com/DemianosHB/neodysk/wiki">Wiki</a> ·
  <a href="https://github.com/DemianosHB/neodysk/wiki/Fork-vs-Upstream">Fork vs upstream</a> ·
  <a href="https://github.com/DemianosHB/neodysk/wiki/Upgrade-from-1x">Upgrade from 1.x</a> ·
  <a href="https://github.com/DemianosHB/neodysk/wiki/Whats-New">What's new</a> ·
  <a href="https://github.com/DemianosHB/neodysk/issues">Issues</a> ·
  <a href="https://github.com/infinidysk/infinidysk">Upstream</a>
</p>

neodysk is a Usenet-backed virtual filesystem. Sonarr, Radarr and other Arr apps add it as a SABnzbd download client; your media server then reads the files over a native FUSE mount or WebDAV while neodysk streams them from your Usenet providers on demand — nothing is downloaded to disk first.

This repository is the **DemianosHB fork** of [infinidysk/infinidysk](https://github.com/infinidysk/infinidysk). The `rust` branch (the branch you are reading) is the fork's **Rust line** (version 2 and up): upstream's 2.x rewrite, with the v1-only features ported back on top in Rust. The C# 1.x line is archived as the [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag.

> [!IMPORTANT]
> **This fork is vibe-coded.** It is developed with AI coding agents (Mistral Vibe), not hand-written commit by commit. Expect the code, commits and review depth to differ from upstream — use it at your own risk and please report issues you find.

## Why neodysk

- **No download.** The library streams straight from your Usenet providers, so it takes no disk space.
- **One container.** A single Rust binary with a built-in FUSE mount. There is no rclone sidecar.
- **Drop-in SABnzbd replacement.** Arr apps add it as a SABnzbd download client. No plugin is needed.
- **Files stay playable.** Health checks find damaged files over time and ask the Arr for a replacement. PAR2 repair can be turned on; it is off by default. A damaged MKV or WebM keeps playing past a missing article in strict players too. Each category can have its own health rules.
- **Playback first.** Throughput and prefetch have priority over memory usage.
- **Problems you can fix from the UI.** A failure shows one clear reason and a next step, and a read trace shows where playback stalled.

## Quick start

A new install. Coming from 1.x or altmount? Follow [Upgrade from 1.x](https://github.com/DemianosHB/neodysk/wiki/Upgrade-from-1x) instead, so your library and history carry over — moving from 1.x to the Rust line is a breaking change, and changing the image name alone is not an upgrade.

```bash
mkdir -p neodysk && cd neodysk
curl -fsSLO https://raw.githubusercontent.com/DemianosHB/neodysk/rust/rust/deploy/docker-compose.yml
# set PUID/PGID to the uid/gid your media server runs as, and TZ to your time zone
docker compose up -d
```

The template [rust/deploy/docker-compose.yml](rust/deploy/docker-compose.yml) carries every volume, device and permission the container needs and explains each variable in a comment. Its image tag defaults to `latest`; pin a release with `NEODYSK_TAG`, for example `NEODYSK_TAG=vX.Y.Z docker compose up -d` — the current version is in [rust/version.txt](rust/version.txt).

On **Unraid**, **TrueNAS SCALE** or **Synology** the install goes through the platform's own template or app catalog instead of compose: see [wiki: NAS platforms](https://github.com/DemianosHB/neodysk/wiki/NAS-Platforms).

A host that cannot pass `/dev/fuse` or `SYS_ADMIN` into a container — a managed app platform, for example — runs the WebDAV-only template [rust/deploy/docker-compose.webdav-only.yml](rust/deploy/docker-compose.webdav-only.yml) instead, and the media server reads the library over WebDAV: [wiki: WebDAV-only operation](https://github.com/DemianosHB/neodysk/wiki/WebDAV-Only).

Open `http://<host>:3000`, create the admin account and follow the setup wizard (providers, an optional indexer, the performance preset). Do this before exposing the port to an untrusted network: until an admin exists, anyone who reaches the page can create one. Everything the container stores lives in `./config`, so recreating the container keeps settings, database and history.

| | |
|---|---|
| **Port** | `3000`, shared by the UI, the SABnzbd API and WebDAV |
| **Mount** | The library is mounted at `/mnt/infinidysk` |
| **Image** | `ghcr.io/demianoshb/neodysk-rust`, for Linux x64 and arm64 |
| **Tags** | `vX.Y.Z` stable, `vX.Y.Z-beta.N` pre-release; `latest` is the newest stable release. `rust-dev` comes from manual workflow runs. Details: [What's new → Versioning](https://github.com/DemianosHB/neodysk/wiki/Whats-New#versioning) |

Keep the container current: back up `./config` before an upgrade, pin a release tag, and let Diun or Watchtower automate it ([wiki: Updates and backups → Automatic updates](https://github.com/DemianosHB/neodysk/wiki/Updates-and-Backups#automatic-updates)).

Step-by-step install and first-run guide: [wiki: Quick start](https://github.com/DemianosHB/neodysk/wiki/Quick-Start). No Arr apps? [Streaming only](https://github.com/DemianosHB/neodysk/wiki/Streaming-Only) takes you from install to first stream. Then: [Connect Arr apps](https://github.com/DemianosHB/neodysk/wiki/Connect-Arr-Apps) · [Media servers](https://github.com/DemianosHB/neodysk/wiki/Media-Servers) · [Search and profiles](https://github.com/DemianosHB/neodysk/wiki/Search-and-Profiles) · [Stremio addons](https://github.com/DemianosHB/neodysk/wiki/Stremio-Addons).

## What this fork adds

On top of the upstream 2.x base (vendored from upstream `main` at `89db517`), this fork ports the 1.x features upstream 2.x does not have yet — the archived C# code is the specification for them — and adds features of its own:

- **Search:** Newznab indexers (by hand or pulled from Prowlarr), Easynews accounts (experimental), search profiles with release rules (resolution, source, HDR, codec, audio, group, size) and quality/language sorting, exclude patterns, and a title search with posters, on the Search page and inside Stremio-based players (your own TMDB key)
- **Stremio addon:** every profile is a Stremio-compatible addon for Nuvio, Streamio and AIOStreams, with direct play, stall failover (optionally also for library files, to a release of the same size), optional preparation of the next episode, a searchable catalog and subtitles
- **Watchtower, Preflight and Warden:** a wanted list with automatic grabs, background verification and a shared dead-release list; optionally (experimental) shared availability data from AvailNZB
- **Watchlists and requests:** titles on a Trakt, Simkl, AniList, MDBList or Plex watchlist and approved Overseerr/Jellyseerr requests are searched and prepared or queued, without an Arr app
- **Watch history:** connect a person's addon link to their Trakt, Simkl or MDBList account and what they play through it is reported there; off until connected
- **Library:** subtitles served next to the video on the mount, season packs handed off episode by episode, pin to disk, a manual library scan, archived NZB uploads, an NZB preview
- **Network and repair:** SOCKS5 outbound proxy with a bypass list, and read-ahead PAR2 repair while streaming (off by default: needs PAR2 repair on and `repair.readahead_enabled`)
- **Fixes:** STRM handoff permissions with a configurable umask, and smaller v1 parity items

The full comparison table, with the crate behind each row: [wiki: Fork vs upstream](https://github.com/DemianosHB/neodysk/wiki/Fork-vs-Upstream). Every feature in detail: [Features](https://github.com/DemianosHB/neodysk/wiki/Features). Port status per v1 feature: [rust/PORTING.md](rust/PORTING.md).

New upstream `feat`/`fix`/`perf` commits, reverts, dependency bumps and large chores are scanned daily by the *Rust upstream check* workflow ([`.github/workflows/rust-upstream-check.yml`](.github/workflows/rust-upstream-check.yml)) and filed as issues with the `upstream` label until they are ported; routine dependency bumps share one rolling issue.

## Branches and images

| Ref | Line | Image |
|---|---|---|
| [`rust`](https://github.com/DemianosHB/neodysk/tree/rust) (this branch) | Rust line — active development, target for PRs | `ghcr.io/demianoshb/neodysk-rust` |
| [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) (tag) | C# 1.x — archived, no more fixes | `ghcr.io/demianoshb/neodysk` |

Upstream publishes its own image, `ghcr.io/infinidysk/infinidysk-next`. Upstream 1.x docs are at [infinidysk.com/v1](https://www.infinidysk.com/v1/).

## Documentation

All user and contributor guides live in the [wiki](https://github.com/DemianosHB/neodysk/wiki); its [Home](https://github.com/DemianosHB/neodysk/wiki) page lists every page. The most used ones:

| Page | Content |
|---|---|
| [What is neodysk?](https://github.com/DemianosHB/neodysk/wiki/What-is-neodysk) · [Prerequisites](https://github.com/DemianosHB/neodysk/wiki/Prerequisites) · [System requirements](https://github.com/DemianosHB/neodysk/wiki/System-Requirements) | The idea, what you need, what it costs |
| [Quick start](https://github.com/DemianosHB/neodysk/wiki/Quick-Start) · [NAS platforms](https://github.com/DemianosHB/neodysk/wiki/NAS-Platforms) · [Upgrade from 1.x](https://github.com/DemianosHB/neodysk/wiki/Upgrade-from-1x) | Install, first run on a NAS, migration |
| [Connect Arr apps](https://github.com/DemianosHB/neodysk/wiki/Connect-Arr-Apps) · [Media servers](https://github.com/DemianosHB/neodysk/wiki/Media-Servers) | Sonarr, Radarr & Co.; Plex, Jellyfin, Emby, Kodi |
| [Search and profiles](https://github.com/DemianosHB/neodysk/wiki/Search-and-Profiles) · [Stremio addons](https://github.com/DemianosHB/neodysk/wiki/Stremio-Addons) · [Watchtower, Warden and Preflight](https://github.com/DemianosHB/neodysk/wiki/Watchtower-Warden-and-Preflight) | The fork's search and automation features |
| [Configuration](https://github.com/DemianosHB/neodysk/wiki/Configuration) · [Settings reference](https://github.com/DemianosHB/neodysk/wiki/Settings-Reference) | Config directory, env vars, every fork setting |
| [Updates and backups](https://github.com/DemianosHB/neodysk/wiki/Updates-and-Backups) · [Troubleshooting](https://github.com/DemianosHB/neodysk/wiki/Troubleshooting) · [FAQ](https://github.com/DemianosHB/neodysk/wiki/FAQ) | Day two |
| [Development](https://github.com/DemianosHB/neodysk/wiki/Development) · [Architecture](https://github.com/DemianosHB/neodysk/wiki/Architecture) · [API reference](https://github.com/DemianosHB/neodysk/wiki/API-Reference) · [Contributing](https://github.com/DemianosHB/neodysk/wiki/Contributing) | For contributors |

Upstream's own docs: [infinidysk.com](https://www.infinidysk.com/). The wiki pages are kept in [`rust/docs/`](rust/docs) and published to the wiki on every merge.

## Inside this branch

| Path | What it is |
|---|---|
| [rust/crates/](rust/crates/) | The workspace: `infinidysk` (product binary) plus libraries — NNTP, yEnc, streaming, archives, PAR2, queue, health, Arr client, VFS, FUSE mount, WebDAV, database, search, indexer, profiles, proxy, 1.x importer ([Architecture](https://github.com/DemianosHB/neodysk/wiki/Architecture)) |
| [rust/ui/](rust/ui/) | The web UI |
| [rust/docs/](rust/docs/) | The wiki pages |
| [rust/deploy/](rust/deploy/) | The ready-to-run compose template, the WebDAV-only and update-overlay variants, and the Unraid template |
| [rust/AGENTS.md](rust/AGENTS.md) | Rules for AI agents and humans working in `rust/` |
| [rust/PORTING.md](rust/PORTING.md) | Port plan and per-feature status of the v1 → Rust port |
| [rust/DESIGN.md](rust/DESIGN.md) · [rust/PRODUCT.md](rust/PRODUCT.md) | UI design rules · product definition |
| [rust/CHANGELOG.md](rust/CHANGELOG.md) | Technical changelog, written by release-please |

## Development

PRs target `rust`; CI is the *Rust CI* workflow (`.github/workflows/rust-ci.yml`). Read [rust/AGENTS.md](rust/AGENTS.md) before changing anything — it also defines the commit conventions. Setup, UI development, fuzzing and benchmarks: [wiki: Development](https://github.com/DemianosHB/neodysk/wiki/Development).

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

**Every PR must check this README and the wiki pages the change affects and update them in the same PR** — the checklist in [`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md) enforces this. Edit wiki pages under [`rust/docs/`](rust/docs), never in the wiki UI. See [Contributing](https://github.com/DemianosHB/neodysk/wiki/Contributing).

## Reporting problems

- **This fork's features** (search, Watchtower, …) and anything on the `rust` branch: [github.com/DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues)
- **Upstream behavior**: [github.com/infinidysk/infinidysk/issues](https://github.com/infinidysk/infinidysk/issues)

Include the image tag, a support pack from the System page and, for playback problems, a read trace. Never post provider passwords or API keys, and describe a file instead of naming its release. See [wiki: Troubleshooting](https://github.com/DemianosHB/neodysk/wiki/Troubleshooting) and [Support](https://github.com/DemianosHB/neodysk/wiki/Support).

## Security

Report vulnerabilities privately — see [SECURITY.md](SECURITY.md), which also lists the accepted risks. Operational notes (WebDAV lockout, redacted logs, NZB fetch allowlist, backups as secrets): [wiki: Security and responsible use](https://github.com/DemianosHB/neodysk/wiki/Security-and-Responsible-Use).

## Legal and responsible use

This software is a general-purpose, self-hosted tool: it streams whatever NZB content the Usenet providers and indexers you configure expose, using your own accounts. This repository hosts no content itself and does not provide, link to, or endorse any copyrighted material.

You are solely responsible for the content you access with it — only use it with content you have the legal right to download and stream in your jurisdiction. The maintainers do not condone piracy and will not support users suspected of engaging in copyright infringement.

If you believe material in this repository infringes your rights, please report it via [GitHub's DMCA takedown process](https://docs.github.com/en/site-policy/dmca-takedowns) or by opening an issue, and it will be acted on promptly.

## Credits

Many thanks to the [infinidysk](https://github.com/infinidysk/infinidysk) team and all upstream contributors — this fork builds entirely on their 2.x Rust rewrite and the v1 line it grew out of, and would not exist without their work.

## License

MIT — see [LICENSE](LICENSE).
