//! RSS 2.0 and Atom feeds of an indexer (#580): fetch, parse and filter. A feed lists the
//! newest releases; the caller decides what to do with them. This module does no queueing
//! and keeps no state.
//!
//! - The download goes through [`infinidysk_http::get_policed`], so the network safety rules
//!   (SSRF policy, redirects, size cap) apply to a feed URL like to any URL a third party
//!   handed us.
//! - The XML is parsed with the same hardened DOM as the Newznab client ([`crate::xml`]): a
//!   DTD is refused and malformed input is an error, never a panic.
//! - Errors never contain the URL, which can carry an API key.

use std::time::Duration;

use infinidysk_http::policy::Policy;
use regex::{Regex, RegexBuilder};
use tokio_util::sync::CancellationToken;

use crate::xml::{self, Element};

/// The largest feed body read.
pub const MAX_FEED_BYTES: u64 = 8 * 1024 * 1024;
/// The most items taken from one feed; a feed lists its newest releases first.
pub const MAX_ITEMS: usize = 2000;
/// Covers DNS, every redirect and the whole body.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Compiled size cap for a filter, so a pattern from the settings cannot eat memory.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Why a feed could not be read. The messages are fixed text: they never carry the URL.
#[derive(Debug, thiserror::Error)]
pub enum FeedError {
    #[error("The feed URL is not an http(s) address.")]
    InvalidUrl,
    #[error("The feed request was refused: {0}")]
    Refused(String),
    #[error("The feed request timed out.")]
    Timeout,
    #[error("The feed request was cancelled.")]
    Cancelled,
    #[error("The feed could not be fetched.")]
    Transport,
    #[error("The feed answered with an error status.")]
    Status,
    #[error("The feed is larger than {MAX_FEED_BYTES} bytes.")]
    TooLarge,
    #[error("The feed is not valid XML (error at byte offset {0}).")]
    Format(u64),
    #[error("The document is neither an RSS nor an Atom feed.")]
    NotAFeed,
}

impl From<infinidysk_http::Error> for FeedError {
    fn from(error: infinidysk_http::Error) -> Self {
        match error {
            infinidysk_http::Error::Refused(reason) => Self::Refused(reason),
            infinidysk_http::Error::Timeout => Self::Timeout,
            infinidysk_http::Error::Cancelled => Self::Cancelled,
            infinidysk_http::Error::TooLarge { .. } => Self::TooLarge,
            _ => Self::Transport,
        }
    }
}

/// One release a feed lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedItem {
    /// RSS `guid` or Atom `id`; the link when the feed sends neither.
    pub guid: String,
    pub title: String,
    /// Where the NZB comes from: the enclosure (or Atom `enclosure` link) when there is one,
    /// otherwise the item link.
    pub url: String,
    /// Unix milliseconds of `pubDate` / `published` / `updated`.
    pub published_ms: Option<i64>,
    /// Bytes, from the enclosure length or the Newznab `size` attribute.
    pub size: Option<u64>,
}

/// Include and exclude patterns of one feed. Matching is case-insensitive and unanchored,
/// against the item title. Empty patterns are off.
#[derive(Clone, Debug)]
pub struct Filter {
    include: Option<Regex>,
    exclude: Option<Regex>,
}

impl Filter {
    /// Compiles both patterns.
    ///
    /// # Errors
    ///
    /// The message of the pattern that does not compile, without the pattern.
    pub fn new(include: &str, exclude: &str) -> Result<Self, String> {
        Ok(Self {
            include: compile(include, "include")?,
            exclude: compile(exclude, "exclude")?,
        })
    }

    /// Whether a release with this title passes: it matches the include pattern (when set)
    /// and does not match the exclude pattern (when set).
    #[must_use]
    pub fn matches(&self, title: &str) -> bool {
        self.include.as_ref().is_none_or(|r| r.is_match(title))
            && !self.exclude.as_ref().is_some_and(|r| r.is_match(title))
    }
}

fn compile(pattern: &str, which: &str) -> Result<Option<Regex>, String> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Ok(None);
    }
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map(Some)
        .map_err(|_| format!("The {which} pattern is not a valid regular expression"))
}

/// Downloads and parses the feed at `url`.
///
/// # Errors
///
/// [`FeedError`]: a refused or failed request, an oversized body, or a body that is not a feed.
pub async fn fetch(
    url: &str,
    user_agent: &str,
    policy: &Policy,
    ct: &CancellationToken,
) -> Result<Vec<FeedItem>, FeedError> {
    // The scheme is case-insensitive, like in the settings validation.
    if !reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
        return Err(FeedError::InvalidUrl);
    }
    let body = infinidysk_http::get_policed(
        &infinidysk_http::PolicedGet {
            url,
            user_agent,
            skip_tls_verification: false,
            proxy: None,
            policy,
            trusted_host: None,
            max_bytes: MAX_FEED_BYTES,
            timeout: TIMEOUT,
            on_refusal: None,
        },
        ct,
    )
    .await?
    .ok_or(FeedError::Status)?;
    parse(&body)
}

