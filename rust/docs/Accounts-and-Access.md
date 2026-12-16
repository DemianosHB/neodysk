# Accounts and access

How to manage who can use neodysk — for families, shared servers or stricter setups.

## Accounts and roles

Every person gets their own account under **Settings → System → Access**:

![Settings, Access: accounts, API keys and single sign-on](https://neodysk.stream/screenshots/settings-access.png)


- **admin** — full access, including settings. The first account you create is admin; existing accounts become admins when upgrading.
- **user** — for family members and shared servers. Can browse and stream, **search and queue** releases (add by URL or NZB upload, pause, resume or delete a queue entry), **re-check or replace** a broken file, retry a failed download, and pin or unpin files. Gets "forbidden" on everything else: settings, API keys, providers, accounts, backups, maintenance and removing files from the library. The Settings entry is hidden for this role.
- **read-only** — can browse and stream, but gets "forbidden" on anything that changes data (and on API-key management).

Pick the role when you add an account. The settings the API returns to a `user` or `read-only` account have every password and key masked.

Deleting an account or changing its password immediately ends all of its sessions. So does turning two-factor sign-in on or off, or resetting it.

## Two-factor sign-in (authenticator app)

Any local account, whatever its role, can ask for a code from an authenticator app after the password (TOTP, RFC 6238: 6 digits, a new code every 30 seconds). SSO accounts use their identity provider's own second factor instead.

**Turn it on** under **Settings → System → Access → Two-factor authentication**:

1. Select **Turn on two-factor sign-in**. neodysk shows a QR code and the same key as text. Scan it with an app such as Aegis, 2FAS, Google Authenticator or a password manager. The QR code is drawn in your browser; the secret is not sent to anything else.
2. Enter the code the app shows. neodysk turns two-factor on and shows **10 recovery codes** once. Store them somewhere safe: each one signs in once if you lose the app, and they are not shown again.

Turning it on signs the account out of its other sessions; the one you are using stays signed in.

**Signing in** then takes two steps. After the right password the sign-in form asks for the code. You can enter a recovery code instead. Details:

- A code is accepted from the previous, current and next 30-second step, so a clock that is a few seconds off still works.
- A code works **once**: using the same code again is refused, even inside its window. Wait for the next one.
- A recovery code works once too and is then gone. The Access page counts the ones left.
- The step after the password has 5 minutes. After that you enter the password again.
- Wrong codes are rate-limited like wrong passwords: 5 failures within 10 minutes lock the sign-in for a minute, doubling per further failure up to 15 minutes. The lockout counts per address and per account, so changing address does not help someone who knows the password.

**Turn it off** in the same place. It asks for the password and a code (or a recovery code), then ends the account's other sessions.

**Lost the app and the recovery codes?** An admin resets the account under **Settings → System → Access → Users** (the shield button next to the **2FA** badge), or with `DELETE /api/v1/auth/users/{username}/totp`. The account's sessions end and it signs in with its password alone until it turns two-factor on again. If the admin is the one locked out, the same call works with the admin API key, or from the local network when the [local-network sign-in bypass](#single-sign-on-optional) is on, because those never go through the login form.

Not affected: API keys (the admin API key, the SAB key, WebDAV credentials), SSO sign-in and the local-network bypass. They skip the form, so they skip the second step.

The secret is stored readable in the database, like the other secrets neodysk has to use, so [treat backups as secrets](Updates-and-Backups). The recovery codes are stored only as hashes. Passkeys (WebAuthn) are not part of this; they are planned as a follow-up.

## API keys (for apps, not people)

- The **admin API key** and the **SABnzbd API key** (used by Sonarr/Radarr as the download-client key) are shown under Settings → Automation. Treat them like passwords — anyone with the SAB key can queue downloads. See [Connect Arr apps](Connect-Arr-Apps).
- The **Stremio addon manifest URLs** contain a per-profile token that acts as the secret — never post them publicly. To give each person their own URL and end one person's access without touching the others, create **addon access links** (Settings → Extras → Profiles). See [Stremio addons](Stremio-Addons#personal-access-links-one-url-per-person).

## Read-only WebDAV credential for your media server

If your media server should only read (recommended), create a dedicated credential under **Settings → Platform → WebDAV** (`webdav.read_only_user` / `webdav.read_only_password`). It can browse and stream but cannot upload, create folders or delete. Point Plex/Jellyfin/Emby's WebDAV mount at `http://<host>:3000` with these credentials. neodysk keeps only a keyed hash of the WebDAV passwords and never shows them again, so write the password down when you set it; if you lose it, enter a new one in the same place.

## Single sign-on (optional)

neodysk supports **OIDC SSO**: map a role claim from your identity provider to admin, user or read-only (`auth.oidc.role_claim`, `auth.oidc.admin_role` and the optional `auth.oidc.user_role`). The claim may be a string or a list. If it holds the admin value the person signs in as admin; else, if it holds the user value, as a user; if it matches nothing, the person fails closed to read-only. Leave `user_role` empty to keep the old two-role mapping. Use a different value for each role: if `user_role` equals `admin_role`, the admin match wins and Recommendations shows a warning. There is also an optional local-network sign-in bypass — admin-only.

## Related

- [Remote access](Remote-Access) — exposing the UI safely (HTTPS, VPN).
- [Security and responsible use](Security-and-Responsible-Use) — what never to share.
