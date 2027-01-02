//! The watchlist routes and the Trakt device flow behind them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use infinidysk_db::{WatchlistAuthRow, now_ms};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::item::SourceError;
use super::plex::{self, Checked};
use super::trakt::Poll;
use super::{DeclineError, Device, Watchlists};
use crate::admin::{Admin, Fail};
use crate::config::{MASK, WatchlistAction, WatchlistKind, WatchlistSource};

#[derive(Serialize, ToSchema, Default)]
pub struct WatchlistCounts {
    pub pending: i64,
    pub ready: i64,
    pub queued: i64,
    pub not_found: i64,
    pub gave_up: i64,
    /// Titles of a request that was declined in Overseerr/Jellyseerr.
    pub declined: i64,
    pub error: i64,
    pub skipped: i64,
}

#[derive(Serialize, ToSchema)]
pub struct WatchlistView {
    pub id: String,
    pub name: String,
    pub kind: WatchlistKind,
    pub action: WatchlistAction,
    pub enabled: bool,
    pub poll_interval_minutes: u32,
    /// Trakt and Plex: a login is stored. `MDBList` and Seerr: always true (the key is in the
    /// settings).
    pub connected: bool,
    /// Seerr: where its webhook posts, when `network.public_url` is set; without it the UI
    /// puts the address it was opened at in front of `hook_path`.
    pub hook_url: Option<String>,
    /// Seerr: the webhook's path below the URL base, like `/api/v1/watchlists/{id}/hook`.
    pub hook_path: Option<String>,
    pub running: bool,
    /// Why the last run failed, without keys; `null` after a good run.
    pub error: Option<String>,
    /// Unix milliseconds.
    pub last_run_ms: Option<i64>,
    pub next_run_ms: Option<i64>,
    pub counts: WatchlistCounts,
}

#[derive(Serialize, ToSchema)]
pub struct WatchlistsView {
    pub watchlists: Vec<WatchlistView>,
}

#[derive(Serialize, ToSchema)]
pub struct WatchlistItemView {
    pub key: String,
    pub title: String,
    /// `movie` or `show`.
    pub media_type: String,
    /// `pending`, `ready`, `queued`, `not_found`, `gave_up`, `declined`, `error` or `skipped`.
    pub state: String,
    pub detail: String,
    pub attempts: i32,
    pub first_seen_ms: i64,
    pub last_attempt_ms: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct WatchlistItemsView {
    pub items: Vec<WatchlistItemView>,
}

#[derive(Serialize, ToSchema)]
pub struct ConnectStart {
    /// The code the person types at `verification_url`.
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    /// Seconds between polls.
    pub interval: u64,
}

#[derive(Serialize, ToSchema)]
pub struct ConnectState {
    /// `pending`, `connected`, `denied`, `expired` or `no_code` (none was started).
    pub state: String,
}

#[derive(Deserialize, ToSchema)]
pub struct RetryBody {
    pub key: String,
}

#[derive(Deserialize, ToSchema)]
pub struct DeclineBody {
    /// The key of any title of the request (`seerr:{id}` or `seerr:{id}:s{season}`).
    pub key: String,
}

/// What to test: the address and key typed into the form, or those of a saved watchlist.
#[derive(Deserialize, ToSchema)]
pub struct TestBody {
    /// A saved Overseerr/Jellyseerr watchlist. An empty address, or a key that is empty or
    /// still masked, is taken from it.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub seerr_url: String,
    #[serde(default)]
    pub seerr_api_key: String,
}

#[derive(Serialize, ToSchema)]
pub struct TestView {
    /// The approved requests the instance reports.
    pub requests: u64,
}

/// A user of an Overseerr/Jellyseerr instance.
#[derive(Serialize, ToSchema)]
pub struct SeerrUserView {
    pub id: u64,
    /// The display name; never the e-mail address.
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct SeerrUsersView {
    pub users: Vec<SeerrUserView>,
}

/// The poll of one source's device login that is at the service.
struct PollClaim<'a> {
    lists: &'a Watchlists,
    source: &'a str,
}

impl Drop for PollClaim<'_> {
    fn drop(&mut self) {
        if let Some(device) = self
            .lists
            .lock()
            .get_mut(self.source)
            .and_then(|state| state.device.as_mut())
        {
            device.polling = false;
        }
    }
}

