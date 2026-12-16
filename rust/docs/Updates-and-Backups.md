# Updates and backups

Plain-language guide to keeping neodysk current and safe.

## Back up before every upgrade

Everything neodysk stores lives in the **config directory** (`/config` in the container, `./config` in the quick-start compose file): the database, settings, download history, backups, logs and the `repairs/` folder. **Back up the whole directory before every upgrade.** Moving to a new machine means copying this directory — nothing else.

You can also let neodysk back itself up: scheduled backups are configured under Settings → System → Maintenance and cover the database (SQLite file copy or `pg_dump` for PostgreSQL, each paired with the `repairs/` folder). Restores run from the UI and verify the backup before touching the current data. See [Configuration](Configuration) → Database.

## Encrypted backups

Set a passphrase under **Settings → System → Maintenance → Backups → Storage** (`maintenance.backup.passphrase`, a secret) and every new SQLite backup is written as an `age` file: the file name gains `.age`, the plain copy is deleted once the encrypted one is verified, and the list shows it like any other backup. The passphrase is never stored inside a backup.

- Restoring an encrypted backup asks for the passphrase, unless the same passphrase is still saved, and the check happens before anything in the config folder is touched: a wrong passphrase fails with "The backup passphrase does not open this backup" and leaves the current database alone.
- Verification of an encrypted backup decrypts it to a private scratch file, checks it, and deletes the scratch file again.
- Downloading a backup gives you the `age` file itself, which you can open with `age --decrypt` and the passphrase.
- **Keep the passphrase somewhere else.** Without it an encrypted backup cannot be restored, and neodysk cannot recover it.
- PostgreSQL dumps are not encrypted yet. With a passphrase set, the PostgreSQL backup job refuses with that reason rather than writing a dump that holds provider logins and API keys in readable form.
- The off-site copy of the backup is not part of this yet: point `maintenance.backup.dir` at a mounted NAS folder as before.

## What a backup contains

A backup holds your settings as neodysk stores them, so **treat every backup and every copy of `/config` as a secret**. It contains your Usenet provider logins, the Arr and Prowlarr API keys, the SAB and admin API keys, the single sign-on client secret, notification webhook secrets, the Trakt client secret and the Trakt and Plex logins of [watchlists](Watchlists), the MDBList API key and the two-factor (TOTP) secrets of local accounts, all in a form that can be read back. Passkeys are stored as public keys only, which cannot sign in. These values have to be usable by neodysk, so they cannot be hashed. The two WebDAV passwords are the exception: they are stored as a keyed hash (HMAC-SHA-256), so a backup does not reveal them. Keep backups on storage only you can read, and do not post them in issues. A [support pack](Troubleshooting) never contains these values.

## Updating the container

1. Back up `/config` (copy it, or use a built-in backup).
2. Pull the new image, e.g. `docker pull ghcr.io/demianoshb/neodysk-rust:latest` — or change the tag in your compose file to a specific version (`v2.x.y`, or a pre-release `v2.x.y-beta.N`).
3. Recreate the container with the **same** config volume and settings:
   `docker compose up -d` after editing the file, or your usual compose workflow.
4. Open the UI and check the System page: it shows the running version, and the release notes of what changed.

**How you learn about a new release:** a published image checks this fork's image registry (`ghcr.io/demianoshb/neodysk-rust`) once an hour. When a newer `v2.x.y` release exists, the version box in the sidebar gets a highlighted border and an arrow icon, and the System page shows a "v2.x.y available" link to that release's notes on GitHub. A stable version is only offered stable releases; a pre-release is offered pre-releases too. `rust-dev` builds and images you built yourself do not check.

Your library, history and settings carry over automatically — the config directory is the source of truth.

## Choosing a version

- `latest` — the newest published `v2*` tag. Every release moves it, **pre-releases included**, so it can point at a beta for a while.
- `v2.x.y` — recommended when you want stable releases only: pin the version and move it yourself after reading the release notes.
- Any older `v2.x.y` also works to roll back (see below).
- `v2.x.y-beta.N` — pre-releases with newer features; expect rough edges.
- `rust-dev` — development builds straight from the `rust` branch; for testing only.

**Going back to an older version:** versions before this change read a stored WebDAV password hash as the password text, so WebDAV logins fail until you enter the passwords again in Settings → Platform → WebDAV. Nothing else is affected.

See [What's new](Whats-New) for the plain-language highlights of each release.

## Manual PostgreSQL backups

With PostgreSQL, copying `/config` does not copy the database. When the built-in PostgreSQL backup is off (`maintenance.backup.postgres = off`, for example because your own image has no `pg_dump`), back up both halves yourself, and keep them together:

```sh
# 1. The database (custom format; the same database neodysk connects to)
pg_dump --format=custom --file=neodysk.dump "postgres://<user>@<host>:5432/<database>"
# 2. The repair data that belongs to it
cp -a ./config/repairs ./neodysk.repairs
```

To restore, stop neodysk, load the dump into an empty database with `pg_restore --clean --if-exists --dbname="postgres://…" neodysk.dump`, put the matching `repairs/` folder back into `/config`, and start neodysk again. A dump restored without its `repairs/` folder is safe: the files whose repair bytes are missing go back to health checks.

## Restoring

- From a **manual copy**: stop the container, replace `/config` with your backup, start again.
- From a **built-in backup**: use the restore action in Settings → System → Maintenance. For PostgreSQL this reloads the matching `pg_dump` + `repairs/` pair; the current state is kept as an undo copy first.

Coming from 1.x instead of updating? That is a migration, not an update — see [Upgrade from 1.x](Upgrade-from-1x).
