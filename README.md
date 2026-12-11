<p align="center">
  <img src="rust/ui/public/logo.svg" width="128" alt="neodysk logo" />
</p>

<h1 align="center">neodysk</h1>

<p align="center"><strong>Your media library, streamed from Usenet — plus the search, indexer and watchlist features upstream 2.x does not plan.</strong></p>

<p align="center">
  <a href="https://github.com/DemianosHB/neodysk/releases"><img alt="Latest 2.x release" src="https://img.shields.io/github/v/release/DemianosHB/neodysk?include_prereleases&filter=v2*&label=2.x" /></a>
  <a href="https://github.com/DemianosHB/neodysk/actions/workflows/rust-ci.yml?branch=rust"><img alt="CI status" src="https://img.shields.io/github/actions/workflow/status/DemianosHB/neodysk/rust-ci.yml?branch=rust&label=CI" /></a>
  <a href="https://github.com/DemianosHB/neodysk/pkgs/container/neodysk-rust"><img alt="Docker image" src="https://img.shields.io/badge/ghcr.io-demianoshb%2Fneodysk--rust-blue?logo=docker&logoColor=white" /></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/github/license/DemianosHB/neodysk" /></a>
</p>

<p align="center">
  <a href="rust/README.md">Product README</a> ·
  <a href="https://github.com/DemianosHB/neodysk/wiki">Wiki</a> ·
  <a href="#fork-vs-upstream">Fork vs upstream</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="rust/PORTING.md">Porting plan</a> ·
  <a href="https://www.infinidysk.com/">Docs (upstream)</a> ·
  <a href="https://github.com/infinidysk/infinidysk">Upstream</a> ·
  <a href="https://github.com/DemianosHB/neodysk/issues">Issues</a>
</p>

neodysk is a Usenet-backed virtual filesystem. Sonarr, Radarr and other Arr apps add it as a SABnzbd download client; your media server then reads the files over a native FUSE mount or WebDAV while neodysk streams them from your Usenet providers on demand — nothing is downloaded to disk first.

