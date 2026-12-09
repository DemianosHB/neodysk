//! Fetches NZBs for `mode=addurl`: http(s) only, bounded in time, redirects and size.
//! Link-local and cloud-metadata addresses are never fetched from; loopback, private and
//! other non-public addresses only when the operator opted in (`network.fetch_allow_private`),
//! since indexer proxies may live on the LAN. With `network.fetch_allowlist_enabled` on,
//! only hosts on the effective allowlist are fetched at all. Names are resolved through
//! [`Guard`], which checks every answer before the connection uses it, so a rebinding
//! answer cannot slip past the check. When the process-wide SOCKS5 proxy (`proxy.socks5`)
//! claims the destination host, the fetch tunnels through it as `socks5h://` (remote DNS)
//! instead; bypassed and local hosts stay strict direct.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use infinidysk_queue::nzb::MAX_NZB;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{CONTENT_DISPOSITION, HeaderMap, HeaderValue, LOCATION};
use reqwest::{Client, Url, redirect};
use tracing::{info, warn};

use crate::config::Settings;

/// Covers DNS, every redirect and the whole body.
const TOTAL: Duration = Duration::from_mins(1);
const MAX_REDIRECTS: usize = 10;
/// Instance metadata on some clouds.
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
/// Many indexers only hand NZBs to clients that look like SABnzbd.
pub(crate) const USER_AGENT: &str = "SABnzbd/5.1.3";
/// The job name newznab indexers send.
const DNZB_NAME: &str = "x-dnzb-name";

/// How far a fetch may reach. Maps to `network.fetch_allow_private`,
/// `network.fetch_allowlist_enabled` and the effective fetch allowlist; both settings only
/// narrow what the address rules already allow.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    /// Opt-in for loopback, private and other non-public addresses.
    pub allow_private: bool,
    /// When on, only hosts on the allowlist are fetched.
    pub allowlist_enabled: bool,
    /// The effective allowlist, lowercased bare hosts: the manual
    /// `network.fetch_allow_hosts` entries plus the hosts of enabled indexers.
    pub allow_hosts: Vec<String>,
}

impl Policy {
    /// The policy `settings` describe for NZB fetches. Webhooks keep their own policy: the
    /// NZB allowlist never restricts them.
    pub(crate) fn from_settings(settings: &Settings) -> Self {
        Self {
            allow_private: settings.network.fetch_allow_private,
            allowlist_enabled: settings.network.fetch_allowlist_enabled,
            allow_hosts: settings.effective_fetch_allow_hosts(),
        }
    }
}

pub struct Fetched {
    /// Job names the response suggests, best first; see [`names`].
    pub names: Vec<String>,
    pub body: Vec<u8>,
}

pub struct Fetcher {
    /// Refuses non-public addresses; the default.
    strict: Client,
    /// Also allows loopback and private addresses; still refuses link-local and metadata.
    relaxed: Client,
    /// Destinations the process-wide SOCKS5 proxy claims: tunneled as `socks5h://` (remote
    /// DNS) without the local [`Guard`] resolver, which must not refuse the proxy host itself.
    proxied: Client,
}

impl Fetcher {
    pub fn new() -> Result<Self, reqwest::Error> {
        Ok(Self {
            strict: client(Guard {
                allow_private: false,
            })?,
            relaxed: client(Guard {
                allow_private: true,
            })?,
            proxied: proxied_client()?,
        })
    }

    /// Downloads `url`. The error is a reason fit for history: it never contains the URL,
    /// which may carry an indexer API key.
    pub async fn fetch(&self, url: &str, policy: &Policy) -> Result<Fetched, String> {
        let url = Url::parse(url).map_err(|_| "The URL is not valid.".to_owned())?;
        tokio::time::timeout(TOTAL, self.follow(policy, url))
            .await
            .unwrap_or_else(|_| Err("Fetching the NZB timed out after 60 seconds.".to_owned()))
    }

