//! Outbound user notifications (#68, #189). Health, repair, watchtower and import
//! results publish [`Event`]s on a broadcast bus held by the [`Notifier`]; the
//! notifier delivers each event to the enabled webhooks from
//! `notifications.webhooks`, best-effort and off the hot path: a slow or dead
//! endpoint never blocks playback, repair or import. Delivery subjects every URL to
//! the same SSRF protections as NZB fetches (see [`crate::fetch`]), signs generic
//! payloads with `X-Signature: sha256=HMAC(secret, body)` when a secret is set, and
//! keeps the last attempt per webhook in the database for the UI. Payloads carry ids
//! (`item`), never secrets.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use hmac::{Hmac, KeyInit as _, Mac as _};
use infinidysk_db::Db;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, broadcast};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use utoipa::ToSchema;

use crate::config::{ConfigStore, Webhook, WebhookFormat};
use crate::fetch::{self, Policy};

/// How many times one event is sent to one webhook before it is given up on.
const ATTEMPTS: u32 = 3;
/// Wait before the second and third attempt.
const BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// One attempt may not hang the notifier.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bus capacity; emitters never wait on it.
const BUS: usize = 256;

/// What happened. Serialized as the dotted name webhooks are subscribed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum EventKind {
    #[serde(rename = "health.failed")]
    HealthFailed,
    #[serde(rename = "health.repaired")]
    HealthRepaired,
    #[serde(rename = "par2.repair.succeeded")]
    Par2RepairSucceeded,
    #[serde(rename = "par2.repair.failed")]
    Par2RepairFailed,
    #[serde(rename = "watchtower.found")]
    WatchtowerFound,
    #[serde(rename = "watchtower.grab.failed")]
    WatchtowerGrabFailed,
    #[serde(rename = "queue.import.failed")]
    QueueImportFailed,
    #[serde(rename = "provider.unreachable")]
    ProviderUnreachable,
    #[serde(rename = "takedown")]
    Takedown,
}

impl EventKind {
    pub const ALL: [Self; 9] = [
        Self::HealthFailed,
        Self::HealthRepaired,
        Self::Par2RepairSucceeded,
        Self::Par2RepairFailed,
        Self::WatchtowerFound,
        Self::WatchtowerGrabFailed,
        Self::QueueImportFailed,
        Self::ProviderUnreachable,
        Self::Takedown,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HealthFailed => "health.failed",
            Self::HealthRepaired => "health.repaired",
            Self::Par2RepairSucceeded => "par2.repair.succeeded",
            Self::Par2RepairFailed => "par2.repair.failed",
            Self::WatchtowerFound => "watchtower.found",
            Self::WatchtowerGrabFailed => "watchtower.grab.failed",
            Self::QueueImportFailed => "queue.import.failed",
            Self::ProviderUnreachable => "provider.unreachable",
            Self::Takedown => "takedown",
        }
    }

    /// A short human title for the payload; the message carries the detail.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::HealthFailed => "Health check failed",
            Self::HealthRepaired => "File repaired",
            Self::Par2RepairSucceeded => "PAR2 repair succeeded",
            Self::Par2RepairFailed => "PAR2 repair failed",
            Self::WatchtowerFound => "Watchtower found a release",
            Self::WatchtowerGrabFailed => "Watchtower grab failed",
            Self::QueueImportFailed => "Import failed",
            Self::ProviderUnreachable => "Provider unreachable",
            Self::Takedown => "Takedown detected",
        }
    }
}

/// One occurrence worth telling the user about. `item` is a job or file id the user
/// can look up in the UI; payloads never carry provider credentials.
#[derive(Clone, Debug)]
pub struct Event {
    pub kind: EventKind,
    pub message: String,
    pub timestamp_ms: i64,
    pub item: Option<String>,
}

/// The JSON body a `generic` webhook receives.
#[derive(Serialize)]
struct Payload<'a> {
    event: &'static str,
    title: &'static str,
    message: &'a str,
    /// Unix milliseconds.
    timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    item: Option<&'a str>,
}

