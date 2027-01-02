//! #1381: delivering a start or a stop to Trakt: the account, its refresh and the retries.
//! Nothing here is on the path of a playback; a queue in front of it keeps it that way.

use std::time::Duration;

use infinidysk_db::{Db, ScrobbleAccount, now_ms};
use serde_json::Value;
use uuid::Uuid;

use crate::watchlists::item::SourceError;
use crate::watchlists::trakt::{REFRESH_MARGIN_MS, Trakt};

/// The service name of the account rows.
pub const TRAKT: &str = "trakt";
/// How often one report is tried.
const ATTEMPTS: u32 = 3;
/// The longest wait a busy service may ask for before the next try.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// The credentials of the user's own Trakt app.
#[derive(Clone)]
pub struct App {
    pub client_id: String,
    pub client_secret: String,
}

impl App {
    #[must_use]
    pub fn is_set(&self) -> bool {
        !self.client_id.is_empty() && !self.client_secret.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
}

impl Action {
    const fn path(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// One report to deliver.
#[derive(Clone, Debug)]
pub struct Job {
    pub token_id: Uuid,
    /// The login the play began under ([`ScrobbleAccount::connected_at`]).
    pub connected_at: i64,
    pub action: Action,
    /// `{"movie": {...}}` or `{"show": {...}, "episode": {...}}`.
    pub media: Value,
    pub progress: f64,
}

/// What became of a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivered {
    Sent,
    /// No account, or it is switched off or disconnected.
    Skipped,
    /// The login is gone; the account has to be connected again.
    Disconnected,
    Failed,
}

pub struct Sender {
    db: Db,
    pub(super) base: String,
    pub(super) retry_delay: Duration,
}

impl Sender {
    #[must_use]
    pub fn new(db: Db, base: &str) -> Self {
        Self {
            db,
            base: base.to_owned(),
            retry_delay: Duration::from_secs(5),
        }
    }

    /// Delivers one report, refreshing the login and retrying as needed. Logs the service
    /// and the outcome only.
    pub async fn deliver(&self, job: &Job, app: &App) -> Delivered {
        let mut account = match self.db.scrobble_account(job.token_id, TRAKT).await {
            Ok(Some(a)) if a.enabled && !a.disconnected && a.connected_at == job.connected_at => a,
            Ok(_) => return Delivered::Skipped,
            Err(e) => {
                tracing::warn!(service = TRAKT, reason = %e, "could not read the scrobble account");
                return Delivered::Failed;
            }
        };
        if !app.is_set() {
            return Delivered::Skipped;
        }
        let trakt = Trakt {
            base: &self.base,
            client_id: &app.client_id,
            client_secret: &app.client_secret,
        };
        let mut body = job.media.clone();
        body["progress"] = serde_json::json!((job.progress * 10.0).round() / 10.0);
        let mut refreshed = false;
        if account.expires_at.saturating_sub(now_ms()) < REFRESH_MARGIN_MS {
            match self.refresh(&trakt, &mut account).await {
                Ok(()) => refreshed = true,
                Err(SourceError::NeedsReconnect) => return self.disconnect(account).await,
                // The old token may still be good for a while.
                Err(e) => tracing::debug!(service = TRAKT, reason = %e, "could not refresh yet"),
            }
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut wait = self.retry_delay * attempt;
            match trakt
                .scrobble(&account.access_token, job.action.path(), &body)
                .await
            {
                // 409: this play is already reported.
                Ok((200 | 201 | 409, _)) => {
                    tracing::debug!(
                        service = TRAKT,
                        action = job.action.path(),
                        "playback reported"
                    );
                    return Delivered::Sent;
                }
                Ok((401, _)) if !refreshed => match self.refresh(&trakt, &mut account).await {
                    Ok(()) => {
                        refreshed = true;
                        attempt -= 1;
                        continue;
                    }
                    Err(SourceError::NeedsReconnect) => return self.disconnect(account).await,
                    Err(e) => {
                        tracing::debug!(service = TRAKT, reason = %e, "could not refresh the login");
                    }
                },
                Ok((401, _)) => return self.disconnect(account).await,
                Ok((429 | 500..=599, retry_after)) => {
                    if let Some(seconds) = retry_after {
                        wait = Duration::from_secs(seconds).min(MAX_WAIT);
                    }
                }
                Ok((status, _)) => {
                    tracing::warn!(
                        service = TRAKT,
                        status,
                        "the service refused a playback report"
                    );
                    return Delivered::Failed;
                }
                Err(e) => {
                    tracing::debug!(service = TRAKT, reason = %e, "could not report the playback");
                }
            }
            if attempt >= ATTEMPTS {
                tracing::warn!(service = TRAKT, "gave up reporting a playback");
                return Delivered::Failed;
            }
            tokio::time::sleep(wait).await;
        }
    }

