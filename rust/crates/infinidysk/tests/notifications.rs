//! Loopback delivery tests for the outbound notifier (`notifications.webhooks`):
//! payload shape, HMAC signature, secret-free bodies, SSRF refusals and the
//! event-bus dispatch. These live under `tests/` so the `CodeQL` test-fixture
//! exclusions apply (the loopback URLs and test secrets are intentional).

use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, KeyInit as _, Mac as _};
use infinidysk::config::{ConfigStore, Notifications, Secret, Settings, Webhook, WebhookFormat};
use infinidysk::notifications::{EventKind, Notifier};
use infinidysk_db::Db;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// Serves one request on a loopback port, returning the port and a handle for the
/// received request head and body.
async fn receiver() -> (u16, tokio::task::JoinHandle<(String, Vec<u8>)>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let port = listener.local_addr().expect("local addr").port();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            socket.read_exact(&mut byte).await.expect("read head");
            head.push(byte[0]);
            if head.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let length = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        socket.read_exact(&mut body).await.expect("read body");
        let _ = socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
            .await;
        (head, body)
    });
    (port, handle)
}

/// A notifier over an in-memory db whose settings allow private fetch targets (the
/// loopback receivers are private) and carry `webhooks`.
async fn notifier_for(webhook: Webhook) -> Arc<Notifier> {
    notifier(vec![webhook]).await
}

/// As [`notifier`], over `webhooks`.
async fn notifier(webhooks: Vec<Webhook>) -> Arc<Notifier> {
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let mut store = ConfigStore::load(db.clone(), std::iter::empty())
        .await
        .expect("store");
    let mut settings = Settings::default();
    settings.network.fetch_allow_private = true;
    settings.notifications = Notifications {
        webhooks,
        ..Notifications::default()
    };
    store.save(settings).await.expect("save settings");
    Arc::new(Notifier::new(Arc::new(RwLock::new(store)), db).expect("notifier"))
}

fn webhook(
    id: &str,
    port: u16,
    format: WebhookFormat,
    secret: Option<&str>,
    events: &[EventKind],
) -> Webhook {
    Webhook {
        id: id.to_owned(),
        name: id.to_owned(),
        url: format!("http://127.0.0.1:{port}/hook"),
        format,
        enabled: true,
        events: events.to_vec(),
        secret: secret.map(|s| Secret(s.to_owned())),
        recipient: String::new(),
    }
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| {
        l.to_ascii_lowercase()
            .strip_prefix(name)
            .map(|v| v.trim().to_owned())
    })
}

/// One request a [`scripted`] server saw.
struct Seen {
    head: String,
    body: Vec<u8>,
    at: std::time::Instant,
}

/// Answers its connections, one after another, with `answers` (raw HTTP responses, sent
/// with `connection: close`), recording each request.
async fn scripted(answers: Vec<String>) -> (u16, Arc<std::sync::Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let port = listener.local_addr().expect("local addr").port();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        for answer in answers {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if socket.read_exact(&mut byte).await.is_err() {
                    return;
                }
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let length = header(&head, "content-length:")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; length];
            let _ = socket.read_exact(&mut body).await;
            log.lock().expect("log").push(Seen {
                head,
                body,
                at: std::time::Instant::now(),
            });
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (port, seen)
}

/// A raw response with a JSON body.
fn answer(status: &str, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{body}",
        body.len()
    )
}

fn expected_signature(secret: &str, body: &[u8]) -> String {
    use std::fmt::Write as _;
    type HmacSha256 = Hmac<sha2::Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body);
    let mut out = String::from("sha256=");
    for byte in mac.finalize().into_bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A loopback delivery carries the documented payload shape and never the secret;
/// with a secret set, the signature header verifies against the body.
#[tokio::test]
async fn loopback_delivery_has_payload_shape_and_signature() {
    let (port, server) = receiver().await;
    let secret = "test-signing-key";
    let notifier = notifier(vec![webhook(
        "hook-1",
        port,
        WebhookFormat::Generic,
        Some(secret),
        &[],
    )])
    .await;
    notifier.test("hook-1").await.expect("delivery");
    let (head, body) = server.await.expect("server");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
    assert_eq!(payload["event"], "health.repaired");
    assert_eq!(payload["title"], "File repaired");
    assert_eq!(
        payload["message"],
        "This is a test notification from neodysk."
    );
    assert!(payload["timestamp"].is_i64());
    assert!(payload.get("item").is_none());
    assert!(
        !body.windows(secret.len()).any(|w| w == secret.as_bytes()),
        "the secret must not appear in the payload"
    );
    let signature = header(&head, "x-signature:").expect("signature header");
    assert_eq!(signature, expected_signature(secret, &body));
}

