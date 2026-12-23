//! Outbound user notifications (#68, #189). Health, repair, watchtower and import
//! results publish [`Event`]s on a broadcast bus held by the [`Notifier`]; the
//! notifier delivers each event to the enabled webhooks from
//! `notifications.webhooks`, best-effort and off the hot path: a slow or dead
//! endpoint never blocks playback, repair or import. Delivery subjects every URL to
//! the same SSRF protections as NZB fetches (see [`crate::fetch`]), signs generic
//! payloads with `X-Signature: sha256=HMAC(secret, body)` when a secret is set, and
//! keeps the last attempt per webhook in the database for the UI. Payloads carry ids
//! (`item`) and only the names [`labels`] allows, never secrets.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use hmac::{Hmac, KeyInit as _, Mac as _};
use infinidysk_db::Db;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, RwLock, broadcast};
use tokio::time::sleep_until;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use utoipa::ToSchema;

use crate::config::{ConfigStore, Webhook, WebhookFormat};
use crate::fetch::{self, Policy};
use crate::media_scan::Trigger;

/// How many times one event is sent to one webhook before it is given up on.
const ATTEMPTS: u32 = 3;
/// Wait before the second and third attempt.
const BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// One attempt may not hang the notifier.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a `Retry-After` can stretch the wait before the next attempt, so a test
/// send or a busy bus is never held for long by a distant date.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(30);
/// Most of a receipt body that is read; a larger one is not a receipt.
const RECEIPT_MAX: usize = 64 * 1024;
/// How long a webhook whose credentials a service refused stays quiet.
const CREDENTIAL_PAUSE: Duration = Duration::from_mins(10);
/// Bus capacity; emitters never wait on it.
const BUS: usize = 256;
/// How long one (surface, path, client) stays quiet after its first `write.rejected`
/// event, so a media server that keeps writing cannot spam the webhooks.
pub(crate) const REJECTION_WINDOW: Duration = Duration::from_mins(10);
/// Distinct rejection keys remembered before the expired ones are dropped.
const REJECTION_KEYS: usize = 1024;
/// Events kept for the SAB API's `warnings` answer, newest last.
const RECENT: usize = 32;
/// How long finished imports are collected before one `queue.import.completed` event
/// tells about all of them. The first import of a group opens the window.
pub(crate) const IMPORT_GROUP_WINDOW: Duration = Duration::from_secs(30);
/// Imports one group holds; a full group is sent at once.
const IMPORT_GROUP_MAX: usize = 100;
/// Imports a grouped message names before it only counts the rest.
const IMPORTS_NAMED: usize = 3;

pub(crate) mod labels;

/// The kinds a webhook subscribes to, and the SAB `warnings` severities; the enum lives in
/// `infinidysk-settings` because the notification settings list it.
pub use infinidysk_settings::EventKind;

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
    /// Which refused writes already had their event.
    rejected: Throttle,
    /// Webhooks whose service refused the credentials: the settings they were refused
    /// with and when they may be tried again.
    paused: Mutex<HashMap<String, (u64, Instant)>>,
    /// The newest events, oldest first, for the SAB API's `warnings` answer.
    recent: Mutex<VecDeque<Event>>,
    /// Tells media servers to rescan after an import (#568).
    scanner: crate::media_scan::MediaScanner,
    /// Who is watching on those servers (#792).
    playback: crate::playback::Playback,
    /// Taken while one task waits for follow-up scans.
    scan_timer: AtomicBool,
    /// Wakes the loop for a scan of folders an Arr imported into (#801).
    scan_wake: Notify,
    /// How long [`ImportGroup`] collects finished imports.
    import_window: Duration,
}

/// Finished imports waiting for their group to be sent as one event. The first import
/// opens the window; a job counts once however often it is reported.
#[derive(Default)]
struct ImportGroup {
    /// Jobs seen in this group, by id.
    jobs: HashSet<String>,
    /// Imports that carry no job id; each counts on its own.
    anonymous: usize,
    /// The first [`IMPORTS_NAMED`] imports: their line and job.
    named: Vec<(String, Option<String>)>,
    /// When the group is sent.
    flush_at: Option<tokio::time::Instant>,
}

