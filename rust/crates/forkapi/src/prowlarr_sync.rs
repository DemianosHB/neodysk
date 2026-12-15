//! Prowlarr pull-sync background service and status route, ported from
//! `backend/Services/ProwlarrSyncService.cs` and `backend/Api/Controllers/ProwlarrSync`
//! (v1 fork): periodic (and on-config-change) pull of the Prowlarr indexer list, merged
//! into the indexer/profile settings via `infinidysk_indexer::sync::merge`, with the last
//! outcome persisted in `prowlarr.sync_status`.
//!
//! Deviations from v1: the `OnConfigChanged` trigger is observed on the 30 s tick (plus a
//! `Notify` on every settings save), so a connection change can take up to one tick to
//! start a sync; the sync gate is a `tokio::sync::Semaphore`.
//!
//! The settings read/write, env-managed guards and the search-service push live behind
//! [`ForkContext`] (`prowlarr_snapshot`/`prowlarr_commit`/`prowlarr_fail`), implemented by
//! the binary over `ConfigStore` + `SearchService`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jiff::Timestamp;
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use infinidysk_indexer::prowlarr::ProwlarrClient;
use infinidysk_indexer::{Error as IndexerError, ProwlarrIndexer};

use crate::{CommitSync, ForkContext, ProwlarrSnapshot, SyncFailure};

/// v1 `StartupDelay`.
const STARTUP_DELAY: Duration = Duration::from_secs(15);
/// v1 `TickInterval`.
const TICK_INTERVAL: Duration = Duration::from_secs(30);

/// Shared state for the Prowlarr sync loop and the status route.
pub struct ProwlarrSync {
    ctx: Arc<dyn ForkContext>,
    gate: Semaphore,
    /// Connection tuple last seen by the loop, for the v1 `OnConfigChanged` trigger.
    last_connection: Mutex<Option<(String, String, bool, u32)>>,
}

#[must_use]
pub fn build(ctx: Arc<dyn ForkContext>) -> Arc<ProwlarrSync> {
    Arc::new(ProwlarrSync {
        ctx,
        gate: Semaphore::new(1),
        last_connection: Mutex::new(None),
    })
}

pub fn router(state: Arc<ProwlarrSync>) -> Router {
    Router::new()
        .route("/api/prowlarr-sync", get(snapshot).post(sync_now))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            require_api_key,
        ))
        .with_state(state)
}

/// v1 `ApiKeyValidator` (same rule as the search routes).
async fn require_api_key(
    State(state): State<Arc<ProwlarrSync>>,
    req: Request,
    next: Next,
) -> Response {
    let allowed = state
        .ctx
        .auth()
        .api_key_allowed(req.headers(), req.extensions(), req.uri().query())
        .await;
    if allowed {
        return next.run(req).await;
    }
    (StatusCode::UNAUTHORIZED, "API Key Required").into_response()
}

/// v1 `ProwlarrSyncResponse` (+ `BaseApiResponse`).
#[derive(Debug, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the v1 response fields 1:1"
)]
#[serde(rename_all = "camelCase")]
pub struct SyncResponse {
    status: bool,
    error: Option<String>,
    configured: bool,
    sync_enabled: bool,
    indexers_environment_managed: bool,
    profiles_environment_managed: bool,
    last_attempt_at: Option<i64>,
    last_success_at: Option<i64>,
    remote_indexer_count: i32,
    added: i32,
    updated: i32,
    removed: i32,
    skipped: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    indexer_config_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_config_json: Option<String>,
}

fn build_response(snap: &ProwlarrSnapshot, current_error: Option<String>) -> SyncResponse {
    let status = &snap.status;
    SyncResponse {
        status: true,
        error: current_error.or_else(|| status.last_error.clone()),
        configured: !snap.url.trim().is_empty() && !snap.api_key.is_empty(),
        sync_enabled: snap.sync_enabled,
        indexers_environment_managed: snap.indexers_env_managed,
        profiles_environment_managed: snap.profiles_env_managed,
        last_attempt_at: (status.last_attempt_at > 0).then_some(status.last_attempt_at),
        last_success_at: status.last_success_at,
        remote_indexer_count: status.remote_indexer_count,
        added: status.added,
        updated: status.updated,
        removed: status.removed,
        skipped: status.skipped,
        indexer_config_json: None,
        profile_config_json: None,
    }
}

/// `GET /api/prowlarr-sync`: the last pull-sync status, without network access (v1 GET).
async fn snapshot(State(state): State<Arc<ProwlarrSync>>) -> Response {
    let snap = state.ctx.prowlarr_snapshot().await;
    Json(build_response(&snap, None)).into_response()
}

/// `POST /api/prowlarr-sync`: run a sync now (v1 POST); a successful sync also returns the
/// masked indexer config and the profile config so the UI can refresh.
async fn sync_now(State(state): State<Arc<ProwlarrSync>>) -> Response {
    let ct = CancellationToken::new();
    let mut response = state.sync_now(&ct).await;
    if response.error.is_none() {
        let (indexer_json, profile_json) = state.ctx.sync_payload_json().await;
        response.indexer_config_json = Some(indexer_json);
        response.profile_config_json = Some(profile_json);
    }
    Json(response).into_response()
}