impl Watchlists {
    /// The view of every configured source.
    pub async fn views(
        &self,
        sources: &[WatchlistSource],
        public_address: &str,
    ) -> Result<Vec<WatchlistView>, Fail> {
        let mut out = Vec::new();
        for source in sources {
            let rows = self.db.watchlist_counts(&source.id).await?;
            let mut counts = WatchlistCounts::default();
            for (state, count) in rows {
                let slot = match state.as_str() {
                    "pending" => &mut counts.pending,
                    "ready" => &mut counts.ready,
                    "queued" => &mut counts.queued,
                    "not_found" => &mut counts.not_found,
                    "gave_up" => &mut counts.gave_up,
                    "declined" => &mut counts.declined,
                    "error" => &mut counts.error,
                    _ => &mut counts.skipped,
                };
                *slot += count;
            }
            let connected = match source.kind {
                WatchlistKind::Mdblist | WatchlistKind::Seerr | WatchlistKind::Anilist => true,
                WatchlistKind::Trakt | WatchlistKind::Plex | WatchlistKind::Simkl => {
                    self.db.watchlist_auth(&source.id).await?.is_some()
                }
            };
            let hook_path = (source.kind == WatchlistKind::Seerr)
                .then(|| format!("/api/v1/watchlists/{}/hook", source.id));
            let hook_url = hook_path
                .as_ref()
                .filter(|_| !public_address.is_empty())
                .map(|path| format!("{}{path}", public_address.trim_end_matches('/')));
            let state = self.lock();
            let entry = state.get(&source.id);
            let view = WatchlistView {
                id: source.id.clone(),
                name: source.name.clone(),
                kind: source.kind,
                action: source.action,
                enabled: source.enabled,
                poll_interval_minutes: source.poll_interval_minutes,
                connected,
                hook_url,
                hook_path,
                running: entry.is_some_and(|e| e.running),
                error: entry.and_then(|e| e.error.clone()),
                last_run_ms: entry.and_then(|e| e.last_run_ms),
                next_run_ms: entry.and_then(|e| e.next_run_ms),
                counts,
            };
            drop(state);
            out.push(view);
        }
        Ok(out)
    }

    /// Starts the login of the source: Trakt's or Simkl's device flow, or a Plex PIN.
    pub async fn connect_start(
        &self,
        source: &WatchlistSource,
    ) -> Result<ConnectStart, SourceError> {
        if source.kind == WatchlistKind::Plex {
            let pin = self.plex(source).pin().await?;
            self.lock().entry(source.id.clone()).or_default().device = Some(Device {
                code: pin.id,
                until: Instant::now() + Duration::from_secs(pin.expires_in),
                not_before: Instant::now(),
                slowed: Duration::ZERO,
                polling: false,
            });
            return Ok(ConnectStart {
                user_code: pin.code,
                verification_url: plex::LINK_URL.to_owned(),
                expires_in: pin.expires_in,
                interval: 5,
            });
        }
        let code = if source.kind == WatchlistKind::Simkl {
            self.simkl(source).device_code(false).await?
        } else {
            self.trakt(source).device_code().await?
        };
        self.lock().entry(source.id.clone()).or_default().device = Some(Device {
            code: code.device_code,
            until: Instant::now() + Duration::from_secs(code.expires_in),
            not_before: Instant::now(),
            slowed: Duration::ZERO,
            polling: false,
        });
        Ok(ConnectStart {
            user_code: code.user_code,
            verification_url: code.verification_url,
            expires_in: code.expires_in,
            interval: code.interval,
        })
    }

    /// Holds the next poll back by what the service has asked for so far, plus `more`.
    fn pause_polls(&self, source: &str, more: Duration) {
        if let Some(device) = self
            .lock()
            .get_mut(source)
            .and_then(|state| state.device.as_mut())
        {
            device.slowed += more;
            device.not_before = Instant::now() + device.slowed;
        }
    }

