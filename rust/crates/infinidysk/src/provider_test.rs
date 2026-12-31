//! Provider speed tests and connection/pipeline auto-tuning. Both download a public test
//! NZB from one provider while the benchmark gate pauses queue, health and watchtower
//! work, and stop when playback starts.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use infinidysk_db::Db;
use infinidysk_nntp::{
    Account, ArticleFuture, Body as NntpBody, Downloads, Endpoint, Error as NntpError, Lease, Pool,
    PoolConfig, PoolConnectError, PoolConnectErrorKind, PrewarmReport, Usage,
};
use infinidysk_queue::nzb;
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::admin::{Admin, ApiError, Fail};
use crate::app;
use crate::config;
use crate::metrics::unix_ms;

mod budget;
mod policy;
mod speed;
mod window;
mod workload;

use workload::{Corpus, MANIFEST, MANIFEST_MAX};
/// How long running work gets to finish before a test gives up as busy.
const DRAIN: Duration = Duration::from_secs(10);
const SAMPLE_SHUTDOWN: Duration = Duration::from_secs(10);
const DEPTHS: [usize; 4] = [1, 4, 8, 16];
/// Candidate port/security combos a tune sweeps: SSL 563/443/993, plain 119.
const PORTS: [(bool, u16); 4] = [(true, 563), (true, 443), (true, 993), (false, 119)];
/// Candidate connection counts a tune sweeps, capped by the account's max connections.
const CONNECTIONS: [u16; 4] = [4, 8, 16, 32];
/// How long a tune waits after the provider refused a connection over its limit: it may
/// still count the connections the last measurement closed.
const LIMIT_SETTLE: Duration = Duration::from_secs(5);
/// How often one measurement lowers its connection count before the tune gives up.
const LIMIT_RETRIES: usize = 4;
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
    Stopping,
    Done,
    Failed,
    Cancelled,
}

impl RunState {
    pub(crate) const fn ended(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = TestPhase)]
pub enum Phase {
    Preparing,
    Waiting,
    Opening,
    WarmingUp,
    Measuring,
    CleaningUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Direct,
    Socks5,
}

