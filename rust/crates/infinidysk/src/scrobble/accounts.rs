//! #1381: connecting an access link to a Trakt account by Trakt's device flow.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use infinidysk_db::{Db, ScrobbleAccount, now_ms};
use uuid::Uuid;

use super::send::{App, TRAKT};
use crate::watchlists::item::SourceError;
use crate::watchlists::trakt::{DeviceCode, Poll, Trakt};

/// How long Trakt is left alone after it asked for slower polling.
const SLOW_DOWN: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct Pending {
    code: String,
    until: Instant,
    /// Polls before this answer `pending` without asking Trakt.
    not_before: Instant,
}

/// The account rows and the logins that are waiting for their person.
pub struct Accounts {
    db: Db,
    base: String,
    /// The logins in progress, by access token.
    codes: Mutex<HashMap<Uuid, Pending>>,
}

impl Accounts {
    #[must_use]
    pub fn new(db: Db, base: &str) -> Self {
        Self {
            db,
            base: base.to_owned(),
            codes: Mutex::new(HashMap::new()),
        }
    }

    fn trakt<'a>(&'a self, app: &'a App) -> Trakt<'a> {
        Trakt {
            base: &self.base,
            client_id: &app.client_id,
            client_secret: &app.client_secret,
        }
    }

    fn codes(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Pending>> {
        self.codes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the login of `token_id`: its person opens the link and types the code.
    pub async fn start(&self, token_id: Uuid, app: &App) -> Result<DeviceCode, SourceError> {
        let code = self.trakt(app).device_code().await?;
        let until = Instant::now() + Duration::from_secs(code.expires_in);
        self.codes().insert(
            token_id,
            Pending {
                code: code.device_code.clone(),
                until,
                not_before: Instant::now(),
            },
        );
        Ok(code)
    }

    /// `pending`, `connected`, `denied`, `expired` or `no_code`.
    pub async fn poll(&self, token_id: Uuid, app: &App) -> Result<&'static str, SourceError> {
        let Some(pending) = self.codes().get(&token_id).cloned() else {
            return Ok("no_code");
        };
        if pending.until <= Instant::now() {
            self.codes().remove(&token_id);
            return Ok("expired");
        }
        if pending.not_before > Instant::now() {
            return Ok("pending");
        }
        let (state, tokens) = match self.trakt(app).poll(&pending.code, now_ms()).await? {
            Poll::Pending => return Ok("pending"),
            Poll::SlowDown => {
                if let Some(pending) = self.codes().get_mut(&token_id) {
                    pending.not_before = Instant::now() + SLOW_DOWN;
                }
                return Ok("pending");
            }
            Poll::Denied => ("denied", None),
            Poll::Expired => ("expired", None),
            Poll::Done(tokens) => ("connected", Some(tokens)),
        };
        self.codes().remove(&token_id);
        if let Some(tokens) = tokens {
            self.db
                .save_scrobble_account(&ScrobbleAccount {
                    token_id,
                    service: TRAKT.to_owned(),
                    access_token: tokens.access_token,
                    refresh_token: tokens.refresh_token,
                    expires_at: tokens.expires_at,
                    enabled: true,
                    disconnected: false,
                    connected_at: now_ms(),
                    updated_at: now_ms(),
                })
                .await
                .map_err(|e| {
                    tracing::warn!(service = TRAKT, reason = %e, "could not store the login");
                    SourceError::Failed("The login could not be stored".to_owned())
                })?;
        }
        Ok(state)
    }

    /// Switches reporting for `token_id` on or off. `false` when it has no account.
    pub async fn set_enabled(
        &self,
        token_id: Uuid,
        enabled: bool,
    ) -> Result<bool, infinidysk_db::Error> {
        let Some(mut account) = self.db.scrobble_account(token_id, TRAKT).await? else {
            return Ok(false);
        };
        account.enabled = enabled;
        account.updated_at = now_ms();
        self.db.save_scrobble_account(&account).await?;
        Ok(true)
    }

    /// Forgets the login of `token_id`. `false` when it had none.
    pub async fn disconnect(&self, token_id: Uuid) -> Result<bool, infinidysk_db::Error> {
        self.codes().remove(&token_id);
        self.db.delete_scrobble_account(token_id, TRAKT).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrobble::send::App;
    use axum::routing::post;
    use axum::{Json, Router};
    use infinidysk_db::hash_nntp_token;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};
    use uuid::Uuid;

    async fn accounts(poll_status: Arc<AtomicU16>) -> (Accounts, Db, Uuid) {
        let app = Router::new()
            .route(
                "/oauth/device/code",
                post(|| async {
                    Json(json!({"device_code": "dev", "user_code": "ABCD",
                        "verification_url": "https://example.invalid", "expires_in": 600,
                        "interval": 5}))
                }),
            )
            .route(
                "/oauth/device/token",
                post(move || {
                    let status = poll_status.load(Ordering::Relaxed);
                    async move {
                        (
                            axum::http::StatusCode::from_u16(status).unwrap(),
                            Json(json!({"access_token": "a", "refresh_token": "r",
                                "expires_in": 100})),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let db = Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!("infinidysk-scrobble-acc-{}.sqlite", Uuid::new_v4()))
                .display()
        ))
        .await
        .unwrap();
        let token = Uuid::new_v4();
        db.create_addon_token(token, "someone", "prof", &hash_nntp_token("t"), 1)
            .await
            .unwrap();
        (Accounts::new(db.clone(), &base), db, token)
    }

    fn app() -> App {
        App {
            client_id: "id".to_owned(),
            client_secret: "secret".to_owned(),
        }
    }

    #[tokio::test]
    async fn an_approved_code_connects_the_token_switched_on() {
        let status = Arc::new(AtomicU16::new(400));
        let (accounts, db, token) = accounts(Arc::clone(&status)).await;
        assert_eq!(accounts.poll(token, &app()).await.unwrap(), "no_code");
        let code = accounts.start(token, &app()).await.unwrap();
        assert_eq!(code.user_code, "ABCD");
        assert_eq!(accounts.poll(token, &app()).await.unwrap(), "pending");
        status.store(200, Ordering::Relaxed);
        assert_eq!(accounts.poll(token, &app()).await.unwrap(), "connected");
        let account = db.scrobble_account(token, "trakt").await.unwrap().unwrap();
        assert!(account.enabled && !account.disconnected);
        assert_eq!(account.access_token, "a");
        assert_eq!(accounts.poll(token, &app()).await.unwrap(), "no_code");
    }

    #[tokio::test]
    async fn a_slow_down_is_obeyed_before_trakt_is_asked_again() {
        let status = Arc::new(AtomicU16::new(429));
        let (accounts, _db, token) = accounts(Arc::clone(&status)).await;
        accounts.start(token, &app()).await.unwrap();
        assert_eq!(accounts.poll(token, &app()).await.unwrap(), "pending");
        status.store(200, Ordering::Relaxed);
        assert_eq!(accounts.poll(token, &app()).await.unwrap(), "pending");
    }

    #[tokio::test]
    async fn a_refused_code_connects_nothing() {
        let status = Arc::new(AtomicU16::new(418));
        let (accounts, db, token) = accounts(status).await;
        accounts.start(token, &app()).await.unwrap();
        assert_eq!(accounts.poll(token, &app()).await.unwrap(), "denied");
        assert!(db.scrobble_account(token, "trakt").await.unwrap().is_none());
    }
}
