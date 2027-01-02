//! #1381: connecting an access link to a service: by a device flow, or by an API key.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use infinidysk_db::{Db, ScrobbleAccount, now_ms};
use uuid::Uuid;

use super::mdblist::Mdblist;
use super::send::Apps;
use super::service::{Bases, Service};
use crate::watchlists::item::SourceError;
use crate::watchlists::simkl::Simkl;
use crate::watchlists::trakt::{DeviceCode, Poll, Trakt};

/// How much longer a service is left between polls each time it asks for slower polling.
const SLOW_DOWN: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct Pending {
    code: String,
    until: Instant,
    /// Polls before this answer `pending` without asking the service.
    not_before: Instant,
    /// Added between two polls once the service asked for slower polling.
    slowed: Duration,
    /// A poll is at the service; another one waits for it.
    asking: bool,
}

/// The poll of one login that is at the service.
struct Asking<'a> {
    accounts: &'a Accounts,
    key: (Uuid, Service),
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        if let Some(pending) = self.accounts.codes().get_mut(&self.key) {
            pending.asking = false;
        }
    }
}

/// The account rows and the logins that are waiting for their person.
pub struct Accounts {
    db: Db,
    bases: Bases,
    /// The logins in progress, by access token and service.
    codes: Mutex<HashMap<(Uuid, Service), Pending>>,
}

impl Accounts {
    #[must_use]
    pub fn new(db: Db, bases: &Bases) -> Self {
        Self {
            db,
            bases: bases.clone(),
            codes: Mutex::new(HashMap::new()),
        }
    }

    fn trakt<'a>(&'a self, apps: &'a Apps) -> Trakt<'a> {
        Trakt {
            base: &self.bases.trakt,
            client_id: &apps.trakt.client_id,
            client_secret: &apps.trakt.client_secret,
        }
    }

    fn simkl<'a>(&'a self, apps: &'a Apps) -> Simkl<'a> {
        Simkl {
            base: &self.bases.simkl,
            client_id: &apps.simkl_client_id,
        }
    }

    fn codes(&self) -> std::sync::MutexGuard<'_, HashMap<(Uuid, Service), Pending>> {
        self.codes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the device login of `token_id`: its person opens the link and types the code.
    pub async fn start(
        &self,
        token_id: Uuid,
        service: Service,
        apps: &Apps,
    ) -> Result<DeviceCode, SourceError> {
        let code = match service {
            Service::Trakt => self.trakt(apps).device_code().await?,
            Service::Simkl => self.simkl(apps).device_code(true).await?,
            Service::Mdblist => {
                return Err(SourceError::Failed(
                    "MDBList is connected with an API key".to_owned(),
                ));
            }
        };
        let until = Instant::now() + Duration::from_secs(code.expires_in);
        self.codes().insert(
            (token_id, service),
            Pending {
                code: code.device_code.clone(),
                until,
                not_before: Instant::now(),
                slowed: Duration::ZERO,
                asking: false,
            },
        );
        Ok(code)
    }