impl Route {
    pub(crate) fn of(provider: &config::Provider) -> Self {
        if infinidysk_proxy::global()
            .proxy_for(&provider.hostname)
            .is_some()
        {
            Self::Socks5
        } else {
            Self::Direct
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = TestReason)]
pub enum Reason {
    Cancelled,
    Shutdown,
    SettingsChanged,
    Playback,
    Busy,
    TimeLimit,
    TestNzb,
    Connect,
    Budget,
    Quota,
    ArticleMissing,
    InvalidReply,
    ConnectionLost,
    Incomplete,
    IdleConnections,
    NoProgress,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[schema(as = TestProblem)]
pub struct Problem {
    reason: Reason,
    detail: String,
}

impl Problem {
    pub(crate) fn new(reason: Reason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = TestWarning)]
pub enum Warning {
    ReducedCapacity,
    SingleConnection,
    Stalls,
    RepeatedArticles,
    CleanupUnverified,
    NotStored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    None,
    Explicit,
    Suspected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct LimitEvidence {
    kind: LimitKind,
    stage: Option<String>,
    reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, ToSchema)]
#[schema(as = TestPercentiles)]
pub struct Percentiles {
    p50: f64,
    p90: f64,
    p99: f64,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct Job {
    id: Uuid,
    kind: Kind,
    state: RunState,
    route: Option<Route>,
    budget_bytes: Option<u64>,
    limit_mb_per_s: Option<u32>,
    ignore_download_limit: bool,
    providers: Vec<Run>,
}

impl Job {
    pub(crate) fn begin_stop(&mut self) {
        if self.state.ended() {
            return;
        }
        self.state = RunState::Stopping;
        for run in &mut self.providers {
            if !run.state.ended() {
                run.state = RunState::Stopping;
            }
        }
    }
}

/// One provider's part of a job.
#[derive(Clone, Serialize, ToSchema)]
pub struct Run {
    provider_id: Uuid,
    name: String,
    state: RunState,
    phase: String,
    stage: Option<Phase>,
    connections: usize,
    configured_connections: Option<usize>,
    peak_open_connections: Option<usize>,
    reserved_connections: Option<usize>,
    tested_connections: Option<usize>,
    sustained_connections: Option<usize>,
    limit_evidence: Option<LimitEvidence>,
    depth_connections: Option<usize>,
    sample: Option<Sample>,
    depths: Vec<TuneSample>,
    current_depth: u8,
    recommended_depth: Option<u8>,
    combos: Vec<Combo>,
    recommended: Option<Recommended>,
    applied: bool,
    received_bytes: u64,
    saved: bool,
    warnings: Vec<Warning>,
    error: Option<String>,
    failure: Option<Problem>,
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
    /// Connections that dropped during the measurement.
    lost_connections: usize,
}

impl Combo {
    fn new(tls: bool, port: u16, connections: usize, sample: &TuneSample) -> Self {
        Self {
            tls,
            port,
            connections,
            mb_per_s: sample.mb_per_s,
            articles: sample.articles,
            failed: sample.failed,
            lost_connections: sample.lost_connections,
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

/// NNTP data received in a timed tune run.
#[derive(Clone, Copy, Debug, Default, Serialize, ToSchema)]
pub struct TuneSample {
    depth: usize,
    bytes: u64,
    elapsed_ms: u64,
    duration_ms: u64,
    warming: bool,
    articles: usize,
    failed: usize,
    mb_per_s: f64,
    /// Connections that dropped during the measurement.
    lost_connections: usize,
}

/// Progress and verified result of a speed measurement.
#[derive(Clone, Debug, Default, PartialEq, Serialize, ToSchema)]
pub struct Sample {
    depth: usize,
    warmup_ms: u64,
    window_ms: u64,
    elapsed_ms: u64,
    warming: bool,
    bytes: u64,
    window_bytes: u64,
    mb_per_s: Option<f64>,
    seconds_mb_per_s: Vec<f64>,
    articles: usize,
    window_articles: usize,
    decoded_bytes: u64,
    longest_silence_ms: Option<u64>,
    stalls: usize,
    status_wait: Option<Percentiles>,
    body: Option<Percentiles>,
    repeats: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Speed {
    mb_per_s: f64,
    at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    route: Option<Route>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    depth: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    configured_connections: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peak_open_connections: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserved_connections: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tested_connections: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sustained_connections: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit_evidence: Option<LimitKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit_mb_per_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repeats: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ignore_download_limit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    corpus_seed: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct TestStatus {
    job: Option<Job>,
    speeds: HashMap<Uuid, Speed>,
    previews: HashMap<Uuid, policy::SpeedTestPreview>,
}

#[derive(Serialize, ToSchema)]
pub struct Started {
    id: Uuid,
}

pub struct Tests {
    current: Mutex<Option<Current>>,
    speeds: Mutex<HashMap<Uuid, Speed>>,
    commit: tokio::sync::Mutex<()>,
    manifest: tokio::sync::Mutex<Option<Arc<Corpus>>>,
    http: reqwest::Client,
    db: Db,
}

struct Current {
    id: Uuid,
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
            .timeout(Duration::from_secs(30))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()?;
        Ok(Self {
            current: Mutex::default(),
            speeds: Mutex::new(speeds),
            commit: tokio::sync::Mutex::default(),
            manifest: tokio::sync::Mutex::default(),
            http,
            db,
        })
    }

    pub(super) async fn manifest(&self, agent: HeaderValue) -> Result<Arc<Corpus>, String> {
        let mut cached = self.manifest.lock().await;
        if let Some(corpus) = &*cached {
            return Ok(Arc::clone(corpus));
        }
        let failed = |e: reqwest::Error| format!("could not download the test NZB: {e}");
        let mut response = self
            .http
            .get(MANIFEST)
            .header(reqwest::header::USER_AGENT, agent)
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
        let corpus = Arc::new(Corpus::from_nzb(parsed).map_err(|e| e.to_string())?);
        *cached = Some(Arc::clone(&corpus));
        drop(cached);
        Ok(corpus)
    }

    pub(super) async fn store(&self, id: Uuid, speed: Speed) -> Result<(), String> {
        let mut speeds = self
            .speeds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        speeds.insert(id, speed);
        let json = serde_json::to_string(&speeds).map_err(|e| e.to_string())?;
        self.db
            .write_config(&[(SPEEDS_KEY, &json)], &[])
            .await
            .map_err(|e| e.to_string())?;
        *self.speeds.lock().unwrap_or_else(PoisonError::into_inner) = speeds;
        Ok(())
    }

    async fn stop(&self, id: Uuid) -> Result<(), Fail> {
        let _commit = self.commit.lock().await;
        let guard = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let current = guard
            .as_ref()
            .filter(|current| current.id == id)
            .ok_or(Fail::NotFound)?;
        current.cancel.cancel();
        lock(&current.job).begin_stop();
        drop(guard);
        Ok(())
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
            previews: HashMap::new(),
        }
    }
}

fn lock(job: &Mutex<Job>) -> std::sync::MutexGuard<'_, Job> {
    job.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run_for(provider: &config::Provider) -> Run {
    Run {
        provider_id: provider.id,
        name: if provider.name.is_empty() {
            provider.hostname.clone()
        } else {
            provider.name.clone()
        },
        state: RunState::Pending,
        phase: String::new(),
        stage: None,
        connections: provider.max_connections.into(),
        configured_connections: None,
        peak_open_connections: None,
        reserved_connections: None,
        tested_connections: None,
        sustained_connections: None,
        limit_evidence: None,
        depth_connections: None,
        sample: None,
        depths: Vec::new(),
        current_depth: provider.pipeline_depth,
        recommended_depth: None,
        combos: Vec::new(),
        recommended: None,
        applied: false,
        received_bytes: 0,
        saved: false,
        warnings: Vec::new(),
        error: None,
        failure: None,
    }
}

/// Starts a speed test of one saved provider, enabled or not, at its saved settings.
#[utoipa::path(post, path = "/api/v1/providers/{id}/speed-test", tag = "settings",
    params(("id" = Uuid, Path)),
    request_body = policy::SpeedTestRequest,
    responses((status = 202, body = Started), (status = 400, body = ApiError),
        (status = 404, body = ApiError),
        (status = 409, body = ApiError, description = "A test is already running or the preview is stale")))]
pub async fn post_speed_test(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
    body: Result<Json<policy::SpeedTestRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Started>), Fail> {
    let store = admin.config.read().await;
    let settings = store.settings();
    let provider = settings
        .providers
        .iter()
        .find(|provider| provider.id == id)
        .ok_or(Fail::NotFound)?;
    let route = Route::of(provider);
    let reserve = policy::reserve_for(provider, policy::primary_priority(settings));
    let revision = store.revision();
    let admission = policy::admit(body, id, settings, revision, route, |id| {
        admin.live.quotas().usage(id)
    })?;
    let provider = admission.provider.clone();
    drop(store);
    let mut current = admin
        .tests
        .current
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if current
        .as_ref()
        .is_some_and(|current| !lock(&current.job).state.ended())
    {
        return Err(Fail::Conflict(
            "a provider test is already running".to_owned(),
        ));
    }
    let id = Uuid::now_v7();
    let job = Arc::new(Mutex::new(Job {
        id,
        kind: Kind::Speed,
        state: RunState::Pending,
        route: Some(admission.route),
        budget_bytes: Some(admission.budget_bytes),
        limit_mb_per_s: admission.limit_mb_per_s,
        ignore_download_limit: admission.ignore_download_limit,
        providers: vec![run_for(&provider)],
    }));
    let cancel = admin.cancel.child_token();
    *current = Some(Current {
        id,
        job: Arc::clone(&job),
        cancel: cancel.clone(),
    });
    drop(current);
    tokio::spawn(speed::run(
        Arc::clone(&admin),
        job,
        admission,
        revision,
        reserve,
        cancel,
    ));
    Ok((StatusCode::ACCEPTED, Json(Started { id })))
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
    let mut status = admin.tests.status();
    let store = admin.config.read().await;
    status.previews = policy::previews(
        store.settings(),
        store.revision(),
        Route::of,
        &status.speeds,
        unix_ms(std::time::SystemTime::now()),
        |id| admin.live.quotas().usage(id),
    );
    drop(store);
    Json(status)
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

/// Stops only test job `id`.
#[utoipa::path(delete, path = "/api/v1/provider-tests/{id}", tag = "settings",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn delete_provider_test(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    admin.tests.stop(id).await?;
    Ok(StatusCode::NO_CONTENT)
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
        .is_some_and(|c| !lock(&c.job).state.ended())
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
        route: None,
        budget_bytes: None,
        limit_mb_per_s: None,
        ignore_download_limit: false,
        providers: providers.iter().map(run_for).collect(),
    }));
    let cancel = admin.cancel.child_token();
    *current = Some(Current {
        id,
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
    let agent = crate::fetch::user_agent(&admin.config.read().await.settings().search.user_agent);
    let ids = tokio::select! {
        ids = admin.tests.manifest(agent) => ids,
        () = cancel.cancelled() => Err("cancelled".to_owned()),
    };
    let ids = match ids {
        Ok(corpus) if corpus.len() == 0 => Err("the test NZB has no articles".to_owned()),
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
    let ids: Vec<String> = ids
        .articles()
        .iter()
        .map(|article| article.id.clone())
        .collect();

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
                    let progress = |sample: TuneSample| {
                        edit(index, &|r| match r.depths.last_mut() {
                            Some(last) if last.depth == sample.depth => *last = sample,
                            _ => r.depths.push(sample),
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
                    // A sweep that starts over replaces the depths measured before.
                    let on_depth = |connections: usize| {
                        edit(index, &|r| {
                            r.depth_connections = Some(connections);
                            r.depths.clear();
                        });
                    };
                    let on_limit = |connections: usize, reason: &str| {
                        edit(index, &|r| {
                            r.tested_connections = Some(connections);
                            r.limit_evidence = Some(LimitEvidence {
                                kind: LimitKind::Explicit,
                                stage: None,
                                reason: Some(reason.to_owned()),
                            });
                        });
                    };
                    let target = Target {
                        quota: admin.live.quotas().usage(provider.id),
                        account: admin.live.accounts.of(provider),
                        ids: &ids,
                    };
                    let report = Report {
                        progress: &progress,
                        on_combo: &on_combo,
                        on_depth: &on_depth,
                        on_limit: &on_limit,
                        phase: &phase,
                    };
                    measure_with_lease(kind, provider, &target, &report, &cancel, lease).await
                }
                None => Err(Stop::Failed(
                    "the providers are busy; try again when nothing is playing or importing"
                        .to_owned(),
                )),
            }
        };
        drop(speed_lease);
        let outcome = match result {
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
    /// The provider allowed only `opened` connections and named its limit as the reason.
    Limited { opened: usize, reason: String },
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
            Self::Fatal(reason)
            | Self::Limited { reason, .. }
            | Self::Unsupported(reason)
            | Self::Timeout(reason) => f.write_str(reason),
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
        if error.kind == PoolConnectErrorKind::ConnectionLimit {
            return Err(SampleError::Limited {
                opened: report.opened,
                reason: capacity_reason(report, Some(error)),
            });
        }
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

/// What a tune measures against, besides the provider's own settings.
struct Target<'a> {
    quota: Arc<Usage>,
    account: Arc<Account>,
    ids: &'a [String],
}

/// Where a tune reports what it does and finds.
struct Report<'a> {
    progress: &'a (dyn Fn(TuneSample) + Sync),
    on_combo: &'a (dyn Fn(Combo) + Sync),
    /// The depth sweep starts, or starts over, with this many connections.
    on_depth: &'a (dyn Fn(usize) + Sync),
    /// The provider allows only this many connections, and what it said.
    on_limit: &'a (dyn Fn(usize, &str) + Sync),
    phase: &'a (dyn Fn(String) + Sync),
}

async fn measure_with_lease(
    kind: Kind,
    provider: &config::Provider,
    target: &Target<'_>,
    report: &Report<'_>,
    cancel: &CancellationToken,
    lease: &Lease,
) -> Result<Measured, Stop> {
    let measured = async {
        match kind {
            Kind::Speed => Err("speed tests use the budgeted runner".to_owned()),
            Kind::Tune => tune(provider, target, report).await,
        }
    };
    tokio::select! {
        result = measured => result.map_err(Stop::Failed),
        reason = stopped(cancel, lease) => Err(reason),
    }
}

/// Takes the measurements of one tune within the connection limit found so far.
struct Sampler<'a> {
    target: &'a Target<'a>,
    report: &'a Report<'a>,
    /// Most connections the provider allowed; lowered when it refuses one over its limit.
    limit: usize,
    settle: Duration,
}

impl Sampler<'_> {
    /// Measures with `connections`, or as many as the provider allows; returns how many
    /// that were. A first refusal is only waited out: the provider may still count
    /// connections that have just closed. A repeated one lowers the limit for the rest of
    /// the tune.
    async fn sample(
        &mut self,
        endpoint: &Endpoint,
        connections: usize,
        depth: usize,
        timing: (usize, Duration, Duration),
        progress: &(dyn Fn(TuneSample) + Sync),
    ) -> Result<(usize, TuneSample), SampleError> {
        let mut refusals = 0;
        loop {
            let count = connections.min(self.limit);
            let result = sample(
                endpoint.clone(),
                self.target,
                count,
                depth,
                timing,
                progress,
            );
            let (opened, reason) = match result.await {
                Err(SampleError::Limited { opened, reason })
                    if opened > 0 && refusals < LIMIT_RETRIES =>
                {
                    (opened, reason)
                }
                result => return result.map(|sample| (count, sample)),
            };
            if refusals > 0 {
                self.limit = opened.min(count - 1).max(1);
                tracing::info!(limit = self.limit, %reason, "tune goes on with fewer connections");
                (self.report.on_limit)(self.limit, &reason);
            }
            refusals += 1;
            tokio::time::sleep(self.settle).await;
        }
    }
}

async fn tune(
    provider: &config::Provider,
    target: &Target<'_>,
    report: &Report<'_>,
) -> Result<Measured, String> {
    let endpoint = app::endpoint(provider).map_err(|e| e.to_string())?;
    let ids = target.ids.len();
    let saved = usize::from(provider.max_connections);
    let depth = provider.pipeline_depth.into();
    let mut sampler = Sampler {
        target,
        report,
        limit: saved,
        settle: LIMIT_SETTLE,
    };
    // Baseline and combo runs report through `on_combo`; their progress must
    // not land in `depths`, which charts the pipeline-depth sweep only.
    let none = |_: TuneSample| {};
    // Baseline: the provider's saved port, security and connection count.
    (report.phase)("measuring the saved settings".to_owned());
    let (count, baseline) = sampler
        .sample(
            &endpoint,
            saved,
            depth,
            (0, TUNE_WARMUP, TUNE_WINDOW),
            &none,
        )
        .await
        .map_err(|e| e.to_string())?;
    let mut combos = vec![Combo::new(provider.tls, provider.port, count, &baseline)];
    let total = PORTS.len() * CONNECTIONS.len() + 1;
    let mut tried = 1usize;
    let mut previous_timeout: Option<String> = None;
    // Ports that could not be used at all: their other connection counts would
    // fail the same way, so they are marked skipped without another connect.
    let mut unusable: Vec<(bool, u16)> = Vec::new();
    for &(tls, port) in &PORTS {
        for &count in &CONNECTIONS {
            let count = usize::from(count).min(sampler.limit);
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
                    report.on_combo,
                    &mut combos,
                );
                continue;
            }
            (report.phase)(format!(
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
            let timing = (tried * ids / total, TUNE_WARMUP, TUNE_WINDOW);
            tried += 1;
            let measured = sampler
                .sample(&combo_endpoint, count, depth, timing, &none)
                .await;
            let (count, measured) = match measured {
                Ok(measured) => measured,
                Err(error) => {
                    if matches!(error, SampleError::Unsupported(_)) {
                        unusable.push((tls, port));
                    }
                    let reason = combo_skip_reason(error, &mut previous_timeout, tls, port)?;
                    record_failed_combo(tls, port, count, &reason, report.on_combo, &mut combos);
                    continue;
                }
            };
            let combo = Combo::new(tls, port, count, &measured);
            (report.on_combo)(combo);
            combos.push(combo);
        }
    }
    let mut recommended = recommend(&combos, provider, sampler.limit, baseline.mb_per_s);
    let depth_endpoint =
        app::endpoint(&recommended_provider(provider, recommended)).map_err(|e| e.to_string())?;
    let samples = 'sweep: loop {
        let connections = usize::from(recommended.connections);
        (report.on_depth)(connections);
        let mut samples = Vec::with_capacity(DEPTHS.len());
        for (i, depth) in DEPTHS.into_iter().enumerate() {
            (report.phase)(format!("testing pipeline depth {depth}"));
            // Each depth starts on other articles than the last.
            let timing = (i * ids / DEPTHS.len(), TUNE_WARMUP, TUNE_WINDOW);
            let (count, sample) = sampler
                .sample(&depth_endpoint, connections, depth, timing, report.progress)
                .await
                .map_err(|e| e.to_string())?;
            if count < connections {
                // Depths compare only at one connection count: start over with this one.
                recommended.connections = u16::try_from(count).unwrap_or(u16::MAX);
                continue 'sweep;
            }
            samples.push(sample);
        }
        break samples;
    };
    Ok(best_depth(&samples)
        .and_then(|d| u8::try_from(d).ok())
        .map_or(Measured::Inconclusive, |depth| {
            Measured::Tune(TuneResult { depth, recommended })
        }))
}

/// The best combo the provider's `limit` still allows, else the saved settings within it.
fn recommend(
    combos: &[Combo],
    provider: &config::Provider,
    limit: usize,
    current_rate: f64,
) -> Recommended {
    let allowed: Vec<_> = combos
        .iter()
        .copied()
        .filter(|combo| combo.connections <= limit)
        .collect();
    let current = Recommended {
        tls: provider.tls,
        port: provider.port,
        connections: provider
            .max_connections
            .min(u16::try_from(limit).unwrap_or(u16::MAX)),
    };
    best_combo(&allowed, current, current_rate)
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
        SampleError::Fatal(reason) | SampleError::Limited { reason, .. } => Err(reason),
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
        lost_connections: 0,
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
    target: &Target<'_>,
    connections: usize,
    depth: usize,
    (offset, warmup, window): (usize, Duration, Duration),
    progress: &(dyn Fn(TuneSample) + Sync),
) -> Result<TuneSample, SampleError> {
    let sample_id = Uuid::now_v7();
    let config = PoolConfig {
        max_connections: connections,
        pipeline_depth: depth,
        idle_timeout: warmup + window,
        min_connections: connections,
    };
    // Only this pool's connections add to `meter`; production traffic on the provider
    // adds to `quota` alone.
    let meter = Arc::new(Usage::within(Arc::clone(&target.quota)));
    let endpoint = endpoint.with_usage(Arc::clone(&meter));
    let pool = Pool::new(endpoint, config, Downloads::new(connections * depth))
        .map_err(|e| SampleError::Fatal(e.to_string()))?
        .with_account(Arc::clone(&target.account))
        // Five seconds of the production window: a provider that dropped a connection may
        // still count it, and a new one right away would go over its limit.
        .with_redial_hold(window / 2);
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
            target.ids,
            (offset, warmup, window),
            progress,
        )
        .await
    }
    .await;
    // A fetch owns the reconnect it started, and nothing polls it from here on: kept past
    // this point it would hold its slot until the shutdown gives up.
    drop(fetches);
    let shutdown = pool.shutdown(SAMPLE_SHUTDOWN).await;
    tracing::info!(
        %sample_id,
        requested = connections,
        opened,
        lost = pool.lost_connections(),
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
    progress: &(dyn Fn(TuneSample) + Sync),
) -> Result<TuneSample, SampleError> {
    let in_flight = connections * depth;
    let mut ids = ids.iter().cycle().skip(offset);
    // Nothing is requested before the first poll below, so `opened` holds no article bytes.
    fetches.extend(ids.by_ref().take(in_flight).map(|id| fetch(pool, id)));
    let opened = Reading::of(meter);
    let warm = tokio::time::sleep_until((opened.at + warmup).into());
    let deadline = tokio::time::sleep_until((opened.at + warmup + window).into());
    tokio::pin!(warm, deadline);
    let mut sample = TuneSample {
        depth,
        duration_ms: millis(warmup + window),
        warming: true,
        ..TuneSample::default()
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
        sample.lost_connections = pool.lost_connections();
        progress(sample);
    };
    sample.bytes = end.bytes - opened.bytes;
    sample.elapsed_ms = millis(end.at.duration_since(opened.at));
    sample.mb_per_s = warmed.unwrap_or(opened).rate_to(end);
    sample.lost_connections = pool.lost_connections();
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
fn best_depth(samples: &[TuneSample]) -> Option<usize> {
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

    #[tokio::test]
    async fn job_stop_rejects_another_id_and_stops_only_the_matching_job() {
        let path = std::env::temp_dir().join(format!(
            "infinidysk-provider-test-{}.sqlite",
            Uuid::now_v7()
        ));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("connect");
        let tests = Tests::load(db.clone()).await.expect("load");
        let id = Uuid::now_v7();
        let provider = config::Provider::default();
        let mut running = run_for(&provider);
        running.state = RunState::Running;
        let mut done = run_for(&provider);
        done.state = RunState::Done;
        let job = Arc::new(Mutex::new(Job {
            id,
            kind: Kind::Speed,
            state: RunState::Running,
            route: None,
            budget_bytes: None,
            limit_mb_per_s: None,
            ignore_download_limit: false,
            providers: vec![running, done],
        }));
        let cancel = CancellationToken::new();
        *tests.current.lock().unwrap_or_else(PoisonError::into_inner) = Some(Current {
            id,
            job: Arc::clone(&job),
            cancel: cancel.clone(),
        });

        assert!(matches!(tests.stop(Uuid::nil()).await, Err(Fail::NotFound)));
        assert!(!cancel.is_cancelled());
        assert_eq!(lock(&job).state, RunState::Running);

        assert!(tests.stop(id).await.is_ok());
        assert!(cancel.is_cancelled());
        {
            let current = lock(&job);
            assert_eq!(current.state, RunState::Stopping);
            assert_eq!(current.providers[0].state, RunState::Stopping);
            assert_eq!(current.providers[1].state, RunState::Done);
        }

        *tests.current.lock().unwrap_or_else(PoisonError::into_inner) = None;
        drop(tests);
        db.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn best_depth_needs_a_ten_percent_gain_and_prefers_lower_depths() {
        let samples = |rates: &[f64]| -> Vec<TuneSample> {
            DEPTHS
                .iter()
                .zip(rates)
                .map(|(&depth, &mb_per_s)| TuneSample {
                    depth,
                    mb_per_s,
                    ..TuneSample::default()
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
            lost_connections: 0,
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
                        failed: 1,
                        lost_connections: 0,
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
        let rejected = report(2, 1, Some(PoolConnectErrorKind::AuthRejected));
        assert!(matches!(
            validate_prewarm(&rejected),
            Err(SampleError::Fatal(reason)) if reason.contains("1/2")
        ));
        let limited = report(2, 1, Some(PoolConnectErrorKind::ConnectionLimit));
        assert!(matches!(
            validate_prewarm(&limited),
            Err(SampleError::Limited { opened: 1, reason }) if reason.contains("1/2")
        ));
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
            SampleError::Limited { opened: 2, reason }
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

    fn target<'a>(quota: &Arc<Usage>, ids: &'a [String]) -> Target<'a> {
        Target {
            quota: Arc::clone(quota),
            account: Arc::default(),
            ids,
        }
    }

    /// Runs one measurement of two connections against `server`; returns the connections
    /// used, the limits reported and the sampler's limit afterwards.
    async fn sample_two(
        server: &LoopbackServer,
        ids: &[String],
        settle: Duration,
    ) -> (usize, Vec<usize>, usize) {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let limits = Mutex::new(Vec::new());
        let on_limit = |limit: usize, reason: &str| {
            assert!(reason.contains("502"), "{reason}");
            limits.lock().unwrap().push(limit);
        };
        let target = target(&Arc::default(), ids);
        let report = Report {
            progress: &|_| {},
            on_combo: &|_| {},
            on_depth: &|_| {},
            on_limit: &on_limit,
            phase: &|_| {},
        };
        let mut sampler = Sampler {
            target: &target,
            report: &report,
            limit: 2,
            settle,
        };
        let timing = (0, Duration::ZERO, Duration::from_millis(100));
        let (count, sample) = sampler
            .sample(&endpoint, 2, 1, timing, &|_| {})
            .await
            .expect("the tune goes on");
        assert!(sample.articles > 0);
        let limit = sampler.limit;
        (count, limits.into_inner().unwrap(), limit)
    }

    #[tokio::test]
    async fn a_tune_goes_on_with_the_connections_the_provider_allows() {
        let corpus = Corpus::generate(1025, 2, 100_000);
        let ids: Vec<_> = corpus
            .articles
            .iter()
            .map(|a| a.message_id.clone())
            .collect();
        let server = LoopbackServer::start_limited(corpus.articles, 1)
            .await
            .unwrap();
        let found = sample_two(&server, &ids, Duration::from_millis(10)).await;
        assert_eq!(found, (1, vec![1], 1));
    }

    #[tokio::test]
    async fn a_connection_the_provider_still_counts_does_not_lower_the_limit() {
        let corpus = Corpus::generate(1025, 2, 100_000);
        let ids: Vec<_> = corpus
            .articles
            .iter()
            .map(|a| a.message_id.clone())
            .collect();
        let server = LoopbackServer::start_limited(corpus.articles, 2)
            .await
            .unwrap();
        // One of the two is taken at first and closes while the tune waits.
        let taken = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
        while server.open_connections() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let close = async {
            while server.peak_connections() < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            drop(taken);
        };
        let (found, ()) =
            tokio::join!(sample_two(&server, &ids, Duration::from_millis(500)), close);
        assert_eq!(found, (2, vec![], 2));
    }

    #[test]
    fn the_recommendation_stays_within_the_limit_the_tune_found() {
        let provider = config::Provider {
            tls: true,
            port: 563,
            max_connections: 50,
            ..config::Provider::default()
        };
        let combo = |connections, mb_per_s| Combo {
            tls: true,
            port: 443,
            connections,
            mb_per_s,
            articles: 10,
            failed: 0,
            lost_connections: 0,
        };
        let combos = [combo(32, 300.0), combo(16, 200.0)];
        let pick = |limit| recommend(&combos, &provider, limit, 100.0);
        assert_eq!((pick(50).port, pick(50).connections), (443, 32));
        assert_eq!((pick(20).port, pick(20).connections), (443, 16));
        // Nothing measured fits: the saved settings, but no more than the provider allows.
        assert_eq!((pick(8).port, pick(8).connections), (563, 8));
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
            &target(&quota, &ids),
            2,
            1,
            (0, Duration::ZERO, Duration::from_millis(10)),
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            SampleError::Limited { opened: 1, reason }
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
            &target(&Arc::new(Usage::default()), &["id".to_owned()]),
            4,
            1,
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
            &target(&quota, &ids),
            1,
            1,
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
            &target(&quota, &ids),
            1,
            1,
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
        let production = |update: TuneSample| {
            quota.set_used(quota.used() + 5_000_000);
            *shown.lock().unwrap_or_else(PoisonError::into_inner) = Some(update);
        };
        // Long enough for a loaded machine to read both articles' data.
        let window = Duration::from_secs(2);
        let sample = sample(
            endpoint,
            &target(&quota, &ids),
            1,
            1,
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
        let sample = sample(endpoint, &target(&quota, &ids), 1, 1, timing, &|_| {})
            .await
            .expect("the sample succeeds");
        assert_eq!(
            sample.bytes,
            status_line(&a.message_id) + a.wire.len() as u64
        );
        assert!(sample.mb_per_s.abs() < f64::EPSILON, "{}", sample.mb_per_s);
    }

    #[tokio::test]
    async fn a_reconnect_in_flight_does_not_hold_up_the_sample_cleanup() {
        // Reconnects take far longer than the window, so some are in flight at its end.
        let corpus = Corpus::generate(1025, 8, 200_000);
        let server = Arc::new(
            LoopbackServer::start_impaired(
                corpus.articles.clone(),
                infinidysk_testkit::Impairment {
                    handshake_delay: Duration::from_secs(1),
                    bandwidth: Some(2_000_000),
                    ..infinidysk_testkit::Impairment::default()
                },
            )
            .await
            .unwrap(),
        );
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let ids: Vec<_> = corpus
            .articles
            .iter()
            .map(|article| article.message_id.clone())
            .collect();
        let provider = Arc::clone(&server);
        let hang_up = tokio::spawn(async move {
            while provider.body_commands() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            provider.hang_up();
        });

        let started = Instant::now();
        let result = sample(
            endpoint,
            &target(&Arc::new(Usage::default()), &ids),
            4,
            2,
            (0, Duration::ZERO, Duration::from_millis(400)),
            &|_| {},
        )
        .await;
        hang_up.await.unwrap();
        // How many articles beat the hang-up is up to timing; the cleanup is clean always.
        if let Err(error) = result {
            let error = error.to_string();
            assert!(!error.contains("cleanup failed"), "{error}");
        }
        assert!(started.elapsed() < SAMPLE_SHUTDOWN / 2);
        wait_closed(&server).await;
    }
}
