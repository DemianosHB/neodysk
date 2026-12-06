# Everyday usage

How to use neodysk day to day, once it is set up ([Quick start](Quick-Start)).

## Watch something

Open your media server (Plex, Jellyfin, Emby, Kodi) as usual and play the item. The file is already "there" — neodysk streams it from your providers as the player reads it. Playback may buffer briefly at the start or after a seek; that is normal while the stream ramps up. See [Troubleshooting](Troubleshooting) if stalls persist.

## Request new content

In Sonarr/Radarr (or another Arr app), search and request as usual. neodysk picks up the release, and a symlink or STRM file appears in your library folder within moments — see [Connect Arr apps](Connect‐Arr‐Apps). The Queue page in neodysk shows progress; the Overview page shows what is being read right now.

## Search and grab manually

Without an Arr app: open the **Search** page in the neodysk UI, pick a search profile, and search for a title. Send a result to the queue to import it into the library. This needs at least one indexer (see [Prerequisites](Prerequisites)).

## Play directly in Stremio-based apps

If you connected a Stremio addon (Nuvio, Streamio, AiOstreams), search inside the player app and press play — neodysk streams the chosen release straight from Usenet. See [Stremio addons](Stremio‐Addons).

## Keep a file on disk

Streaming keeps only a small, size- and age-limited disk cache. To keep one file permanently — a favorite, a kids' series, a release whose articles disappear fast — open the **Explorer**, select the file and choose **Pin to disk**. A background prefetch downloads the whole file into the disk cache through the normal streaming pipeline, and eviction then skips it: playback serves it from disk, and it survives restarts. Pinned rows show a pin icon in the Explorer, and the System page's disk cache card shows how much is pinned. **Unpin from disk** in the file's details makes its segments evictable again.

Pinning needs the disk cache enabled (Settings → Performance → "Disk cache"). Pinned files share the cache's size limit unless you set a separate **Pinned files limit** there (`performance.pin_cache_gb`, default 0 = no separate limit, env `INFINIDYSK__PERFORMANCE__PIN_CACHE_GB`). A pin is refused with a clear message when that budget would be exceeded or when it would leave less than 1 GB free on the cache volume.

## Keep an eye on the library

- **Health page:** the **Needs action** list of files automatic repair gave up on — with its count, a pager over all of them, why each needs action, and live updates as files change; re-check, replace or remove them one by one or in bulk — plus files that failed checks, repairs in progress, and a one-click **Scan library** to re-check everything.
- **Watchtower:** upgrades it found and grabbed for you; the **Watchdog** log lists recent play attempts.
- **System page:** version, mount, disk cache (including the pinned size), support pack (for bug reports), backups, maintenance.

## Get notified about problems

Set up notifications (Gotify, ntfy, or any webhook) so health failures, repairs and grabs reach your phone — see [Notifications](Notifications).
