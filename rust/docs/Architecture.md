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

## Read-ahead window

The streaming engine keeps a window of segments in flight ahead of the reader. Since #1043 the window ramps progressively instead of stepping:

- An **open-ended** read opens with a byte floor — 8 MB for segments under 1 MiB, 16 MiB for segments at least 1 MiB — and grows the window to **2.5× the bytes delivered to the player**, reaching the full configured read-ahead at 24 MB delivered. On the Balanced and Max playback presets, a sustained direct read of a plain NZB file whose articles are at least 2,097,152 bytes can then grow to two positions per first-priority connection, capped at three times the preset window and the shared read-ahead budget. Low Resources, an explicit `performance.read_ahead_mb`, archives and other indirect readers keep the configured window. A seek inside the window keeps it; a seek outside resets the ramp to the opening floor. A non-strict, non-bulk step back of at most the opening byte floor (8 MB for small segments, 16 MiB for large ones) instead extends a non-empty window to the front. It keeps every fetch already ahead, the ramp and the delivered-byte count, queues the missed segments in reader order through the segment cache, and records no window restart. Under a per-stream connection limit, fetches still waiting for a connection are queued again behind the missed segments, so the next free connection goes to the reader's new head; a fetch that already holds a connection is never touched. The old head returns to read-ahead demand unless another reader shares its fetch. A genuinely lazy window with only its head queued, an empty window, and a longer step back restart as before. A geometry heal restarts while prepended state remains, but not after the extension has been consumed.
- A **bounded** range (the caller's range ends before the file does) opens the full configured window at once by default. WebDAV and direct-play HTTP readers instead use the same opening floor and delivered-byte ramp, capped at the configured read-ahead rather than the sustained direct-read ceiling. A range shorter than the floor is still queued whole, and nothing is queued past its end. Consecutive ranges of one file and client carry their delivered-byte progress when the next starts exactly where the last stopped; a gap or another client starts at the floor. Stored archive members and encrypted files carry it at the offsets the player reads, not the posted ones. A compressed member has no known compressed end, so it ramps within each request as an open-ended read does. Analysis, extraction, media probes and other non-player readers keep the existing bounded-read behavior.
- A read that opens on a **warm memory-cache prefix** stays lazy below 2 MB delivered: one segment in flight, no connection prewarm and no speculative prefetch, so a header probe or a re-open costs zero provider traffic while access checks, repair lookups, budgets and traces still run. Reading past 2 MB, or reaching the end of the cached prefix, wakes the ramp. The disk cache tier does not defer prefetch.
- During the **first 12 MB** of an open-ended read, read-ahead admission holds one body per socket (two on pools with 8 or fewer connections), so a seek that aborts the window drains little provider traffic; blocked reads, hedges, bounded reads and steady-state playback keep the full pipeline depth. At 12 MB delivered the cap lifts and queued waiters wake immediately.
- Archive wrappers pass an explicit bounded flag down to the segment reader, so an open-ended read over a stored or encrypted archive member stays on the ramp even when the volume layout holds trailing headers, footers or other members past the member's logical end.
- When another playback reader waits for budget bytes, a reader with ample ready data defers only new surplus read-ahead. At least two successors stay scheduled, with 2 MB of complete successors and at least half its charged bytes ready from the current position. The deferral leaves existing fetches and leases alone, and foreground reads keep their urgent path. Strict analysis and bulk work neither trigger nor receive this deferral. A contested refill also stops at the exclusive end of a bounded range.

The fork's read-ahead PAR2 repair (`readahead.rs`) widens the window on top of this ramp by the measured delivery rate × its window, capped by the in-flight article budget. Paced bounded player ranges keep the delivered-byte ramp instead, so repair cannot widen their speculative window.

## Pipelining

A command cannot be taken back once it is sent, so a connection does not fill its pipeline as far as it can. Each connection measures its latency and transfer rate and sends the next read-ahead request just before its replies would run dry, while the current reply is still arriving. Until it has measured both, it fills the pipeline as before.

- A request a player waits for, and a probe of a recovering provider, go out at once and may pass up to two older requests that were not sent yet.
- A reply that comes later than the measured latency explains stops the pacing until the latency has been measured again.
- What a player waits for goes to the connection whose replies end soonest, and may take up to a quarter more than the configured in-flight capacity when no older awaited request is queued.
- When a write fails while replies still arrive, the unsent requests move to another connection at once. Requests whose caller left are dropped unsent.

Pipeline depth, connection limits, article weights and the memory budget are the same as without pacing.

## First open after an import

The importer already holds each file's decoded layout, so it hands it to the VFS metadata cache when the import commits. The first open then needs no database read or decode. The entry is tagged with the blob epoch from before the commit: a health check or repair that rewrites the layout in the same moment makes the handed-over copy unreachable.

The in-memory article cache keeps half of its budget for recently added articles, so a library scan does not push out the articles of a fresh import. Small caches (below about 128 estimated articles) keep the earlier split, because the split also caps the largest article the cache admits.

## How an import places articles

Posters split a file into equal parts, so the importer reads the first and last article and derives every offset in between. If that first entry belongs later in the file, the importer tries the next distinct listed ID for byte zero and checks every listed position before publishing, while retaining the original listing for PAR2 repair and retry. A part the NZB never lists has no message ID. PAR2 repair can rebuild it as an *omitted range*, stored under the NZB, the protected file and the byte range. The next import uses the repair only where the neighbouring articles end and begin exactly at that range.

Some posts leave the file size out of the article header. The import accepts them and measures the file from its articles. It then needs proof that nothing is missing: the part count the articles state, or the file length from a PAR2 file. Some posts also write the start and end of a part in the wrong order. Such a part counts only if exactly that many bytes decode. PAR2 repair and the one-time 1.x, AltMount and Decypharr imports need the file size. They treat a copy without it as corrupt and ask the next provider.

A later read, such as an archive header, can still find an article at another offset than planned. The import then marks that file, drops what it held and plans again, this time measuring the marked files. Each further pass needs at least one newly marked file, so the loop ends. A file whose skipped part numbers point to a repost is measured from the start.

When the first article is missing or damaged and a committed PAR2 repair holds its bytes, the import takes the file's start from the repair: format detection, the PAR2 match and the archive headers all read the repaired bytes. Without a PAR2 proof for the file, more than one candidate for the first range is refused rather than guessed.

When different valid message IDs claim the same NZB part number, the importer keeps the first ID and checks up to four disputed interior positions on an otherwise uniform import. A mismatch triggers placement of the whole file, including fitting backup copies. Ordinary listings keep the same request budget, and NZB previews skip these extra probes.

`queue.verify_article_offsets` (**Settings → Automation → Imports → Verify article offsets**, off by default) reads every article of a file during import and checks its decoded offset, which also finds reposts that leave no trace in the listing. It downloads whole files, so it costs import time and provider quota. The bodies read only for this check stay out of the playback cache, and NZB previews ignore the setting.

When decoded offsets place a file and the NZB lists more segments than the file needs, every extra copy that was read must have the same range and bytes as one that is used. Otherwise the import fails with "the NZB lists copies of a segment that disagree", because the listing order does not say which posting is right.

Two neighbouring articles of uneven length can cancel out, so both ends of the file still fit. The byte counts in the NZB show such pairs: the importer reads up to four pairs per file and checks their decoded ranges. If a pair moves its outer edges, the whole file is measured. A probe no provider has is recorded as unavailable and fails only the outputs that use that article.

## Runtime model

The process primary Tokio runtime is single-threaded (`current_thread`) and acts as shard 0 of the NNTP I/O runtime (`crates/nntp/src/io_runtime.rs`, #1042): provider socket I/O, TLS decryption, yEnc decoding and the stream reader stay on one cache-hot thread under normal load, with no cross-runtime hops. When every shard sustains ≥90% busy for a full second, dedicated `nntp-io-1..K` overflow shards (each its own `current_thread` runtime on its own OS thread, capped at `(cpus / 2).clamp(1, 4)`) spawn lazily and live sockets migrate between replies without dropping TLS state, buffered bytes or request order; below 25% busy, new connections consolidate back to shard 0. Blocking work (SQLite, PAR2 verify/repair, disk cache, Argon2, NZB parsing, DNS) runs on `spawn_blocking` or dedicated OS threads across the remaining cores.

The invariant this depends on: `tokio::task::block_in_place` must never appear (it panics on a `current_thread` runtime), and synchronous blocking inside an async task stalls shard 0 — the single thread everything else waits on. Tests and embedders keep the previous wiring through `app::serve` (NNTP I/O on dedicated shards); the binary calls `app::serve_with_primary` with the park/unpark hooks attached.

## Crates (`rust/crates/`)

| Crate | What it is |
|---|---|
| `infinidysk` | Product binary: admin API, WebDAV/FUSE wiring, embedded UI, the `healthcheck` CLI probe |
| `auth` | Admin login and SSO (`infinidysk_auth`, re-exported as the binary's `auth` and `oidc`): password and OIDC sign-in, session cookies, the admin API key, the role gates, `ApiError` (#394) |
| `forkapi` | v1-fork API routes split out of the binary (SABnzbd API, `/healthz`, search, play, Prowlarr sync, warden, watchdog, watchtower, play's failover driver; #73, #394) |
| `config` | Settings store (`infinidysk_config`, re-exported as the binary's `config`): defaults, database and `INFINIDYSK__…` layers, validation, secret masking, the file modes a write applies (#394) |
| `nntp` | NNTP client and provider pool (RFC 3977), circuit breaker, provider catalog |
| `nntpd` | Reader-only NNTP listener for external clients, with scoped tokens ([NNTP access](NNTP-Access)) |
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