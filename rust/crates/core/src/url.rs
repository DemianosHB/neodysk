//! URL checks shared by the settings validator and the SSO client.

use std::net::IpAddr;

/// `https://`, or `http://` to this machine: the only transports SSO uses, for the issuer
/// and for every endpoint discovery names.
#[must_use]
pub fn secure(scheme: &str, host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    scheme == "https"
        || (scheme == "http"
            && (host.eq_ignore_ascii_case("localhost")
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_allows_https_and_loopback_http_only() {
        assert!(secure("https", "auth.example.com"));
        assert!(secure("https", "10.0.0.5"));
        for host in ["localhost", "127.0.0.1", "[::1]"] {
            assert!(secure("http", host), "{host}");
        }
        for host in ["10.0.0.5", "auth.example.com"] {
            assert!(!secure("http", host), "{host}");
        }
        assert!(!secure("ftp", "localhost"));
    }
}
