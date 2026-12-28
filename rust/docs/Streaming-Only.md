# Streaming only (no Arr apps)

Use neodysk as a pure streaming backend: pick a title in a Stremio-based app, press play, and it streams from your Usenet provider. No Arr apps are involved.

This page is the whole path, from a fresh install to the first stream. Nothing on it needs Sonarr, Radarr, a media server or a download queue.

## What you need

- A Docker host and a Usenet provider account, as described in [Prerequisites](Prerequisites).
- One Newznab **indexer** with an API key (or a Prowlarr instance that has them). Streaming needs an indexer, because the indexer is how a click finds a release.
- A Stremio-based app that accepts custom addons: Stremio itself, Nuvio, Streamio or AIOStreams.

You do not need Sonarr, Radarr or any other Arr app, a Plex/Jellyfin/Emby/Kodi server, or the library mount. The compose template still grants the permissions for the virtual mount; leave them as they are.

## 1. Install and sign in

Run the container and create the admin account exactly as in [Quick start](Quick-Start), steps 1 and 2. Then stop: skip step 3 (Connect your Arr apps) and step 4 (Point your media server at the library).

## 2. Provider, indexer and addon URL

A fresh install opens the **setup wizard**. It covers everything this guide needs:

1. **Provider:** host, username, password and connections, with a live connection test ([Configuration](Configuration) → Providers).
2. **Indexer:** the Newznab URL and API key ([Search and profiles](Search-and-Profiles)).
3. **Performance preset:** `balanced` is a good start (see [Tuning slow starts](#tuning-slow-starts) below).
4. **Addon URL:** name a search profile and copy its manifest URL.

Every step saves on its own, and **Skip setup** leaves it for later. The same settings live under **Settings** (providers, **Extras → Indexers**, **Extras → Profiles**) if you skipped the wizard.

The manifest URL looks like this; the token is a secret, so keep it private:

```
http(s)://<neodysk-host>:3000/adapters/addon/<token>/manifest.json
```

The player app must be able to reach that address. For use outside your home network, see [Remote access](Remote-Access).

## 3. Add the addon to your player app

Add the manifest URL as a custom addon in your app. The exact menus differ per app; the short version for each is in [Stremio addons](Stremio-Addons#3-connect-the-addon).

## 4. Press play

Search a movie or series in the app and open a neodysk stream, or use neodysk's own searchable catalog inside the player ([Stremio addons](Stremio-Addons#searchable-catalog-search-from-inside-the-player)). Clicking a stream starts playback.

What happens behind the click:

- With `play.stream_mode` set to `direct` (the default), neodysk streams the winning release straight from your provider. Nothing is queued, downloaded or imported, and the file never appears in a library.
- Seeking works: the stream answers `Range` requests.
- If the provider stalls mid-stream, neodysk fails over to another candidate release instead of stopping.
- The time one click may spend finding a playable release is capped by `play.total_budget_seconds` (default 30 seconds).
- Downloading a release's NZB from the indexer may take up to `play.nzb_fetch_timeout_seconds` (default 30) of that time, less a 5-second reserve. Large releases can need well over 10 seconds; raise both settings if their first play fails.

`direct` is the default, so there is nothing to switch on. `queue` is the other value: it downloads the whole release first and plays it from the library, which is the opposite of what you want here. An unknown value falls back to `direct`. The full behavior, including how stalls are handled, is on [Direct play and failover](Direct-play-and-failover).

### Where your plays show up

A direct stream is not in the library, so it has no library health. You can still see it:

- **Queue → Direct plays** lists the direct streams of the last 7 days, ten per page. The short reads a player makes before it plays are folded away behind their count.
- **Overview → Downloads by indexer** counts the direct plays of the last 30 days per indexer.
- **Library health** reports the reads separately from library files.
- The API has `GET /api/v1/history/plays` (the last 7 days, at most 200) and the `adhoc` section of `GET /api/v1/health/summary`.

## Optional: watchlists

If you keep a Trakt, MDBList or Plex watchlist, [Watchlists](Watchlists) prepare every new title on it, so it is ready when you open it in the app. Nothing is downloaded unless you choose the queue action.

If your household requests films and series in **Overseerr or Jellyseerr**, add it as a watchlist too: every approved request is searched and prepared or queued like a title on a list, and its webhook starts the run as soon as a request is approved. See [Overseerr / Jellyseerr](Watchlists#overseerr--jellyseerr).

## How fast is the first play?

There is no fixed number; it depends on your provider, the release and how many candidates a click has to try. What you can expect:

- The very first play of a release measures its layout before the first byte, and waits at most 4 seconds for that. Later plays of the same release reuse the result (`play.geometry_cache_ttl_seconds`, default 3600).
- A release packed in an archive is inspected on the fly, up to `play.archive_inspect_timeout_seconds` (default 20) plus `play.archive_inspect_timeout_seconds_per_gb` (default 2) per declared GB, and never longer than the click's budget.
- If a candidate is dead, the click tries the next one, so a bad first candidate costs seconds, not a failed play.

If you want numbers for your own setup, press play on a few titles and watch **Queue → Direct plays**.

## Tuning slow starts

Change one thing at a time and try again.

- **More provider connections, or a second provider.** Most slow starts are limited by how many connections your provider account allows. Providers on different backbones also cover missing articles ([Configuration](Configuration) → Providers).
- **Read-ahead.** `performance.read_ahead_mb` sets how far each open file fetches ahead of the player; a larger value smooths out slow connections at the cost of memory. The preset in the wizard sets it for you, and unset values follow the preset. Balanced and Max playback let sustained direct reads of large articles grow beyond that window within the shared memory budget; Low Resources and an explicit limit keep it fixed ([Settings reference](Settings-Reference#performance)).
- **Preflight.** It is off by default. With `preflight.mode` set to `light`, `standard` or `full`, search candidates are verified in the background, so a click skips releases known to be dead ([Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight#preflight--background-verification)).
- **Verification at click time.** `play.verify_mode` (`none` by default, or `stat` / `body`) checks a candidate before it plays. That can avoid a dead start but spends part of the click budget, so prefer Preflight first.
- **Skipping bad releases.** A release that stalled or that the player abandoned is skipped for `play.stall_negative_marking_minutes` (default 15), so a retry serves the next candidate.

How the cost of each setting was measured is on [Performance](Performance). Memory use after playback was analyzed in [issue #567](https://github.com/DemianosHB/neodysk/issues/567): it falls back once playback has been idle for a while.

## If it does not play

- **"No streams" in the app:** check that the profile has at least one enabled indexer and that the manifest URL is reachable from the app.
- **Plays start, then stall:** try a second provider connection or backbone, then see [Troubleshooting](Troubleshooting).
- **A different release plays every time:** that is the failover at work; see [Direct play and failover](Direct-play-and-failover).

neodysk is for streaming content you have the right to access. See [Security and responsible use](Security-and-Responsible-Use).
