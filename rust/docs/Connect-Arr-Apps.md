# Connect Arr apps (Sonarr, Radarr & Co.)

neodysk speaks the SABnzbd API on port `3000` (`/api?mode=…`, and `/sabnzbd/api?mode=…` under SABnzbd's default URL base), so every Arr app adds it as a plain **SABnzbd download client** — no plugin needed. Supported Arrs: Sonarr, Radarr, Lidarr, Whisparr, Sportarr, Chaptarr and HolyArrs (movies and shows). Readarr is no longer supported.

## Let neodysk add itself

Add the Arr in neodysk first ([step 2](#2-add-the-arr-in-neodysk)), open it, and choose **Add neodysk as download client** — the setup wizard's Sonarr/Radarr path does the same. neodysk creates the SABnzbd client from the form the Arr itself offers, with its SAB API key, and the Arr tests the connection before saving. The address is the one **the Arr** reaches neodysk at, which in Docker is often the container name. A category that does not exist yet is added. A client of the Arr that already points here is left as it is, and so is every other one. Sportarr offers no such form: set it up by hand.

## 1. Add neodysk as a download client in the Arr

In each Arr, add a **SABnzbd** download client (Settings → Download Clients → Add → SABnzbd):

| Field | Value |
|---|---|
| Host | The neodysk host, e.g. the container name `neodysk` |
| Port | `3000` |
| URL Base | Empty, or `/sabnzbd` — leave whatever the Arr defaults to; both paths answer the same API |
| API key | The API key shown in neodysk under **Settings → Automation → Download client → Arr connection → API key** |
| Category | One of the categories under **Settings → Automation → Download client → Categories** in neodysk, e.g. `tv` or `movies` |

The **Connection** panel shows the host, port, whether to **Use SSL**, and the URL base to copy into the client. The **Arr connection** panel holds the API key for Arr apps. **Streaming client access (optional)** is a separate panel for the unread cleanup key used by streaming clients. Category names allow only letters A–Z, numbers and dashes; invalid characters stay visible with an error instead of disappearing. The default category always includes `uncategorized`.

Typing over a stored key and then emptying the field keeps the old key. To replace it, enter the new key everywhere it is used before saving: the old key stops working when the save completes. Only **Clear saved key** removes the optional unread cleanup key.

There is **no path field**: neodysk tells the Arr where each completed download is — as a symlink in the mount, or as a STRM file in the STRM folder, depending on the import mode. The Arr must see that folder: use the same path as inside neodysk, or add a Remote Path Mapping in the Arr.

### STRM mode specifics

When the import mode is STRM (Emby, Jellyfin, Kodi), the STRM files are written to the **STRM directory** (`imports.strm_dir`, default `/data/completed-downloads`) — an absolute path the Arr must be able to read. STRM files contain playback URLs, so STRM mode also needs the **public URL** (`network.public_url`, Settings → System → Network): it is the address media servers play those URLs from, and the settings page warns while it is empty. Handoff file permissions are `0666`/`0777`, so the container's umask decides (the upstream regression is fixed here). A media group that must manage the files needs `imports.umask` (Settings → Automation → Library → File permissions), e.g. `002`, or one exact mode in `imports.handoff_permissions`. Optional: analyze each STRM import with ffprobe (`imports.strm_probe`, Settings → Automation → Library → STRM) so the Explorer and a Kodi `.nfo` carry duration and codecs right away ([Features](Features)).

Set the Arr's **root folder** to a normal folder, e.g. `/data/media/tv` — never a folder inside the neodysk mount.

## 2. Add the Arr in neodysk

Add each Arr under **Settings → Automation → Arr instances** with its URL and API key. Pick the type (Sonarr, Radarr, Lidarr, Chaptarr, Whisparr, Sportarr or HolyArrs); there is one list for all of them.

neodysk then reads which categories each Arr owns from its download clients — you do not map categories by hand. The instance shows what was found.

![Settings, Download client: how neodysk looks to the Arr apps](https://neodysk.stream/screenshots/settings-download-client.png)


With an Arr connected, neodysk:

- tells the Arr to check its queue as soon as a job completes or fails;
- registers a webhook in the Arr, so it knows which library file came from which download;
- keeps a file and its symlink when the Arr reassigns it in place instead of deleting it — for example when Sonarr replaces the file record of a multi-part episode. The file stays owned, its next rename or delete still matches it, and neodysk looks the new file id up half a minute later (checking the Arr's import history first, so a file another download imported is never claimed), which keeps **Repair via Arr** working for it;
- for Sportarr, which cannot be asked for a replacement and reports no file ids, recognises imports from the links in your library folders (rescanning hourly while a link cannot be read) and keeps a broken download in a category a Sportarr client uses for manual action instead of cleaning it up;
- clears stuck queue entries the Arr cannot import (already imported, not an upgrade, sample, needs extraction) and, where it helps, blocklists the release and searches again;
- clears finished downloads the Arr can never import by itself (unmatched release, unreachable path) when **Remove unimportable** is on;
- asks the Arr for a replacement when health checks find a broken file — at most 3 automatic replacements per episode, movie, album or book per Arr in any 14 days; when a replacement is imported, its first conclusive health check is reported in the replaced file's history, with the verdict first ("Replacement passed its sampled health check: <path>") so a row cut to its width still shows it; rows written before that order keep their old text (#1039). An album or book holds several files, so that link goes through the library file the Arr reports as deleted: the outcome lands on the track or part it actually replaced, and a delivery that names no deleted file leaves it unknown instead of guessing.

Queue clearing is on by default. To handle stuck entries yourself, turn off **Clear stuck imports** under **Settings → Automation → Imports → Arr queue**.

**Remove unimportable** (`arr.remove_unimportable`, off by default) sits next to it. Some downloads never import, whatever their content: the Arr cannot match the release to a series, movie, album or book, or it cannot reach the download path because a root folder or remote path mapping is wrong. With the switch on, queue clearing removes those entries too. It removes only: nothing is blocklisted and no new search starts, because the release is usually sound and only the Arr's mapping is missing. The 5-minute grace period and the other rules stay as they are, and a download with any other message still stays for you to settle.

The Queue page lists these downloads like any other entry that needs you, with a **Remove unimportable** button per Arr. That button works whether the switch is on or not, and asks before it removes anything. The Overview page's attention list links to this list (`/queue#arr-issues`), which opens with the Arr's messages wrapped out in full (#1039).

### Behind a reverse proxy

If your Arrs reach neodysk through a reverse proxy, set neodysk's public URL (Settings → System → Network / public address), so webhooks and play URLs are built with the address the Arrs can reach. When neodysk sits below a subfolder (`network.url_base`, for example `/neodysk/`), set the Arr download client's **URL Base** to that path (`/neodysk/sabnzbd` for the SABnzbd client) and leave the public URL without it; see [Remote access](Remote-Access).

## Special cases

- **Lidarr and Chaptarr** always hand off as symlinks, so they and your media server must see the mount. In Lidarr, set **Write Metadata to Audio Files** to **Never** (Settings → Metadata) — files on the mount are read-only. neodysk only reads this setting, it never changes it, and shows a warning on the Arr instance while it is on.
- After moving from altmount, remove or disable its webhook (`/api/arrs/webhook`) in each Arr's Settings → Connect. neodysk shows a warning on the Arr instance while an enabled one is still there; it only reads the setting (with each hourly check of the Arr) and never changes it. If you run altmount next to neodysk on purpose, you can ignore the warning.
- **HolyArrs** is added once per library: pick **HolyArrs**, then **Movies** or **Shows**. The URL ends in `/radarr` or `/sonarr` (default port `6262`) and takes that side's key from HolyArrs API Keys. It needs the **Symlinks** import strategy and a mapped library folder. Add neodysk as a SABnzbd download client in HolyArrs by hand. neodysk records the permanent `/.ids` symlinks it finds in your library folders, and HolyArrs handles its own queue and replacements. To change an entry to another type or library, add a new one.
- **Chaptarr** has two category fields (audiobooks and ebooks). Give each its own category (e.g. `audiobooks` and `books`) and add both under Download client → Categories first, so neodysk knows which kind of book each download holds.
- **Season packs**: a release holding several episodes is handed off episode by episode, as `<series>/Season NN/<series> SxxEyy` in the STRM folder or in the `/completed-symlinks` mirror, so Sonarr imports every episode even when the release's own file names would not parse. The release tree under `/content` stays one download; **Settings → Automation → Library → Season packs** turns the naming off (`imports.season_pack_split`, default on), and a release of one episode is handed off exactly as before either way.
- **Library conversion never overwrites a file it did not make**: when neodysk turns library links into another form (symlinks to STRM or back, or the altmount rewrite), each new link is created only if nothing is there yet. A file or link that appeared in the meantime is left alone and the item is reported as a conflict instead of being replaced, and a conversion that is stopped halfway can be undone or resumed without touching anything it did not write. A file the Arr moves to a new id while a conversion runs keeps its ownership.
- **Very long Arr queues**: queue clearing reads the first 10,000 entries of each Arr's queue. When a queue is longer, the Queue page shows a notice and stuck entries past the limit are not cleared until the backlog is shorter.

**If you restore or recreate an Arr's database,** it can number its files anew. neodysk keeps a file as long as a library link still leads to it, and removes one on an Arr event only when both the file id and the path fit. Keep your library folders mounted and configured so the daily check can read those links.

## Unread downloads in shared SAB categories

To remove unread downloads that a streaming client adds to a category an Arr also uses, set an **Unread cleanup key** under **Settings → Automation → Download client → Streaming client access** (or `INFINIDYSK__SAB__UNREAD_API_KEY`). It must differ from the API key. Enter it as the streaming client's SAB API key and keep the Arrs on the regular key. The unread cleanup key can add URLs and read the queue and history, nothing else. If the **Remove unread downloads** maintenance job is on, it can also delete unread downloads added with this key from Arr folders; the key hint links to that job.

Enable **Remove unread downloads** and choose the retention window and category folders. Consent applies to new downloads added with the unread cleanup key. A regular submission of the same queued NZB keeps that job protected in a shared category. Library pointers, Arr ownership, recent reads and active playback still protect the download.

## Other SABnzbd clients (mobile apps)

SABnzbd clients that are not Arrs work too, including mobile apps such as Sable. Besides the queue
and history they probe, the API answers the provider and warning calls those apps refuse to start
without:

- `mode=server_stats` — bytes per provider for today, this week (from Monday) and this month, as
  SABnzbd counts them: in the server's local time. Set `TZ` on the container for your time zone;
  without it the days are UTC days. `total` is all-time and survives a restart. `daily` and the
  article maps (`articles_tried`, `articles_success`, `articles_failed`) are keyed by local date,
  for the last 30 days. Everything comes from the metrics history, so without it the windows and
  maps are empty; nothing is invented, and `total` then counts since neodysk started. The last
  minute of traffic is added once it is written to the history.
- `mode=warnings` — the newest health, repair, import and provider events, newest first. The list
  is empty when nothing happened, and `mode=warnings&name=clear` empties it.
- `mode=status` lists every provider as SABnzbd's `servers` array does, with its open connections,
  its connections setting and its current rate. A provider you disabled is listed too, with
  `serveractive` false, and two providers that share a name keep separate entries (the second one
  carries its id).

The same API key as the Arrs use is required. See [API reference](API-Reference) for the routes and
[Notifications](Notifications) for which events feed the warning list.
