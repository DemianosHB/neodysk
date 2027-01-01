//! The one place that builds outbound HTTP clients (#630).
//!
//! * [`client`] returns a cached [`reqwest::Client`]. The cache key holds everything that
//!   changes how a client behaves: TLS verification, the explicit proxy URL and the route the
//!   process-wide SOCKS5 proxy picks for the destination host. Saving a new proxy setting
//!   therefore changes the key, and the next request gets a fresh client without a restart.
//! * [`read_bounded`] reads a response body with a hard size limit.
//!
//! * [`get_policed`] downloads a URL we were handed (an indexer's NZB link) under the
//!   network safety rules of [`policy`]: checked on every redirect hop and at DNS resolution.
//!
//! Errors never carry the request URL: it can hold an API key in its query string.

mod accounts;
mod body;
mod clients;
mod policed;
pub mod policy;

pub use accounts::{Account, is_account_link, nzb_request, set_accounts};
pub use body::{read_bounded, read_complete};
pub use clients::{Options, client};
pub use policed::{OnRefusal, PolicedGet, get_policed};

/// A failure that is safe to log and to show to a user.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The explicit proxy URL is not an absolute http(s) URL.
    #[error("The proxy URL is not a valid http(s) URL.")]
    InvalidProxyUrl,
    /// The TLS or proxy setup was rejected while building the client.
    #[error("Failed to build the HTTP client.")]
    ClientBuild,
    /// The body is larger than the allowed limit.
    #[error("Remote response exceeded the configured {max_bytes}-byte limit.")]
    TooLarge {
        /// The configured limit.
        max_bytes: u64,
        /// The `Content-Length` the server announced, when it did.
        declared_bytes: Option<u64>,
    },
    /// The connection failed while the body was read. Generic on purpose.
    #[error("The HTTP request failed.")]
    Transport,
    /// The network safety policy refused the destination. The reason names no URL.
    #[error("{0}")]
    Refused(String),
    /// The caller cancelled the request.
    #[error("The HTTP request was cancelled.")]
    Cancelled,
    /// The whole request, redirects included, took longer than allowed.
    #[error("The HTTP request timed out.")]
    Timeout,
    /// More redirects than allowed, or a redirect without a usable location.
    #[error("The server redirected to an invalid location or too many times.")]
    Redirect,
}
