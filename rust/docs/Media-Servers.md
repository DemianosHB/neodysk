# Media servers

How Plex, Jellyfin, Emby, Kodi and other players read the library neodysk serves. Set up your Arr apps first ([Connect Arr apps](Connect-Arr-Apps)); this page covers the other side — the media server.

## Pick a mode

neodysk hands every finished download to your library in one of two ways. Pick the one that fits where your media server runs.

| Mode | How the media server reads a file | Fits |
|---|---|---|
| **Symlink** | A symlink in your library folder points into the FUSE mount (`/mnt/infinidysk`). The media server opens it like any file on disk. | Plex and every app that runs on the same host as the mount (or in a container that shares it) |
| **STRM** | A small `.strm` text file holds a playback URL. The media server plays that URL over HTTP from neodysk. No mount is needed on the media server's side. | Emby, Jellyfin and Kodi, also on other machines |

Players on other machines that can open a network share can also browse the library over **WebDAV** at `http://<host>:3000` ([Quick start](Quick-Start#4-point-your-media-server-at-the-library)).

Is there no FUSE mount at all — a managed platform, a host that forbids `/dev/fuse`, a cluster without privileged pods? Run neodysk WebDAV-only: symlink mode is out, STRM mode and WebDAV browsing work as described here. See [WebDAV-only operation](WebDAV-Only).

![Settings, WebDAV: the read-only share and its credential](https://neodysk.stream/screenshots/settings-webdav.png)

## Symlink mode (Plex and apps on the mount host)

- The media server needs the FUSE mount at the **same path** neodysk uses, normally `/mnt/infinidysk`. In Docker, mount `/mnt:/mnt:rshared` into the media server's container too, so the symlinks resolve.
- Point the library at the Arr's root folder (for example `/data/media/tv`), not at the mount. The Arr moves the symlink there; the mount only holds the content.
- Set `PUID`/`PGID` of neodysk to the user the media server runs as, so it can read every file.
- Symlink mode needs the mount, so hosts that cannot pass `/dev/fuse` into the container use **STRM** mode or WebDAV instead ([WebDAV-only operation](WebDAV-Only)).

## STRM mode (Emby, Jellyfin, Kodi)

- STRM files are written to the STRM directory (`imports.strm_dir`, default `/data/completed-downloads`) and imported by the Arr into its root folder like any download. Details: [Connect Arr apps → STRM mode specifics](Connect-Arr-Apps#strm-mode-specifics).
- Set the **public URL** (`network.public_url`, Settings → System → Network) to the address your media server reaches neodysk at. Every STRM file carries a playback URL built from it, and the settings page warns while it is empty.
- Jellyfin and Emby read duration, codecs and audio languages of a `.strm` only when a playback session starts, not during a library scan. Turn on **Analyze each STRM import** (`imports.strm_probe`) so the Explorer and Kodi (through a `.nfo` written next to the STRM) have that information right away ([FAQ](FAQ)).
- A media group that has to rename or delete the STRM files needs group write access: set `imports.umask` to `002`, or one exact mode in `imports.handoff_permissions`.

## Library scans after an import

The files appear behind the mount, so your media server does not see a new import by itself. Add the server under **Settings → Extras → Notifications → Media servers** (type, URL, token) and neodysk asks it to rescan when an import completes. By default that rescans everything, at most once per server in 10 minutes; set the server's **scan mode** to **Only the imported folder** to refresh just the folders your Arr apps import into, within 30 seconds. A failed scan is a warning and never fails the import. Details: [Notifications → Media server scans](Notifications#media-server-scans).

## Who is watching

The media servers you configure under Settings → Extras → Notifications also tell neodysk who is watching. The Overview's **Right now** card lists each viewer with their device, whether the player is playing or paused, and the position in the item, next to the reads neodysk serves. Plex, Jellyfin and Emby are asked only while a page that shows them is open, at most every 10 seconds, so an idle install sends nothing. A server that is down or refuses the token shows as "did not report its sessions" and never raises a notification. The same data is at `GET /api/v1/playback`.

Plex shows a viewer as soon as the player reports it. Jellyfin and Emby list a client only while it plays something. Direct play through the Stremio addon has no media server in between, so those streams appear as reads only (System → Sessions).

## Season packs

A release that holds several episodes is handed off one episode at a time, as `<series>/Season NN/<series> SxxEyy`, in both modes — the layout Sonarr and the media servers expect. Turn it off with `imports.season_pack_split` ([Features](Features)).

## Subtitles

Embedded text subtitle tracks of MKV/WebM videos appear as separate files next to the video (`Movie.de.srt`, `Movie.en.forced.srt`), and sidecar subtitle files are served as they are, so a library scan finds subtitles without downloading the video. The first read of a track can answer `503` with `Retry-After` while the track is extracted; every later read is instant. Turn it off with `library.subtitles` ([Configuration](Configuration#access-accounts-and-webdav)).

## Credentials and writes

- Give media servers that use WebDAV the dedicated **read-only WebDAV login** (`webdav.read_only_user` / `webdav.read_only_password`), not the admin account ([Accounts and access](Accounts-and-Access)).
- The mount and WebDAV are read-only. A media server that tries to save artwork, `.nfo` files or subtitles into the library there is refused (`EROFS` on the mount, `403` over WebDAV), and neodysk logs it and sends a `write.rejected` notification at most once per path and client in 10 minutes. Configure the media server to keep its metadata in its own folder instead ([Troubleshooting](Troubleshooting#a-media-server-cannot-write-to-the-mount)).

## rclone in front of WebDAV

If you still serve the library through an external rclone mount of the WebDAV share, neodysk can tell rclone to forget cached directory listings when they change: [Configuration → rclone mount integration](Configuration#rclone-mount-integration).

## When playback stalls

Read [Troubleshooting → Playback stalls](Troubleshooting#playback-stalls) and attach a read trace when you report it ([Support](Support)).