impl ProwlarrSync {
    /// v1 `SyncNowAsync`: one sync at a time behind the gate.
    pub async fn sync_now(&self, ct: &CancellationToken) -> SyncResponse {
        let Ok(_permit) = self.gate.acquire().await else {
            let snap = self.ctx.prowlarr_snapshot().await;
            return build_response(&snap, None);
        };
        let snap = self.ctx.prowlarr_snapshot().await;
        let (url, api_key) = (snap.url.clone(), snap.api_key.clone());
        if url.trim().is_empty() || api_key.is_empty() {
            return build_response(
                &snap,
                Some("Prowlarr URL and API key are required.".to_owned()),
            );
        }
        if snap.indexers_env_managed {
            return self
                .fail(
                    "Indexer settings are managed by INFINIDYSK__INDEXERS__INDEXERS, so Prowlarr sync cannot persist changes.".to_owned(),
                    Timestamp::now().as_second(),
                    ct,
                )
                .await;
        }

        let attempted_at = Timestamp::now().as_second();
        let client = match ProwlarrClient::new(&url, &api_key) {
            Ok(c) => c,
            Err(e) => return self.fail(e.to_string(), attempted_at, ct).await,
        };
        match client.get_indexers(ct).await {
            Ok(remote) => {
                self.persist_success(&url, &api_key, &remote, attempted_at, ct)
                    .await
            }
            Err(IndexerError::Cancelled) if ct.is_cancelled() => build_response(&snap, None),
            Err(e) => {
                warn!(reason = %e, "Prowlarr indexer sync failed");
                self.fail(e.to_string(), attempted_at, ct).await
            }
        }
    }

    /// v1 `PersistSuccessAsync`: the binary re-checks the connection under the write lock,
    /// merges the remote list into the current settings, saves and pushes the new settings
    /// to search, then returns the post-save snapshot.
    async fn persist_success(
        &self,
        url: &str,
        api_key: &str,
        remote: &[ProwlarrIndexer],
        attempted_at: i64,
        ct: &CancellationToken,
    ) -> SyncResponse {
        let commit = CommitSync {
            remote: remote.to_vec(),
            url: url.to_owned(),
            api_key: api_key.to_owned(),
            attempted_at,
        };
        match self.ctx.prowlarr_commit(commit).await {
            Ok(ok) => {
                let merge = &ok.merge;
                if !merge.skipped_details.is_empty() {
                    warn!(
                        count = merge.skipped_details.len(),
                        details = %merge.skipped_details.join("; "),
                        "Prowlarr indexer sync skipped indexer(s)"
                    );
                }
                info!(
                    added = merge.added,
                    updated = merge.updated,
                    removed = merge.removed,
                    skipped = merge.skipped,
                    "Prowlarr indexer sync completed"
                );
                build_response(&ok.snapshot, None)
            }
            Err(SyncFailure::ConnectionChanged) => {
                self.fail(
                    "Prowlarr settings changed while synchronization was in progress; retrying is required.".to_owned(),
                    attempted_at,
                    ct,
                )
                .await
            }
            Err(SyncFailure::ProfilesEnvManaged) => {
                self.fail(
                    "Prowlarr renamed or removed an indexer referenced by search profiles, but profiles are managed by INFINIDYSK__PROFILES__PROFILES.".to_owned(),
                    attempted_at,
                    ct,
                )
                .await
            }
            Err(SyncFailure::Save(e)) => self.fail(e, attempted_at, ct).await,
        }
    }

    /// v1 `FailAsync`: persist the failed attempt (attempt time + error, zeroed counters).
    async fn fail(
        &self,
        error: String,
        attempted_at: i64,
        _ct: &CancellationToken,
    ) -> SyncResponse {
        let snap = self.ctx.prowlarr_fail(attempted_at, error.clone()).await;
        build_response(&snap, Some(error))
    }

    /// v1 `ExecuteAsync`: startup delay, then sync on config change or when the interval
    /// since the last attempt is due, waking at least every `TICK_INTERVAL`.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(STARTUP_DELAY) => {}
        }
        loop {
            let changed = self.ctx.config_changed();
            let snap = self.ctx.prowlarr_snapshot().await;
            let should = {
                let connection = (
                    snap.url.clone(),
                    snap.api_key.clone(),
                    snap.sync_enabled,
                    snap.interval_minutes,
                );
                let mut last = self.last_connection.lock().expect("lock");
                let conn_changed = *last != Some(connection.clone());
                if conn_changed {
                    *last = Some(connection);
                }
                drop(last);
                let due = snap.status.last_attempt_at <= 0
                    || Timestamp::now().as_second()
                        >= snap.status.last_attempt_at + i64::from(snap.interval_minutes) * 60;
                let enabled_with_connection =
                    snap.sync_enabled && !snap.url.trim().is_empty() && !snap.api_key.is_empty();
                (conn_changed && snap.sync_enabled) || (due && enabled_with_connection)
            };
            if should {
                self.sync_now(&cancel).await;
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(TICK_INTERVAL) => {}
                () = changed => {}
            }
        }
    }
}
