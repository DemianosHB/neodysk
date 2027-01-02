# Updates and backups

Plain-language guide to keeping neodysk current and safe.

## Back up before every upgrade

Everything neodysk stores lives in the **config directory** (`/config` in the container, `./config` in the quick-start compose file): the database, settings, download history, backups, logs and the `repairs/` folder. **Back up the whole directory before every upgrade.** Moving to a new machine means copying this directory — nothing else.

You can also let neodysk back itself up: scheduled backups are configured under Settings → System → Backups and cover the database (SQLite file copy or `pg_dump` for PostgreSQL, each paired with the `repairs/` folder). Restores run from the UI and verify the backup before touching the current data. A SQLite backup is self-contained: it carries the bytes of every saved repair, and repairs kept only in a [repair bucket](Configuration) are fetched from it while the backup is made, so a backup fails rather than silently leaving one out. If neodysk cannot open the repair folder and a repair has no usable embedded or confirmed bucket copy, the backup stops before it replaces or prunes an older backup. The error names the folder and the reason; correct its ownership or permissions and run the backup again. A single missing or damaged patch in a folder that opens is still left out and checked again after a restore. The backup list shows how many repair files and bytes a restore writes. A backup with more than the normal 4 GB of repair storage asks for an extra confirmation (`expand_repairs=true` on the API) and needs room for the expanded files in the repair folder; neodysk checks both before it restarts. See [Configuration](Configuration) → Database.

## Encrypted backups

Set a passphrase under **Settings → System → Backups → Storage** (`maintenance.backup.passphrase`, a secret) and every new backup is written as an `age` file: the file name gains `.age` (`<name>.sqlite.age` or `<name>.sql.age`), the plain copy is deleted once the encrypted one is verified, and the list shows it like any other backup. The passphrase is never stored inside a backup.

