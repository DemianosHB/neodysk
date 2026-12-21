# Deploy examples

- `docker-compose.yml`: the home setup — FUSE mount, WebDAV and the API on one port.
- `docker-compose.webdav-only.yml`: the same stack without the FUSE mount, for hosts that
  cannot pass `/dev/fuse`, `SYS_ADMIN` and a shared mount propagation into a container
  (#833). Guide: [WebDAV-only operation](../docs/WebDAV-Only.md).
- `docker-compose.updates.yml`: an overlay on `docker-compose.yml` with Diun (tells you
  about a newer image) or Watchtower (updates it), one profile each (#832). Guide:
  [Updates and backups → Automatic updates](../docs/Updates-and-Backups.md#automatic-updates).
- `docker-compose.elfhosted.yml`, `unraid/`: ways to run neodysk on a managed platform and
  on Unraid.
- `fail2ban/`: a filter and a jail for the failed-sign-in line neodysk logs (#828).
- `crowdsec/`: an acquisition, a parser and a scenario for the same line.

All of them read `neodysk-auth-fail ip=<addr> user=<name> route=web|webdav`. See
[Security and responsible use](../docs/Security-and-Responsible-Use.md) for what it means and how
the built-in block list relates to the external tools.
