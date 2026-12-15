//! Playback sessions of the media servers (#792). A read session says which program reads
//! which file at which offset; only Plex, Jellyfin and Emby know who is watching, whether it
//! is paused and where the viewer is. This asks each configured server for its sessions when
//! the UI asks, and at most once per [`TTL`] however many pages ask, so an install nobody
//! looks at sends no traffic. A server that is down or refuses the token is reported as
//! unknown and never raises a notification. URLs pass the same SSRF policy as scans; the
//! token is sent as a header and never logged or put in a reason.

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};
use utoipa::ToSchema;

use crate::config::{ConfigStore, MediaServer, MediaServerKind};
use crate::fetch::{self, Policy};
use crate::media_scan::{Purpose, call};
use crate::notifications::delivery_reason;

/// A fetched answer is reused for this long.
const TTL: Duration = Duration::from_secs(10);
/// One request may not hang the page.
const TIMEOUT: Duration = Duration::from_secs(10);
/// An answer larger than this is refused.
const MAX_BODY: usize = 4 << 20;
/// At most this many sessions per server are kept.
const MAX_SESSIONS: usize = 50;

/// What the viewer's player is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum PlayState {
    Playing,
    Paused,
    Buffering,
}

/// One playback session as the media server reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playing {
    /// The server's own session id.
    pub id: String,
    pub state: PlayState,
    pub user: String,
    pub device: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// The file as the media server sees it.
    pub path: Option<String>,
}

/// A playback session of a configured server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub server_id: String,
    pub server: String,
    pub playing: Playing,
}

/// A server that could not be asked: its name and why, without URL or token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unknown {
    pub server_id: String,
    pub server: String,
    pub reason: String,
}

/// Everything the configured servers report now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub sessions: Vec<Session>,
    pub unknown: Vec<Unknown>,
}

/// Asks the configured media servers who is watching.
pub struct Playback {
    strict: Client,
    relaxed: Client,
    config: Arc<RwLock<ConfigStore>>,
    cache: Mutex<Option<(Instant, Snapshot)>>,
}