impl ImportGroup {
    fn add(&mut self, event: &Event, window: Duration) {
        let counted = if let Some(job) = &event.item {
            self.jobs.insert(job.clone())
        } else {
            self.anonymous += 1;
            true
        };
        if counted && self.named.len() < IMPORTS_NAMED {
            self.named.push((event.message.clone(), event.item.clone()));
        }
        if counted && self.flush_at.is_none() {
            self.flush_at = Some(tokio::time::Instant::now() + window);
        }
    }

    fn len(&self) -> usize {
        self.jobs.len() + self.anonymous
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn is_full(&self) -> bool {
        self.len() >= IMPORT_GROUP_MAX
    }

    /// When the group is due; now for an empty one, which is never waited on.
    fn deadline(&self) -> tokio::time::Instant {
        self.flush_at.unwrap_or_else(tokio::time::Instant::now)
    }

    /// The event for everything collected, and an empty group. A group of one names its
    /// import and keeps its job; a larger one counts them and names the first few.
    fn take(&mut self) -> Option<Event> {
        let count = self.len();
        let mut named = std::mem::take(&mut self.named);
        *self = Self::default();
        let (message, item) = match count {
            0 => return None,
            1 => {
                let (line, item) = named.pop().unwrap_or_default();
                (format!("Import completed.\n{line}"), item)
            }
            _ => {
                let mut message = format!("{count} imports completed.");
                for (line, _) in &named {
                    message.push_str("\n• ");
                    message.push_str(line);
                }
                if count > named.len() {
                    let _ = write!(message, "\n… and {} more", count - named.len());
                }
                (message, None)
            }
        };
        Some(Event {
            kind: EventKind::QueueImportCompleted,
            message,
            timestamp_ms: now_ms(),
            item,
        })
    }
}

/// Remembers when each (surface, path, client) last fired a `write.rejected` event.
#[derive(Default)]
pub(crate) struct Throttle {
    seen: Mutex<HashMap<String, Instant>>,
}

impl Throttle {
    /// Whether `key` may fire at `now`; records the moment when it may.
    pub(crate) fn due(&self, key: &str, now: Instant) -> bool {
        self.due_within(key, now, REJECTION_WINDOW)
    }

    /// Like [`due`](Self::due) for a window of `window` instead of [`REJECTION_WINDOW`].
    pub(crate) fn due_within(&self, key: &str, now: Instant, window: Duration) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(last) = seen.get(key)
            && now.saturating_duration_since(*last) < window
        {
            return false;
        }
        if seen.len() >= REJECTION_KEYS {
            // Windows differ per key, so the longest one decides what is expired.
            seen.retain(|_, last| now.saturating_duration_since(*last) < REJECTION_WINDOW);
        }
        seen.insert(key.to_owned(), now);
        true
    }

    /// How long until `key` is due again at `now` for a window of `window`; `None` when it
    /// is due already.
    pub(crate) fn remaining(&self, key: &str, now: Instant, window: Duration) -> Option<Duration> {
        let last = *self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)?;
        let elapsed = now.saturating_duration_since(last);
        window.checked_sub(elapsed).filter(|left| !left.is_zero())
    }
}

/// The one task waiting for follow-up scans holds this; dropping it frees the timer, also when
/// that task is cancelled or panics, so later imports can wait again.
struct ScanTimer<'a>(&'a AtomicBool);

impl<'a> ScanTimer<'a> {
    /// Takes the timer, or `None` when another task holds it.
    fn take(flag: &'a AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::AcqRel)).then_some(Self(flag))
    }
}

impl Drop for ScanTimer<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn now_ms() -> i64 {
    crate::metrics::unix_ms(SystemTime::now())
}

impl Notifier {
    /// Collects finished imports for `window` instead of [`IMPORT_GROUP_WINDOW`].
    #[must_use]
    pub fn with_import_window(mut self, window: Duration) -> Self {
        self.import_window = window;
        self
    }

