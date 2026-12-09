//! Credential values removed from text an operator can read: the support pack, the kept
//! log events and the process log output all pass through here.
//!
//! A query parameter is a credential whatever its entropy: an Arr download URL carries
//! its `apikey` as 32 hex characters, and that key stays valid for the life of the
//! instance.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// What a redacted value is replaced with.
pub const REDACTED: &str = "[REDACTED]";

/// URL query values, URL logins and `Authorization` values.
///
/// Query names match with or without `-` or `_` between their words (`apikey`, `api_key`,
/// `api-key`), since indexers and proxies spell them every way. A value stops at the next
/// `&`, whitespace, quote, `#` or `[`, and at an escape (`\x1b`) so a terminal style reset
/// directly behind a logged value survives.
pub static CREDENTIALS: LazyLock<[(Regex, &str); 3]> = LazyLock::new(|| {
    let re = |p| Regex::new(p).expect("the pattern is a valid literal");
    [
        (
            re(
                r#"(?i)([?&](?:api[-_]?key|access[-_]?token|refresh[-_]?token|client[-_]?secret|secret|token|pass|password|passwd|auth|download[-_]?key|key|sig|signature)=)[^&\s"'#\[\x1b]+"#,
            ),
            "${1}[REDACTED]",
        ),
        (
            re(r#"(?i)\b([a-z][a-z0-9+.-]*://)[^/\s"'@\[]+@"#),
            "${1}[REDACTED]@",
        ),
        (
            re(r"(?i)\b(basic|bearer)\s+[A-Za-z0-9._~+/=-]{8,}"),
            "$1 [REDACTED]",
        ),
    ]
});

/// `text` with every credential [`CREDENTIALS`] matches replaced by [`REDACTED`].
///
/// Borrowed when the text carries no credential, so a log line without one costs nothing.
#[must_use]
pub fn credentials(text: &str) -> Cow<'_, str> {
    let mut text = Cow::Borrowed(text);
    for (re, with) in CREDENTIALS.iter() {
        if let Cow::Owned(owned) = re.replace_all(&text, *with) {
            text = Cow::Owned(owned);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reported leak: a Sonarr download URL whose `apikey` sits below any entropy
    /// threshold, logged by the direct-play fallback on Neodysk v2.5.0.
    #[test]
    fn redacts_an_arr_download_url_apikey() {
        let url =
            "http://host:9696/1/download?apikey=9f2c4e5b7a1d3c8e0f6b2a4d7c9e1f3a&file=episode.mkv";
        assert_eq!(
            credentials(url),
            "http://host:9696/1/download?apikey=[REDACTED]&file=episode.mkv"
        );
        assert!(!credentials(url).contains("9f2c4e5b7a1d3c8e"));
    }

    #[test]
    fn redacts_query_logins_and_authorization_values() {
        assert_eq!(
            credentials(
                "https://h/api?t=search&api-key=abc123&Client_Secret=xyz&sig=s1 \
                 http://u:p@h/x Bearer abcdefghijkl set-cookie=session=abc"
            ),
            "https://h/api?t=search&api-key=[REDACTED]&Client_Secret=[REDACTED]&sig=[REDACTED] \
             http://[REDACTED]@h/x Bearer [REDACTED] set-cookie=session=abc"
        );
    }

    /// A query value at the end of a styled log line keeps the terminal reset behind it.
    #[test]
    fn keeps_an_escape_behind_a_redacted_value() {
        assert_eq!(
            credentials("download?apikey=abc123\u{1b}[0m and more"),
            "download?apikey=[REDACTED]\u{1b}[0m and more"
        );
    }

    #[test]
    fn borrows_text_without_a_credential() {
        assert!(matches!(
            credentials("archive inspection timed out"),
            Cow::Borrowed(_)
        ));
    }
}
