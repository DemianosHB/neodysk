//! Provider speed tests and connection/pipeline auto-tuning. Both download a public test
//! NZB from one provider while the benchmark gate pauses queue, health and watchtower
//! work, and stop when playback starts.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use infinidysk_db::Db;
use infinidysk_nntp::{
    ArticleFuture, Body as NntpBody, Downloads, Endpoint, Error as NntpError, Lease, Pool,
    PoolConfig, PoolConnectError, PoolConnectErrorKind, PrewarmReport, Usage,
};
use infinidysk_queue::nzb;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::admin::{Admin, ApiError, Fail};
use crate::app;
use crate::config;
use crate::metrics::unix_ms;

const MANIFEST: &str = "https://sabnzbd.org/tests/test_download_1GB.nzb";
const MANIFEST_MAX: usize = 4 << 20;
/// How long running work gets to finish before a test gives up as busy.
const DRAIN: Duration = Duration::from_secs(10);
const SAMPLE_SHUTDOWN: Duration = Duration::from_secs(10);
/// Connections ramp up and TCP windows open before the measurement starts. Tests run for
/// a fixed time, cycling through the test articles, so fast links are measured as well as
/// slow ones.
const SPEED_WARMUP: Duration = Duration::from_secs(5);
const SPEED_WINDOW: Duration = Duration::from_secs(20);
const DEPTHS: [usize; 4] = [1, 4, 8, 16];
/// Candidate port/security combos a tune sweeps: SSL 563/443/993, plain 119.
const PORTS: [(bool, u16); 4] = [(true, 563), (true, 443), (true, 993), (false, 119)];
/// Candidate connection counts a tune sweeps, capped by the account's max connections.
const CONNECTIONS: [u16; 4] = [4, 8, 16, 32];
const TUNE_WARMUP: Duration = Duration::from_secs(3);
const TUNE_WINDOW: Duration = Duration::from_secs(10);
/// A deeper pipeline or a different combo must beat the saved settings by this much to
/// be picked.
const TUNE_GAIN: f64 = 1.10;
/// Config key of the latest speed per provider; not part of [`config::Settings`], so
/// recording one never rebuilds the provider pools.
const SPEEDS_KEY: &str = "provider_speeds";
const MB: f64 = 1_000_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Speed,
    Tune,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct Job {
    id: Uuid,
    kind: Kind,
    state: RunState,
    providers: Vec<Run>,
}

/// One provider's part of a job.
#[derive(Clone, Serialize, ToSchema)]
pub struct Run {
    provider_id: Uuid,
    name: String,
    state: RunState,
    /// What the test is doing now.
    phase: String,
    /// Connections the test opens.
    connections: usize,
    /// Connections used by the pipeline-depth sweep, once that sweep starts.
    depth_connections: Option<usize>,
    /// Speed test progress and result.
    sample: Option<Sample>,
    /// Auto-tune: one sample per pipeline depth tried, in order.
    depths: Vec<Sample>,
    current_depth: u8,
    recommended_depth: Option<u8>,
    /// Auto-tune connections: one measurement per port/security/connections combo tried.
    combos: Vec<Combo>,
    /// The winning port/security/connections combo; applying it stays with the settings.
    recommended: Option<Recommended>,
    /// Whether `recommended_depth` was saved.
    applied: bool,
    error: Option<String>,
}

/// One port/security/connections combo measured during a tune.
#[derive(Clone, Copy, Serialize, ToSchema)]
pub struct Combo {
    tls: bool,
    port: u16,
    connections: usize,
    mb_per_s: f64,
    articles: usize,
    failed: usize,
}

impl Combo {
    fn new(tls: bool, port: u16, connections: usize, sample: &Sample) -> Self {
        Self {
            tls,
            port,
            connections,
            mb_per_s: sample.mb_per_s,
            articles: sample.articles,
            failed: sample.failed,
        }
    }
}

/// The winning port/security/connections combo of a tune run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Recommended {
    tls: bool,
    port: u16,
    connections: u16,
}

/// NNTP data received in a timed run: a warm-up, then the measured window.
#[derive(Clone, Copy, Debug, Default, Serialize, ToSchema)]
pub struct Sample {
    depth: usize,
    /// NNTP bytes received since the first request, warm-up included; they count against
    /// the quota.
    bytes: u64,
    elapsed_ms: u64,
    /// Planned length of the run, warm-up included.
    duration_ms: u64,
    /// Still warming up; `mb_per_s` is then the rate since the start.
    warming: bool,
    articles: usize,
    failed: usize,
    /// Decimal MB per second of NNTP data received during the measured window; since
    /// the start while warming up.
    mb_per_s: f64,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct Speed {
    /// Decimal MB per second of NNTP data received during the measured window.
    mb_per_s: f64,
    /// Unix milliseconds.
    at: i64,
}

#[derive(Serialize, ToSchema)]
pub struct TestStatus {
    /// The running or last job since start.
    job: Option<Job>,
    /// Latest speed test result by provider id.
    speeds: HashMap<Uuid, Speed>,
}

#[derive(Serialize, ToSchema)]
pub struct Started {
    id: Uuid,
}

pub struct Tests {
    current: Mutex<Option<Current>>,
    speeds: Mutex<HashMap<Uuid, Speed>>,
    /// Message-ids of the test NZB, fetched once.
    manifest: tokio::sync::Mutex<Option<Arc<[String]>>>,
    http: reqwest::Client,
    db: Db,
}

struct Current {
    job: Arc<Mutex<Job>>,
    cancel: CancellationToken,
}

impl Tests {
    pub async fn load(db: Db) -> anyhow::Result<Self> {
        let speeds = db
            .config()
            .await?
            .into_iter()
            .find(|(key, _)| key == SPEEDS_KEY)
            .and_then(|(_, value)| serde_json::from_str(&value).ok())
            .unwrap_or_default();
        #[allow(clippy::disallowed_methods)]
        // The catalog manifest client is built once with https-only and a redirect limit (#630).
        let http = reqwest::Client::builder()
            // The S3 client turns on reqwest's HTTP/2; this one stays on HTTP/1.1.
            .http1_only()
            .user_agent(crate::fetch::USER_AGENT)
            .timeout(Duration::from_secs(30))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()?;
        Ok(Self {
            current: Mutex::default(),
            speeds: Mutex::new(speeds),
            manifest: tokio::sync::Mutex::default(),
            http,
            db,
        })
    }

    async fn manifest(&self) -> Result<Arc<[String]>, String> {
        let mut cached = self.manifest.lock().await;
        if let Some(ids) = &*cached {
            return Ok(Arc::clone(ids));
        }
        let failed = |e: reqwest::Error| format!("could not download the test NZB: {e}");
        let mut response = self
            .http
            .get(MANIFEST)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(failed)?;
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            raw.extend_from_slice(&chunk);
            if raw.len() > MANIFEST_MAX {
                return Err("the test NZB is too large".to_owned());
            }
        }
        let parsed = nzb::parse(&raw).map_err(|e| format!("the test NZB is invalid: {e}"))?;
        let ids: Arc<[String]> = parsed
            .files
            .into_iter()
            .flat_map(|f| f.segments)
            .map(|s| s.id)
            .collect();
        *cached = Some(Arc::clone(&ids));
        drop(cached);
        Ok(ids)
    }