/// Delivers [`Event`]s to the configured webhooks.
pub struct Notifier {
    tx: broadcast::Sender<Event>,
    /// Refuses non-public addresses; the default.
    strict: Client,
    /// Also allows loopback and private addresses; still refuses link-local and
    /// metadata. Picked per delivery from `network.fetch_allow_private`, so a settings
    /// change applies without a restart.
    relaxed: Client,
    config: Arc<RwLock<ConfigStore>>,
    db: Db,
}

fn now_ms() -> i64 {
    crate::metrics::unix_ms(SystemTime::now())
}

impl Notifier {
    pub fn new(config: Arc<RwLock<ConfigStore>>, db: Db) -> Result<Self, reqwest::Error> {
        let (tx, _) = broadcast::channel(BUS);
        Ok(Self {
            tx,
            strict: fetch::webhook_client(Policy {
                allow_private: false,
            })?,
            relaxed: fetch::webhook_client(Policy {
                allow_private: true,
            })?,
            config,
            db,
        })
    }

    /// The bus emitters publish on. Sending never fails an emitter: with no receiver
    /// the event is dropped.
    pub fn sender(&self) -> broadcast::Sender<Event> {
        self.tx.clone()
    }

    /// Publishes one event; called once per occurrence, so each event fires at most
    /// once. Best-effort: never blocks, never errors.
    pub fn emit(&self, kind: EventKind, message: impl Into<String>, item: Option<String>) {
        let _ = self.tx.send(Event {
            kind,
            message: message.into(),
            timestamp_ms: now_ms(),
            item,
        });
    }

    /// Receives events and delivers them until `cancel` ends the process.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut rx = self.tx.subscribe();
        loop {
            let event = tokio::select! {
                () = cancel.cancelled() => return,
                event = rx.recv() => match event {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!(reason = "the notification bus lagged and dropped events", dropped = n, "notifications");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            };
            self.dispatch(&event).await;
        }
    }

    /// Sends `event` to every enabled webhook subscribed to it (an empty event list
    /// means all events).
    async fn dispatch(&self, event: &Event) {
        let webhooks = self
            .config
            .read()
            .await
            .settings()
            .notifications
            .webhooks
            .clone();
        for webhook in webhooks
            .iter()
            .filter(|w| w.enabled && (w.events.is_empty() || w.events.contains(&event.kind)))
        {
            match self.deliver(webhook, event).await {
                Ok(()) => {
                    let _ = self
                        .db
                        .record_notification_delivery(&webhook.id, true, now_ms(), None)
                        .await;
                }
                Err(reason) => {
                    warn!(webhook = %webhook.id, reason = %reason, "notification delivery failed");
                    let _ = self
                        .db
                        .record_notification_delivery(&webhook.id, false, now_ms(), Some(&reason))
                        .await;
                }
            }
        }
    }

