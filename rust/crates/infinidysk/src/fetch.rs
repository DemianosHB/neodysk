//! Fetches NZBs for `mode=addurl`: http(s) only, bounded in time, redirects and size.
//! Link-local and cloud-metadata addresses are never fetched from; loopback, private and
//! other non-public addresses only when the operator opted in (`network.fetch_allow_private`),
//! since indexer proxies may live on the LAN. With `network.fetch_allowlist_enabled` on,
//! only hosts on the effective allowlist are fetched at all. Names are resolved through
//! [`Guard`], which checks every answer before the connection uses it, so a rebinding
//! answer cannot slip past the check. When the process-wide SOCKS5 proxy (`proxy.socks5`)
//! claims the destination host, the fetch tunnels through it as `socks5h://` (remote DNS)
//! instead; bypassed and local hosts stay strict direct.

use std::time::Duration;

use infinidysk_queue::nzb::MAX_NZB;
use infinidysk_queue::{SubmissionName, names::has_password_marker};
use reqwest::header::{CONTENT_DISPOSITION, HeaderMap, HeaderValue, LOCATION};
use reqwest::{Client, Url, redirect};
use tracing::{info, warn};

use crate::config::Settings;
pub(crate) use infinidysk_http::policy::{
    Guard, PRIVATE_REFUSED, Policy, REFUSED, allowed, hop_policy,
};

/// Covers DNS, every redirect and the whole body.
const TOTAL: Duration = Duration::from_mins(1);
const MAX_REDIRECTS: usize = 10;
/// Many indexers only hand NZBs to clients that look like SABnzbd.
pub(crate) const DEFAULT_USER_AGENT: &str = "SABnzbd/5.2.0";
/// The job name newznab indexers send.
const DNZB_NAME: &str = "x-dnzb-name";

/// The header for the saved `search.user_agent`. A blank value, or one that no header can
/// carry, sends the default instead of failing every download.
pub(crate) fn user_agent(saved: &str) -> HeaderValue {
    Some(saved.trim())
        .filter(|saved| !saved.is_empty())
        .and_then(|saved| HeaderValue::from_str(saved).ok())
        .unwrap_or_else(|| HeaderValue::from_static(DEFAULT_USER_AGENT))
}

/// The policy `settings` describe for NZB fetches. Webhooks keep their own policy: the NZB
/// allowlist never restricts them.
pub(crate) fn policy_from_settings(settings: &Settings) -> Policy {
    Policy {
        allow_private: settings.network.fetch_allow_private,
        allowlist_enabled: settings.network.fetch_allowlist_enabled,
        allow_hosts: settings.effective_fetch_allow_hosts(),
    }
}

/// What a search-result download needs beyond the URL.
pub(crate) struct IndexerNzb<'a> {
    pub url: &'a str,
    pub user_agent: &'a str,
    pub skip_tls_verification: bool,
    pub proxy: Option<&'a str>,
    pub policy: &'a Policy,
    /// The host of the indexer the link came from.
    pub indexer_host: Option<&'a str>,
    pub timeout: Duration,
    pub warn_oversized: bool,
}

/// Downloads an NZB from an indexer's result link under the same network safety rules as
/// `mode=addurl` (#623): the policy is checked on every redirect hop and at DNS resolution.
/// The indexer's own host may be private. A non-success status or an oversized body gives
/// `Ok(None)`; a refusal is a failure, logged by host only.
pub(crate) async fn get_indexer_nzb(
    req: &IndexerNzb<'_>,
    on_refusal: Option<infinidysk_http::OnRefusal<'_>>,
    ct: &tokio_util::sync::CancellationToken,
) -> Result<Option<Vec<u8>>, crate::nzb_fetch::FetchError> {
    use crate::nzb_fetch::MAX_RESPONSE_BYTES;
    let result = infinidysk_http::get_policed(
        &infinidysk_http::PolicedGet {
            url: req.url,
            user_agent: req.user_agent,
            skip_tls_verification: req.skip_tls_verification,
            proxy: req.proxy,
            policy: req.policy,
            trusted_host: req.indexer_host,
            max_bytes: MAX_RESPONSE_BYTES,
            timeout: req.timeout,
            on_refusal,
        },
        ct,
    )
    .await;
    match result {
        Ok(bytes) => Ok(bytes),
        Err(infinidysk_http::Error::TooLarge { max_bytes, .. }) => {
            if req.warn_oversized {
                warn!(limit = max_bytes, "NZB response rejected: too large");
            }
            Ok(None)
        }
        Err(e) => Err(failure_of(&e)),
    }
}