    /// Asks Trakt or Simkl whether the code was approved; on approval the login is stored.
    pub async fn connect_poll(
        &self,
        source: &WatchlistSource,
    ) -> Result<&'static str, SourceError> {
        let code = {
            let mut state = self.lock();
            let entry = state.entry(source.id.clone()).or_default();
            let found = match &mut entry.device {
                None => Err("no_code"),
                Some(device) if device.until <= Instant::now() => {
                    entry.device = None;
                    Err("expired")
                }
                Some(device) if device.polling || device.not_before > Instant::now() => {
                    Err("pending")
                }
                Some(device) => {
                    device.polling = true;
                    Ok(device.code.clone())
                }
            };
            drop(state);
            match found {
                Ok(code) => code,
                Err(state) => return Ok(state),
            }
        };
        // Released on every way out, a dropped request included.
        let _claim = PollClaim {
            lists: self,
            source: &source.id,
        };
        let at = now_ms();
        if source.kind == WatchlistKind::Plex {
            return Ok(match self.plex(source).check(&code).await? {
                Checked::Pending => "pending",
                Checked::Expired => {
                    self.lock().entry(source.id.clone()).or_default().device = None;
                    "expired"
                }
                Checked::Approved(token) => {
                    let auth = WatchlistAuthRow {
                        access_token: token,
                        refresh_token: String::new(),
                        expires_at: i64::MAX,
                    };
                    self.db
                        .set_watchlist_auth(&source.id, &auth, at)
                        .await
                        .map_err(|e| super::db_error(&e))?;
                    self.lock().entry(source.id.clone()).or_default().device = None;
                    self.run_soon(&source.id);
                    "connected"
                }
            });
        }
        let polled = if source.kind == WatchlistKind::Simkl {
            self.simkl(source).poll(&code, at).await?
        } else {
            self.trakt(source).poll(&code, at).await?
        };
        Ok(match polled {
            Poll::Pending => {
                self.pause_polls(&source.id, Duration::ZERO);
                "pending"
            }
            Poll::SlowDown => {
                self.pause_polls(&source.id, super::SLOW_DOWN);
                "pending"
            }
            Poll::Denied => {
                self.lock().entry(source.id.clone()).or_default().device = None;
                "denied"
            }
            Poll::Expired => {
                self.lock().entry(source.id.clone()).or_default().device = None;
                "expired"
            }
            Poll::Done(tokens) => {
                let auth = WatchlistAuthRow {
                    access_token: tokens.access_token,
                    refresh_token: tokens.refresh_token,
                    expires_at: tokens.expires_at,
                };
                self.db
                    .set_watchlist_auth(&source.id, &auth, at)
                    .await
                    .map_err(|e| super::db_error(&e))?;
                let mut state = self.lock();
                let entry = state.entry(source.id.clone()).or_default();
                entry.device = None;
                // It may be another account now.
                entry.simkl = None;
                drop(state);
                self.run_soon(&source.id);
                "connected"
            }
        })
    }
}

fn failed(error: &SourceError) -> Fail {
    match error {
        SourceError::NeedsReconnect => Fail::Bad(error.to_string()),
        _ => Fail::Failed(error.to_string()),
    }
}

async fn source(admin: &Admin, id: &str) -> Result<WatchlistSource, Fail> {
    admin
        .config
        .read()
        .await
        .settings()
        .watchlists
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or(Fail::NotFound)
}

