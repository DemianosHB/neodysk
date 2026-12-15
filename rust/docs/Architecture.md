# Architecture

The `rust` branch is a single Rust workspace under [`rust/`](https://github.com/DemianosHB/neodysk/tree/rust). The product binary is `crates/infinidysk`; it embeds the web UI from `rust/ui/dist` (React + Vite SPA). Everything else is a library crate, and dependencies point downward only.

## Data flow

```
Sonarr/Radarr/… ──SABnzbd API (/api?mode=…)──▶ queue (NZB import, stored RAR/7z members, PAR2)
                                                        │
media server ◀──FUSE mount / WebDAV (/view, /content)── vfs ◀── stream (yEnc decode, read-ahead, PAR2 repair)
                                                        ▲
                                              NNTP provider pool (crates/nntp, cascade priority levels)
```

A read never downloads the release to disk first: the VFS serves segments on demand from the streaming engine, which pulls articles from the provider pool (priority levels act as pools; the next level is tried only after a level misses).

## Crates (`rust/crates/`)

| Crate | What it is |
|---|---|
| `infinidysk` | Product binary: admin API, WebDAV/FUSE wiring, embedded UI, the `healthcheck` CLI probe |
| `auth` | Admin login and SSO (`infinidysk_auth`, re-exported as the binary's `auth` and `oidc`): password and OIDC sign-in, session cookies, the admin API key, the role gates, `ApiError` (#394) |
| `forkapi` | v1-fork API routes split out of the binary (SABnzbd API, `/healthz`, search, play, Prowlarr sync, warden, watchdog, watchtower, play's failover driver; #73, #394) |
| `config` | Settings store (`infinidysk_config`, re-exported as the binary's `config`): defaults, database and `INFINIDYSK__…` layers, validation, secret masking, the file modes a write applies (#394) |
| `nntp` | NNTP client and provider pool (RFC 3977), circuit breaker, provider catalog |
| `yenc` | yEnc decode (FFI crate) |
| `stream` | Streaming engine: segments, prefetch, read-ahead PAR2 (`readahead.rs`) |
| `archive` | RAR4/RAR5/7z stored-member extraction |
| `par2` | PAR2 verify + repair |
| `queue` | Download queue / NZB import |
| `health` | Health checks, repair scheduling and the manual library-wide scan (`src/scan.rs`) |
| `arr` | Arr client (queue management, webhooks, reconciliation) |
| `vfs` | Virtual filesystem shared by FUSE and WebDAV |
| `mount` | FUSE mount (`/mnt/infinidysk`) |
| `webdav` | WebDAV server |
| `db` | SQLite + PostgreSQL (sqlx), migrations, watchtower/watchdog tables |
| `core` | Shared types/config (`url::secure` URL checks, `secret::same` constant-time compare, `proxy` trusted-proxy client IP, `password` C# legacy and `WebDAV` HMAC password hashes) |
| `allocator` | Memory accounting |
| `search` | Search result domain logic: language, quality, sorting, results |
| `settings` | Pure settings section structs shared by the binary's config and the forkapi modules (watchtower, preflight, play) |
| `indexer` | Newznab HTTP client, Prowlarr pull-sync, result filter |
| `profiles` | Search profiles: matching, exclude patterns, rate limits, hit tracking, resolvers |
| `http` | Shared outbound HTTP: cached clients that follow the proxy setting, bounded body reads |
| `proxy` | SOCKS5 outbound proxy + bypass matcher |
| `import` | One-time 1.x (C#) config/library/history importer |
| `bench`, `testkit` | Benchmarks and loopback test NNTP server |

## UI

`rust/ui/` is a React + Vite single-page app (shadcn/ui on Tailwind). Its style source of truth is [`rust/DESIGN.md`](https://github.com/DemianosHB/neodysk/blob/rust/rust/DESIGN.md) — read it before adding or changing UI, and amend it in the same commit when the design changes.

## Rules that shape the code

The binding rules are in [`rust/AGENTS.md`](https://github.com/DemianosHB/neodysk/blob/rust/rust/AGENTS.md): SABnzbd compatibility as the truthstone for NZB handling, one global cache layer below delivery, blobs carrying their own schema version, decimal bytes (MB/s) in the UI, "unowned/unlinked" instead of "orphan", cascade routing always on, playback performance over memory usage, no `unwrap` outside tests, structured `tracing` logs that never contain secrets.