/// What the log names for a failed indexer fetch (#914). A refusal by the network policy,
/// a timeout and a broken connection lead to different actions, so they stay apart.
fn failure_of(error: &infinidysk_http::Error) -> crate::nzb_fetch::FetchError {
    use crate::nzb_fetch::FetchError;
    use infinidysk_forkapi::NzbMiss;
    match error {
        infinidysk_http::Error::Cancelled => FetchError::Cancelled,
        infinidysk_http::Error::Refused(_) => FetchError::Failed(NzbMiss::Refused),
        infinidysk_http::Error::Timeout => FetchError::Failed(NzbMiss::TimedOut),
        infinidysk_http::Error::Redirect => FetchError::Failed(NzbMiss::Redirect),
        _ => FetchError::Failed(NzbMiss::Transport),
    }
}

pub struct Fetched {
    /// Job names the response suggests, best first; see [`names`].
    pub names: Vec<String>,
    /// A response header can repeat part of any URL in the redirect chain.
    pub name_source: SubmissionName,
    pub body: Vec<u8>,
}

/// Downloads NZBs for `mode=addurl`. The HTTP clients come from `infinidysk-http`, which
/// caches them per route: strict (refuses non-public addresses; the default), relaxed
/// (allows loopback and private; still refuses link-local and metadata) and, for hosts the
/// process-wide SOCKS5 proxy claims, tunneled as `socks5h://` (remote DNS) without the
/// local [`Guard`] resolver, which must not refuse the proxy host itself.
pub struct Fetcher;

impl Fetcher {
    /// Builds the strict client now, so a broken TLS setup fails at boot.
    pub fn new() -> Result<Self, infinidysk_http::Error> {
        http_client("", false)?;
        Ok(Self)
    }

    /// Downloads `url`. The error is a reason fit for history: it never contains the URL,
    /// which may carry an indexer API key. `trusted_host` is the host of the configured
    /// indexer the link belongs to, under [`hop_policy`]; it comes from the settings, never
    /// from a request. `mode=addurl` passes `None`. `agent` is sent on every redirect hop.
    pub async fn fetch(
        &self,
        url: &str,
        agent: &HeaderValue,
        policy: &Policy,
        trusted_host: Option<&str>,
    ) -> Result<Fetched, String> {
        let source = url_name_source(url);
        let url = Url::parse(url).map_err(|_| "The URL is not valid.".to_owned())?;
        tokio::time::timeout(TOTAL, self.follow(agent, policy, trusted_host, url, source))
            .await
            .unwrap_or_else(|_| Err("Fetching the NZB timed out after 60 seconds.".to_owned()))
    }

    async fn follow(
        &self,
        agent: &HeaderValue,
        policy: &Policy,
        trusted_host: Option<&str>,
        mut url: Url,
        mut name_source: SubmissionName,
    ) -> Result<Fetched, String> {
        for _ in 0..=MAX_REDIRECTS {
            let host = url.host_str().unwrap_or_default();
            let policy = hop_policy(policy, trusted_host, host);
            if let Err(reason) = allowed(&url, &policy) {
                audit(&url, false, &reason);
                return Err(reason);
            }
            audit(&url, true, "allowed");
            let http = http_client(host, policy.allow_private).map_err(|e| e.to_string())?;
            let mut response = infinidysk_http::nzb_request(&http, &url)
                .header(reqwest::header::USER_AGENT, agent)
                .send()
                .await
                .map_err(|e| refusal_reason(&e).unwrap_or_else(|| reason(&e)))?;
            let status = response.status();
            if status.is_redirection() && !infinidysk_http::is_account_link(&url) {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|l| l.to_str().ok())
                    .ok_or_else(|| format!("The indexer answered {status} without a location."))?;
                if name_source == SubmissionName::Original {
                    name_source = url_name_source(location);
                }
                url = url
                    .join(location)
                    .map_err(|_| "The indexer redirected to an invalid URL.".to_owned())?;
                continue;
            }
            if !status.is_success() {
                return Err(format!("The indexer answered {status}."));
            }
            let names = names(response.headers(), &url, &url);
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| reason(&e))? {
                if (body.len() + chunk.len()) as u64 > MAX_NZB {
                    return Err("The NZB is larger than 256 MB.".to_owned());
                }
                body.extend_from_slice(&chunk);
            }
            return Ok(Fetched {
                names,
                name_source,
                body,
            });
        }
        Err(format!(
            "The indexer redirected more than {MAX_REDIRECTS} times."
        ))
    }
}