    /// The client for one hop: through the process-wide SOCKS5 proxy when it claims the
    /// host, otherwise strict direct under the policy.
    fn client_for(&self, url: &Url, policy: &Policy) -> &Client {
        let host = url.host_str().unwrap_or_default();
        if infinidysk_proxy::global().proxy_for(host).is_some() {
            &self.proxied
        } else if policy.allow_private {
            &self.relaxed
        } else {
            &self.strict
        }
    }

    async fn follow(&self, policy: &Policy, mut url: Url) -> Result<Fetched, String> {
        for _ in 0..=MAX_REDIRECTS {
            if let Err(reason) = allowed(&url, policy) {
                audit(&url, false, &reason);
                return Err(reason);
            }
            audit(&url, true, "allowed");
            let http = self.client_for(&url, policy);
            let mut response = http
                .get(url.clone())
                .send()
                .await
                .map_err(|e| refusal_reason(&e).unwrap_or_else(|| reason(&e)))?;
            let status = response.status();
            if status.is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|l| l.to_str().ok())
                    .ok_or_else(|| format!("The indexer answered {status} without a location."))?;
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
            return Ok(Fetched { names, body });
        }
        Err(format!(
            "The indexer redirected more than {MAX_REDIRECTS} times."
        ))
    }
}

/// Refuses other schemes, hosts the policy does not allow and literal addresses it
/// refuses; names are checked when they resolve.
pub(crate) fn allowed(url: &Url, policy: &Policy) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http and https URLs can be fetched.".to_owned());
    }
    let Some(host) = url.host_str() else {
        return Err("The URL has no host.".to_owned());
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if policy.allowlist_enabled
        && !policy
            .allow_hosts
            .iter()
            .any(|entry| same_host(entry, bare))
    {
        return Err(ALLOWLIST_REFUSED.to_owned());
    }
    if let Ok(ip) = bare.parse()
        && let Some(msg) = refusal(ip, policy.allow_private)
    {
        return Err(msg.to_owned());
    }
    Ok(())
}

/// Whether `entry` and the bracketless `host` name the same host, ignoring case and IPv6
/// brackets: the allowlist matches hosts, not spellings.
fn same_host(entry: &str, host: &str) -> bool {
    entry
        .trim_start_matches('[')
        .trim_end_matches(']')
        .eq_ignore_ascii_case(host)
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

const REFUSED: &str = "The URL points to a link-local or cloud-metadata address.";
const PRIVATE_REFUSED: &str =
    "The URL points to a local or private address; network.fetch_allow_private is off.";
const ALLOWLIST_REFUSED: &str = "The host is not on the NZB-fetch allowlist.";

/// The refusal for `ip` under `policy`, if any.
fn refusal(ip: IpAddr, allow_private: bool) -> Option<&'static str> {
    if denied(ip) {
        Some(REFUSED)
    } else if !allow_private && private(ip) {
        Some(PRIVATE_REFUSED)
    } else {
        None
    }
}

/// Link-local and cloud-metadata addresses, IPv4-mapped ones included; refused even
/// when private addresses are allowed.
fn denied(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.is_link_local(),
            None => v6.segments()[0] & 0xffc0 == 0xfe80 || v6 == METADATA_V6,
        },
    }
}

/// Non-public addresses, refused unless [`Policy::allow_private`] is on: loopback, private,
/// CGNAT, unspecified, broadcast, multicast, documentation and reserved ranges, plus their
/// IPv6 equivalents and IPv4-mapped forms.
fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || is_reserved(v4)
                || is_cgnat(v4)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                private(IpAddr::V4(v4))
            } else {
                let seg = v6.segments();
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || seg[0] & 0xffc0 == 0xfe80 // link-local
                    || seg[0] & 0xfe00 == 0xfc00 // unique-local
                    || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
            }
        }
    }
}

/// `240.0.0.0/4`, reserved (the broadcast address is covered by `is_broadcast`).
fn is_reserved(v4: Ipv4Addr) -> bool {
    v4.octets()[0] >= 240
}

/// `100.64.0.0/10`, shared address space.
fn is_cgnat(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 100 && o[1] & 0xc0 == 0x40
}

