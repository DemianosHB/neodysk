//! Media server library scans (#568, #801) against loopback mocks: the trigger on
//! `queue.import.completed`, the per-server throttle, the auth headers per server type,
//! failures as warnings, and the opt-in webhook kind. These live under `tests/` so the
//! `CodeQL` test-fixture exclusions apply (loopback URLs and test tokens are intentional).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use infinidysk::config::{
    ConfigStore, MediaServer, MediaServerKind, Notifications, PathMap, ScanMode, Secret, Settings,
    Webhook,
};
use infinidysk::notifications::{EventKind, Notifier};
use infinidysk_db::Db;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

type Heads = Arc<Mutex<Vec<String>>>;

/// A loopback server answering every request with `status`; returns its port and the
/// request heads it saw.
async fn mock(status: u16) -> (u16, Heads) {
    mock_with(status, None).await
}

/// Like [`mock`]; a `GET /library/sections` is answered with `sections` as JSON when given,
/// and every recorded entry is the request head, then the body after `BODY:`.
async fn mock_with(status: u16, sections: Option<&'static str>) -> (u16, Heads) {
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
                let head = String::from_utf8_lossy(&head).into_owned();
                let length = header(&head, "content-length")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; length];
                if socket.read_exact(&mut body).await.is_err() {
                    return;
                }
                let listing = head.starts_with("GET /library/sections HTTP");
                seen.lock()
                    .expect("heads")
                    .push(format!("{head}BODY:{}", String::from_utf8_lossy(&body)));
                let reply = match sections.filter(|_| listing) {
                    Some(json) => format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{json}",
                        json.len()
                    ),
                    None => format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    ),
                };
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (port, heads)
}

fn server(id: &str, kind: MediaServerKind, port: u16, token: &str) -> MediaServer {
    MediaServer {
        id: id.to_owned(),
        name: id.to_owned(),
        kind,
        url: format!("http://127.0.0.1:{port}"),
        token: Secret(token.to_owned()),
        ..MediaServer::default()
    }
}

/// `server` scanning only the folders an import touched, with `map` between our paths and its.
fn paths_server(id: &str, kind: MediaServerKind, port: u16, map: &[(&str, &str)]) -> MediaServer {
    MediaServer {
        scan_mode: ScanMode::Paths,
        path_map: map
            .iter()
            .map(|&(from, to)| PathMap {
                from: from.to_owned(),
                to: to.to_owned(),
            })
            .collect(),
        ..server(id, kind, port, "tok")
    }
}

async fn notifier(media_servers: Vec<MediaServer>, webhooks: Vec<Webhook>) -> Arc<Notifier> {
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let mut store = ConfigStore::load(db.clone(), std::iter::empty())
        .await
        .expect("store");
    let mut settings = Settings::default();
    settings.network.fetch_allow_private = true;
    settings.notifications = Notifications {
        webhooks,
        media_servers,
    };
    store.save(settings).await.expect("save settings");
    // A short window, so a test sees the grouped event inside `settle`.
    Arc::new(
        Notifier::new(Arc::new(RwLock::new(store)), db)
            .expect("notifier")
            .with_import_window(Duration::from_millis(150)),
    )
}