/// One audit line per fetch decision: the host and why, never the URL, whose query string
/// may carry the indexer API key.
fn audit(url: &Url, allowed: bool, reason: &str) {
    let host = url.host_str().unwrap_or_default();
    if allowed {
        info!(host, allowed, reason, "nzb fetch");
    } else {
        warn!(host, allowed, reason, "nzb fetch");
    }
}

/// The client for one hop, from the shared cache: through the process-wide SOCKS5 proxy when
/// it claims `host`, otherwise strict direct under the address rules. No redirects: the
/// caller checks every hop.
fn http_client(host: &str, allow_private: bool) -> Result<Client, infinidysk_http::Error> {
    infinidysk_http::client(&infinidysk_http::Options {
        host,
        skip_tls_verification: false,
        proxy: None,
        guard: Some(allow_private),
    })
}

/// A POST client for outbound webhooks under the same address rules as NZB fetches:
/// no redirects, no proxy environment, and every resolved address passes [`Guard`]. The
/// NZB-fetch allowlist does not apply: webhook hosts are separate destinations.
pub(crate) fn webhook_client(policy: &Policy) -> Result<Client, reqwest::Error> {
    // Webhooks never use the outbound proxy (`no_proxy`) and carry their own user agent, so
    // they keep a dedicated client instead of the shared cache.
    #[allow(clippy::disallowed_methods)]
    let builder = Client::builder();
    builder
        // The S3 client turns on reqwest's HTTP/2; this one stays on HTTP/1.1.
        .http1_only()
        .user_agent(concat!("neodysk/", env!("CARGO_PKG_VERSION")))
        .redirect(redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Guard {
            allow_private: policy.allow_private,
        })
        .build()
}

/// A refusal from [`Guard`] carried inside a reqwest error, as a bare reason.
fn refusal_reason(error: &reqwest::Error) -> Option<String> {
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let msg = cause.to_string();
        if msg == REFUSED || msg == PRIVATE_REFUSED {
            return Some(msg);
        }
        source = cause.source();
    }
    None
}

/// The error and its causes, without the URL.
fn reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "Fetching the NZB timed out.".to_owned();
    }
    let mut out = "Could not fetch the NZB".to_owned();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out.push('.');
    out
}

/// Checks the raw URL, because parsing a request or resolving a redirect can remove a
/// marked segment followed by `..`. Drops ASCII tabs and newlines as the URL parser does.
fn url_name_source(raw: &str) -> SubmissionName {
    let path = raw.split(['?', '#']).next().unwrap_or(raw);
    let path = path.replace(['\t', '\r', '\n'], "");
    if has_password_marker(&percent_encoding::percent_decode_str(&path).decode_utf8_lossy()) {
        SubmissionName::Unverified
    } else {
        SubmissionName::Original
    }
}

/// Job names the response suggests, best first: `X-DNZB-Name`, the `Content-Disposition`
/// file name, then an NZB file name in the last path segment of the URL asked for and
/// of the URL redirected to. Names stay raw: the caller runs each through
/// `sab::nzb_file_name`, which drops a `.gz` or `.bz2` suffix once, as for uploads, and
/// takes the first valid one.
///
/// Two departures from SABnzbd, both on purpose: a last path segment that does not name
/// an NZB file is never used (an opaque `/api` or an id would give many jobs one name),
/// and nothing comes from the query string, which can carry an indexer API key.
fn names(headers: &HeaderMap, asked: &Url, served: &Url) -> Vec<String> {
    let header = |name: &str| headers.get(name).map(header_text);
    let dnzb = header(DNZB_NAME);
    let disposition = header(CONTENT_DISPOSITION.as_str()).and_then(|v| disposition_name(&v));
    [dnzb, disposition, path_name(asked), path_name(served)]
        .into_iter()
        .flatten()
        .filter(|name| !name.trim().is_empty())
        .collect()
}

