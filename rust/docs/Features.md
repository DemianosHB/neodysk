# Features

Two layers: the upstream 2.x base (vendored from [infinidysk](https://github.com/infinidysk/infinidysk) `main`), plus what this fork adds on top — v1 features ported back to Rust, and new features that exist in neither. See [Fork vs upstream](Fork-vs-Upstream) for the comparison table and [Porting status](Porting-Status) for per-feature detail.

## Upstream 2.x base

- Streaming over the built-in **FUSE mount** and **WebDAV**, one shared memory/disk segment cache for both
- **SABnzbd-compatible API** for Sonarr, Radarr, Lidarr, Whisparr, Sportarr, Chaptarr
- Symlink or STRM import; NZBs with plain files, multipart files and archive members that stream on demand: stored RAR4/RAR5/7z members, deflate-compressed ZIP members, LZMA2-compressed 7z members and **packed (compressed) RAR4/RAR5 members** via unrar-rs — including password-protected members when the NZB name carries the `{{password}}`. Only encrypted members and unsupported archive methods (solid/LZMA1 7z, split ZIPs) cannot be streamed and are rejected with a clear reason. Toggle with `archives.stream_compressed` (default on, env `INFINIDYSK__ARCHIVES__STREAM_COMPRESSED`).
- Provider catalog with backbones, priority levels, speed limits, quotas, plus speed tests and connection/pipeline auto-tune: while a test runs, a benchmark gate pauses queue imports, health checks and watchtower cycles so the test gets the provider's full connection budget; a tune sweeps port/security combos x connection counts and pipeline depths (skipping ports the provider does not support), saves the best depth and offers the best combo to apply, with a warning before a plain (non-SSL) combo is applied
- Health checks with media analysis, replacement through the Arr, PAR2 repair (experiment); automatic Arr replacements are capped at 3 per episode, movie, album or book per Arr in any 14 days — at the limit the file is kept and moves to Needs action on the Health page — listed with its count, paged 50 at a time, with why repair gave up, and updated live as files change — and **Repair via Arr** allows one more attempt past it — and a replacement's first conclusive health check is reported in the replaced file's history; this fork adds a manual library-wide availability scan (**Scan library** on the Health page) on top
- Arr queue management, webhooks, daily library reconciliation
- SQLite + PostgreSQL, accounts, OIDC SSO, optional local-network sign-in bypass
- Backup/restore (SQLite), scheduled maintenance, Prometheus metrics at `/metrics` (see [Metrics and dashboards](Metrics-and-Dashboards)), read traces, support packs
- One-time import of a 1.x config/library/history
- Outbound notifications to Gotify, ntfy or any webhook (health, repair, watchtower, import events) — Settings → Notifications

## Ported by this fork (not planned upstream)

| Feature | Where |
|---|---|
| Indexer search over Newznab (`/api/search-indexers`) | `crates/indexer`, `crates/profiles` |
| Prowlarr pull-sync of indexers and profiles | `crates/indexer` (`prowlarr.rs`, `sync.rs`) |
| Search profiles (quality/language sorting, exclude patterns, strict matching, fallback queries, external-ID resolvers) | `crates/search`, `crates/profiles` |
| Stremio addon + Newznab adapter routes (`/adapters/…`) and play routes (`/api/search/…/nzb/…nzb`, `play/…mkv`) — stream entries carry release name, size, parsed quality, `fileIdx`, availability and PAR2 info for AIOStreams/Nuvio labels, play URLs honor `play.base-url` behind a reverse proxy, and live sessions are inspectable via **System → Sessions** / `/api/v1/sessions` — see [Stremio addons](Stremio‑Addons) | `crates/forkapi` (`search.rs`, `play.rs`), `crates/vfs` |
| On-demand play streaming (`play.stream_mode=direct`): serves the verified winner straight from Usenet, range-capable, with stall failover — a stalled read swaps the running stream to the next candidate of the content group mid-stream, and a swapped-to release that stalls too fails over again, one hop per stall, all within `play.total_budget_seconds`. Archive-packed releases get their RAR/7z headers inspected on the fly; the inspection cap is `play.archive_inspect_timeout_seconds` (default 20, clamp 5–600) plus `play.archive_inspect_timeout_seconds_per_gb` (default 2, clamp 0–60) per declared GB, never outliving `play.total_budget_seconds`. Releases whose NZB segment sizes are wrong ("untrusted layout") are healed once per file: a provider quorum measures the posted geometry (parallel probe, no sequential provider sweep) and caches it per content hash — a plain video file by its own segment ids, a stored archive member by the ids covering its volumes, so members of the same volumes share the measurement (`play.geometry-cache-ttl-seconds`, default 3600, clamp 60–86400, env `INFINIDYSK__PLAY__GEOMETRY_CACHE_TTL_SECONDS`), so every later direct play of the same file starts with the first byte immediately; watchtower pre-measures it in the background when it warms a verified release | `crates/forkapi/src/play.rs`, `crates/forkapi/src/failover.rs`, `crates/stream/src/geometry.rs`, `crates/nntp/src/client.rs` |
ZIP members with deflate compression stream too (`archives.stream_compressed`, default on; env `INFINIDYSK__ARCHIVES__STREAM_COMPRESSED`); RAR-packed, encrypted and other compressed archives still fail with a clear reason.
| Watchtower, Preflight, Warden and the Watchdog log behind them | `crates/db` + routes, UI pages `watchtower`, `watchdog`, `warden` |
| SOCKS5 outbound proxy with bypass list for NNTP and indexer HTTP | `crates/proxy`, config `proxy.socks5` / `proxy.socks5_bypass` |
| Read-ahead PAR2 repair (repair first, failover second) while streaming | `crates/stream/src/readahead.rs` |
| STRM handoff file permissions fixed to `0666`/`0777` (upstream regression [infinidysk#1969](https://github.com/infinidysk/infinidysk/issues/1969)); optional `imports.handoff_permissions` | import path |
| Smaller v1 parity items: WebDAV idle timeout on streamed reads, play URLs built from the request host, unread-download tracking | various |

## New in this fork (in neither v1 nor upstream)

| Feature | Where |
|---|---|
| **Pin to disk** ("keep on disk"): a file can be pinned from the Explorer — a background prefetch downloads it whole into the disk cache through the normal streaming pipeline, and eviction (size and age) skips its segments, so playback serves it from disk and it survives restarts. Pinned rows show a pin icon, the System page shows the pinned size, and **Unpin from disk** makes the segments evictable again. `performance.pin_cache_gb` (default 0 = share the disk cache's whole limit, env `INFINIDYSK__PERFORMANCE__PIN_CACHE_GB`) caps the pinned bytes; a pin is refused with a clear error when that budget or the 1 GB free-space floor would be violated. API: `POST`/`DELETE /api/v1/files/{id}/pin` | `crates/stream` (`cache.rs`, `disk.rs`), `crates/db` (`items.pinned`), `crates/infinidysk` (`pin.rs`, `files.rs`), UI `explorer.tsx`, `performance.tsx`, `system.tsx` |
| **Subtitles over the mount and in the addon** (#192, #317): sidecar `.srt`/`.ass`/`.ssa`/`.vtt` files are served as the separate files they already are, and embedded text tracks of MKV/WebM videos appear as virtual sibling files in Plex-style naming (`Movie.de.srt`, `Movie.en.forced.srt`) in WebDAV PROPFIND listings and FUSE, extracted lazily at read time in their original format (SRT cues concatenated; ASS/WebVTT get a synthesized header). The Stremio addon manifest additionally advertises the `subtitles` resource (`/adapters/addon/{token}/subtitles/{type}/{id}.json`), listing each resolved release's languages with `/view` URLs that stream the subtitle — still installed as the same custom addon. Switch off with `library.subtitles` (default on, env `INFINIDYSK__LIBRARY__SUBTITLES`) | `crates/core` (`matroska.rs`, `subs.rs`), `crates/db` (`subs.rs`, `media_probes`), `crates/vfs` (`Node::Subtitle`, `Reader::Subtitles`), `crates/webdav`, `crates/forkapi` (`play.rs`), `crates/infinidysk` (`config.rs`) |

## Web UI pages

The UI (`rust/ui/`) has pages for overview, explorer, queue, providers, health, stats/performance/traces, arr, search, watchtower, watchdog, warden, settings (incl. fork and v1-behavior sections), system, player and notifications.