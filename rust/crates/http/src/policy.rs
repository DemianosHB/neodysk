//! The network safety rules for fetching a URL we were handed (an indexer's NZB link, an
//! `addurl` request, a webhook): http(s) only, link-local and cloud-metadata addresses
//! always refused, loopback/private only with the opt-in, an optional host allowlist, and a
//! DNS [`Guard`] that checks every answer before the connection uses it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Instance metadata on some clouds.
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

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

/// Refuses other schemes, hosts the policy does not allow and literal addresses it
/// refuses; names are checked when they resolve.
pub fn allowed(url: &Url, policy: &Policy) -> Result<(), String> {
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

/// The rules for one hop of a download whose link came from the indexer on `trusted_host`:
/// that host may be private and is not held to the allowlist, everything else follows
/// `policy`. Link-local and cloud-metadata addresses stay refused either way.
pub fn hop_policy(policy: &Policy, trusted_host: Option<&str>, host: &str) -> Policy {
    if trusted_host.is_some_and(|trusted| trusted.eq_ignore_ascii_case(host)) {
        Policy {
            allow_private: true,
            allowlist_enabled: false,
            allow_hosts: Vec::new(),
        }
    } else {
        policy.clone()
    }
}

/// Whether `entry` and the bracketless `host` name the same host, ignoring case and IPv6
/// brackets: the allowlist matches hosts, not spellings.
fn same_host(entry: &str, host: &str) -> bool {
    entry
        .trim_start_matches('[')
        .trim_end_matches(']')
        .eq_ignore_ascii_case(host)
}

pub const REFUSED: &str = "The URL points to a link-local or cloud-metadata address.";
pub const PRIVATE_REFUSED: &str = "The URL points to a local or private address; Fetch NZBs from local addresses \
     (network.fetch_allow_private) is off.";
pub const ALLOWLIST_REFUSED: &str = "The host is not on the NZB-fetch allowlist.";

/// The refusal for `ip` under `policy`, if any.
pub fn refusal(ip: IpAddr, allow_private: bool) -> Option<&'static str> {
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
pub struct Guard {
    /// Accept loopback and private answers too. Link-local and metadata stay refused.
    pub allow_private: bool,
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
}
