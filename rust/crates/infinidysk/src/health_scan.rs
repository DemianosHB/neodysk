//! Manual library-wide availability scans, started and cancelled from the Health page.
//! One scan runs at a time; its progress is polled while it runs.

use std::sync::{Arc, Mutex, PoisonError};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use infinidysk_db::now_ms;
use infinidysk_health::{Health, ScanOutcome, ScanProgress};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;

use crate::admin::{Admin, ApiError, Fail};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanState {
    Running,
    Done,
    Cancelled,
    Failed,
}

/// The running or last library-wide availability scan.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct ScanStatus {
    state: ScanState,
    /// Unix milliseconds.
    started_at: i64,
    /// Unix milliseconds.
    finished_at: Option<i64>,
    items_total: u64,
    items_done: u64,
    articles_checked: u64,
    body_bytes: u64,
    available: u64,
    damaged: u64,
    inconclusive: u64,
    skipped: u64,
    error: Option<String>,
}

struct Current {
    status: Arc<Mutex<ScanStatus>>,
    progress: Arc<ScanProgress>,
    cancel: CancellationToken,
}

fn state(current: &Current) -> ScanState {
    current
        .status
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .state
}

/// Holds the one library scan that may run at a time.
pub struct Scanner {
    health: Arc<Health>,
    current: Mutex<Option<Current>>,
}

impl Scanner {
    pub fn new(health: Arc<Health>) -> Self {
        Self {
            health,
            current: Mutex::default(),
        }
    }

    /// Starts a scan unless one is running.
    fn start(&self) -> Result<(), String> {
        let mut guard = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = guard.as_ref()
            && state(running) == ScanState::Running
        {
            return Err("a library scan is already running".to_owned());
        }
        let cancel = CancellationToken::new();
        let progress = Arc::new(ScanProgress::default());
        let status = Arc::new(Mutex::new(ScanStatus {
            state: ScanState::Running,
            started_at: now_ms(),
            finished_at: None,
            items_total: 0,
            items_done: 0,
            articles_checked: 0,
            body_bytes: 0,
            available: 0,
            damaged: 0,
            inconclusive: 0,
            skipped: 0,
            error: None,
        }));
        *guard = Some(Current {
            status: Arc::clone(&status),
            progress: Arc::clone(&progress),
            cancel: cancel.clone(),
        });
        drop(guard);
        let health = Arc::clone(&self.health);
        tokio::spawn(async move {
            let outcome = health.scan_library(&cancel, &progress).await;
            let summary = match &outcome {
                Ok(ScanOutcome::Finished(summary) | ScanOutcome::Cancelled(summary)) => {
                    Some(*summary)
                }
                Err(_) => None,
            };
            let mut status = status.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(summary) = summary {
                status.available = summary.available;
                status.damaged = summary.damaged;
                status.inconclusive = summary.inconclusive;
                status.skipped = summary.skipped;
            }
            status.items_total = progress.items_total();
            status.items_done = progress.items_done();
            status.articles_checked = progress.articles_checked();
            status.body_bytes = progress.body_bytes();
            status.finished_at = Some(now_ms());
            status.state = match outcome {
                Ok(ScanOutcome::Finished(_)) => ScanState::Done,
                Ok(ScanOutcome::Cancelled(_)) => ScanState::Cancelled,
                Err(error) => {
                    tracing::warn!(reason = %error, "library scan failed");
                    status.error = Some(error.to_string());
                    ScanState::Failed
                }
            };
        });
        Ok(())
    }

    /// The running or last scan, with live progress while running.
    fn status(&self) -> Option<ScanStatus> {
        let guard = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let current = guard.as_ref()?;
        let mut status = current
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if status.state == ScanState::Running {
            status.items_total = current.progress.items_total();
            status.items_done = current.progress.items_done();
            status.articles_checked = current.progress.articles_checked();
            status.body_bytes = current.progress.body_bytes();
        }
        drop(guard);
        Some(status)
    }

    /// Cancels the running scan; `false` when none is running.
    fn cancel_running(&self) -> bool {
        let guard = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(running) = guard.as_ref() else {
            return false;
        };
        if state(running) != ScanState::Running {
            return false;
        }
        running.cancel.cancel();
        drop(guard);
        true
    }
}

/// The running or last library-wide scan, if one was started.
#[utoipa::path(get, path = "/api/v1/health/scan", tag = "health",
    responses((status = 200, body = Option<ScanStatus>)))]
pub async fn get_scan(State(admin): State<Arc<Admin>>) -> Json<Option<ScanStatus>> {
    Json(admin.scanner.status())
}

/// Starts an availability pass over every library file. One scan runs at a time.
#[utoipa::path(post, path = "/api/v1/health/scan", tag = "health",
    responses((status = 202, body = ScanStatus), (status = 409, body = ApiError)))]
pub async fn post_scan(
    State(admin): State<Arc<Admin>>,
) -> Result<(StatusCode, Json<ScanStatus>), Fail> {
    admin.scanner.start().map_err(Fail::Conflict)?;
    let status = admin
        .scanner
        .status()
        .ok_or_else(|| Fail::Failed("the scan did not start".to_owned()))?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

/// Cancels the running scan.
#[utoipa::path(delete, path = "/api/v1/health/scan", tag = "health",
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn delete_scan(State(admin): State<Arc<Admin>>) -> Result<StatusCode, Fail> {
    if admin.scanner.cancel_running() {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}
