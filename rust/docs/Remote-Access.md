# Remote access (using neodysk from outside your home)

By default neodysk listens on port `3000` and is meant for your **local network**. This page explains how to reach it safely from the internet — or how to keep it local-only. On a managed app platform that provides the subdomain, TLS and proxy for you (Elfhosted, …), see [Elfhosted and managed hosting](Elfhosted) instead.

> [!WARNING]
> Until you create the admin account, **anyone who can reach port 3000 can create it**. Set up the admin account first, and do not expose the port before that. See [Quick start](Quick-Start).

## Option A: VPN (simplest and safest)

Run a VPN on your home network (e.g. WireGuard, Tailscale) and connect to it from your phone/laptop. Then open `http://<neodysk-host>:3000` exactly as at home. Nothing is exposed to the internet at all.

## Option B: HTTPS

neodysk can serve HTTPS itself, with a generated self-signed certificate or your own: see [HTTPS and certificates](HTTPS-and-Certificates). That is enough on a trusted network. For the internet, a reverse proxy with a certificate your browsers already trust is the better choice:

## Option C: HTTPS via a reverse proxy

Put neodysk behind a reverse proxy that provides HTTPS (Caddy, Nginx Proxy Manager, Traefik, …):

1. Keep neodysk's port **unpublished** publicly — the proxy reaches it on the local network/container network.
2. Configure the proxy to forward `https://neodysk.yourdomain.example` → `http://<neodysk-host>:3000`, with a valid certificate (Let's Encrypt).
3. In neodysk, set the **public URL** (Settings → System → Network) to the HTTPS address, so webhooks and play URLs use the address your Arr apps and players can actually reach (see [Connect Arr apps](Connect-Arr-Apps) → Behind a reverse proxy).

Logins set `Secure` cookies, so HTTPS is required for login to work reliably behind a proxy.

### Serving neodysk below a subfolder

To reach neodysk at `https://example.org/neodysk/` instead of its own host name, set the **URL base** (Settings → System → Network, `network.url_base`, env `INFINIDYSK__NETWORK__URL_BASE`) to `/neodysk/` and restart. The value must start and end with a slash and contain no `//`, `.` or `..` segments; the default `/` changes nothing.

neodysk then answers **only** below the base — UI, REST API, WebDAV, the SABnzbd API (`/neodysk/sabnzbd/api`), addon and play URLs. `/` redirects to the base, the bare `/neodysk` redirects to `/neodysk/`, anything else is a 404, and `/healthz` stays at the root for container health checks. Paths below the base are byte-for-byte the ones neodysk serves at the root. The session cookie is scoped to the base, so other apps on the same domain never see it.

The proxy must pass the prefix **through**, not strip it. NGINX or SWAG:

```nginx
location /neodysk/ {
    proxy_pass http://<neodysk-host>:3000;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_buffering off;
}
```

A proxy that strips the prefix instead (`proxy_pass http://<host>:3000/;`) should leave `url_base` at `/` and send `X-Forwarded-Prefix: /neodysk`; neodysk adds that prefix to the play, search and addon URLs it hands out.

Set the **public URL** to the address *without* the base (`https://example.org`); neodysk appends the base itself to STRM URLs, the OIDC redirect URI (`https://example.org/neodysk/api/v1/auth/oidc/callback`) and Arr webhooks. Point Arr download clients at host `example.org`, **URL Base** `/neodysk` (SABnzbd client: URL Base `/neodysk/sabnzbd`).

Limits: the temporary upgrade and database-cutover screens answer at the root only; STRM files already written keep their old address after a base change (rewrite the library to refresh them); and a change applies after a restart.

## Turn on two-factor sign-in or add a passkey

Once the UI is reachable from outside (a public URL or HTTPS), the admin account is the way to your provider logins and API keys, so give it a second factor: **Settings → System → Access → Two-factor authentication** (an authenticator app, see [Accounts and access](Accounts-and-Access#two-factor-sign-in-authenticator-app)). Recommendations warns about an admin account without it while a public URL or HTTPS is set. A reverse proxy in front does not replace this, and SSO through your identity provider is the other way to get a second factor. A [passkey](Accounts-and-Access#passkeys) does the same job in one step and counts as protection too; it is bound to the host name of your public URL, so set the URL first.

## What NOT to do

- Do not forward port `3000` directly to the internet with plain HTTP.
- Do not share the admin account, the admin API key, or the SABnzbd API key. Treat them like passwords; see [Security and responsible use](Security-and-Responsible-Use).
- Do not post any of them in issues, screenshots or logs.

## Extra hardening

- [Accounts and access](Accounts-and-Access): give each person their own account; use read-only accounts where possible; turn on two-factor sign-in.
- Admin logins are rate-limited and repeat offenders are blocked for a day (`auth.ip_block`); a read-only WebDAV credential can serve your media server without full access.
- neodysk sends baseline [security headers](Security-and-Responsible-Use#http-security-headers) itself (`network.security_headers`). If your proxy adds the same headers, set it to `off` so they are not sent twice. HSTS is only sent when the request came in over HTTPS, so the proxy has to send `X-Forwarded-Proto: https` and be listed in `network.trusted_proxies`.
- Check that `network.trusted_proxies` lists your reverse proxy. Rate limits and address blocks then apply to the real client from `X-Forwarded-For`; without it they hit the proxy's address and one bad client would block everyone behind it.
- Keep the image current: a public instance must not lag behind a security fix. Back up `/config` first, pin a release tag, and automate the check or the update with Diun or Watchtower — see [Updates and backups → Automatic updates](Updates-and-Backups#automatic-updates).

### Ban repeat offenders at the firewall

neodysk's own block list refuses an address inside the app. To keep it out of the container altogether, let [fail2ban or CrowdSec](Security-and-Responsible-Use) read the log. Every failed sign-in logs `neodysk-auth-fail ip=<address> user=<name> route=web|webdav`. Ready-made files are in the repository's `deploy` folder:

- `deploy/fail2ban/neodysk.conf` is the filter and `deploy/fail2ban/jail.local` the jail (it bans through the `DOCKER-USER` chain, where Docker's published ports are filtered).
- `deploy/crowdsec/` holds `acquis.yaml` (reads the container's output), `neodysk-parser.yaml` and the `neodysk-bf.yaml` scenario.
- See [Security and responsible use](Security-and-Responsible-Use) for the operational-security notes.
