//! HTTP transport for indexer-family clients (Newznab, Prowlarr). Clients come from
//! `infinidysk-http` (#630): strict direct connections by default (`no_proxy` also disables
//! environment proxies), tunneled through the process-wide SOCKS5 proxy as `socks5h://`
//! (remote DNS) when configured and the destination host is not bypassed/local.

use std::future::Future;
use std::time::Duration;

use reqwest::header::USER_AGENT;
use reqwest::{Client, Response};
use tokio_util::sync::CancellationToken;

use crate::Error;

/// A shared HTTP client for requests to `host`, honoring the process-wide proxy. Clients
/// come from the cache in `infinidysk-http`, so searches and NZB downloads reuse
/// connections; a changed proxy setting selects a new client on the next call.
pub fn build_client(skip_tls_verification: bool, host: &str) -> Result<Client, Error> {
    build_client_with_proxy(skip_tls_verification, host, None)
}

/// Like [`build_client`], but routes through the explicit HTTP(S) proxy URL when given
/// (v1 `ProxyHttpClientPool` per-indexer/global `proxyUrl`); otherwise the process-wide
/// proxy policy applies.
pub fn build_client_with_proxy(
    skip_tls_verification: bool,
    host: &str,
    proxy: Option<&str>,
) -> Result<Client, Error> {
    Ok(infinidysk_http::client(&infinidysk_http::Options {
        host,
        skip_tls_verification,
        proxy,
        guard: None,
    })?)
}

/// GET with the given User-Agent. `max_attempts` = 2 retries exactly once on the first
/// transport-level failure (v1 `NewznabClient.GetAsync`); 1 means no retry (Prowlarr).
pub async fn get(
    http: &Client,
    url: &str,
    user_agent: &str,
    ct: &CancellationToken,
    max_attempts: u8,
) -> Result<Response, Error> {
    let mut attempt = 0u8;
    loop {
        let result = http.get(url).header(USER_AGENT, user_agent).send().await;
        match result {
            Ok(resp) => return Ok(resp),
            Err(e) => {
                if ct.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if attempt + 1 < max_attempts && e.status().is_none() {
                    attempt += 1;
                    continue;
                }
                return Err(match e.status() {
                    Some(s) => Error::Status(s),
                    None => Error::Transport,
                });
            }
        }
    }
}

/// Sanitized Content-Type media type for error messages. A malicious server could
/// reflect the API key into a header value, so anything outside a small token
/// allowlist is reported as `unknown`.
pub fn safe_media_type(headers: &reqwest::header::HeaderMap) -> String {
    let Some(raw) = headers.get(reqwest::header::CONTENT_TYPE) else {
        return "none".to_owned();
    };
    let Ok(raw) = raw.to_str() else {
        return "unknown".to_owned();
    };
    let media = raw.split(';').next().unwrap_or("").trim();
    if media.is_empty() {
        return "none".to_owned();
    }
    if media.len() <= 100
        && media
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+' | b'/'))
    {
        media.to_owned()
    } else {
        "unknown".to_owned()
    }
}

/// Bounded body read; see [`infinidysk_http::read_bounded`].
pub async fn read_bounded(resp: Response, max: u64) -> Result<Vec<u8>, Error> {
    Ok(infinidysk_http::read_bounded(resp, max).await?)
}

/// The v1 `WithTimeoutAsync`: caller cancellation wins over the timeout budget.
pub async fn with_timeout<T, F: Future<Output = Result<T, Error>>>(
    timeout: Duration,
    ct: &CancellationToken,
    work: F,
) -> Result<T, Error> {
    if ct.is_cancelled() {
        return Err(Error::Cancelled);
    }
    tokio::select! {
        biased;
        () = ct.cancelled() => Err(Error::Cancelled),
        () = tokio::time::sleep(timeout) => Err(Error::Timeout(timeout.as_secs())),
        r = work => r,
    }
}
