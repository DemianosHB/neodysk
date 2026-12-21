//! Playback sessions of media servers (#792) against loopback mocks: a paused viewer, the
//! reuse of an answer, a refused token and an install with no media server. These live under
//! `tests/` so the `CodeQL` test-fixture exclusions apply (loopback URLs and test tokens are
//! intentional).

use std::sync::{Arc, Mutex};

use infinidysk::config::{
    ConfigStore, MediaServer, MediaServerKind, Notifications, Secret, Settings,
};
use infinidysk::notifications::Notifier;
use infinidysk::playback::PlayState;
use infinidysk_db::Db;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;

type Heads = Arc<Mutex<Vec<String>>>;

/// A loopback server answering every request with `status` and `body`; returns its port and
/// the request heads it saw.
async fn mock(status: u16, body: &'static str) -> (u16, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let port = listener.local_addr().expect("addr").port();
    let heads: Heads = Arc::default();
    let seen = Arc::clone(&heads);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if socket.read_exact(&mut byte).await.is_err() {
                        return;
                    }
                    head.push(byte[0]);
                }
                seen.lock()
                    .expect("heads")
                    .push(String::from_utf8_lossy(&head).into_owned());
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (port, heads)
}

async fn notifier(media_servers: Vec<MediaServer>) -> Arc<Notifier> {
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let mut store = ConfigStore::load(db.clone(), std::iter::empty())
        .await
        .expect("store");
    let mut settings = Settings::default();
    settings.network.fetch_allow_private = true;
    settings.notifications = Notifications {
        webhooks: Vec::new(),
        media_servers,
    };
    store.save(settings).await.expect("save settings");
    Arc::new(Notifier::new(Arc::new(RwLock::new(store)), db).expect("notifier"))
}

fn jellyfin(port: u16) -> MediaServer {
    MediaServer {
        id: "jf".to_owned(),
        name: "Living room".to_owned(),
        kind: MediaServerKind::Jellyfin,
        url: format!("http://127.0.0.1:{port}"),
        token: Secret("playback-test-token".to_owned()),
        ..MediaServer::default()
    }
}

const PAUSED: &str = r#"[{"Id":"a","UserName":"alice","DeviceName":"TV",
  "PlayState":{"IsPaused":true,"PositionTicks":600000000},
  "NowPlayingItem":{"RunTimeTicks":1200000000,"Path":"/data/Example/Example.mkv"}}]"#;

#[tokio::test]
async fn a_paused_viewer_is_reported_and_the_answer_is_reused() {
    let (port, heads) = mock(200, PAUSED).await;
    let notifier = notifier(vec![jellyfin(port)]).await;

    let first = notifier.playback().snapshot().await;
    assert_eq!(first.unknown, []);
    assert_eq!(first.sessions.len(), 1);
    let session = &first.sessions[0];
    assert_eq!(session.server, "Living room");
    assert_eq!(session.playing.state, PlayState::Paused);
    assert_eq!(session.playing.user, "alice");
    assert_eq!(session.playing.position_ms, 60_000);

    let again = notifier.playback().snapshot().await;
    assert_eq!(again, first);
    let heads = heads.lock().expect("heads").clone();
    assert_eq!(
        heads.len(),
        1,
        "a second look inside 10 seconds sends nothing"
    );
    assert!(heads[0].starts_with("GET /Sessions?ActiveWithinSeconds=60 "));
    assert!(heads[0].contains("MediaBrowser Token=\"playback-test-token\""));
}

#[tokio::test]
async fn a_refused_token_leaves_the_sessions_unknown_without_leaking_it() {
    let (port, _) = mock(401, "{}").await;
    let notifier = notifier(vec![jellyfin(port)]).await;
    let snapshot = notifier.playback().snapshot().await;
    assert_eq!(snapshot.sessions, []);
    assert_eq!(snapshot.unknown.len(), 1);
    assert_eq!(
        snapshot.unknown[0].reason,
        "The media server refused the token."
    );
    assert!(!snapshot.unknown[0].reason.contains("playback-test-token"));
}

#[tokio::test]
async fn an_oversized_answer_is_refused() {
    // Leaked once for the test: the mock takes a `'static` body.
    let big: &'static str = Box::leak(format!("[{}]", " ".repeat(5 << 20)).into_boxed_str());
    let (port, _) = mock(200, big).await;
    let notifier = notifier(vec![jellyfin(port)]).await;
    let snapshot = notifier.playback().snapshot().await;
    assert_eq!(snapshot.sessions, []);
    assert_eq!(snapshot.unknown.len(), 1);
    assert_eq!(
        snapshot.unknown[0].reason,
        "The media server's answer is too large."
    );
}

#[tokio::test]
async fn with_no_media_server_nothing_is_asked() {
    let notifier = notifier(Vec::new()).await;
    let snapshot = notifier.playback().snapshot().await;
    assert_eq!(snapshot.sessions, []);
    assert_eq!(snapshot.unknown, []);
}
