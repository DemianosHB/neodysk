//! Library scans on media servers (#568, #801). The media is served through FUSE and
//! `WebDAV`, so Plex, Jellyfin and Emby never notice a new import on their own. When an
//! import completes, the [`Notifier`](crate::notifications::Notifier) asks every server in
//! `notifications.media_servers` to rescan, at most once per server per window.
//!
//! A server has a [`ScanMode`]. `full` rescans every library, once per 10 minutes, after a
//! queue import. `paths` scans only the folders an Arr imported into (and the folder we handed
//! off), once per 30 seconds: Plex gets the refresh of the section holding the folder, Jellyfin
//! and Emby a `Media/Updated` for it. A Plex folder that no section holds falls back to one
//! full refresh, and so do more than [`MAX_FOLDERS`] folders at once.
//!
//! An import inside a server's window is remembered and gets one follow-up scan when the
//! window ends, so a burst of imports ends in a scan that sees all of them.
//! Best-effort like webhook delivery: a failure is logged and reported as a
//! `media.scan.failed` event, and never touches the import. URLs pass the same SSRF policy
//! as webhooks; the token is sent as a header and never logged or put in a reason.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reqwest::{Client, Method, Url};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::config::{ConfigStore, MediaServer, MediaServerKind, PathMap, ScanMode};
use crate::fetch::{self, Policy};
use crate::notifications::{REJECTION_WINDOW, Throttle, delivery_reason};

/// One request may not hang the scan task.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Added to the wait for a follow-up scan, so the server's window has surely ended.
pub(crate) const FOLLOW_UP_MARGIN: Duration = Duration::from_secs(1);
/// How long a `paths` server waits between scans: long enough to batch the files of one
/// import, short enough that the item shows up while you are still looking for it.
pub(crate) const PATH_WINDOW: Duration = Duration::from_secs(30);
/// More folders than this at once become one full scan: it is cheaper than that many requests.
pub(crate) const MAX_FOLDERS: usize = 20;
/// Folders noted before the next round looks at them; the oldest are kept.
const MAX_NOTED: usize = 1000;
/// Plex's section list changes rarely, so one lookup serves the folders of ten minutes.
const SECTIONS_TTL: Duration = Duration::from_mins(10);
/// A section list is a few KB; this only stops a server that never ends its answer.
const SECTIONS_MAX_BYTES: u64 = 1 << 20;

/// What asks for a scan round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// A queue import completed: `full` servers scan, `paths` servers scan what was noted.
    Import,
    /// A folder was noted: only `paths` servers scan it.
    Paths,
    /// A window ended: servers owed a scan get it.
    FollowUp,
}

/// What a request to a media server is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose<'a> {
    /// Rescan every library.
    Scan,
    /// Check the URL and token without scanning anything.
    Test,
    /// List the playback sessions that are running now (#792).
    Sessions,
    /// Plex only: list the library sections and the folders they hold.
    Sections,
    /// Rescan one folder. Plex needs the id of the section that holds it.
    Folder {
        path: &'a str,
        section: Option<&'a str>,
    },
}

/// A request to one media server, before it is sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Call {
    pub method: Method,
    pub url: Url,
    pub header: &'static str,
    pub value: String,
    /// A JSON body, for the requests that carry one.
    pub body: Option<String>,
}

/// The request `kind` expects for `purpose`; `None` when `url` cannot take a path, or when
/// `purpose` is not one the kind knows (a Plex folder without a section).
pub(crate) fn call(
    kind: MediaServerKind,
    url: &str,
    token: &str,
    purpose: Purpose<'_>,
) -> Option<Call> {
    let mut url = Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.cannot_be_a_base() {
        return None;
    }
    let plex = kind == MediaServerKind::Plex;
    let mut body = None;
    let mut query = None;
    let (method, path) = match (plex, purpose) {
        (true, Purpose::Scan) => (Method::GET, "library/sections/all/refresh".to_owned()),
        (true, Purpose::Test) => (Method::GET, "identity".to_owned()),
        (true, Purpose::Sessions) => (Method::GET, "status/sessions".to_owned()),
        (false, Purpose::Sessions) => (Method::GET, "Sessions".to_owned()),
        (true, Purpose::Sections) => (Method::GET, "library/sections".to_owned()),
        (true, Purpose::Folder { path, section }) => {
            query = Some(path);
            (
                Method::GET,
                format!("library/sections/{}/refresh", section?),
            )
        }
        (false, Purpose::Scan) => (Method::POST, "Library/Refresh".to_owned()),
        (false, Purpose::Test) => (Method::GET, "System/Info".to_owned()),
        (false, Purpose::Sections) => return None,
        (false, Purpose::Folder { path, .. }) => {
            body = Some(
                serde_json::json!({ "Updates": [{ "Path": path, "UpdateType": "Created" }] })
                    .to_string(),
            );
            (Method::POST, "Library/Media/Updated".to_owned())
        }
    };
    let base = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{base}/{path}"));
    url.set_query(None);
    if let Some(path) = query {
        url.query_pairs_mut().append_pair("path", path);
    }
    if purpose == Purpose::Sessions && !plex {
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
        body,
    })
}