#[tokio::test]
async fn loopback_delivery_without_secret_sends_no_signature() {
    let (port, server) = receiver().await;
    let notifier = notifier(vec![webhook(
        "hook-1",
        port,
        WebhookFormat::Generic,
        None,
        &[],
    )])
    .await;
    notifier.test("hook-1").await.expect("delivery");
    let (head, body) = server.await.expect("server");
    assert!(header(&head, "x-signature:").is_none());
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
    assert_eq!(payload["event"], "health.repaired");
}

/// A refused endpoint yields a human-friendly reason, and the reason never contains
/// the URL.
#[tokio::test]
async fn failed_delivery_reason_has_no_url() {
    let notifier = notifier(vec![webhook(
        "hook-1",
        1,
        WebhookFormat::Generic,
        None,
        &[],
    )])
    .await;
    let reason = notifier.test("hook-1").await.expect_err("refused");
    assert!(
        !reason.contains("127.0.0.1"),
        "reason must not contain the URL: {reason}"
    );
}

/// Link-local and metadata targets are refused even though this notifier allows
/// private addresses, exactly like NZB fetches.
#[tokio::test]
async fn ssrf_refusals_apply_to_webhooks() {
    for (id, url) in [
        ("meta", "http://169.254.169.254/latest/meta-data"),
        ("linklocal", "http://[fe80::1]/hook"),
    ] {
        let mut w = webhook(id, 1, WebhookFormat::Generic, None, &[]);
        w.url = url.to_owned();
        let notifier = notifier(vec![w]).await;
        let reason = notifier.test(id).await.expect_err("refused");
        assert!(
            reason.contains("link-local") || reason.contains("local or private"),
            "{reason}"
        );
    }
}

#[tokio::test]
async fn ntfy_sends_plain_body_and_bearer_not_signature() {
    let (port, server) = receiver().await;
    let token = "test-ntfy-token";
    let notifier = notifier(vec![webhook(
        "hook-1",
        port,
        WebhookFormat::Ntfy,
        Some(token),
        &[],
    )])
    .await;
    notifier.test("hook-1").await.expect("delivery");
    let (head, body) = server.await.expect("server");
    assert_eq!(
        body,
        b"File repaired: This is a test notification from neodysk.".to_vec()
    );
    assert_eq!(
        header(&head, "authorization:").map(|v| v.to_ascii_lowercase()),
        Some(format!("bearer {token}"))
    );
    assert!(header(&head, "x-signature:").is_none());
}

#[tokio::test]
async fn gotify_sends_title_message_priority() {
    let (port, server) = receiver().await;
    let notifier = notifier(vec![webhook(
        "hook-1",
        port,
        WebhookFormat::Gotify,
        None,
        &[],
    )])
    .await;
    notifier.test("hook-1").await.expect("delivery");
    let (_, body) = server.await.expect("server");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
    assert_eq!(payload["title"], "File repaired");
    assert_eq!(
        payload["message"],
        "This is a test notification from neodysk."
    );
    assert_eq!(payload["priority"], 5);
    assert!(payload.get("event").is_none());
}