    async fn record(&self, id: Uuid, mb_per_s: f64) {
        let json = {
            let mut speeds = self.speeds.lock().unwrap_or_else(PoisonError::into_inner);
            speeds.insert(
                id,
                Speed {
                    mb_per_s,
                    at: unix_ms(std::time::SystemTime::now()),
                },
            );
            serde_json::to_string(&*speeds)
        };
        let stored = match json {
            Ok(json) => self
                .db
                .write_config(&[(SPEEDS_KEY, &json)], &[])
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(reason) = stored {
            tracing::warn!(%reason, "could not store the provider speed");
        }
    }

    fn status(&self) -> TestStatus {
        let job = self
            .current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|c| lock(&c.job).clone());
        TestStatus {
            job,
            speeds: self
                .speeds
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }
}

fn lock(job: &Mutex<Job>) -> std::sync::MutexGuard<'_, Job> {
    job.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts a speed test of one saved provider, enabled or not, at its saved settings.
#[utoipa::path(post, path = "/api/v1/providers/{id}/speed-test", tag = "settings",
    params(("id" = Uuid, Path)),
    responses((status = 202, body = Started), (status = 404, body = ApiError),
        (status = 409, body = ApiError, description = "A test is already running")))]
pub async fn post_speed_test(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Started>), Fail> {
    let provider = admin
        .config
        .read()
        .await
        .settings()
        .providers
        .iter()
        .find(|p| p.id == id)
        .cloned()
        .ok_or(Fail::NotFound)?;
    start(&admin, Kind::Speed, vec![provider])
}

/// Measures pipeline depths 1, 4, 8 and 16 and port/security/connections combos on every
/// enabled provider in turn and saves each provider's best depth.
#[utoipa::path(post, path = "/api/v1/providers/tune-pipeline", tag = "settings",
    responses((status = 202, body = Started), (status = 400, body = ApiError),
        (status = 409, body = ApiError, description = "A test is already running")))]
pub async fn post_tune_pipeline(
    State(admin): State<Arc<Admin>>,
) -> Result<(StatusCode, Json<Started>), Fail> {
    let providers: Vec<_> = admin
        .config
        .read()
        .await
        .settings()
        .providers
        .iter()
        .filter(|p| p.enabled)
        .cloned()
        .collect();
    if providers.is_empty() {
        return Err(Fail::Bad("no provider is enabled".to_owned()));
    }
    if infinidysk_core::experiments()
        .iter()
        .any(|e| e.starts_with("pipe"))
    {
        return Err(Fail::Bad(
            "a pipeline experiment overrides the depth; turn it off first".to_owned(),
        ));
    }
    start(&admin, Kind::Tune, providers)
}

/// Sweeps port/security combos and connection counts of one saved provider, enabled or
/// not, then pipeline depths at the winning connection count. The best depth is saved;
/// the best combo is reported for the settings' apply.
#[utoipa::path(post, path = "/api/v1/providers/{id}/tune-connections", tag = "settings",
    params(("id" = Uuid, Path)),
    responses((status = 202, body = Started), (status = 404, body = ApiError),
        (status = 409, body = ApiError, description = "A test is already running")))]
pub async fn post_tune_connections(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Started>), Fail> {
    let provider = admin
        .config
        .read()
        .await
        .settings()
        .providers
        .iter()
        .find(|p| p.id == id)
        .cloned()
        .ok_or(Fail::NotFound)?;
    if infinidysk_core::experiments()
        .iter()
        .any(|e| e.starts_with("pipe"))
    {
        return Err(Fail::Bad(
            "a pipeline experiment overrides the depth; turn it off first".to_owned(),
        ));
    }
    start(&admin, Kind::Tune, vec![provider])
}

/// The running or last test job and the latest speed of each provider.
#[utoipa::path(get, path = "/api/v1/provider-tests", tag = "settings",
    responses((status = 200, body = TestStatus)))]
pub async fn get_provider_tests(State(admin): State<Arc<Admin>>) -> Json<TestStatus> {
    Json(admin.tests.status())
}

/// Stops the running test job; depths already saved stay.
#[utoipa::path(delete, path = "/api/v1/provider-tests", tag = "settings",
    responses((status = 204)))]
pub async fn delete_provider_tests(State(admin): State<Arc<Admin>>) -> StatusCode {
    if let Some(current) = &*admin
        .tests
        .current
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
    {
        current.cancel.cancel();
    }
    StatusCode::NO_CONTENT
}

fn start(
    admin: &Arc<Admin>,
    kind: Kind,
    providers: Vec<config::Provider>,
) -> Result<(StatusCode, Json<Started>), Fail> {
    let mut current = admin
        .tests
        .current
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if current
        .as_ref()
        .is_some_and(|c| lock(&c.job).state == RunState::Running)
    {
        return Err(Fail::Conflict(
            "a provider test is already running".to_owned(),
        ));
    }
    let id = Uuid::now_v7();
    let job = Arc::new(Mutex::new(Job {
        id,
        kind,
        state: RunState::Running,
        providers: providers
            .iter()
            .map(|p| Run {
                provider_id: p.id,
                name: if p.name.is_empty() {
                    p.hostname.clone()
                } else {
                    p.name.clone()
                },
                state: RunState::Pending,
                phase: String::new(),
                connections: p.max_connections.into(),
                depth_connections: None,
                sample: None,
                depths: Vec::new(),
                current_depth: p.pipeline_depth,
                recommended_depth: None,
                combos: Vec::new(),
                recommended: None,
                applied: false,
                error: None,
            })
            .collect(),
    }));
    let cancel = admin.cancel.child_token();
    *current = Some(Current {
        job: Arc::clone(&job),
        cancel: cancel.clone(),
    });
    drop(current);
    tokio::spawn(run(Arc::clone(admin), job, cancel, kind, providers));
    Ok((StatusCode::ACCEPTED, Json(Started { id })))
}