/// `path` as a media server sees it: the longest `from` of `map` that is a folder prefix of
/// `path` is replaced by its `to`. A path no entry matches stays as it is.
pub(crate) fn map_path(map: &[PathMap], path: &str) -> String {
    let best = map
        .iter()
        .filter(|m| !m.from.trim().is_empty())
        .filter_map(|m| {
            let from = m.from.trim().trim_end_matches('/');
            let rest = path.strip_prefix(from)?;
            (rest.is_empty() || rest.starts_with('/')).then_some((from.len(), m, rest))
        })
        .max_by_key(|(len, ..)| *len);
    match best {
        Some((_, m, rest)) => format!("{}{rest}", m.to.trim().trim_end_matches('/')),
        None => path.to_owned(),
    }
}

/// One Plex library section: its key and the folders it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Section {
    pub key: String,
    pub folders: Vec<String>,
}

/// The sections of a Plex `GET /library/sections` answer in JSON; empty for anything else.
pub(crate) fn parse_sections(body: &[u8]) -> Vec<Section> {
    let Ok(root) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let Some(dirs) = root["MediaContainer"]["Directory"].as_array() else {
        return Vec::new();
    };
    dirs.iter()
        .filter_map(|d| {
            let key = d["key"].as_str()?.to_owned();
            let folders = d["Location"]
                .as_array()?
                .iter()
                .filter_map(|l| Some(l["path"].as_str()?.trim_end_matches('/').to_owned()))
                .collect();
            Some(Section { key, folders })
        })
        .collect()
}

