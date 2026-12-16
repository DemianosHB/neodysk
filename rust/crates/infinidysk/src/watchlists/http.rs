//! The one way a watchlist adapter talks to a service: bounded, no URL in any error.

use std::time::Duration;

use reqwest::{RequestBuilder, StatusCode, header};

use super::item::SourceError;

const MAX_BODY: u64 = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

/// A client for `host`, honouring the process-wide proxy setting.
pub(super) fn client(host: &str) -> Result<reqwest::Client, SourceError> {
    infinidysk_http::client(&infinidysk_http::Options {
        host,
        skip_tls_verification: false,
        proxy: None,
        guard: None,
    })
    .map_err(|_| SourceError::Failed("Could not set up the HTTP client".to_owned()))
}

/// The host of a base URL, for the proxy route.
pub(super) fn host_of(base: &str) -> String {
    reqwest::Url::parse(base)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

pub(super) struct Reply {
    pub status: StatusCode,
    pub body: Vec<u8>,
    pub retry_after: Option<u64>,
}

/// Sends the request. A transport failure says only that; the URL and the key never
/// reach the message.
pub(super) async fn send(request: RequestBuilder) -> Result<Reply, SourceError> {
    let response = request
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|_| SourceError::Failed("The service could not be reached".to_owned()))?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let body = infinidysk_http::read_bounded(response, MAX_BODY)
        .await
        .map_err(|_| SourceError::Failed("The service's answer could not be read".to_owned()))?;
    Ok(Reply {
        status,
        body,
        retry_after,
    })
}

/// Maps a status that is not a success to the error the loop acts on.
pub(super) fn refusal(reply: &Reply, what: &str) -> SourceError {
    match reply.status.as_u16() {
        401 | 403 => SourceError::NeedsReconnect,
        429 => SourceError::RateLimited(reply.retry_after.unwrap_or(60).clamp(1, 3600)),
        420 => SourceError::Failed(format!(
            "{what}: the account is over a limit of the service (HTTP 420)"
        )),
        code => SourceError::Failed(format!("{what}: the service answered HTTP {code}")),
    }
}
