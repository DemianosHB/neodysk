# Upgrade from 1.x

> [!WARNING]
> **Moving from 1.x to 2.x is a breaking change.** Changing the image name alone is not an upgrade. Follow the upstream [Upgrade from 1.x](https://www.infinidysk.com/v2/upgrade/) guide and check [what is not in 2.x upstream](https://www.infinidysk.com/v2/whats-new/#feature-comparison) — this fork ports most of those v1-only features back (see [Features](Features) and [Fork vs upstream](Fork-vs-Upstream)).

## What carries over

The Rust 2.x line ships a **one-time importer** (`crates/import`) that reads the C# 1.x `/config`: config keys, the library and the download history. The importer also migrates saved 1.x repair data: candidates are verified with full PAR2 checks before they become active repairs; unusable candidates are reported and kept in the original directory. Valid candidates still migrate. Previously staged copies are checked and kept if their originals become unusable, and retries replace corrupt saved copies from usable originals. Saved bytes become repairs only after complete PAR2 verification. The importer retires its old reader after a complete rewrite pass and seven days without use; original C# files are retained.

Behavior that stays identical across the move: the SABnzbd API (`/api?mode=…`) and the WebDAV paths/semantics (`/view`, `/content`, `/nzbs`, `/.ids`, `/completed-symlinks`).

## Steps

1. Stop the 1.x container. Back up the whole 1.x config directory.
2. Start the 2.x container (`ghcr.io/demianoshb/neodysk-rust`) with the **same** config volume mounted at `/config`, plus the mount, device and capability settings from [Quick start](Quick-Start).
3. On first start the importer runs once and reports what it migrated; check the System page / logs.
4. Verify providers, Arr connections and the library mount, then remove the old container.

## Coming from altmount

A stopped altmount install can be surveyed before anything is migrated: point
`import-report` at altmount's config folder as mounted here and it prints what an import
would carry over, without changing anything in that folder or in your install.

```sh
infinidysk import-report --from altmount /path/to/altmount/config [--seen-as /config]
```

`--seen-as` is the path altmount itself mounted its config at (default `/config`), because
altmount stores its library paths by that name. The report counts the files and bytes that
would carry over, the segments whose size has to be read from the article headers first, the
files that used altmount's local PAR2 patches, ids carried over from nzbdav and any duplicate
id, top-level folders that collide with neodysk's root folders, and the queue, history and
health rows found in the stopped database. Categories altmount could stream but cannot be
migrated as they are — rclone crypt, AES-encrypted or nested archive members, header
encryption, multi-clip disc images and recorded holes — are listed with their reason instead
of being guessed at. This phase only reports; the migration itself follows later.

## After the move

- Images are different: 1.x used `ghcr.io/demianoshb/neodysk`, 2.x uses `ghcr.io/demianoshb/neodysk-rust`.
- Back up `/config` before every upgrade (for PostgreSQL: `pg_dump` plus the config directory including `repairs/`).
- 1.x itself is archived on the [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag and no longer receives bug fixes.
- After a 1.x import, run **Scan library** once on the Health page: it checks every imported file's articles against your providers (STAT plus a few body spot checks, no full download) and lists the results in the health history.
- STRM files and symlinks carried over from 1.x are tied to their download history and removed with it, and the count of files still using the 1.x STRM link form survives restarts, so the old link form retires on schedule ([infinidysk#2004](https://github.com/infinidysk/infinidysk/issues/2004), [infinidysk#2006](https://github.com/infinidysk/infinidysk/issues/2006)).