//! Library scans on media servers (#568). The media is served through FUSE and `WebDAV`, so
//! Plex, Jellyfin and Emby never notice a new import on their own. When an import completes,
//! the [`Notifier`](crate::notifications::Notifier) asks every server in
//! `notifications.media_servers` to rescan, at most once per server per notification window.
//! Best-effort like webhook delivery: a failure is logged and reported as a
//! `media.scan.failed` event, and never touches the import. URLs pass the same SSRF policy
//! as webhooks; the token is sent as a header and never logged or put in a reason.

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{Client, Method, Url};
use tokio::sync::RwLock;

use crate::config::{ConfigStore, MediaServer, MediaServerKind};
use crate::fetch::{self, Policy};
use crate::notifications::{Throttle, delivery_reason};

/// One request may not hang the scan task.
const TIMEOUT: Duration = Duration::from_secs(10);

/// What a request to a media server is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Rescan every library.
    Scan,
    /// Check the URL and token without scanning anything.
    Test,
}

/// A request to one media server, before it is sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Call {
    pub method: Method,
    pub url: Url,
    pub header: &'static str,
    pub value: String,
}

/// The request `kind` expects for `purpose`; `None` when `url` cannot take a path.
pub(crate) fn call(
    kind: MediaServerKind,
    url: &str,
    token: &str,
    purpose: Purpose,
) -> Option<Call> {
    let mut url = Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.cannot_be_a_base() {
        return None;
    }
    let (method, path) = match (kind, purpose) {
        (MediaServerKind::Plex, Purpose::Scan) => (Method::GET, "library/sections/all/refresh"),
        (MediaServerKind::Plex, Purpose::Test) => (Method::GET, "identity"),
        (_, Purpose::Scan) => (Method::POST, "Library/Refresh"),
        (_, Purpose::Test) => (Method::GET, "System/Info"),
    };
    let base = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{base}/{path}"));
    url.set_query(None);
    let (header, value) = match kind {
        MediaServerKind::Plex => ("X-Plex-Token", token.to_owned()),
        MediaServerKind::Jellyfin | MediaServerKind::Emby => {
            ("Authorization", format!("MediaBrowser Token=\"{token}\""))
        }
    };
    Some(Call {
        method,
        url,
        header,
        value,
    })
}

/// A server that did not take a scan: its display name and why, without URL or token.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub server: String,
    pub reason: String,
}

/// Asks the configured media servers to rescan.
pub struct MediaScanner {
    strict: Client,
    relaxed: Client,
    config: Arc<RwLock<ConfigStore>>,
    /// Which server last got a scan.
    throttle: Throttle,
}

impl MediaScanner {
    pub fn new(config: Arc<RwLock<ConfigStore>>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            strict: fetch::webhook_client(&Policy::default())?,
            relaxed: fetch::webhook_client(&Policy {
                allow_private: true,
                ..Policy::default()
            })?,
            config,
            throttle: Throttle::default(),
        })
    }

    /// Scans every configured server that has not had one in the current window and
    /// returns the ones that failed. Never errors.
    pub async fn scan_all(&self) -> Vec<Failure> {
        let servers = self
            .config
            .read()
            .await
            .settings()
            .notifications
            .media_servers
            .clone();
        let mut failures = Vec::new();
        for server in &servers {
            if !self.throttle.due(&server.id, Instant::now()) {
                continue;
            }
            if let Err(reason) = self.send(server, Purpose::Scan).await {
                tracing::warn!(server = %label(server), %reason, "media server scan failed");
                failures.push(Failure {
                    server: label(server).to_owned(),
                    reason,
                });
            }
        }
        failures
    }

    /// Checks one saved server's URL and token without scanning, whatever the throttle says.
    pub async fn test(&self, id: &str) -> Result<(), String> {
        let server = self
            .config
            .read()
            .await
            .settings()
            .notifications
            .media_servers
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| NO_SERVER.to_owned())?;
        self.send(&server, Purpose::Test).await
    }

    async fn send(&self, server: &MediaServer, purpose: Purpose) -> Result<(), String> {
        let call = call(server.kind, &server.url, &server.token.0, purpose)
            .ok_or_else(|| "The media server URL is not valid.".to_owned())?;
        let allow_private = self
            .config
            .read()
            .await
            .settings()
            .network
            .fetch_allow_private;
        fetch::allowed(
            &call.url,
            &Policy {
                allow_private,
                ..Policy::default()
            },
        )?;
        let client = if allow_private {
            &self.relaxed
        } else {
            &self.strict
        };
        let request = client
            .request(call.method, call.url)
            .header(call.header, call.value);
        match tokio::time::timeout(TIMEOUT, request.send()).await {
            Ok(Ok(response)) if response.status().is_success() => Ok(()),
            Ok(Ok(response)) if matches!(response.status().as_u16(), 401 | 403) => {
                Err("The media server refused the token.".to_owned())
            }
            Ok(Ok(response)) => Err(format!("The media server answered {}.", response.status())),
            Ok(Err(error)) => Err(delivery_reason(&error)),
            Err(_) => Err("The media server did not answer within 10 seconds.".to_owned()),
        }
    }
}

/// The error [`MediaScanner::test`] gives for an id that is not configured.
pub const NO_SERVER: &str = "No media server with this id.";

fn label(server: &MediaServer) -> &str {
    if server.name.is_empty() {
        &server.id
    } else {
        &server.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plex_scan_is_a_get_with_the_token_header() {
        let c = call(
            MediaServerKind::Plex,
            "http://plex:32400/",
            "tok",
            Purpose::Scan,
        )
        .expect("valid");
        assert_eq!(c.method, Method::GET);
        assert_eq!(
            c.url.as_str(),
            "http://plex:32400/library/sections/all/refresh"
        );
        assert_eq!((c.header, c.value.as_str()), ("X-Plex-Token", "tok"));
    }

    #[test]
    fn jellyfin_and_emby_scan_post_with_media_browser_auth() {
        for kind in [MediaServerKind::Jellyfin, MediaServerKind::Emby] {
            let c = call(kind, "https://host/jf/", "key", Purpose::Scan).expect("valid");
            assert_eq!(c.method, Method::POST);
            assert_eq!(c.url.as_str(), "https://host/jf/Library/Refresh");
            assert_eq!(
                (c.header, c.value.as_str()),
                ("Authorization", "MediaBrowser Token=\"key\"")
            );
        }
    }

    #[test]
    fn test_requests_do_not_scan() {
        let plex = call(MediaServerKind::Plex, "http://p:1", "t", Purpose::Test).expect("valid");
        assert_eq!((plex.method, plex.url.path()), (Method::GET, "/identity"));
        let jf = call(MediaServerKind::Jellyfin, "http://j:1", "t", Purpose::Test).expect("valid");
        assert_eq!((jf.method, jf.url.path()), (Method::GET, "/System/Info"));
    }

    #[test]
    fn bad_urls_make_no_call() {
        for url in ["", "plex", "ftp://h", "mailto:a@b"] {
            assert!(
                call(MediaServerKind::Plex, url, "t", Purpose::Scan).is_none(),
                "{url}"
            );
        }
    }
}