    pub fn new(config: Arc<RwLock<ConfigStore>>, db: Db) -> Result<Self, reqwest::Error> {
        let (tx, _) = broadcast::channel(BUS);
        Ok(Self {
            tx,
            strict: fetch::webhook_client(&Policy::default())?,
            relaxed: fetch::webhook_client(&Policy {
                allow_private: true,
                ..Policy::default()
            })?,
            scanner: crate::media_scan::MediaScanner::new(Arc::clone(&config))?,
            playback: crate::playback::Playback::new(Arc::clone(&config))?,
            scan_timer: AtomicBool::new(false),
            scan_wake: Notify::new(),
            import_window: IMPORT_GROUP_WINDOW,
            config,
            db,
            rejected: Throttle::default(),
            paused: Mutex::new(HashMap::new()),
            recent: Mutex::new(VecDeque::new()),
        })
    }

    /// The playback sessions of the configured media servers.
    pub fn playback(&self) -> &crate::playback::Playback {
        &self.playback
    }

    /// The bus emitters publish on. Sending never fails an emitter: with no receiver
    /// the event is dropped.
    pub fn sender(&self) -> broadcast::Sender<Event> {
        self.tx.clone()
    }

    /// Publishes one event; called once per occurrence, so each event fires at most
    /// once. Best-effort: never blocks, never errors.
    pub fn emit(&self, kind: EventKind, message: impl Into<String>, item: Option<String>) {
        let event = Event {
            kind,
            message: message.into(),
            timestamp_ms: now_ms(),
            item,
        };
        // An import per job would bury the warnings the SAB API reports.
        if event.kind != EventKind::QueueImportCompleted {
            let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
            if recent.len() >= RECENT {
                recent.pop_front();
            }
            recent.push_back(event.clone());
        }
        let _ = self.tx.send(event);
    }

    /// Publishes one finished import; `line` names it in the grouped message.
    pub fn emit_import(&self, line: String, item: Option<String>) {
        self.emit(EventKind::QueueImportCompleted, line, item);
    }

    /// The newest [`RECENT`] events, newest first.
    #[must_use]
    pub fn recent(&self) -> Vec<Event> {
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.iter().rev().cloned().collect()
    }

    /// Forgets the events [`recent`](Self::recent) reports; new ones still arrive.
    pub fn clear_recent(&self) {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.clear();
    }

    /// Publishes a write the read-only surface refused, at most once per (surface,
    /// path, client) in [`REJECTION_WINDOW`]; the surface logs every attempt itself.
    pub fn reject_write(&self, surface: &str, path: &str, client: &str) {
        if !self
            .rejected
            .due(&format!("{surface}|{path}|{client}"), Instant::now())
        {
            return;
        }
        let who = if client.is_empty() {
            String::new()
        } else {
            format!(" (client: {client})")
        };
        self.emit(
            EventKind::WriteRejected,
            format!("A write to {path} was refused: the {surface} is read-only{who}."),
            None,
        );
    }

    /// Receives events and delivers them until `cancel` ends the process.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut rx = self.tx.subscribe();
        let mut imports = ImportGroup::default();
        loop {
            let event = tokio::select! {
                () = cancel.cancelled() => return,
                () = sleep_until(imports.deadline()), if !imports.is_empty() => {
                    if let Some(event) = imports.take() {
                        self.dispatch(&event).await;
                    }
                    continue;
                }
                () = self.scan_wake.notified() => {
                    let this = Arc::clone(&self);
                    let cancel = cancel.clone();
                    tokio::spawn(async move { this.scan_media(cancel, Trigger::Paths).await });
                    continue;
                }
                event = rx.recv() => match event {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!(reason = "the notification bus lagged and dropped events", dropped = n, "notifications");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            };
            if event.kind == EventKind::QueueImportCompleted {
                // The media servers hear of every import at once; only the message to the
                // webhooks waits for its group.
                let this = Arc::clone(&self);
                let cancel = cancel.clone();
                tokio::spawn(async move { this.scan_media(cancel, Trigger::Import).await });
                imports.add(&event, self.import_window);
                if imports.is_full()
                    && let Some(event) = imports.take()
                {
                    self.dispatch(&event).await;
                }
                continue;
            }
            self.dispatch(&event).await;
        }
    }