    /// One webhook, up to [`ATTEMPTS`] tries with backoff. The reason never contains
    /// the URL, which may carry a token.
    async fn deliver(&self, webhook: &Webhook, event: &Event) -> Result<(), String> {
        let url =
            Url::parse(&webhook.url).map_err(|_| "The webhook URL is not valid.".to_owned())?;
        let allow_private = self
            .config
            .read()
            .await
            .settings()
            .network
            .fetch_allow_private;
        let policy = Policy { allow_private };
        fetch::allowed(&url, policy)?;
        let client = if allow_private {
            &self.relaxed
        } else {
            &self.strict
        };
        let (body, content_type, signature, bearer) = encode(webhook, event)?;
        let mut last = String::new();
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(BACKOFF[(attempt - 1) as usize]).await;
            }
            let mut request = client
                .post(url.clone())
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(body.clone());
            if let Some(signature) = &signature {
                request = request.header("X-Signature", signature);
            }
            if let Some(bearer) = &bearer {
                request = request.header(reqwest::header::AUTHORIZATION, bearer);
            }
            match tokio::time::timeout(ATTEMPT_TIMEOUT, request.send()).await {
                Ok(Ok(response)) if response.status().is_success() => return Ok(()),
                Ok(Ok(response)) => {
                    last = format!("The endpoint answered {}.", response.status());
                }
                Ok(Err(error)) => last = delivery_reason(&error),
                Err(_) => last = String::from("The endpoint did not answer within 10 seconds."),
            }
        }
        Err(last)
    }

    /// Sends a test event to one webhook, whatever its subscriptions; returns the
    /// delivery outcome and records it like a real delivery.
    pub async fn test(&self, id: &str) -> Result<(), String> {
        let webhook = self
            .config
            .read()
            .await
            .settings()
            .notifications
            .webhooks
            .iter()
            .find(|w| w.id == id)
            .cloned()
            .ok_or_else(|| "No webhook with this id.".to_owned())?;
        let event = Event {
            kind: EventKind::HealthRepaired,
            message: "This is a test notification from neodysk.".to_owned(),
            timestamp_ms: now_ms(),
            item: None,
        };
        let result = self.deliver(&webhook, &event).await;
        let _ = self
            .db
            .record_notification_delivery(
                &webhook.id,
                result.is_ok(),
                now_ms(),
                result.as_ref().err().map(String::as_str),
            )
            .await;
        result
    }

    /// The webhooks with their last delivery status, secrets masked.
    pub async fn status(&self) -> Vec<WebhookStatus> {
        let store = self.config.read().await;
        let webhooks = store.settings().masked().notifications.webhooks;
        drop(store);
        let mut last: std::collections::HashMap<String, DeliveryStatus> = self
            .db
            .notification_deliveries()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|d| {
                (
                    d.webhook_id,
                    DeliveryStatus {
                        ok: d.ok,
                        at_ms: d.at_ms,
                        error: d.error,
                    },
                )
            })
            .collect();
        webhooks
            .into_iter()
            .map(|webhook| WebhookStatus {
                last: last.remove(&webhook.id),
                webhook,
            })
            .collect()
    }
}

/// A built request: body, content type, optional `X-Signature` value, optional
/// bearer token.
type Encoded = (Vec<u8>, &'static str, Option<String>, Option<String>);

/// Builds the request body and auth headers for one webhook.
fn encode(webhook: &Webhook, event: &Event) -> Result<Encoded, String> {
    match webhook.format {
        WebhookFormat::Generic => {
            let payload = Payload {
                event: event.kind.as_str(),
                title: event.kind.title(),
                message: &event.message,
                timestamp: event.timestamp_ms,
                item: event.item.as_deref(),
            };
            let body = serde_json::to_vec(&payload)
                .map_err(|_| "The payload could not be serialized.".to_owned())?;
            let signature = webhook
                .secret
                .as_ref()
                .filter(|s| !s.0.is_empty())
                .map(|secret| sign(secret, &body));
            Ok((body, "application/json", signature, None))
        }
        WebhookFormat::Gotify => {
            #[derive(Serialize)]
            struct Gotify<'a> {
                title: &'static str,
                message: &'a str,
                priority: u8,
            }
            let body = serde_json::to_vec(&Gotify {
                title: event.kind.title(),
                message: &event.message,
                priority: 5,
            })
            .map_err(|_| "The payload could not be serialized.".to_owned())?;
            Ok((body, "application/json", None, None))
        }
        WebhookFormat::Ntfy => {
            let bearer = webhook
                .secret
                .as_ref()
                .filter(|s| !s.0.is_empty())
                .map(|secret| format!("Bearer {}", secret.0));
            let mut body = event.kind.title().as_bytes().to_vec();
            body.extend_from_slice(b": ");
            body.extend_from_slice(event.message.as_bytes());
            Ok((body, "text/plain", None, bearer))
        }
    }
}

/// `sha256=` hex HMAC of the body, as the `X-Signature` header value.
fn sign(secret: &crate::config::Secret, body: &[u8]) -> String {
    use std::fmt::Write as _;
    type HmacSha256 = Hmac<sha2::Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret.0.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(body);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256=");
    for byte in mac.finalize().into_bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A delivery error as one human-friendly reason, without the URL.
fn delivery_reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "The endpoint did not answer in time.".to_owned();
    }
    if let Some(source) = std::error::Error::source(error) {
        return format!("The endpoint could not be reached: {source}.");
    }
    "The endpoint could not be reached.".to_owned()
}

