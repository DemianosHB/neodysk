# Remote access (using neodysk from outside your home)

By default neodysk listens on port `3000` and is meant for your **local network**. This page explains how to reach it safely from the internet — or how to keep it local-only.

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

## What NOT to do

- Do not forward port `3000` directly to the internet with plain HTTP.
- Do not share the admin account, the admin API key, or the SABnzbd API key. Treat them like passwords; see [Security and responsible use](Security-and-Responsible-Use).
- Do not post any of them in issues, screenshots or logs.

## Extra hardening

- [Accounts and access](Accounts-and-Access): give each person their own account; use read-only accounts where possible.
- Admin logins are rate-limited; a read-only WebDAV credential can serve your media server without full access.
- See [Security and responsible use](Security-and-Responsible-Use) for the operational-security notes.