/// The address and key to test: what the form sent, with a masked or missing key and a
/// missing address restored from the saved source.
fn test_target(body: &TestBody, saved: Option<&WatchlistSource>) -> Result<(String, String), Fail> {
    let saved = saved.filter(|s| s.kind == WatchlistKind::Seerr);
    let url = match body.seerr_url.trim().trim_end_matches('/') {
        "" => saved.map_or("", |s| s.seerr_url.as_str()),
        typed => typed,
    };
    let valid = reqwest::Url::parse(url)
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
    if !valid {
        return Err(Fail::Bad(
            "Enter the address of Overseerr or Jellyseerr, like http://host:5055".to_owned(),
        ));
    }
    // The stored key belongs to the stored address: for another address it is not sent.
    let key = match body.seerr_api_key.trim() {
        "" | MASK => saved
            .filter(|s| s.seerr_url == url)
            .map_or("", |s| s.seerr_api_key.0.as_str()),
        typed => typed,
    };
    if key.is_empty() {
        return Err(Fail::Bad(
            "Overseerr and Jellyseerr need their API key".to_owned(),
        ));
    }
    Ok((url.to_owned(), key.to_owned()))
}

async fn connect_source(admin: &Admin, id: &str) -> Result<WatchlistSource, Fail> {
    let source = source(admin, id).await?;
    if matches!(
        source.kind,
        WatchlistKind::Trakt | WatchlistKind::Plex | WatchlistKind::Simkl
    ) {
        Ok(source)
    } else {
        Err(Fail::Bad(
            "Only a Trakt, Simkl or Plex watchlist connects this way".to_owned(),
        ))
    }
}

/// The watchlists and how their last runs went.
#[utoipa::path(get, path = "/api/v1/watchlists", tag = "watchlists",
    responses((status = 200, body = WatchlistsView)))]
pub async fn get_watchlists(State(admin): State<Arc<Admin>>) -> Result<Json<WatchlistsView>, Fail> {
    let settings = admin.config.read().await.settings().clone();
    let (sources, public_address) = (settings.watchlists, settings.network.public_address());
    Ok(Json(WatchlistsView {
        watchlists: admin.watchlists.views(&sources, &public_address).await?,
    }))
}

/// Reads one page of approved requests from an Overseerr or Jellyseerr instance and counts
/// them, so a wrong address or key shows before the watchlist is saved. A failure carries
/// the text a run would show, never the key or the address.
#[utoipa::path(post, path = "/api/v1/watchlists/test", tag = "watchlists",
    request_body = TestBody,
    responses((status = 200, body = TestView), (status = 400, body = crate::admin::ApiError),
              (status = 404, body = crate::admin::ApiError)))]
pub async fn post_watchlist_test(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<TestBody>,
) -> Result<Json<TestView>, Fail> {
    let saved = match body.id.as_deref() {
        Some(id) => Some(source(&admin, id).await?),
        None => None,
    };
    let (url, key) = test_target(&body, saved.as_ref())?;
    let requests = super::seerr::Seerr {
        base: &url,
        api_key: &key,
        keep_4k: false,
    }
    .check()
    .await
    .map_err(|e| failed(&e))?;
    Ok(Json(TestView { requests }))
}

/// Lists the users of an Overseerr or Jellyseerr instance, so a user can be mapped to a search
/// profile by name. Takes the same body as the connection test, and fails with the same text.
#[utoipa::path(post, path = "/api/v1/watchlists/seerr-users", tag = "watchlists",
    request_body = TestBody,
    responses((status = 200, body = SeerrUsersView), (status = 400, body = crate::admin::ApiError),
              (status = 404, body = crate::admin::ApiError)))]
pub async fn post_watchlist_seerr_users(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<TestBody>,
) -> Result<Json<SeerrUsersView>, Fail> {
    let saved = match body.id.as_deref() {
        Some(id) => Some(source(&admin, id).await?),
        None => None,
    };
    let (url, key) = test_target(&body, saved.as_ref())?;
    let users = super::seerr::Seerr {
        base: &url,
        api_key: &key,
        keep_4k: false,
    }
    .users()
    .await
    .map_err(|e| failed(&e))?
    .into_iter()
    .map(|user| SeerrUserView {
        id: user.id,
        name: user.name,
    })
    .collect();
    Ok(Json(SeerrUsersView { users }))
}

/// Runs a watchlist now instead of at its next turn.
#[utoipa::path(post, path = "/api/v1/watchlists/{id}/run", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")),
    responses((status = 202), (status = 404, body = crate::admin::ApiError)))]
