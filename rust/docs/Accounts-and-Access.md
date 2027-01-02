# Accounts and access

How to manage who can use neodysk — for families, shared servers or stricter setups.

## Accounts and roles

Every person gets their own account under **Settings → System → Access**:

![Settings, Access: accounts, API keys and single sign-on](https://neodysk.stream/screenshots/settings-access.png)


- **admin** — full access, including settings. The first account you create is admin; existing accounts become admins when upgrading.
- **user** — for family members and shared servers. Can browse and stream, **search and queue** releases (add by URL or NZB upload, pause, resume or delete a queue entry), **re-check or replace** a broken file, retry a failed download, and pin or unpin files. Gets "forbidden" on everything else: settings, API keys, providers, accounts, backups, maintenance and removing files from the library. The Settings entry is hidden for this role.
- **read-only** — can browse and stream, but gets "forbidden" on anything that changes data (and on API-key management).

Pick the role when you add an account. The settings the API returns to a `user` or `read-only` account have every password and key masked.

Deleting an account or changing its password immediately ends all of its sessions. So does turning two-factor sign-in on or off, removing a passkey, or resetting an account.

## Forgot the admin password

Set a new one from the host. This needs shell access to the machine neodysk runs on; the old password is not needed.

1. Stop every neodysk instance that uses the database.
2. Run `reset-password` with the service's configuration and database settings, in a foreground terminal that does not record keystrokes. With the Docker Compose file from [Quick start](Quick-Start): `docker compose stop neodysk`, then `docker compose run --rm neodysk reset-password`, then `docker compose start neodysk`. For the bare binary: `infinidysk reset-password`, with the same `INFINIDYSK_CONFIG_DIR` and `INFINIDYSK_DATABASE_URL`.
3. Type the new password twice (at least 8 characters, hidden while you type), then start neodysk again.

It changes only the admin's password, on SQLite or PostgreSQL. Existing password sessions end. The username, other accounts, API keys, SSO sessions, the authenticator app and passkeys stay as they are (a lost authenticator app is reset as described below). The command refuses to run while the config folder is in use or a restore is pending. Older versions do not know the command and may start the server instead, so update first.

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
- Failed sign-ins also count toward the [address block list](Security-and-Responsible-Use): an address that keeps failing is blocked for a day, across restarts.
- Wrong codes are rate-limited like wrong passwords: 5 failures within 10 minutes lock the sign-in for a minute, doubling per further failure up to 15 minutes. The lockout counts per address and per account, so changing address does not help someone who knows the password. While a lockout runs, the sign-in page counts the wait down and keeps **Sign in** disabled until it ends (#1039).

**Turn it off** in the same place. It asks for the password and a code (or a recovery code), then ends the account's other sessions.

**Lost the app and the recovery codes?** An admin resets the account under **Settings → System → Access → Users** (the shield button next to the **2FA** or passkey badge), or with `DELETE /api/v1/auth/users/{username}/totp`. That removes the authenticator app **and every passkey**. The account's sessions end and it signs in with its password alone until it sets one up again. If the admin is the one locked out, the same call works with the admin API key, or from the local network when the [local-network sign-in bypass](#single-sign-on-optional) is on, because those never go through the login form.

**Passkeys** are the other way to protect a local account, see [below](#passkeys). Not affected: API keys (the admin API key, the SAB key, WebDAV credentials), SSO sign-in and the local-network bypass. They skip the form, so they skip the second step.

The secret is stored readable in the database, like the other secrets neodysk has to use, so [treat backups as secrets](Updates-and-Backups). The recovery codes are stored only as hashes. 

## Passkeys

A passkey is a key pair your device keeps (fingerprint, face, device PIN, a security key or a password manager). neodysk stores only the public half, so a database or backup leak does not let anyone sign in. Any local account can have up to 10.

**Add one** under **Settings → System → Access → Passkeys**: select **Add a passkey**, name it (for example the device), enter your **current password** and confirm in the browser's own prompt. The password is asked for so a stolen session cannot add a way back in.

**Sign in** by typing the username and selecting **Use a passkey**. A passkey with user verification (PIN, fingerprint, face) is two factors in one, so it **replaces the password and the two-factor code**. The password keeps working next to it, and you need it to add or recover passkeys.

Things to know:

- **Passkeys are bound to a host name.** neodysk uses the host of the [public URL](Remote-Access) if one is set, otherwise the address you opened it with. If you later change the host name, existing passkeys stop working (the password still signs in); remove them and add them again. The settings page shows the host they are bound to.
- **A host name and a secure address are required.** Browsers allow passkeys only over HTTPS, or on `localhost`, and never for a bare IP address such as `192.168.1.10`. Over plain HTTP on an IP address the settings page explains this and the add button stays off.
- Removing a passkey ends the account's other sessions; the one you are using stays signed in. A wrong passkey counts toward the same sign-in lockout as a wrong password (per address and per account).
- Lost every device? An admin resets the account (see above), which removes the passkeys and the authenticator app.
- SSO sign-in, API keys and the local-network bypass are not affected.

## Sign-in alerts

neodysk can tell you when an account signs in from somewhere new. On a public instance this is the earliest sign of a stolen password.

- Every successful sign-in (password, password plus authenticator code, passkey or SSO) is remembered as a device: the client address and a hash of the browser's `User-Agent` (the text itself is never stored). An IPv6 client counts per /64 network, so a changing privacy address does not look new.
- A sign-in from an address the account has not used before, or from a known address with a new browser, sends the `login.new_device` [notification event](Notifications#events-you-can-subscribe-to) to every webhook that is subscribed to it (a webhook with an empty event list receives it too). The text names the account, the address, how it signed in and the browser; it never holds a password, a code or a session.
- Repeat sign-ins from the same device stay silent. An account remembers its 10 most recently used devices; a device that falls out of that list alerts again. Deleting an account forgets its devices. The first sign-in after an upgrade alerts once, because nothing is known yet; the admin created in the setup wizard is remembered without an alert.
- Failed sign-ins never raise this alert; the [address block list](Security-and-Responsible-Use) covers those. API keys, the local-network bypass and the SABnzbd API are not interactive sign-ins and are not watched.
- At most one alert per account every 5 minutes, so someone with a valid password cannot flood your channels by trying many addresses. Their devices are still remembered.

Set it up under **Settings → System → Access → Sign-in alerts** (`auth.login_alert.*`, see the [settings reference](Settings-Reference#auth)): turn it off, alert only for a new address, also watch the non-admin accounts, or change the pause between alerts. It is on by default for the admin account. A per-account choice is not available; a non-admin account is either watched together with the others or not at all.

## API keys (for apps, not people)

- The **admin API key** is shown under Settings → System → Access, the **SABnzbd API key** (used by Sonarr/Radarr as the download-client key) under Settings → Automation → Download client. Treat them like passwords — anyone with the SAB key can queue downloads. See [Connect Arr apps](Connect-Arr-Apps).
- The **Stremio addon manifest URLs** contain a per-profile token that acts as the secret — never post them publicly. To give each person their own URL and end one person's access without touching the others, create **addon access links** (Settings → Extras → Profiles), each with [its own limits](Stremio-Addons#limits-per-link) if you like. See [Stremio addons](Stremio-Addons#personal-access-links-one-url-per-person).

## Read-only WebDAV credential for your media server

If your media server should only read (recommended), create a dedicated credential under **Settings → Platform → WebDAV** (`webdav.read_only_user` / `webdav.read_only_password`). It can browse and stream but cannot upload, create folders or delete. Point Plex/Jellyfin/Emby's WebDAV mount at `http://<host>:3000` with these credentials. neodysk keeps only a keyed hash of the WebDAV passwords and never shows them again, so write the password down when you set it; if you lose it, enter a new one in the same place.

## Single sign-on (optional)

neodysk supports **OIDC SSO**: map a role claim from your identity provider to admin, user or read-only (`auth.oidc.role_claim`, `auth.oidc.admin_role` and the optional `auth.oidc.user_role`). The claim may be a string or a list. If it holds the admin value the person signs in as admin; else, if it holds the user value, as a user; if it matches nothing, the person fails closed to read-only. Leave `user_role` empty to keep the old two-role mapping. Use a different value for each role: if `user_role` equals `admin_role`, the admin match wins and Recommendations shows a warning. There is also an optional local-network sign-in bypass — admin-only.

## Related

- [Remote access](Remote-Access) — exposing the UI safely (HTTPS, VPN).
- [Security and responsible use](Security-and-Responsible-Use) — what never to share.
