//! Library scans on media servers (#568). The media is served through FUSE and `WebDAV`, so
//! Plex, Jellyfin and Emby never notice a new import on their own. When an import completes,
//! the [`Notifier`](crate::notifications::Notifier) asks every server in
//! `notifications.media_servers` to rescan, at most once per server per notification window.
//! An import inside a server's window is remembered and gets one follow-up scan when the
//! window ends, so a burst of imports ends in a scan that sees all of them.
//! Best-effort like webhook delivery: a failure is logged and reported as a
//! `media.scan.failed` event, and never touches the import. URLs pass the same SSRF policy
//! as webhooks; the token is sent as a header and never logged or put in a reason.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reqwest::{Client, Method, Url};
use tokio::sync::RwLock;

use crate::config::{ConfigStore, MediaServer, MediaServerKind};
use crate::fetch::{self, Policy};
use crate::notifications::{Throttle, delivery_reason};

/// One request may not hang the scan task.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Added to the wait for a follow-up scan, so the server's window has surely ended.
pub(crate) const FOLLOW_UP_MARGIN: Duration = Duration::from_secs(1);

/// What a request to a media server is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Rescan every library.
    Scan,
    /// Check the URL and token without scanning anything.
    Test,
    /// List the playback sessions that are running now (#792).
    Sessions,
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
        (MediaServerKind::Plex, Purpose::Sessions) => (Method::GET, "status/sessions"),
        (_, Purpose::Sessions) => (Method::GET, "Sessions"),
        (_, Purpose::Scan) => (Method::POST, "Library/Refresh"),
        (_, Purpose::Test) => (Method::GET, "System/Info"),
    };
    let base = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{base}/{path}"));
    url.set_query(None);
    if purpose == Purpose::Sessions && kind != MediaServerKind::Plex {
        url.set_query(Some("ActiveWithinSeconds=60"));
    }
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

/// What one scan round did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Round {
    /// The servers that did not take their scan.
    pub failures: Vec<Failure>,
    /// How long until the next server waiting for a follow-up scan is due; `None` when no
    /// server is waiting.
    pub follow_up: Option<Duration>,
}

/// Asks the configured media servers to rescan.
pub struct MediaScanner {
    strict: Client,
    relaxed: Client,
    config: Arc<RwLock<ConfigStore>>,
    /// Which server last got a scan.
    throttle: Throttle,
    /// Servers that had an import inside their window and are owed a follow-up scan.
    pending: Mutex<HashSet<String>>,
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
            pending: Mutex::new(HashSet::new()),
        })
    }

    /// After an import: scans every configured server that has not had one in the current
    /// window, and owes the others a follow-up scan. Never errors.
    pub async fn scan_all(&self) -> Round {
        self.scan(false).await
    }

    /// When a follow-up is due: scans only the servers that are owed one and are due now.
    pub async fn scan_pending(&self) -> Round {
        self.scan(true).await
    }

    async fn scan(&self, pending_only: bool) -> Round {
        let servers = self
            .config
            .read()
            .await
            .settings()
            .notifications
            .media_servers
            .clone();
        let now = Instant::now();
        let ids: Vec<&str> = servers.iter().map(|s| s.id.as_str()).collect();
        let due = self.plan(&ids, pending_only, now);
        let mut failures = Vec::new();
        for server in servers.iter().filter(|s| due.contains(&s.id.as_str())) {
            if let Err(reason) = self.send(server, Purpose::Scan).await {
                tracing::warn!(server = %label(server), %reason, "media server scan failed");
                failures.push(Failure {
                    server: label(server).to_owned(),
                    reason,
                });
            }
        }
        Round {
            failures,
            follow_up: self.next_follow_up(Instant::now()),
        }
    }

    /// Picks the servers of `ids` to scan at `now` and starts their window. A server that is
    /// not due is owed a follow-up when the import asked (`pending_only` false). With
    /// `pending_only`, only servers already owed one are picked. A server that is no longer
    /// configured is forgotten.
    fn plan<'a>(&self, ids: &[&'a str], pending_only: bool, now: Instant) -> Vec<&'a str> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|id| ids.contains(&id.as_str()));
        let mut due = Vec::new();
        for &id in ids {
            if pending_only && !pending.contains(id) {
                continue;
            }
            if self.throttle.due(id, now) {
                pending.remove(id);
                due.push(id);
            } else if !pending_only {
                pending.insert(id.to_owned());
            }
        }
        due
    }

    /// How long until the first server owed a follow-up scan is due at `now`; `None` when no
    /// server is owed one. A server that is due already gives a zero wait.
    pub(crate) fn next_follow_up(&self, now: Instant) -> Option<Duration> {
        let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending
            .iter()
            .map(|id| self.throttle.remaining(id, now).unwrap_or_default())
            .min()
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
    use crate::notifications::REJECTION_WINDOW;

    async fn scanner() -> MediaScanner {
        let db = infinidysk_db::Db::connect("sqlite::memory:")
            .await
            .expect("db");
        let store = ConfigStore::load(db, std::iter::empty())
            .await
            .expect("store");
        MediaScanner::new(Arc::new(RwLock::new(store))).expect("scanner")
    }

    #[tokio::test]
    async fn an_import_inside_the_window_is_owed_one_follow_up_scan() {
        let scanner = scanner().await;
        let start = Instant::now();
        assert_eq!(scanner.plan(&["plex"], false, start), ["plex"]);
        assert_eq!(scanner.next_follow_up(start), None, "nothing is owed yet");

        let later = start + Duration::from_mins(2);
        assert_eq!(scanner.plan(&["plex"], false, later), Vec::<&str>::new());
        assert_eq!(
            scanner.next_follow_up(later),
            REJECTION_WINDOW.checked_sub(Duration::from_mins(2)),
            "the follow-up waits for the end of the window"
        );
        assert_eq!(
            scanner.plan(&["plex"], true, later),
            Vec::<&str>::new(),
            "a follow-up is not sent before the window ends"
        );

        let end = start + REJECTION_WINDOW + FOLLOW_UP_MARGIN;
        assert_eq!(scanner.plan(&["plex"], true, end), ["plex"]);
        assert_eq!(scanner.next_follow_up(end), None, "the follow-up is paid");
    }

    #[tokio::test]
    async fn a_follow_up_round_scans_only_servers_that_are_owed_one() {
        let scanner = scanner().await;
        let start = Instant::now();
        assert_eq!(scanner.plan(&["plex"], false, start), ["plex"]);
        let later = start + Duration::from_mins(3);
        // Jellyfin is added after Plex's scan: due at once, owed nothing.
        assert_eq!(scanner.plan(&["plex", "jf"], false, later), ["jf"]);
        let end = start + REJECTION_WINDOW + FOLLOW_UP_MARGIN;
        assert_eq!(
            scanner.plan(&["plex", "jf"], true, end),
            ["plex"],
            "Jellyfin had its scan and no import since"
        );
    }

    #[tokio::test]
    async fn a_removed_server_is_owed_nothing() {
        let scanner = scanner().await;
        let start = Instant::now();
        scanner.plan(&["plex"], false, start);
        scanner.plan(&["plex"], false, start + Duration::from_secs(5));
        assert!(scanner.next_follow_up(start).is_some());
        scanner.plan(&[], false, start + Duration::from_secs(6));
        assert_eq!(scanner.next_follow_up(start), None);
    }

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