pub async fn post_watchlist_run(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
) -> Result<StatusCode, Fail> {
    let source = source(&admin, &id).await?;
    admin.watchlists.run_soon(&source.id);
    Ok(StatusCode::ACCEPTED)
}

/// What became of each title of a watchlist, newest first (the newest 500).
#[utoipa::path(get, path = "/api/v1/watchlists/{id}/items", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")),
    responses((status = 200, body = WatchlistItemsView), (status = 404, body = crate::admin::ApiError)))]
pub async fn get_watchlist_items(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
) -> Result<Json<WatchlistItemsView>, Fail> {
    let source = source(&admin, &id).await?;
    let items = admin
        .watchlists
        .db
        .watchlist_items(&source.id, 500)
        .await?
        .into_iter()
        .map(|row| WatchlistItemView {
            key: row.item_key,
            title: row.title,
            media_type: row.media_type,
            state: row.state,
            detail: row.detail,
            attempts: row.attempts,
            first_seen_ms: row.first_seen,
            last_attempt_ms: Some(row.last_attempt).filter(|at| *at > 0),
        })
        .collect();
    Ok(Json(WatchlistItemsView { items }))
}

/// Puts a title that was given up, failed or found nothing back to be tried again.
#[utoipa::path(post, path = "/api/v1/watchlists/{id}/retry", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")), request_body = RetryBody,
    responses((status = 204), (status = 404, body = crate::admin::ApiError)))]
pub async fn post_watchlist_retry(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
    Json(body): Json<RetryBody>,
) -> Result<StatusCode, Fail> {
    let source = source(&admin, &id).await?;
    if !admin
        .watchlists
        .db
        .watchlist_retry(&source.id, &body.key)
        .await?
    {
        return Err(Fail::NotFound);
    }
    admin.watchlists.run_soon(&source.id);
    Ok(StatusCode::NO_CONTENT)
}

/// Declines the Overseerr/Jellyseerr request behind a title that was given up. The person who
/// asked sees it, and neodysk cannot undo it. A request that was split into seasons is
/// declined only when every season gave up.
#[utoipa::path(post, path = "/api/v1/watchlists/{id}/decline", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")), request_body = DeclineBody,
    responses((status = 204), (status = 400, body = crate::admin::ApiError),
              (status = 404, body = crate::admin::ApiError),
              (status = 409, body = crate::admin::ApiError)))]
pub async fn post_watchlist_decline(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
    Json(body): Json<DeclineBody>,
) -> Result<StatusCode, Fail> {
    let source = source(&admin, &id).await?;
    admin
        .watchlists
        .decline(&source, &body.key)
        .await
        .map_err(|error| match error {
            DeclineError::NotSeerr => {
                Fail::Bad("Only an Overseerr or Jellyseerr watchlist declines requests".to_owned())
            }
            DeclineError::Unknown => Fail::NotFound,
            DeclineError::NotGivenUp(why) => Fail::Conflict(why),
            DeclineError::Source(error) => failed(&error),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

/// Starts connecting a Trakt or Plex watchlist: shows a code to approve there.
#[utoipa::path(post, path = "/api/v1/watchlists/{id}/connect", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")),
    responses((status = 200, body = ConnectStart), (status = 400, body = crate::admin::ApiError),
              (status = 404, body = crate::admin::ApiError)))]
pub async fn post_watchlist_connect(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
) -> Result<Json<ConnectStart>, Fail> {
    let source = connect_source(&admin, &id).await?;
    let start = admin
        .watchlists
        .connect_start(&source)
        .await
        .map_err(|e| failed(&e))?;
    Ok(Json(start))
}

/// Asks whether the code was approved yet.
#[utoipa::path(post, path = "/api/v1/watchlists/{id}/connect/poll", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")),
    responses((status = 200, body = ConnectState), (status = 400, body = crate::admin::ApiError),
              (status = 404, body = crate::admin::ApiError)))]
pub async fn post_watchlist_connect_poll(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
) -> Result<Json<ConnectState>, Fail> {
    let source = connect_source(&admin, &id).await?;
    let state = admin
        .watchlists
        .connect_poll(&source)
        .await
        .map_err(|e| failed(&e))?;
    Ok(Json(ConnectState {
        state: state.to_owned(),
    }))
}

