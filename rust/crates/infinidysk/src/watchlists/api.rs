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
use super::trakt::{Poll, Trakt};
use super::{Device, Watchlists};
use crate::admin::{Admin, Fail};
use crate::config::{WatchlistAction, WatchlistKind, WatchlistSource};

#[derive(Serialize, ToSchema, Default)]
pub struct WatchlistCounts {
    pub pending: i64,
    pub ready: i64,
    pub queued: i64,
    pub not_found: i64,
    pub gave_up: i64,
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
    /// `pending`, `ready`, `queued`, `not_found`, `gave_up`, `error` or `skipped`.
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
                    "error" => &mut counts.error,
                    _ => &mut counts.skipped,
                };
                *slot += count;
            }
            let connected = match source.kind {
                WatchlistKind::Mdblist | WatchlistKind::Seerr => true,
                WatchlistKind::Trakt | WatchlistKind::Plex => {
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

    /// Starts the login of the source: Trakt's device flow or a Plex PIN.
    pub async fn connect_start(
        &self,
        source: &WatchlistSource,
    ) -> Result<ConnectStart, SourceError> {
        if source.kind == WatchlistKind::Plex {
            let pin = self.plex(source).pin().await?;
            self.lock().entry(source.id.clone()).or_default().device = Some(Device {
                code: pin.id,
                until: Instant::now() + Duration::from_secs(pin.expires_in),
            });
            return Ok(ConnectStart {
                user_code: pin.code,
                verification_url: plex::LINK_URL.to_owned(),
                expires_in: pin.expires_in,
                interval: 5,
            });
        }
        let code = Trakt {
            base: &self.endpoints.trakt,
            client_id: &source.trakt_client_id,
            client_secret: &source.trakt_client_secret.0,
        }
        .device_code()
        .await?;
        self.lock().entry(source.id.clone()).or_default().device = Some(Device {
            code: code.device_code,
            until: Instant::now() + Duration::from_secs(code.expires_in),
        });
        Ok(ConnectStart {
            user_code: code.user_code,
            verification_url: code.verification_url,
            expires_in: code.expires_in,
            interval: code.interval,
        })
    }

    /// Asks Trakt whether the code was approved; on approval the login is stored.
    pub async fn connect_poll(
        &self,
        source: &WatchlistSource,
    ) -> Result<&'static str, SourceError> {
        let code = {
            let mut state = self.lock();
            let entry = state.entry(source.id.clone()).or_default();
            let found = match &entry.device {
                None => Err("no_code"),
                Some(device) if device.until <= Instant::now() => {
                    entry.device = None;
                    Err("expired")
                }
                Some(device) => Ok(device.code.clone()),
            };
            drop(state);
            match found {
                Ok(code) => code,
                Err(state) => return Ok(state),
            }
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
        let trakt = Trakt {
            base: &self.endpoints.trakt,
            client_id: &source.trakt_client_id,
            client_secret: &source.trakt_client_secret.0,
        };
        Ok(match trakt.poll(&code, at).await? {
            Poll::Pending | Poll::SlowDown => "pending",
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
                self.lock().entry(source.id.clone()).or_default().device = None;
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

async fn connect_source(admin: &Admin, id: &str) -> Result<WatchlistSource, Fail> {
    let source = source(admin, id).await?;
    if matches!(source.kind, WatchlistKind::Trakt | WatchlistKind::Plex) {
        Ok(source)
    } else {
        Err(Fail::Bad(
            "Only a Trakt or Plex watchlist connects this way".to_owned(),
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
        .route("/api/v1/watchlists/{id}/run", post(post_watchlist_run))
        .route("/api/v1/watchlists/{id}/items", get(get_watchlist_items))
        .route("/api/v1/watchlists/{id}/retry", post(post_watchlist_retry))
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