/// The last delivery attempt of one webhook.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct DeliveryStatus {
    pub ok: bool,
    /// Unix milliseconds.
    pub at_ms: i64,
    pub error: Option<String>,
}

/// One webhook as the UI sees it: config (secrets masked) plus the last delivery.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct WebhookStatus {
    pub webhook: Webhook,
    pub last: Option<DeliveryStatus>,
}

/// The `GET /api/v1/notifications` answer.
#[derive(Serialize, ToSchema)]
pub struct NotificationsView {
    pub webhooks: Vec<WebhookStatus>,
}

/// Lists the configured webhooks with their last delivery status.
#[utoipa::path(get, path = "/api/v1/notifications", tag = "notifications",
    responses((status = 200, body = NotificationsView)))]
pub async fn get_notifications(
    State(admin): State<Arc<crate::admin::Admin>>,
) -> Json<NotificationsView> {
    Json(NotificationsView {
        webhooks: admin.notifier.status().await,
    })
}

#[derive(Deserialize, ToSchema)]
pub struct TestRequest {
    pub id: String,
}

/// One test delivery result.
#[derive(Serialize, ToSchema)]
pub struct TestResult {
    pub ok: bool,
    pub error: Option<String>,
}

/// Sends a test notification to one webhook and reports the outcome.
#[utoipa::path(post, path = "/api/v1/notifications/test", tag = "notifications",
    request_body = TestRequest,
    responses(
        (status = 200, body = TestResult),
        (status = 404, body = crate::admin::ApiError, description = "Unknown webhook id"),
    ))]
pub async fn post_notification_test(
    State(admin): State<Arc<crate::admin::Admin>>,
    Json(request): Json<TestRequest>,
) -> Result<Json<TestResult>, (StatusCode, Json<crate::admin::ApiError>)> {
    match admin.notifier.test(&request.id).await {
        Ok(()) => Ok(Json(TestResult {
            ok: true,
            error: None,
        })),
        Err(reason) if reason == "No webhook with this id." => Err((
            StatusCode::NOT_FOUND,
            Json(crate::admin::ApiError {
                error: reason,
                path: None,
            }),
        )),
        Err(reason) => Ok(Json(TestResult {
            ok: false,
            error: Some(reason),
        })),
    }
}

