# Upgrade from 1.x

> [!WARNING]
> **Moving from 1.x to the Rust line (version 2 and up) is a breaking change.** Changing the image name alone is not an upgrade. Follow the upstream [Upgrade from 1.x](https://www.infinidysk.com/v2/upgrade/) guide and check [what is not in 2.x upstream](https://www.infinidysk.com/v2/whats-new/#feature-comparison) — this fork ports most of those v1-only features back (see [Features](Features) and [Fork vs upstream](Fork-vs-Upstream)).

## What carries over

The Rust line ships a **one-time importer** (`crates/import`) that reads the C# 1.x `/config`: config keys, the library and the download history. The importer also migrates saved 1.x repair data: candidates are verified with full PAR2 checks before they become active repairs; unusable candidates are reported and kept in the original directory. Valid candidates still migrate. Previously staged copies are checked and kept if their originals become unusable, and retries replace corrupt saved copies from usable originals. Saved bytes become repairs only after complete PAR2 verification. The importer retires its old reader after a complete rewrite pass and seven days without use; original C# files are retained.

**WebDAV password.** The importer keeps the priority 1.x used: `NZBDAV_CONFIG__WEBDAV__PASS` first, then the password saved in Settings, then `WEBDAV_PASSWORD`. Blank values are ignored, and spaces in a password are kept. A saved password is accepted at the first successful WebDAV sign-in. The import runs only once: if you already upgraded and clients are locked out, or an old password from your Compose file works again, set the password you want under **Settings → Platform → WebDAV → Connection** (if the field is locked, change the 2.x environment override and restart), update your clients and check that the old password fails.

Behavior that stays identical across the move: the SABnzbd API (`/api?mode=…`) and the WebDAV paths/semantics (`/view`, `/content`, `/nzbs`, `/.ids`, `/completed-symlinks`).

## Steps

1. Stop the 1.x container. Back up the whole 1.x config directory.
2. Start the new container (`ghcr.io/demianoshb/neodysk-rust`) with the **same** config volume mounted at `/config`, plus the mount, device and capability settings from [Quick start](Quick-Start).
3. On first start the importer runs once and reports what it migrated; check the System page / logs.
4. Verify providers, Arr connections and the library mount, then remove the old container.

## Coming from altmount

Two steps: look first, then import. Both read the stopped altmount install and never write to
it.

### 1. Look

`import-report` prints what an import would carry over, without changing anything in the
altmount folder or in your install.

```sh
infinidysk import-report --from altmount /path/to/altmount/config [--seen-as /config]
```

`--seen-as` is the path altmount itself mounted its config at (default `/config`), because
altmount stores its library paths by that name. The report counts the files and bytes that
would carry over, the segments whose size has to be read from the article headers first, the
files that used altmount's local PAR2 patches, ids carried over from nzbdav and any duplicate
id, top-level folders that collide with neodysk's root folders, and the queue, history and
health rows found in the stopped database. Categories altmount could stream but cannot be
migrated as they are — rclone crypt, header encryption, archives that mix encrypted and
unencrypted nested sources, multi-clip disc images and recorded holes — are listed with their
reason instead of being guessed at. AES-encrypted archive members and archives inside archives
carry over: they play and repair like any other file, using the password altmount recorded.

### 2. Import

The import runs once at startup and needs a **fresh** `/config`: stop altmount, keep its folder
mounted read-only, and start neodysk with

```sh
INFINIDYSK_IMPORT_FROM=altmount:/path/to/altmount/config
# optional, when altmount saw its config folder at another path than /config:
INFINIDYSK_IMPORT_SEEN_AS=/altmount-config
# optional, when altmount's staged queue folder is mounted somewhere here:
INFINIDYSK_IMPORT_QUEUE_DIR=/path/to/.altmount-queue
```

What carries over: the metadata tree as real files with altmount's ids, NZBs regenerated from
the `.nzbz` stores, history and its download folders, pending queue jobs, providers with their
monthly quotas and used bytes, the Arr instances (Readarr is dropped: use Chaptarr), SAB
categories, WebDAV credentials, the mount path, the library folder and the health settings.
Files altmount never recorded decoded sizes for need article headers to learn them: one head
article per segment run, plus a trailing article per run when the metadata came from a
pre-store altmount (up to five fetches per run). Everything else imports without contacting a
provider. Notes for what could not be carried over land on the System page with the import
report.

Links left over from altmount keep playing. The import records `legacy_paths` (each altmount
path and the imported file it names) and two switches, `upgrade.altmount_paths` and
`upgrade.altmount_strm`, which hold altmount's mount path, its STRM origin and a one-way
verifier of each of its API keys, the admin keys and the key override if one is set (never
the key itself). Anyone who holds one of those keys can open the STRM route; restoring an
older backup of this server brings back the stored form from before the conversion, which
older versions kept as the URL key itself, so retire a key in altmount before you expose a
restored copy. While they are present:

- a symlink that points into altmount's old mount path resolves through the mount and
  `WebDAV`, read-only, by the path altmount used;
- a STRM file with an altmount URL (`/api/files/stream?path=…&download_key=…`) plays from
  this server when its `download_key` matches one of the recorded keys, and is refused with
  `401` otherwise.

Both forms count their uses and the time of the last one, saved at shutdown. New links are
always written in this server's own form. A background sweep over your library folders
rewrites the old ones: symlinks into altmount's old mount path become links into this
server's mount, and altmount STRM files become this server's STRM URLs (with a fresh
modification time, so media servers read them again). Only files that match exactly one
imported file are touched; foreign STRM files, files with another key and ambiguous paths
stay as they are, and nothing outside the library folders is followed. The sweep waits while
the mount or a library folder is not available. Each switch retires itself once a sweep found
nothing left to rewrite and its route saw no use for 7 days; a retired route answers `404`.
When both are retired the recorded paths are removed. The sweep runs again after a restart
before anything retires. A pointer the sweep cannot rewrite (an ambiguous STRM file, a file whose
imported item is gone, a destination that is not ready) keeps its switch from retiring; the log
names how many were left, and you can retire the switch yourself once you know nothing needs it.
The library page shows each switch with its uses, the number of
rewritten links and the day it stops, with a button to stop accepting it at once
(`/api/v1/library/altmount/paths/stop` and `/api/v1/library/altmount/strm/stop` in the API).
Remove `INFINIDYSK_IMPORT_FROM` when the import reports `done`; a leftover
variable is only logged.

To go back to altmount after the sweep rewrote your links, stop infinidysk and run:

```
infinidysk import-rollback --to altmount [--dry-run] \
  [--altmount-key <api key|-> | --altmount-dir <altmount config folder> [--seen-as /config]] \
  [--library-dir <folder>]...
```

It rebuilds altmount's symlinks and STRM files from the recorded `legacy_paths`, in your
library folders (or the `--library-dir` ones) and in the completed STRM directory. Links
that altmount never knew are left alone. STRM files need altmount's API key (or the folder
of its stopped install, which holds the admin keys) so the URL carries a `download_key` that
matches the recorded ones; a key that does not match stops the run before anything changes.
A key on the command line shows in the process list and shell history: pass `--altmount-key -` and
type it on stdin, or set `INFINIDYSK_ALTMOUNT_KEY`.
`--dry-run` counts what would change and needs no stopped server. It is only possible while
the recorded paths exist, that is until both switches have retired; restored STRM files
overwrite later edits. A pointer that could not be restored fails the command and is listed.
The run is not atomic: a failure part-way leaves a mix of both forms, so run `--dry-run` first and
rerun after fixing the listed paths. The recorded paths and both switches stay as they were, so
starting infinidysk again lets its sweep rewrite the restored pointers once more; keep it stopped
while you move back to altmount, or finish the move first.

