# Quick start

A new install of the Rust 2.x line (branch `rust`). Coming from 1.x? See [Upgrade from 1.x](Upgrade-from-1x) instead.

## 1. Run the container

```yaml
services:
  neodysk:
    image: ghcr.io/demianoshb/neodysk-rust:latest
    container_name: neodysk
    restart: unless-stopped
    environment:
      PUID: 1000
      PGID: 1000
      TZ: Etc/UTC # your time zone, e.g. Europe/Oslo; the maintenance window follows it
    ports:
      - "3000:3000"
    volumes:
      - ./config:/config
      - /mnt:/mnt:rshared
      - /sys/devices/virtual/bdi:/sys/devices/virtual/bdi:rw
    devices:
      - /dev/fuse:/dev/fuse
    cap_add:
      - SYS_ADMIN
    security_opt:
      - apparmor:unconfined
```

Available tags: `latest` (last published `v2*` tag), `v2-beta.NN` (pre-releases), `rust-dev` (manual workflow run on `rust`). Linux x64 and arm64.

| | |
|---|---|
| **Port** | `3000`, shared by the UI, the SABnzbd API and WebDAV |
| **Mount** | The library is mounted at `/mnt/infinidysk` |

## 2. First run

Open `http://<host>:3000` and create the admin account, then add your Usenet providers.

> [!WARNING]
> Do this **before** exposing the port to an untrusted network: until an admin exists, anyone who reaches the page can create one.

## 3. Connect your Arr apps

Add neodysk in Sonarr/Radarr/… as a **SABnzbd** download client pointing at `http://<host>:3000` with the API key from the neodysk UI. The category and import path are configured there as usual; neodysk imports the releases as symlinks (Plex and apps on the mount host) or STRM files (Emby, Jellyfin, Kodi). Step-by-step: [Connect Arr apps](Connect‐Arr‐Apps).

## 4. Point your media server at the library

- **FUSE mount:** `/mnt/infinidysk` on the host (requires `/dev/fuse`, `SYS_ADMIN`, the `rshared` mount propagation shown above).
- **WebDAV:** `http://<host>:3000` as a WebDAV share for players on other machines.

Files are streamed from your providers on first read; playback starts without waiting for a full download.

## Next steps

- Providers and priorities: [Configuration](Configuration) and the upstream [provider docs](https://www.infinidysk.com/v2/install/providers/)
- Connect Arr apps: [Connect Arr apps](Connect‐Arr‐Apps) and the upstream [connect-arr docs](https://www.infinidysk.com/v2/install/connect-arr/)
- Play via Stremio-based addons (Nuvio, Streamio, AiOstreams): [Stremio addons](Stremio‐Addons)
- All settings: upstream [settings reference](https://www.infinidysk.com/v2/reference/settings/) and [Configuration](Configuration)
- Docker details: upstream [docker install docs](https://www.infinidysk.com/v2/install/docker/)