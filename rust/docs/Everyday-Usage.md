# Everyday usage

How to use neodysk day to day, once it is set up ([Quick start](Quick-Start)).

## Watch something

Open your media server (Plex, Jellyfin, Emby, Kodi) as usual and play the item. The file is already "there" — neodysk streams it from your providers as the player reads it. Playback may buffer briefly at the start or after a seek; that is normal while the stream ramps up. See [Troubleshooting](Troubleshooting) if stalls persist.

## Request new content

In Sonarr/Radarr (or another Arr app), search and request as usual. neodysk picks up the release, and a symlink or STRM file appears in your library folder within moments — see [Connect Arr apps](Connect-Arr-Apps). The Queue page in neodysk shows the step, a progress bar and the time left of every running import, and says for how long one has stood still; and **Mark all as seen** hides the finished imports (completed or failed) you have looked at (kept per browser; search or filter by status to find them again, nothing is deleted from the history). A line says when imports are hidden in this browser, with **Show all** to bring them back, the toast after marking offers **Undo**, and the marker stays in sync across tabs and after leaving and reopening the Queue (#1039); the Overview page shows what is being read right now and, with a Plex, Jellyfin or Emby server set up under Notifications, who is watching and whether it is paused ([Media servers](Media-Servers#who-is-watching)).

## Search and grab manually

Without an Arr app: open the **Search** page in the neodysk UI, search for a title and, if you like, pick a search profile: only its indexers are then asked, and its exclusions and order apply. Sort and filter the results, choose a category and send a result to the queue to import it into the library. This needs at least one indexer (see [Prerequisites](Prerequisites)).

You can also add NZB files by hand: use **Add NZB** on the **Queue** page or drop the files anywhere on that page; they go into the category shown next to the button. An upload can be one NZB, a gzip or bzip2 one, or a ZIP, RAR or 7z archive holding several — each NZB inside becomes its own queue entry, named after the file in the archive.

On the Queue page, tick entries (or the box in the table head for the whole page) to **Retry** failed imports, **Pause** or **Resume** waiting ones, or **Remove** entries together; each button says how many of the selected entries it applies to, and removing asks first. **Retry all failed** queues every failed import of the current search and filter again, across all pages, after showing the count. A selection belongs to the page and filter you made it on. Removing history entries needs an admin account.

## Play directly in Stremio-based apps

If you connected a Stremio addon (Nuvio, Streamio, AIOStreams), search inside the player app and press play — neodysk streams the chosen release straight from Usenet. See [Stremio addons](Stremio-Addons).

## Keep a file on disk

Streaming keeps only a small, size- and age-limited disk cache. To keep one file permanently — a favorite, a kids' series, a release whose articles disappear fast — open the **Explorer**, select the file and choose **Pin to disk**. A background prefetch downloads the whole file into the disk cache through the normal streaming pipeline, and eviction then skips it: playback serves it from disk, and it survives restarts. Pinned rows show a pin icon in the Explorer, and the System page's disk cache card shows how much is pinned. **Unpin from disk** in the file's details makes its segments evictable again.

**Start and end of files.** A player reads the start of a file, and often its end, before the first picture; media server scans and thumbnails read the same parts. With **Settings → Platform → Performance → Start and end of files** (`performance.edge_cache_gb`, default 0 = off, env `INFINIDYSK__PERFORMANCE__EDGE_CACHE_GB`) above 0, the disk cache keeps the first and last 8 MB of video and audio files longer than other data, up to that many GB of the disk cache size. They are read after each import, only while nothing is playing and no provider speed test runs, and are not aged out; they go when their budget is full (oldest first), when the cache has nothing else left to remove, or when the file is deleted. Files under 32 MB and compressed archive members are left out. Nothing is pinned, and files imported before the setting was turned on are not read again. Of the cache it takes at most four fifths, so there is always room for what is being played.

Pinning needs the disk cache enabled (Settings → Platform → Performance → "Disk cache"). Pinned files share the cache's size limit unless you set a separate **Pinned files limit** there (`performance.pin_cache_gb`, default 0 = no separate limit, env `INFINIDYSK__PERFORMANCE__PIN_CACHE_GB`). A pin is refused with a clear message when that budget would be exceeded or when it would leave less than 1 GB free on the cache volume.

To keep a whole category (music, audiobooks) on disk, use **Pin everything inside** in the row menu of its folder in the Explorer; single files have **Pin** / **Unpin** in their row menu too. The folder is pinned in path order until the pinned-files limit or the free-space floor is reached; the files that did not fit are named in the message and stay unpinned (raise the limit, or unpin something, and run it again — what is already pinned stays). **Unpin everything inside** in the same menu releases every pinned file below a folder at once, after a confirmation; nothing is deleted. Nothing is ever pinned automatically.

## Remove an item from the library

An admin can remove a file or folder under `/content` with **Remove** in its Explorer row menu or file details. The confirmation first counts what the removal takes: its files, folders and size, and whether library symlinks through the mount would break. For a file inside a folder below a category, the dialog can remove just that file or the whole folder. Removing more than one file asks you to type the file count; if the contents change after the preview, neodysk refuses the removal with a conflict instead of deleting something you did not confirm. The download history entry stays unless you also select **Also remove it from the download history**.

The library layout stays protected. The top-level folders cannot be removed, a category still offered to download clients cannot be removed (remove the category under **Settings → Automation → Download client** first), and a category folder can be removed only after its files are gone. This Explorer removal is separate from [deletions from a file manager](Configuration#experiments), which need `webdav.client_delete` and work over WebDAV or FUSE.

## Keep an eye on the library

The menu groups the pages by task: **Operate** (Overview, Queue, Explorer, Search), **Automate** (Watchtower, Feeds, Watchlists), **Diagnose** (Library health, Watchdog, Stats, System) and **More** (Recommendations, Settings). Every page keeps its address. In the status block at the bottom, **warm** connections are open connections waiting for work; a play reuses them without a new handshake.

**Settings** has a search box above its category list: type a word from a title, a description or a group name, in English or in the language you use, and the list narrows (Enter opens the first match, Escape clears). What happens while a stream plays or fails is together under **Playback & streaming**: Playback, Preflight, Stall failover and Repairs (the read-ahead repair of the file being read).

![The Overview page: what is being read right now and a day of activity](https://neodysk.stream/screenshots/overview.png)


- **Logs:** on **System** the list holds still while you read it: scroll away from the top or select text, and a bar says how many entries are new, with **Show latest**. A button beside the filters pauses and follows by hand.
- **Overview:** what needs a decision comes first — files that need action, Arr queue problems, a provider that cannot be reached (with the reason), a paused provider or queue, an unmounted library — before the optional GitHub star notice, whose dismissal is remembered. Until something has been imported or played, a **Get started** list comes first: the provider, and then either Sonarr/Radarr (with the mount, if neodysk serves one) or an indexer and search profile. **Hide** puts it away in this browser; the history charts wait for that first import or playback, and the star notice for the first import. The **Diagnose playback** links on the **Now** card go to **Watchdog** and **System → Sessions**; the files-that-need-action line opens the list on the Library health page.
- **Library health page (nav: Library health):** it covers article and library checks, not playback diagnosis, so a playback that failed is investigated in **Watchdog** and **System → Sessions**, which the page links to. Files that need action come first, and `/health#health-attention` jumps straight to them; the **Needs action** list of files automatic repair gave up on — with its count, a pager over all of them, why each needs action, and live updates as files change; re-check, replace or remove them one by one or in bulk — plus files that failed checks, repairs in progress, and a one-click **Scan library** to re-check everything. Automatic repair never replaces, hides or deletes a file that is open or was read in the last 15 minutes, because many players close a file between two requests; it waits and tries again. For 15 minutes after a start it also waits for files nobody has read yet. A repair you start yourself skips only that start-up wait.
- **Watchtower:** upgrades it found and grabbed for you; the **Watchdog** log lists recent play attempts. See [Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight).
- **System page:** version, mount, disk cache (including the pinned size), support pack (for bug reports), backups, maintenance.

## Broken files no Arr can replace

When a health check finds a file broken, neodysk asks the Arr that imported it for a replacement. Some files have no such Arr: NZBs you added by hand, and downloads of an Arr you no longer have configured. **On a new install such a file is deleted once it is confirmed broken**; the health history keeps an entry with the reason. With [PAR2 repair](Configuration#par2-repair) on, a repair is tried first. A file whose release ever had a PAR2 repair is never deleted this way: it moves to **Needs action** instead.

To keep these files and decide yourself, set **Settings → Automation → Health monitoring → Broken files not imported by an Arr** to **Keep them in Needs action** (`health.unowned_action`). An import from 1.x, altmount or Decypharr sets it to keep already. An open file, or one read in the last 15 minutes, is never deleted.

## Clean up dead library links

When a file leaves neodysk — a health check replaced it, your history was cleared, or an import from 1.x skipped it — the symlink or STRM file an Arr wrote into your library folder points at nothing, and Plex, Jellyfin or Kodi shows a broken entry. The **Remove dead links** job (Settings → System → Maintenance, scheduled by default) walks your library folders, resolves every symlink and STRM file to the item it names, and compares that with the library database. A link stays while its item exists, even when the file itself is gone from the disk.

A run that finds more than 5% of your links dead waits for you to review the list, as does an install whose import from 1.x may have skipped files. Each listed link names the Arrs that own it and offers **Search again**: the Arr searches its monitored episodes or movie again while the link stays as it is, so nothing is removed and the replacement lands on the same path. Confirming the report instead removes the remaining links — only links and STRM files, never content — and has each Arr drop that library record and search again. If a library folder is unreadable or an Arr does not answer, the run stops without changing anything and says why.

## Blu-ray folder releases

A release that is a Blu-ray folder (`BDMV`) plays its main title: neodysk reads the disc's playlists, leaves out menus, extras and decoy lists (under 10 minutes, a clip repeated or missing) and takes the longest. It appears as one seekable `.m2ts` named after the release; the disc's other files are not listed. A series disc whose release name says the first episode (`S01E03`) lists one file per episode, numbered from there. It fails with the reason instead when the numbering could be wrong: fewer than two titles look like episodes, another title is also long enough to be one, a playlist misses a clip, or not every playlist can be read. With such a playlist a movie disc keeps its files as they are.

This applies to direct play and to imports in categories no Sonarr or Radarr uses. Not supported, and failing with the reason:

- a title split into several clips whose timestamps start over, because players could not seek past the first one;
- a series disc whose release name gives a season but no first episode, or that has a further title long enough to be an episode, so that numbering could start the wrong one;
- encrypted discs.

Arr categories behave as before: Sonarr and Radarr cannot import discs, so the import fails and can be forwarded (below). DVD folders and ISO images are not handled.

## Forward unstreamable NZBs to another SABnzbd

A few releases cannot be streamed: full disc images (ISO and VIDEO_TS; BDMV folders in Arr categories) and releases with no importable file. By default those fail in the history. If you run a second SABnzbd, neodysk can hand them to it instead (**Settings → Automation → Download client**, section **SABnzbd fallback**):

1. Enter the external SABnzbd's address and API key, pick the categories to forward (they must be categories neodysk offers), and set its completed folder twice: as the external SABnzbd reports it, and as this host sees it (a mount of the same folder).
2. A job whose import ends as "cannot be streamed" in one of those categories is then uploaded to the external SABnzbd. Missing articles, a wrong password and corrupt archives still fail as before; they are not forwarded.
3. The job stays in the queue as **Forwarded to SABnzbd** with the external progress. When the external SABnzbd finishes, the history shows it as **Completed · via SABnzbd** and the SAB API reports the real folder, so Sonarr and Radarr import the files from there.
4. The finished files are also listed read-only under `/forwarded/<category>/<job>` on the WebDAV share and the FUSE mount, so players and media servers can read them without the Arr import.

An unreachable SABnzbd, a refused key or a folder that is not mounted is retried with growing pauses (1 to 30 minutes) and the reason shows on the job; nothing is dropped. Removing a queued job also deletes it, and its files, at the external SABnzbd. Removing a history entry deletes the external files only when the Arr asks for it (`del_files=1`). Deletes the external SABnzbd has not confirmed show as a notice on the Queue page and at `GET /api/v1/queue/forward-deletes`. Pause, resume and priority changes are not forwarded.

## On your phone

neodysk can be put on a phone's home screen like an app. Open the web UI in Chrome on Android and choose **Install app** (or **Add to Home screen**), or in Safari on iOS choose **Share → Add to Home Screen**. The icon opens neodysk full screen, without the browser bar, and the status bar takes the theme's color. It also works under a subfolder (`network.url_base`).

This is a shortcut, not an offline app: neodysk has no service worker, so nothing is cached for offline use and the page always shows live data. Sign-in works as in the browser. If you changed the address neodysk is reached at, remove the icon and add it again.

## When the server or network is away

Keep the page open when neodysk restarts or the connection drops. After a few seconds the sidebar says **Reconnecting…** and when the values were last updated; on a phone the top bar says it. A notice then explains how old the page is. **Try now** checks the connection immediately. The page and any unsaved Settings changes stay as they are, and the page loads again by itself when the server answers. A page that had not loaded yet says that it cannot reach the server until then. A restart started from this page shows its own progress instead of a warning.

Overview calls its live card **Last known** while the values are old, and live rates and countdowns stop instead of pretending to be current. A section whose refresh failed keeps its last answer, with a line saying since when it is old, why, and **Try again**. This also applies to an empty list or a section that would otherwise be hidden. Overview names a check that could not be made instead of treating it as healthy.

If a reverse proxy holds back live updates but answers ordinary requests, the page refreshes them every 10 seconds and the sidebar explains why. Delayed updates cannot replace newer values. Changes made while the browser itself is offline fail immediately and say so; they are not saved for later without warning. See [Troubleshooting](Troubleshooting#the-web-page-cannot-reach-neodysk) if the warning does not clear.

## Get notified about problems

Set up notifications (Discord, Slack, Telegram, Pushover, Gotify, ntfy, or any webhook) so health failures, repairs and grabs reach your phone — see [Notifications](Notifications).