/// The notification routes, merged into the admin router.
pub fn router() -> Router<Arc<crate::admin::Admin>> {
    Router::new()
        .route("/api/v1/notifications", get(get_notifications))
        .route("/api/v1/notifications/test", post(post_notification_test))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Serves one request on a loopback port, returning the port and a handle for the
    /// received request head and body.
    async fn receiver() -> (u16, tokio::task::JoinHandle<(String, Bytes)>) {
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
            (head, Bytes::from(body))
        });
        (port, handle)
    }

    async fn notifier() -> Arc<Notifier> {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let mut store = ConfigStore::load_in(db.clone(), std::iter::empty(), "/tmp".to_owned())
            .await
            .expect("store");
        // Loopback test receivers are private addresses: opt in like a LAN webhook.
        let mut settings = store.settings().clone();
        settings.network.fetch_allow_private = true;
        store.save(settings).await.expect("save settings");
        Arc::new(Notifier::new(Arc::new(RwLock::new(store)), db).expect("notifier"))
    }

    fn webhook(port: u16, secret: Option<&str>) -> Webhook {
        Webhook {
            id: "hook-1".to_owned(),
            name: "test".to_owned(),
            url: format!("http://127.0.0.1:{port}/hook"),
            format: WebhookFormat::Generic,
            enabled: true,
            events: vec![EventKind::QueueImportFailed],
            secret: secret.map(|s| crate::config::Secret(s.to_owned())),
        }
    }

    fn event() -> Event {
        Event {
            kind: EventKind::QueueImportFailed,
            message: "The import failed: provider timed out".to_owned(),
            timestamp_ms: 1_700_000_000_000,
            item: Some("job-42".to_owned()),
        }
    }

    /// A loopback delivery carries the documented payload shape and the item id, and
    /// never the secret; with a secret set, the signature header verifies.
    #[tokio::test]
    async fn loopback_delivery_has_payload_shape_and_signature() {
        let (port, server) = receiver().await;
        let secret = "test-secret-value";
        let notifier = notifier().await;
        notifier
            .deliver(&webhook(port, Some(secret)), &event())
            .await
            .expect("delivery");
        let (head, body) = server.await.expect("server");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
        assert_eq!(payload["event"], "queue.import.failed");
        assert_eq!(payload["title"], "Import failed");
        assert_eq!(payload["message"], "The import failed: provider timed out");
        assert_eq!(payload["timestamp"], 1_700_000_000_000_i64);
        assert_eq!(payload["item"], "job-42");
        assert!(
            !body.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "the secret must not appear in the payload"
        );
        let signature = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("x-signature:")
                    .map(str::to_owned)
            })
            .expect("signature header");
        let expected = sign(&crate::config::Secret(secret.to_owned()), &body);
        assert_eq!(signature.trim(), expected);
    }

    #[tokio::test]
    async fn loopback_delivery_without_secret_sends_no_signature() {
        let (port, server) = receiver().await;
        let notifier = notifier().await;
        notifier
            .deliver(&webhook(port, None), &event())
            .await
            .expect("delivery");
        let (head, body) = server.await.expect("server");
        assert!(!head.to_ascii_lowercase().contains("x-signature"));
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
        assert_eq!(payload["event"], "queue.import.failed");
    }

    /// A refused endpoint yields a human-friendly reason after the retries, and the
    /// reason never contains the URL.
    #[tokio::test]
    async fn failed_delivery_returns_reason_without_url() {
        let notifier = notifier().await;
        let mut w = webhook(1, None);
        w.url = "http://127.0.0.1:1/hook".to_owned();
        let reason = notifier.deliver(&w, &event()).await.expect_err("refused");
        assert!(
            !reason.contains("127.0.0.1"),
            "reason must not contain the URL: {reason}"
        );
    }

    /// Link-local and metadata targets are refused even though the test notifier
    /// allows private addresses, exactly like NZB fetches.
    #[tokio::test]
    async fn ssrf_refusals_apply_to_webhooks() {
        let notifier = notifier().await;
        for url in [
            "http://169.254.169.254/latest/meta-data",
            "http://[fe80::1]/hook",
        ] {
            let mut w = webhook(1, None);
            w.url = url.to_owned();
            let reason = notifier.deliver(&w, &event()).await.expect_err("refused");
            assert!(
                reason.contains("link-local") || reason.contains("local or private"),
                "{reason}"
            );
        }
    }

    #[tokio::test]
    async fn ntfy_sends_plain_body_and_bearer_not_signature() {
        let (port, server) = receiver().await;
        let notifier = notifier().await;
        let mut w = webhook(port, Some("ntfy-token"));
        w.format = WebhookFormat::Ntfy;
        notifier.deliver(&w, &event()).await.expect("delivery");
        let (head, body) = server.await.expect("server");
        assert_eq!(
            body.as_ref(),
            b"Import failed: The import failed: provider timed out"
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer ntfy-token")
        );
        assert!(!head.to_ascii_lowercase().contains("x-signature"));
    }

    #[tokio::test]
    async fn gotify_sends_title_message_priority() {
        let (port, server) = receiver().await;
        let notifier = notifier().await;
        let mut w = webhook(port, None);
        w.format = WebhookFormat::Gotify;
        notifier.deliver(&w, &event()).await.expect("delivery");
        let (_, body) = server.await.expect("server");
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("json payload");
        assert_eq!(payload["title"], "Import failed");
        assert_eq!(payload["message"], "The import failed: provider timed out");
        assert_eq!(payload["priority"], 5);
        assert!(payload.get("event").is_none());
    }
}