async fn run(
    admin: Arc<Admin>,
    job: Arc<Mutex<Job>>,
    cancel: CancellationToken,
    kind: Kind,
    providers: Vec<config::Provider>,
) {
    let edit = |index: usize, f: &dyn Fn(&mut Run)| f(&mut lock(&job).providers[index]);
    // Hold the benchmark gate for the whole job, so queue, health and watchtower do not
    // start new provider work while a test runs. In-memory: a crash or restart clears it.
    let _gate = admin.benchmark.enter();
    edit(0, &|r| "downloading the test NZB".clone_into(&mut r.phase));
    let ids = tokio::select! {
        ids = admin.tests.manifest() => ids,
        () = cancel.cancelled() => Err("cancelled".to_owned()),
    };
    let ids = match ids {
        Ok(ids) if ids.is_empty() => Err("the test NZB has no articles".to_owned()),
        ids => ids,
    };
    let ids = match ids {
        Ok(ids) => ids,
        Err(reason) => {
            tracing::warn!(%reason, "provider test failed");
            let mut job = lock(&job);
            job.state = RunState::Failed;
            for r in &mut job.providers {
                r.state = RunState::Failed;
                r.phase.clear();
                r.error = Some(reason.clone());
            }
            drop(job);
            return;
        }
    };

    let mut tune_lease = None;
    if kind == Kind::Tune {
        edit(0, &|r| {
            r.state = RunState::Running;
            "waiting for all providers to be idle".clone_into(&mut r.phase);
        });
        if let Some(lease) = admin.client.exclusive_all(DRAIN).await {
            tune_lease = Some(lease);
        } else {
            let reason =
                "the providers are busy; try again when nothing is playing or importing".to_owned();
            tracing::warn!(%reason, "provider test failed");
            {
                let mut job = lock(&job);
                job.state = RunState::Failed;
                for (index, run) in job.providers.iter_mut().enumerate() {
                    run.phase.clear();
                    if index == 0 {
                        run.state = RunState::Failed;
                        run.error = Some(reason.clone());
                    }
                }
            }
            admin.client.warm().await;
            return;
        }
    }

    let mut state = RunState::Done;
    let mut saved_depth = false;
    for (index, provider) in providers.iter().enumerate() {
        if cancel.is_cancelled() {
            state = RunState::Cancelled;
        }
        if state == RunState::Cancelled {
            edit(index, &|r| r.state = RunState::Cancelled);
            continue;
        }
        if state == RunState::Failed {
            continue;
        }
        edit(index, &|r| {
            r.state = RunState::Running;
            "waiting for the providers to be idle".clone_into(&mut r.phase);
        });
        let speed_lease = match kind {
            Kind::Speed => {
                admin
                    .client
                    .exclusive(&provider.id.to_string(), DRAIN)
                    .await
            }
            Kind::Tune => None,
        };
        let result = {
            let lease = match kind {
                Kind::Speed => speed_lease.as_ref(),
                Kind::Tune => tune_lease.as_ref(),
            };
            match lease {
                Some(lease) => {
                    let progress = |sample: Sample| {
                        edit(index, &|r| match kind {
                            Kind::Speed => r.sample = Some(sample),
                            Kind::Tune => match r.depths.last_mut() {
                                Some(last) if last.depth == sample.depth => *last = sample,
                                _ => r.depths.push(sample),
                            },
                        });
                    };
                    let phase = |text: String| edit(index, &|r| r.phase.clone_from(&text));
                    let on_combo = |combo: Combo| {
                        edit(index, &|r| match r.combos.iter_mut().find(|c| {
                            c.tls == combo.tls
                                && c.port == combo.port
                                && c.connections == combo.connections
                        }) {
                            Some(c) => *c = combo,
                            None => r.combos.push(combo),
                        });
                    };
                    let on_depth = |connections: usize| {
                        edit(index, &|r| r.depth_connections = Some(connections));
                    };
                    let quota = admin.live.quotas().usage(provider.id);
                    measure_with_lease(
                        kind, provider, &quota, &ids, &progress, &on_combo, &on_depth, &phase,
                        &cancel, lease,
                    )
                    .await
                }
                None => Err(Stop::Failed(
                    "the providers are busy; try again when nothing is playing or importing"
                        .to_owned(),
                )),
            }
        };
        drop(speed_lease);
        let outcome = match result {
            Ok(Measured::Speed(sample)) => {
                admin.tests.record(provider.id, sample.mb_per_s).await;
                Ok(())
            }
            Ok(Measured::Tune(tune)) => {
                edit(index, &|r| {
                    r.recommended_depth = Some(tune.depth);
                    r.recommended = Some(tune.recommended);
                });
                match save_depth(&admin, provider, tune.depth).await {
                    Ok(changed) => {
                        saved_depth |= changed;
                        edit(index, &|r| r.applied = true);
                        Ok(())
                    }
                    Err(reason) => Err(Stop::Failed(reason)),
                }
            }
            Ok(Measured::Inconclusive) => Err(Stop::Failed(
                "no depth could be measured; nothing was saved".to_owned(),
            )),
            Err(stop) => Err(stop),
        };
        let name = lock(&job).providers[index].name.clone();
        match outcome {
            Ok(()) => edit(index, &|r| r.state = RunState::Done),
            Err(Stop::Failed(reason)) => {
                tracing::warn!(provider = %name, %reason, "provider test failed");
                state = RunState::Failed;
                edit(index, &|r| {
                    r.state = RunState::Failed;
                    r.error = Some(reason.clone());
                });
            }
            Err(Stop::Cancelled(reason)) => {
                tracing::info!(provider = %name, %reason, "provider test stopped");
                state = RunState::Cancelled;
                edit(index, &|r| {
                    r.state = RunState::Cancelled;
                    r.error = Some(reason.to_owned());
                });
            }
        }
        edit(index, &|r| r.phase.clear());
    }
    if kind == Kind::Tune {
        drop(tune_lease);
        if saved_depth {
            let settings = admin.config.read().await.settings().clone();
            if let Err(error) = admin.live.apply(&settings).await {
                let reason = format!("saved, but could not apply: {error:#}");
                tracing::warn!(%reason, "provider test settings apply failed");
                state = RunState::Failed;
                let mut job = lock(&job);
                for run in &mut job.providers {
                    if run.applied {
                        run.state = RunState::Failed;
                        run.error = Some(reason.clone());
                    }
                }
            }
        }
        admin.client.warm().await;
    }
    lock(&job).state = state;
}

enum Stop {
    Failed(String),
    /// By the user, playback or shutdown.
    Cancelled(&'static str),
}

enum Measured {
    Speed(Sample),
    Tune(TuneResult),
    Inconclusive,
}

/// Why a [`sample`] run ended without a measurement.
#[derive(Debug)]
enum SampleError {
    /// The provider's download quota is used up; the whole test must stop.
    Quota,
    /// Account, authentication, capacity, article or cleanup failures are fatal.
    Fatal(String),
    /// One unsupported or broken endpoint (refused, reset, failed TLS handshake) may be
    /// skipped during the combo sweep.
    Unsupported(String),
    /// One unreachable endpoint may be skipped; a repeated timeout is fatal.
    Timeout(String),
}

impl fmt::Display for SampleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Quota => f.write_str("the provider's download quota is used up"),
            Self::Fatal(reason) | Self::Unsupported(reason) | Self::Timeout(reason) => {
                f.write_str(reason)
            }
        }
    }
}