/// Forgets the stored login of a watchlist.
#[utoipa::path(delete, path = "/api/v1/watchlists/{id}/connect", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")),
    responses((status = 204), (status = 404, body = crate::admin::ApiError)))]
pub async fn delete_watchlist_connect(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
) -> Result<StatusCode, Fail> {
    let source = connect_source(&admin, &id).await?;
    admin.watchlists.db.clear_watchlist_auth(&source.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The watchlist routes, merged into the admin router.
pub fn router() -> Router<Arc<Admin>> {
    Router::new()
        .route("/api/v1/watchlists", get(get_watchlists))
        .route("/api/v1/watchlists/test", post(post_watchlist_test))
        .route(
            "/api/v1/watchlists/seerr-users",
            post(post_watchlist_seerr_users),
        )
        .route("/api/v1/watchlists/{id}/run", post(post_watchlist_run))
        .route("/api/v1/watchlists/{id}/items", get(get_watchlist_items))
        .route("/api/v1/watchlists/{id}/retry", post(post_watchlist_retry))
        .route(
            "/api/v1/watchlists/{id}/decline",
            post(post_watchlist_decline),
        )
        .route(
            "/api/v1/watchlists/{id}/connect",
            post(post_watchlist_connect),
        )
        .route(
            "/api/v1/watchlists/{id}/connect",
            delete(delete_watchlist_connect),
        )
        .route(
            "/api/v1/watchlists/{id}/connect/poll",
            post(post_watchlist_connect_poll),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Secret;

    fn saved() -> WatchlistSource {
        WatchlistSource {
            kind: WatchlistKind::Seerr,
            seerr_url: "http://seerr:5055".to_owned(),
            seerr_api_key: Secret("stored".to_owned()),
            ..WatchlistSource::default()
        }
    }

    /// `Fail` has no `Debug`, so `unwrap` is out.
    fn target(body: &TestBody, saved: Option<&WatchlistSource>) -> Result<(String, String), ()> {
        test_target(body, saved).map_err(|_| ())
    }

    fn body(url: &str, key: &str) -> TestBody {
        TestBody {
            id: None,
            seerr_url: url.to_owned(),
            seerr_api_key: key.to_owned(),
        }
    }

    #[test]
    fn what_was_typed_is_tested_as_it_is() {
        let (url, key) = target(&body(" http://a:1/ ", " k "), None).unwrap();
        assert_eq!((url.as_str(), key.as_str()), ("http://a:1", "k"));
    }

    #[test]
    fn a_masked_or_empty_key_and_an_empty_address_come_from_the_saved_source() {
        let saved = saved();
        for key in [MASK, "", "  "] {
            let (url, sent) = target(&body("", key), Some(&saved)).unwrap();
            assert_eq!(
                (url.as_str(), sent.as_str()),
                ("http://seerr:5055", "stored")
            );
        }
        // The stored key is not sent to another address.
        assert!(target(&body("http://other:1", MASK), Some(&saved)).is_err());
        let (_, key) = target(&body("http://other:1", "typed"), Some(&saved)).unwrap();
        assert_eq!(key, "typed");
        // A typed key wins.
        let (_, key) = target(&body("", "new"), Some(&saved)).unwrap();
        assert_eq!(key, "new");
    }

    #[test]
    fn nothing_is_restored_without_a_saved_seerr_source() {
        assert!(target(&body("http://a:1", MASK), None).is_err());
        assert!(target(&body("http://a:1", ""), None).is_err());
        let other = WatchlistSource {
            kind: WatchlistKind::Mdblist,
            ..saved()
        };
        assert!(target(&body("", MASK), Some(&other)).is_err());
    }

    #[test]
    fn an_address_that_is_no_http_address_is_refused() {
        for url in ["", "seerr:5055", "ftp://seerr", "http://"] {
            assert!(target(&body(url, "k"), None).is_err(), "{url}");
        }
    }
}
