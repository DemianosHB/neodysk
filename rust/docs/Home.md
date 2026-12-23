# neodysk wiki

**neodysk** is the DemianosHB fork of [infinidysk](https://github.com/infinidysk/infinidysk): a Usenet-backed virtual filesystem. Sonarr, Radarr and other Arr apps add it as a SABnzbd download client; your media server reads the files over a native FUSE mount or WebDAV while neodysk streams them from your Usenet providers on demand — nothing is downloaded to disk first.

This repository has one active line; the 1.x line is archived:

| Ref | Line | Status |
|---|---|---|
| [`rust`](https://github.com/DemianosHB/neodysk/tree/rust) | Rust line — active development, target for PRs | active |
| [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) (tag) | C# 1.x | archived |

The images differ too: the Rust line publishes `ghcr.io/demianoshb/neodysk-rust` (stable `vX.Y.Z` and pre-release `vX.Y.Z-beta.N` tags, see [Versioning](Whats-New#versioning)), the archived 1.x line published `ghcr.io/demianoshb/neodysk`.

> [!IMPORTANT]
> **This fork is vibe-coded.** It is developed with AI coding agents (Mistral Vibe), not hand-written commit by commit. Expect the code, commits and review depth to differ from upstream — use it at your own risk and please report issues you find.

## Wiki pages

**Getting started**
- [What is neodysk?](What-is-neodysk) — the idea in plain language, and why use it
- [Prerequisites](Prerequisites) — Docker host, Usenet provider, indexers, typical costs
- [System requirements](System-Requirements) — hardware, disk, bandwidth, required permissions
- [Quick start](Quick-Start) — install with Docker, first run, providers, Arr apps
- [NAS platforms](NAS-Platforms) — install on Unraid, TrueNAS SCALE or Synology
- [Upgrade from 1.x](Upgrade-from-1x) — migration and the one-time importer

**Using neodysk**
- [Connect Arr apps](Connect-Arr-Apps) — Sonarr, Radarr & Co. as a SABnzbd download client, Arr instances, webhooks
- [Media servers](Media-Servers) — Plex, Jellyfin, Emby, Kodi: symlink or STRM mode, subtitles, credentials
- [Streaming only](Streaming-Only) — click to playback without Arr apps: the shortest path from install to first stream
- [Stremio addons](Stremio-Addons) — Nuvio, Streamio, AIOStreams via the search-profile addon manifest
- [Search and profiles](Search-and-Profiles) — indexers, search profiles and manual search
- [Everyday usage](Everyday-Usage) — watching, requesting, searching, library health
- [Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight) — automatic grabs, the dead-release list and background verification
- [Direct play and failover](Direct-play-and-failover) — how a play click streams a release, and what happens when it stalls
- [Configuration](Configuration) — config directory, environment variables, proxy, experiments
- [Settings reference](Settings-Reference) — every setting with its default and environment variable
- [Accounts and access](Accounts-and-Access) — users, roles, API keys, read-only WebDAV credential
- [Remote access](Remote-Access) — VPN and HTTPS reverse proxy for safe access from anywhere
- [Elfhosted and managed hosting](Elfhosted) — run neodysk on a managed app platform with its own subdomain, auth proxy and persistent storage
- [WebDAV-only operation](WebDAV-Only) — run without the FUSE mount on hosts that cannot pass `/dev/fuse`
- [HTTPS and certificates](HTTPS-and-Certificates) — serve the web interface over HTTPS with a generated or your own certificate
- [Indexer feeds](Indexer-Feeds) — watch indexer RSS feeds and enqueue new releases with one click
- [Watchlists](Watchlists) — find releases for the titles on a Trakt, MDBList or Plex watchlist
- [NNTP access](NNTP-Access) — the NNTP listener and scoped, revocable tokens for external Usenet clients
- [Notifications](Notifications) — Discord, Slack, Telegram, Pushover, Gotify, ntfy and webhook alerts for health/repair/grab events
- [Updates and backups](Updates-and-Backups) — upgrading safely, automatic updates (Diun, Watchtower), backups, restore
- [Features](Features) — what the fork adds on top of upstream 2.x
- [Metrics and dashboards](Metrics-and-Dashboards) — Prometheus metrics, Grafana queries and alert rules
- [Monitoring API](Monitoring-API) — a small, stable status endpoint for Home Assistant and uptime monitors

**Help**
- [FAQ](FAQ) — frequently asked questions
- [Glossary](Glossary) — plain-language definitions of the terms used in this wiki
- [Troubleshooting](Troubleshooting) — how to report problems, support packs, read traces
- [Support](Support) — where to get help and what to include in a report
- [What's new](Whats-New) — release highlights and versioning
- [Roadmap](Roadmap) — community feature research (Dec 2026): what was asked for and how it was built

**About the project**
- [Fork vs upstream](Fork-vs-Upstream) — feature comparison table
- [Porting status](Porting-Status) — v1 → Rust port status per feature
- [Architecture](Architecture) — workspace crates and how a read flows through the system
- [Performance](Performance) — measured figures vs the 1.x (C#) baselines
- [Security and responsible use](Security-and-Responsible-Use) — legal notes

**Developers**
- [Development](Development) — local setup, build, test, UI development
- [API reference](API-Reference) — the HTTP surfaces and their routes
- [Contributing](Contributing) — PR rules (including the wiki/README documentation rule)

## Links

- Repository: [DemianosHB/neodysk](https://github.com/DemianosHB/neodysk)
- Issues: [DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues)
- Releases and images: [releases](https://github.com/DemianosHB/neodysk/releases) · [ghcr.io/demianoshb/neodysk-rust](https://github.com/DemianosHB/neodysk/pkgs/container/neodysk-rust)
- Upstream docs: [infinidysk.com](https://www.infinidysk.com/) · [upstream repo](https://github.com/infinidysk/infinidysk)
- Repository README: [README.md](https://github.com/DemianosHB/neodysk/blob/rust/README.md) · porting plan: [rust/PORTING.md](https://github.com/DemianosHB/neodysk/blob/rust/rust/PORTING.md)