fn capacity_reason(report: &PrewarmReport, error: Option<&PoolConnectError>) -> String {
    let reason = error.map_or_else(
        || "no connection error was reported".to_owned(),
        |error| error.message.clone(),
    );
    format!(
        "only {}/{} connections available: {reason}",
        report.opened, report.requested
    )
}

fn validate_prewarm(report: &PrewarmReport) -> Result<(), SampleError> {
    let explicit = report.fatal_error.as_ref().or_else(|| {
        report.last_error.as_ref().filter(|error| {
            matches!(
                error.kind,
                PoolConnectErrorKind::ConnectionLimit | PoolConnectErrorKind::AuthRejected
            )
        })
    });
    if let Some(error) = explicit {
        return Err(SampleError::Fatal(capacity_reason(report, Some(error))));
    }
    if report.opened == report.requested && report.requested > 0 {
        return Ok(());
    }
    let reason = capacity_reason(report, report.last_error.as_ref());
    match report.last_error.as_ref().map(|error| error.kind) {
        Some(PoolConnectErrorKind::Unsupported) => Err(SampleError::Unsupported(reason)),
        // Nothing opened and the connection broke before login: this port or security
        // setting is unusable (#966). After some connections opened it is a capacity
        // problem of the account, so it stays fatal.
        Some(PoolConnectErrorKind::Endpoint) if report.opened == 0 => {
            Err(SampleError::Unsupported(reason))
        }
        Some(PoolConnectErrorKind::Timeout) => Err(SampleError::Timeout(reason)),
        _ => Err(SampleError::Fatal(reason)),
    }
}

/// What a tune run found: the best pipeline depth and the best port/connections combo.
struct TuneResult {
    depth: u8,
    recommended: Recommended,
}

