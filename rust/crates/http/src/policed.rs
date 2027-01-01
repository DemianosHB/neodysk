use std::time::Duration;

use reqwest::Url;
use reqwest::header::{LOCATION, USER_AGENT};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::policy::{PRIVATE_REFUSED, Policy, REFUSED, allowed, hop_policy};
use crate::{Error, Options, client, read_bounded};

const MAX_REDIRECTS: usize = 10;

/// A download of a URL that came from a third party (an indexer's result link).
#[derive(Clone, Copy)]
pub struct PolicedGet<'a> {
    /// The URL. It may carry an API key, so it never appears in an error or a log line.
    pub url: &'a str,
    /// The `User-Agent` header.
    pub user_agent: &'a str,
    /// Accept any TLS certificate (a per-indexer opt-in).
    pub skip_tls_verification: bool,
    /// An explicit http(s) proxy URL for this download.
    pub proxy: Option<&'a str>,
    /// The network safety rules.
    pub policy: &'a Policy,
    /// The host of the indexer the link came from. A link to the indexer's own host is
    /// allowed to be private (a LAN indexer must keep working) but never link-local, and the
    /// allowlist does not apply to it. Any other host, and any redirect target, follows
    /// `policy`.
    pub trusted_host: Option<&'a str>,
    /// The largest body accepted.
    pub max_bytes: u64,
    /// Covers DNS, every redirect and the whole body.
    pub timeout: Duration,
    /// Told the status and the start of the body of a non-success answer.
    pub on_refusal: Option<OnRefusal<'a>>,
}

impl std::fmt::Debug for PolicedGet<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The link carries the indexer's key, so it is not printed.
        f.debug_struct("PolicedGet").finish_non_exhaustive()
    }
}

/// See [`PolicedGet::on_refusal`].
pub type OnRefusal<'a> = &'a (dyn Fn(u16, &[u8]) + Send + Sync);

const REFUSAL_BODY_BYTES: u64 = 64 * 1024;
const REFUSAL_BODY_WAIT: Duration = Duration::from_secs(2);

/// Downloads `request.url` under the network safety rules of [`crate::policy`], checked on
/// every redirect hop and at DNS resolution. A non-success status gives `Ok(None)`.
///
/// # Errors
///
/// [`Error::Refused`] when the policy refuses a hop, [`Error::TooLarge`] over the limit,
/// [`Error::Cancelled`], [`Error::Timeout`], [`Error::Redirect`] and [`Error::Transport`].
pub async fn get_policed(
    request: &PolicedGet<'_>,
    ct: &CancellationToken,
) -> Result<Option<Vec<u8>>, Error> {
    if ct.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let url =
        Url::parse(request.url).map_err(|_| Error::Refused("The URL is not valid.".to_owned()))?;
    tokio::select! {
        biased;
        () = ct.cancelled() => Err(Error::Cancelled),
        () = tokio::time::sleep(request.timeout) => Err(Error::Timeout),
        r = follow(request, url) => r,
    }
}

async fn follow(request: &PolicedGet<'_>, mut url: Url) -> Result<Option<Vec<u8>>, Error> {
    let started = tokio::time::Instant::now();
    for _ in 0..=MAX_REDIRECTS {
        let host = url.host_str().unwrap_or_default().to_owned();
        let policy = hop_policy(request.policy, request.trusted_host, &host);
        if let Err(reason) = allowed(&url, &policy) {
            warn!(host = %host, reason = %reason, "nzb fetch refused");
            return Err(Error::Refused(reason));
        }
        let http = client(&Options {
            host: &host,
            skip_tls_verification: request.skip_tls_verification,
            proxy: request.proxy,
            guard: Some(policy.allow_private),
        })?;
        let response = crate::nzb_request(&http, &url)
            .header(USER_AGENT, request.user_agent)
            .send()
            .await
            .map_err(|e| refusal_reason(&e).map_or(Error::Transport, Error::Refused))?;
        let status = response.status();
        if status.is_redirection() {
            // The account's POST would arrive elsewhere as something else.
            if crate::is_account_link(&url) {
                return Err(Error::Redirect);
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|l| l.to_str().ok())
                .ok_or(Error::Redirect)?;
            url = url.join(location).map_err(|_| Error::Redirect)?;
            continue;
        }
        if !status.is_success() {
            if let Some(told) = request.on_refusal {
                // A body that stalls must not turn the refusal into a timeout.
                let left = request.timeout.saturating_sub(started.elapsed());
                let body = tokio::time::timeout(
                    (left / 2).min(REFUSAL_BODY_WAIT),
                    read_bounded(response, REFUSAL_BODY_BYTES),
                )
                .await;
                told(
                    status.as_u16(),
                    &body.ok().and_then(Result::ok).unwrap_or_default(),
                );
            }
            return Ok(None);
        }
        return read_bounded(response, request.max_bytes).await.map(Some);
    }
    Err(Error::Redirect)
}

