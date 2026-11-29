//! Fetches NZBs for `mode=addurl`: http(s) only, bounded in time, redirects and size.
//! Link-local and cloud-metadata addresses are never fetched from; loopback, private and
//! other non-public addresses only when the operator opted in (`network.fetch_allow_private`),
//! since indexer proxies may live on the LAN. Names are resolved through [`Guard`], which
//! checks every answer before the connection uses it, so a rebinding answer cannot slip
//! past the check.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use infinidysk_queue::nzb::MAX_NZB;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{CONTENT_DISPOSITION, LOCATION};
use reqwest::{Client, Url, redirect};

/// Covers DNS, every redirect and the whole body.
const TOTAL: Duration = Duration::from_mins(1);
const MAX_REDIRECTS: usize = 10;
/// Instance metadata on some clouds.
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
/// Many indexers only hand NZBs to clients that look like SABnzbd.
pub(crate) const USER_AGENT: &str = "SABnzbd/5.1.3";

/// How far a fetch may reach. Maps to `network.fetch_allow_private`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    /// Opt-in for loopback, private and other non-public addresses.
    pub allow_private: bool,
}

pub struct Fetched {
    /// From `Content-Disposition`, else a path segment ending in `.nzb`.
    pub file_name: Option<String>,
    pub body: Vec<u8>,
}

pub struct Fetcher {
    /// Refuses non-public addresses; the default.
    strict: Client,
    /// Also allows loopback and private addresses; still refuses link-local and metadata.
    relaxed: Client,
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
        })
    }

    /// Downloads `url`. The error is a reason fit for history: it never contains the URL,
    /// which may carry an indexer API key.
    pub async fn fetch(&self, url: &str, policy: Policy) -> Result<Fetched, String> {
        let url = Url::parse(url).map_err(|_| "The URL is not valid.".to_owned())?;
        let http = if policy.allow_private {
            &self.relaxed
        } else {
            &self.strict
        };
        tokio::time::timeout(TOTAL, self.follow(http, policy, url))
            .await
            .unwrap_or_else(|_| Err("Fetching the NZB timed out after 60 seconds.".to_owned()))
    }

    async fn follow(&self, http: &Client, policy: Policy, mut url: Url) -> Result<Fetched, String> {
        for _ in 0..=MAX_REDIRECTS {
            allowed(&url, policy)?;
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
            let file_name = response
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .and_then(disposition_name)
                .or_else(|| path_name(&url));
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| reason(&e))? {
                if (body.len() + chunk.len()) as u64 > MAX_NZB {
                    return Err("The NZB is larger than 256 MB.".to_owned());
                }
                body.extend_from_slice(&chunk);
            }
            return Ok(Fetched { file_name, body });
        }
        Err(format!(
            "The indexer redirected more than {MAX_REDIRECTS} times."
        ))
    }
}

/// Refuses other schemes and literal addresses the policy refuses; names are checked
/// when they resolve.
fn allowed(url: &Url, policy: Policy) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http and https URLs can be fetched.".to_owned());
    }
    let Some(host) = url.host_str() else {
        return Err("The URL has no host.".to_owned());
    };
    let literal = host.trim_start_matches('[').trim_end_matches(']').parse();
    if let Ok(ip) = literal
        && let Some(msg) = refusal(ip, policy)
    {
        return Err(msg.to_owned());
    }
    Ok(())
}

const REFUSED: &str = "The URL points to a link-local or cloud-metadata address.";
const PRIVATE_REFUSED: &str =
    "The URL points to a local or private address; network.fetch_allow_private is off.";

/// The refusal for `ip` under `policy`, if any.
fn refusal(ip: IpAddr, policy: Policy) -> Option<&'static str> {
    if denied(ip) {
        Some(REFUSED)
    } else if !policy.allow_private && private(ip) {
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
struct Guard {
    allow_private: bool,
}

impl Resolve for Guard {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let policy = Policy {
            allow_private: self.allow_private,
        };
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if let Some(msg) = addrs
                .iter()
                .map(SocketAddr::ip)
                .find_map(|ip| refusal(ip, policy))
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

/// The last path segment when it names an NZB file; other segments are often ids.
fn path_name(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    let last = percent_encoding::percent_decode_str(last)
        .decode_utf8()
        .ok()?;
    let is_nzb = last.len() > 4
        && last
            .get(last.len() - 4..)
            .is_some_and(|e| e.eq_ignore_ascii_case(".nzb"));
    is_nzb.then(|| last.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(refusal(ip(s), strict), Some(PRIVATE_REFUSED), "{s}");
        }
        // Link-local and metadata stay refused even with the opt-in.
        for s in [
            "169.254.169.254",
            "fe80::1",
            "fd00:ec2::254",
            "::ffff:169.254.169.254",
        ] {
            assert!(denied(ip(s)), "{s}");
            assert_eq!(refusal(ip(s), strict), Some(REFUSED), "{s}");
            assert_eq!(refusal(ip(s), relaxed), Some(REFUSED), "{s}");
        }
        // The opt-in releases the non-public set, not link-local or metadata.
        assert_eq!(refusal(ip("192.168.1.10"), relaxed), None);
        assert_eq!(refusal(ip("127.0.0.1"), relaxed), None);
        // Public addresses pass under both policies.
        for s in ["8.8.8.8", "1.1.1.1", "2001:4860::8888"] {
            assert_eq!(refusal(ip(s), strict), None, "{s}");
            assert_eq!(refusal(ip(s), relaxed), None, "{s}");
        }
    }

    #[test]
    fn allowed_checks_scheme_and_literal_hosts_under_the_policy() {
        let url = |s: &str| Url::parse(s).expect("valid url literal");
        assert!(allowed(&url("ftp://h/x.nzb"), Policy::default()).is_err());
        assert!(allowed(&url("http://h/x.nzb"), Policy::default()).is_ok());
        assert_eq!(
            allowed(&url("http://127.0.0.1/x.nzb"), Policy::default()).unwrap_err(),
            PRIVATE_REFUSED
        );
        assert!(
            allowed(
                &url("http://127.0.0.1/x.nzb"),
                Policy {
                    allow_private: true
                }
            )
            .is_ok()
        );
        assert_eq!(
            allowed(
                &url("http://169.254.169.254/x.nzb"),
                Policy {
                    allow_private: true
                }
            )
            .unwrap_err(),
            REFUSED
        );
        assert!(allowed(&url("http://[::1]/x.nzb"), Policy::default()).is_err());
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
    }
}