    /// Asks the media servers to rescan and reports each failure as a warning event. A server
    /// still inside its scan window is not dropped: it gets one follow-up scan when the window
    /// ends, so the last imports of a burst (a season pack) still reach the library. One task
    /// at a time waits for those follow-ups; the others return after their own round.
    async fn scan_media(&self, cancel: CancellationToken, trigger: Trigger) {
        let mut wait = self.scan_round(self.scanner.scan(trigger).await);
        loop {
            if wait.is_none() {
                return;
            }
            let Some(timer) = ScanTimer::take(&self.scan_timer) else {
                return;
            };
            while let Some(left) = wait {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(left + crate::media_scan::FOLLOW_UP_MARGIN) => {}
                }
                wait = self.scan_round(self.scanner.scan(Trigger::FollowUp).await);
            }
            drop(timer);
            // An import may have queued a follow-up after the last round and seen the timer
            // still taken; look once more so it is not left waiting for the next import.
            wait = self.scanner.next_follow_up(Instant::now());
        }
    }

    /// A folder a media server should look at: one an Arr imported into, or one we handed
    /// off. Servers in `paths` mode scan it within seconds; the others ignore it (#801).
    pub fn note_scan_path(&self, path: &str) {
        self.scanner.note_path(path);
        self.scan_wake.notify_one();
    }

    /// Reports the failures of one scan round and passes on its wait for the next.
    fn scan_round(&self, round: crate::media_scan::Round) -> Option<Duration> {
        for failure in round.failures {
            self.emit(
                EventKind::MediaScanFailed,
                format!(
                    "{} did not start a scan: {}",
                    failure.server, failure.reason
                ),
                None,
            );
        }
        round.follow_up
    }

    /// Checks one configured media server without scanning (`Err` carries the reason).
    pub async fn test_media_server(&self, id: &str) -> Result<(), String> {
        self.scanner.test(id).await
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
        for webhook in webhooks.iter().filter(|w| {
            w.enabled
                && (w.events.contains(&event.kind)
                    || (w.events.is_empty() && event.kind.in_default_set()))
        }) {
            if self.is_paused(webhook) {
                continue;
            }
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
        let policy = Policy {
            allow_private,
            ..Policy::default()
        };
        fetch::allowed(&url, &policy)?;
        let client = if allow_private {
            &self.relaxed
        } else {
            &self.strict
        };
        let (body, content_type, signature, bearer) = encode(webhook, event)?;
        let mut url = url;
        if webhook.format == WebhookFormat::Discord
            && !url.query_pairs().any(|(key, _)| key == "wait")
        {
            // Without it Discord answers 204 before it has a message to report.
            url.query_pairs_mut().append_pair("wait", "true");
        }
        let mut last = String::new();
        let mut hint = None;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                let wait = BACKOFF[(attempt - 1) as usize]
                    .max(hint.take().unwrap_or_default())
                    .min(RETRY_AFTER_MAX);
                tokio::time::sleep(wait).await;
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
                Ok(Ok(response)) => match self.judge(webhook, response).await {
                    Verdict::Delivered => return Ok(()),
                    Verdict::Retry(reason, after) => {
                        last = reason;
                        hint = after;
                    }
                    Verdict::Stop(reason) => return Err(reason),
                },
                Ok(Err(error)) => last = delivery_reason(&error),
                Err(_) => last = String::from("The endpoint did not answer within 10 seconds."),
            }
        }
        Err(last)
    }

    /// Reads what a service answered: delivered, worth another try, or not worth one.
    async fn judge(&self, webhook: &Webhook, response: reqwest::Response) -> Verdict {
        let status = response.status();
        if status.is_success() {
            if webhook.format != WebhookFormat::Discord {
                return Verdict::Delivered;
            }
            // Only a 200 carrying the posted message is Discord's receipt.
            let Some(body) = read_receipt(response).await else {
                // The post went through; a retry could show it twice.
                warn!(webhook = %webhook.id, "Discord's receipt could not be read");
                return Verdict::Delivered;
            };
            let has_id = status == StatusCode::OK
                && serde_json::from_slice::<serde_json::Value>(&body)
                    .is_ok_and(|v| v.get("id").is_some_and(|id| !id.is_null()));
            return if has_id {
                Verdict::Delivered
            } else {
                Verdict::Retry(
                    "Discord did not confirm the message; check the webhook URL.".to_owned(),
                    None,
                )
            };
        }
        if webhook.format == WebhookFormat::Pushover && status == StatusCode::BAD_REQUEST {
            let body = read_receipt(response).await.unwrap_or_default();
            return match pushover_refusal(&body) {
                Refusal::Notice(errors) => {
                    Verdict::Stop(format!("Pushover rejected this notice: {errors}."))
                }
                Refusal::Credentials => {
                    self.pause(webhook);
                    Verdict::Stop(format!(
                        "Pushover refused the application token or user key. Fix them and test the webhook; notices pause for {} minutes.",
                        CREDENTIAL_PAUSE.as_secs() / 60
                    ))
                }
            };
        }
        let after = (status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::SERVICE_UNAVAILABLE)
            .then(|| {
                let value = response.headers().get(reqwest::header::RETRY_AFTER)?;
                retry_after(value.to_str().ok()?, SystemTime::now())
            })
            .flatten();
        Verdict::Retry(format!("The endpoint answered {status}."), after)
    }

    /// What identifies the settings a service refused.
    fn fingerprint(webhook: &Webhook) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        webhook.url.hash(&mut hasher);
        webhook.recipient.hash(&mut hasher);
        webhook.secret.as_ref().map(|s| &s.0).hash(&mut hasher);
        hasher.finish()
    }

    fn pause(&self, webhook: &Webhook) {
        self.paused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                webhook.id.clone(),
                (
                    Self::fingerprint(webhook),
                    Instant::now() + CREDENTIAL_PAUSE,
                ),
            );
    }

    /// Whether a service refused these very credentials a moment ago; editing the webhook
    /// or testing it lifts the pause.
    fn is_paused(&self, webhook: &Webhook) -> bool {
        self.paused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&webhook.id)
            .is_some_and(|(print, until)| {
                *print == Self::fingerprint(webhook) && Instant::now() < *until
            })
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
        self.paused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&webhook.id);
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