/// Runs the notifier loop; callers cancel it when done.
async fn running(notifier: &Arc<Notifier>) -> CancellationToken {
    let cancel = CancellationToken::new();
    let task = Arc::clone(notifier);
    let token = cancel.clone();
    tokio::spawn(async move { task.run(token).await });
    // Let the loop subscribe to the bus before anything is emitted.
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(600)).await;
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| {
        let (key, value) = l.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

/// An import completing scans every server with its own request and credentials.
#[tokio::test]
async fn import_completed_scans_each_server_with_its_auth() {
    let (plex_port, plex) = mock(200).await;
    let (jf_port, jellyfin) = mock(204).await;
    let (emby_port, emby) = mock(204).await;
    let notifier = notifier(
        vec![
            server("plex", MediaServerKind::Plex, plex_port, "plex-token"),
            server("jf", MediaServerKind::Jellyfin, jf_port, "jf-key"),
            server("emby", MediaServerKind::Emby, emby_port, "emby-key"),
        ],
        vec![],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.emit(
        EventKind::QueueImportCompleted,
        "Import completed.",
        Some("1".into()),
    );
    settle().await;
    cancel.cancel();

    let plex = plex.lock().expect("heads");
    assert_eq!(plex.len(), 1);
    assert!(
        plex[0].starts_with("GET /library/sections/all/refresh "),
        "{}",
        plex[0]
    );
    assert_eq!(
        header(&plex[0], "x-plex-token").as_deref(),
        Some("plex-token")
    );
    for (heads, key) in [(&jellyfin, "jf-key"), (&emby, "emby-key")] {
        let heads = heads.lock().expect("heads");
        assert_eq!(heads.len(), 1);
        assert!(
            heads[0].starts_with("POST /Library/Refresh "),
            "{}",
            heads[0]
        );
        assert_eq!(
            header(&heads[0], "authorization"),
            Some(format!("MediaBrowser Token=\"{key}\""))
        );
    }
}

/// A second import inside the window does not scan again; other events never scan.
#[tokio::test]
async fn scans_are_throttled_per_server_and_only_follow_imports() {
    let (port, heads) = mock(200).await;
    let notifier = notifier(
        vec![server("plex", MediaServerKind::Plex, port, "t")],
        vec![],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.emit(EventKind::HealthRepaired, "repaired", None);
    settle().await;
    assert!(
        heads.lock().expect("heads").is_empty(),
        "other events must not scan"
    );
    for job in ["1", "2", "3"] {
        notifier.emit(
            EventKind::QueueImportCompleted,
            "Import completed.",
            Some(job.into()),
        );
    }
    settle().await;
    cancel.cancel();
    assert_eq!(heads.lock().expect("heads").len(), 1);
}

/// A refusing server becomes a `media.scan.failed` warning without the token in it, and
/// the other servers still get their scan.
#[tokio::test]
async fn a_failing_server_is_a_warning_and_does_not_stop_the_others() {
    let (bad_port, _) = mock(401).await;
    let (good_port, good) = mock(200).await;
    let notifier = notifier(
        vec![
            server("bad", MediaServerKind::Jellyfin, bad_port, "secret-key"),
            server("good", MediaServerKind::Plex, good_port, "t"),
        ],
        vec![],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.emit(EventKind::QueueImportCompleted, "Import completed.", None);
    settle().await;
    cancel.cancel();
    assert_eq!(good.lock().expect("heads").len(), 1);
    let recent = notifier.recent();
    assert_eq!(
        recent.len(),
        1,
        "the completed import itself is not a warning"
    );
    assert_eq!(recent[0].kind, EventKind::MediaScanFailed);
    assert!(recent[0].message.contains("bad"));
    assert!(recent[0].message.contains("refused the token"));
    assert!(!recent[0].message.contains("secret-key"));
}

/// The test action checks identity / system info and never scans.
#[tokio::test]
async fn test_action_uses_the_read_only_endpoint() {
    let (plex_port, plex) = mock(200).await;
    let (jf_port, jellyfin) = mock(200).await;
    let (dead_port, _) = mock(500).await;
    let notifier = notifier(
        vec![
            server("plex", MediaServerKind::Plex, plex_port, "t"),
            server("jf", MediaServerKind::Jellyfin, jf_port, "k"),
            server("dead", MediaServerKind::Emby, dead_port, "k"),
        ],
        vec![],
    )
    .await;
    notifier.test_media_server("plex").await.expect("plex ok");
    notifier.test_media_server("jf").await.expect("jellyfin ok");
    assert!(notifier.test_media_server("dead").await.is_err());
    assert!(notifier.test_media_server("nope").await.is_err());
    assert!(plex.lock().expect("heads")[0].starts_with("GET /identity "));
    assert!(jellyfin.lock().expect("heads")[0].starts_with("GET /System/Info "));
}

/// `queue.import.completed` fires per import, so a webhook with no event list does not
/// get it; one that names it does.
#[tokio::test]
async fn import_completed_is_opt_in_for_webhooks() {
    let (all_port, all) = mock(200).await;
    let (named_port, named) = mock(200).await;
    let hook = |id: &str, port: u16, events: &[EventKind]| Webhook {
        id: id.to_owned(),
        name: id.to_owned(),
        url: format!("http://127.0.0.1:{port}/hook"),
        events: events.to_vec(),
        ..Webhook::default()
    };
    let notifier = notifier(
        vec![],
        vec![
            hook("all", all_port, &[]),
            hook("named", named_port, &[EventKind::QueueImportCompleted]),
        ],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.emit(EventKind::QueueImportCompleted, "Import completed.", None);
    settle().await;
    cancel.cancel();
    assert!(all.lock().expect("heads").is_empty());
    assert_eq!(named.lock().expect("heads").len(), 1);
}

/// Imports that finish close together reach a webhook as one event with the count, while
/// a media server still hears of the first at once.
#[tokio::test]
async fn finished_imports_reach_a_webhook_as_one_grouped_event() {
    let (hook_port, hook) = mock(200).await;
    let (plex_port, plex) = mock(200).await;
    let notifier = notifier(
        vec![server("plex", MediaServerKind::Plex, plex_port, "t")],
        vec![Webhook {
            id: "named".to_owned(),
            name: "named".to_owned(),
            url: format!("http://127.0.0.1:{hook_port}/hook"),
            events: vec![EventKind::QueueImportCompleted],
            ..Webhook::default()
        }],
    )
    .await;
    let cancel = running(&notifier).await;
    for job in ["1", "2", "2", "3"] {
        notifier.emit(
            EventKind::QueueImportCompleted,
            "Import completed.",
            Some(job.into()),
        );
    }
    // Inside the window nothing is sent to the webhook, but the media server already is.
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(hook.lock().expect("heads").is_empty());
    assert_eq!(plex.lock().expect("heads").len(), 1);
    settle().await;
    cancel.cancel();

    let heads = hook.lock().expect("heads").clone();
    assert_eq!(heads.len(), 1, "{heads:?}");
    assert!(heads[0].contains("3 imports completed."), "{}", heads[0]);
}

/// A group of one is sent as the plain event it was, and a later import opens a new group.
#[tokio::test]
async fn a_lone_import_keeps_its_message_and_a_later_one_starts_a_new_group() {
    let (hook_port, hook) = mock(200).await;
    let notifier = notifier(
        vec![],
        vec![Webhook {
            id: "named".to_owned(),
            name: "named".to_owned(),
            url: format!("http://127.0.0.1:{hook_port}/hook"),
            events: vec![EventKind::QueueImportCompleted],
            ..Webhook::default()
        }],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.emit(
        EventKind::QueueImportCompleted,
        "Import completed.",
        Some("1".into()),
    );
    settle().await;
    notifier.emit(
        EventKind::QueueImportCompleted,
        "Import completed.",
        Some("2".into()),
    );
    settle().await;
    cancel.cancel();

    let heads = hook.lock().expect("heads").clone();
    assert_eq!(heads.len(), 2, "{heads:?}");
    assert!(heads.iter().all(|head| head.contains("Import completed.")));
}

/// A `paths` Jellyfin gets the mapped folder an Arr imported into, and no full scan.
#[tokio::test]
async fn a_paths_server_is_told_the_folder_as_it_sees_it() {
    let (port, heads) = mock(204).await;
    let notifier = notifier(
        vec![paths_server(
            "jf",
            MediaServerKind::Jellyfin,
            port,
            &[("/data/media", "/media")],
        )],
        vec![],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.note_scan_path("/data/media/tv/Show/Season 01");
    settle().await;
    cancel.cancel();

    let heads = heads.lock().expect("heads").clone();
    assert_eq!(heads.len(), 1, "{heads:?}");
    assert!(
        heads[0].starts_with("POST /Library/Media/Updated "),
        "{}",
        heads[0]
    );
    let body: serde_json::Value =
        serde_json::from_str(heads[0].split("BODY:").nth(1).expect("body")).expect("json");
    assert_eq!(body["Updates"][0]["Path"], "/media/tv/Show/Season 01");
}

/// A queue import alone does not scan a `paths` server that has no folder; a `full` server
/// ignores noted folders.
#[tokio::test]
async fn modes_react_only_to_their_own_triggers() {
    let (paths_port, paths) = mock(204).await;
    let (full_port, full) = mock(200).await;
    let notifier = notifier(
        vec![
            paths_server("jf", MediaServerKind::Jellyfin, paths_port, &[]),
            server("plex", MediaServerKind::Plex, full_port, "t"),
        ],
        vec![],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.note_scan_path("/data/tv/Show");
    settle().await;
    assert!(
        full.lock().expect("heads").is_empty(),
        "an Arr import does not start a full scan"
    );
    assert_eq!(paths.lock().expect("heads").len(), 1);

    notifier.emit(
        EventKind::QueueImportCompleted,
        "Import completed.",
        Some("1".into()),
    );
    settle().await;
    cancel.cancel();
    assert_eq!(
        full.lock().expect("heads").len(),
        1,
        "the queue import still scans fully"
    );
    assert_eq!(
        paths.lock().expect("heads").len(),
        1,
        "a paths server with nothing noted is left alone"
    );
}

/// A `paths` Plex looks up the section holding the folder and refreshes only that, and a
/// folder no section holds becomes one full refresh.
#[tokio::test]
async fn a_paths_plex_refreshes_the_section_that_holds_the_folder() {
    let (port, heads) = mock_with(
        200,
        Some(r#"{"MediaContainer":{"Directory":[{"key":"3","Location":[{"path":"/media/tv"}]}]}}"#),
    )
    .await;
    let notifier = notifier(
        vec![paths_server("plex", MediaServerKind::Plex, port, &[])],
        vec![],
    )
    .await;
    let cancel = running(&notifier).await;
    notifier.note_scan_path("/media/tv/Show");
    notifier.note_scan_path("/downloads/unsorted");
    settle().await;
    cancel.cancel();

    let heads = heads.lock().expect("heads");
    let lines: Vec<&str> = heads
        .iter()
        .map(|h| h.lines().next().expect("request line"))
        .collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(
        lines[0].starts_with("GET /library/sections HTTP"),
        "{lines:?}"
    );
    assert!(
        lines[1].starts_with("GET /library/sections/3/refresh?path=%2Fmedia%2Ftv%2FShow "),
        "{lines:?}"
    );
    assert!(
        lines[2].starts_with("GET /library/sections/all/refresh "),
        "{lines:?}"
    );
    assert_eq!(header(&heads[1], "x-plex-token").as_deref(), Some("tok"));
}
