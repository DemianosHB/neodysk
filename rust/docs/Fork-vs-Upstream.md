# Fork vs upstream

The 2.x base is vendored from upstream `main` at `89db517` (originally with the `rapidyenc` submodule content inlined; yEnc moved to the external `simd-yenc` crate with the port of upstream #1976, so the tree builds standalone without CMake). On top, this fork ports the features upstream 2.x explicitly does not plan (see upstream's [feature comparison](https://www.infinidysk.com/v2/whats-new/#feature-comparison)); the C# code archived on tag [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) is the specification for them.

New feat/fix/perf commits, dependency bumps (chore(deps), build(deps)) and chores that net at least 500 code lines on upstream main are scanned automatically by the Rust upstream check workflow ([.github/workflows/rust-upstream-check.yml](https://github.com/DemianosHB/neodysk/blob/rust/.github/workflows/rust-upstream-check.yml), daily): commits that affect files under rust/ and are not ported yet are filed as issues with the upstream label. The net-line rule catches real behaviour shipped behind a chore type, while a module split or a translation extraction nets ~0 and stays ignored. The scan re-checks the last 14 days below its watermark, so a commit skipped earlier is filed on a later run instead of being lost.

| Area | Upstream infinidysk 2.x | This fork (`rust` branch) |
|---|---|---|
| Indexer search (Newznab), Prowlarr pull-sync, search profiles | Not planned | **Ported** — `crates/indexer`, `crates/search`, `crates/profiles` |
| Stremio addon + Newznab adapter routes, play routes | Not planned | **Ported** — `/adapters/…`, `/api/search/…` in `crates/infinidysk` |
| Watchtower, Preflight, Warden (+ the Watchdog log behind them) | Not planned | **Ported** — `crates/db` + routes in `crates/infinidysk` |
| Web UI pages for all of the above | — | **Ported** — `rust/ui/src/pages/` |
| SOCKS5 outbound proxy with bypass list, for NNTP and indexer HTTP | — | **Ported** — `crates/proxy`, `proxy.socks5` / `proxy.socks5_bypass` |
| Read-ahead PAR2 repair (repair first, failover second) | PAR2 repair experiment only | **Ported** — `crates/stream/src/readahead.rs` |
| STRM handoff file permissions | `0644`/`0755` regression ([infinidysk#1969](https://github.com/infinidysk/infinidysk/issues/1969)), no way to give a media group write access | Fixed: `0666`/`0777` with `imports.umask` for the group bits and optional `imports.handoff_permissions` for one exact mode |
| Smaller v1 parity items | — | WebDAV idle timeout on streamed reads, play URLs built from the request host, unread-download tracking |
| Manual library-wide availability scan from the Health page | Not planned | **Added** — `crates/health/src/scan.rs`, `GET/POST/DELETE /api/v1/health/scan`, UI `health.tsx` |

## Images and tags

This fork publishes **`ghcr.io/demianoshb/neodysk-rust`**: pre-releases `v2-beta.NN` (each published tag also moves `latest`), and `rust-dev` from manual workflow runs on `rust`. Upstream keeps `ghcr.io/infinidysk/infinidysk-next`; the fork's v1 image is `ghcr.io/demianoshb/neodysk`.

## Branches

| Ref | Line | Image |
|---|---|---|
| [`rust`](https://github.com/DemianosHB/neodysk/tree/rust) | Rust 2.x — active development, target for PRs | `ghcr.io/demianoshb/neodysk-rust` |
| [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) (tag) | C# 1.x — archived | `ghcr.io/demianoshb/neodysk` |

Per-feature port status — what is done and where it deviates from v1: [rust/PORTING.md](https://github.com/DemianosHB/neodysk/blob/rust/rust/PORTING.md) and [Porting status](Porting-Status) in this wiki.