/// The chat formats and Pushover build the body their service documents.
#[tokio::test]
async fn discord_sends_one_embed_colored_by_severity() {
    let (port, seen) = scripted(vec![answer("200 OK", "", r#"{"id":"1"}"#)]).await;
    let notifier = notifier(vec![webhook("d", port, WebhookFormat::Discord, None, &[])]).await;
    notifier.test("d").await.expect("delivery");
    let (head, body) = {
        let seen = seen.lock().expect("log");
        (seen[0].head.clone(), seen[0].body.clone())
    };
    assert!(
        head.to_ascii_lowercase().contains("application/json"),
        "{head}"
    );
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
    assert_eq!(payload["username"], "neodysk");
    let embed = &payload["embeds"][0];
    assert_eq!(embed["title"], "File repaired");
    assert_eq!(
        embed["description"],
        "This is a test notification from neodysk."
    );
    assert_eq!(embed["color"], 0x00F5_A524, "a repair is a warning, amber");
    let stamp = embed["timestamp"].as_str().expect("ISO timestamp");
    assert!(stamp.parse::<jiff::Timestamp>().is_ok(), "{stamp}");
}

#[tokio::test]
async fn slack_sends_the_title_in_bold() {
    let (port, server) = receiver().await;
    let notifier = notifier(vec![webhook("s", port, WebhookFormat::Slack, None, &[])]).await;
    notifier.test("s").await.expect("delivery");
    let (_, body) = server.await.expect("server");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
    assert_eq!(
        payload["text"],
        "*File repaired*\nThis is a test notification from neodysk."
    );
}

#[tokio::test]
async fn telegram_sends_the_chat_id_and_escaped_html() {
    let (port, server) = receiver().await;
    let mut hook = webhook("t", port, WebhookFormat::Telegram, None, &[]);
    hook.recipient = " -100123 ".to_owned();
    let notifier = notifier(vec![hook]).await;
    notifier.test("t").await.expect("delivery");
    let (_, body) = server.await.expect("server");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
    assert_eq!(payload["chat_id"], "-100123");
    assert_eq!(payload["parse_mode"], "HTML");
    assert_eq!(
        payload["text"],
        "<b>File repaired</b>\nThis is a test notification from neodysk."
    );
}

#[tokio::test]
async fn telegram_without_a_chat_id_reports_why() {
    let (port, _server) = receiver().await;
    let mut draft = webhook("t", port, WebhookFormat::Telegram, None, &[]);
    draft.enabled = false;
    let notifier = notifier(vec![draft]).await;
    let error = notifier.test("t").await.expect_err("no chat id");
    assert_eq!(error, "This Telegram webhook has no chat id.");
}

#[tokio::test]
async fn pushover_sends_a_form_with_token_user_and_priority() {
    let (port, server) = receiver().await;
    let mut hook = webhook("p", port, WebhookFormat::Pushover, Some("app-token"), &[]);
    hook.recipient = "user-key".to_owned();
    let notifier = notifier(vec![hook]).await;
    notifier.test("p").await.expect("delivery");
    let (head, body) = server.await.expect("server");
    assert!(
        head.to_ascii_lowercase()
            .contains("application/x-www-form-urlencoded"),
        "{head}"
    );
    let body = String::from_utf8(body).expect("utf-8");
    assert!(body.contains("token=app%2Dtoken"), "{body}");
    assert!(body.contains("user=user%2Dkey"), "{body}");
    assert!(body.contains("title=File%20repaired"), "{body}");
    assert!(body.contains("priority=0"), "{body}");
}

#[tokio::test]
async fn pushover_without_token_or_user_reports_why() {
    let (port, _server) = receiver().await;
    let mut no_token = webhook("a", port, WebhookFormat::Pushover, None, &[]);
    no_token.recipient = "user-key".to_owned();
    let mut no_user = webhook("b", port, WebhookFormat::Pushover, Some("app-token"), &[]);
    // Saving an incomplete enabled webhook is refused; a draft is allowed.
    no_token.enabled = false;
    no_user.enabled = false;
    let notifier = notifier(vec![no_token, no_user]).await;
    assert_eq!(
        notifier.test("a").await.expect_err("no token"),
        "This Pushover webhook has no application token."
    );
    assert_eq!(
        notifier.test("b").await.expect_err("no user"),
        "This Pushover webhook has no user key."
    );
}

/// A chat service's URL holds its token, so the API masks it, and saving the masked value
/// back keeps the stored URL.
#[tokio::test]
async fn a_chat_webhook_url_is_masked_and_restored() {
    let secret_url = "https://discord.com/api/webhooks/123/secret-token";
    let mut stored = Settings::default();
    stored.notifications.webhooks = vec![
        Webhook {
            id: "d".to_owned(),
            url: secret_url.to_owned(),
            format: WebhookFormat::Discord,
            ..Webhook::default()
        },
        Webhook {
            id: "p".to_owned(),
            url: "https://api.pushover.net/1/messages.json".to_owned(),
            format: WebhookFormat::Pushover,
            recipient: "user-key-123".to_owned(),
            secret: Some(Secret("app-token".to_owned())),
            ..Webhook::default()
        },
        Webhook {
            id: "t".to_owned(),
            url: "https://api.telegram.org/botX/sendMessage".to_owned(),
            format: WebhookFormat::Telegram,
            recipient: "-100123".to_owned(),
            ..Webhook::default()
        },
        Webhook {
            id: "g".to_owned(),
            url: "https://gotify.example/message?token=abc".to_owned(),
            format: WebhookFormat::Gotify,
            ..Webhook::default()
        },
    ];
    let shown = stored.masked();
    assert_eq!(shown.notifications.webhooks[0].url, "********");
    assert_eq!(
        shown.notifications.webhooks[3].url, "https://gotify.example/message?token=abc",
        "the formats whose URL is not the credential keep it"
    );
    assert_eq!(shown.notifications.webhooks[1].recipient, "********");
    assert_eq!(
        shown.notifications.webhooks[2].recipient, "-100123",
        "a chat id is not a credential"
    );
    assert!(stored.secrets().contains(&"user-key-123".to_owned()));
    assert!(
        stored.secrets().contains(&secret_url.to_owned()),
        "the support pack redacts the whole URL"
    );

    // Saving what the API showed leaves the stored URL alone; a new URL replaces it.
    let db = Db::connect("sqlite::memory:").await.expect("db");
    let mut store = ConfigStore::load(db, std::iter::empty())
        .await
        .expect("store");
    store.save(stored).await.expect("save");
    store
        .save(shown.clone())
        .await
        .expect("save the masked copy");
    assert_eq!(store.settings().notifications.webhooks[0].url, secret_url);
    assert_eq!(
        store.settings().notifications.webhooks[1].recipient,
        "user-key-123"
    );
    // Switching to a format whose URL is shown in clear must not carry the stored secret over:
    // the mask stays what it is and the credential is gone from the settings.
    let mut switched = shown.clone();
    switched.notifications.webhooks[0].format = WebhookFormat::Generic;
    switched.notifications.webhooks[1].format = WebhookFormat::Telegram;
    // Enabled, the Telegram webhook would only hold the mask as its chat id: refused.
    let refused = store
        .save(switched.clone())
        .await
        .expect_err("mask as chat id");
    assert!(refused.to_string().contains("chat id"), "{refused}");
    switched.notifications.webhooks[1].enabled = false;
    store.save(switched).await.expect("save the switch");
    let saved = &store.settings().notifications.webhooks;
    assert_eq!(saved[0].url, "********");
    assert_eq!(saved[1].recipient, "********");
    assert!(!store.settings().secrets().contains(&secret_url.to_owned()));
    // A secret is not carried into another format either: a ntfy token is no Pushover token.
    let mut with_secret = Settings::default();
    with_secret.notifications.webhooks = vec![Webhook {
        id: "n".to_owned(),
        url: "https://ntfy.example/topic".to_owned(),
        format: WebhookFormat::Ntfy,
        secret: Some(Secret("ntfy-token".to_owned())),
        ..Webhook::default()
    }];
    let mut store2 = ConfigStore::load(
        Db::connect("sqlite::memory:").await.expect("db"),
        std::iter::empty(),
    )
    .await
    .expect("store");
    store2.save(with_secret).await.expect("save");
    let mut moved_secret = store2.settings().masked();
    assert_eq!(
        moved_secret.notifications.webhooks[0].format,
        WebhookFormat::Ntfy
    );
    moved_secret.notifications.webhooks[0].format = WebhookFormat::Pushover;
    moved_secret.notifications.webhooks[0].enabled = false;
    store2.save(moved_secret).await.expect("save the switch");
    assert_ne!(
        store2.settings().notifications.webhooks[0].secret,
        Some(Secret("ntfy-token".to_owned()))
    );
    // Discord to Slack keeps the mask too: the old endpoint does not speak the new format.
    let mut moved = shown.clone();
    moved.notifications.webhooks[0].format = WebhookFormat::Slack;
    // The earlier switch left the second webhook a Telegram draft; keep it one.
    moved.notifications.webhooks[1].enabled = false;
    store.save(moved).await.expect("save the move");
    assert_eq!(store.settings().notifications.webhooks[0].url, "********");
    let mut edited = shown;
    edited.notifications.webhooks[1].enabled = false;
    edited.notifications.webhooks[0].url = "https://discord.com/api/webhooks/456/other".to_owned();
    store.save(edited).await.expect("save the edit");
    assert_eq!(
        store.settings().notifications.webhooks[0].url,
        "https://discord.com/api/webhooks/456/other"
    );
}

/// An emitted event reaches the webhooks subscribed to it (empty list = all) and
/// skips the others; the last delivery is recorded per webhook.
#[tokio::test]
async fn emit_dispatches_only_to_subscribed_webhooks() {
    let (port_a, server_a) = receiver().await;
    let (port_b, server_b) = receiver().await;
    let notifier = notifier(vec![
        webhook(
            "a",
            port_a,
            WebhookFormat::Generic,
            None,
            &[EventKind::QueueImportFailed],
        ),
        webhook(
            "b",
            port_b,
            WebhookFormat::Generic,
            None,
            &[EventKind::HealthFailed],
        ),
    ])
    .await;
    let cancel = CancellationToken::new();
    let task = {
        let notifier = Arc::clone(&notifier);
        let cancel = cancel.clone();
        tokio::spawn(async move { notifier.run(cancel).await })
    };
    // Let the run task subscribe to the bus before emitting.
    tokio::time::sleep(Duration::from_millis(100)).await;
    notifier.emit(
        EventKind::QueueImportFailed,
        "Import failed: provider timed out",
        Some("job-42".to_owned()),
    );
    let (_, body) = tokio::time::timeout(Duration::from_secs(5), server_a)
        .await
        .expect("subscribed webhook got the event")
        .expect("server");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
    assert_eq!(payload["event"], "queue.import.failed");
    assert_eq!(payload["item"], "job-42");
    // The unsubscribed webhook got nothing.
    assert!(
        tokio::time::timeout(Duration::from_millis(500), server_b)
            .await
            .is_err(),
        "unsubscribed webhook must stay silent"
    );
    cancel.cancel();
    task.abort();
    // The delivery is recorded per webhook.
    let status = notifier.status().await;
    let a = status
        .iter()
        .find(|s| s.webhook.id == "a")
        .expect("a listed");
    let last = a.last.as_ref().expect("a has a delivery");
    assert!(last.ok);
    assert!(
        status
            .iter()
            .find(|s| s.webhook.id == "b")
            .expect("b listed")
            .last
            .is_none()
    );
}

/// Accepts requests until `expect` bodies arrived or `deadline` passed, collecting
/// every body it got.
async fn collector(
    expect: usize,
    deadline: Duration,
) -> (u16, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let port = listener.local_addr().expect("local addr").port();
    let handle = tokio::spawn(async move {
        let until = tokio::time::Instant::now() + deadline;
        let mut bodies = Vec::new();
        while bodies.len() < expect {
            let Ok(Ok((mut socket, _))) = tokio::time::timeout_at(until, listener.accept()).await
            else {
                break;
            };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while socket.read_exact(&mut byte).await.is_ok() {
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let mut body = vec![0u8; length];
            socket.read_exact(&mut body).await.expect("read body");
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .await;
            bodies.push(body);
        }
        bodies
    });
    (port, handle)
}

/// Refused writes reach a webhook once per surface, path and client inside the
/// window, so a media server that keeps writing cannot spam the receiver; a different
/// surface or path is its own event.
#[tokio::test]
async fn a_refused_write_is_reported_once_per_path_and_client() {
    // Expects a fourth body it must never get: the window silences the repeat.
    let (port, collected) = collector(4, Duration::from_secs(2)).await;
    let notifier = notifier(vec![webhook(
        "hook",
        port,
        WebhookFormat::Generic,
        None,
        &[EventKind::WriteRejected],
    )])
    .await;
    let cancel = CancellationToken::new();
    let task = {
        let notifier = Arc::clone(&notifier);
        let cancel = cancel.clone();
        tokio::spawn(async move { notifier.run(cancel).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;

    let path = "/content/tv/my job/a.mkv";
    notifier.reject_write("WebDAV share", path, "PlexMediaServer/1.40");
    notifier.reject_write("WebDAV share", path, "PlexMediaServer/1.40");
    notifier.reject_write("FUSE mount", path, "PlexMediaServer/1.40");
    notifier.reject_write(
        "WebDAV share",
        "/content/tv/my job/b.mkv",
        "PlexMediaServer/1.40",
    );

    let bodies = collected.await.expect("collector");
    cancel.cancel();
    task.abort();
    assert_eq!(bodies.len(), 3, "one event per surface and path");
    let payloads: Vec<serde_json::Value> = bodies
        .iter()
        .map(|body| serde_json::from_slice(body).expect("json payload"))
        .collect();
    for payload in &payloads {
        assert_eq!(payload["event"], "write.rejected");
        assert_eq!(payload["title"], "Write rejected (read-only)");
        assert!(
            payload.get("item").is_none(),
            "a refused write names no database item"
        );
    }
    assert!(
        payloads[0]["message"]
            .as_str()
            .expect("message")
            .contains("the WebDAV share is read-only (client: PlexMediaServer/1.40)"),
        "{:?}",
        payloads[0]["message"]
    );
    assert!(
        payloads[1]["message"]
            .as_str()
            .expect("message")
            .contains("the FUSE mount is read-only"),
        "{:?}",
        payloads[1]["message"]
    );
    assert!(
        payloads[2]["message"]
            .as_str()
            .expect("message")
            .contains("/content/tv/my job/b.mkv"),
        "{:?}",
        payloads[2]["message"]
    );
}

/// The recent-event ring behind the SAB API's `warnings`: newest first, capped, clearable.
#[tokio::test]
async fn the_recent_events_ring_keeps_the_newest_and_clears() {
    let notifier = notifier(Vec::new()).await;
    assert!(notifier.recent().is_empty());
    for i in 0..40 {
        notifier.emit(
            EventKind::HealthFailed,
            format!("failure {i}"),
            Some(i.to_string()),
        );
    }
    let recent = notifier.recent();
    assert_eq!(recent.len(), 32, "the ring is capped");
    assert_eq!(recent[0].message, "failure 39", "newest first");
    assert_eq!(recent[31].message, "failure 8", "oldest kept");
    assert_eq!(recent[0].kind, EventKind::HealthFailed);
    assert_eq!(recent[0].item.as_deref(), Some("39"));

    notifier.clear_recent();
    assert!(notifier.recent().is_empty());
    notifier.emit(EventKind::HealthRepaired, "repaired", None);
    assert_eq!(notifier.recent().len(), 1);
}

/// Discord's receipt is a 200 with the posted message: a 204 or a 200 without an `id` is
/// not delivery, and the post asks for the message with `?wait=true`.
#[tokio::test]
async fn discord_counts_only_a_message_receipt_as_delivered() {
    let (port, seen) = scripted(vec![answer("200 OK", "", r#"{"id":"1","channel_id":"2"}"#)]).await;
    let notifier = notifier(vec![webhook("d", port, WebhookFormat::Discord, None, &[])]).await;
    notifier.test("d").await.expect("a message receipt");
    let head = seen.lock().expect("log")[0].head.clone();
    assert!(head.starts_with("POST /hook?wait=true "), "{head}");

    let (port, _) = scripted(vec![
        answer("204 No Content", "", ""),
        answer("204 No Content", "", ""),
        answer("204 No Content", "", ""),
    ])
    .await;
    let notifier = notifier_for(webhook("d", port, WebhookFormat::Discord, None, &[])).await;
    let reason = notifier.test("d").await.expect_err("204 is no receipt");
    assert!(reason.contains("did not confirm"), "{reason}");

    let (port, _) = scripted(vec![
        answer("200 OK", "", "{}"),
        answer("200 OK", "", r#"{"id":null}"#),
        answer("200 OK", "", "not json"),
    ])
    .await;
    let notifier = notifier_for(webhook("d", port, WebhookFormat::Discord, None, &[])).await;
    assert!(notifier.test("d").await.is_err(), "no message id");
}

/// A Pushover 400 about the notice's own parameters fails only that notice.
#[tokio::test]
async fn a_pushover_parameter_error_fails_only_that_notice() {
    let (port, seen) = scripted(vec![answer(
        "400 Bad Request",
        "",
        r#"{"message":"cannot be blank","errors":["message cannot be blank"],"status":0}"#,
    )])
    .await;
    let mut hook = webhook("p", port, WebhookFormat::Pushover, Some("app-token"), &[]);
    hook.recipient = "user-key".to_owned();
    let notifier = notifier_for(hook).await;
    let reason = notifier.test("p").await.expect_err("refused");
    assert!(reason.contains("rejected this notice"), "{reason}");
    assert!(!reason.contains("app-token") && !reason.contains("user-key"));
    assert_eq!(seen.lock().expect("log").len(), 1, "a 400 is not repeated");
}

/// A Pushover 400 about the token or user key pauses the webhook instead of failing every
/// notice again; testing it lifts the pause.
#[tokio::test]
async fn a_pushover_credential_error_pauses_the_webhook() {
    let (port, seen) = scripted(vec![
        answer(
            "400 Bad Request",
            "",
            r#"{"token":"invalid","errors":["application token is invalid"],"status":0}"#,
        ),
        answer("200 OK", "", r#"{"status":1}"#),
    ])
    .await;
    let mut hook = webhook("p", port, WebhookFormat::Pushover, Some("app-token"), &[]);
    hook.recipient = "user-key".to_owned();
    let notifier = notifier_for(hook).await;
    let reason = notifier.test("p").await.expect_err("refused");
    assert!(reason.contains("refused the application token"), "{reason}");

    let cancel = CancellationToken::new();
    let task = {
        let notifier = Arc::clone(&notifier);
        let cancel = cancel.clone();
        tokio::spawn(async move { notifier.run(cancel).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    notifier.emit(EventKind::HealthRepaired, "one more", None);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(seen.lock().expect("log").len(), 1, "paused, not repeated");
    notifier.test("p").await.expect("a test lifts the pause");
    assert_eq!(seen.lock().expect("log").len(), 2);
    cancel.cancel();
    task.abort();
}

/// A blank message goes out as the title for the services that refuse or mis-show one.
#[tokio::test]
async fn a_blank_message_is_sent_as_the_title() {
    let (gotify_port, gotify) = receiver().await;
    let (ntfy_port, ntfy) = receiver().await;
    let (pushover_port, pushover) = receiver().await;
    let mut push = webhook(
        "p",
        pushover_port,
        WebhookFormat::Pushover,
        Some("app-token"),
        &[],
    );
    push.recipient = "user-key".to_owned();
    let notifier = notifier(vec![
        webhook("g", gotify_port, WebhookFormat::Gotify, None, &[]),
        webhook("n", ntfy_port, WebhookFormat::Ntfy, None, &[]),
        push,
    ])
    .await;
    let cancel = CancellationToken::new();
    let task = {
        let notifier = Arc::clone(&notifier);
        let cancel = cancel.clone();
        tokio::spawn(async move { notifier.run(cancel).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    notifier.emit(EventKind::HealthRepaired, "  ", None);
    let wait = Duration::from_secs(5);
    let (_, body) = tokio::time::timeout(wait, gotify)
        .await
        .expect("gotify")
        .expect("server");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["message"], "File repaired");
    let (_, body) = tokio::time::timeout(wait, ntfy)
        .await
        .expect("ntfy")
        .expect("server");
    assert_eq!(body, b"File repaired");
    let (_, body) = tokio::time::timeout(wait, pushover)
        .await
        .expect("pushover")
        .expect("server");
    let body = String::from_utf8(body).expect("utf-8");
    assert!(body.contains("message=File%20repaired"), "{body}");
    cancel.cancel();
    task.abort();
}

/// A 429 with `Retry-After` is tried again no sooner than it says.
#[tokio::test]
async fn retry_after_stretches_the_wait_before_the_next_attempt() {
    let (port, seen) = scripted(vec![
        answer("429 Too Many Requests", "retry-after: 2\r\n", "{}"),
        answer("200 OK", "", "{}"),
    ])
    .await;
    let notifier = notifier_for(webhook("h", port, WebhookFormat::Generic, None, &[])).await;
    notifier.test("h").await.expect("second attempt");
    let seen = seen.lock().expect("log");
    assert_eq!(seen.len(), 2);
    let gap = seen[1].at.duration_since(seen[0].at);
    assert!(gap >= Duration::from_millis(1900), "waited {gap:?}");
    assert_eq!(seen[1].body, seen[0].body);
}

/// A redirect is not followed and is not delivery.
#[tokio::test]
async fn a_redirect_is_not_a_delivery() {
    let redirect = |port: u16| {
        answer(
            "302 Found",
            &format!("location: http://127.0.0.1:{port}/elsewhere\r\n"),
            "",
        )
    };
    let (port, seen) = scripted(vec![redirect(1), redirect(1), redirect(1)]).await;
    let notifier = notifier_for(webhook("h", port, WebhookFormat::Generic, None, &[])).await;
    let reason = notifier.test("h").await.expect_err("302");
    assert!(reason.contains("302"), "{reason}");
    assert_eq!(seen.lock().expect("log").len(), 3);
}