/// A header value as UTF-8, else as Latin-1. Some indexers send Latin-1 names, and
/// SABnzbd's Python HTTP client reads every header byte as Latin-1, so it keeps them.
fn header_text(value: &HeaderValue) -> String {
    let bytes = value.as_bytes();
    std::str::from_utf8(bytes).map_or_else(
        |_| bytes.iter().copied().map(char::from).collect(),
        str::to_owned,
    )
}

/// `s` without `suffix`, compared ignoring ASCII case.
fn strip_suffix<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let cut = s.len().checked_sub(suffix.len())?;
    if s.get(cut..)?.eq_ignore_ascii_case(suffix) {
        s.get(..cut)
    } else {
        None
    }
}

/// `filename*=UTF-8''…` or `filename="…"`.
fn disposition_name(value: &str) -> Option<String> {
    let mut plain = None;
    for part in value.split(';').map(str::trim) {
        let Some((key, v)) = part.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let encoded = v.trim().split_once("''").map_or(v, |(_, e)| e);
                let decoded = percent_encoding::percent_decode_str(encoded)
                    .decode_utf8()
                    .ok()?;
                return Some(decoded.into_owned()).filter(|n| !n.is_empty());
            }
            "filename" => plain = Some(v.trim().trim_matches('"').to_owned()),
            _ => {}
        }
    }
    plain.filter(|n| !n.is_empty())
}

