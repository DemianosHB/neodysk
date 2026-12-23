# WebDAV-only operation (no FUSE mount)

neodysk normally serves your library two ways: a built-in **FUSE mount** and **WebDAV**. The mount needs `/dev/fuse`, `SYS_ADMIN` and a shared mount propagation, which some hosts cannot give a container. On those hosts run neodysk **WebDAV-only**: the same binary, the same database, the same SABnzbd API — the library is served over WebDAV on port `3000` instead of a folder.

## When to use it

- A managed app platform (Elfhosted, see [Elfhosted and managed hosting](Elfhosted)) that does not pass `/dev/fuse` into the container or does not allow `SYS_ADMIN`.
- A Kubernetes cluster without privileged pods, or a platform that refuses `security_opt: apparmor:unconfined`.
- A host where you cannot use `:rshared` mount propagation, so other containers never see the mount.

You do **not** need it on a normal Docker host on Linux — the standard [`docker-compose.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.yml) and [Quick start](Quick-Start) set the mount up in four lines.

## What changes without the mount

Nothing in the app depends on the mount existing:

- **The server starts and reports healthy.** Without a mount, `/healthz` answers `"status": "healthy"` with `"mount": "off"` — the mount check does not count, so Docker's `HEALTHCHECK` passes. Starting the standard template on a host without the device logs one warning about `/dev/fuse`; with the switch off there is not even that.
- **WebDAV, the SABnzbd API, the UI, search and streams are unaffected.** Reads go through the same streaming engine.
- **Arr handoff still runs.** neodysk still writes the handoff files into the folders the Arr reads, so the imports keep working.

## 1. Run the WebDAV-only template

```bash
mkdir -p neodysk && cd neodysk
curl -fsSLO https://raw.githubusercontent.com/DemianosHB/neodysk/rust/rust/deploy/docker-compose.webdav-only.yml
# set PUID/PGID to your user's IDs and TZ to your time zone
docker compose -f docker-compose.webdav-only.yml up -d
```

[`docker-compose.webdav-only.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.webdav-only.yml) is the standard template minus the three permissions the mount needs, with the mount switched off explicitly:

| Removed or changed | Why |
|---|---|
| `devices: /dev/fuse` | The host does not hand the device in |
| `cap_add: SYS_ADMIN` | No filesystem is mounted, so the capability is not needed |
| `security_opt: apparmor:unconfined` | Nothing bypasses AppArmor any more |
| `/mnt:/mnt:rshared` → `/mnt:/mnt` | Plain bind mount: no propagation for a mount that does not exist, but the library folders for STRM files stay |
| `INFINIDYSK__MOUNT__FUSE: "false"` added | Tells neodysk not to look for `/dev/fuse` and not to log a failure |

The same switch is in the UI: **Settings → Platform → Mount → Serve the built-in FUSE mount** (`mount.fuse`). Leave the mount **directory** setting (`mount.dir`, default `/mnt/infinidysk`) as it is — paths neodysk hands to Arr apps and STRM URLs are built from it.

Also set the **public URL** (Settings → System → Network) to the address players and Arr apps reach neodysk at, as in [Remote access](Remote-Access) or [Elfhosted](Elfhosted); STRM files and play URLs are built from it.

## 2. Point your Arr apps at STRM mode

The handoff has two shapes and only one of them works without a mount:

