# Notifications

Get a message on your phone when something happens in neodysk — a damaged file, a repair, a Watchtower grab, a failed import.

## Set up

1. Open **Settings → Extras → Notifications** in the neodysk UI.
2. Add a webhook: give it a name and paste the URL of your service.
3. Pick a **format** matching your service and choose which **events** to subscribe to (leave events empty for all except `queue.import.completed`, which you must name).
4. Press **Test** to send a trial message, then save.

## Supported formats

| Format | Service | Payload |
|---|---|---|
| `gotify` | Self-hosted Gotify server | `{title, message, priority}` — create an app in Gotify and use its token URL |
| `ntfy` | ntfy.sh or self-hosted ntfy | Plain text with a `Title` header — use your topic URL |
| `discord` | Discord channel | An embed with the event's time (red for errors, amber otherwise) — create a webhook under Server settings → Integrations and paste its URL |
| `slack` | Slack or Mattermost | `{text}` with a bold title — paste an incoming-webhook URL |
| `telegram` | Telegram bot | HTML message — use `https://api.telegram.org/bot<token>/sendMessage` as the URL and put your **chat id** in the field below it |
| `pushover` | Pushover | Form post to `https://api.pushover.net/1/messages.json` — put the **application token** in *Secret* and your **user key** in the field below the URL; errors are sent at priority 1 |
| `generic` | Any webhook endpoint | JSON `{event, title, message, timestamp, item?}` |

## Events you can subscribe to

`health.failed`, `health.repaired`, `par2.repair.succeeded`, `par2.repair.failed`, `watchtower.found`, `watchtower.grab.failed`, `queue.import.failed`, `queue.forwarded`, `queue.import.completed`, `media.scan.failed`, `provider.unreachable`, `provider.recovered`, `takedown`, `write.rejected`, `recommendation.warning`, `backup.remote.failed`, `ip.blocked`, `ip.unblocked`, `login.new_device`, `indexer.failing`, `indexer.recovered`, `subscription.expiring`

The newest 32 events also answer the SABnzbd API's `mode=warnings` (newest first, a failure as
`ERROR` and everything else as `WARNING`), so a SAB client such as a mobile app shows them without
a webhook. `mode=warnings&name=clear` empties that list; webhooks are unaffected.

`provider.unreachable` fires once when a provider has been down for five minutes (its circuit breaker is open or it keeps failing to connect); a short blip stays quiet. `provider.recovered` follows once, when a reported provider connects again. neodysk only reads the connection pool's own state for this and never opens a test connection.

`indexer.failing` fires once when an indexer refuses its API key or account, or when at least five requests in a row over 15 minutes or more failed (no answer, a server error, an invalid answer). A used-up hit or download limit is not reported. `indexer.recovered` follows once the indexer answers a search again. neodysk judges this only by the searches and NZB downloads it makes anyway; it never asks an indexer just to check it. The Indexers page shows the same state. Changing the URL or the key, or disabling or removing the indexer, clears it without a message.

`subscription.expiring` reminds you that a subscription runs out. Enter the end date on an indexer (Settings → Indexers) or a provider (Providers); it is optional. The reminder is sent 14 days before, 3 days before and on the day, each once per date, also across restarts. A date entered closer to the end sends only the nearest reminder, and a new date starts over. Disabled entries are not reminded. Days are counted in UTC.