/// What one answer means for the delivery.
enum Verdict {
    Delivered,
    /// Worth another attempt, after at least the given wait.
    Retry(String, Option<Duration>),
    /// A repeat cannot help.
    Stop(String),
}

/// The body of an answer, `None` when it is larger than [`RECEIPT_MAX`] or cut off.
async fn read_receipt(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > RECEIPT_MAX {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

/// Why Pushover answered 400.
enum Refusal {
    /// Only this notice's parameters are wrong (the errors).
    Notice(String),
    /// The token or user key is wrong, or the answer says nothing readable.
    Credentials,
}

fn pushover_refusal(body: &[u8]) -> Refusal {
    let errors: Vec<String> = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("errors")?.as_array().cloned())
        .map_or_else(Vec::new, |list| {
            list.iter()
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect()
        });
    let about_credentials = |e: &String| {
        let e = e.to_ascii_lowercase();
        e.contains("token") || e.contains("user") || e.contains("device")
    };
    if errors.is_empty() || errors.iter().any(about_credentials) {
        Refusal::Credentials
    } else {
        Refusal::Notice(clip(&errors.join("; "), 200))
    }
}

/// A `Retry-After` value (delay seconds or an HTTP date) as a wait from `now`; a date
/// in the past is no wait.
fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or_default())
}

/// The message to send: a blank one is replaced by the title, for the services that
/// refuse or mis-show an empty one.
fn message_or_title(event: &Event) -> &str {
    if event.message.trim().is_empty() {
        event.kind.title()
    } else {
        &event.message
    }
}