- **STRM mode — use this.** The Arr imports small `.strm` files into its own root folder. Each file holds a playback URL, and the media server plays that URL over HTTP. No filesystem mount is involved anywhere. Setup: [Connect Arr apps → STRM mode specifics](Connect-Arr-Apps#strm-mode-specifics).
- **Symlink mode — not usable.** The symlink points into the FUSE mount, which does not exist here, so the media server would find a dangling link.

STRM files are written to `imports.strm_dir` (default `/data/completed-downloads`), so that folder has to be visible to the Arr app, exactly as in the mount setup. Keep `PUID`/`PGID` at the user the Arr and the media server run as.

## 3. Point your media server at WebDAV

WebDAV answers on the **same port as the UI**, at the root of that port — there is no `/webdav` prefix:

| What | Address |
|---|---|
| WebDAV root (the whole virtual tree) | `http://<host>:3000/` |
| Completed downloads, ready to browse | `http://<host>:3000/content` |
| A single file's stream, for a player with a URL | `http://<host>:3000/view/content/<path>` |

Use the dedicated **read-only WebDAV credential** from **Settings → Platform → WebDAV** (`webdav.read_only_user` / `webdav.read_only_password`) — not the admin account. It can browse and read, but cannot write, create folders or delete ([Accounts and access](Accounts-and-Access#read-only-webdav-credential-for-your-media-server)).

- **Plex** does not mount WebDAV by itself; use STRM mode (step 2) or a WebDAV-capable mount helper on the Plex host.
- **Jellyfin, Emby and Kodi** either read the STRM files from the Arr's root folder (recommended — they treat them like any media file) or, if the player mounts WebDAV, browse `http://<host>:3000/content`. Kodi reads `.strm` files directly and is the easiest of the three.
- **Players behind a TLS proxy** use the proxy's `https://` address in both cases; neodysk itself stays on plain HTTP inside ([Remote access](Remote-Access)).

Over HTTPS the same paths apply with `https://` and the proxy's port.

## 4. Trade-offs

These are the real differences; none of them needs a workaround, but know them before you choose:

- **No POSIX filesystem semantics.** There is no path the media server can `stat`, `open` and `mmap` in the usual way, so nothing that expects a folder of ordinary files works as-is: no hard links, no inode-based tooling, no library folder the media server walks on its own disk. WebDAV clients and STRM files replace that, which is why some players are noticeably happier with STRM.
- **Media servers scan differently.** A WebDAV library is rescanned over the network; STRM libraries scan fast because the files are local. Register the media server under **Settings → Extras → Notifications → Media servers** so neodysk asks it to rescan after an import ([Notifications](Notifications#media-server-scans)).
- **Pin-to-disk and the disk cache still work.** `performance.pin_cache_gb` and the disk cache are below the delivery layer, so a pinned file is served from local disk over WebDAV exactly as it would be over the mount.
- **Arr handoff is unchanged.** The Arr still imports the STRM files, and neodysk still reports completed downloads under `<mount.dir>/completed-symlinks` for the Arr's remote path mapping.
- **Playback sessions and metrics are identical.** Reads over WebDAV and over the mount land in the same sessions, traces and [metrics](Metrics-and-Dashboards).
- **Broken files can be deleted.** Without an Arr that imported it, a file that health checks find broken is deleted by default. See [Broken files no Arr can replace](Everyday-Usage#broken-files-no-arr-can-replace) before you rely on hand-added files.

## 5. How the container behaves without `/dev/fuse`

If you start the **standard** template on a host without the device, neodysk does not crash or half-start. It logs one warning naming the reason and the fix — `FUSE mount disabled` with `reason=/dev/fuse is missing`, then the four compose lines to add, or "turn the built-in mount off in Settings → Mount or set `INFINIDYSK__MOUNT__FUSE=false`" (that page is under **Platform**) — and everything else keeps running. `/healthz` reports the mount as `off`, so the container is healthy instead of being restarted in a loop. Turning the switch off yourself just makes the log quiet.

## 6. Moving back to the FUSE mount

Nothing is converted; the switch is one setting:

1. Stop the container.
2. Add the four lines back to the compose file — `devices: /dev/fuse`, `cap_add: SYS_ADMIN`, `security_opt: apparmor:unconfined`, and `:rshared` on the library volume — or switch to [`docker-compose.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.yml).
3. Set `INFINIDYSK__MOUNT__FUSE: "true"` (or turn **Settings → Platform → Mount → Serve the built-in FUSE mount** on) and start it again.
4. Check the **System** page (or `GET /api/v1/status`) shows the mount as mounted, then point the media server at `/mnt/infinidysk` instead of WebDAV.

Symlink mode becomes usable again once the mount is up; existing STRM files keep working in both modes.

## Related

- [Media servers](Media-Servers) — symlink vs STRM mode per player
- [Accounts and access](Accounts-and-Access) — the read-only WebDAV credential
- [Elfhosted and managed hosting](Elfhosted) — the managed-platform setup
- [Remote access](Remote-Access) — HTTPS in front of port `3000`
- [System requirements](System-Requirements) · [Prerequisites](Prerequisites) · [Quick start](Quick-Start)