    async fn refresh(
        &self,
        trakt: &Trakt<'_>,
        account: &mut ScrobbleAccount,
    ) -> Result<(), SourceError> {
        let tokens = trakt.refresh(&account.refresh_token, now_ms()).await?;
        account.access_token = tokens.access_token;
        account.refresh_token = tokens.refresh_token;
        account.expires_at = tokens.expires_at;
        account.updated_at = now_ms();
        if let Err(e) = self.db.save_scrobble_account(account).await {
            tracing::warn!(service = TRAKT, reason = %e, "could not store the refreshed login");
        }
        Ok(())
    }

    async fn disconnect(&self, mut account: ScrobbleAccount) -> Delivered {
        account.disconnected = true;
        account.updated_at = now_ms();
        if let Err(e) = self.db.save_scrobble_account(&account).await {
            tracing::warn!(service = TRAKT, reason = %e, "could not mark the account disconnected");
        }
        tracing::warn!(
            service = TRAKT,
            "the service refused the login; connect the account again"
        );
        Delivered::Disconnected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::extract::{Request, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use infinidysk_db::{ScrobbleAccount, hash_nntp_token};
    use serde_json::{Value, json};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    /// One request the stub saw: path, bearer token and body.
    type Seen = (String, String, Value);

    #[derive(Default)]
    struct Stub {
        seen: Mutex<Vec<Seen>>,
        /// Status of each next scrobble call; 201 once empty.
        answers: Mutex<VecDeque<u16>>,
        refresh_status: Mutex<u16>,
    }

    async fn answer(State(stub): State<Arc<Stub>>, request: Request) -> impl IntoResponse {
        let path = request.uri().path().to_owned();
        let bearer = request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let bytes = axum::body::to_bytes(request.into_body(), 10_000)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        stub.seen.lock().unwrap().push((path.clone(), bearer, body));
        if path == "/oauth/token" {
            let status = *stub.refresh_status.lock().unwrap();
            let status = StatusCode::from_u16(if status == 0 { 200 } else { status }).unwrap();
            return (
                status,
                json!({"access_token": "new", "refresh_token": "r2", "expires_in": 7_776_000})
                    .to_string(),
            );
        }
        let status = stub.answers.lock().unwrap().pop_front().unwrap_or(201);
        (StatusCode::from_u16(status).unwrap(), String::from("{}"))
    }

    struct Fixture {
        db: Db,
        stub: Arc<Stub>,
        sender: Sender,
        token: Uuid,
    }

    async fn fixture(expires_at: i64) -> Fixture {
        let db = Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!(
                    "infinidysk-scrobble-send-{}.sqlite",
                    Uuid::new_v4()
                ))
                .display()
        ))
        .await
        .unwrap();
        let stub = Arc::new(Stub::default());
        let app = Router::new().fallback(answer).with_state(Arc::clone(&stub));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let token = Uuid::new_v4();
        db.create_addon_token(token, "someone", "prof", &hash_nntp_token("t"), 1)
            .await
            .unwrap();
        db.save_scrobble_account(&ScrobbleAccount {
            token_id: token,
            service: "trakt".to_owned(),
            access_token: "old".to_owned(),
            refresh_token: "r1".to_owned(),
            expires_at,
            enabled: true,
            disconnected: false,
            connected_at: 1,
            updated_at: 1,
        })
        .await
        .unwrap();
        let mut sender = Sender::new(db.clone(), &base);
        sender.retry_delay = std::time::Duration::from_millis(1);
        Fixture {
            db,
            stub,
            sender,
            token,
        }
    }

    const FAR: i64 = i64::MAX;

    fn job(token: Uuid, action: Action) -> Job {
        Job {
            token_id: token,
            connected_at: 1,
            action,
            media: json!({"movie": {"ids": {"imdb": "tt0000001"}}}),
            progress: 42.5,
        }
    }

