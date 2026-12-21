# NNTP access

neodysk can act as a small Usenet server for other clients (SABnzbd, NZBGet, players with their own Usenet engine). They download through neodysk's providers and connection pool, so they never hold your provider credentials. Each client signs in with its own **token**, which you can switch off or revoke without touching the others.

The listener is **off by default**. Nothing opens a port until you turn it on.

## Turn it on

Open **Settings → Extras → NNTP access**.

1. Switch **NNTP listener** on and save. The ports change only after a restart.
2. Add a [token](#tokens) for the client.
3. Point the client at neodysk's address and the listener port (`1119` by default), with the token as the user name or the password.

| Setting | Default | What it does |
|---|---|---|
| Port | `1119` | Where clients connect. They can upgrade to TLS with `STARTTLS`. |
| Encrypted port | off (`0`) | A second port where every connection starts encrypted (NNTPS, usually `563`). |
| Allow sign-in without encryption | off | See [Encryption](#encryption). |
| Most connections | `20` | Connections open at once across all tokens. |
| Idle timeout | `120` s | A silent connection is closed after this long. |

All keys are listed under [`nntp_listener`](Settings-Reference#nntp_listener). With Docker, publish the ports (`1119`, and `563` if you use the encrypted port); the compose file has them commented.

## Tokens

- **Add token** asks for a name and an optional connection limit, then shows the token **once**. Copy it into the client right away. Only a hash is stored, so a lost token cannot be shown again; create a new one instead.
- The **connection limit** is the most connections one token may hold at once. `0` means no limit of its own. A client over its limit gets `502` at sign-in.
- The switch in the list turns a token off and on again.
- **Revoke** ends a token for good. Open sessions end within a few seconds (`400 Token revoked`), and it cannot sign in again.
- **Delete** removes the row from the list.

A token looks like `ndnntp_` followed by 64 hexadecimal digits. Treat it like a password: anyone who has it can sign in until you revoke it. Give each client its own token.

## Encryption

The listener uses the same certificate as the [HTTPS web interface](HTTPS-and-Certificates): a self-signed one neodysk generates, or your own from a CA. The client has to trust it, or you point `tls.cert_file` and `tls.key_file` at a CA-signed one.

By default a client has to encrypt before it signs in:

- **STARTTLS** on the main port: the client sends `STARTTLS`, upgrades, then `AUTHINFO`. Without it, `AUTHINFO` answers `483 Encryption required`.
- **The encrypted port**, if you set one: TLS from the first byte.

Turn on **Allow sign-in without encryption** only inside a network you trust. The token then crosses the network in clear text, and the recommendations page warns about it.

## Setting up a client

**SABnzbd**: Config → Servers → Add Server. Host is neodysk's address, port `1119` (or `563` with SSL on). Enable SSL and set the certificate verification to *Default* or *Disabled* for the self-signed certificate. Username `neodysk`, password the token. Connections: stay at or below the token's limit.

**NZBGet**: Settings → News-Servers. Host and port as above, encryption on, certificate verification off for a self-signed certificate. Username `neodysk`, password the token.

The token works in either the user name or the password field.

## What the listener serves

It is **reader-only** and fetches live from your providers:

- `ARTICLE`, `HEAD`, `BODY` and `STAT` **by message id** (`<id@host>`). The body comes back yEnc-encoded again, with a CRC. The headers are minimal: only `Message-ID`, `Subject`, `From` and `Newsgroups` are made up from the id.
- `GROUP`, `LISTGROUP`, `LIST ACTIVE`, `LIST NEWSGROUPS` and `LIST OVERVIEW.FMT` answer an **empty** server, so a client that selects a group first keeps working. Article **numbers** never match: `BODY 12` answers `423`, and `LAST`/`NEXT` answer `420`.
- `CAPABILITIES`, `MODE READER`, `STARTTLS`, `AUTHINFO USER/PASS`, `HELP` and `QUIT`.
- No `POST`, `IHAVE` or overview commands (`502`). Lines longer than 512 bytes end the connection.

Articles that no provider has answer `430`; a provider outage answers `403`.

Downloads through the listener use the same provider connections as everything else, so they count against your provider limits and `network.max_connections`. The listener's own **Most connections** budget is separate and counts the clients, not the provider connections. neodysk does not serve downstream clients from its disk cache.

## API

`GET/POST /api/v1/nntp/tokens`, `PUT/DELETE /api/v1/nntp/tokens/{id}` and `POST /api/v1/nntp/tokens/{id}/revoke`. The list never carries a token or its hash; only the answer that creates a token carries the raw value.
