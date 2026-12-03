# Upgrade from 1.x

> [!WARNING]
> **Moving from 1.x to 2.x is a breaking change.** Changing the image name alone is not an upgrade. Follow the upstream [Upgrade from 1.x](https://www.infinidysk.com/v2/upgrade/) guide and check [what is not in 2.x upstream](https://www.infinidysk.com/v2/whats-new/#feature-comparison) — this fork ports most of those v1-only features back (see [Features](Features) and [Fork vs upstream](Fork-vs-Upstream)).

## What carries over

The Rust 2.x line ships a **one-time importer** (`crates/import`) that reads the C# 1.x `/config`: config keys, the library and the download history. The importer also migrates saved 1.x repair data: candidates are verified with full PAR2 checks before they become active repairs; unusable candidates are reported and kept in the original directory.

Behavior that stays identical across the move: the SABnzbd API (`/api?mode=…`) and the WebDAV paths/semantics (`/view`, `/content`, `/nzbs`, `/.ids`, `/completed-symlinks`).

## Steps

1. Stop the 1.x container. Back up the whole 1.x config directory.
2. Start the 2.x container (`ghcr.io/demianoshb/neodysk-rust`) with the **same** config volume mounted at `/config`, plus the mount, device and capability settings from [Quick start](Quick-Start).
3. On first start the importer runs once and reports what it migrated; check the System page / logs.
4. Verify providers, Arr connections and the library mount, then remove the old container.

## After the move

- Images are different: 1.x used `ghcr.io/demianoshb/neodysk`, 2.x uses `ghcr.io/demianoshb/neodysk-rust`.
- Back up `/config` before every upgrade (for PostgreSQL: `pg_dump` plus the config directory including `repairs/`).
- 1.x itself is maintenance-only on the [`v1`](https://github.com/DemianosHB/neodysk/tree/v1) branch; bug fixes there do not flow into 2.x.
- After a 1.x import, run **Scan library** once on the Health page: it checks every imported file's articles against your providers (STAT plus a few body spot checks, no full download) and lists the results in the health history.
- STRM files and symlinks carried over from 1.x are tied to their download history and removed with it, and the count of files still using the 1.x STRM link form survives restarts, so the old link form retires on schedule ([infinidysk#2004](https://github.com/infinidysk/infinidysk/issues/2004), [infinidysk#2006](https://github.com/infinidysk/infinidysk/issues/2006)).