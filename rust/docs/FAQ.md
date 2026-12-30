# FAQ — frequently asked questions

## Basics

**Does neodysk download everything to my disk?**
No. Media files are streamed from your Usenet providers on demand and never stored. Only small bookkeeping data lives in `/config` (see [System requirements](System-Requirements)).

**Do I need Sonarr or Radarr?**
No. They are the convenient way to request content automatically ([Connect Arr apps](Connect-Arr-Apps)), but you can also search and queue releases directly on neodysk's Search page — that needs an indexer ([Prerequisites](Prerequisites)).

**Which media servers work?**
Plex, Jellyfin, Emby, Kodi and anything else that can read a FUSE mount or WebDAV share. Plex and apps on the mount host use symlinks; Emby/Jellyfin/Kodi typically use STRM files. To serve both kinds at once, set the import strategy to `both`: the Arr keeps importing symlinks from the mount, and the STRM files are written beside it for the media server that reads them.

With STRM files, Jellyfin and Emby show duration, codecs and audio languages only after the first playback: they probe a `.strm` when a session starts and not during a library scan. **Analyze each STRM import** (`imports.strm_probe`, off by default) runs ffprobe on every import instead, so neodysk's Explorer shows those details immediately and Kodi reads them from the `.nfo` file written beside each STRM ([Features](Features)).

**What does it cost?**
neodysk itself is free (MIT). You pay for your own Usenet provider account (required); indexers are often free. See [Prerequisites](Prerequisites).

**Why do environment variables, the mount and the metrics say "infinidysk"?**
neodysk builds on the upstream infinidysk 2.x codebase, and the fork keeps its identifiers — the `INFINIDYSK__…` environment prefix, the `/mnt/infinidysk` mount and the `infinidysk_` metric prefix — so upstream documentation and tooling keep working. The product, the image and this repository are neodysk.

**Which languages does the web UI speak?**
English, German and French. The UI follows your browser's language and has a language picker; the choice is stored per browser. More languages can be contributed — see [Contributing](Contributing#translate-the-ui).

**Can several people use it at once?**
Yes — create one account per person and give each the right role ([Accounts and access](Accounts-and-Access)). Multiple streams can play simultaneously, limited by your bandwidth and provider connections.

## Playback

**Why does playback buffer at the start or after seeking?**
The file streams from Usenet in real time. Give it a moment to ramp up; a read trace (System page → **Read traces**) shows exactly where a stream stalled if problems persist ([Troubleshooting](Troubleshooting)).

**A file shows as damaged/missing. What happens?**
Scheduled health checks detect it and ask the Arr for a replacement. With PAR2 repair on (**Settings → Automation → Health monitoring → Advanced settings**, off by default) neodysk repairs the file itself when no replacement is found. A broken file that no Arr imported is deleted by default (unless it ever had a PAR2 repair); how to keep it instead: [Broken files no Arr can replace](Everyday-Usage#broken-files-no-arr-can-replace). You can also trigger a full **Scan library** on the Library health page.

**Can I watch something outside my home network?**
Yes, safely via VPN or HTTPS (the built-in [HTTPS](HTTPS-and-Certificates) or a reverse proxy) — see [Remote access](Remote-Access). Never expose port 3000 with plain HTTP.

## Setup

**Why does the container need `/dev/fuse`, `SYS_ADMIN` and `apparmor:unconfined`?**
Those permissions let neodysk create the virtual mount your media server reads. The [Quick start](Quick-Start) compose file includes them; [System requirements](System-Requirements) explains each line.

**Why does neodysk say "an active infinidysk mount already uses this directory"?**
A neodysk is still serving that mount directory — usually the previous container, or one that has not finished stopping. Stop it before starting another; the new one never detaches a live mount. A killed container or a shutdown that could not unmount leaves the mount attached with nobody serving it, and the next start clears that itself (Linux 3.15 or later). On an older kernel, detach it first: `fusermount3 -uz /mnt/infinidysk` (or your own `mount.dir`). Details in [Troubleshooting](Troubleshooting#an-old-fuse-mount-blocks-startup).

**How do I update?**
Back up `/config`, pull the new image, recreate the container with the same config volume. Step by step: [Updates and backups](Updates-and-Backups).

**I moved from 1.x — where did my library go?**
The one-time importer carries config, library and history over. See [Upgrade from 1.x](Upgrade-from-1x).

## Still stuck?

See [Troubleshooting](Troubleshooting) for what to include in a bug report, or [Support](Support) for where to ask.
