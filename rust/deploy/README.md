# Deploy examples

- `docker-compose.yml`, `docker-compose.elfhosted.yml`, `unraid/`: ways to run neodysk.
- `fail2ban/`: a filter and a jail for the failed-sign-in line neodysk logs (#828).
- `crowdsec/`: an acquisition, a parser and a scenario for the same line.

All of them read `neodysk-auth-fail ip=<addr> user=<name> route=web|webdav`. See
[Security and responsible use](../docs/Security-and-Responsible-Use.md) for what it means and how
the built-in block list relates to the external tools.
