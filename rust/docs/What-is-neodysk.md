# What is neodysk?

neodysk turns Usenet into a virtual media library on your own server. Files appear in your media player almost instantly, and the video streams straight from your Usenet provider when you press play — nothing is downloaded to disk first.

## How it works in one paragraph

You request a movie or series in an app like Sonarr or Radarr. Instead of downloading the file, neodysk makes it appear in a special folder (a mount or a WebDAV share) that your media server (Plex, Jellyfin, Emby, Kodi, …) reads like a normal folder. When you press play, neodysk fetches just the parts of the file the player needs right now, directly from your Usenet provider accounts. Playback starts without waiting for a full download.

```
Sonarr / Radarr  ──request──▶  neodysk  ──streams on demand──▶  your Usenet provider
                                   │
media server (Plex, Jellyfin, …) ◀──reads the virtual folder──┘
```

## Why use it instead of downloading first

- **No waiting.** Playback can start while the file is still "downloading" in the background — it never actually lands on disk.
- **No disk space for media.** Your library can be far larger than your server's storage, because only small bookkeeping data is stored (see [System requirements](System-Requirements)).
- **One container.** A single Docker container provides the web UI, the download-client API and the file share. No extra tools to install.
- **Self-healing library.** Health checks find damaged files and ask your Arr app for a replacement automatically. PAR2 repair is available as an experiment, off by default (see [Features](Features)).

## What you need

neodysk itself is free (MIT license), but it works with your **own paid accounts**: at least one Usenet provider, and optionally an indexer for the built-in search. See [Prerequisites](Prerequisites) for details and typical costs.

## About this fork

This repository is the **DemianosHB fork** of [infinidysk](https://github.com/infinidysk/infinidysk). On top of the upstream 2.x base it adds Usenet search (indexers, search profiles), Stremio addon support, and an automatic "watchtower" that grabs better releases — see [Features](Features) and [Fork vs upstream](Fork-vs-Upstream).

> [!IMPORTANT]
> **This fork is vibe-coded.** It is developed with AI coding agents (Mistral Vibe), not hand-written commit by commit. Use it at your own risk and please report issues you find (see [Support](Support)).

## Next steps

- New here? Start with [Prerequisites](Prerequisites), then [Quick start](Quick-Start).
- Already running? See [Everyday usage](Everyday-Usage).
- Terminology unclear? See the [Glossary](Glossary).
