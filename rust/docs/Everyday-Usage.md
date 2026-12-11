# Everyday usage

How to use neodysk day to day, once it is set up ([Quick start](Quick-Start)).

## Watch something

Open your media server (Plex, Jellyfin, Emby, Kodi) as usual and play the item. The file is already "there" — neodysk streams it from your providers as the player reads it. Playback may buffer briefly at the start or after a seek; that is normal while the stream ramps up. See [Troubleshooting](Troubleshooting) if stalls persist.

## Request new content

In Sonarr/Radarr (or another Arr app), search and request as usual. neodysk picks up the release, and a symlink or STRM file appears in your library folder within moments — see [Connect Arr apps](Connect‐Arr‐Apps). The Queue page in neodysk shows progress; the Overview page shows what is being read right now.

## Search and grab manually

Without an Arr app: open the **Search** page in the neodysk UI, pick a search profile, and search for a title. Send a result to the queue to import it into the library. This needs at least one indexer (see [Prerequisites](Prerequisites)).

You can also add NZB files by hand: drop them on the **Queue** page. An upload can be one NZB, a gzip or bzip2 one, or a ZIP, RAR or 7z archive holding several — each NZB inside becomes its own queue entry, named after the file in the archive.

## Play directly in Stremio-based apps

If you connected a Stremio addon (Nuvio, Streamio, AiOstreams), search inside the player app and press play — neodysk streams the chosen release straight from Usenet. See [Stremio addons](Stremio‐Addons).

## Keep a file on disk

Streaming keeps only a small, size- and age-limited disk cache. To keep one file permanently — a favorite, a kids' series, a release whose articles disappear fast — open the **Explorer**, select the file and choose **Pin to disk**. A background prefetch downloads the whole file into the disk cache through the normal streaming pipeline, and eviction then skips it: playback serves it from disk, and it survives restarts. Pinned rows show a pin icon in the Explorer, and the System page's disk cache card shows how much is pinned. **Unpin from disk** in the file's details makes its segments evictable again.

Pinning needs the disk cache enabled (Settings → Platform → Performance → "Disk cache"). Pinned files share the cache's size limit unless you set a separate **Pinned files limit** there (`performance.pin_cache_gb`, default 0 = no separate limit, env `INFINIDYSK__PERFORMANCE__PIN_CACHE_GB`). A pin is refused with a clear message when that budget would be exceeded or when it would leave less than 1 GB free on the cache volume.

## Keep an eye on the library

- **Health page:** the **Needs action** list of files automatic repair gave up on — with its count, a pager over all of them, why each needs action, and live updates as files change; re-check, replace or remove them one by one or in bulk — plus files that failed checks, repairs in progress, and a one-click **Scan library** to re-check everything.
- **Watchtower:** upgrades it found and grabbed for you; the **Watchdog** log lists recent play attempts. See [Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight).
- **System page:** version, mount, disk cache (including the pinned size), support pack (for bug reports), backups, maintenance.

## Clean up dead library links

When a file leaves neodysk — a health check replaced it, your history was cleared, or an import from 1.x skipped it — the symlink or STRM file an Arr wrote into your library folder points at nothing, and Plex, Jellyfin or Kodi shows a broken entry. The **Remove dead links** job (System → Maintenance, scheduled by default) walks your library folders, resolves every symlink and STRM file to the item it names, and compares that with the library database. A link stays while its item exists, even when the file itself is gone from the disk.

A run that finds more than 5% of your links dead waits for you to review the list, as does an install whose import from 1.x may have skipped files. Each listed link names the Arrs that own it and offers **Search again**: the Arr searches its monitored episodes or movie again while the link stays as it is, so nothing is removed and the replacement lands on the same path. Confirming the report instead removes the remaining links — only links and STRM files, never content — and has each Arr drop that library record and search again. If a library folder is unreadable or an Arr does not answer, the run stops without changing anything and says why.

## Get notified about problems

Set up notifications (Gotify, ntfy, or any webhook) so health failures, repairs and grabs reach your phone — see [Notifications](Notifications).