- Restoring an encrypted backup asks for the passphrase, unless the same passphrase is still saved, and the check happens before anything in the config folder is touched: a wrong passphrase fails with "The backup passphrase does not open this backup" and leaves the current database alone.
- Verification of an encrypted backup decrypts it to a private scratch file, checks it, and deletes the scratch file again.
- Downloading a backup gives you the `age` file itself, which you can open with `age --decrypt` and the passphrase.
- **Keep the passphrase somewhere else.** Without it an encrypted backup cannot be restored, and neodysk cannot recover it.
- **PostgreSQL:** the `pg_dump` is encrypted the same way. Only the dump is: the `<name>.repairs` folder beside it holds repair bytes of media files, not logins or keys, and stays plain. Verifying an encrypted dump decrypts it to a scratch file with the saved passphrase and deletes it again. To restore, neodysk decrypts the dump into your config folder as `pg-restore.sql` before the restart (the restart has no passphrase) and deletes that file when the restore has finished, whatever its result; a wrong passphrase fails at that first step and leaves the database alone.
- Encrypted backups can be copied [off-site](#off-site-copy) as they are.

## What a backup contains

A backup holds your settings as neodysk stores them, so **treat every backup and every copy of `/config` as a secret**. It contains your Usenet provider logins, the Arr and Prowlarr API keys, the SAB and admin API keys, the single sign-on client secret, notification webhook secrets, the Trakt client secret and the Trakt and Plex logins of [watchlists](Watchlists), the MDBList API key and the two-factor (TOTP) secrets of local accounts, all in a form that can be read back. Passkeys are stored as public keys only, which cannot sign in. These values have to be usable by neodysk, so they cannot be hashed. The two WebDAV passwords are the exception: they are stored as a keyed hash (HMAC-SHA-256), so a backup does not reveal them. Keep backups on storage only you can read, and do not post them in issues. A [support pack](Troubleshooting) never contains these values.

## Updating the container

1. Back up `/config` (copy it, or use a built-in backup).
2. Pull the new image, e.g. `docker pull ghcr.io/demianoshb/neodysk-rust:latest` — or change the tag in your compose file to a specific version (`vX.Y.Z`, or a pre-release `vX.Y.Z-beta.N`).
3. Recreate the container with the **same** config volume and settings:
   `docker compose up -d` after editing the file, or your usual compose workflow.
4. Open the UI and check the System page: it shows the running version, and the release notes of what changed.

**How you learn about a new release:** a published image checks this fork's image registry (`ghcr.io/demianoshb/neodysk-rust`) once an hour. When a newer `vX.Y.Z` release exists, the version box in the sidebar gets a highlighted border and an arrow icon, and the System page shows a "vX.Y.Z available" link to that release's notes on GitHub. A stable version is only offered stable releases; a pre-release is offered pre-releases too. `rust-dev` builds and images you built yourself do not check.

Your library, history and settings carry over automatically — the config directory is the source of truth.

The first start after an upgrade can take longer with a large SQLite library: neodysk prepares new database indexes before it does anything else, and the web UI answers only after that. Let it finish; later starts are as fast as before.

### From 2.x to 3.x

An ordinary update: back up, pull, recreate. There is no import and nothing to convert, and the image name stays the same. The major version changed because one admin API route did: `POST /api/v1/providers/{id}/speed-test` no longer accepts an empty body and needs a byte budget. Only your own scripts that call this route have to change ([API reference](API-Reference)); the web UI already does it.

## Choosing a version

- `latest` — the newest stable release. Pre-releases do not move it.
- `vX.Y.Z` — recommended when you want to decide about every update: pin the version and move it yourself after reading the release notes.
- Any older `vX.Y.Z` also works to roll back (see below).
- `vX.Y.Z-beta.N` — pre-releases with newer features; expect rough edges. No moving tag follows them, so set the exact tag.
- `rust-dev` — development builds straight from the `rust` branch; for testing only. The tag exists only after a maintainer started such a build.

**Checking where an image comes from (optional):** releases after v3.1.0 carry a signed build provenance. With the [GitHub CLI](https://cli.github.com/), this confirms that the image was built by this repository's workflow:

```sh
gh attestation verify oci://ghcr.io/demianoshb/neodysk-rust:latest --repo DemianosHB/neodysk
```

**Going back to an older version:** versions before this change read a stored WebDAV password hash as the password text, so WebDAV logins fail until you enter the passwords again in Settings → Platform → WebDAV. Nothing else is affected.

A Supernews profile needs extra care when going back from a version that uses `news.supernews.com`. Loading the profile resolves either retired regional hostname to the official name, and a settings write — including a startup maintenance change — can save that name. Builds before this change reject it for the Supernews profile, even when the provider is disabled. If the older build fails to start, restore the database backup made before the upgrade; restoring only the executable files does not revert settings. See [Configuration → Providers](Configuration#providers).

See [What's new](Whats-New) for the plain-language highlights of each release.

## Automatic updates

A public instance should not lag behind a security fix, and `docker compose pull && docker compose up -d` at 3 a.m. is the wrong tool. Two sidecars can do it for you: **Diun** only tells you about a newer image, **Watchtower** (`containrrr/watchtower`, not neodysk's own [Watchtower](Watchtower-Warden-and-Preflight) feature) pulls it and restarts the container.

Both live in [`rust/deploy/docker-compose.updates.yml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/deploy/docker-compose.updates.yml). That file is an **overlay**: it adds the sidecars to the stack and labels the neodysk container, so your existing `docker-compose.yml` stays the template you edit. Each sidecar is behind a profile, so exactly one of them runs.

**Back up `/config` first.** An update runs new code against your database. Copy the folder or take a [built-in backup](#back-up-before-every-upgrade) before the first automatic update, and check that restore works — that backup is the only way back.

### Option A — Diun (notify only)

```bash
# set DIUN_WEBHOOK_URL in .env or your shell first
docker compose -f docker-compose.yml -f docker-compose.updates.yml --profile diun up -d
```

Diun asks the registry once a day whether `ghcr.io/demianoshb/neodysk-rust:latest` (or your pinned tag) moved. It downloads nothing and restarts nothing, so it is safe to leave running.

- `diun.enable=true` on the neodysk service is the opt-in marker; with `DIUN_PROVIDERS_DOCKER_WATCHBYDEFAULT=false` other containers stay quiet.
- The notification is a plain JSON `POST` to `${DIUN_WEBHOOK_URL}`: a Discord/Slack/Gotify/ntfy webhook or your own endpoint. **Keep the URL out of the compose file** — put it in `.env` (which stays on the host) or your shell, and remember the URL itself is a credential. neodysk's own [notifications](Notifications) only send messages out, so they cannot receive Diun's; give Diun its own endpoint.
- The schedule is `DIUN_WATCH_SCHEDULE`, six fields with seconds first (`0 30 4 * * *` is 04:30 daily). Diun's state lives in `./diun`.
- neodysk already checks the registry itself once an hour and shows **"vX.Y.Z available"** in the sidebar and on the System page ([Updating the container](#updating-the-container)), so Diun adds a push notification, not the information.

### Option B — Watchtower (updates for you)

```bash
docker compose -f docker-compose.yml -f docker-compose.updates.yml --profile watchtower up -d
```

Watchtower pulls the newer image and recreates the container on a schedule.

- `com.centurylinklabs.watchtower.enable=true` plus `WATCHTOWER_LABEL_ENABLE=true` limits it to neodysk, so it never touches your other stacks.
- `WATCHTOWER_SCHEDULE` is six fields with seconds first (`0 0 4 * * *` is 04:00 daily). Put it in your quiet hours: the update **restarts the container**, which interrupts playback in progress, and the database starts under the new version's migrations.
- `WATCHTOWER_CLEANUP=true` removes the replaced image, and `WATCHTOWER_ROLLING_RESTART=true` updates one container at a time.
- Watchtower does **not** roll back a broken release. That is what the `/config` backup is for: restore it and pin the previous `vX.Y.Z` tag.

### Pin a release tag on a public instance

- **Recommended for production:** `NEODYSK_TAG=vX.Y.Z` in `.env`, and move the pin deliberately after reading the [release notes](Whats-New). `latest` follows every stable release, **major versions included**, so an automatic updater on `latest` can install one while you sleep. Pinning turns "updates itself to something" into "tells me, and I decide".
- `rust-dev` is never for production.
- With a pin, Diun still tells you when a newer release exists; Watchtower finds nothing to do until you move the pin and update once.

### Healthcheck-gated rollout

The image declares a `HEALTHCHECK` (`infinidysk healthcheck`, which reads `GET /healthz`), so Docker knows whether the new container actually came up: the database answers, the FUSE mount answers (when `/dev/fuse` is there, otherwise it does not count), and the import worker runs.

- The services that need neodysk can declare `depends_on` on it with `condition: service_healthy`, so they start only once the new container is healthy — that is the part of a rollout Docker will actually hold back.
- Docker marks a container **unhealthy** and keeps it running; neither sidecar rolls back. Watch `docker compose ps` and the container log after the first automatic update.
- Smoke test after every update: open the UI, check `/healthz` answers `200` with `"status": "healthy"`, and start one stream.

### What an automatic update never touches

Your settings, history and library files live in `./config` and in the library/STRM folders, not in the container, so they carry over. Symlink and STRM files already written stay valid; a change to the playback URL format is announced in the release notes.

The sidecars mount the Docker socket, which is root-equivalent access on the host. Run them only on a host you control, never publish them, and do not put the same labels on other containers unless you want them watched or updated too.

**Not automated: the pinning hint.** Recommendations does not warn about `latest` on a public instance: the process knows the version it was built from, not the tag it was started from, so it cannot tell the two apart. The advice stays a checklist item here, and a rule would need the tag handed in as an environment variable first ([#832](https://github.com/DemianosHB/neodysk/issues/832)).

## Off-site copy

Under **Settings → System → Backups → Off-site copy** (`maintenance.backup.remote`) you can pick one remote target. After every successful local backup, neodysk uploads the same file there and removes the oldest copies beyond **Copies to keep** (`maintenance.backup.keep`). Only files named like neodysk's own backups (`infinidysk-…-scheduled` or `…-manual`) are removed; other files in the bucket or folder stay.

- **`s3`**: any S3-compatible service (AWS S3, MinIO, Backblaze B2, …). Set `endpoint`, `bucket`, `access_key` and `secret_key`; `region` defaults to `us-east-1` and `prefix` is an optional folder in the bucket. Requests use path-style addresses and `SigV4` signatures.
- **`webdav`**: a WebDAV folder (a NAS share or a hosted service). Set `url` (the folder has to exist), and `username` and `password` when it needs them.

Uploads go through the normal outbound HTTP client, so they follow the proxy setting. **Test connection** uploads and removes a small probe file with the saved settings. Automation can run the same check with `POST /api/v1/backups/remote/test`; it answers `{"ok":true}` on success, or `{"ok":false,"error":"…"}` with a reason that names neither the remote address nor a credential. The test writes and removes only the probe file; it does not create, upload or rotate a backup ([API reference](API-Reference#admin-json-api-apiv1)).

- **Encrypt first.** A backup holds provider logins and API keys. Set a passphrase above, or the copy leaves this machine as a readable file; the recommendations page warns about that (`security.backup_remote.unencrypted`).
- **A failed upload never fails the backup.** The local backup stays. The panel shows the reason, `GET /api/v1/backups` returns it as `remote: { kind, last_ok_at, last_error }` (kept since startup), and a [`backup.remote.failed` notification](Notifications) is sent. Error messages name neither the address nor a credential.
- **SQLite only.** A PostgreSQL backup is a dump plus a repairs folder, which does not fit one uploaded file, so it is not uploaded yet. Point `maintenance.backup.dir` at a mounted NAS folder instead.
- To restore from an off-site copy, download the file, then use **Upload backup** in the same panel.

## Manual PostgreSQL backups

With PostgreSQL, copying `/config` does not copy the database. When the built-in PostgreSQL backup is off (`maintenance.backup.postgres = off`, for example because your own image has no `pg_dump`), back up both halves yourself, and keep them together:

```sh
# 1. The database (custom format; the same database neodysk connects to)
pg_dump --format=custom --file=neodysk.dump "postgres://<user>@<host>:5432/<database>"
# 2. The repair data that belongs to it
cp -a ./config/repairs ./neodysk.repairs
```

To restore, stop neodysk, load the dump into an empty database with `pg_restore --clean --if-exists --dbname="postgres://…" neodysk.dump`, put the matching `repairs/` folder back into `/config`, and start neodysk again. A dump restored without its `repairs/` folder is safe: the files whose repair bytes are missing go back to health checks. When repairs use a [repair bucket](Configuration), also keep the bucket objects the dump references and access to that bucket.

## Restoring

- From a **manual copy**: stop the container, replace `/config` with your backup, start again.
- From a **built-in backup**: use the restore action in Settings → System → Backups. For PostgreSQL this reloads the matching `pg_dump` + `repairs/` pair; the current state is kept as an undo copy first.

Coming from 1.x instead of updating? That is a migration, not an update — see [Upgrade from 1.x](Upgrade-from-1x).
