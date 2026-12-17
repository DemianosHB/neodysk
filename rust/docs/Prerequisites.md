# Prerequisites

What you need before installing neodysk — see [Quick start](Quick-Start) for the actual setup.

## 1. A Docker host

- Linux, x64 or arm64 (a NAS like Synology/QNAP works if it runs Docker and exposes `/dev/fuse`; see [NAS platforms](NAS-Platforms) for Unraid, TrueNAS SCALE and Synology).
- A host that cannot expose `/dev/fuse` or `SYS_ADMIN` to a container — a managed app platform, for example — is fine too: run neodysk WebDAV-only and let your media server read the library over the network ([WebDAV-only operation](WebDAV-Only)).
- Docker (or Docker Compose) installed.
- Enough free disk space for the **config directory only** — media is never stored (see [System requirements](System-Requirements)). A few GB are plenty to start.

## 2. A Usenet provider account (required, paid)

neodysk streams from **your own** Usenet accounts; it does not include any content or access.

- Sign up with a Usenet provider. You receive a **host** (e.g. `news.provider.example`), a **username** and a **password**, and a number of **connections** you may use at once.
- Most providers charge a monthly or yearly fee; block accounts and longer retention are common add-ons. Compare providers on retention, completion and price — the neodysk project does not endorse any specific one.
- You can add several providers in neodysk; those on the same **backbone** complement each other, different backbones add redundancy. See [Configuration](Configuration) → Providers.

## 3. An indexer (optional)

Only needed for the built-in **search** and **Stremio addons**:

- A **Newznab indexer** account with an API key, entered under Settings → Extras → Indexers, or
- **Prowlarr**, which neodysk can pull indexers and profiles from automatically (Settings → Extras → Prowlarr).

Many indexers are free; some are paid or invite-only.

## 4. Media apps (optional but typical)

- One or more **Arr apps** (Sonarr for series, Radarr for movies, Lidarr, …) to find and request releases — see [Connect Arr apps](Connect-Arr-Apps).
- A **media server** (Plex, Jellyfin, Emby, Kodi, …) to play the library, or Stremio-based apps via the addon — see [Stremio addons](Stremio-Addons).

neodysk also works standalone: you can search and queue releases directly on its Search page (needs an indexer, see above).

## Cost summary

| Item | Cost |
|---|---|
| neodysk itself | Free (MIT license) |
| Docker host / server | Your existing hardware or hosting |
| Usenet provider account(s) | Typically a monthly/yearly subscription (required) |
| Indexer / Prowlarr | Often free; some are paid |
| Arr app + media server | Free (open source) |
