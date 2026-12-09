# Security and responsible use

neodysk is a general-purpose, self-hosted tool: it streams whatever NZB content the Usenet providers and indexers **you** configure expose, using **your own** accounts. This repository hosts no content itself and does not provide, link to, or endorse any copyrighted material.

You are solely responsible for the content you access with it — only use it with content you have the legal right to download and stream in your jurisdiction. The maintainers do not condone piracy and will not support users suspected of engaging in copyright infringement.

If you believe material in this repository infringes your rights, report it via [GitHub's DMCA takedown process](https://docs.github.com/en/site-policy/dmca-takedowns) or by opening an issue; it will be acted on promptly.

## Operational security notes

- Create the admin account **before** exposing port `3000` to an untrusted network — until an admin exists, anyone who reaches the page can create one.
- Admin logins are rate-limited and cookies are `Secure` per server config; put the instance behind HTTPS (reverse proxy) when exposing it.
- **Never** post provider passwords, API keys, cookies or signed URLs in issues, PRs, logs or the wiki. Support packs and read traces must be free of secrets — redact before attaching.
- The SOCKS5 proxy settings (`proxy.socks5`) may contain credentials; treat config backups as secrets.
- **NZB fetch allowlist** (`network.fetch_allowlist_enabled` with `network.fetch_allow_hosts`, **Settings → System → Network**, off by default): while it is on, `mode=addurl`, queue-from-URL and the NZB preview by URL only fetch from the listed hosts and from the hosts of enabled indexers, so a leaked SAB API key reaches fewer places. It only narrows the address rules above: link-local and cloud-metadata addresses stay blocked, and loopback or private hosts still need `network.fetch_allow_private`. Notification webhooks keep their own URLs and are not restricted by it. Each fetch decision logs one line with the host, whether it was allowed and why — never the full URL or its query string, which can carry an indexer API key.
- The per-indexer **`skip_tls_verification`** flag (`indexers.indexers[].skipTlsVerification` in the settings document, off by default) disables TLS certificate validation for that indexer's traffic, so its API key and NZB download URLs can be intercepted by a network man-in-the-middle. It is a documented [accepted risk](https://github.com/DemianosHB/neodysk/blob/rust/SECURITY.md#accepted-risks): only enable it for self-signed indexers on a trusted LAN. **Settings → Extras → Indexers** shows a warning when an indexer with an API key has the flag on.
- Report security vulnerabilities privately (see [SECURITY.md](https://github.com/DemianosHB/neodysk/blob/rust/SECURITY.md)) rather than in a public issue.