async fn stopped(cancel: &CancellationToken, lease: &Lease) -> Stop {
    tokio::select! {
        () = cancel.cancelled() => Stop::Cancelled("cancelled"),
        () = lease.token().cancelled() => Stop::Cancelled("playback started"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn measure_with_lease(
    kind: Kind,
    provider: &config::Provider,
    quota: &Arc<Usage>,
    ids: &[String],
    progress: &(dyn Fn(Sample) + Sync),
    on_combo: &(dyn Fn(Combo) + Sync),
    on_depth: &(dyn Fn(usize) + Sync),
    phase: &(dyn Fn(String) + Sync),
    cancel: &CancellationToken,
    lease: &Lease,
) -> Result<Measured, Stop> {
    let measured = measure(
        kind, provider, quota, ids, progress, on_combo, on_depth, phase,
    );
    tokio::select! {
        result = measured => result.map_err(Stop::Failed),
        reason = stopped(cancel, lease) => Err(reason),
    }
}

#[allow(clippy::too_many_arguments)]
async fn measure(
    kind: Kind,
    provider: &config::Provider,
    quota: &Arc<Usage>,
    ids: &[String],
    progress: &(dyn Fn(Sample) + Sync),
    on_combo: &(dyn Fn(Combo) + Sync),
    on_depth: &(dyn Fn(usize) + Sync),
    phase: &(dyn Fn(String) + Sync),
) -> Result<Measured, String> {
    let endpoint = app::endpoint(provider).map_err(|e| e.to_string())?;
    let connections = usize::from(provider.max_connections);
    match kind {
        Kind::Speed => {
            phase("measuring download speed".to_owned());
            let depth = provider.pipeline_depth.into();
            let timing = (0, SPEED_WARMUP, SPEED_WINDOW);
            sample(endpoint, quota, connections, depth, ids, timing, progress)
                .await
                .map_err(|e| e.to_string())
                .map(Measured::Speed)
        }
        Kind::Tune => {
            let depth = provider.pipeline_depth.into();
            // Baseline and combo runs report through `on_combo`; their progress must
            // not land in `depths`, which charts the pipeline-depth sweep only.
            let none = |_: Sample| {};
            // Baseline: the provider's saved port, security and connection count.
            phase("measuring the saved settings".to_owned());
            let baseline = sample(
                endpoint.clone(),
                quota,
                connections,
                depth,
                ids,
                (0, TUNE_WARMUP, TUNE_WINDOW),
                &none,
            )
            .await
            .map_err(|e| e.to_string())?;
            let current = Recommended {
                tls: provider.tls,
                port: provider.port,
                connections: provider.max_connections,
            };
            let mut combos = vec![Combo::new(
                provider.tls,
                provider.port,
                connections,
                &baseline,
            )];
            let total = PORTS.len() * CONNECTIONS.len() + 1;
            let mut tried = 1usize;
            let mut previous_timeout: Option<String> = None;
            // Ports that could not be used at all: their other connection counts would
            // fail the same way, so they are marked skipped without another connect.
            let mut unusable: Vec<(bool, u16)> = Vec::new();
            for &(tls, port) in &PORTS {
                for &count in &CONNECTIONS {
                    let count = usize::from(count).min(connections);
                    if combos
                        .iter()
                        .any(|c| c.tls == tls && c.port == port && c.connections == count)
                    {
                        continue;
                    }
                    if unusable.contains(&(tls, port)) {
                        record_failed_combo(
                            tls,
                            port,
                            count,
                            "this port was already skipped",
                            on_combo,
                            &mut combos,
                        );
                        continue;
                    }
                    phase(format!(
                        "testing port {port} ({}) with {count} connections",
                        if tls { "SSL" } else { "plain" }
                    ));
                    let combo_endpoint = app::endpoint(&config::Provider {
                        port,
                        tls,
                        ..provider.clone()
                    })
                    .map_err(|e| e.to_string())?;
                    // Each combo starts on other articles than the last.
                    let timing = (tried * ids.len() / total, TUNE_WARMUP, TUNE_WINDOW);
                    tried += 1;
                    let measured =
                        match sample(combo_endpoint, quota, count, depth, ids, timing, &none).await
                        {
                            Ok(measured) => measured,
                            Err(error) => {
                                if matches!(error, SampleError::Unsupported(_)) {
                                    unusable.push((tls, port));
                                }
                                let reason = match combo_skip_reason(
                                    error,
                                    &mut previous_timeout,
                                    tls,
                                    port,
                                ) {
                                    Ok(reason) => reason,
                                    Err(reason) => return Err(reason),
                                };
                                record_failed_combo(
                                    tls,
                                    port,
                                    count,
                                    &reason,
                                    on_combo,
                                    &mut combos,
                                );
                                continue;
                            }
                        };
                    let combo = Combo::new(tls, port, count, &measured);
                    on_combo(combo);
                    combos.push(combo);
                }
            }
            let recommended = best_combo(&combos, current, baseline.mb_per_s);
            let depth_endpoint = app::endpoint(&recommended_provider(provider, recommended))
                .map_err(|e| e.to_string())?;
            let tune_connections = usize::from(recommended.connections);
            on_depth(tune_connections);
            let mut samples = Vec::with_capacity(DEPTHS.len());
            for (i, depth) in DEPTHS.into_iter().enumerate() {
                phase(format!("testing pipeline depth {depth}"));
                // Each depth starts on other articles than the last.
                let timing = (i * ids.len() / DEPTHS.len(), TUNE_WARMUP, TUNE_WINDOW);
                let sample = sample(
                    depth_endpoint.clone(),
                    quota,
                    tune_connections,
                    depth,
                    ids,
                    timing,
                    progress,
                )
                .await
                .map_err(|e| e.to_string())?;
                samples.push(sample);
            }
            Ok(best_depth(&samples)
                .and_then(|d| u8::try_from(d).ok())
                .map_or(Measured::Inconclusive, |depth| {
                    Measured::Tune(TuneResult { depth, recommended })
                }))
        }
    }
}

fn recommended_provider(provider: &config::Provider, recommended: Recommended) -> config::Provider {
    config::Provider {
        port: recommended.port,
        tls: recommended.tls,
        max_connections: recommended.connections,
        ..provider.clone()
    }
}

fn combo_skip_reason(
    error: SampleError,
    previous_timeout: &mut Option<String>,
    tls: bool,
    port: u16,
) -> Result<String, String> {
    match error {
        SampleError::Quota => Err(SampleError::Quota.to_string()),
        SampleError::Fatal(reason) => Err(reason),
        SampleError::Unsupported(reason) => Ok(reason),
        SampleError::Timeout(reason) => {
            let current = format!(
                "port {port} ({}): {reason}",
                if tls { "SSL" } else { "plain" }
            );
            if let Some(previous) = previous_timeout.as_deref() {
                Err(format!(
                    "repeated provider timeouts; first combo: {previous}; current combo: {current}"
                ))
            } else {
                *previous_timeout = Some(current);
                Ok(reason)
            }
        }
    }
}

fn record_failed_combo(
    tls: bool,
    port: u16,
    connections: usize,
    reason: &str,
    on_combo: &(dyn Fn(Combo) + Sync),
    combos: &mut Vec<Combo>,
) {
    tracing::info!(port, tls, %reason, "tune combo failed; skipping it");
    let combo = Combo {
        tls,
        port,
        connections,
        mb_per_s: 0.0,
        articles: 0,
        failed: 1,
    };
    on_combo(combo);
    combos.push(combo);
}

/// Aborts immediately when the sample future is cancelled; normal returns disarm it
/// after the awaited shutdown.
struct Abort<'a> {
    pool: &'a Pool,
    armed: bool,
}

impl<'a> Abort<'a> {
    fn new(pool: &'a Pool) -> Self {
        Self { pool, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Abort<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.pool.abort();
        }
    }
}

/// Bytes this test's connections had read, and when.
#[derive(Clone, Copy)]
struct Reading {
    at: Instant,
    bytes: u64,
}

impl Reading {
    fn of(meter: &Usage) -> Self {
        Self {
            at: Instant::now(),
            bytes: meter.used(),
        }
    }

    /// Decimal MB per second from `self` to `to`.
    fn rate_to(self, to: Self) -> f64 {
        rate(to.bytes - self.bytes, to.at.duration_since(self.at))
    }
}

type Fetches<'a> = FuturesUnordered<ArticleFuture<'a, NntpBody>>;

fn fetch<'a>(pool: &'a Pool, id: &'a str) -> ArticleFuture<'a, NntpBody> {
    Box::pin(pool.body(id))
}

/// Downloads `ids` through a dedicated pool after every requested connection has
/// authenticated. Normal and error returns wait for a bounded graceful shutdown;
/// cancellation retains the abort guard.
async fn sample(
    endpoint: Endpoint,
    quota: &Arc<Usage>,
    connections: usize,
    depth: usize,
    ids: &[String],
    (offset, warmup, window): (usize, Duration, Duration),
    progress: &(dyn Fn(Sample) + Sync),
) -> Result<Sample, SampleError> {
    let sample_id = Uuid::now_v7();
    let config = PoolConfig {
        max_connections: connections,
        pipeline_depth: depth,
        idle_timeout: warmup + window,
        min_connections: connections,
    };
    // Only this pool's connections add to `meter`; production traffic on the provider
    // adds to `quota` alone.
    let meter = Arc::new(Usage::within(Arc::clone(quota)));
    let endpoint = endpoint.with_usage(Arc::clone(&meter));
    let pool = Pool::new(endpoint, config, Downloads::new(connections * depth))
        .map_err(|e| SampleError::Fatal(e.to_string()))?;
    let mut abort = Abort::new(&pool);
    let mut opened = 0;
    let mut fetches = Fetches::new();
    let result = async {
        if pool.exhausted() {
            return Err(SampleError::Quota);
        }
        if depth == 0 {
            return Err(SampleError::Fatal(
                "the pipeline depth must be greater than zero".to_owned(),
            ));
        }
        let report = pool.prewarm_report(connections).await;
        opened = report.opened;
        tracing::info!(
            %sample_id,
            requested = report.requested,
            opened = report.opened,
            last_error = report.last_error.as_ref().map_or("", |e| e.message.as_str()),
            fatal_error = report.fatal_error.as_ref().map_or("", |e| e.message.as_str()),
            "provider test prewarm finished"
        );
        if pool.exhausted() {
            return Err(SampleError::Quota);
        }
        validate_prewarm(&report)?;
        measure_pool(
            &pool,
            meter.as_ref(),
            &mut fetches,
            connections,
            depth,
            ids,
            (offset, warmup, window),
            progress,
        )
        .await
    }
    .await;
    let shutdown = pool.shutdown(SAMPLE_SHUTDOWN).await;
    tracing::info!(
        %sample_id,
        requested = connections,
        opened,
        closing = shutdown.closing,
        closed = shutdown.closed,
        remaining = shutdown.remaining,
        quit_succeeded = shutdown.quit.succeeded,
        quit_failed = shutdown.quit.failed,
        quit_skipped = shutdown.quit.skipped,
        aborted = shutdown.aborted,
        clean = shutdown.clean,
        "provider test sample shutdown"
    );
    drop(fetches);
    abort.disarm();
    if !shutdown.clean {
        let cleanup = format!(
            "test connection cleanup failed: {}/{} sockets closed, {} remaining, aborted={}; QUIT succeeded={}, failed={}, skipped={}",
            shutdown.closed,
            shutdown.closing,
            shutdown.remaining,
            shutdown.aborted,
            shutdown.quit.succeeded,
            shutdown.quit.failed,
            shutdown.quit.skipped
        );
        let reason = match result {
            Ok(_) => cleanup,
            Err(error) => format!("{error}; {cleanup}"),
        };
        return Err(SampleError::Fatal(reason));
    }
    result
}

#[allow(clippy::significant_drop_tightening, clippy::too_many_arguments)]
async fn measure_pool<'a>(
    pool: &'a Pool,
    meter: &Usage,
    fetches: &mut Fetches<'a>,
    connections: usize,
    depth: usize,
    ids: &'a [String],
    (offset, warmup, window): (usize, Duration, Duration),
    progress: &(dyn Fn(Sample) + Sync),
) -> Result<Sample, SampleError> {
    let in_flight = connections * depth;
    let mut ids = ids.iter().cycle().skip(offset);
    // Nothing is requested before the first poll below, so `opened` holds no article bytes.
    fetches.extend(ids.by_ref().take(in_flight).map(|id| fetch(pool, id)));
    let opened = Reading::of(meter);
    let warm = tokio::time::sleep_until((opened.at + warmup).into());
    let deadline = tokio::time::sleep_until((opened.at + warmup + window).into());
    tokio::pin!(warm, deadline);
    let mut sample = Sample {
        depth,
        duration_ms: millis(warmup + window),
        warming: true,
        ..Sample::default()
    };
    // Taken when the warm-up actually ended, so a late wake-up does not stretch the window.
    let mut warmed = None;
    let mut last_error = None;
    let end = loop {
        let now = tokio::select! {
            biased;
            () = &mut warm, if warmed.is_none() => {
                // Also this round's reading: a second one, nanoseconds later, would rate
                // one socket read over almost no time.
                let now = Reading::of(meter);
                warmed = Some(now);
                sample.warming = false;
                now
            }
            () = &mut deadline => break Reading::of(meter),
            Some(next) = fetches.next() => {
                match next {
                    Ok(_) => sample.articles += 1,
                    Err(NntpError::Unavailable) => {
                        let reason = pool.connect_error().map_or_else(
                            || "cannot connect to the provider".to_owned(),
                            |reason| format!("cannot connect to the provider: {reason}"),
                        );
                        return Err(SampleError::Fatal(reason));
                    }
                    Err(NntpError::QuotaExhausted) => return Err(SampleError::Quota),
                    Err(
                        error @ (NntpError::AuthRejected { .. }
                        | NntpError::ConnectionLimit { .. }),
                    ) => {
                        return Err(SampleError::Fatal(error.to_string()));
                    }
                    Err(error) => {
                        sample.failed += 1;
                        last_error = Some(error);
                    }
                }
                if pool.exhausted() {
                    return Err(SampleError::Quota);
                }
                if let Some(id) = ids.next() {
                    fetches.push(fetch(pool, id));
                }
                Reading::of(meter)
            }
        };
        sample.bytes = now.bytes - opened.bytes;
        sample.elapsed_ms = millis(now.at.duration_since(opened.at));
        sample.mb_per_s = warmed.unwrap_or(opened).rate_to(now);
        progress(sample);
    };
    sample.bytes = end.bytes - opened.bytes;
    sample.elapsed_ms = millis(end.at.duration_since(opened.at));
    sample.mb_per_s = warmed.unwrap_or(opened).rate_to(end);
    if sample.articles == 0 || sample.failed * 10 > sample.articles + sample.failed {
        let reason = last_error.map_or_else(|| "no article arrived".to_owned(), |e| e.to_string());
        return Err(SampleError::Fatal(format!(
            "{} of {} test articles failed: {reason}",
            sample.failed,
            sample.articles + sample.failed
        )));
    }
    // The final reading can hold bytes no progress update showed, such as the cut-off
    // article's.
    progress(sample);
    Ok(sample)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[allow(clippy::cast_precision_loss)] // Byte counts stay far below 2^52.
fn rate(bytes: u64, elapsed: Duration) -> f64 {
    let secs = elapsed.as_secs_f64();
    if secs > 0.0 {
        bytes as f64 / MB / secs
    } else {
        0.0
    }
}

/// The fastest depth at least [`TUNE_GAIN`] times faster than depth 1, else 1; lower
/// depths win ties. `None` without a depth 1 measurement.
fn best_depth(samples: &[Sample]) -> Option<usize> {
    let base = samples
        .iter()
        .find(|s| s.depth == 1)
        .map(|s| s.mb_per_s)
        .filter(|&r| r > 0.0)?;
    let mut sorted = samples.to_vec();
    sorted.sort_by_key(|s| s.depth);
    Some(
        sorted
            .iter()
            .filter(|s| s.mb_per_s >= base * TUNE_GAIN)
            .fold((1, base), |best, s| {
                if s.mb_per_s > best.1 {
                    (s.depth, s.mb_per_s)
                } else {
                    best
                }
            })
            .0,
    )
}

/// The fastest combo, but recommended only when it beats the saved settings `current`
/// (measured at `current_rate`) by [`TUNE_GAIN`]; otherwise the saved settings win.
fn best_combo(combos: &[Combo], current: Recommended, current_rate: f64) -> Recommended {
    if current_rate <= 0.0 {
        return current;
    }
    combos
        .iter()
        .filter(|c| c.mb_per_s >= current_rate * TUNE_GAIN)
        .max_by(|a, b| a.mb_per_s.total_cmp(&b.mb_per_s))
        .map_or(current, |c| Recommended {
            tls: c.tls,
            port: c.port,
            connections: u16::try_from(c.connections).unwrap_or(u16::MAX),
        })
}

/// Saves `depth` for `provider` unless its connection settings changed meanwhile.
/// Returns whether the stored settings changed; the caller applies them after releasing
/// the tune lease so no replacement production pool opens during the sweep.
async fn save_depth(admin: &Admin, provider: &config::Provider, depth: u8) -> Result<bool, String> {
    let mut store = admin.config.write().await;
    let mut next = store.settings().clone();
    let Some(target) = next.providers.iter_mut().find(|p| p.id == provider.id) else {
        return Err("the provider was removed during the test".to_owned());
    };
    if (
        &target.hostname,
        target.port,
        target.tls,
        &target.username,
        target.max_connections,
    ) != (
        &provider.hostname,
        provider.port,
        provider.tls,
        &provider.username,
        provider.max_connections,
    ) {
        return Err("the provider was edited during the test; nothing was saved".to_owned());
    }
    if target.pipeline_depth == depth {
        return Ok(false);
    }
    target.pipeline_depth = depth;
    store.save(next).await.map_err(|e| e.to_string())?;
    drop(store);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use infinidysk_nntp::{Credentials, TlsMode};
    use infinidysk_testkit::{Corpus, LoopbackServer};

    use super::*;

    #[test]
    fn best_depth_needs_a_ten_percent_gain_and_prefers_lower_depths() {
        let samples = |rates: &[f64]| -> Vec<Sample> {
            DEPTHS
                .iter()
                .zip(rates)
                .map(|(&depth, &mb_per_s)| Sample {
                    depth,
                    mb_per_s,
                    ..Sample::default()
                })
                .collect()
        };
        assert_eq!(best_depth(&samples(&[10.0, 10.9, 10.5, 10.0])), Some(1));
        assert_eq!(best_depth(&samples(&[10.0, 11.0, 12.0, 12.0])), Some(8));
        assert_eq!(best_depth(&samples(&[10.0, 30.0, 20.0, 25.0])), Some(4));
        assert_eq!(best_depth(&samples(&[0.0, 30.0, 20.0, 25.0])), None);
        assert_eq!(best_depth(&samples(&[])), None);
    }

    #[test]
    fn best_combo_needs_a_ten_percent_gain_and_picks_the_fastest() {
        let current = Recommended {
            tls: true,
            port: 563,
            connections: 10,
        };
        let combo = |tls: bool, port: u16, connections: usize, mb_per_s: f64| Combo {
            tls,
            port,
            connections,
            mb_per_s,
            articles: 1,
            failed: 0,
        };
        // No combo beats the saved settings by 10 %: keep them.
        assert_eq!(
            best_combo(
                &[combo(true, 563, 10, 10.0), combo(true, 443, 16, 10.9)],
                current,
                10.0
            ),
            current
        );
        // The fastest combo with a clear gain wins.
        assert_eq!(
            best_combo(
                &[
                    combo(true, 563, 10, 10.0),
                    combo(false, 119, 32, 12.0),
                    combo(true, 993, 8, 13.0)
                ],
                current,
                10.0
            ),
            Recommended {
                tls: true,
                port: 993,
                connections: 8
            }
        );
        // An unmeasurable baseline recommends no change.
        assert_eq!(
            best_combo(&[combo(true, 443, 16, 30.0)], current, 0.0),
            current
        );
        // A combo that could not be measured (unsupported port) never wins.
        assert_eq!(
            best_combo(
                &[
                    combo(true, 563, 10, 10.0),
                    Combo {
                        tls: false,
                        port: 119,
                        connections: 32,
                        mb_per_s: 0.0,
                        articles: 0,
                        failed: 1
                    }
                ],
                current,
                10.0
            ),
            current
        );
    }

    fn report(
        requested: usize,
        opened: usize,
        kind: Option<PoolConnectErrorKind>,
    ) -> PrewarmReport {
        let last_error = kind.map(|kind| PoolConnectError {
            kind,
            message: format!("{kind:?}"),
        });
        PrewarmReport {
            requested,
            opened,
            fatal_error: last_error
                .as_ref()
                .filter(|error| {
                    matches!(
                        error.kind,
                        PoolConnectErrorKind::ConnectionLimit | PoolConnectErrorKind::AuthRejected
                    )
                })
                .cloned(),
            last_error,
        }
    }

    #[test]
    fn prewarm_validation_separates_fatal_capacity_from_combo_skips() {
        assert!(validate_prewarm(&report(2, 2, None)).is_ok());
        for kind in [
            PoolConnectErrorKind::ConnectionLimit,
            PoolConnectErrorKind::AuthRejected,
        ] {
            let error = validate_prewarm(&report(2, 1, Some(kind))).unwrap_err();
            assert!(matches!(
                error,
                SampleError::Fatal(reason) if reason.contains("1/2")
            ));
        }
        assert!(matches!(
            validate_prewarm(&report(1, 0, Some(PoolConnectErrorKind::Unsupported))),
            Err(SampleError::Unsupported(_))
        ));
        assert!(matches!(
            validate_prewarm(&report(1, 0, Some(PoolConnectErrorKind::Timeout))),
            Err(SampleError::Timeout(_))
        ));
        // A reset or failed TLS handshake with nothing opened skips the port (#966); after
        // some connections opened it is still a capacity failure.
        assert!(matches!(
            validate_prewarm(&report(4, 0, Some(PoolConnectErrorKind::Endpoint))),
            Err(SampleError::Unsupported(_))
        ));
        assert!(matches!(
            validate_prewarm(&report(4, 2, Some(PoolConnectErrorKind::Endpoint))),
            Err(SampleError::Fatal(_))
        ));
        assert!(matches!(
            validate_prewarm(&report(1, 0, Some(PoolConnectErrorKind::Other))),
            Err(SampleError::Fatal(_))
        ));
        assert!(matches!(
            validate_prewarm(&report(0, 0, None)),
            Err(SampleError::Fatal(_))
        ));
    }

    #[test]
    fn an_explicit_limit_is_not_masked_by_a_later_timeout() {
        let mut report = report(4, 2, Some(PoolConnectErrorKind::Timeout));
        report.fatal_error = Some(PoolConnectError {
            kind: PoolConnectErrorKind::ConnectionLimit,
            message: "502 connection limit (100) reached".to_owned(),
        });
        let error = validate_prewarm(&report).unwrap_err();
        assert!(matches!(
            error,
            SampleError::Fatal(reason)
                if reason.contains("2/4") && reason.contains("502 connection limit")
        ));
    }

    #[test]
    fn combo_skips_are_narrow_and_repeated_timeouts_are_fatal() {
        let mut previous = None;
        assert_eq!(
            combo_skip_reason(
                SampleError::Unsupported("port not supported".to_owned()),
                &mut previous,
                true,
                443,
            )
            .unwrap(),
            "port not supported"
        );
        assert!(
            combo_skip_reason(
                SampleError::Fatal("authentication rejected".to_owned()),
                &mut previous,
                true,
                563,
            )
            .is_err()
        );
        assert!(
            combo_skip_reason(SampleError::Quota, &mut previous, true, 563)
                .unwrap_err()
                .contains("quota")
        );
        assert_eq!(
            combo_skip_reason(
                SampleError::Timeout("first timeout".to_owned()),
                &mut previous,
                true,
                563,
            )
            .unwrap(),
            "first timeout"
        );
        let repeated = combo_skip_reason(
            SampleError::Timeout("second timeout".to_owned()),
            &mut previous,
            false,
            119,
        )
        .unwrap_err();
        assert!(repeated.contains("repeated provider timeouts"));
        assert!(repeated.contains("563") && repeated.contains("119"));
        assert!(repeated.contains("first timeout") && repeated.contains("second timeout"));
    }

    #[test]
    fn depth_endpoint_uses_the_whole_recommendation() {
        let provider = config::Provider {
            hostname: "news.example.com".to_owned(),
            port: 563,
            tls: true,
            max_connections: 50,
            ..config::Provider::default()
        };
        let recommended = Recommended {
            tls: false,
            port: 119,
            connections: 8,
        };
        let depth = recommended_provider(&provider, recommended);
        assert_eq!(
            (depth.port, depth.tls, depth.max_connections),
            (119, false, 8)
        );
        assert_eq!(depth.hostname, provider.hostname);
        assert_eq!(depth.id, provider.id);
        assert_eq!(
            (provider.port, provider.tls, provider.max_connections),
            (563, true, 50)
        );
    }

    /// Two test articles, the provider's quota counter, and a plain endpoint to the server.
    async fn loopback() -> (
        LoopbackServer,
        Vec<infinidysk_testkit::Article>,
        Arc<Usage>,
        Endpoint,
    ) {
        let corpus = Corpus::generate(1025, 2, 100_000);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .expect("the loopback server starts");
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .expect("a plain loopback endpoint is valid");
        (
            server,
            corpus.articles,
            Arc::new(Usage::default()),
            endpoint,
        )
    }

    fn status_line(id: &str) -> u64 {
        format!("222 0 <{id}> body follows\r\n").len() as u64
    }

    const WARM_UP: Duration = Duration::from_millis(100);

    async fn wait_closed(server: &LoopbackServer) {
        for _ in 0..100 {
            if server.open_connections() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(server.open_connections(), 0);
    }

    #[tokio::test]
    async fn sample_rejects_partial_capacity_before_any_body() {
        let corpus = Corpus::generate(1025, 2, 100_000);
        let server = LoopbackServer::start_limited(corpus.articles.clone(), 1)
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let quota = Arc::new(Usage::default());
        let ids: Vec<_> = corpus
            .articles
            .iter()
            .map(|article| article.message_id.clone())
            .collect();

        let error = sample(
            endpoint,
            &quota,
            2,
            1,
            &ids,
            (0, Duration::ZERO, Duration::from_millis(10)),
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            SampleError::Fatal(reason)
                if reason.contains("1/2") && reason.contains("502")
        ));
        assert_eq!(server.body_commands(), 0);
        wait_closed(&server).await;
    }

    #[tokio::test]
    async fn sample_skips_an_endpoint_that_resets_the_handshake() {
        // A port that takes the connection and drops it, like 443 resetting a TLS hello.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                drop(socket);
            }
        });
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Unverified,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let error = sample(
            endpoint,
            &Arc::new(Usage::default()),
            4,
            1,
            &["id".to_owned()],
            (0, Duration::ZERO, Duration::from_millis(10)),
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(error, SampleError::Unsupported(_)), "{error:?}");
    }

    #[tokio::test]
    async fn sample_auth_rejection_is_fatal_before_any_body() {
        let (server, articles, quota, _) = loopback().await;
        server.refuse_logins(Some("481 Authentication failed"));
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            Some(Credentials {
                username: "reader".to_owned(),
                password: "secret".to_owned(),
            }),
            Duration::from_secs(5),
        )
        .unwrap();
        let ids: Vec<_> = articles
            .iter()
            .map(|article| article.message_id.clone())
            .collect();

        let error = sample(
            endpoint,
            &quota,
            1,
            1,
            &ids,
            (0, Duration::ZERO, Duration::from_millis(10)),
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            SampleError::Fatal(reason)
                if reason.contains("0/1") && reason.contains("481")
        ));
        assert_eq!(server.body_commands(), 0);
        wait_closed(&server).await;
    }

    #[tokio::test]
    async fn sample_quota_exhaustion_is_fatal_without_opening_connections() {
        let (server, articles, quota, endpoint) = loopback().await;
        quota.set_cap(Some(1));
        quota.set_used(1);
        let ids: Vec<_> = articles
            .iter()
            .map(|article| article.message_id.clone())
            .collect();

        let error = sample(
            endpoint,
            &quota,
            1,
            1,
            &ids,
            (0, Duration::ZERO, Duration::from_millis(10)),
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(error, SampleError::Quota));
        assert_eq!(server.open_connections(), 0);
        assert_eq!(server.body_commands(), 0);
    }

    #[tokio::test]
    async fn the_window_counts_wire_bytes_and_the_article_it_cuts_off() {
        let (server, articles, quota, endpoint) = loopback().await;
        let [a, b] = [&articles[0], &articles[1]];
        // a is held until well after the warm-up, so every byte arrives in the window.
        let (asked, release) = server.hold_article(&a.message_id);
        let held = WARM_UP * 5;
        tokio::spawn(async move {
            let _ = asked.await;
            tokio::time::sleep(held).await;
            let _ = release.send(());
        });
        // b's data lines arrive; its `=yend` trailer is held past the window.
        let (_arrived, _release) = server.hold_trailer(&b.message_id);
        let ids = [a.message_id.clone(), b.message_id.clone()];
        // Production traffic on the same provider while the test runs.
        let shown = Mutex::new(None);
        let production = |update: Sample| {
            quota.set_used(quota.used() + 5_000_000);
            *shown.lock().unwrap_or_else(PoisonError::into_inner) = Some(update);
        };
        // Long enough for a loaded machine to read both articles' data.
        let window = Duration::from_secs(2);
        let sample = sample(
            endpoint,
            &quota,
            1,
            1,
            &ids,
            (0, WARM_UP, window),
            &production,
        )
        .await
        .expect("the sample succeeds");

        let cut = b
            .wire
            .windows(5)
            .rposition(|w| w == b"=yend")
            .expect("a yEnc article has a trailer");
        let expected = status_line(&a.message_id)
            + a.wire.len() as u64
            + status_line(&b.message_id)
            + cut as u64;
        assert_eq!(sample.bytes, expected);
        let shown = shown
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .expect("progress was shown");
        assert_eq!(
            (shown.bytes, shown.mb_per_s.to_bits()),
            (sample.bytes, sample.mb_per_s.to_bits()),
            "the job shows the final sample"
        );
        assert!(expected > 2 * 100_000, "yEnc framing counts");
        assert_eq!((sample.articles, sample.failed), (1, 0));
        assert!(
            quota.used() >= 5_000_000 + expected,
            "the quota counts the test"
        );
        assert!(sample.elapsed_ms >= 2100, "{}", sample.elapsed_ms);
        // The window runs from the warm-up reading, taken on time while a is held.
        let observed = rate(
            expected,
            Duration::from_millis(sample.elapsed_ms).saturating_sub(WARM_UP),
        );
        assert!(
            (sample.mb_per_s - observed).abs() <= observed * 0.02,
            "{} MB/s rated, {observed} MB/s observed",
            sample.mb_per_s
        );
    }

    #[tokio::test]
    async fn bytes_from_the_warm_up_do_not_raise_the_rate() {
        let (server, articles, quota, endpoint) = loopback().await;
        let [a, b] = [&articles[0], &articles[1]];
        // Nothing of b arrives, so all bytes are a's, read during the warm-up.
        let (_arrived, _release) = server.hold_article(&b.message_id);
        let ids = [a.message_id.clone(), b.message_id.clone()];
        let timing = (0, Duration::from_secs(2), Duration::from_millis(300));
        let sample = sample(endpoint, &quota, 1, 1, &ids, timing, &|_| {})
            .await
            .expect("the sample succeeds");
        assert_eq!(
            sample.bytes,
            status_line(&a.message_id) + a.wire.len() as u64
        );
        assert!(sample.mb_per_s.abs() < f64::EPSILON, "{}", sample.mb_per_s);
    }
}
