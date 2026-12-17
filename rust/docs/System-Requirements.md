# System requirements

## Operating system and runtime

- **Linux** on x64 or arm64. The Docker image is built for Linux only (no Alpine/musl, no Windows).
- **Docker** with the ability to pass `/dev/fuse` into the container (for the FUSE mount). The standard compose file requests the device, the `SYS_ADMIN` capability and a shared mount propagation. If the host cannot provide them, run the WebDAV-only template instead — same binary, same port, no device, capability or propagation, and the container still reports healthy: [WebDAV-only operation](WebDAV-Only).
- **A NAS** installs through its own template or app catalog: [NAS platforms](NAS-Platforms) (Unraid, TrueNAS SCALE, Synology).

## Permissions the container needs

These come from the [Quick start](Quick-Start) compose file. The three container permissions among them (`/dev/fuse`, `SYS_ADMIN`, `apparmor`) are only for the FUSE mount and are absent from the [WebDAV-only template](WebDAV-Only):

| Setting | Why |
|---|---|
| `devices: /dev/fuse` | Lets the container create the virtual mount |
| `cap_add: SYS_ADMIN` | Required by FUSE to mount a filesystem |
| `security_opt: apparmor:unconfined` | Lets the mount work under AppArmor (Ubuntu/Debian default) |
| `/mnt:/mnt:rshared` | Mount propagation, so the mount is visible to other containers and the host |
| `/sys/devices/virtual/bdi` | Lets neodysk tune kernel write-back for streaming |
| `PUID` / `PGID` | Files neodysk creates get these owner IDs |
| `TZ` | Your time zone; the nightly maintenance window follows it |

## Hardware

- **CPU:** modest. Decoding and streaming are light; a few cores are plenty for several simultaneous streams.
- **RAM:** a few GB. Memory is used for buffers and the segment cache, not for storing media.
- **Disk:** only the config directory (`/config`) — database, settings, backups, logs, and saved PAR2 repair data (capped at 4 GB). **Media files are never written to disk.**
- **Network:** the important one. Streaming speed equals your Usenet download speed, so your internet bandwidth should comfortably exceed the bitrate of what you play (e.g. ~25 Mbit/s for 4K, ~8 Mbit/s for 1080p). Playback can start immediately and catch up as bandwidth allows.

## Ports

- **3000** (TCP): web UI, the SABnzbd-compatible API for Arr apps, and WebDAV — all on the same port. See [Remote access](Remote-Access) before exposing it.

## What is *not* required

- No GPU, no large storage, no rclone or other sidecar tools, no Windows/macOS host (macOS is development-only upstream).