/// A built request: body, content type, optional `X-Signature` value, optional
/// bearer token.
type Encoded = (Vec<u8>, &'static str, Option<String>, Option<String>);

/// Longest message the chat formats carry; Discord allows more, Pushover less, and a
/// notification is a line or two.
const CHAT_TEXT_MAX: usize = 1000;

/// `text` cut to at most `max` characters, with an ellipsis when it was cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Slack and Telegram read `&`, `<` and `>` as markup.
fn escape_angle(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Keeps punctuation in names literal in an embed description, links included.
fn escape_discord(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '[' | ']' | '(' | ')'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// An `application/x-www-form-urlencoded` body.
fn form(pairs: &[(&str, &str)]) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                utf8_percent_encode(k, NON_ALPHANUMERIC),
                utf8_percent_encode(v, NON_ALPHANUMERIC)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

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
                message: message_or_title(event),
                priority: 5,
            })
            .map_err(|_| "The payload could not be serialized.".to_owned())?;
            Ok((body, "application/json", None, None))
        }
        WebhookFormat::Discord => {
            // Discord colors are decimal RGB: red for an error, amber for the rest.
            let color: u32 = if event.kind.severity() == "ERROR" {
                0x00E5_484D
            } else {
                0x00F5_A524
            };
            let body = serde_json::to_vec(&serde_json::json!({
                "username": "neodysk",
                "embeds": [{
                    "title": event.kind.title(),
                    "description": escape_discord(&clip(&event.message, CHAT_TEXT_MAX)),
                    "color": color,
                    "timestamp": jiff::Timestamp::from_millisecond(event.timestamp_ms)
                        .unwrap_or_else(|_| jiff::Timestamp::now())
                        .to_string(),
                }],
            }))
            .map_err(|_| "The payload could not be serialized.".to_owned())?;
            Ok((body, "application/json", None, None))
        }
        WebhookFormat::Slack => {
            let text = format!(
                "*{}*\n{}",
                escape_angle(event.kind.title()),
                escape_angle(&clip(&event.message, CHAT_TEXT_MAX))
            );
            let body = serde_json::to_vec(&serde_json::json!({ "text": text }))
                .map_err(|_| "The payload could not be serialized.".to_owned())?;
            Ok((body, "application/json", None, None))
        }
        WebhookFormat::Telegram => {
            let chat = webhook.recipient.trim();
            if chat.is_empty() {
                return Err("This Telegram webhook has no chat id.".to_owned());
            }
            let text = format!(
                "<b>{}</b>\n{}",
                escape_angle(event.kind.title()),
                escape_angle(&clip(&event.message, CHAT_TEXT_MAX))
            );
            let body = serde_json::to_vec(&serde_json::json!({
                "chat_id": chat,
                "text": text,
                "parse_mode": "HTML",
                "disable_web_page_preview": true,
            }))
            .map_err(|_| "The payload could not be serialized.".to_owned())?;
            Ok((body, "application/json", None, None))
        }
        WebhookFormat::Pushover => {
            let user = webhook.recipient.trim();
            let token = webhook
                .secret
                .as_ref()
                .map(|s| s.0.as_str())
                .filter(|s| !s.is_empty());
            let Some(token) = token else {
                return Err("This Pushover webhook has no application token.".to_owned());
            };
            if user.is_empty() {
                return Err("This Pushover webhook has no user key.".to_owned());
            }
            let priority = if event.kind.severity() == "ERROR" {
                "1"
            } else {
                "0"
            };
            let body = form(&[
                ("token", token),
                ("user", user),
                ("title", event.kind.title()),
                ("message", &clip(message_or_title(event), CHAT_TEXT_MAX)),
                ("priority", priority),
            ]);
            Ok((
                body.into_bytes(),
                "application/x-www-form-urlencoded",
                None,
                None,
            ))
        }
        WebhookFormat::Ntfy => {
            let bearer = webhook
                .secret
                .as_ref()
                .filter(|s| !s.0.is_empty())
                .map(|secret| format!("Bearer {}", secret.0));
            let mut body = event.kind.title().as_bytes().to_vec();
            if !event.message.trim().is_empty() {
                body.extend_from_slice(b": ");
                body.extend_from_slice(event.message.as_bytes());
            }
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
pub(crate) fn delivery_reason(error: &reqwest::Error) -> String {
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

/// Checks one saved media server's URL and token without starting a scan.
#[utoipa::path(post, path = "/api/v1/notifications/media-servers/test", tag = "notifications",
    request_body = TestRequest,
    responses(
        (status = 200, body = TestResult),
        (status = 404, body = crate::admin::ApiError, description = "Unknown media server id"),
    ))]
