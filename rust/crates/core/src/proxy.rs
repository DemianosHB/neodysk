//! Trusted-proxy handling shared by the `WebDAV` read history and the admin login throttle:
//! which peers may name a client through `X-Forwarded-For`, and who that client is.

use std::net::IpAddr;

use http::HeaderMap;

pub use ipnet::IpNet;

/// Longer `X-Forwarded-For` headers are ignored as malformed.
const MAX_FORWARDED_BYTES: usize = 4096;
const MAX_FORWARDED_HOPS: usize = 32;

/// A trusted proxy entry: a CIDR range or a single address.
pub fn parse_proxy(entry: &str) -> Option<IpNet> {
    let entry = entry.trim();
    entry
        .parse::<IpNet>()
        .map(|net| net.trunc())
        .ok()
        .or_else(|| entry.parse::<IpAddr>().ok().map(IpNet::from))
}

/// The client's address, or `None` when it cannot be trusted: an untrusted peer sent
/// proxy headers, or a trusted proxy sent them without a valid `X-Forwarded-For`.
pub fn client_ip(headers: &HeaderMap, peer: IpAddr, trusted: &[IpNet]) -> Option<IpAddr> {
    let peer = peer.to_canonical();
    let proxied = ["x-forwarded-for", "forwarded", "x-real-ip"]
        .iter()
        .any(|h| headers.contains_key(*h));
    if !proxied {
        return Some(peer);
    }
    if trusted.iter().any(|net| net.contains(&peer)) {
        return forwarded(headers, peer, trusted);
    }
    None
}

/// The client a trusted `peer` forwarded for: the rightmost `X-Forwarded-For` hop that is
/// not itself a trusted proxy. `None` when the peer is untrusted or the header is missing
/// or malformed.
pub fn forwarded(headers: &HeaderMap, peer: IpAddr, trusted: &[IpNet]) -> Option<IpAddr> {
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|net| net.contains(ip));
    if !is_trusted(&peer) {
        return None;
    }
    let mut hops = Vec::new();
    let mut bytes = 0;
    for value in &headers.get_all("x-forwarded-for") {
        let value = value.to_str().ok()?;
        bytes += value.len();
        if bytes > MAX_FORWARDED_BYTES {
            return None;
        }
        for hop in value.split(',') {
            hops.push(hop.trim().parse::<IpAddr>().ok()?.to_canonical());
            if hops.len() > MAX_FORWARDED_HOPS {
                return None;
            }
        }
    }
    let mut client = None;
    for hop in hops.into_iter().rev() {
        client = Some(hop);
        if !is_trusted(&hop) {
            break;
        }
    }
    client
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn proxies_parse_and_only_trusted_peers_name_a_client() {
        let trusted: Vec<IpNet> = ["10.0.0.0/8", "fd00::1"]
            .iter()
            .filter_map(|p| parse_proxy(p))
            .collect();
        assert_eq!(parse_proxy("10.1.2.3/8"), parse_proxy("10.0.0.0/8"));
        assert_eq!(parse_proxy("nope"), None);
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        let long = "1.1.1.1,".repeat(MAX_FORWARDED_HOPS) + "1.1.1.1";
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_str(&long).unwrap());
        assert_eq!(forwarded(&h, "10.0.0.2".parse().unwrap(), &trusted), None);

        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(client_ip(&HeaderMap::new(), peer, &trusted), Some(peer));
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", HeaderValue::from_static("127.0.0.1"));
        assert_eq!(client_ip(&h, peer, &trusted), None, "untrusted proxy");
        let proxy = "10.0.0.2".parse().unwrap();
        assert_eq!(client_ip(&HeaderMap::new(), proxy, &trusted), Some(proxy));
        assert_eq!(client_ip(&h, proxy, &trusted), None, "no X-Forwarded-For");
        h.insert("x-forwarded-for", HeaderValue::from_static("192.168.1.5"));
        assert_eq!(client_ip(&h, proxy, &trusted), ip("192.168.1.5"));
    }
}