This repository is the **DemianosHB fork** of [infinidysk/infinidysk](https://github.com/infinidysk/infinidysk). The `rust` branch (the branch you are reading) is the fork's **Rust 2.x line**: upstream's 2.x rewrite, with the v1-only features ported back on top in Rust. The C# 1.x line is archived as the [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag.

> [!IMPORTANT]
> **This fork is vibe-coded.** It is developed with AI coding agents (Mistral Vibe), not hand-written commit by commit. Expect the code, commits and review depth to differ from upstream — use it at your own risk and please report issues you find.

## Fork vs upstream

The 2.x base is vendored from upstream `main` at `89db517` (originally with the `rapidyenc` submodule content inlined; yEnc moved to the external `simd-yenc` crate with the port of upstream #1976, so the tree builds standalone without CMake). On top, this fork ports the features upstream 2.x explicitly does not plan (see its [feature comparison](https://www.infinidysk.com/v2/whats-new/#feature-comparison)); the archived C# code (tag `v1-archive`) is the specification for them.

| Area | Upstream infinidysk 2.x | This fork (`rust` branch) |
|---|---|---|
| Indexer search (Newznab), Prowlarr pull-sync, search profiles | Not planned | **Ported** — `crates/indexer`, `crates/search`, `crates/profiles` |
| Stremio addon + Newznab adapter routes, play routes | Not planned | **Ported** — `/adapters/…`, `/api/search/…` in `crates/infinidysk` |
| Watchtower, Preflight, Warden (+ the Watchdog log behind them) | Not planned | **Ported** — `crates/db` + routes in `crates/infinidysk` |
| Web UI pages for all of the above | — | **Ported** — `rust/ui/src/pages/` |
| Archived NZB uploads: a ZIP, RAR or 7z holding NZBs is unpacked and every NZB becomes its own queue job, named after the member | — | **New** — SAB `addfile` and `POST /api/v1/queue`, `crates/queue/src/nzb/container.rs` |
| SOCKS5 outbound proxy with bypass list, for NNTP, indexer and NZB-fetch traffic | — | **Ported** — `crates/proxy`, `proxy.socks5` / `proxy.socks5_bypass` |
| Read-ahead PAR2 repair (repair first, failover second) | PAR2 repair experiment only | **Ported** — `crates/stream/src/readahead.rs` |
| Pin to disk: keep selected files in the disk cache permanently (prefetched whole, exempt from eviction) | — | **New** — Explorer → Pin to disk, `performance.pin_cache_gb` |
| Subtitles: embedded MKV/WebM tracks and sidecar sub files served as separate files over WebDAV/FUSE (`Movie.de.srt` next to `Movie.mkv`), an embedded track streaming its cues as they are demuxed and then served from a cache, plus a Stremio `subtitles` addon resource — installation stays a custom addon | — | **New** — `library.subtitles` (default on), `crates/core` (`matroska.rs`), `crates/vfs`, `crates/forkapi` |
| Searchable catalog in the Stremio addon: search the profile's indexers from inside Stremio/Nuvio, play the hits through the ordinary stream route — still the same custom addon | — | **New** — `catalog` resource with `search`/`skip` extras, `crates/forkapi` (`search.rs`, `play.rs`), `crates/profiles` |
| Season packs: a release holding several episodes is handed off episode by episode, as `<series>/Season NN/<series> SxxEyy` in the STRM folder and in the `/completed-symlinks` mirror, so Sonarr imports every episode | — | **New** — `imports.season_pack_split` (default on), `crates/core/src/episode.rs`, `crates/vfs/src/pack.rs`, `crates/infinidysk/src/handoff.rs` |
| STRM handoff file permissions | `0644`/`0755` regression ([infinidysk#1969](https://github.com/infinidysk/infinidysk/issues/1969)), no way to give a media group write access | Fixed: `0666`/`0777` with `imports.umask` for the group bits and optional `imports.handoff_permissions` for one exact mode |
| Smaller v1 parity items | — | WebDAV idle timeout on streamed reads, play URLs built from the request host, unread-download tracking |

Per-feature port status — what is done and where it deviates from v1: [rust/PORTING.md](rust/PORTING.md). Wiki pages: [Fork vs upstream](https://github.com/DemianosHB/neodysk/wiki/Fork-vs-Upstream) · [Porting status](https://github.com/DemianosHB/neodysk/wiki/Porting-Status).

New `feat`/`fix`/`perf` commits, dependency bumps (`chore(deps)`, `build(deps)`) and chores that net at least 500 code lines on upstream `main` are scanned automatically by the *Rust upstream check* workflow ([`.github/workflows/rust-upstream-check.yml`](.github/workflows/rust-upstream-check.yml), daily): commits that affect files under `rust/` and are not ported yet are filed as issues with the `upstream` label. The net-line rule catches real behaviour shipped behind a `chore` type, while a module split or a translation extraction nets ~0 and stays ignored. The scan re-checks the last 14 days below its watermark, so a commit skipped earlier is filed on a later run instead of being lost.

Images and tags differ too: this fork publishes **`ghcr.io/demianoshb/neodysk-rust`** (semver tags cut by release-please, e.g. `v2.0.2` stable or `v2.0.2-beta.0` pre-release, each published tag also moving `latest`; `rust-dev` from manual workflow runs on `rust`), kept separate from upstream's `ghcr.io/infinidysk/infinidysk-next` and from this fork's v1 image `ghcr.io/demianoshb/neodysk`.

## Quick start

```yaml
services:
  neodysk:
    image: ghcr.io/demianoshb/neodysk-rust:latest
    container_name: neodysk
    restart: unless-stopped
    environment:
      PUID: 1000
      PGID: 1000
      TZ: Etc/UTC # your time zone, e.g. Europe/Oslo; the maintenance window follows it
    ports:
      - "3000:3000"
    volumes:
      - ./config:/config
      - /mnt:/mnt:rshared
      - /sys/devices/virtual/bdi:/sys/devices/virtual/bdi:rw
    devices:
      - /dev/fuse:/dev/fuse
    cap_add:
      - SYS_ADMIN
    security_opt:
      - apparmor:unconfined
```

Open `http://<host>:3000`, create the admin account, then add your providers. Do this before exposing the port to an untrusted network: until an admin exists, anyone who reaches the page can create one.

| | |
|---|---|
| **Port** | `3000`, shared by the UI, the SABnzbd API and WebDAV |
| **Mount** | The library is mounted at `/mnt/infinidysk` |
| **Image** | `ghcr.io/demianoshb/neodysk-rust`, for Linux x64 and arm64 |

Full walkthrough, mount and tag details: [rust/README.md](rust/README.md#quick-start). Step-by-step install and first-run guide: [wiki: Quick start](https://github.com/DemianosHB/neodysk/wiki/Quick-Start).

## Branches

| Ref | Line | Image |
|---|---|---|
| [`rust`](https://github.com/DemianosHB/neodysk/tree/rust) (this branch) | Rust 2.x — active development, target for PRs | `ghcr.io/demianoshb/neodysk-rust` |
| [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) (tag) | C# 1.x — archived | `ghcr.io/demianoshb/neodysk` |

## Inside this branch

| Path | What it is |
|---|---|
| [rust/README.md](rust/README.md) | Product README: features, status, full setup, development |
| [rust/PORTING.md](rust/PORTING.md) | Port plan and per-feature status of the v1 → Rust port |
| [rust/AGENTS.md](rust/AGENTS.md) | Rules for AI agents and humans working in `rust/` |
| [rust/DESIGN.md](rust/DESIGN.md) · [rust/PRODUCT.md](rust/PRODUCT.md) | UI design rules · product definition |
| [rust/crates/](rust/crates/) | The workspace: `infinidysk` (product binary) plus libraries — NNTP, yEnc, streaming, archives, PAR2, queue, health, Arr client, VFS, FUSE mount, WebDAV, database, search, indexer, profiles, proxy, 1.x importer |
| [rust/ui/](rust/ui/) | The web UI |

## Wiki

The [GitHub wiki](https://github.com/DemianosHB/neodysk/wiki) holds the user and contributor guides:

| Page | Content |
|---|---|
| [What is neodysk?](https://github.com/DemianosHB/neodysk/wiki/What-is-neodysk) | The idea in plain language, and why use it |
| [Prerequisites](https://github.com/DemianosHB/neodysk/wiki/Prerequisites) | Docker host, Usenet provider, indexers, typical costs |
| [System requirements](https://github.com/DemianosHB/neodysk/wiki/System-Requirements) | Hardware, disk, bandwidth, required permissions |
| [Quick start](https://github.com/DemianosHB/neodysk/wiki/Quick-Start) | Docker install, first run, providers, Arr apps |
| [Connect Arr apps](https://github.com/DemianosHB/neodysk/wiki/Connect%E2%80%90Arr%E2%80%90Apps) | Sonarr, Radarr & Co. as a SABnzbd download client, Arr instances, webhooks |
| [Stremio addons](https://github.com/DemianosHB/neodysk/wiki/Stremio%E2%80%90Addons) | Nuvio, Streamio, AiOstreams via the search-profile addon manifest |
| [Search and profiles](https://github.com/DemianosHB/neodysk/wiki/Search-and-Profiles) | Indexers, search profiles and manual search |
| [Everyday usage](https://github.com/DemianosHB/neodysk/wiki/Everyday-Usage) | Watching, requesting, searching, library health |
| [Watchtower, Warden and Preflight](https://github.com/DemianosHB/neodysk/wiki/Watchtower-Warden-and-Preflight) | Automatic grabs, the dead-release list and background verification |
| [Direct play and failover](https://github.com/DemianosHB/neodysk/wiki/Direct-play-and-failover) | How a play click streams, stall failover, healed geometry |
| [Configuration](https://github.com/DemianosHB/neodysk/wiki/Configuration) | Config directory, env vars, providers, proxy, experiments |
| [Accounts and access](https://github.com/DemianosHB/neodysk/wiki/Accounts-and-Access) | Users, roles, API keys, read-only WebDAV credential |
| [Remote access](https://github.com/DemianosHB/neodysk/wiki/Remote-Access) | VPN and HTTPS reverse proxy for safe access from anywhere |
| [Notifications](https://github.com/DemianosHB/neodysk/wiki/Notifications) | Gotify, ntfy and webhook alerts |
| [Updates and backups](https://github.com/DemianosHB/neodysk/wiki/Updates-and-Backups) | Upgrading safely, backups, restore |
| [Features](https://github.com/DemianosHB/neodysk/wiki/Features) | What the fork adds on top of upstream 2.x |
| [Metrics and dashboards](https://github.com/DemianosHB/neodysk/wiki/Metrics-and-Dashboards) | Prometheus metrics, Grafana queries and alert rules |
| [FAQ](https://github.com/DemianosHB/neodysk/wiki/FAQ) | Frequently asked questions |
| [Glossary](https://github.com/DemianosHB/neodysk/wiki/Glossary) | Plain-language definitions of the terms used in the wiki |
| [Troubleshooting](https://github.com/DemianosHB/neodysk/wiki/Troubleshooting) | Reporting problems, support packs, read traces |
| [Support](https://github.com/DemianosHB/neodysk/wiki/Support) | Where to get help and what to include in a report |
| [What's new](https://github.com/DemianosHB/neodysk/wiki/Whats-New) | Release highlights and versioning |
| [Roadmap](https://github.com/DemianosHB/neodysk/wiki/Roadmap) | Prioritized community feature wishlist |
| [Fork vs upstream](https://github.com/DemianosHB/neodysk/wiki/Fork-vs-Upstream) | Feature comparison, images, branches |
| [Architecture](https://github.com/DemianosHB/neodysk/wiki/Architecture) | Workspace crates and the read path |
| [Porting status](https://github.com/DemianosHB/neodysk/wiki/Porting-Status) | v1 → Rust port status per feature |
| [Performance](https://github.com/DemianosHB/neodysk/wiki/performance) | Measured performance vs the 1.x (C#) baselines, refreshed per release |
| [Development](https://github.com/DemianosHB/neodysk/wiki/Development) | Local setup, build, tests, UI development |
| [API reference](https://github.com/DemianosHB/neodysk/wiki/API-Reference) | The HTTP surfaces and their routes |
| [Contributing](https://github.com/DemianosHB/neodysk/wiki/Contributing) | PR rules — every PR checks README + wiki |
| [Upgrade from 1.x](https://github.com/DemianosHB/neodysk/wiki/Upgrade-from-1x) | Migration and the one-time importer |
| [Security and responsible use](https://github.com/DemianosHB/neodysk/wiki/Security-and-Responsible-Use) | Legal notes and operational security |

## Development

PRs target `rust` (the 1.x line is archived as `v1-archive` and no longer receives fixes); CI is the *Rust CI* workflow (`.github/workflows/rust-ci.yml`). Read [rust/AGENTS.md](rust/AGENTS.md) before changing anything — it also defines the commit conventions.

**Every PR must check `README.md` and the [wiki](https://github.com/DemianosHB/neodysk/wiki) pages the change affects and update them when needed** — the checklist in [`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md) enforces this. Wiki guides: [Development](https://github.com/DemianosHB/neodysk/wiki/Development) · [Contributing](https://github.com/DemianosHB/neodysk/wiki/Contributing).

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## Reporting problems

- **This fork's features** (search, Watchtower, …) and anything on the `rust` branch: [github.com/DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues)
- **Upstream behavior**: [github.com/infinidysk/infinidysk/issues](https://github.com/infinidysk/infinidysk/issues)

Include the image tag and a support pack from the System page. Never post provider passwords or API keys. See [wiki: Troubleshooting](https://github.com/DemianosHB/neodysk/wiki/Troubleshooting) for details.

## Legal and responsible use

This software is a general-purpose, self-hosted tool: it streams whatever NZB content the Usenet providers and indexers you configure expose, using your own accounts. This repository hosts no content itself and does not provide, link to, or endorse any copyrighted material.

You are solely responsible for the content you access with it — only use it with content you have the legal right to download and stream in your jurisdiction. The maintainers do not condone piracy and will not support users suspected of engaging in copyright infringement.

If you believe material in this repository infringes your rights, please report it via [GitHub's DMCA takedown process](https://docs.github.com/en/site-policy/dmca-takedowns) or by opening an issue, and it will be acted on promptly.

## Credits

Many thanks to the [infinidysk](https://github.com/infinidysk/infinidysk) team and all upstream contributors — this fork builds entirely on their 2.x Rust rewrite and the v1 line it grew out of, and would not exist without their work.

## License

MIT — see [LICENSE](LICENSE).
