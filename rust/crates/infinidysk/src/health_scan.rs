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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use infinidysk_core::blob;
    use infinidysk_core::{BlobId, FileMeta, ItemKind, NzbFile, Segment, Segments};
    use infinidysk_db::{Db, Item};
    use infinidysk_health::{Health, Settings};
    use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_testkit::{Article, LoopbackServer, post};
    use tokio::sync::watch;

    use super::{ScanState, ScanStatus, Scanner};

    const ARTICLE: usize = 16 << 10;

    fn client(server: &LoopbackServer) -> Arc<Client> {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .expect("endpoint");
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 2,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(8),
        )
        .expect("pool");
        Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]))
    }

    fn meta(articles: &[Article]) -> Vec<u8> {
        let segments = Segments {
            items: articles
                .iter()
                .map(|a| Segment {
                    id: a.message_id.clone(),
                    size: u32::try_from(ARTICLE).expect("fits"),
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: true,
            missing: Vec::new(),
            corrupt: Vec::new(),
        };
        blob::encode_meta(&FileMeta::Nzb(NzbFile {
            segments,
            proof: None,
        }))
        .expect("encoded")
    }

    async fn library_file(db: &Db, articles: &[Article]) -> Item {
        let content = db
            .item_by_path("/content")
            .await
            .expect("query")
            .expect("seeded");
        let mut item = Item::child(&content, "film.mkv", ItemKind::NzbFile).expect("valid");
        let meta_id = BlobId::new();
        item.meta_blob = Some(meta_id);
        item.size = Some(u64::try_from(articles.len() * ARTICLE).expect("fits"));
        let bytes = meta(articles);
        db.insert(&[item.clone()], &[(meta_id, &bytes)])
            .await
            .expect("insert");
        item
    }

    fn scanner(db: &Db, server: &LoopbackServer) -> Scanner {
        let (_arr, arr) = watch::channel(Vec::new());
        let settings = Settings {
            sample_percent: 100,
            ..Settings::default()
        };
        let (_settings, settings) = watch::channel(settings);
        let health = Health::new(db.clone(), client(server), arr, settings).expect("health");
        Scanner::new(Arc::new(health))
    }

    async fn finished(scanner: &Scanner) -> ScanStatus {
        for _ in 0..600 {
            if let Some(status) = scanner.status()
                && status.state != ScanState::Running
            {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the scan did not end");
    }

    #[tokio::test]
    async fn a_scan_reports_live_progress_and_ends_done() {
        let articles = post("scan", "film.mkv", &vec![3_u8; 2 * ARTICLE], ARTICLE);
        let server = LoopbackServer::start(articles.clone())
            .await
            .expect("server");
        let db = Db::connect("sqlite::memory:").await.expect("db");
        library_file(&db, &articles).await;
        let scanner = scanner(&db, &server);

        assert!(scanner.status().is_none(), "no scan has run yet");
        let (arrived, release) = server.hold_article(&articles[0].message_id);
        scanner.start().expect("starts");
        tokio::time::timeout(Duration::from_secs(5), arrived)
            .await
            .expect("the scan reached the provider")
            .expect("held");

        let running = scanner.status().expect("running");
        assert_eq!(running.state, ScanState::Running);
        assert_eq!(
            running.items_total, 1,
            "live progress: the total comes from the library count"
        );
        assert_eq!(running.items_done, 0, "the held article is not done yet");
        release.send(()).expect("released");

        let done = finished(&scanner).await;
        assert_eq!(done.state, ScanState::Done);
        assert_eq!(done.items_total, 1);
        assert_eq!(done.items_done, 1);
        assert_eq!(done.available, 1);
        assert_eq!(done.damaged, 0);
        assert_eq!(done.error, None);
        assert!(done.finished_at.is_some());
        assert!(done.started_at <= done.finished_at.expect("finished"));
        assert!(done.articles_checked >= 1);
        assert!(done.body_bytes >= 1);
    }

    #[tokio::test]
    async fn a_second_scan_while_one_runs_is_refused_and_the_first_can_be_cancelled() {
        let articles = post("cancel", "film.mkv", &vec![5_u8; ARTICLE], ARTICLE);
        let server = LoopbackServer::start(articles.clone())
            .await
            .expect("server");
        let db = Db::connect("sqlite::memory:").await.expect("db");
        library_file(&db, &articles).await;
        let scanner = scanner(&db, &server);

        let (arrived, release) = server.hold_article(&articles[0].message_id);
        scanner.start().expect("starts");
        tokio::time::timeout(Duration::from_secs(5), arrived)
            .await
            .expect("the scan reached the provider")
            .expect("held");

        assert_eq!(
            scanner.start().expect_err("one scan at a time"),
            "a library scan is already running"
        );
        assert!(scanner.cancel_running(), "the running scan is cancelled");

        let cancelled = finished(&scanner).await;
        assert_eq!(cancelled.state, ScanState::Cancelled);
        release.send(()).expect("released");
    }

    #[tokio::test]
    async fn cancelling_reports_nothing_to_cancel_without_a_running_scan() {
        let articles = post("idle", "film.mkv", &vec![9_u8; ARTICLE], ARTICLE);
        let server = LoopbackServer::start(articles).await.expect("server");
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let scanner = scanner(&db, &server);

        assert!(!scanner.cancel_running(), "no scan has run yet");

        scanner.start().expect("starts");
        assert_eq!(finished(&scanner).await.state, ScanState::Done);
        assert!(
            !scanner.cancel_running(),
            "a finished scan is no longer running"
        );
    }
}
