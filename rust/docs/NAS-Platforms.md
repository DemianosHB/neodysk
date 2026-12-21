# NAS platforms: Unraid, TrueNAS SCALE and Synology

Most neodysk installs run on a NAS: Unraid, TrueNAS SCALE or Synology. Those boxes install an app from a template or a catalog instead of a compose file, and neodysk asks for four things that are easy to get wrong by hand:

- `/dev/fuse`, so it can create the mount
- `SYS_ADMIN`, so FUSE is allowed to mount
- `apparmor:unconfined`, so the mount is not blocked where AppArmor is on
- shared mount propagation on the folder that holds the library, so the mount reaches the host and other containers

A plain Linux host with Docker follows [Quick start](Quick-Start). What the container needs in general is in [System requirements](System-Requirements); this page is only about the three NAS platforms.

## What every NAS install needs

| Setting | Value | Why |
|---|---|---|
| Device | `/dev/fuse` | Lets the container create the virtual mount |
| Capability | `SYS_ADMIN` | Required by FUSE to mount a filesystem |
| Security option | `apparmor:unconfined` | Lets the mount work where AppArmor is on; harmless where it is off |
| Mount propagation | shared (`rshared`/`shared`) | The mount is created inside the container and has to appear on the host and in other containers |
| Port | `3000` | The web UI, the SABnzbd API and WebDAV share it |
| Folder | `/config` | Settings, database, backups and repairs |

The library is always mounted at `/mnt/infinidysk` inside the container. That path is fixed unless you change `mount.dir` (see [Settings reference](Settings-Reference)); a NAS that cannot provide the folder below `/mnt` sets `INFINIDYSK__MOUNT__DIR` instead.

## Unraid

Unraid has no compose file. It reads *templates*: XML files that describe the image, the ports, the paths and the variables.

### Install the template