An interrupted import resumes: start again with the same variable and the same altmount folder
(moved or remounted is fine; another installation is refused). Files already written are
skipped. A provider or folder that is unreachable pauses the import and names what to fix
instead of marking it done. altmount's `NONE` import strategy is not supported.

An altmount install on PostgreSQL imports like one on SQLite. neodysk reads `database.dsn`
from altmount's `config.yaml`, connects read-only and copies a consistent snapshot of altmount's
tables into a temporary SQLite file in its own `/config`, never into altmount's folder. The
copy holds your database credentials' data only for the import and is deleted when the import
ends, also when it fails. The DSN and its password never appear in logs or error messages.

## Coming from Decypharr

neodysk can migrate a Decypharr 2.5–2.7.2 Usenet library, including its symlinks and signed STRM files, and roll the migration back while the old links are still accepted. Use a stopped Decypharr data directory or a consistent snapshot of it. Keep a backup of that directory and of your library symlinks, and leave Decypharr's folder naming unchanged. Databases older than v2.5 must be upgraded on a copy first; the report names that case, and an unfinished database compaction, instead of guessing.

1. Pause Arr automation and automatic trash removal, drain the queue and stop Decypharr. Mount the source read-only (for example at `/source`) and give neodysk a fresh `/config`.
2. Run the report. It never writes to the Decypharr folder, creates lock files in it, follows symlinks inside it, or contacts a provider or an Arr. Check the skipped files, the old mount path, the Arr matches and the provider credentials. Settings that Decypharr only had in its environment are not in the snapshot.

   ```sh
   infinidysk import-report --from decypharr /source [--library-dir /library]...
   ```

   The folder holds `config.json`, `db/` (`entries.db`, `items.db`, `queue.db`) and `usenet/meta/`. The report prints, without secrets or names: the database versions, the mount type, folder naming, how many entries are NZB or not NZB, how many files are visible or deleted, how many metadata blobs use the current codec or an older one, what is queued or failed, and how many files could be imported. Of those, it splits out files that would be offline because their tail cannot be trusted and files that need a short provider probe, and lists what is skipped and why. Pass `--library-dir` (repeatable) to also count the symlinks in your library folders that point into Decypharr's mount.
