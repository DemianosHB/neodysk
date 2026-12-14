# NNTP access

neodysk can let other Usenet clients (SABnzbd, NZBGet, players with their own Usenet engine) read articles through it, so they do not need your provider credentials. Each client signs in with its own **token**, which you can switch off or revoke without touching the others.

This page covers the tokens. The NNTP listener that accepts them follows in a later release; creating tokens now does not open any port.

## Tokens

Open **Settings → Extras → NNTP access**.

- **Add token** asks for a name and an optional connection limit, then shows the token **once**. Copy it into the client right away. Only a hash is stored, so a lost token cannot be shown again; create a new one instead.
- The **connection limit** is the most connections one token may hold at once. `0` means no limit of its own.
- The switch in the list turns a token off and on again.
- **Revoke** ends a token for good. It stops working at its next sign-in and cannot be brought back.
- **Delete** removes the row from the list.

A token looks like `ndnntp_` followed by 64 hexadecimal digits. Treat it like a password: anyone who has it can sign in until you revoke it.

## API

`GET/POST /api/v1/nntp/tokens`, `PUT/DELETE /api/v1/nntp/tokens/{id}` and `POST /api/v1/nntp/tokens/{id}/revoke`. The list never carries a token or its hash; only the answer that creates a token carries the raw value.