/// Resolves names and refuses the whole answer if any address is refused, so the
/// connection only ever uses addresses checked here: the answer is pinned, a later
/// rebind cannot change what we connect to.
pub(crate) struct Guard {
    allow_private: bool,
}

impl Resolve for Guard {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let allow_private = self.allow_private;
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if let Some(msg) = addrs
                .iter()
                .map(SocketAddr::ip)
                .find_map(|ip| refusal(ip, allow_private))
            {
                return Err(msg.into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

fn client(guard: Guard) -> Result<Client, reqwest::Error> {
    Client::builder()
        .user_agent(USER_AGENT)
        .redirect(redirect::Policy::none())
        .no_proxy()
        .dns_resolver(guard)
        .build()
}

/// A POST client for outbound webhooks under the same address rules as NZB fetches:
/// no redirects, no proxy environment, and every resolved address passes [`Guard`]. The
/// NZB-fetch allowlist does not apply: webhook hosts are separate destinations.
pub(crate) fn webhook_client(policy: &Policy) -> Result<Client, reqwest::Error> {
    Client::builder()
        .user_agent(concat!("neodysk/", env!("CARGO_PKG_VERSION")))
        .redirect(redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Guard {
            allow_private: policy.allow_private,
        })
        .build()
}

/// The `socks5h://` proxy URL for `socks` (remote DNS at the proxy), or `None` if the
/// authority cannot be expressed as a URL.
fn socks5h(socks: &infinidysk_proxy::Socks5Url) -> Option<Url> {
    let authority = if socks.host().contains(':') {
        format!("[{}]", socks.host())
    } else {
        socks.host().to_owned()
    };
    format!("socks5h://{authority}:{}", socks.port())
        .parse()
        .ok()
}

/// Tunneled client: the process-wide SOCKS5 proxy is consulted per request, so config
/// changes apply to new connections without rebuilding the client. No [`Guard`] resolver:
/// the destination is resolved by the proxy (socks5h), and the proxy host itself (e.g. a
/// LAN name like `gluetun`) must not be refused by the fetch guard.
fn proxied_client() -> Result<Client, reqwest::Error> {
    Client::builder()
        .user_agent(USER_AGENT)
        .redirect(redirect::Policy::none())
        .no_proxy()
        .proxy(reqwest::Proxy::custom(|url| {
            let host = url.host_str()?;
            infinidysk_proxy::global().proxy_for(host).and_then(socks5h)
        }))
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
    use std::sync::{Arc, Mutex};

    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    #[test]
    fn link_local_and_metadata_addresses_are_denied() {
        let denied = |s: &str| denied(s.parse().expect("valid address literal"));
        assert!(denied("169.254.169.254"));
        assert!(denied("::ffff:169.254.169.254"));
        assert!(denied("fe80::1"));
        assert!(denied("febf::1"));
        assert!(denied("fd00:ec2::254"));
        assert!(!denied("127.0.0.1"));
        assert!(!denied("192.168.1.10"));
        assert!(!denied("::1"));
        assert!(!denied("fd00::254"));
    }

    #[test]
    fn non_public_addresses_are_refused_without_the_opt_in() {
        let ip = |s: &str| s.parse().expect("valid address literal");
        let strict = Policy::default();
        let relaxed = Policy {
            allow_private: true,
            ..Policy::default()
        };
        for s in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.9.9",
            "192.168.0.10",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "192.0.2.1",
            "198.51.100.7",
            "203.0.113.9",
            "240.0.0.1",
            "::1",
            "fd12::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(private(ip(s)), "{s}");
            assert_eq!(
                refusal(ip(s), strict.allow_private),
                Some(PRIVATE_REFUSED),
                "{s}"
            );
        }
        // Link-local and metadata stay refused even with the opt-in.
        for s in [
            "169.254.169.254",
            "fe80::1",
            "fd00:ec2::254",
            "::ffff:169.254.169.254",
        ] {
            assert!(denied(ip(s)), "{s}");
            assert_eq!(refusal(ip(s), strict.allow_private), Some(REFUSED), "{s}");
            assert_eq!(refusal(ip(s), relaxed.allow_private), Some(REFUSED), "{s}");
        }
        // The opt-in releases the non-public set, not link-local or metadata.
        assert_eq!(refusal(ip("192.168.1.10"), relaxed.allow_private), None);
        assert_eq!(refusal(ip("127.0.0.1"), relaxed.allow_private), None);
        // Public addresses pass under both policies.
        for s in ["8.8.8.8", "1.1.1.1", "2001:4860::8888"] {
            assert_eq!(refusal(ip(s), strict.allow_private), None, "{s}");
            assert_eq!(refusal(ip(s), relaxed.allow_private), None, "{s}");
        }
    }

    #[test]
    fn allowed_checks_scheme_and_literal_hosts_under_the_policy() {
        let url = |s: &str| Url::parse(s).expect("valid url literal");
        assert!(allowed(&url("ftp://h/x.nzb"), &Policy::default()).is_err());
        assert!(allowed(&url("http://h/x.nzb"), &Policy::default()).is_ok());
        assert_eq!(
            allowed(&url("http://127.0.0.1/x.nzb"), &Policy::default()).unwrap_err(),
            PRIVATE_REFUSED
        );
        assert!(
            allowed(
                &url("http://127.0.0.1/x.nzb"),
                &Policy {
                    allow_private: true,
                    ..Policy::default()
                }
            )
            .is_ok()
        );
        assert_eq!(
            allowed(
                &url("http://169.254.169.254/x.nzb"),
                &Policy {
                    allow_private: true,
                    ..Policy::default()
                }
            )
            .unwrap_err(),
            REFUSED
        );
        assert!(allowed(&url("http://[::1]/x.nzb"), &Policy::default()).is_err());
    }

    #[test]
    fn the_allowlist_admits_only_listed_hosts_when_on() {
        let url = |s: &str| Url::parse(s).expect("valid url literal");
        let on = |hosts: &[&str]| Policy {
            allowlist_enabled: true,
            allow_hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            ..Policy::default()
        };
        // Match ignores case on both sides.
        assert!(
            allowed(
                &url("http://indexer.example/x.nzb"),
                &on(&["indexer.example"])
            )
            .is_ok()
        );
        assert!(
            allowed(
                &url("http://Indexer.Example/x.nzb?apikey=k"),
                &on(&["indexer.example"])
            )
            .is_ok()
        );
        assert_eq!(
            allowed(
                &url("http://other.example/x.nzb"),
                &on(&["indexer.example"])
            )
            .unwrap_err(),
            ALLOWLIST_REFUSED
        );
        // On with an empty list allows nothing.
        assert_eq!(
            allowed(&url("http://indexer.example/x.nzb"), &on(&[])).unwrap_err(),
            ALLOWLIST_REFUSED
        );
        // Off leaves the address rules alone.
        assert!(
            allowed(
                &url("http://indexer.example/x.nzb"),
                &Policy {
                    allow_hosts: Vec::new(),
                    ..Policy::default()
                }
            )
            .is_ok()
        );
        // An allowlist narrows: link-local and metadata stay refused even when listed,
        // and a private host still needs the private opt-in.
        let on_address = on(&["169.254.169.254", "127.0.0.1", "[::1]"]);
        assert_eq!(
            allowed(&url("http://169.254.169.254/latest"), &on_address).unwrap_err(),
            REFUSED
        );
        assert_eq!(
            allowed(&url("http://127.0.0.1/x.nzb"), &on_address).unwrap_err(),
            PRIVATE_REFUSED
        );
        assert_eq!(
            allowed(&url("http://[::1]/x.nzb"), &on_address).unwrap_err(),
            PRIVATE_REFUSED
        );
        // A bare IPv6 host in the URL matches a bracketless entry.
        assert!(
            allowed(
                &url("http://[::1]/x.nzb"),
                &Policy {
                    allow_private: true,
                    ..on(&["::1"])
                }
            )
            .is_ok()
        );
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
            .fetch(&url, &Policy::default())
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
                &Policy {
                    allow_private: true,
                    ..Policy::default()
                },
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
