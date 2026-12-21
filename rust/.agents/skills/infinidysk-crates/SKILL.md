---
name: infinidysk-crates
description: infinidysk crate layout, layering and streaming lifecycle invariants. Use before adding a crate, moving code between crates, adding a cross-crate dependency, or changing NNTP, stream, segment, BODY/ARTICLE, pool, permit or prefetch code.
---

# Crate layout and streaming invariants

## Crate layout

Dependencies point downward only. Parsers do no I/O. No traits just for mocking. Create a crate only when code for it exists.

| Layer | Crate | Owns |
|-------|-------|------|
| L0 pure (no tokio) | `core` | ids, byte ranges, metadata types, versioned zstd blob format, `secret::same` (the constant-time compare the SAB, `WebDAV` and auth gates share), `proxy` (trusted-proxy client IP and `parse_proxy`, shared by `webdav`, `auth` and `config`) and `password` (C# legacy hash check and the `WebDAV` HMAC hash, so `auth` and `config` need neither `webdav` nor `import`) |
| | `settings` | pure settings section structs (`Watchtower`, `Preflight`, `Play`) shared by config and forkapi |
| | `archive` | stored-member headers for RAR4/RAR5/7z, multipart |
| | `par2` | PAR2 parse, verify, repair |
| L1 | `nntp` | provider pool, circuit breaker, download permits, lifecycle guards |
| | `db` | sqlx, SQLite + PostgreSQL, per-backend migrations; one runtime SQL string per query (`$N` placeholders, portable SQL; PostgreSQL-only row locks such as `FOR UPDATE` run behind a backend check). `lib.rs` holds `Db`, `Error`, connection setup, settings/admin account and re-exports; the other `impl Db` blocks live in modules named and filled like upstream's (`arr`, `files`, `handoffs`, `health`, `history`, `items`, `library`, `maintenance`, `media_probe`, `queue`) |
| | `http` | the one place that builds outbound HTTP clients (`infinidysk_http`): cached `reqwest::Client`s keyed by TLS mode, explicit proxy and SOCKS5 route, and `read_bounded` (#630) |
| | `arr` | Arr HTTP client: profiles, system status, SAB download-client discovery, repair calls |
| | `config` | settings store (`infinidysk_config`): defaults, the database layer and the `INFINIDYSK__…` environment layer, validation, secret masking, and the file/folder modes a write applies (`modes::Modes`). The binary re-exports it as `config`, so its paths did not move (#394) |
| | `auth` | admin login and SSO (`infinidysk_auth`): password (argon2id) and OIDC sign-in, session cookies, the admin API key, the role gates and `ApiError`. Re-exported as the binary's `auth`/`oidc` (#394) |
| L2 | `stream` | multi-segment seekable stream, prefetch |
| | `nntpd` | reader-only NNTP listener for downstream clients (`infinidysk_nntpd`, #570): command parser, per-connection session (STARTTLS, `AUTHINFO` with scoped tokens, article by message id), yEnc re-encoding. It knows tokens and articles only through its `Backend` trait; the binary supplies the database and the provider pool |
| L3 | `vfs` | tree shared by WebDAV and FUSE: lookup, listing, `/.ids`, `/completed-symlinks`, read handles |
| | `queue` | NZB → archive/multipart → PAR2 → items |
| | `health` | health checks and repair |
| L4 | `webdav` | axum WebDAV |
| | `mount` | FUSE mount on `infinidysk-fuse`; Linux only (`cfg(target_os = "linux")`), so macOS dev builds skip it |
| | `forkapi` | v1-fork API routes split out of the binary (SABnzbd API, `/healthz`, watchdog, warden, Prowlarr sync, search, watchtower, play + failover; #73, #394); takes `infinidysk_auth` directly for the API-key gate |
| bin | `infinidysk` | lib + thin `main.rs`: admin API, the `healthcheck` CLI probe, embedded UI |
| side | `import` | one-time importers of a C# `/config` and of an altmount install (deletable, one module per source) |
| | `testkit` | loopback NNTP server (on a turmoil listener under `cfg(turmoil)`, for the nntp simulation tests), seed-1025 corpus, turmoil simulation helpers (dev-dependency only) |
| | `bench` | benchmarks with C# scenario names |

A simulation build (`--cfg turmoil`) is the one exception to "no tokio" in `core`: there `core::wait::now_ns` reads the Tokio clock, so every wait stamp follows simulated time.

## Streaming lifecycle invariants

Encode these as types and `Drop` guards, not conventions.

- Every BODY/ARTICLE completion fires **exactly once**, including cancellation, missing articles, setup failures and stream failures.
- Outcomes: `Retrieved` (success, connection reusable), `Cancelled` (drained cleanly, reusable), `NotFound` (clean server miss), `NotRetrieved` (connection must be replaced).
- Completion releases both the provider-pool lease and the global download permit. Callback panics/errors must not fault transport tasks.
- Pipelined batch responses complete in request order. Mixed cache-hit batches request only misses while preserving order.
- Fallback transfers within a batch start in response order and stay bounded; unordered permit acquisition can deadlock sequential consumers.