    fn app() -> App {
        App {
            client_id: "id".to_owned(),
            client_secret: "secret".to_owned(),
        }
    }

    impl Fixture {
        fn seen(&self) -> Vec<Seen> {
            self.stub.seen.lock().unwrap().clone()
        }

        fn answers(&self, statuses: &[u16]) {
            self.stub.answers.lock().unwrap().extend(statuses);
        }

        async fn account(&self) -> ScrobbleAccount {
            self.db
                .scrobble_account(self.token, "trakt")
                .await
                .unwrap()
                .unwrap()
        }
    }

    #[tokio::test]
    async fn start_and_stop_go_to_their_route_with_the_progress() {
        let f = fixture(FAR).await;
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Start), &app()).await,
            Delivered::Sent
        );
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Sent
        );
        let seen = f.seen();
        assert_eq!(seen[0].0, "/scrobble/start");
        assert_eq!(seen[1].0, "/scrobble/stop");
        assert_eq!(seen[1].1, "Bearer old");
        assert_eq!(
            seen[1].2,
            json!({"movie": {"ids": {"imdb": "tt0000001"}}, "progress": 42.5})
        );
    }

    #[tokio::test]
    async fn already_reported_is_success_and_is_not_repeated() {
        let f = fixture(FAR).await;
        f.answers(&[409]);
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Sent
        );
        assert_eq!(f.seen().len(), 1);
    }

    #[tokio::test]
    async fn a_report_for_a_login_that_was_replaced_is_not_sent() {
        let f = fixture(FAR).await;
        let mut account = f.account().await;
        account.connected_at += 1;
        f.db.save_scrobble_account(&account).await.unwrap();
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Skipped
        );
        assert_eq!(f.seen(), []);
    }

    #[tokio::test]
    async fn a_body_trakt_cannot_process_is_not_called_reported() {
        let f = fixture(FAR).await;
        f.answers(&[422]);
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Failed
        );
        assert_eq!(f.seen().len(), 1);
    }

    #[tokio::test]
    async fn too_many_requests_and_an_error_are_tried_again_and_then_given_up() {
        let f = fixture(FAR).await;
        f.answers(&[429, 500, 201]);
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Sent
        );
        f.answers(&[500, 500, 500]);
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Failed
        );
        assert_eq!(f.seen().len(), 6);
    }

    #[tokio::test]
    async fn a_refused_token_is_refreshed_once_and_the_new_pair_is_kept() {
        let f = fixture(FAR).await;
        f.answers(&[401]);
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Sent
        );
        assert_eq!(f.seen()[2].1, "Bearer new");
        assert_eq!(f.account().await.refresh_token, "r2");
        assert!(!f.account().await.disconnected);
    }

    #[tokio::test]
    async fn an_account_trakt_keeps_refusing_is_disconnected() {
        let f = fixture(FAR).await;
        f.answers(&[401, 401]);
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Disconnected
        );
        assert!(f.account().await.disconnected);
        let calls = f.seen().len();
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Stop), &app()).await,
            Delivered::Skipped
        );
        assert_eq!(f.seen().len(), calls);
    }

    #[tokio::test]
    async fn a_refused_refresh_disconnects_an_expired_account() {
        let f = fixture(0).await;
        *f.stub.refresh_status.lock().unwrap() = 400;
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Start), &app()).await,
            Delivered::Disconnected
        );
        assert_eq!(f.seen().len(), 1);
    }

    #[tokio::test]
    async fn a_switched_off_or_missing_account_sends_nothing() {
        let f = fixture(FAR).await;
        let mut account = f.account().await;
        account.enabled = false;
        f.db.save_scrobble_account(&account).await.unwrap();
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Start), &app()).await,
            Delivered::Skipped
        );
        assert_eq!(
            f.sender
                .deliver(&job(Uuid::new_v4(), Action::Start), &app())
                .await,
            Delivered::Skipped
        );
        assert_eq!(f.seen(), []);
    }

    #[tokio::test]
    async fn a_service_that_does_not_answer_fails_after_the_retries() {
        let mut f = fixture(FAR).await;
        f.sender.base = "http://127.0.0.1:1".to_owned();
        assert_eq!(
            f.sender.deliver(&job(f.token, Action::Start), &app()).await,
            Delivered::Failed
        );
    }
}
