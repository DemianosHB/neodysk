# Quick start

A new install of the Rust 2.x line (branch `rust`). Coming from 1.x? See [Upgrade from 1.x](Upgrade-from-1x) instead.

Only want to press play in a Stremio-based app, without Sonarr, Radarr or a media server? Follow [Streaming only](Streaming-Only) instead of steps 3 and 4 below.

On **Unraid**, **TrueNAS SCALE** or **Synology**? Those boxes install from a template or an app catalog instead of a compose file — follow [NAS platforms](NAS-Platforms), then come back at step 2.

Not sure what you need first (accounts, hardware, costs)? See [Prerequisites](Prerequisites) and [System requirements](System-Requirements). New to the terms? The [Glossary](Glossary) explains them.

## 1. Run the container

```bash
mkdir -p neodysk && cd neodysk
curl -fsSLO https://raw.githubusercontent.com/DemianosHB/neodysk/rust/rust/deploy/docker-compose.yml
# set PUID/PGID to your user's IDs and TZ to your time zone (both explained below)
docker compose up -d
```

The ready-to-run template [`rust/deploy/docker-compose.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.yml) carries every volume, device and permission neodysk needs, with a comment per variable. Its image tag defaults to `latest`; pin a release with `NEODYSK_TAG`, for example `NEODYSK_TAG=v2.7.0 docker compose up -d` (the current version is in [`rust/version.txt`](https://github.com/DemianosHB/neodysk/blob/rust/rust/version.txt)).

Available tags: `latest` (the newest published tag — pre-releases move it too), `v2.x.y` (pin a specific version; the way to stay on stable releases), `v2.x.y-beta.N` (pre-releases), `rust-dev` (manual workflow run on `rust`). Linux x64 and arm64. How versions are cut: [What's new → Versioning](Whats-New#versioning).

Hosting on a managed platform such as Elfhosted instead of your own Docker host? Use the template [`rust/deploy/docker-compose.elfhosted.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.elfhosted.yml) and follow [Elfhosted and managed hosting](Elfhosted).

Hosting somewhere that cannot pass `/dev/fuse` or `SYS_ADMIN` into a container? Use [`rust/deploy/docker-compose.webdav-only.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.webdav-only.yml) and follow [WebDAV-only operation](WebDAV-Only): the library is then served over WebDAV on port 3000 instead of a mount.

### What each part of the template does

| Line | What it means in plain words |
|---|---|
| `image: ghcr.io/demianoshb/neodysk-rust:latest` | The neodysk program, downloaded from the public image registry; `NEODYSK_TAG` picks another tag |
| `restart: unless-stopped` | Docker starts neodysk automatically after a reboot |
| `PUID` / `PGID` | Owner IDs for files neodysk creates (use your user's IDs, `id -u` / `id -g`) |
| `TZ` | Your time zone; the nightly maintenance window follows it |
| `ports: "3000:3000"` | Makes the web UI reachable at `http://<host>:3000` (UI, download-client API and file share all use this port) |
| `ports: "3443:3443"` (optional, commented out) | Only with HTTPS switched on: the web UI over HTTPS at `https://<host>:3443` (see [HTTPS and certificates](HTTPS-and-Certificates)) |
| `./config:/config` | neodysk's settings and database live here on your disk — back this folder up (see [Updates and backups](Updates-and-Backups)) |
| `/mnt:/mnt:rshared` | Lets the virtual library folder be visible to the host and other containers |
| `/sys/devices/virtual/bdi` | Kernel tuning for smooth streaming |
| `devices: /dev/fuse` + `cap_add: SYS_ADMIN` + `apparmor:unconfined` | Permissions required to create the virtual mount |

| | |
|---|---|
| **Port** | `3000`, shared by the UI, the SABnzbd API and WebDAV |
| **Mount** | The library is mounted at `/mnt/infinidysk` |

## 2. First run

Open `http://<host>:3000` and create the admin account. A fresh install then opens the **setup wizard**, which first asks how you will use neodysk. With Sonarr/Radarr it connects the Arr, adds neodysk to it as its download client and shows where the library is mounted; for streaming it covers: provider login with a live connection test, an optional indexer, the performance preset, and the addon manifest URL with a copy button. Every step saves on its own, **Skip setup** leaves it for later (the pages under **Settings** do the same thing), and an install that already has a provider or a search profile never shows the wizard — a restore goes straight to the app.

Enter goes on to the next step, and **Back** or a finished step in the list takes you to an earlier one; saving it again changes what you saved, nothing is added twice. Saving a provider checks its login first. If the check fails you see why (the system's own words are under **Details**) and can fix it or **Save anyway**; that step is then marked with a warning. A skipped step is marked as skipped. The indexer step has its own **Test connection**.

![The setup wizard's provider step, filled in and tested](https://neodysk.stream/screenshots/setup-provider.png)


> [!WARNING]
> Create the admin account **before** exposing the port to an untrusted network: until an admin exists, anyone who reaches the page can create one. To skip that step, set `INFINIDYSK_ADMIN_USERNAME` and `INFINIDYSK_ADMIN_PASSWORD` on the container: neodysk creates the admin at boot ([Configuration](Configuration#environment-variables)).

## 3. Connect your Arr apps

Add neodysk in Sonarr/Radarr/… as a **SABnzbd** download client pointing at `http://<host>:3000` with the API key from the neodysk UI. The category and import path are configured there as usual; neodysk imports the releases as symlinks (Plex and apps on the mount host) or STRM files (Emby, Jellyfin, Kodi). Step-by-step: [Connect Arr apps](Connect-Arr-Apps).

## 4. Point your media server at the library

- **FUSE mount:** `/mnt/infinidysk` on the host (requires `/dev/fuse`, `SYS_ADMIN`, the `rshared` mount propagation shown above).
- **WebDAV:** `http://<host>:3000` as a WebDAV share for players on other machines (no `/webdav` prefix; `/content` is the completed-downloads tree). Without a mount at all, see [WebDAV-only operation](WebDAV-Only).

Files are streamed from your providers on first read; playback starts without waiting for a full download. Which mode fits your media server, and what to set for it: [Media servers](Media-Servers).

## Next steps

- Day-to-day use (watching, requesting, searching): [Everyday usage](Everyday-Usage)
- Keeping the container current: [Updates and backups](Updates-and-Backups) — back up `/config`, pin a release tag, or let Diun or Watchtower do the update
- Providers and priorities: [Configuration](Configuration) and the upstream [provider docs](https://www.infinidysk.com/v2/install/providers/)
- Set up Plex, Jellyfin, Emby or Kodi: [Media servers](Media-Servers)
- Connect Arr apps: [Connect Arr apps](Connect-Arr-Apps) and the upstream [connect-arr docs](https://www.infinidysk.com/v2/install/connect-arr/)
- Stream without Arr apps (click to playback): [Streaming only](Streaming-Only)
- Play via Stremio-based addons (Nuvio, Streamio, AiOstreams): [Stremio addons](Stremio-Addons)
- All settings: upstream [settings reference](https://www.infinidysk.com/v2/reference/settings/) and [Configuration](Configuration)
- Docker details: upstream [docker install docs](https://www.infinidysk.com/v2/install/docker/)