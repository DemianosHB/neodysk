# HTTPS and certificates

neodysk can serve its web interface, API and WebDAV over HTTPS itself, without a reverse proxy. The same certificate is presented by the NNTP listener (see [NNTP access](NNTP-Access)), so there is one certificate to trust and one to renew.

HTTPS is **off by default**. Plain HTTP on port `3000` keeps working either way.

## Switch it on

1. Open **Settings → System → HTTPS and certificates**.
2. Switch on **HTTPS web interface**, check the **HTTPS port** (default `3443`) and save.
3. Restart neodysk (the page offers it). HTTPS now answers on `https://<neodysk-host>:3443`.

If the port is in use, neodysk logs a warning and keeps serving HTTP, so you can still open the page and change the port.

Login cookies get the `Secure` flag on every HTTPS connection, so signing in works without any proxy setting.

## The certificate neodysk makes for you

With no certificate files set, neodysk generates a **self-signed** certificate the first time it needs one and keeps it in `tls/` inside the config folder (`self-signed.pem`, `self-signed.key`; the key is readable by its owner only). It is valid for 825 days and made again when it has fewer than 30 days left or when the names it must cover change.

It covers `localhost`, `127.0.0.1`, `::1`, the host of **Settings → System → Network → Public URL**, and any **extra certificate names** you add. Add the host name or address you open neodysk by, so clients do not report a name mismatch.

A browser or client warns about a self-signed certificate until you trust it. The page shows the SHA-256 fingerprint to compare and a **Download certificate** button (the certificate only, never the key); import it into the browser, the system, or the client's trust store.

## Use your own certificate

Set **Certificate file** and **Key file** to PEM files, for example the `fullchain.pem` and `privkey.pem` of Let's Encrypt, or a certificate from your own CA. Both files must be readable by the user neodysk runs as (`PUID`).

- The chain starts with the server certificate, as in `fullchain.pem`.
- The key must belong to the certificate. If it does not, or a file is missing, the page shows why and the generated certificate keeps serving, so a typo never locks you out.
- The files are read again when they change (checked every 10 seconds while clients connect), so a renewal by certbot or Caddy needs no restart.
- Set both files or neither. Extra names are ignored with your own certificate.

## Settings

See [Settings reference](Settings-Reference#tls) for the keys and the `INFINIDYSK__TLS__…` variables, and [Remote access](Remote-Access) for putting neodysk on the internet.

## Security headers

Responses on the HTTPS port carry `Strict-Transport-Security` (a year, with subdomains; `preload` in `strict` mode), next to the other [security headers](Security-and-Responsible-Use#http-security-headers) every response gets. The plain HTTP port never sends it. A self-signed certificate is fine for this, but a browser that has seen HSTS for your host refuses to let you click through a certificate warning, so use a certificate your devices trust before you rely on it.

## API

`GET /api/v1/tls` answers `{ source, names, fingerprint_sha256, not_after_ms, error }` and `GET /api/v1/tls/certificate` the certificate as PEM.
