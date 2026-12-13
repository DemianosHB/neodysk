# Notifications

Get a message on your phone when something happens in neodysk — a damaged file, a repair, a Watchtower grab, a failed import.

## Set up

1. Open **Settings → Extras → Notifications** in the neodysk UI.
2. Add a webhook: give it a name and paste the URL of your service.
3. Pick a **format** matching your service and choose which **events** to subscribe to (leave events empty for all).
4. Press **Test** to send a trial message, then save.

## Supported formats

| Format | Service | Payload |
|---|---|---|
| `gotify` | Self-hosted Gotify server | `{title, message, priority}` — create an app in Gotify and use its token URL |
| `ntfy` | ntfy.sh or self-hosted ntfy | Plain text with a `Title` header — use your topic URL |
| `generic` | Any webhook endpoint | JSON `{event, title, message, timestamp, item?}` |

## Events you can subscribe to

`health.failed`, `health.repaired`, `par2.repair.succeeded`, `par2.repair.failed`, `watchtower.found`, `watchtower.grab.failed`, `queue.import.failed`, `queue.forwarded`, `provider.unreachable`, `takedown`, `write.rejected`, `recommendation.warning`

The newest 32 events also answer the SABnzbd API's `mode=warnings` (newest first, a failure as
`ERROR` and everything else as `WARNING`), so a SAB client such as a mobile app shows them without
a webhook. `mode=warnings&name=clear` empties that list; webhooks are unaffected.

`queue.forwarded` fires when a job that cannot be streamed is handed to the external SABnzbd ([SABnzbd fallback](Everyday-Usage#forward-unstreamable-nzbs-to-another-sabnzbd)); a forwarded job that later fails is reported as `queue.import.failed`.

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

- Optionally set a **secret** per webhook: generic payloads are then signed (`X-Signature: sha256=HMAC(secret, body)`), ntfy receives `Authorization: Bearer <secret>`. The secret is never included in payloads or logs.
- Delivery is best-effort (3 attempts with backoff) and never blocks playback or repair. The last delivery per webhook is shown in the UI.
- Webhook URLs follow the same SSRF protection as NZB fetches: link-local/cloud-metadata targets are always refused; private/loopback targets need `network.fetch_allow_private` (Settings → System → Network); the NZB-fetch allowlist does not apply to webhook hosts.

See [Configuration](Configuration) → Notifications for the environment-variable form (`INFINIDYSK__NOTIFICATIONS__WEBHOOKS`).
