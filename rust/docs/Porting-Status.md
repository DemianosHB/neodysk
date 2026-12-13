# Porting status

The fork ports the v1-only features from the C# 1.x line (archived on tag [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive)) into the Rust 2.x workspace, one unit at a time. The C# code is the **specification**: read it and its tests as the behavior to reproduce; write idiomatic Rust, no line-by-line ports. Behavior that must stay identical: the SABnzbd API (`/api?mode=…`) and the WebDAV paths/semantics (`/view`, `/content`, `/nzbs`, `/.ids`, `/completed-symlinks`).

The full, up-to-date per-feature table with v1 source references and documented deviations lives in [`rust/PORTING.md`](https://github.com/DemianosHB/neodysk/blob/rust/rust/PORTING.md) — treat that file as the source of truth.

## Status at a glance

| Fork feature | Status in the Rust port |
|---|---|
| SOCKS5 outbound proxy + bypass (NNTP, indexer HTTP, Watchtower, NZB fetches) | Ported — `crates/proxy`, wired into `crates/nntp` and `crates/indexer` |
| Read-ahead PAR2 repair | Ported — `crates/stream/src/readahead.rs`; streaming-triggered repairs jump the repair queue |
| Search domain logic (language, quality, sorting) | Ported — `crates/search` |
| Newznab indexer client + Prowlarr pull-sync | Ported — `crates/indexer` |
| Search execution (profiles, paging, rate limits, hit tracking, resolvers, exclude patterns, persistence) | Ported — `crates/profiles`, `crates/db` |
| Search/adapter/play routes (`/api/search-…`, `/adapters/…`, play `.mkv`) | Ported — `crates/forkapi` (`search.rs`, `play.rs`) |
| On-demand play streaming (`play.stream_mode=direct`, stall failover) | New in the Rust fork |
| Watchtower, Preflight, Warden, Watchdog | Ported — `crates/db` + routes + UI pages |

## Porting rules (per unit)

1. Port one unit at a time; a unit is done only when `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` on the touched crates and the ported unit tests pass. V1's tests are the characterization suite — port the cases, never weaken them.
2. No `unwrap`/`expect`/`panic!` in non-test code; `#[expect(lint, reason = "…")]` instead of `#[allow]`; no `unsafe` outside FFI crates.
3. New crates live under `crates/<short-name>` (package `infinidysk-<name>`); dependencies point downward only.
4. Never write media/release titles in code, tests, commits or docs.