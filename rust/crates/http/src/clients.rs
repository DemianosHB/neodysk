use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use infinidysk_proxy::OutboundProxy;
use reqwest::{Client, Url};

use crate::Error;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The cache holds a handful of entries in practice (TLS on/off × a few proxies). The cap
/// only guards against unbounded growth from many distinct explicit proxy URLs.
const MAX_CACHED_CLIENTS: usize = 64;

/// What a client is built for.
#[derive(Clone, Copy, Debug)]
pub struct Options<'a> {
    /// The destination host. It selects the SOCKS5 route and names the host in the
    /// insecure-TLS warning.
    pub host: &'a str,
    /// Accept any TLS certificate. An opt-in for self-signed indexers.
    pub skip_tls_verification: bool,
    /// An explicit http(s) proxy URL. It wins over the process-wide SOCKS5 proxy.
    pub proxy: Option<&'a str>,
    /// For URLs we were handed: follow no redirects (the caller checks every hop) and check
    /// every DNS answer against the address rules. `Some(allow_private)` opts loopback and
    /// private answers in. Hosts routed through a proxy are resolved by the proxy instead.
    pub guard: Option<bool>,
}

/// Everything that changes how a client behaves.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    skip_tls_verification: bool,
    explicit_proxy: Option<String>,
    guard: Option<bool>,
    /// The `socks5h://` URL picked for the host, or `None` for a direct connection.
    socks_route: Option<String>,
}

static CACHE: LazyLock<Mutex<HashMap<Key, Client>>> = LazyLock::new(Mutex::default);

/// A shared client for `options`, honouring the process-wide proxy.
///
/// `reqwest::Client` is a handle on a shared pool, so cloning it is cheap and requests
/// reuse connections and the TLS configuration.
///
/// # Errors
///
/// [`Error::InvalidProxyUrl`] for a bad explicit proxy, [`Error::ClientBuild`] when reqwest
/// rejects the setup.
pub fn client(options: &Options<'_>) -> Result<Client, Error> {
    client_for(options, &infinidysk_proxy::global())
}

fn key_for(options: &Options<'_>, proxy: &OutboundProxy) -> Key {
    let explicit_proxy = options
        .proxy
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    // An explicit proxy replaces the SOCKS5 route, so it is not part of the key then.
    let socks_route = if explicit_proxy.is_some() {
        None
    } else {
        proxy.proxy_for(options.host).map(|socks| {
            let authority = if socks.host().contains(':') {
                format!("[{}]", socks.host())
            } else {
                socks.host().to_owned()
            };
            format!("socks5h://{authority}:{}", socks.port())
        })
    };
    Key {
        skip_tls_verification: options.skip_tls_verification,
        explicit_proxy,
        guard: options.guard,
        socks_route,
    }
}

fn client_for(options: &Options<'_>, proxy: &OutboundProxy) -> Result<Client, Error> {
    let key = key_for(options, proxy);

    let cached = lock().get(&key).cloned();
    if let Some(hit) = cached {
        return Ok(hit);
    }
    let built = build(&key)?;
    if key.skip_tls_verification {
        warn_insecure_tls(options.host);
    }
    insert(key, &built);
    Ok(built)
}