/// Parses an RSS 2.0 or Atom document into its items, newest first as the feed lists them.
/// Items without a title or without any link are skipped; a repeated guid keeps its first
/// item.
///
/// # Errors
///
/// [`FeedError::Format`] for malformed XML or a DTD, [`FeedError::NotAFeed`] for other XML.
pub fn parse(body: &[u8]) -> Result<Vec<FeedItem>, FeedError> {
    let root = xml::parse(body).map_err(FeedError::Format)?;
    let entries: Vec<FeedItem> = if root.local.eq_ignore_ascii_case("rss") {
        let channel = named(&root, "channel").ok_or(FeedError::NotAFeed)?;
        named_all(channel, "item").filter_map(rss_item).collect()
    } else if root.local.eq_ignore_ascii_case("feed") {
        named_all(&root, "entry").filter_map(atom_entry).collect()
    } else {
        return Err(FeedError::NotAFeed);
    };
    let mut seen = std::collections::HashSet::new();
    Ok(entries
        .into_iter()
        .filter(|item| seen.insert(item.guid.clone()))
        .take(MAX_ITEMS)
        .collect())
}

/// The item's guid: the feed's own, unless it looks like an address with a query (some feeds
/// use the download link, which can carry the API key), then a hash of the link.
fn guid_of(own: Option<String>, link: &str) -> String {
    match own {
        Some(guid) if !guid.contains('?') => guid,
        _ => link_guid(link),
    }
}

/// The guid of an item whose feed sends none: a hash of its link, never the link itself,
/// because the link can carry the indexer's API key and the guid is shown and sent in paths.
fn link_guid(link: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    Sha256::digest(link.as_bytes())
        .iter()
        .fold(String::from("link:"), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// First child by local name, whatever its namespace (Atom documents declare a default one).
fn named<'a>(el: &'a Element, local: &str) -> Option<&'a Element> {
    el.children.iter().find(|c| c.local == local)
}

fn named_all<'a>(el: &'a Element, local: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
    el.children.iter().filter(move |c| c.local == local)
}