3. Set `INFINIDYSK_IMPORT_FROM=decypharr:/source` and start neodysk. A Usenet-only install can reuse the old mount, so existing `__all__` links keep working during the migration. **For a mixed debrid and Usenet library, use a separate mount**, for example `INFINIDYSK__MOUNT__DIR=/mnt/neodysk`: neodysk keeps that mount clear of the config folder and of the old Decypharr mount, now and on later starts, and refuses a settings change that would make them overlap. Keep Decypharr stopped until the rewrite finishes.
4. If a provider is unavailable or its download quota is used up, correct the connection settings or wait for the quota to reset, then retry with the same snapshot. A probe a quota kept unchecked stays retryable instead of marking the file missing. A restart resumes the work already committed. A changed source needs the original snapshot or a fresh destination.
5. Create the admin account, check the report on **System** and configure the library folders under **Settings → Automation → Library**. neodysk needs write access to those folders. Update the SAB URL and key in each Arr and check the new WebDAV credentials.
6. Verify playback, a seek in an archive, an existing Arr item and a new grab. Wait for the library scan to rewrite the matching symlinks to `.ids`. Then remove the import variable and the read-only source mount. On a mixed install, restart Decypharr for debrid only and check its links before resuming automation and trash removal.

Only completed Usenet files with usable metadata migrate. Encrypted stored RAR5 members migrate when Decypharr saved the derived key, IV and complete encrypted byte ranges. Direct mount mode, local downloads (except videos that its STRM export still plays), other encrypted formats, compressed archive members, pending jobs and SAB history do not. Imported files have no original NZB, so they cannot be exported, reprocessed or repaired with PAR2. The importer may fetch up to 64 articles per file to verify sizes. The destination can use SQLite or PostgreSQL.

The old links are accepted only for as long as they are in use: the library scan accepts old `nzbs/` links only under the Decypharr mount (the new mount keeps its own `/nzbs`), and acceptance ends after a complete clean scan of every saved library folder plus seven days without playback through an old link, or when you choose **Stop accepting now** in the library panel under **Settings → Automation → Library**. The panel shows how often the old links were used, when last, how many were rewritten and the day they stop. To revert while they are still accepted, stop neodysk and run `infinidysk import-rollback --to decypharr --dry-run` with the same config and library mounts. Check the counts, repeat without `--dry-run`, and restart Decypharr. This restores the matching symlinks as absolute `<old mount>/__all__/<folder>/<file>` links, including links that used relative paths or `nzbs/`. Keep your backup for exact restoration.

### Signed Decypharr STRM files

For exports with stable file IDs, keep the original `strm.secret`, `strm.path`, `strm.enabled`, `app_url` and `url_base` in the stopped snapshot. Check the signed identity count in the startup report. The database stores a verifier for each imported file, never the signing secret.

1. Mount the original export read-only at the exact `strm.path` Decypharr used. For example, if that path was `/export`, add `/host/path/export:/export:ro` to the neodysk volumes. In containers, both rewrite and rollback require a read-only mount at that path; mounting only its parent directory blocks both. Use a separate writable copy as the library folder. A second bind mount of the same files is unsafe.
2. Route the old `/stream/` URLs to neodysk, keeping any URL base and query string. In a mixed library, keep debrid playback on Decypharr. If both use the same URL, keep the old service reachable until the copied Usenet links are rewritten.
3. Set **Settings → System → Network → Public URL** and add the copy under **Settings → Automation → Library**. The scan rewrites matching signed URLs to native per-item links; other files stay unchanged. Verify playback and seeking from the copy. Signed links have their own use count and seven-day retirement, independent of symlinks, and their own **Stop accepting now** button.
4. To roll back before retirement, stop neodysk and run `infinidysk import-rollback --to decypharr --decypharr-dir /source --decypharr-url https://old.example --dry-run`. Pass the old origin without a path; the command reads the URL base and signing secret from the backup. Check the counts and repeat without `--dry-run`. As with symlinks, keep a backup for exact restoration.

## After the move

- Images are different: 1.x used `ghcr.io/demianoshb/neodysk`, the Rust line uses `ghcr.io/demianoshb/neodysk-rust`.
- Back up `/config` before every upgrade (for PostgreSQL: `pg_dump` plus the config directory including `repairs/`).
- 1.x itself is archived on the [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag and no longer receives bug fixes.
- After a 1.x import, run **Scan library** once on the Library health page: it checks every imported file's articles against your providers (STAT plus a few body spot checks, no full download) and lists the results in the health history.
- STRM files and symlinks carried over from 1.x are tied to their download history and removed with it, and the count of files still using the 1.x STRM link form survives restarts, so the old link form retires on schedule ([infinidysk#2004](https://github.com/infinidysk/infinidysk/issues/2004), [infinidysk#2006](https://github.com/infinidysk/infinidysk/issues/2006)).