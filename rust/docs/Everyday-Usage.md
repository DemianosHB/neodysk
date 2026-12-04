# Everyday usage

How to use neodysk day to day, once it is set up ([Quick start](Quick-Start)).

## Watch something

Open your media server (Plex, Jellyfin, Emby, Kodi) as usual and play the item. The file is already "there" — neodysk streams it from your providers as the player reads it. Playback may buffer briefly at the start or after a seek; that is normal while the stream ramps up. See [Troubleshooting](Troubleshooting) if stalls persist.

## Request new content

In Sonarr/Radarr (or another Arr app), search and request as usual. neodysk picks up the release, and a symlink or STRM file appears in your library folder within moments — see [Connect Arr apps](Connect‐Arr‐Apps). The Queue page in neodysk shows progress; the Overview page shows what is being read right now.

## Search and grab manually

Without an Arr app: open the **Search** page in the neodysk UI, pick a search profile, and search for a title. Send a result to the queue to import it into the library. This needs at least one indexer (see [Prerequisites](Prerequisites)).

## Play directly in Stremio-based apps

If you connected a Stremio addon (Nuvio, Streamio, AiOstreams), search inside the player app and press play — neodysk streams the chosen release straight from Usenet. See [Stremio addons](Stremio‐Addons).

## Keep an eye on the library

- **Health page:** files that failed checks, repairs in progress, and a one-click **Scan library** to re-check everything.
- **Watchtower:** upgrades it found and grabbed for you; the **Watchdog** log lists recent play attempts.
- **System page:** version, support pack (for bug reports), backups, maintenance.

## Get notified about problems

Set up notifications (Gotify, ntfy, or any webhook) so health failures, repairs and grabs reach your phone — see [Notifications](Notifications).