/// The key of the section whose folder holds `path`; the deepest folder wins.
pub(crate) fn section_for<'a>(sections: &'a [Section], path: &str) -> Option<&'a str> {
    sections
        .iter()
        .flat_map(|s| s.folders.iter().map(move |f| (f, s)))
        .filter(|(f, _)| {
            path.strip_prefix(f.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
        .max_by_key(|(f, _)| f.len())
        .map(|(_, s)| s.key.as_str())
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

/// A server that may be scanned now, and how long its window is.
type Want<'a> = (&'a str, Duration);

/// A Plex section list and when it was read.
type CachedSections = (Instant, Arc<Vec<Section>>);

/// Asks the configured media servers to rescan.
pub struct MediaScanner {
    strict: Client,
    relaxed: Client,
    config: Arc<RwLock<ConfigStore>>,
    /// Which server last got a scan.
    throttle: Throttle,
    /// Servers that had an import inside their window and are owed a follow-up scan, with
    /// the length of that window.
    pending: Mutex<HashMap<String, Duration>>,
    /// Folders noted since the last round, as we see them.
    inbox: Mutex<BTreeSet<String>>,
    /// Folders each `paths` server is owed, as it sees them.
    folders: Mutex<HashMap<String, BTreeSet<String>>>,
    /// Plex section lists by server id.
    sections: Mutex<HashMap<String, CachedSections>>,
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
            pending: Mutex::new(HashMap::new()),
            inbox: Mutex::new(BTreeSet::new()),
            folders: Mutex::new(HashMap::new()),
            sections: Mutex::new(HashMap::new()),
        })
    }

    /// Notes a folder a media server should look at, as we see its path. The next round hands
    /// it to every server in `paths` mode.
    pub fn note_path(&self, path: &str) {
        let path = path.trim().trim_end_matches('/');
        if path.is_empty() {
            return;
        }
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if inbox.len() < MAX_NOTED {
            inbox.insert(path.to_owned());
        }
    }

    /// Runs one scan round: scans the servers `trigger` makes due and owes the others a
    /// follow-up. Never errors.
    pub async fn scan(&self, trigger: Trigger) -> Round {
        let servers = self
            .config
            .read()
            .await
            .settings()
            .notifications
            .media_servers
            .clone();
        let ids: Vec<&str> = servers.iter().map(|s| s.id.as_str()).collect();
        self.forget_removed(&ids);
        self.distribute(&servers);
        let wants: Vec<Want<'_>> = servers
            .iter()
            .filter(|s| self.wants(s, trigger))
            .map(|s| (s.id.as_str(), window(s)))
            .collect();
        let due = self.plan(&wants, trigger == Trigger::FollowUp, Instant::now());
        let mut failures = Vec::new();
        for server in servers.iter().filter(|s| due.contains(&s.id.as_str())) {
            if let Err(reason) = self.scan_server(server).await {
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

    /// Whether `trigger` asks `server` for a scan.
    fn wants(&self, server: &MediaServer, trigger: Trigger) -> bool {
        match trigger {
            Trigger::FollowUp => self
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&server.id),
            Trigger::Import if server.scan_mode == ScanMode::Full => true,
            Trigger::Import | Trigger::Paths => {
                server.scan_mode == ScanMode::Paths && self.owed_folders(&server.id) > 0
            }
        }
    }

    fn owed_folders(&self, id: &str) -> usize {
        self.folders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .map_or(0, BTreeSet::len)
    }

    /// Hands the noted folders to every server in `paths` mode, as that server sees them. A
    /// server that is not due keeps them for its follow-up.
    fn distribute(&self, servers: &[MediaServer]) {
        let noted = {
            let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *inbox)
        };
        if noted.is_empty() {
            return;
        }
        let mut folders = self.folders.lock().unwrap_or_else(PoisonError::into_inner);
        for server in servers.iter().filter(|s| s.scan_mode == ScanMode::Paths) {
            let owed = folders.entry(server.id.clone()).or_default();
            for path in &noted {
                // One more than the limit is enough to know the limit is passed.
                if owed.len() <= MAX_FOLDERS {
                    owed.insert(map_path(&server.path_map, path));
                }
            }
        }
        drop(folders);
    }

    /// Forgets what is owed to servers that are no longer configured.
    fn forget_removed(&self, ids: &[&str]) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id, _| ids.contains(&id.as_str()));
        self.folders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id, _| ids.contains(&id.as_str()));
        self.sections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id, _| ids.contains(&id.as_str()));
    }

    /// Picks the servers of `wants` to scan at `now` and starts their window. A server that
    /// is not due is owed a follow-up, unless `pending_only` (it already is).
    fn plan<'a>(&self, wants: &[Want<'a>], pending_only: bool, now: Instant) -> Vec<&'a str> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let mut due = Vec::new();
        for &(id, window) in wants {
            if self.throttle.due_within(id, now, window) {
                pending.remove(id);
                due.push(id);
            } else if !pending_only {
                pending.insert(id.to_owned(), window);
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
            .map(|(id, window)| {
                self.throttle
                    .remaining(id, now, *window)
                    .unwrap_or_default()
            })
            .min()
    }

    /// Scans `server` the way its mode says.
    async fn scan_server(&self, server: &MediaServer) -> Result<(), String> {
        if server.scan_mode == ScanMode::Full {
            return self.send(server, Purpose::Scan).await;
        }
        let owed = self
            .folders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&server.id)
            .unwrap_or_default();
        if owed.is_empty() {
            return Ok(());
        }
        if owed.len() > MAX_FOLDERS {
            return self.send(server, Purpose::Scan).await;
        }
        let sections = if server.kind == MediaServerKind::Plex {
            self.plex_sections(server).await?
        } else {
            Arc::default()
        };
        let mut full = false;
        for path in &owed {
            let section = section_for(&sections, path);
            if server.kind == MediaServerKind::Plex && section.is_none() {
                // No library holds the folder, or the server path map is missing: look at
                // everything rather than miss the import.
                full = true;
                continue;
            }
            self.send(server, Purpose::Folder { path, section }).await?;
        }
        if full {
            self.send(server, Purpose::Scan).await?;
        }
        Ok(())
    }

    /// The sections of a Plex server, from the cache while it is fresh.
    async fn plex_sections(&self, server: &MediaServer) -> Result<Arc<Vec<Section>>, String> {
        let cached = self
            .sections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&server.id)
            .filter(|(at, _)| at.elapsed() < SECTIONS_TTL)
            .map(|(_, sections)| Arc::clone(sections));
        if let Some(sections) = cached {
            return Ok(sections);
        }
        let response = self.execute(server, Purpose::Sections).await?;
        let body = infinidysk_http::read_bounded(response, SECTIONS_MAX_BYTES)
            .await
            .map_err(|_| "The media server's library list could not be read.".to_owned())?;
        let sections = Arc::new(parse_sections(&body));
        self.sections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(server.id.clone(), (Instant::now(), Arc::clone(&sections)));
        Ok(sections)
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

    async fn send(&self, server: &MediaServer, purpose: Purpose<'_>) -> Result<(), String> {
        self.execute(server, purpose).await.map(drop)
    }

    /// Sends the request for `purpose`; a refusal or an error status is the `Err`.
    async fn execute(
        &self,
        server: &MediaServer,
        purpose: Purpose<'_>,
    ) -> Result<reqwest::Response, String> {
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
        let mut request = client
            .request(call.method, call.url)
            .header(call.header, call.value);
        if server.kind == MediaServerKind::Plex && purpose == Purpose::Sections {
            request = request.header("Accept", "application/json");
        }
        if let Some(body) = call.body {
            request = request
                .header("Content-Type", "application/json")
                .body(body);
        }
        match tokio::time::timeout(TIMEOUT, request.send()).await {
            Ok(Ok(response)) if response.status().is_success() => Ok(response),
            Ok(Ok(response)) if matches!(response.status().as_u16(), 401 | 403) => {
                Err("The media server refused the token.".to_owned())
            }
            Ok(Ok(response)) => Err(format!("The media server answered {}.", response.status())),
            Ok(Err(error)) => Err(delivery_reason(&error)),
            Err(_) => Err("The media server did not answer within 10 seconds.".to_owned()),
        }
    }
}