The template lives at [`rust/deploy/unraid/neodysk.xml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/unraid/neodysk.xml). It is not in Community Applications.

1. Download it into the folder Unraid reads user templates from, using the Unraid **Terminal** (the icon at the top right):

```bash
mkdir -p /boot/config/plugins/dockerMan/templates-user
wget -O /boot/config/plugins/dockerMan/templates-user/my-neodysk.xml \
  https://raw.githubusercontent.com/DemianosHB/neodysk/rust/rust/deploy/unraid/neodysk.xml
```

The `my-` prefix matters: Unraid saves a container's own settings as `my-<Name>.xml`, so the file with that name is the one it edits later.

2. Open **Docker** → **Add Container** and pick **my-neodysk** from the **Template** dropdown.
3. Check the paths and variables below, then press **Apply**.

From Windows or macOS you can also copy the XML to the Unraid flash share, at `\\<server>\flash\config\plugins\dockerMan\templates-user\`, and pick it up in the same dropdown.

### What the template sets

| Field | Value | Why |
|---|---|---|
| Repository | `ghcr.io/demianoshb/neodysk-rust:latest` | The neodysk image; pin a release by changing the tag, e.g. `:v2.8.0` |
| WebUI | `http://[IP]:[PORT:3000]/` | Opens the web interface |
| Config | `/mnt/user/appdata/neodysk` → `/config` | Settings and database; back this folder up ([Updates and backups](Updates-and-Backups)) |
| Library | host `/mnt/infinidysk` → `/mnt/infinidysk`, Access Mode **Read/Write:Shared** | Shared propagation, so the mount neodysk creates in that folder reaches the host and other containers. Nothing else of the host is mapped into the container |
| Kernel read-ahead | `/sys/devices/virtual/bdi` | Read-write, so neodysk can tune read-ahead per disk |
| PUID / PGID | `99` / `100` | Unraid's `nobody` and `users`; the owner of the files on the mount |
| TZ | `Etc/UTC` | Your time zone; the maintenance window follows it |
| Mount path | `/mnt/infinidysk` (`INFINIDYSK__MOUNT__DIR`) | Where the library is mounted inside the container |
| ExtraParams | `--device=/dev/fuse --cap-add=SYS_ADMIN --security-opt=apparmor:unconfined` | The device, the capability and the security option above |

### Other containers must read the mount as a slave

The mount is created by neodysk in the library folder and handed to the host through the shared access mode. Every other container that reads the library, Plex, Jellyfin, Sonarr or Radarr, adds the host folder `/mnt/infinidysk` as a path (to whatever path it wants inside) with Access Mode **Read/Write:Slave**. With plain **Read/Write** (a private mount) that container sees an empty folder, and its library scan finds nothing.

The folder is a plain directory on the Unraid root filesystem, and Docker creates it on the next start if it is missing; create it yourself before the first start so Unraid shows it right away:

```bash
mkdir -p /mnt/infinidysk
```

Check it from the host after the first import:

```bash
ls /mnt/infinidysk
```

### When the mount does not appear

- `/dev/fuse` must exist on the host: `ls -l /dev/fuse`.
- The container must carry all three settings of ExtraParams. Open **Docker** → neodysk → **Edit** and compare them.
- The Library path must be **Read/Write:Shared**. Unraid builds that do not offer that access mode cannot pass the mount to the host; use the compose file from [Quick start](Quick-Start) instead, or read the library over WebDAV on port 3000.
- WebDAV keeps working without the mount, so a media server on another machine is never blocked: [Media servers](Media-Servers).

## TrueNAS SCALE

TrueNAS SCALE 24.10 (Electric Eel) and later run Docker, and their **Custom App** screen takes a compose file. Earlier releases use a Kubernetes app model and are not covered here.

On TrueNAS `/mnt` is the **pool root**, not a folder to hand to a container, and the datasets under it are what apps share. So the mount gets a dataset of its own and **the same path inside and outside** the container, which is how TrueNAS apps find each other's folders.

1. Create two datasets, for example `tank/appdata/neodysk` and `tank/neodysk-mount`, and note the user and group that own them: `ls -n /mnt/tank/neodysk-mount`. TrueNAS apps often run as `568:568`.
2. Open **Apps** → **Discover Apps** → the menu next to **Custom App** → **Install via YAML**.
3. Name the app `neodysk` and paste this file, replacing `tank` with your pool:

```yaml
services:
  neodysk:
    image: ghcr.io/demianoshb/neodysk-rust:latest
    container_name: neodysk
    restart: unless-stopped
    environment:
      PUID: 568
      PGID: 568
      TZ: Etc/UTC
      INFINIDYSK__MOUNT__DIR: /mnt/tank/neodysk-mount
    ports:
      - "3000:3000"
    volumes:
      - /mnt/tank/appdata/neodysk:/config
      - type: bind
        source: /mnt/tank/neodysk-mount
        target: /mnt/tank/neodysk-mount
        bind:
          propagation: rshared
      - /sys/devices/virtual/bdi:/sys/devices/virtual/bdi:rw
    devices:
      - /dev/fuse:/dev/fuse
    cap_add:
      - SYS_ADMIN
    security_opt:
      - apparmor:unconfined
```

4. Press **Save**, then open `http://<truenas>:3000`.

`INFINIDYSK__MOUNT__DIR` is the setting the mount path comes from ([Settings reference](Settings-Reference)); the default `/mnt/infinidysk` does not exist on TrueNAS, so it names the dataset above instead.

Other TrueNAS apps see the library only when the mount propagates onto the pool dataset. Check with `ls /mnt/tank/neodysk-mount` on the TrueNAS shell once a job has imported. When it stays empty, point the media server at WebDAV on port 3000 instead ([Media servers](Media-Servers)); playback is the same.

## Synology

Container Manager (DSM 7.2 and later; it was called Docker before) runs compose files from the **Project** tab.

1. Save the compose file from [Quick start](Quick-Start) as `/volume1/docker/neodysk/docker-compose.yml`, with File Station or over SSH.
2. **Container Manager** → **Project** → **Create**, name it `neodysk`, choose `/docker/neodysk` as the path, and select the existing file (or paste its content into the editor).
3. Set `PUID` and `PGID` to the IDs of the folder's owner (`id <user>` over SSH) and `TZ` to your time zone.
4. Press **Done**: Container Manager builds the project, starts it, and the UI answers on `http://<synology>:3000`.

Container Manager runs the file through `docker compose`, so `devices`, `cap_add` and `security_opt` work as they do on any Docker host. The two volumes need Synology paths, because `./config` and `/mnt` mean the DSM filesystem, not a folder in the project:

```yaml
    volumes:
      - /volume1/docker/neodysk/config:/config
      - /volume1/infinidysk:/mnt/infinidysk:rshared
      - /sys/devices/virtual/bdi:/sys/devices/virtual/bdi:rw
```

`/volume1/infinidysk` is a shared folder you create in **Control Panel** → **Shared Folder**. The mount is created at `/mnt/infinidysk` inside the container, so with this mapping it appears in that shared folder on DSM and every DSM package and container finds it at the same path.

### The known limit: DSM must provide `/dev/fuse`

Some DSM releases, and some ARM models, ship a kernel without FUSE. Check before you install:

```bash
ssh admin@<synology>
ls -l /dev/fuse
```

- **The device is listed:** the FUSE mount can work, and the library appears at `/mnt/infinidysk`.
- **`No such file or directory`:** the container still starts and the UI works, but the mount never appears and the System page reports it as missing. Use WebDAV on port 3000 for the media server, or move the install to a host with FUSE. Loading the module by hand (`sudo modprobe fuse`) is refused on most DSM builds.

## After the install

- Create the admin account and follow the setup wizard (provider with a live connection test, an optional indexer, the performance preset). Do it before you expose the port: until an admin exists, anyone who reaches the page can create one.
- Point the media server at the mount or at WebDAV: [Media servers](Media-Servers).
- Add neodysk to Sonarr and Radarr as a SABnzbd client: [Connect Arr apps](Connect-Arr-Apps).
- Back up the config folder before every upgrade: [Updates and backups](Updates-and-Backups).
