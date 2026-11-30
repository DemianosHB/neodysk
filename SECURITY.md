# Security Policy

## Supported versions

| Line | Branch | Support |
| --- | --- | --- |
| NeoDysk 2.x (Rust) | `rust` | Beta; receives security fixes |
| InfiniDysk 1.x (.NET) | `v1` | Receives security fixes |

Security fixes ship as patch releases and are noted in the changelog; where a
vulnerability is reportable, we publish a GitHub Security Advisory for this
repository.

## Reporting a vulnerability

Please report security vulnerabilities **privately** — do not open a public
issue, pull request or discussion for an undisclosed vulnerability.

Preferred channel: GitHub private vulnerability reporting on this repository —
**Security** tab → **Advisories** → **Report a vulnerability**. This creates a
private advisory that only you and the maintainers can see.

Please include:

- the affected version, commit or Docker image tag,
- a description of the issue and its security impact,
- reproduction steps or a proof of concept,
- whether credentials, API keys or other secrets are involved (please redact
  them in the report itself).

You can expect an acknowledgement within 7 days. We will keep you updated on
the analysis and fix, and coordinate the disclosure date with you. Reporters
are credited in the advisory unless they prefer to remain anonymous.

## Scope

Reports about copyright-infringing content, or about using the software with
illegally obtained content, are out of scope — see the legal and
responsible-use notice in the README. Denial-of-service issues are only
treated as security issues when they are remotely triggerable without
authentication; this is a self-hosted, single-admin application.

## Accepted risks

These are known, deliberate trade-offs on the 2.x (`rust`) line. They are off
by default and documented here so they can be audited:

- **Per-indexer `skip_tls_verification`** (2.x settings document
  `indexers.indexers[].skipTlsVerification`, exposed at `/api/v1/settings`; ported from
  1.x `IndexerConfig.SkipTlsVerification` at `indexers.instances[]`; default off). When
  enabled for an indexer, the HTTP client for that indexer is built with
  `danger_accept_invalid_certs(true)` (`rust/crates/indexer/src/http.rs`), so its HTTPS
  traffic skips certificate validation: any man-in-the-middle on the path can read and
  modify the traffic, intercept the indexer API key (sent as the `apikey` query
  parameter) and the NZB download URLs, and impersonate the indexer. Legitimate use:
  indexers with self-signed certificates on a trusted LAN. Keep it off for any indexer
  reachable over an untrusted network — fix the certificate instead. A SOCKS5 proxy
  (`proxy.socks5`) does not restore verification here, because with the flag on TLS is
  still unverified end-to-end through the tunnel. When the flag is combined with a
  configured API key, the admin UI shows a warning in the indexer settings
  (**Settings → Indexers**) and the server logs a warning on every request to that
  indexer.