pub async fn post_media_server_test(
    State(admin): State<Arc<crate::admin::Admin>>,
    Json(request): Json<TestRequest>,
) -> Result<Json<TestResult>, (StatusCode, Json<crate::admin::ApiError>)> {
    match admin.notifier.test_media_server(&request.id).await {
        Ok(()) => Ok(Json(TestResult {
            ok: true,
            error: None,
        })),
        Err(reason) if reason == crate::media_scan::NO_SERVER => Err((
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
        .route(
            "/api/v1/notifications/media-servers/test",
            post(post_media_server_test),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import(job: Option<&str>) -> Event {
        Event {
            kind: EventKind::QueueImportCompleted,
            message: format!("job {}", job.unwrap_or("?")),
            timestamp_ms: 0,
            item: job.map(str::to_owned),
        }
    }

    #[test]
    fn one_import_keeps_its_own_message_and_job() {
        let mut group = ImportGroup::default();
        group.add(&import(Some("7")), IMPORT_GROUP_WINDOW);
        let event = group.take().expect("one import");
        assert_eq!(event.message, "Import completed.\njob 7");
        assert_eq!(event.item.as_deref(), Some("7"));
        assert!(group.is_empty() && group.take().is_none());
    }

    #[test]
    fn many_imports_are_one_event_that_counts_each_job_once() {
        let mut group = ImportGroup::default();
        for job in ["1", "2", "2", "3"] {
            group.add(&import(Some(job)), IMPORT_GROUP_WINDOW);
        }
        group.add(&import(None), IMPORT_GROUP_WINDOW);
        let event = group.take().expect("a group");
        assert_eq!(
            event.message,
            "4 imports completed.\n• job 1\n• job 2\n• job 3\n… and 1 more"
        );
        assert_eq!(event.item, None);
        assert!(group.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_import_opens_the_window_and_later_ones_do_not_move_it() {
        let mut group = ImportGroup::default();
        group.add(&import(Some("1")), IMPORT_GROUP_WINDOW);
        let due = group.deadline();
        tokio::time::advance(Duration::from_secs(20)).await;
        group.add(&import(Some("2")), IMPORT_GROUP_WINDOW);
        assert_eq!(group.deadline(), due);
        group.take();
        group.add(&import(Some("3")), IMPORT_GROUP_WINDOW);
        assert!(group.deadline() > due, "a new group opens a new window");
    }

    #[test]
    fn a_full_group_is_due_at_once() {
        let mut group = ImportGroup::default();
        for job in 0..IMPORT_GROUP_MAX {
            assert!(!group.is_full());
            group.add(&import(Some(&job.to_string())), IMPORT_GROUP_WINDOW);
        }
        assert!(group.is_full());
    }

    #[test]
    fn retry_after_reads_seconds_and_http_dates() {
        let now = httpdate::parse_http_date("Fri, 18 Dec 2026 10:00:00 GMT").expect("date");
        assert_eq!(retry_after("7", now), Some(Duration::from_secs(7)));
        assert_eq!(retry_after(" 0 ", now), Some(Duration::ZERO));
        // IMF-fixdate, the obsolete RFC 850 form and asctime are all HTTP dates.
        for date in [
            "Fri, 18 Dec 2026 10:00:09 GMT",
            "Friday, 18-Dec-26 10:00:09 GMT",
            "Fri Dec 18 10:00:09 2026",
        ] {
            assert_eq!(
                retry_after(date, now),
                Some(Duration::from_secs(9)),
                "{date}"
            );
        }
        // A date in the past means retry now; anything else is ignored.
        assert_eq!(
            retry_after("Fri, 18 Dec 2026 09:00:00 GMT", now),
            Some(Duration::ZERO)
        );
        assert_eq!(retry_after("soon", now), None);
        assert_eq!(retry_after("-5", now), None);
    }

    #[test]
    fn pushover_400s_tell_a_bad_notice_from_a_bad_credential() {
        let notice = br#"{"errors":["message cannot be blank"],"status":0}"#;
        assert!(matches!(pushover_refusal(notice), Refusal::Notice(e) if e.contains("blank")));
        let token = br#"{"errors":["application token is invalid"],"status":0}"#;
        assert!(matches!(pushover_refusal(token), Refusal::Credentials));
        let user = br#"{"errors":["message cannot be blank","user identifier is invalid"]}"#;
        assert!(matches!(pushover_refusal(user), Refusal::Credentials));
        assert!(matches!(pushover_refusal(b"<html>"), Refusal::Credentials));
        assert!(matches!(pushover_refusal(b""), Refusal::Credentials));
    }

    #[test]
    fn event_kinds_serialize_as_dotted_names() {
        for kind in EventKind::ALL {
            let json = serde_json::to_string(&kind).expect("serializes");
            let back: EventKind = serde_json::from_str(&json).expect("round-trips");
            assert_eq!(back, kind);
            assert_eq!(
                back.as_str(),
                serde_json::from_str::<String>(&json).expect("a string")
            );
        }
        assert_eq!(
            serde_json::to_string(&EventKind::Par2RepairSucceeded).expect("serializes"),
            "\"par2.repair.succeeded\""
        );
        assert_eq!(EventKind::WriteRejected.as_str(), "write.rejected");
        assert_eq!(
            EventKind::WriteRejected.title(),
            "Write rejected (read-only)"
        );
    }

    #[test]
    fn failures_are_errors_and_the_rest_warns() {
        for kind in EventKind::ALL {
            assert!(matches!(kind.severity(), "WARNING" | "ERROR"), "{kind:?}");
        }
        assert_eq!(EventKind::HealthFailed.severity(), "ERROR");
        assert_eq!(EventKind::Takedown.severity(), "ERROR");
        assert_eq!(EventKind::HealthRepaired.severity(), "WARNING");
        assert_eq!(EventKind::WatchtowerFound.severity(), "WARNING");
    }

    #[test]
    fn the_scan_timer_is_freed_when_its_holder_unwinds() {
        let flag = AtomicBool::new(false);
        let held = ScanTimer::take(&flag).expect("free at first");
        assert!(ScanTimer::take(&flag).is_none(), "one holder at a time");
        drop(held);
        let unwound = std::panic::catch_unwind(|| {
            let _timer = ScanTimer::take(&flag).expect("free again");
            panic!("a scan round panicked");
        });
        assert!(unwound.is_err());
        assert!(
            ScanTimer::take(&flag).is_some(),
            "a panic does not leave the timer taken"
        );
    }

    #[test]
    fn one_refused_write_fires_one_event_per_window() {
        let throttle = Throttle::default();
        let start = Instant::now();
        assert!(throttle.due("webdav|/content/a.mkv|plex", start));
        assert!(
            !throttle.due("webdav|/content/a.mkv|plex", start + Duration::from_secs(1)),
            "a repeat inside the window stays quiet"
        );
        assert!(
            throttle.due(
                "webdav|/content/a.mkv|plex",
                start + REJECTION_WINDOW + Duration::from_secs(1)
            ),
            "the window opens again afterwards"
        );
        assert!(throttle.due("webdav|/content/b.mkv|plex", start));
        assert!(throttle.due("webdav|/content/a.mkv|jellyfin", start));
        assert!(throttle.due("fuse|/content/a.mkv|plex", start));
    }

    #[test]
    fn the_throttle_drops_expired_keys_instead_of_growing() {
        let throttle = Throttle::default();
        let start = Instant::now();
        for key in 0..REJECTION_KEYS {
            assert!(throttle.due(&format!("webdav|/content/{key}|plex"), start));
        }
        assert_eq!(
            throttle
                .seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            REJECTION_KEYS
        );
        let later = start + REJECTION_WINDOW + Duration::from_secs(1);
        assert!(throttle.due("webdav|/content/0|plex", later));
        assert_eq!(
            throttle
                .seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            1,
            "the expired keys are gone"
        );
    }

    #[test]
    fn discord_shows_names_literally_links_included() {
        assert_eq!(
            escape_discord("job__01__ [x](https://example.com)"),
            "job\\_\\_01\\_\\_ \\[x\\]\\(https://example.com\\)"
        );
    }

    #[test]
    fn chat_text_is_escaped_and_clipped() {
        assert_eq!(escape_angle("a <b> & c"), "a &lt;b&gt; &amp; c");
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("0123456789", 5), "0123…");
        assert_eq!(
            clip("äöüäöü", 4).chars().count(),
            4,
            "counted in characters"
        );
        assert_eq!(
            form(&[("a b", "ü&=")]),
            "a%20b=%C3%BC%26%3D",
            "keys and values are percent-encoded"
        );
    }
}