impl Playback {
    pub fn new(config: Arc<RwLock<ConfigStore>>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            strict: fetch::webhook_client(&Policy::default())?,
            relaxed: fetch::webhook_client(&Policy {
                allow_private: true,
                ..Policy::default()
            })?,
            config,
            cache: Mutex::new(None),
        })
    }

    /// The sessions now; a recent answer is reused. With no server configured it is empty
    /// and nothing is sent.
    pub async fn snapshot(&self) -> Snapshot {
        let mut cache = self.cache.lock().await;
        if let Some((at, snapshot)) = cache.as_ref()
            && at.elapsed() < TTL
        {
            return snapshot.clone();
        }
        let servers = self
            .config
            .read()
            .await
            .settings()
            .notifications
            .media_servers
            .clone();
        // All servers at once: a slow one delays the answer by its own timeout, not by the sum.
        let answers = futures_util::future::join_all(servers.iter().map(|s| self.fetch(s))).await;
        let previous = cache
            .as_ref()
            .map_or_else(Vec::new, |(_, s)| s.unknown.clone());
        let mut snapshot = Snapshot::default();
        for (server, answer) in servers.iter().zip(answers) {
            let name = label(server).to_owned();
            match answer {
                Ok(list) => snapshot
                    .sessions
                    .extend(list.into_iter().map(|playing| Session {
                        server_id: server.id.clone(),
                        server: name.clone(),
                        playing,
                    })),
                Err(reason) => {
                    // A persistent failure is logged once, not on every refresh.
                    if !previous
                        .iter()
                        .any(|u| u.server_id == server.id && u.reason == reason)
                    {
                        tracing::warn!(server = %name, %reason, "media server sessions unavailable");
                    }
                    snapshot.unknown.push(Unknown {
                        server_id: server.id.clone(),
                        server: name,
                        reason,
                    });
                }
            }
        }
        *cache = Some((Instant::now(), snapshot.clone()));
        snapshot
    }

    async fn fetch(&self, server: &MediaServer) -> Result<Vec<Playing>, String> {
        let call = call(server.kind, &server.url, &server.token.0, Purpose::Sessions)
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
            .header(call.header, call.value)
            .header("Accept", "application/json");
        // The body is read in chunks and refused past `MAX_BODY`, never buffered whole.
        let answer = async {
            let mut response = request.send().await.map_err(|e| delivery_reason(&e))?;
            let status = response.status();
            if matches!(status.as_u16(), 401 | 403) {
                return Err("The media server refused the token.".to_owned());
            }
            if !status.is_success() {
                return Err(format!("The media server answered {status}."));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| delivery_reason(&e))? {
                if bytes.len() + chunk.len() > MAX_BODY {
                    return Err("The media server's answer is too large.".to_owned());
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(bytes)
        };
        let bytes = tokio::time::timeout(TIMEOUT, answer)
            .await
            .map_err(|_| "The media server did not answer within 10 seconds.".to_owned())??;
        let json: Value = serde_json::from_slice(&bytes)
            .map_err(|_| "The media server did not answer with JSON.".to_owned())?;
        let mut list = match server.kind {
            MediaServerKind::Plex => parse_plex(&json),
            MediaServerKind::Jellyfin | MediaServerKind::Emby => parse_jellyfin(&json),
        };
        list.truncate(MAX_SESSIONS);
        Ok(list)
    }
}

fn label(server: &MediaServer) -> &str {
    if server.name.is_empty() {
        &server.id
    } else {
        &server.name
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// Plex's `/status/sessions`: `MediaContainer.Metadata[]`, with times in milliseconds.
pub(crate) fn parse_plex(json: &Value) -> Vec<Playing> {
    let Some(items) = json["MediaContainer"]["Metadata"].as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .map(|m| {
            let state = match m["Player"]["state"].as_str() {
                Some("paused") => PlayState::Paused,
                Some("buffering") => PlayState::Buffering,
                _ => PlayState::Playing,
            };
            Playing {
                id: text(&m["Session"]["id"]),
                state,
                user: text(&m["User"]["title"]),
                device: text(&m["Player"]["title"]),
                position_ms: m["viewOffset"].as_u64().unwrap_or(0),
                duration_ms: m["duration"].as_u64().unwrap_or(0),
                path: m["Media"][0]["Part"][0]["file"].as_str().map(str::to_owned),
            }
        })
        .collect()
}

/// Jellyfin's and Emby's `/Sessions`: a list; only entries that are playing something count.
/// Times are in ticks of 100 ns.
pub(crate) fn parse_jellyfin(json: &Value) -> Vec<Playing> {
    let Some(items) = json.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|s| s["NowPlayingItem"].is_object())
        .map(|s| {
            let state = if s["PlayState"]["IsPaused"].as_bool().unwrap_or(false) {
                PlayState::Paused
            } else {
                PlayState::Playing
            };
            Playing {
                id: text(&s["Id"]),
                state,
                user: text(&s["UserName"]),
                device: text(&s["DeviceName"]),
                position_ms: s["PlayState"]["PositionTicks"].as_u64().unwrap_or(0) / 10_000,
                duration_ms: s["NowPlayingItem"]["RunTimeTicks"].as_u64().unwrap_or(0) / 10_000,
                path: s["NowPlayingItem"]["Path"].as_str().map(str::to_owned),
            }
        })
        .collect()
}

/// The path components, whichever separator the server's operating system uses.
fn components(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|c| !c.is_empty()).collect()
}

/// How many trailing components two paths share; 0 unless the file names are equal. The media
/// server and this process mount the library at different places, so only the tail compares.
pub(crate) fn shared_tail(media_server: &str, ours: &str) -> usize {
    let a = components(media_server);
    let b = components(ours);
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

/// The read session that best matches `media_server`'s file: the one sharing the most trailing
/// components, the first of those in `reads`. `None` when no file name is equal.
pub(crate) fn best_read<'a>(
    media_server: &str,
    reads: impl IntoIterator<Item = (u64, &'a str)>,
) -> Option<u64> {
    let mut best: Option<(usize, u64)> = None;
    for (id, path) in reads {
        let score = shared_tail(media_server, path);
        // The file name alone is not enough unless one of the paths is only a file name:
        // two different files in different folders often share one.
        let shortest = components(media_server).len().min(components(path).len());
        if (score >= 2 || (score == 1 && shortest == 1)) && best.is_none_or(|(s, _)| score > s) {
            best = Some((score, id));
        }
    }
    best.map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plex_sessions_are_read_with_their_state() {
        let answer = json!({"MediaContainer": {"size": 2, "Metadata": [
            {"viewOffset": 61000, "duration": 120_000,
             "Media": [{"Part": [{"file": "/data/movies/Example (2001)/Example.mkv"}]}],
             "User": {"title": "alice"}, "Player": {"title": "Living room", "state": "paused"},
             "Session": {"id": "s1"}},
            {"viewOffset": 5, "duration": 10, "User": {"title": "bob"},
             "Player": {"title": "Phone", "state": "playing"}, "Session": {"id": "s2"}}
        ]}});
        let list = parse_plex(&answer);
        assert_eq!(list.len(), 2);
        assert_eq!(
            list[0],
            Playing {
                id: "s1".to_owned(),
                state: PlayState::Paused,
                user: "alice".to_owned(),
                device: "Living room".to_owned(),
                position_ms: 61_000,
                duration_ms: 120_000,
                path: Some("/data/movies/Example (2001)/Example.mkv".to_owned()),
            }
        );
        assert_eq!(list[1].state, PlayState::Playing);
        assert_eq!(list[1].path, None);
        assert_eq!(parse_plex(&json!({"MediaContainer": {"size": 0}})), []);
    }

    #[test]
    fn jellyfin_sessions_without_an_item_are_idle_clients() {
        let answer = json!([
            {"Id": "a", "UserName": "alice", "DeviceName": "TV",
             "PlayState": {"IsPaused": true, "PositionTicks": 600_000_000_u64},
             "NowPlayingItem": {"RunTimeTicks": 1_200_000_000_u64, "Path": "D:\\media\\Example\\Example.mkv"}},
            {"Id": "b", "UserName": "bob", "DeviceName": "Browser", "PlayState": {}}
        ]);
        let list = parse_jellyfin(&answer);
        assert_eq!(
            list.len(),
            1,
            "a client with nothing playing is not a session"
        );
        assert_eq!(list[0].state, PlayState::Paused);
        assert_eq!(list[0].position_ms, 60_000);
        assert_eq!(list[0].duration_ms, 120_000);
        assert_eq!(parse_jellyfin(&json!({"error": 1})), []);
    }

    #[test]
    fn the_read_session_is_found_by_the_tail_of_the_path() {
        // Direct mount, a different mount point and a Windows server all end the same way.
        let ours = "/mnt/infinidysk/movies/Example (2001)/Example.mkv";
        assert_eq!(
            shared_tail("/data/movies/Example (2001)/Example.mkv", ours),
            3
        );
        assert_eq!(shared_tail("D:\\x\\Example (2001)\\Example.mkv", ours), 2);
        assert_eq!(shared_tail("/data/Example.mkv", ours), 1);
        assert_eq!(shared_tail("/data/Other.mkv", ours), 0);

        let reads = [
            (1, "/mnt/infinidysk/shows/Example.mkv"),
            (2, ours),
            (3, "/mnt/infinidysk/other/Other.mkv"),
        ];
        assert_eq!(
            best_read("/data/movies/Example (2001)/Example.mkv", reads),
            Some(2)
        );
        assert_eq!(best_read("/data/Missing.mkv", reads), None);
        // Only the file name in common, with folders around it, is not the same file.
        assert_eq!(
            best_read(
                "/data/Example.mkv",
                [(1, "/mnt/infinidysk/shows/Example.mkv")]
            ),
            None
        );
        assert_eq!(
            best_read("Example.mkv", [(1, "/mnt/infinidysk/Example.mkv")]),
            Some(1)
        );
    }

    #[test]
    fn the_sessions_request_has_the_path_and_query_each_server_expects() {
        let plex = call(
            MediaServerKind::Plex,
            "http://plex:32400/",
            "t",
            Purpose::Sessions,
        )
        .expect("call");
        assert_eq!(plex.url.as_str(), "http://plex:32400/status/sessions");
        let jf = call(
            MediaServerKind::Jellyfin,
            "http://jf:8096",
            "t",
            Purpose::Sessions,
        )
        .expect("call");
        assert_eq!(
            jf.url.as_str(),
            "http://jf:8096/Sessions?ActiveWithinSeconds=60"
        );
    }
}