/// How long `server` waits between scans.
fn window(server: &MediaServer) -> Duration {
    match server.scan_mode {
        ScanMode::Full => REJECTION_WINDOW,
        ScanMode::Paths => PATH_WINDOW,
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

    fn full(id: &str) -> Want<'_> {
        (id, REJECTION_WINDOW)
    }

    fn server(
        id: &str,
        kind: MediaServerKind,
        mode: ScanMode,
        map: &[(&str, &str)],
    ) -> MediaServer {
        MediaServer {
            id: id.to_owned(),
            kind,
            scan_mode: mode,
            path_map: map
                .iter()
                .map(|&(from, to)| PathMap {
                    from: from.to_owned(),
                    to: to.to_owned(),
                })
                .collect(),
            ..MediaServer::default()
        }
    }

    #[tokio::test]
    async fn an_import_inside_the_window_is_owed_one_follow_up_scan() {
        let scanner = scanner().await;
        let start = Instant::now();
        assert_eq!(scanner.plan(&[full("plex")], false, start), ["plex"]);
        assert_eq!(scanner.next_follow_up(start), None, "nothing is owed yet");

        let later = start + Duration::from_mins(2);
        assert_eq!(
            scanner.plan(&[full("plex")], false, later),
            Vec::<&str>::new()
        );
        assert_eq!(
            scanner.next_follow_up(later),
            REJECTION_WINDOW.checked_sub(Duration::from_mins(2)),
            "the follow-up waits for the end of the window"
        );
        assert_eq!(
            scanner.plan(&[full("plex")], true, later),
            Vec::<&str>::new(),
            "a follow-up is not sent before the window ends"
        );

        let end = start + REJECTION_WINDOW + FOLLOW_UP_MARGIN;
        assert_eq!(scanner.plan(&[full("plex")], true, end), ["plex"]);
        assert_eq!(scanner.next_follow_up(end), None, "the follow-up is paid");
    }

    #[tokio::test]
    async fn a_follow_up_round_scans_only_servers_that_are_owed_one() {
        let scanner = scanner().await;
        let start = Instant::now();
        assert_eq!(scanner.plan(&[full("plex")], false, start), ["plex"]);
        let later = start + Duration::from_mins(3);
        // Jellyfin is added after Plex's scan: due at once, owed nothing.
        assert_eq!(
            scanner.plan(&[full("plex"), full("jf")], false, later),
            ["jf"]
        );
        let end = start + REJECTION_WINDOW + FOLLOW_UP_MARGIN;
        let owed: Vec<_> = scanner.pending.lock().unwrap().keys().cloned().collect();
        assert_eq!(owed, ["plex"], "Jellyfin had its scan and no import since");
        assert_eq!(scanner.plan(&[full("plex")], true, end), ["plex"]);
    }

    #[tokio::test]
    async fn a_removed_server_is_owed_nothing() {
        let scanner = scanner().await;
        let start = Instant::now();
        scanner.plan(&[full("plex")], false, start);
        scanner.plan(&[full("plex")], false, start + Duration::from_secs(5));
        assert!(scanner.next_follow_up(start).is_some());
        scanner.forget_removed(&[]);
        assert_eq!(scanner.next_follow_up(start), None);
    }

    #[tokio::test]
    async fn a_paths_server_has_a_short_window() {
        let scanner = scanner().await;
        let start = Instant::now();
        let paths = [("jf", PATH_WINDOW)];
        assert_eq!(scanner.plan(&paths, false, start), ["jf"]);
        let soon = start + Duration::from_secs(10);
        assert_eq!(scanner.plan(&paths, false, soon), Vec::<&str>::new());
        assert_eq!(
            scanner.next_follow_up(soon),
            PATH_WINDOW.checked_sub(Duration::from_secs(10)),
            "the follow-up is due in seconds, not minutes"
        );
        let end = start + PATH_WINDOW + FOLLOW_UP_MARGIN;
        assert_eq!(scanner.plan(&paths, true, end), ["jf"]);
    }

    #[tokio::test]
    async fn noted_folders_reach_only_paths_servers_as_they_see_them() {
        let scanner = scanner().await;
        let servers = [
            server("full", MediaServerKind::Plex, ScanMode::Full, &[]),
            server(
                "jf",
                MediaServerKind::Jellyfin,
                ScanMode::Paths,
                &[("/data/media", "/media")],
            ),
        ];
        scanner.note_path("/data/media/tv/Show/Season 01/");
        scanner.note_path("/elsewhere/movies");
        scanner.note_path("  ");
        scanner.distribute(&servers);
        let (full_owed, jf) = {
            let owed = scanner.folders.lock().unwrap();
            (
                owed.contains_key("full"),
                owed["jf"].iter().cloned().collect::<Vec<_>>(),
            )
        };
        assert!(!full_owed, "a full server scans everything");
        assert_eq!(jf, ["/elsewhere/movies", "/media/tv/Show/Season 01"]);
        let drained = scanner.inbox.lock().unwrap().is_empty();
        assert!(drained, "the inbox is drained");
    }

    #[tokio::test]
    async fn a_flood_of_folders_is_kept_small_but_over_the_limit() {
        let scanner = scanner().await;
        let servers = [server(
            "jf",
            MediaServerKind::Jellyfin,
            ScanMode::Paths,
            &[],
        )];
        for n in 0..200 {
            scanner.note_path(&format!("/data/tv/{n}"));
        }
        scanner.distribute(&servers);
        let owed = scanner.owed_folders("jf");
        assert!(owed > MAX_FOLDERS, "enough to know a full scan is cheaper");
        assert!(owed <= MAX_FOLDERS + 1, "and no more than that is kept");
    }

    #[tokio::test]
    async fn only_servers_with_something_to_scan_want_a_round() {
        let scanner = scanner().await;
        let jf = server("jf", MediaServerKind::Jellyfin, ScanMode::Paths, &[]);
        let full_server = server("p", MediaServerKind::Plex, ScanMode::Full, &[]);
        assert!(!scanner.wants(&jf, Trigger::Import), "no folder, no scan");
        assert!(scanner.wants(&full_server, Trigger::Import));
        assert!(
            !scanner.wants(&full_server, Trigger::Paths),
            "an Arr import does not trigger a full scan"
        );
        scanner.note_path("/data/tv/a");
        scanner.distribute(std::slice::from_ref(&jf));
        assert!(scanner.wants(&jf, Trigger::Paths));
        assert!(scanner.wants(&jf, Trigger::Import));
        assert!(
            !scanner.wants(&jf, Trigger::FollowUp),
            "not owed a follow-up yet"
        );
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

    #[test]
    fn plex_folder_scan_refreshes_its_section_with_the_encoded_path() {
        let c = call(
            MediaServerKind::Plex,
            "http://plex:32400/",
            "tok",
            Purpose::Folder {
                path: "/media/tv/A & B/Season 01",
                section: Some("2"),
            },
        )
        .expect("valid");
        assert_eq!(c.method, Method::GET);
        assert_eq!(c.url.path(), "/library/sections/2/refresh");
        assert_eq!(
            c.url.query(),
            Some("path=%2Fmedia%2Ftv%2FA+%26+B%2FSeason+01")
        );
        assert_eq!(c.body, None);
        assert!(
            call(
                MediaServerKind::Plex,
                "http://plex:32400",
                "tok",
                Purpose::Folder {
                    path: "/x",
                    section: None
                }
            )
            .is_none(),
            "Plex needs the section"
        );
    }

    #[test]
    fn jellyfin_and_emby_folder_scan_post_the_updated_path() {
        for kind in [MediaServerKind::Jellyfin, MediaServerKind::Emby] {
            let c = call(
                kind,
                "http://jf:8096/",
                "key",
                Purpose::Folder {
                    path: "/media/tv/Show",
                    section: None,
                },
            )
            .expect("valid");
            assert_eq!(
                (c.method, c.url.path()),
                (Method::POST, "/Library/Media/Updated")
            );
            let body: Value = serde_json::from_str(c.body.as_deref().expect("body")).expect("json");
            assert_eq!(
                body,
                serde_json::json!({"Updates":[{"Path":"/media/tv/Show","UpdateType":"Created"}]})
            );
        }
    }

    #[test]
    fn the_longest_matching_prefix_maps_a_path() {
        let map = |pairs: &[(&str, &str)]| -> Vec<PathMap> {
            pairs
                .iter()
                .map(|&(from, to)| PathMap {
                    from: from.to_owned(),
                    to: to.to_owned(),
                })
                .collect()
        };
        let m = map(&[("/data", "/mnt"), ("/data/media/", "/media/")]);
        assert_eq!(map_path(&m, "/data/media/tv/x"), "/media/tv/x");
        assert_eq!(map_path(&m, "/data/other"), "/mnt/other");
        assert_eq!(map_path(&m, "/data/media"), "/media");
        assert_eq!(
            map_path(&m, "/database/x"),
            "/database/x",
            "a prefix must end at a folder"
        );
        assert_eq!(map_path(&[], "/a/b"), "/a/b");
        assert_eq!(
            map_path(&map(&[("", "/x")]), "/a"),
            "/a",
            "a blank prefix is ignored"
        );
    }

    #[test]
    fn plex_sections_are_read_and_matched_by_the_deepest_folder() {
        let body = br#"{"MediaContainer":{"Directory":[
            {"key":"1","Location":[{"id":1,"path":"/media/tv"}]},
            {"key":"2","Location":[{"path":"/media/movies/"},{"path":"/media/tv/kids"}]},
            {"title":"no key or folders"}
        ]}}"#;
        let sections = parse_sections(body);
        assert_eq!(sections.len(), 2);
        assert_eq!(section_for(&sections, "/media/tv/Show"), Some("1"));
        assert_eq!(section_for(&sections, "/media/tv/kids/Show"), Some("2"));
        assert_eq!(section_for(&sections, "/media/movies"), Some("2"));
        assert_eq!(section_for(&sections, "/media/tvx/Show"), None);
        assert_eq!(section_for(&sections, "/other"), None);
        assert_eq!(parse_sections(b"<html>"), Vec::<Section>::new());
        assert_eq!(parse_sections(b"{}"), Vec::<Section>::new());
    }
}
