# Elfhosted and other managed hosting

neodysk runs on [Elfhosted](https://elfhosted.com) or any managed Docker platform that gives your app its own subdomain, terminates TLS for you, and optionally puts an auth proxy in front. This page is the setup for that; for a VPS you manage yourself, [Remote access](Remote-Access) covers the same ground with a reverse proxy you run.

The primitives neodysk needs already exist: a settable **public URL**, `network.trusted_proxies` for `X-Forwarded-For`, and OIDC sign-in for an auth proxy. This page wires them together.

## 1. Create the app

1. In the Elfhosted dashboard, create a **custom app** (Docker compose) and note the **assigned subdomain** (`https://<your-app>.elfhosted.com` or your custom domain) and the **app port** the platform gives you.
2. Copy [`rust/deploy/docker-compose.elfhosted.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.elfhosted.yml) into the app's compose file. It differs from the home [`docker-compose.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.yml) only in the published port (`NEODYSK_PORT`) and in leaving out the FUSE device — see step 4.
3. Put the `./config` volume on the platform's **persistent storage**, and start the app:

   ```bash
   NEODYSK_TAG=vX.Y.Z NEODYSK_PORT=3000 docker compose -f docker-compose.elfhosted.yml up -d
   ```

   (The file name is not auto-discovered by Compose, hence `-f`; if your platform reads a fixed `docker-compose.yml`, rename the template to that.)

   Pin a release with `NEODYSK_TAG` (current version: [`rust/version.txt`](https://github.com/DemianosHB/neodysk/blob/rust/rust/version.txt)); `latest` is the newest stable release.

## 2. First run — before anything is reachable

Open `https://<your-app>.elfhosted.com` and create the admin account in the setup wizard. Until an admin exists, anyone who can reach the app can create one (see [Quick start](Quick-Start)).

Then set, under **Settings → System → Network**:

| Setting | Value | Why |
|---|---|---|
| **Public URL** (`network.public_url`) | `https://<your-app>.elfhosted.com` | Play URLs, STRM files, addon manifest URLs, OIDC redirect and Arr webhooks are built from it — they must use the address clients can reach |
| **Trusted proxies** (`network.trusted_proxies`) | the platform's proxy addresses/CIDRs | Login and WebDAV rate limiting then throttle the real client IP from `X-Forwarded-For`, not the proxy |

Local ranges are trusted by default; pin the platform's proxy ranges explicitly so a spoofed `X-Forwarded-For` from outside cannot bypass the throttles.

## 3. Sign-in behind the platform's auth proxy (optional)

If the Elfhosted app is configured with its auth proxy (Authentik), you can let the platform authenticate users and map them into neodysk with OIDC — see [Accounts and access](Accounts-and-Access#single-sign-on-optional): set `auth.oidc.*` (issuer, client ID/secret, role claim) so a platform login lands as admin, user or read-only. Keep neodysk's own login (with TOTP or a passkey, see [Accounts and access](Accounts-and-Access)) as the fallback for when the proxy is off.

## 4. FUSE mount or WebDAV-only

The home template mounts the library via FUSE (`/dev/fuse`, `SYS_ADMIN`, `/mnt:rshared`). Managed platforms differ:

- If the platform passes `/dev/fuse` and allows the capability, uncomment the `devices`/`cap_add`/`security_opt`/`/mnt` lines in the Elfhosted template and mount as usual.
- If it does not, run **WebDAV-only**: the template already omits them, and [`docker-compose.webdav-only.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.webdav-only.yml) is the same stack with `mount.fuse` switched off. Point your media server at the WebDAV endpoint instead of a filesystem mount — `https://<your-app>.elfhosted.com` (WebDAV root), using the read-only WebDAV credential from **Settings → Platform → WebDAV** (see [Accounts and access](Accounts-and-Access#read-only-webdav-credential-for-your-media-server) and [Media servers](Media-Servers)). Arr handoff still writes STRM files to the host paths your media server reads — use STRM mode, since a symlink would point into the missing mount. Full guide: [WebDAV-only operation](WebDAV-Only).

## 5. Bandwidth and backups

Usenet streaming generates steady egress — check the platform's fair-use/bandwidth terms before pointing a large library at it. Pinning popular files to the disk cache (`performance.pin_cache_gb`) reduces repeat traffic.

Everything neodysk stores lives in `./config` on the persistent volume; back it up before upgrades ([Updates and backups](Updates-and-Backups)). The config holds provider logins and API keys in readable form, so treat every backup as a secret. neodysk can encrypt its scheduled backups and copy them to S3-compatible storage or a WebDAV folder, which keeps a copy off the app host: see [Encrypted backups](Updates-and-Backups#encrypted-backups) and [Off-site copy](Updates-and-Backups#off-site-copy).

## Related

- [Remote access](Remote-Access) — the same setup on your own VPS with Caddy/NPM/Traefik
- [HTTPS and certificates](HTTPS-and-Certificates) — neodysk's own TLS if you ever run it without a platform proxy
- [Security and responsible use](Security-and-Responsible-Use) — operational security for internet-facing instances
- [Quick start](Quick-Start) · [System requirements](System-Requirements)
