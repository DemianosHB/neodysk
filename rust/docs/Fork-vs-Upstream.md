# Fork vs upstream

The 2.x base is vendored from upstream `main` at `89db517` (originally with the `rapidyenc` submodule content inlined; yEnc moved to the external `simd-yenc` crate with the port of upstream #1976, so the tree builds standalone without CMake). On top, this fork ports the 1.x features upstream 2.x does not have yet (see upstream's [feature comparison](https://www.infinidysk.com/v2/whats-new/#feature-comparison), which lists them as "Not yet"); the C# code archived on tag [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) is the specification for them.

New feat/fix/perf commits, reverts, dependency bumps (fix(deps), chore(deps), build(deps)) and chores that net at least 500 code lines on upstream main are scanned automatically by the Rust upstream check workflow ([.github/workflows/rust-upstream-check.yml](https://github.com/DemianosHB/neodysk/blob/rust/.github/workflows/rust-upstream-check.yml), daily): commits that affect files under rust/ and are not ported yet are filed as issues with the upstream label. Routine dependency bumps share one rolling issue, while a bump that names a security advisory gets its own; a revert links the issue of the change it takes back. The net-line rule catches real behaviour shipped behind a chore type, while a module split or a translation extraction nets ~0 and stays ignored. The scan re-checks the last 14 days below its watermark, so a commit skipped earlier is filed on a later run instead of being lost.

| Area | Upstream infinidysk 2.x | This fork (`rust` branch) |
|---|---|---|
| Indexer search (Newznab), Prowlarr pull-sync, search profiles | Not yet | **Ported** — `crates/indexer`, `crates/search`, `crates/profiles` |
| Stremio addon + Newznab adapter routes, play routes | Not yet | **Ported** — `/adapters/…`, `/api/search/…` in `crates/forkapi` |
| Watchtower, Preflight, Warden (+ the Watchdog log behind them) | Not yet | **Ported** — `crates/db` + routes in `crates/forkapi` |
| Web UI pages for all of the above | — | **Ported** — `rust/ui/src/pages/` |
| Archived NZB uploads: a ZIP, RAR or 7z holding NZBs is unpacked and every NZB becomes its own queue job, named after the member | — | **New** — SAB `addfile` and `POST /api/v1/queue`, `crates/queue/src/nzb/container.rs` |
| Forwarding NZBs that cannot be streamed (full disc images) to a second SABnzbd, with progress, delete forwarding and a read-only `/forwarded` tree | — | **New** — `sab_fallback.*`, `crates/infinidysk/src/sab_forward.rs` |
| Playing Blu-ray folder releases (main title as one file) outside Arr categories | Largest file in direct play | **New** — `crates/queue/src/import/disc.rs` |
| Indexer RSS/Atom feeds per category, with filters and one-click enqueue (#580) | — | **New** — `crates/indexer` `feed`, `feeds` setting, Feeds page |
| Watchlist sync from Trakt, MDBList and Plex (#800), per-user Trakt app, preflight by default | — | **New** — `crates/infinidysk/src/watchlists`, `watchlists` setting, Watchlists page |
| SOCKS5 outbound proxy with bypass list, for NNTP, indexer, Watchtower and NZB-fetch traffic | Provider connections only, no bypass list | **Ported** — `crates/proxy`, `proxy.socks5` / `proxy.socks5_bypass` |
| Read-ahead PAR2 repair (repair first, failover second) | PAR2 repair only | **Ported**, off by default: needs PAR2 repair on (`health.par2_repair`) and `repair.readahead_enabled` — `crates/stream/src/readahead.rs` |
| Pin to disk: keep selected files in the disk cache permanently (prefetched whole, exempt from eviction) | Single files | **New** — also whole folders, with a budget of its own: Explorer → Pin to disk, `performance.pin_cache_gb` |
| Keep the start and end of files on disk longer, so an older file opens from disk | — | **New** — off by default: `performance.edge_cache_gb` |
| Subtitles: embedded MKV/WebM tracks and sidecar sub files served as separate files over WebDAV/FUSE (`Movie.de.srt` next to `Movie.mkv`), an embedded track streaming its cues as they are demuxed and then served from a cache, plus a Stremio `subtitles` addon resource — installation stays a custom addon | — | **New** — `library.subtitles` (default on), `crates/core` (`matroska.rs`), `crates/vfs`, `crates/forkapi` |
| Searchable catalog in the Stremio addon: search the profile's indexers from inside Stremio/Nuvio, play the hits through the ordinary stream route — still the same custom addon | — | **New** — `catalog` resource with `search`/`skip` extras, `crates/forkapi` (`search.rs`, `play.rs`), `crates/profiles` |
| Season packs: a release holding several episodes is handed off episode by episode, as `<series>/Season NN/<series> SxxEyy` in the STRM folder and in the `/completed-symlinks` mirror, so Sonarr imports every episode | — | **New** — `imports.season_pack_split` (default on), `crates/core/src/episode.rs`, `crates/vfs/src/pack.rs`, `crates/infinidysk/src/handoff.rs` |
| STRM handoff file permissions | `0644`/`0755` regression ([infinidysk#1969](https://github.com/infinidysk/infinidysk/issues/1969)), no way to give a media group write access | Fixed: `0666`/`0777` with `imports.umask` for the group bits and optional `imports.handoff_permissions` for one exact mode |
| Smaller v1 parity items | — | WebDAV idle timeout on streamed reads, play URLs built from the request host, unread-download tracking |
| NZB preview: what an import would publish, without importing | Inspects an NZB, but does not show what an import would publish | **New** — `POST /api/v1/nzb/preview`, `crates/infinidysk` (`admin/preview.rs`) |
| STRM media info on import (ffprobe, Kodi `.nfo` beside the STRM) | — | **New** — `imports.strm_probe` (default off) |
| Remove Arr queue entries that can never be imported | — | **New** — `arr.remove_unimportable` (default off), `crates/arr` |
| Dead library links: resolved against the database, **Search again** instead of removal | The **Remove dead links** job, removal only | **New** — **Search again** in the job's report, `crates/infinidysk` (`maintenance.rs`) |
| Refused writes on the read-only mount/WebDAV are logged and notified | — | **New** — `write.rejected` notification, `crates/mount`, `crates/webdav` |
| Manual library-wide availability scan from the Library health page | — | **Added** — `crates/health/src/scan.rs`, `GET/POST/DELETE /api/v1/health/scan`, UI `health.tsx` |

This is the one full comparison table; the repository README keeps a short summary of it. Every row in detail: [Features](Features).

## Images and tags

This fork publishes **`ghcr.io/demianoshb/neodysk-rust`**: stable `vX.Y.Z` and pre-release `vX.Y.Z-beta.N` tags cut by release-please (`latest` is the newest stable release), and `rust-dev` from manual workflow runs on `rust` — see [Versioning](Whats-New#versioning). Upstream keeps `ghcr.io/infinidysk/infinidysk-next`; the fork's v1 image is `ghcr.io/demianoshb/neodysk`.

## Branches

| Ref | Line | Image |
|---|---|---|
| [`rust`](https://github.com/DemianosHB/neodysk/tree/rust) | Rust line — active development, target for PRs | `ghcr.io/demianoshb/neodysk-rust` |
| [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) (tag) | C# 1.x — archived | `ghcr.io/demianoshb/neodysk` |

Per-feature port status — what is done and where it deviates from v1: [rust/PORTING.md](https://github.com/DemianosHB/neodysk/blob/rust/rust/PORTING.md) and [Porting status](Porting-Status) in this wiki.