    /// The device code to ask about, marked as being asked about; else the state to
    /// answer without asking the service.
    fn claim(&self, key: (Uuid, Service)) -> Result<String, &'static str> {
        let now = Instant::now();
        let mut codes = self.codes();
        if codes.get(&key).is_some_and(|p| p.until <= now) {
            codes.remove(&key);
            return Err("expired");
        }
        let answer = match codes.get_mut(&key) {
            None => Err("no_code"),
            Some(p) if p.asking || p.not_before > now => Err("pending"),
            Some(p) => {
                p.asking = true;
                Ok(p.code.clone())
            }
        };
        drop(codes);
        answer
    }

    /// `pending`, `connected`, `denied`, `expired` or `no_code`.
    pub async fn poll(
        &self,
        token_id: Uuid,
        service: Service,
        apps: &Apps,
    ) -> Result<&'static str, SourceError> {
        let key = (token_id, service);
        let code = match self.claim(key) {
            Ok(code) => code,
            Err(state) => return Ok(state),
        };
        // Released on every way out, a dropped request included.
        let _asking = Asking {
            accounts: self,
            key,
        };
        let polled = match service {
            Service::Trakt => self.trakt(apps).poll(&code, now_ms()).await,
            Service::Simkl => self.simkl(apps).poll(&code, now_ms()).await,
            Service::Mdblist => return Ok("no_code"),
        };
        if let Some(pending) = self.codes().get_mut(&key) {
            if matches!(polled, Ok(Poll::SlowDown)) {
                pending.slowed += SLOW_DOWN;
            }
            pending.not_before = Instant::now() + pending.slowed;
        }
        let polled = polled?;
        let (state, tokens) = match polled {
            Poll::Pending | Poll::SlowDown => return Ok("pending"),
            Poll::Denied => ("denied", None),
            Poll::Expired => ("expired", None),
            Poll::Done(tokens) => ("connected", Some(tokens)),
        };
        self.codes().remove(&key);
        if let Some(tokens) = tokens {
            self.save(
                token_id,
                service,
                (tokens.access_token, tokens.refresh_token),
                tokens.expires_at,
            )
            .await?;
        }
        Ok(state)
    }

    /// Connects `token_id` to `MDBList` with its person's API key, after `MDBList` took it.
    pub async fn connect_key(&self, token_id: Uuid, key: &str) -> Result<(), SourceError> {
        let key = key.trim();
        if key.is_empty() {
            return Err(SourceError::Failed("Enter your MDBList API key".to_owned()));
        }
        Mdblist {
            base: &self.bases.mdblist,
        }
        .check_key(key)
        .await?;
        self.save(
            token_id,
            Service::Mdblist,
            (key.to_owned(), String::new()),
            i64::MAX,
        )
        .await
    }

    async fn save(
        &self,
        token_id: Uuid,
        service: Service,
        (access_token, refresh_token): (String, String),
        expires_at: i64,
    ) -> Result<(), SourceError> {
        self.db
            .save_scrobble_account(&ScrobbleAccount {
                token_id,
                service: service.name().to_owned(),
                access_token,
                refresh_token,
                expires_at,
                enabled: true,
                disconnected: false,
                connected_at: now_ms(),
                updated_at: now_ms(),
            })
            .await
            .map_err(|e| {
                tracing::warn!(service = service.name(), reason = %e, "could not store the login");
                SourceError::Failed("The login could not be stored".to_owned())
            })
    }

    /// Switches reporting for `token_id` on or off. `false` when it has no account.
    pub async fn set_enabled(
        &self,
        token_id: Uuid,
        service: Service,
        enabled: bool,
    ) -> Result<bool, infinidysk_db::Error> {
        self.db
            .set_scrobble_enabled(token_id, service.name(), enabled, now_ms())
            .await
    }

    /// Forgets the login of `token_id`. `false` when it had none.
    pub async fn disconnect(
        &self,
        token_id: Uuid,
        service: Service,
    ) -> Result<bool, infinidysk_db::Error> {
        self.codes().remove(&(token_id, service));
        self.db
            .delete_scrobble_account(token_id, service.name())
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrobble::send::{App, Apps};
    use crate::scrobble::service::{Bases, Service};
    use axum::routing::post;
    use axum::{Json, Router};
    use infinidysk_db::hash_nntp_token;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};
    use uuid::Uuid;

    async fn accounts(poll_status: Arc<AtomicU16>) -> (Accounts, Db, Uuid) {
        let polls = Arc::new(AtomicU16::new(0));
        let app = Router::new()
            .route(
                "/oauth2/device",
                post(|body: String| async move {
                    assert!(!body.contains("secret"), "{body}");
                    Json(json!({"device_code": "sdev", "user_code": "WXYZ",
                        "verification_uri": "https://example.invalid/pin",
                        "verification_uri_complete":
                            "https://example.invalid/pin?user_code=WXYZ",
                        "expires_in": 900, "interval": 5}))
                }),
            )
            .route(
                "/oauth2/token",
                post(move || {
                    let first = polls.fetch_add(1, Ordering::Relaxed) == 0;
                    async move {
                        if first {
                            (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(json!({"error": "authorization_pending"})),
                            )
                        } else {
                            (
                                axum::http::StatusCode::OK,
                                Json(json!({"access_token": "sa", "refresh_token": "sr",
                                    "expires_in": 604_800})),
                            )
                        }
                    }
                }),
            )
            .route(
                "/user",
                axum::routing::get(|uri: axum::http::Uri| async move {
                    if uri.query() == Some("apikey=good") {
                        axum::http::StatusCode::OK
                    } else {
                        axum::http::StatusCode::UNAUTHORIZED
                    }
                }),
            )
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
        (Accounts::new(db.clone(), &Bases::all(&base)), db, token)
    }

    const TRAKT: Service = Service::Trakt;

    fn app() -> Apps {
        Apps {
            trakt: App {
                client_id: "id".to_owned(),
                client_secret: "secret".to_owned(),
            },
            simkl_client_id: "sid".to_owned(),
        }
    }

    #[tokio::test]
    async fn an_approved_code_connects_the_token_switched_on() {
        let status = Arc::new(AtomicU16::new(400));
        let (accounts, db, token) = accounts(Arc::clone(&status)).await;
        assert_eq!(
            accounts.poll(token, TRAKT, &app()).await.unwrap(),
            "no_code"
        );
        let code = accounts.start(token, TRAKT, &app()).await.unwrap();
        assert_eq!(code.user_code, "ABCD");
        assert_eq!(
            accounts.poll(token, TRAKT, &app()).await.unwrap(),
            "pending"
        );
        status.store(200, Ordering::Relaxed);
        assert_eq!(
            accounts.poll(token, TRAKT, &app()).await.unwrap(),
            "connected"
        );
        let account = db.scrobble_account(token, "trakt").await.unwrap().unwrap();
        assert!(account.enabled && !account.disconnected);
        assert_eq!(account.access_token, "a");
        assert_eq!(
            accounts.poll(token, TRAKT, &app()).await.unwrap(),
            "no_code"
        );
    }

    #[tokio::test]
    async fn two_polls_at_once_ask_the_service_once() {
        let (accounts, _db, token) = accounts(Arc::new(AtomicU16::new(200))).await;
        let simkl = Service::Simkl;
        accounts.start(token, simkl, &app()).await.unwrap();
        let apps = app();
        let (first, second) = tokio::join!(
            accounts.poll(token, simkl, &apps),
            accounts.poll(token, simkl, &apps)
        );
        // The stub answers the first poll `authorization_pending`, so a second request
        // would have connected.
        assert_eq!((first.unwrap(), second.unwrap()), ("pending", "pending"));
    }

    #[tokio::test]
    async fn a_dropped_poll_does_not_hold_back_the_next_one() {
        let (accounts, _db, token) = accounts(Arc::new(AtomicU16::new(200))).await;
        accounts.start(token, TRAKT, &app()).await.unwrap();
        let apps = app();
        // Polled once, which sends it off, then dropped: a timeout would race the answer.
        tokio::select! {
            biased;
            answer = accounts.poll(token, TRAKT, &apps) => panic!("answered at once: {answer:?}"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(
            accounts.poll(token, TRAKT, &apps).await.unwrap(),
            "connected"
        );
    }

    #[tokio::test]
    async fn a_slow_down_is_obeyed_before_trakt_is_asked_again() {
        let status = Arc::new(AtomicU16::new(429));
        let (accounts, _db, token) = accounts(Arc::clone(&status)).await;
        accounts.start(token, TRAKT, &app()).await.unwrap();
        assert_eq!(
            accounts.poll(token, TRAKT, &app()).await.unwrap(),
            "pending"
        );
        status.store(200, Ordering::Relaxed);
        assert_eq!(
            accounts.poll(token, TRAKT, &app()).await.unwrap(),
            "pending"
        );
    }

    #[tokio::test]
    async fn simkl_connects_by_its_device_flow_with_a_form_and_no_secret() {
        let (accounts, db, token) = accounts(Arc::new(AtomicU16::new(200))).await;
        let simkl = Service::Simkl;
        let code = accounts.start(token, simkl, &app()).await.unwrap();
        assert_eq!(
            code.verification_url,
            "https://example.invalid/pin?user_code=WXYZ"
        );
        assert_eq!(
            accounts.poll(token, simkl, &app()).await.unwrap(),
            "pending"
        );
        assert_eq!(
            accounts.poll(token, simkl, &app()).await.unwrap(),
            "connected"
        );
        let account = db.scrobble_account(token, "simkl").await.unwrap().unwrap();
        assert_eq!(account.refresh_token, "sr");
        // The Trakt login of the same link is its own.
        assert!(db.scrobble_account(token, "trakt").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_mdblist_key_is_stored_only_once_mdblist_took_it() {
        let (accounts, db, token) = accounts(Arc::new(AtomicU16::new(200))).await;
        assert!(accounts.connect_key(token, "  ").await.is_err());
        assert!(accounts.connect_key(token, "wrong").await.is_err());
        assert!(
            db.scrobble_account(token, "mdblist")
                .await
                .unwrap()
                .is_none()
        );
        accounts.connect_key(token, " good ").await.unwrap();
        let account = db
            .scrobble_account(token, "mdblist")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (account.access_token.as_str(), account.enabled),
            ("good", true)
        );
    }

    #[tokio::test]
    async fn a_refused_code_connects_nothing() {
        let status = Arc::new(AtomicU16::new(418));
        let (accounts, db, token) = accounts(status).await;
        accounts.start(token, TRAKT, &app()).await.unwrap();
        assert_eq!(accounts.poll(token, TRAKT, &app()).await.unwrap(), "denied");
        assert!(db.scrobble_account(token, "trakt").await.unwrap().is_none());
    }
}
