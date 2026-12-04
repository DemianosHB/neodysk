# neodysk wiki

**neodysk** is the DemianosHB fork of [infinidysk](https://github.com/infinidysk/infinidysk): a Usenet-backed virtual filesystem. Sonarr, Radarr and other Arr apps add it as a SABnzbd download client; your media server reads the files over a native FUSE mount or WebDAV while neodysk streams them from your Usenet providers on demand — nothing is downloaded to disk first.

This repository has one active line; the 1.x line is archived:

| Ref | Line | Status |
|---|---|---|
| [`rust`](https://github.com/DemianosHB/neodysk/tree/rust) | Rust 2.x — the active development line, target for PRs | active |
| [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) (tag) | C# 1.x | archived |

The images differ too: the Rust line publishes `ghcr.io/demianoshb/neodysk-rust` (semver tags (v2.X.X stable, v2.X.X-beta.0 pre-releases via prerelease-type: beta)), the archived 1.x line published `ghcr.io/demianoshb/neodysk`.

> [!IMPORTANT]
> **This fork is vibe-coded.** It is developed with AI coding agents (Mistral Vibe), not hand-written commit by commit. Expect the code, commits and review depth to differ from upstream — use it at your own risk and please report issues you find.

## Wiki pages

- [Quick start](Quick-Start) — install with Docker, first run, providers, Arr apps
- [Connect Arr apps](Connect‐Arr‐Apps) — Sonarr, Radarr & Co. as a SABnzbd download client, Arr instances, webhooks
- [Stremio addons](Stremio‐Addons) — Nuvio, Streamio, AiOstreams via the search-profile addon manifest
- [Configuration](Configuration) — config directory, environment variables, proxy, experiments
- [Features](Features) — what the fork adds on top of upstream 2.x
- [Roadmap](Roadmap) — community feature research (Dec 2026): prioritized wishlist with issue links
- [Fork vs upstream](Fork-vs-Upstream) — feature comparison table
- [Architecture](Architecture) — workspace crates and how a read flows through the system
- [Porting status](Porting-Status) — v1 → Rust port status per feature
- [Performance](performance) — measured figures vs the 1.x (C#) baselines, refreshed per release
- [Development](Development) — local setup, build, test, UI development
- [Contributing](Contributing) — PR rules (including the wiki/README documentation rule)
- [Upgrade from 1.x](Upgrade-from-1x) — migration and the one-time importer
- [Troubleshooting](Troubleshooting) — how to report problems, support packs, read traces
- [Security and responsible use](Security-and-Responsible-Use) — legal notes

## Links

- Repository: [DemianosHB/neodysk](https://github.com/DemianosHB/neodysk)
- Issues: [DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues)
- Releases and images: [releases](https://github.com/DemianosHB/neodysk/releases) · [ghcr.io/demianoshb/neodysk-rust](https://github.com/DemianosHB/neodysk/pkgs/container/neodysk-rust)
- Upstream docs: [infinidysk.com](https://www.infinidysk.com/) · [upstream repo](https://github.com/infinidysk/infinidysk)
- Product README: [README.md](https://github.com/DemianosHB/neodysk/blob/rust/README.md) · porting plan: [rust/PORTING.md](https://github.com/DemianosHB/neodysk/blob/rust/rust/PORTING.md)