/// The last path segment when it names an NZB file (`.nzb`, `.nzb.gz` or `.nzb.bz2`);
/// other segments are often ids.
fn path_name(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    let last = percent_encoding::percent_decode_str(last)
        .decode_utf8()
        .ok()?;
    let plain = strip_suffix(&last, ".gz")
        .or_else(|| strip_suffix(&last, ".bz2"))
        .unwrap_or(&last);
    let is_nzb = strip_suffix(plain, ".nzb").is_some_and(|stem| !stem.is_empty());
    is_nzb.then(|| last.into_owned())
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    #[test]
    fn a_password_marker_in_a_url_path_hides_the_suggested_names() {
        for url in [
            "http://h/job.nzb?password=placeholder",
            "http://h/dir/job.nzb",
        ] {
            assert_eq!(url_name_source(url), SubmissionName::Original, "{url}");
        }
        for url in [
            "http://h/download%20Password%3Dplaceholder/../job.nzb",
            "%7B%7Bplaceholder/../next",
            "http://h/a{\t{b/job.nzb",
        ] {
            assert_eq!(url_name_source(url), SubmissionName::Unverified, "{url}");
        }
    }

    #[test]
    fn a_failed_indexer_fetch_names_what_went_wrong() {
        use crate::nzb_fetch::FetchError;
        use infinidysk_forkapi::NzbMiss;
        let miss = |e: infinidysk_http::Error| match failure_of(&e) {
            FetchError::Failed(miss) => Some(miss),
            FetchError::Cancelled => None,
        };
        assert_eq!(
            miss(infinidysk_http::Error::Timeout),
            Some(NzbMiss::TimedOut)
        );
        assert_eq!(
            miss(infinidysk_http::Error::Refused("private".to_owned())),
            Some(NzbMiss::Refused)
        );
        assert_eq!(
            miss(infinidysk_http::Error::Redirect),
            Some(NzbMiss::Redirect)
        );
        assert_eq!(
            miss(infinidysk_http::Error::Transport),
            Some(NzbMiss::Transport)
        );
        assert_eq!(miss(infinidysk_http::Error::Cancelled), None);
    }

    #[test]
    fn names_come_from_the_header_or_an_nzb_path() {
        assert_eq!(
            disposition_name(r#"attachment; filename="a b.nzb""#).as_deref(),
            Some("a b.nzb")
        );
        assert_eq!(
            disposition_name("attachment; filename=x; filename*=UTF-8''a%20b.nzb").as_deref(),
            Some("a b.nzb")
        );
        let url = |s: &str| Url::parse(s).expect("valid url literal");
        assert_eq!(
            path_name(&url("http://h/get/a%20b.nzb?apikey=k")).as_deref(),
            Some("a b.nzb")
        );
        assert_eq!(path_name(&url("http://h/api?t=get&id=abc")), None);
        assert_eq!(
            path_name(&url("http://h/a.NZB.GZ")).as_deref(),
            Some("a.NZB.GZ")
        );
        assert_eq!(path_name(&url("http://h/.nzb")), None);
        assert_eq!(path_name(&url("http://h/a.gz")), None);
    }

    #[test]
    fn names_are_ranked_and_left_raw() {
        let url = |s: &str| Url::parse(s).expect("valid url literal");
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_DISPOSITION,
            r#"attachment; filename="b.nzb.gz""#.parse().expect("valid header"),
        );
        headers.insert(DNZB_NAME, " a ".parse().expect("valid header"));
        assert_eq!(
            names(&headers, &url("http://h/c.nzb.bz2"), &url("http://h/d.nzb")),
            [" a ", "b.nzb.gz", "c.nzb.bz2", "d.nzb"]
        );
        assert_eq!(
            names(
                &HeaderMap::new(),
                &url("http://h/api?n=x.nzb"),
                &url("http://h/1")
            ),
            Vec::<String>::new()
        );
        headers.insert(DNZB_NAME, " ".parse().expect("valid header"));
        assert_eq!(
            names(&headers, &url("http://h/1"), &url("http://h/1")),
            ["b.nzb.gz"]
        );
    }

    #[test]
    fn header_text_falls_back_to_latin1() {
        let latin1 = HeaderValue::from_bytes(b"caf\xe9").expect("obs-text is a valid header byte");
        assert_eq!(header_text(&latin1), "caf\u{e9}");
        let utf8 = HeaderValue::from_bytes("caf\u{e9}".as_bytes()).expect("valid header");
        assert_eq!(header_text(&utf8), "caf\u{e9}");
    }

    /// Serializes tests that mutate the process-wide proxy, like the indexer proxy tests.
    static PROXY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct ProxyGuard;

    impl ProxyGuard {
        fn set(url: &str) -> Self {
            infinidysk_proxy::set_global(infinidysk_proxy::OutboundProxy::new(Some(url), None));
            Self
        }
    }

    impl Drop for ProxyGuard {
        fn drop(&mut self) {
            infinidysk_proxy::set_global(infinidysk_proxy::OutboundProxy::default());
        }
    }

    /// Serves `body` with a 200 on every loopback connection, recording request targets.
    async fn serve_nzb(body: &'static [u8]) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let targets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&targets);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 65536 {
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).into_owned();
                    let target = head
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_owned();
                    recorded.lock().expect("recorded lock").push(target);
                    let mut out = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: application/x-nzb\r\nconnection: close\r\n\r\n",
                        body.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(body);
                    let _ = sock.write_all(&out).await;
                });
            }
        });
        (addr, targets)
    }

    /// A fake SOCKS5 proxy on loopback that records the requested host:port and tunnels
    /// everything to `target` (mirrors the fake-SOCKS5 test in `crates/indexer/tests`).
    async fn fake_socks5_proxy(target: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<(String, u16)>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let seen: Arc<Mutex<Vec<(String, u16)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let seen = Arc::clone(&seen2);
                let _ = tokio::spawn(async move {
                    let mut greeting = [0u8; 3];
                    client.read_exact(&mut greeting).await?;
                    client.write_all(&[0x05, 0x00]).await?;
                    let mut header = [0u8; 4];
                    client.read_exact(&mut header).await?;
                    let (host, port) = match header[3] {
                        0x03 => {
                            let mut len = [0u8; 1];
                            client.read_exact(&mut len).await?;
                            let mut h = vec![0u8; usize::from(len[0])];
                            client.read_exact(&mut h).await?;
                            let mut p = [0u8; 2];
                            client.read_exact(&mut p).await?;
                            (
                                String::from_utf8(h).expect("utf8 host"),
                                u16::from_be_bytes(p),
                            )
                        }
                        0x01 => {
                            let mut h = [0u8; 4];
                            client.read_exact(&mut h).await?;
                            let mut p = [0u8; 2];
                            client.read_exact(&mut p).await?;
                            (
                                format!("{}.{}.{}.{}", h[0], h[1], h[2], h[3]),
                                u16::from_be_bytes(p),
                            )
                        }
                        _ => return Ok(()),
                    };
                    seen.lock().expect("seen lock").push((host, port));
                    let upstream = TcpStream::connect(target).await?;
                    client
                        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await?;
                    let (mut cr, mut cw) = tokio::io::split(client);
                    let (mut ur, mut uw) = tokio::io::split(upstream);
                    let up = tokio::spawn(async move {
                        let _ = tokio::io::copy(&mut cr, &mut uw).await;
                    });
                    let down = tokio::spawn(async move {
                        let _ = tokio::io::copy(&mut ur, &mut cw).await;
                    });
                    let _ = tokio::join!(up, down);
                    Ok::<(), std::io::Error>(())
                })
                .await;
            }
        });
        (addr, seen)
    }

    #[test]
    fn a_saved_agent_that_no_header_can_carry_falls_back_to_the_default() {
        assert_eq!(user_agent(" MyClient/2 "), "MyClient/2");
        for unusable in ["", "  ", "line\nbreak"] {
            assert_eq!(user_agent(unusable), DEFAULT_USER_AGENT, "{unusable:?}");
        }
    }

    #[tokio::test]
    async fn fetch_tunnels_through_global_socks5_as_domain_when_not_bypassed() {
        const BODY: &[u8] = b"<nzb><!-- fake nzb body --></nzb>";
        let _lock = PROXY_LOCK.lock().await;
        let (http_addr, targets) = serve_nzb(BODY).await;
        let (proxy_addr, seen) = fake_socks5_proxy(http_addr).await;
        let _guard = ProxyGuard::set(&format!("socks5://127.0.0.1:{}", proxy_addr.port()));

        // Non-local NZB host: the fetch must go through the proxy as a domain (socks5h).
        let fetcher = Fetcher::new().expect("fetcher");
        let url = format!("http://nzb.example:{}/release.nzb", http_addr.port());
        let fetched = fetcher
            .fetch(&url, &user_agent(""), &Policy::default(), None)
            .await
            .expect("fetch ok");
        assert_eq!(fetched.body, BODY);
        assert_eq!(
            fetched.names.first().map(String::as_str),
            Some("release.nzb")
        );
        assert_eq!(targets.lock().expect("targets lock").len(), 1);
        let seen = seen.lock().expect("seen lock");
        assert_eq!(
            seen.as_slice(),
            &[("nzb.example".to_owned(), http_addr.port())],
            "proxy received the host as a domain (ATYP 0x03), remote DNS"
        );
    }

    #[tokio::test]
    async fn loopback_fetch_stays_direct_despite_global_proxy() {
        const BODY: &[u8] = b"<nzb><!-- fake nzb body --></nzb>";
        let _lock = PROXY_LOCK.lock().await;
        let (http_addr, targets) = serve_nzb(BODY).await;
        let (proxy_addr, seen) = fake_socks5_proxy(http_addr).await;
        let _guard = ProxyGuard::set(&format!("socks5://127.0.0.1:{}", proxy_addr.port()));

        // Loopback destinations are always local -> bypassed -> strict direct.
        let fetcher = Fetcher::new().expect("fetcher");
        let url = format!("http://127.0.0.1:{}/release.nzb", http_addr.port());
        let fetched = fetcher
            .fetch(
                &url,
                &user_agent(""),
                &Policy {
                    allow_private: true,
                    ..Policy::default()
                },
                None,
            )
            .await
            .expect("fetch ok");
        assert_eq!(fetched.body, BODY);
        assert_eq!(targets.lock().expect("targets lock").len(), 1);
        assert!(
            seen.lock().expect("seen lock").is_empty(),
            "proxy must not be used"
        );
    }
}