/// A refusal from the DNS guard, carried inside a reqwest error, as a bare reason.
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// A loopback server answering every request with `response`; counts connections.
    async fn serve(response: String) -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&accepted);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let response = response.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock.write_all(response.as_bytes()).await;
                });
            }
        });
        (port, accepted)
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn redirect(to: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nlocation: {to}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        )
    }

    async fn get(
        url: &str,
        policy: &Policy,
        trusted_host: Option<&str>,
    ) -> Result<Option<Vec<u8>>, Error> {
        get_policed(
            &PolicedGet {
                url,
                user_agent: "test",
                skip_tls_verification: false,
                proxy: None,
                policy,
                trusted_host,
                max_bytes: 1024,
                timeout: Duration::from_secs(10),
                on_refusal: None,
            },
            &CancellationToken::new(),
        )
        .await
    }

    fn private_on() -> Policy {
        Policy {
            allow_private: true,
            ..Policy::default()
        }
    }

    #[tokio::test]
    async fn a_metadata_link_is_refused_without_a_request() {
        for policy in [Policy::default(), private_on()] {
            let err = get("http://169.254.169.254/latest/meta-data", &policy, None)
                .await
                .unwrap_err();
            assert!(matches!(&err, Error::Refused(r) if r == REFUSED), "{err}");
        }
        // Even the indexer's own host never reaches a link-local address.
        let err = get(
            "http://169.254.169.254/x",
            &Policy::default(),
            Some("169.254.169.254"),
        )
        .await
        .unwrap_err();
        assert!(matches!(&err, Error::Refused(r) if r == REFUSED), "{err}");
    }

    #[tokio::test]
    async fn a_private_link_needs_the_opt_in_or_the_indexer_host() {
        let (port, accepted) = serve(ok("nzb")).await;
        let url = format!("http://127.0.0.1:{port}/a.nzb?apikey=secret");

        let err = get(&url, &Policy::default(), Some("indexer.example"))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Refused(r) if r == PRIVATE_REFUSED),
            "{err}"
        );
        assert!(
            !err.to_string().contains("secret"),
            "errors never carry the URL"
        );
        assert_eq!(accepted.load(Ordering::SeqCst), 0, "no request was made");

        // The same host as the configured indexer works without `allow_private`.
        let body = get(&url, &Policy::default(), Some("127.0.0.1"))
            .await
            .unwrap();
        assert_eq!(body.as_deref(), Some(&b"nzb"[..]));
        // And so does the opt-in.
        assert!(get(&url, &private_on(), None).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_redirect_to_a_link_local_address_is_refused() {
        let (port, accepted) = serve(redirect("http://169.254.169.254/latest")).await;
        let url = format!("http://127.0.0.1:{port}/a.nzb");
        let err = get(&url, &private_on(), None).await.unwrap_err();
        assert!(matches!(&err, Error::Refused(r) if r == REFUSED), "{err}");
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "only the first hop was fetched"
        );
    }

    #[tokio::test]
    async fn a_redirect_off_the_indexer_host_follows_the_policy_again() {
        // The indexer's own host is trusted, but a redirect to `localhost` is another host:
        // its address is checked when the name resolves.
        let (target_port, target_hits) = serve(ok("secret data")).await;
        let (port, _) = serve(redirect(&format!("http://localhost:{target_port}/x"))).await;
        let url = format!("http://127.0.0.1:{port}/a.nzb");
        let err = get(&url, &Policy::default(), Some("127.0.0.1"))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Refused(r) if r == PRIVATE_REFUSED),
            "{err}"
        );
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn status_size_and_redirect_limits() {
        let (port, _) = serve(
            "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned(),
        )
        .await;
        let url = format!("http://127.0.0.1:{port}/");
        assert_eq!(get(&url, &private_on(), None).await.unwrap(), None);

        let (port, _) = serve(ok(&"x".repeat(2000))).await;
        let url = format!("http://127.0.0.1:{port}/");
        let err = get(&url, &private_on(), None).await.unwrap_err();
        assert!(
            matches!(
                err,
                Error::TooLarge {
                    max_bytes: 1024,
                    ..
                }
            ),
            "{err}"
        );

        // A redirect loop ends.
        let looped = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let _ = sock.read(&mut buf).await;
                        let reply = format!(
                            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{port}/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        );
                        let _ = sock.write_all(reply.as_bytes()).await;
                    });
                }
            });
            port
        };
        let err = get(&format!("http://127.0.0.1:{looped}/"), &private_on(), None)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Redirect), "{err}");
    }

    #[tokio::test]
    async fn cancellation_wins() {
        let ct = CancellationToken::new();
        ct.cancel();
        let err = get_policed(
            &PolicedGet {
                url: "http://127.0.0.1:1/",
                user_agent: "t",
                skip_tls_verification: false,
                proxy: None,
                policy: &private_on(),
                trusted_host: None,
                max_bytes: 10,
                timeout: Duration::from_secs(5),
                on_refusal: None,
            },
            &ct,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Cancelled));
    }
}