fn text_of(el: &Element, local: &str) -> Option<String> {
    let text = named(el, local)?.text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn size_attr(el: &Element) -> Option<u64> {
    el.newznab_attrs()
        .find(|(name, _)| name.eq_ignore_ascii_case("size"))
        .and_then(|(_, value)| value.trim().parse().ok())
}

fn rss_item(item: &Element) -> Option<FeedItem> {
    let title = text_of(item, "title")?;
    let enclosure = named(item, "enclosure");
    let url = enclosure
        .and_then(|e| e.attr("url"))
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
        .or_else(|| text_of(item, "link"))?;
    let size = size_attr(item).or_else(|| {
        enclosure
            .and_then(|e| e.attr("length"))
            .and_then(|l| l.trim().parse().ok())
            .filter(|&n| n > 0)
    });
    Some(FeedItem {
        guid: guid_of(text_of(item, "guid"), &url),
        title,
        url,
        published_ms: text_of(item, "pubDate")
            .and_then(|d| crate::client::parse_timestamp(&d))
            .map(jiff::Timestamp::as_millisecond),
        size,
    })
}

fn atom_entry(entry: &Element) -> Option<FeedItem> {
    let title = text_of(entry, "title")?;
    let links: Vec<&Element> = named_all(entry, "link").collect();
    let href = |link: &&Element| {
        link.attr("href")
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_owned)
    };
    let enclosure = links.iter().find(|l| l.attr("rel") == Some("enclosure"));
    let url = enclosure
        .and_then(href)
        .or_else(|| {
            links
                .iter()
                .find(|l| matches!(l.attr("rel"), None | Some("alternate")))
                .and_then(href)
        })
        .or_else(|| links.first().and_then(href))?;
    let size = size_attr(entry).or_else(|| {
        enclosure
            .and_then(|e| e.attr("length"))
            .and_then(|l| l.trim().parse().ok())
            .filter(|&n| n > 0)
    });
    let published = text_of(entry, "published").or_else(|| text_of(entry, "updated"));
    Some(FeedItem {
        guid: guid_of(text_of(entry, "id"), &url),
        title,
        url,
        published_ms: published
            .and_then(|d| {
                d.parse::<jiff::Timestamp>()
                    .ok()
                    .or_else(|| crate::client::parse_timestamp(&d))
            })
            .map(jiff::Timestamp::as_millisecond),
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSS: &str = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel><title>t</title>
  <item><title>Release.One</title><guid>g1</guid><link>http://h/details/1</link>
   <pubDate>Mon, 14 Dec 2026 10:00:00 +0000</pubDate>
   <enclosure url="http://h/getnzb/1.nzb" length="1234" type="application/x-nzb"/>
   <newznab:attr name="size" value="5678"/></item>
  <item><title>Release.Two</title><link>http://h/getnzb/2.nzb</link></item>
  <item><title>Release.One again</title><guid>g1</guid><link>http://h/getnzb/9.nzb</link></item>
  <item><link>http://h/no-title</link></item>
 </channel></rss>"#;

    const ATOM: &str = r#"<?xml version="1.0"?>
<feed xmlns="http://www.w3.org/2005/Atom"><title>t</title>
 <entry><title>Atom.One</title><id>urn:1</id>
  <link rel="alternate" href="http://h/details/1"/>
  <link rel="enclosure" href="http://h/getnzb/1.nzb" length="42"/>
  <updated>2026-12-14T10:00:00Z</updated></entry>
 <entry><title>Atom.Two</title><link href="http://h/getnzb/2.nzb"/></entry>
</feed>"#;

    #[test]
    fn rss_items_carry_guid_title_url_date_and_size() {
        let items = parse(RSS.as_bytes()).unwrap();
        assert_eq!(items.len(), 2, "duplicate guid and title-less item dropped");
        assert_eq!(items[0].guid, "g1");
        assert_eq!(items[0].title, "Release.One");
        assert_eq!(items[0].url, "http://h/getnzb/1.nzb");
        assert_eq!(items[0].size, Some(5678), "newznab size wins");
        assert!(items[0].published_ms.is_some());
        assert!(
            items[1].guid.starts_with("link:") && !items[1].guid.contains("getnzb"),
            "a hash of the link, never the link, is the fallback guid"
        );
        assert_eq!(items[1].size, None);
    }

    #[tokio::test]
    async fn the_scheme_check_ignores_case_and_refuses_other_schemes() {
        let (policy, ct) = (Policy::default(), CancellationToken::new());
        let upper = fetch("HTTP://127.0.0.1:9/rss", "t", &policy, &ct).await;
        assert!(
            !matches!(upper, Err(FeedError::InvalidUrl)),
            "an upper-case scheme is a valid address (here the policy refuses the host)"
        );
        let ftp = fetch("ftp://indexer.example/rss", "t", &policy, &ct).await;
        assert!(matches!(ftp, Err(FeedError::InvalidUrl)));
    }

    #[test]
    fn a_guid_that_is_an_address_with_a_query_is_hashed() {
        let feed = r"<rss><channel>
            <item><title>A</title><guid>http://h/getnzb/1.nzb?apikey=SECRET</guid><link>http://h/x</link></item>
            <item><title>B</title><guid>http://h/details/2</guid><link>http://h/y</link></item>
            </channel></rss>";
        let items = parse(feed.as_bytes()).unwrap();
        assert!(items[0].guid.starts_with("link:") && !items[0].guid.contains("SECRET"));
        assert_eq!(items[1].guid, "http://h/details/2", "a plain guid is kept");
    }

    #[test]
    fn atom_entries_use_enclosure_links_and_default_namespace() {
        let items = parse(ATOM.as_bytes()).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].guid, "urn:1");
        assert_eq!(items[0].url, "http://h/getnzb/1.nzb");
        assert_eq!(items[0].size, Some(42));
        assert_eq!(items[0].published_ms, Some(1_797_242_400_000));
        assert_eq!(items[1].url, "http://h/getnzb/2.nzb");
    }

    #[test]
    fn malformed_xml_and_other_documents_are_errors_not_panics() {
        assert!(matches!(
            parse(b"<rss><channel>"),
            Err(FeedError::Format(_))
        ));
        assert!(matches!(parse(b""), Err(FeedError::Format(_))));
        assert!(matches!(
            parse(b"<!DOCTYPE rss [<!ENTITY x \"y\">]><rss/>"),
            Err(FeedError::Format(_))
        ));
        assert!(matches!(parse(b"<html/>"), Err(FeedError::NotAFeed)));
        assert!(matches!(parse(b"<rss/>"), Err(FeedError::NotAFeed)));
    }

    #[test]
    fn filters_include_then_exclude_case_insensitively() {
        let f = Filter::new("2160p|uhd", "sample").unwrap();
        assert!(f.matches("Show.S01.2160P.WEB"));
        assert!(!f.matches("Show.S01.1080p"));
        assert!(!f.matches("Show.S01.2160p.Sample"));
        assert!(Filter::new("", "").unwrap().matches("anything"));
        let err = Filter::new("(", "").unwrap_err();
        assert!(!err.contains('('), "the pattern is not echoed");
    }
}