fn insert(key: Key, client: &Client) {
    let mut cache = lock();
    if cache.len() >= MAX_CACHED_CLIENTS
        && let Some(evict) = cache.keys().next().cloned()
    {
        cache.remove(&evict);
    }
    // Two threads may race to build the same client. The later insert wins; both are valid.
    cache.insert(key, client.clone());
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<Key, Client>> {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[allow(clippy::disallowed_methods)] // This module is the one place that builds clients.
fn build(key: &Key) -> Result<Client, Error> {
    // The S3 client turns on reqwest's HTTP/2; these clients stay on HTTP/1.1.
    let mut builder = Client::builder()
        .http1_only()
        .connect_timeout(CONNECT_TIMEOUT);
    if key.skip_tls_verification {
        // Intentional opt-in escape hatch for self-signed indexers, ported from v1's
        // per-indexer `IndexerConfig.SkipTlsVerification`; off by default and documented
        // as an accepted risk in SECURITY.md.
        // codeql[rs/disabled-certificate-check]
        builder = builder.danger_accept_invalid_certs(true);
    }
    if let Some(allow_private) = key.guard {
        builder = builder.redirect(reqwest::redirect::Policy::none());
        if key.explicit_proxy.is_none() && key.socks_route.is_none() {
            builder = builder.dns_resolver(crate::policy::Guard { allow_private });
        }
    }
    if let Some(raw) = &key.explicit_proxy {
        let url = Url::parse(raw).map_err(|_| Error::InvalidProxyUrl)?;
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err(Error::InvalidProxyUrl);
        }
        builder = builder.proxy(reqwest::Proxy::all(url).map_err(|_| Error::InvalidProxyUrl)?);
    } else if let Some(route) = &key.socks_route {
        builder = builder.proxy(reqwest::Proxy::all(route).map_err(|_| Error::InvalidProxyUrl)?);
    } else {
        // Strict direct connection. This also switches off environment proxies.
        builder = builder.no_proxy();
    }
    builder.build().map_err(|_| Error::ClientBuild)
}

/// Accepted-risk warning for a client built with TLS verification off: the connection is
/// open to man-in-the-middle, so any credential sent to `host` (the indexer API key, NZB
/// URLs) can be intercepted. Logs the host only, never a key. Logged once per cache insert.
fn warn_insecure_tls(host: &str) {
    tracing::warn!(
        host = %host,
        "skip_tls_verification is on for this host: TLS certificates are not verified, \
         so an indexer API key or NZB URL sent here can be intercepted by a man-in-the-middle"
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// A keep-alive HTTP/1.1 server that counts accepted TCP connections.
    async fn counting_server() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&accepted);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 {
                            return;
                        }
                        let reply = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
                        if sock.write_all(reply).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (format!("http://{addr}/"), accepted)
    }

    fn direct(host: &str) -> Options<'_> {
        Options {
            host,
            skip_tls_verification: false,
            proxy: None,
            guard: None,
        }
    }

    #[tokio::test]
    async fn requests_share_one_connection() {
        let (url, accepted) = counting_server().await;
        let proxy = OutboundProxy::default();
        for _ in 0..3 {
            let c = client_for(&direct("127.0.0.1"), &proxy).unwrap();
            let body = c.get(&url).send().await.unwrap().bytes().await.unwrap();
            assert_eq!(&body[..], b"ok");
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "keep-alive reused");
    }

    #[test]
    fn a_proxy_change_selects_a_different_client() {
        let host = "indexer.example.com";
        let route = |p: &OutboundProxy| key_for(&direct(host), p).socks_route;
        assert_eq!(route(&OutboundProxy::default()), None);
        let a = OutboundProxy::new(Some("socks5://gluetun:1080"), None);
        let b = OutboundProxy::new(Some("socks5://gluetun:1081"), None);
        assert_eq!(route(&a).as_deref(), Some("socks5h://gluetun:1080"));
        assert_eq!(route(&b).as_deref(), Some("socks5h://gluetun:1081"));
        // A bypassed host goes direct even with a proxy configured.
        let bypassed = OutboundProxy::new(Some("socks5://gluetun:1080"), Some("example.com"));
        assert_eq!(route(&bypassed), None);
        // An explicit proxy wins over the SOCKS5 route.
        let explicit = Options {
            proxy: Some("http://p.example.com:3128"),
            ..direct(host)
        };
        assert_eq!(key_for(&explicit, &a).socks_route, None);
    }

    #[test]
    fn explicit_proxy_must_be_http_or_https() {
        let proxy = OutboundProxy::default();
        for bad in ["socks5://h:1", "not a url", "ftp://h"] {
            let options = Options {
                proxy: Some(bad),
                ..direct("h.example.com")
            };
            assert!(
                matches!(client_for(&options, &proxy), Err(Error::InvalidProxyUrl)),
                "{bad}"
            );
        }
        let ok = Options {
            proxy: Some("http://proxy.example.com:3128"),
            ..direct("h.example.com")
        };
        assert!(client_for(&ok, &proxy).is_ok());
        // A blank explicit proxy means "none".
        let blank = Options {
            proxy: Some("  "),
            ..direct("h.example.com")
        };
        assert!(client_for(&blank, &proxy).is_ok());
    }

    #[test]
    fn the_cache_stays_bounded() {
        let proxy = OutboundProxy::default();
        for i in 0..(MAX_CACHED_CLIENTS + 10) {
            let url = format!("http://proxy{i}.example.com:3128");
            let options = Options {
                proxy: Some(&url),
                ..direct("h.example.com")
            };
            client_for(&options, &proxy).unwrap();
        }
        assert!(lock().len() <= MAX_CACHED_CLIENTS);
    }
}
