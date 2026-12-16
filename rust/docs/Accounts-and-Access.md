# Accounts and access

How to manage who can use neodysk — for families, shared servers or stricter setups.

## Accounts and roles

Every person gets their own account under **Settings → System → Access**:

![Settings, Access: accounts, API keys and single sign-on](https://neodysk.stream/screenshots/settings-access.png)


- **admin** — full access, including settings. The first account you create is admin; existing accounts become admins when upgrading.
- **user** — for family members and shared servers. Can browse and stream, **search and queue** releases (add by URL or NZB upload, pause, resume or delete a queue entry), **re-check or replace** a broken file, retry a failed download, and pin or unpin files. Gets "forbidden" on everything else: settings, API keys, providers, accounts, backups, maintenance and removing files from the library. The Settings entry is hidden for this role.
- **read-only** — can browse and stream, but gets "forbidden" on anything that changes data (and on API-key management).

Pick the role when you add an account. The settings the API returns to a `user` or `read-only` account have every password and key masked.

Deleting an account or changing its password immediately ends all of its sessions.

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