`queue.forwarded` fires when a job that cannot be streamed is handed to the external SABnzbd ([SABnzbd fallback](Everyday-Usage#forward-unstreamable-nzbs-to-another-sabnzbd)); a forwarded job that later fails is reported as `queue.import.failed`.

**What a message names.** Import events carry the NZB name, category, size and, when completed, the number of files; health events carry the file name without its folder; provider events carry the provider's display name. Anyone who can read the destination sees these. A name shows as `Unnamed NZB` or `Unnamed file` when neodysk cannot vouch for it: a password marker in the submitted name, category or URL path, a generated name, a retry from History, or a job queued before the last restart. A provider name that looks like a connection URL or `user:password@host` shows as `(unnamed)`. A failed import or health check also carries its reason, as History does.

`queue.import.completed` fires for finished imports, so it is opt-in: a webhook with an empty event list does not receive it, and it never appears in the SAB `warnings` answer. Subscribe a webhook to it by name if you want it. Imports that finish close together are **grouped**: the first one opens a 30-second window, and when it ends the webhook gets one event: "N imports completed." with up to three of them named and the rest counted (a lone import is named and keeps its job id). A job counts once however often it is reported, and a group of 100 is sent at once. Media servers are not delayed by the grouping: each import still asks them to rescan right away ([media server scans](#media-server-scans)). `media.scan.failed` reports a [media server scan](#media-server-scans) that was refused or unreachable. `backup.remote.failed` fires when the [off-site copy](Updates-and-Backups#off-site-copy) of a backup could not be uploaded or rotated; the local backup is unaffected. `ip.blocked` and `ip.unblocked` report an [address block](Security-and-Responsible-Use) that started after repeated failed sign-ins, and one an admin lifted. `login.new_device` reports a [sign-in from an address or browser the account has not used before](Accounts-and-Access#sign-in-alerts); it carries the account name, the client address, the sign-in method and a shortened `User-Agent`, never a password, code or session.

## Media server scans

Plex, Jellyfin and Emby do not notice an import on their own, because the files appear behind the mount instead of being written into a library folder. List your servers under **Settings → Extras → Notifications → Media servers** and neodysk asks each of them to rescan when an import completes.

1. Press **Add media server**, pick the type (Plex, Jellyfin or Emby), and enter the base URL (for example `http://plex:32400`) and the token: your `X-Plex-Token` for Plex, an API key from the dashboard for Jellyfin and Emby.
2. Save, then press **Check URL and token**. It calls Plex `GET /identity` or Jellyfin/Emby `GET /System/Info` and scans nothing.

| Server | Scan request (mode Everything) | Auth |
|---|---|---|
| Plex | `GET /library/sections/all/refresh` (all libraries) | `X-Plex-Token: <token>` |
| Jellyfin, Emby | `POST /Library/Refresh` | `Authorization: MediaBrowser Token="<token>"` |

- **Scan mode.** Each server has a scan mode. **Everything** (`full`, the default) rescans every library after a queue import. **Only the imported folder** (`paths`) refreshes just the folders that changed, so a big library is not walked for one episode.
- **At most one scan per server every 10 minutes** in `full` mode, the same window as the `write.rejected` throttle. An import that finishes inside the window is not dropped: the server gets **one follow-up scan when the window ends**, however many imports came in meanwhile. A season pack whose episodes finish over a few minutes therefore ends in a scan that sees all of them, without waiting for the next import.
- **Never affects the import.** The scan runs in the background. A server that is down, refuses the token or answers an error is logged as a warning and reported as a `media.scan.failed` event, so it shows in the SAB `warnings` answer and reaches any webhook subscribed to it. The message names the server, never the URL or token.
- The URL follows the same SSRF rules as webhooks (private and loopback targets need `network.fetch_allow_private`, link-local and metadata targets are always refused). The token is masked in the API and never logged.
- A server entry without URL or token cannot be scanned; the [recommendations](Configuration#settings-recommendations) page flags it as `media_servers.incomplete`.

### Only the imported folder

With the scan mode **Only the imported folder** a server is told about folders, not about imports:

- When an Arr reports an import (neodysk registers its webhook on the Arr), the folder of each imported file is noted. The folder we handed off to the Arr or wrote STRM files into is noted too, which is what an STRM library reads.
- Within 30 seconds the server gets one request per folder (at most 20; more than that becomes one full scan). All folders noted inside the window go in the same round, and a folder noted during the window is sent when it ends.
- **Plex:** neodysk lists your library sections once every 10 minutes (`GET /library/sections`) and refreshes the section that holds the folder (`GET /library/sections/<id>/refresh?path=…`). A folder that no section holds becomes one full refresh, so an import is never missed.
- **Jellyfin and Emby:** `POST /Library/Media/Updated` with the folder as a created path. Jellyfin and Emby ignore a folder outside their libraries.
- **Path mapping.** The folder is sent as the Arr and neodysk see it. When the media server sees the same folder under another path, add a mapping in the server's settings, one per line as `our path => the server's path` (for example `/data/media => /media`); the longest matching prefix wins.
- A server without an Arr that reports imports gets only the handoff folder. Without a webhook, **Everything** is the safer mode.

## New recommendation warnings

`recommendation.warning` fires when the [recommendations](Configuration#settings-recommendations)
analysis finds a warning that was not open at the previous check, with the finding's `key` as the
item. The server checks every 10 minutes. The first check after a start only records what is open,
so a restart does not announce old findings again. A warning you ignored or that is already open
stays quiet; one that is fixed and comes back fires again. The message is a rule id, and the
recommendations page has the text and the fix.

## Writes that were refused

The mount and WebDAV are read-only: an app that writes there (a media server saving an NFO or a
sidecar subtitle, a file manager copying into the mount) is refused. `write.rejected` reports those
refusals with the path and the client, and names the surface that refused (`WebDAV share` or `FUSE
mount`). Every attempt is logged as one warning; the event fires at most once per surface, path and
client in 10 minutes, so a misconfigured app cannot flood your phone. Reads and playback are
unaffected. See [Troubleshooting](Troubleshooting) if you expected a write to work.

## Security notes

- For `discord`, `slack` and `telegram` the URL itself carries the token, and for `pushover` the user key identifies the account, so both are **shown masked** (`********`) after saving and never returned by the API or written to logs; leave the mask in place to keep the stored URL, or paste a new URL to replace it. Saving an **enabled** Telegram webhook without a chat id, or Pushover webhook without a user key or application token, is refused with the field named (a value that is only the mask counts as missing, for example after switching format); a disabled webhook may stay a draft. A webhook with a missing URL raises the recommendation "Webhook is incomplete".
- Chat messages are shortened to 1000 characters and escaped for the target service.
- Optionally set a **secret** per webhook: generic payloads are then signed (`X-Signature: sha256=HMAC(secret, body)`), ntfy receives `Authorization: Bearer <secret>`. The secret is never included in payloads or logs.
- Delivery is best-effort (3 attempts with backoff) and never blocks playback or repair. The last delivery per webhook is shown in the UI.
- A delivery counts as sent when the service confirms it. For **Discord** that means a message receipt (neodysk posts with `?wait=true`; a `204`, or a `200` without a message `id`, is reported as not confirmed); every other format counts any 2xx. A redirect is never followed and counts as a failure. On a `429` or `503` the `Retry-After` header (seconds or an HTTP date) is honoured for the next attempt, up to 30 seconds.
- A blank event message is sent as the event title for **Gotify**, **ntfy** and **Pushover**, which refuse or mis-show an empty one.
- **Pushover** `400` answers are not repeated. One that names only the notice (for example a message that is too long) fails that notice. One that names the application token or user key pauses the webhook for 10 minutes, so a wrong key does not fail every event; editing the webhook or pressing **Test** lifts the pause.
- Webhook URLs follow the same SSRF protection as NZB fetches: link-local/cloud-metadata targets are always refused; private/loopback targets need `network.fetch_allow_private` (Settings → System → Network); the NZB-fetch allowlist does not apply to webhook hosts.

See [Configuration](Configuration) → Notifications for the environment-variable form (`INFINIDYSK__NOTIFICATIONS__WEBHOOKS`, `INFINIDYSK__NOTIFICATIONS__MEDIA_SERVERS`).
