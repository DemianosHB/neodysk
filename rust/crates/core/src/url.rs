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

/// Why a `network.url_base` is refused, as a sentence for the settings error.
pub const URL_BASE_RULE: &str = "The URL base must start and end with a slash, like /neodysk/, \
     and hold only letters, digits, dots, dashes, underscores and tildes between slashes";

/// Checks a `network.url_base`: `/`, or `/name/` and deeper, each segment of unreserved
/// URL characters (RFC 3986), never empty, `.` or `..`.
///
/// # Errors
///
/// [`URL_BASE_RULE`] when `base` breaks the shape.
pub fn check_base(base: &str) -> Result<(), &'static str> {
    if base == "/" {
        return Ok(());
    }
    let inner = base
        .strip_prefix('/')
        .and_then(|b| b.strip_suffix('/'))
        .ok_or(URL_BASE_RULE)?;
    let ok = inner.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    });
    if ok { Ok(()) } else { Err(URL_BASE_RULE) }
}

/// The base without its trailing slash, the form that is prefixed to a path that starts
/// with a slash: `/neodysk/` gives `/neodysk`, `/` gives the empty string.
#[must_use]
pub fn base_path(base: &str) -> &str {
    base.trim_end_matches('/')
}

/// The URL base a request came in under, put on the request by the binary's outermost
/// layer once it stripped the prefix. Holds [`base_path`]'s form; empty at the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlBase(pub String);

/// `address` (a public URL, without a trailing slash) with `base` below it, unless the
/// address already ends in it, so a public URL that names the subfolder keeps working.
#[must_use]
pub fn with_base(address: &str, base: &str) -> String {
    let address = address.trim_end_matches('/');
    let prefix = base_path(base);
    if prefix.is_empty() || address.is_empty() || address.ends_with(prefix) {
        address.to_owned()
    } else {
        format!("{address}{prefix}")
    }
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
    #[test]
    fn a_url_base_is_a_slash_or_slash_delimited_safe_segments() {
        for ok in ["/", "/neodysk/", "/a/b/", "/a.b-c_d~/"] {
            assert!(check_base(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "neodysk", "/neodysk", "neodysk/", "//", "/a//b/", "/../", "/./", "/a/../",
            "/a b/", "/a?b/", "/a#b/", "/a%2fb/", "/\u{e4}/",
        ] {
            assert!(check_base(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_base_path_drops_the_trailing_slash_and_joins_once() {
        assert_eq!(base_path("/"), "");
        assert_eq!(base_path("/neodysk/"), "/neodysk");
        assert_eq!(
            with_base("https://h.example", "/neodysk/"),
            "https://h.example/neodysk"
        );
        assert_eq!(
            with_base("https://h.example/", "/neodysk/"),
            "https://h.example/neodysk"
        );
        assert_eq!(
            with_base("https://h.example/neodysk", "/neodysk/"),
            "https://h.example/neodysk"
        );
        assert_eq!(with_base("https://h.example", "/"), "https://h.example");
        assert_eq!(with_base("", "/neodysk/"), "");
    }
}
