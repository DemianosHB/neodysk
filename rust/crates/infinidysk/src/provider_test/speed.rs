//! Speed tests on the provider's production workers (#1038 stage 2).

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt as _, StreamExt as _};
use infinidysk_core::gate::GateGuard;
use infinidysk_nntp::{
    DiagnosticReply, Error as NntpError, Pool, PoolConnectErrorKind, ReplyMeter,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::budget::{Command, Ledger, Outcome, Refused, Ticket};
use super::policy::{self, Admission, Reserve};
use super::window::{MEASURED, Reply as WindowReply, STALL, Tick, WARMUP, Window};
use super::workload::{Cursor, Draw, Workload};
use super::{
    Job, LimitEvidence, LimitKind, Phase, Problem, Reason, RunState, Sample, Speed, Warning, lock,
};
use crate::admin::Admin;
use crate::config;
use crate::metrics::unix_ms;

const SECOND: Duration = Duration::from_secs(1);
const HARD_LIMIT: Duration = Duration::from_secs(90);
/// Backstop margin around the pool's handover bound for the cleanup drains.
const DRAIN_MARGIN: Duration = Duration::from_secs(1);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
const MB: f64 = 1_000_000.0;

type Pending<'a> = Pin<Box<dyn Future<Output = (u64, DiagnosticReply)> + Send + 'a>>;

pub(super) async fn run(
    admin: Arc<Admin>,
    job: Arc<Mutex<Job>>,
    admission: Admission,
    revision: Uuid,
    reserve: Reserve,
    cancel: CancellationToken,
) {
    {
        let mut job = lock(&job);
        if job.state == RunState::Pending {
            job.state = RunState::Running;
        }
        job.providers[0].state = job.state;
        job.providers[0].stage = Some(Phase::Preparing);
    }
    let outcome = match execute(&admin, &job, admission, reserve, &cancel).await {
        Ok(verified) => commit(&admin, &job, revision, verified, &cancel).await,
        Err(problem) => Err(problem),
    };
    // The benchmark gate is released by now; due queue work starts without waiting out
    // the dispatcher's poll.
    admin.queue.wake_dispatcher();

    let state = match &outcome {
        Ok(()) => RunState::Done,
        Err(problem)
            if matches!(
                problem.reason,
                Reason::Cancelled | Reason::Shutdown | Reason::SettingsChanged | Reason::Playback
            ) =>
        {
            RunState::Cancelled
        }
        Err(_) => RunState::Failed,
    };
    let mut job = lock(&job);
    let run = &mut job.providers[0];
    if state != RunState::Done
        && let Some(sample) = &mut run.sample
    {
        sample.mb_per_s = None;
    }
    run.state = state;
    run.stage = None;
    run.failure = outcome.err();
    job.state = state;
}

async fn execute(
    admin: &Arc<Admin>,
    job: &Arc<Mutex<Job>>,
    admission: Admission,
    reserve: Reserve,
    cancel: &CancellationToken,
) -> Result<LeasedVerified, Problem> {
    // Due queue work and active imports get their turn before the test holds the gate.
    let gate = acquire_gate(admin, cancel).await?;
    // New VFS reads preempt the test immediately; an open read refuses the start.
    let Some(mut vfs_watch) = admin.vfs.sessions().watch_while_idle() else {
        return Err(Problem::new(
            Reason::Busy,
            "playback is active; try again when nothing is playing",
        ));
    };
    let agent = crate::fetch::user_agent(&admin.config.read().await.settings().search.user_agent);
    let corpus = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(stop_problem(admin, cancel, None)),
        corpus = admin.tests.manifest(agent) => corpus.map_err(|e| Problem::new(Reason::TestNzb, e))?,
    };
    let workload_len = corpus.len();
    let median_bytes = corpus.median_bytes();
    let min_body = corpus
        .articles()
        .iter()
        .map(|article| Command::Body(article).reservation())
        .min()
        .unwrap_or(0);
    let workload = Arc::new(Workload::new(corpus, Workload::random_seed()));
    let seed = workload.seed();
    tracing::debug!(
        seed,
        articles = workload_len,
        median_bytes,
        "provider test articles"
    );
    let cursor = workload.cursor();
    let Admission {
        provider,
        route,
        budget_bytes,
        limit_mb_per_s,
        ignore_download_limit,
        account,
    } = admission;
    let budget = NonZeroU64::new(budget_bytes)
        .ok_or_else(|| Problem::new(Reason::Quota, "the download quota is used up"))?;
    let siblings: Vec<Uuid> = account.siblings.iter().map(|member| member.id).collect();
    tracing::debug!(provider = %provider.id, ?siblings, "provider test account");
    let ledger = Ledger::new(account, budget)
        .map_err(|_| Problem::new(Reason::Quota, "the download quota is used up"))?;
    lock(job).budget_bytes = Some(ledger.budget());
    edit(job, |run| run.stage = Some(Phase::Waiting));
    let key = provider.id.to_string();
    if ignore_download_limit {
        return Err(Problem::new(
            Reason::Budget,
            "ignoring the download limit is not supported when measuring on production workers",
        ));
    }
    let diagnostic = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(stop_problem(admin, cancel, None)),
        diagnostic = admin.client.diagnose(&key, super::DRAIN) => {
            diagnostic.map_err(|busy| Problem::new(Reason::Busy, busy_reason(busy)))?
        }
    };
    // A VFS read that starts now preempts at once: cancelling the token cuts the test's
    // sockets within the handover bound, and measure stops with Reason::Playback. A read
    // that started since the watch was taken fires the changed() immediately.
    let token = diagnostic.token().clone();
    let watcher = tokio::spawn(async move {
        if vfs_watch.changed().await.is_ok() {
            token.cancel();
        }
    });
    let result = measure(
        job,
        &provider,
        route,
        limit_mb_per_s,
        ignore_download_limit,
        reserve,
        &ledger,
        &cursor,
        min_body,
        seed,
        diagnostic.pool(),
        &admin.cancel,
        cancel,
        diagnostic.token(),
        WARMUP,
        MEASURED,
        HARD_LIMIT,
    )
    .await;
    watcher.abort();
    if cancel.is_cancelled() || diagnostic.token().is_cancelled() {
        return Err(stop_problem(admin, cancel, Some(&diagnostic)));
    }
    let verified = result?;
    Ok(LeasedVerified {
        verified,
        diagnostic,
        gate,
    })
}

/// Due queue work and active imports get their turn before the test holds the benchmark
/// gate; the hold then lasts through commit. Bounded, so a busy queue answers Busy
/// instead of starving behind the test.
async fn acquire_gate(
    admin: &Arc<Admin>,
    cancel: &CancellationToken,
) -> Result<GateGuard, Problem> {
    const ACQUIRE: Duration = Duration::from_secs(10);
    const FIRST_PAUSE: Duration = Duration::from_millis(100);
    const MAX_PAUSE: Duration = Duration::from_secs(1);
    let deadline = Instant::now() + ACQUIRE;
    let mut pause = FIRST_PAUSE;
    loop {
        if !admin.queue.diagnostic_wait().await {
            return Ok(admin.benchmark.enter());
        }
        if Instant::now() >= deadline {
            return Err(Problem::new(
                Reason::Busy,
                "due queue work has priority; try again when it has run",
            ));
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(stop_problem(admin, cancel, None)),
            () = tokio::time::sleep(pause) => {}
        }
        pause = (pause * 2).min(MAX_PAUSE);
    }
}

#[derive(Debug)]
struct Verified {
    speed: Speed,
    store: bool,
}

struct LeasedVerified {
    verified: Verified,
    diagnostic: infinidysk_nntp::Diagnostic,
    /// The benchmark gate, held through commit so queue claims stay parked until the
    /// result is stored; drops exactly once.
    gate: GateGuard,
}

async fn commit(
    admin: &Arc<Admin>,
    job: &Arc<Mutex<Job>>,
    revision: Uuid,
    verified: LeasedVerified,
    cancel: &CancellationToken,
) -> Result<(), Problem> {
    let settings = admin.config.read().await;
    let commit = admin.tests.commit.lock().await;
    if settings.revision() != revision {
        return Err(Problem::new(
            Reason::SettingsChanged,
            "the provider settings or quota usage changed",
        ));
    }
    if cancel.is_cancelled() || verified.diagnostic.token().is_cancelled() {
        return Err(stop_problem(admin, cancel, Some(&verified.diagnostic)));
    }
    let LeasedVerified {
        verified: Verified { speed, store },
        diagnostic,
        gate,
    } = verified;
    let id = speed_provider(job);
    let stored = if store {
        Some(admin.tests.store(id, speed).await)
    } else {
        None
    };
    let mut job = lock(job);
    let run = &mut job.providers[0];
    match stored {
        Some(Ok(())) => run.saved = true,
        Some(Err(reason)) => {
            tracing::warn!(%reason, "could not store the provider speed");
            run.warnings.push(Warning::NotStored);
        }
        None => {}
    }
    run.state = RunState::Done;
    run.stage = None;
    job.state = RunState::Done;
    drop(job);
    drop(commit);
    drop(settings);
    drop(diagnostic);
    drop(gate);
    Ok(())
}

fn speed_provider(job: &Arc<Mutex<Job>>) -> Uuid {
    lock(job).providers[0].provider_id
}

fn stop_problem(
    admin: &Admin,
    cancel: &CancellationToken,
    diagnostic: Option<&infinidysk_nntp::Diagnostic>,
) -> Problem {
    stop_reason(
        &admin.cancel,
        cancel,
        diagnostic.map(infinidysk_nntp::Diagnostic::token),
    )
}

fn busy_reason(busy: infinidysk_nntp::Busy) -> String {
    use infinidysk_nntp::Busy;
    match busy {
        Busy::Active => "another provider test is already running".to_owned(),
        Busy::Playback => "playback started; try again when nothing is playing".to_owned(),
        Busy::Deadline => {
            "the providers are busy; try again when nothing is playing or importing".to_owned()
        }
        Busy::Unknown => "the provider is not configured".to_owned(),
    }
}

fn stop_reason(
    shutdown: &CancellationToken,
    cancel: &CancellationToken,
    playback: Option<&CancellationToken>,
) -> Problem {
    if shutdown.is_cancelled() {
        Problem::new(Reason::Shutdown, "the server is shutting down")
    } else if playback.is_some_and(CancellationToken::is_cancelled) {
        Problem::new(Reason::Playback, "playback started")
    } else if cancel.is_cancelled() {
        Problem::new(Reason::Cancelled, "stopped")
    } else {
        Problem::new(
            Reason::TimeLimit,
            "the test did not finish within 90 seconds",
        )
    }
}

#[allow(clippy::too_many_arguments)]
async fn measure(
    job: &Arc<Mutex<Job>>,
    provider: &config::Provider,
    route: super::Route,
    limit_mb_per_s: Option<u32>,
    ignore_download_limit: bool,
    reserve: Reserve,
    ledger: &Arc<Ledger>,
    cursor: &Cursor,
    min_body: u64,
    seed: u64,
    pool: &Pool,
    shutdown: &CancellationToken,
    cancel: &CancellationToken,
    playback: &CancellationToken,
    warmup: Duration,
    measured: Duration,
    hard_limit: Duration,
) -> Result<Verified, Problem> {
    let configured = usize::from(provider.max_connections);
    let (wanted, saved_depth, _) = policy::plan_shape(provider, reserve);
    if wanted == 0 || saved_depth == 0 {
        return Err(Problem::new(
            Reason::Internal,
            "the provider has no usable connection or pipeline depth",
        ));
    }
    let reserved = configured.saturating_sub(wanted);
    if min_body == 0 {
        return Err(Problem::new(
            Reason::TestNzb,
            "the test NZB has no articles",
        ));
    }
    // Connections already open when the test starts cost it no setup bytes; only the
    // cohort the prewarm adds is charged, conservatively at the per-attempt maximum.
    let before = pool.diagnostic_connection_ids().len();
    let hard = tokio::time::Instant::now() + hard_limit;
    edit(job, |run| {
        run.stage = Some(Phase::Opening);
        run.configured_connections = Some(configured);
        run.reserved_connections = Some(reserved);
    });
    let mut setup = ledger
        .admit_now(Command::Setup(wanted.saturating_add(1)))
        .map_err(|reason| budget_problem(reason, ledger))?;
    let mut limit_kind = LimitKind::None;
    let mut opened = 0;
    let mut tested = 0;
    let outcome = async {
        let report = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(stop_reason(shutdown, cancel, Some(playback))),
            () = playback.cancelled() => return Err(stop_reason(shutdown, cancel, Some(playback))),
            () = tokio::time::sleep_until(hard) => return Err(stop_reason(shutdown, cancel, Some(playback))),
            report = pool.prewarm_report(wanted) => report,
        };
        opened = report.opened;
        let evidence = limit_evidence(&report, wanted);
        limit_kind = evidence.kind;
        edit(job, |run| {
            run.connections = opened;
            run.peak_open_connections = Some(opened);
            run.received_bytes = ledger.spend().received;
            run.limit_evidence = Some(evidence);
        });
        if report.fatal_error.as_ref().is_some_and(|error| {
            error.kind == PoolConnectErrorKind::AuthRejected
        }) || opened == 0
        {
            return Err(Problem::new(
                Reason::Connect,
                super::capacity_reason(&report, report.last_error.as_ref()),
            ));
        }
        // Only connections the prewarm added cost this test setup bytes; charge the
        // conservative per-attempt maximum, so the budget never appears larger than spent.
        let newly = opened.saturating_sub(before);
        setup.shrink(Command::Setup(newly.saturating_add(1)));
        let setup_bytes = Command::Setup(newly.saturating_add(1)).reservation();
        let finished = setup.finish(Outcome::Complete {
            bytes: setup_bytes,
        });
        if finished.is_err() {
            return Err(Problem::new(
                Reason::InvalidReply,
                "the provider sent more setup data than reserved",
            ));
        }
        // The pool may have more connections open than the test may use. Its requests stay
        // on this cohort, so the rest, and the slots not opened, remain for playback.
        let mut ids = pool.diagnostic_connection_ids();
        ids.truncate(wanted);
        let cohort: Arc<[u32]> = ids.into();
        tested = cohort.len();
        if tested == 0 {
            return Err(Problem::new(
                Reason::ConnectionLost,
                "every test connection closed before the test started",
            ));
        }
        edit(job, |run| run.tested_connections = Some(tested));
        let depth = if tested == 1 { 1 } else { saved_depth };
        check_pipeline_budget(tested, depth, ledger, min_body)?;
        preflight(pool, &cohort, ledger, cursor, shutdown, cancel, playback, hard).await?;
        let mut progress = |phase, sample| {
            edit(job, |run| {
                run.stage = Some(phase);
                run.sample = Some(sample);
                run.received_bytes = ledger.spend().received;
            });
        };
        measure_window(
            pool,
            &cohort,
            depth,
            ledger,
            cursor,
            shutdown,
            cancel,
            playback,
            warmup,
            measured,
            hard,
            &mut progress,
        )
        .await
    }
    .await;
    // The lent pool stays open: cleanup means every diagnostic reply reconciled, bounded
    // by the hard deadline. Playback may keep the shared pool busy, so the ledger, not
    // the pool, is the cleanup signal. Once playback cancelled, the pool cuts preempted
    // replies within its handover bound, and this drain tightens to that bound.
    let drain_hard = if playback.is_cancelled() {
        hard.min(tokio::time::Instant::now() + infinidysk_nntp::HANDOVER_DRAIN + DRAIN_MARGIN)
    } else {
        hard
    };
    let drained = tokio::time::timeout_at(drain_hard, async {
        while ledger.spend().open != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let clean = drained.is_ok();
    let spend = ledger.spend();
    edit(job, |run| {
        run.received_bytes = spend.received;
        if let Some(sample) = &mut run.sample {
            finish_sample(
                sample,
                outcome.as_ref().ok().and_then(|m| m.report.as_ref()),
                cursor.exposure().repeats,
            );
        }
    });
    if cancel.is_cancelled() || playback.is_cancelled() {
        return Err(stop_reason(shutdown, cancel, Some(playback)));
    }
    if !clean {
        edit(job, |run| run.warnings.push(Warning::CleanupUnverified));
        return Err(Problem::new(
            Reason::ConnectionLost,
            "test connection cleanup could not be verified",
        ));
    }
    let measurement = outcome?;
    if let Some(problem) = measurement.halt {
        return Err(problem);
    }
    if spend.received > spend.budget
        || spend.open != 0
        || spend.reconciled.abandoned != 0
        || spend.reconciled.overruns != 0
    {
        return Err(Problem::new(
            Reason::Incomplete,
            "not every reserved reply was reconciled before cleanup ended",
        ));
    }
    let report = measurement
        .report
        .ok_or_else(|| Problem::new(Reason::Incomplete, "the warm-up did not end"))?;
    let mb_per_s = report.speed().map_err(|rejection| {
        use super::window::Rejection;
        match rejection {
            Rejection::Incomplete => {
                Problem::new(Reason::Incomplete, "the measured window ended early")
            }
            Rejection::NoWireProgress => Problem::new(
                Reason::NoProgress,
                "no bytes arrived in the measured window",
            ),
            Rejection::IdleWorkers(n) => Problem::new(
                Reason::IdleConnections,
                format!("{n} tested connections completed no article in the measured window"),
            ),
            Rejection::Inconsistent(why) => Problem::new(Reason::Internal, why),
        }
    })?;
    let mut warnings = Vec::new();
    if report.sustained < tested || tested < wanted {
        warnings.push(Warning::ReducedCapacity);
    }
    if saved_depth != measurement.depth {
        warnings.push(Warning::SingleConnection);
    }
    if report.unstable() {
        warnings.push(Warning::Stalls);
    }
    let repeats = cursor.exposure().repeats;
    if repeats > 0 {
        warnings.push(Warning::RepeatedArticles);
    }
    edit(job, |run| {
        run.sustained_connections = Some(report.sustained);
        run.warnings.clone_from(&warnings);
    });
    let store = !warnings.contains(&Warning::SingleConnection);
    Ok(Verified {
        speed: Speed {
            mb_per_s,
            at: unix_ms(std::time::SystemTime::now()),
            route: Some(route),
            depth: Some(measurement.depth),
            configured_connections: Some(configured),
            peak_open_connections: Some(opened),
            reserved_connections: Some(reserved),
            tested_connections: Some(tested),
            sustained_connections: Some(report.sustained),
            limit_evidence: Some(limit_kind),
            limit_mb_per_s,
            repeats: Some(repeats),
            ignore_download_limit: Some(ignore_download_limit),
            corpus_seed: Some(seed.to_string()),
        },
        store,
    })
}

fn edit(job: &Mutex<Job>, f: impl FnOnce(&mut super::Run)) {
    f(&mut lock(job).providers[0]);
}

fn limit_evidence(report: &infinidysk_nntp::PrewarmReport, wanted: usize) -> LimitEvidence {
    let error = report.fatal_error.as_ref().or(report.last_error.as_ref());
    let kind = if error.is_some_and(|error| error.kind == PoolConnectErrorKind::ConnectionLimit) {
        LimitKind::Explicit
    } else if report.opened < wanted
        && error.is_some_and(|error| {
            matches!(
                error.kind,
                PoolConnectErrorKind::Timeout | PoolConnectErrorKind::Endpoint
            )
        })
    {
        LimitKind::Suspected
    } else {
        LimitKind::None
    };
    LimitEvidence {
        kind,
        stage: None,
        reason: error.map(|error| error.message.clone()),
    }
}

fn budget_problem(reason: Refused, ledger: &Ledger) -> Problem {
    let reason_kind = if reason == Refused::Quota {
        Reason::Quota
    } else {
        Reason::Budget
    };
    let spend = ledger.spend();
    Problem::new(
        reason_kind,
        format!(
            "{} reserved in flight and {} received of the {} budget: {reason}",
            fmt_bytes(spend.owed),
            fmt_bytes(spend.received),
            fmt_bytes(spend.budget),
        ),
    )
}

fn check_pipeline_budget(
    tested: usize,
    depth: usize,
    ledger: &Ledger,
    min_body: u64,
) -> Result<(), Problem> {
    let in_flight = tested.saturating_mul(depth);
    let needed = (in_flight as u64)
        .saturating_add(tested as u64)
        .saturating_mul(min_body);
    let (room, tight) = ledger.room();
    if room >= needed {
        return Ok(());
    }
    let spend = ledger.spend();
    let kind = if tight == Refused::Quota {
        Reason::Quota
    } else {
        Reason::Budget
    };
    Err(Problem::new(
        kind,
        format!(
            "{} at depth {} need {} for a full pipeline and one more article each, but only {} remains after {} received and {} reserved in flight and cleanup; budget {}",
            connections_label(tested),
            depth,
            fmt_bytes(needed),
            fmt_bytes(room),
            fmt_bytes(spend.received),
            fmt_bytes(spend.owed),
            fmt_bytes(spend.budget),
        ),
    ))
}

fn connections_label(count: usize) -> String {
    if count == 1 {
        "1 connection".to_owned()
    } else {
        format!("{count} connections")
    }
}

#[allow(clippy::cast_precision_loss)] // Byte labels do not need integer-exact f64 values.
fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1_000.0;
    let mut unit = 0;
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1_000.0;
        unit += 1;
    }
    if value >= 99.95 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[allow(clippy::too_many_arguments)] // Three of them are the ways a test can stop.
async fn preflight(
    pool: &Pool,
    cohort: &Arc<[u32]>,
    ledger: &Arc<Ledger>,
    cursor: &Cursor,
    shutdown: &CancellationToken,
    cancel: &CancellationToken,
    playback: &CancellationToken,
    hard: tokio::time::Instant,
) -> Result<(), Problem> {
    for _ in 0..3 {
        let Some(article) = cursor.next_stat() else {
            break;
        };
        let ticket = ledger
            .admit_now(Command::Stat(article))
            .map_err(|reason| budget_problem(reason, ledger))?;
        let request = pool
            .stat_diagnostic(&article.id, playback.clone(), Some(cohort))
            .map_err(|error| Problem::new(Reason::Internal, error.to_string()))?;
        let reply = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(stop_reason(shutdown, cancel, Some(playback))),
            () = playback.cancelled() => return Err(stop_reason(shutdown, cancel, Some(playback))),
            () = tokio::time::sleep_until(hard) => return Err(stop_reason(shutdown, cancel, Some(playback))),
            reply = request => reply,
        };
        settle_reply(ticket, &reply)?;
        match reply.result {
            Ok(None) if reply.sent => {}
            Err(NntpError::NotFound) => {
                return Err(Problem::new(
                    Reason::ArticleMissing,
                    "the provider does not have a test article",
                ));
            }
            _ if !reply.sent && playback.is_cancelled() => {
                return Err(stop_reason(shutdown, cancel, Some(playback)));
            }
            Err(NntpError::QuotaExhausted) => {
                return Err(Problem::new(
                    Reason::Quota,
                    "the provider's quota is used up",
                ));
            }
            _ => {
                return Err(Problem::new(
                    Reason::ConnectionLost,
                    "the provider could not check the test article",
                ));
            }
        }
    }
    Ok(())
}

fn settle_reply(mut ticket: Ticket, reply: &DiagnosticReply) -> Result<(), Problem> {
    let outcome = match (&reply.result, reply.sent) {
        (_, false) => Outcome::Unsent,
        (Ok(_), true) => Outcome::Complete {
            bytes: reply.wire_bytes,
        },
        (Err(NntpError::NotFound), true) => Outcome::Missing,
        (Err(_), true) => Outcome::Closed,
    };
    let arrived = if reply.sent {
        ticket.arrived(reply.wire_bytes)
    } else {
        Ok(())
    };
    let finished = ticket.finish(outcome);
    if arrived.is_err() || finished.is_err() {
        return Err(Problem::new(
            Reason::InvalidReply,
            "a reply was larger than its declared size",
        ));
    }
    Ok(())
}

struct Active {
    ticket: Ticket,
    meter: Arc<ReplyMeter>,
    repeat: bool,
}

struct Flight<'a> {
    pool: &'a Pool,
    ledger: &'a Arc<Ledger>,
    cursor: &'a Cursor,
    preempt: &'a CancellationToken,
    pending: FuturesUnordered<Pending<'a>>,
    active: HashMap<u64, Active>,
    workers: HashMap<u32, usize>,
    /// The tested connections, in worker order; every request runs on one of them.
    cohort: Arc<[u32]>,
    next: u64,
    limit: usize,
    warmup: Duration,
    measured: Duration,
    measuring: bool,
    held: Option<Draw<'a>>,
    articles: usize,
}

impl<'a> Flight<'a> {
    #[allow(clippy::too_many_arguments)] // One caller, which holds each of them separately.
    fn new(
        pool: &'a Pool,
        cohort: &Arc<[u32]>,
        depth: usize,
        ledger: &'a Arc<Ledger>,
        cursor: &'a Cursor,
        preempt: &'a CancellationToken,
        warmup: Duration,
        measured: Duration,
    ) -> Self {
        let workers = cohort
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        Self {
            pool,
            ledger,
            cursor,
            preempt,
            pending: FuturesUnordered::new(),
            active: HashMap::new(),
            workers,
            cohort: Arc::clone(cohort),
            next: 1,
            limit: cohort.len().saturating_mul(depth),
            warmup,
            measured,
            measuring: false,
            held: None,
            articles: 0,
        }
    }

    fn reconcile(&mut self) -> Result<(), Problem> {
        let mut overrun = false;
        for active in self.active.values_mut() {
            if active.ticket.arrived(active.meter.wire_bytes()).is_err() {
                overrun = true;
            }
        }
        if overrun {
            Err(Problem::new(
                Reason::InvalidReply,
                "a reply was larger than its declared size",
            ))
        } else {
            Ok(())
        }
    }

    fn fill(&mut self) -> Result<(), Problem> {
        while self.active.len() < self.limit {
            let draw = self.held.take().unwrap_or_else(|| self.cursor.next_body());
            let command = Command::Body(draw.article);
            let ticket = match self.ledger.admit(command) {
                Ok(ticket) => Ok(ticket),
                Err(Refused::Pending) => {
                    self.reconcile()?;
                    if self.measuring || self.active.is_empty() {
                        self.ledger.admit_now(command)
                    } else {
                        self.ledger.admit(command)
                    }
                }
                Err(other) => Err(other),
            };
            let ticket = match ticket {
                Ok(ticket) => ticket,
                Err(Refused::Pending) => {
                    self.held = Some(draw);
                    return Ok(());
                }
                Err(reason) => {
                    self.held = Some(draw);
                    return Err(budget_problem(reason, self.ledger));
                }
            };
            let request = match self.pool.body_diagnostic(
                &draw.article.id,
                self.preempt.clone(),
                Some(&self.cohort),
            ) {
                Ok(request) => request,
                Err(error) => {
                    let _ = ticket.finish(Outcome::Unsent);
                    return Err(Problem::new(Reason::Internal, error.to_string()));
                }
            };
            let meter = request.meter();
            let sequence = self.next;
            self.next += 1;
            self.pending
                .push(Box::pin(async move { (sequence, request.await) }));
            self.active.insert(
                sequence,
                Active {
                    ticket,
                    meter,
                    repeat: draw.repeat,
                },
            );
        }
        Ok(())
    }

    fn drain_ready(&mut self, window: Option<&mut Window>) -> Result<(), Problem> {
        let mut window = window;
        loop {
            match self.pending.next().now_or_never() {
                Some(Some((sequence, reply))) => {
                    self.complete(sequence, reply, window.as_deref_mut())?;
                }
                Some(None) | None => return Ok(()),
            }
        }
    }

    fn complete(
        &mut self,
        sequence: u64,
        reply: DiagnosticReply,
        window: Option<&mut Window>,
    ) -> Result<(), Problem> {
        let Some(active) = self.active.remove(&sequence) else {
            return Err(Problem::new(
                Reason::Internal,
                "an article reply has no matching request",
            ));
        };
        if active.repeat && reply.sent {
            self.cursor.sent_repeat();
        }
        settle_reply(active.ticket, &reply)?;
        match reply.result {
            Ok(Some(body)) => {
                self.articles += 1;
                if let (Some(window), Some(status_wait), Some(body_time)) =
                    (window, reply.status_wait, reply.body_time)
                {
                    let worker = self
                        .workers
                        .get(&reply.connection)
                        .copied()
                        .ok_or_else(|| {
                            Problem::new(Reason::Internal, "a reply names an unknown connection")
                        })?;
                    window.complete(WindowReply {
                        worker,
                        at: reply.at,
                        decoded_bytes: body.data.len() as u64,
                        status_wait,
                        body: body_time,
                    });
                }
                Ok(())
            }
            Ok(None) => Err(Problem::new(
                Reason::Internal,
                "a BODY request returned a STAT reply",
            )),
            // Playback took the pool back; the runner stops for that reason itself.
            Err(_) if !reply.sent && self.preempt.is_cancelled() => Ok(()),
            Err(NntpError::NotFound) => Err(Problem::new(
                Reason::ArticleMissing,
                "the provider does not have a test article",
            )),
            Err(NntpError::QuotaExhausted) => Err(Problem::new(
                Reason::Quota,
                "the provider's quota is used up",
            )),
            Err(NntpError::Closed | NntpError::Io(_) | NntpError::Timeout) => Err(Problem::new(
                Reason::ConnectionLost,
                "a test connection closed before its reply ended",
            )),
            Err(_) => Err(Problem::new(
                Reason::InvalidReply,
                "the provider sent an invalid article reply",
            )),
        }
    }
}

struct Measurement {
    halt: Option<Problem>,
    report: Option<super::window::Report>,
    depth: usize,
}

#[allow(clippy::too_many_arguments)]
async fn measure_window(
    pool: &Pool,
    cohort: &Arc<[u32]>,
    depth: usize,
    ledger: &Arc<Ledger>,
    cursor: &Cursor,
    shutdown: &CancellationToken,
    cancel: &CancellationToken,
    playback: &CancellationToken,
    warmup: Duration,
    measured: Duration,
    hard: tokio::time::Instant,
    progress: &mut (dyn FnMut(Phase, Sample) + Send),
) -> Result<Measurement, Problem> {
    let mut flight = Flight::new(
        pool, cohort, depth, ledger, cursor, playback, warmup, measured,
    );
    let first = Instant::now();
    let base = ledger.spend().received;
    let warm = tokio::time::Instant::from_std(first + warmup);
    let tick_every = measured.min(SECOND).max(Duration::from_millis(1));
    let mut ticks = tokio::time::interval(tick_every);
    let mut window: Option<(Window, Instant, u64)> = None;
    let mut end = None;
    let mut halt = None;
    let mut shown = first;
    progress(
        Phase::WarmingUp,
        sample(&flight, depth, first, base, first, base, None),
    );
    if let Err(problem) = flight.fill() {
        halt = Some(problem);
    }
    while halt.is_none() {
        let phase = if window.is_some() {
            Phase::Measuring
        } else {
            Phase::WarmingUp
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                halt = Some(stop_reason(shutdown, cancel, Some(playback)));
            }
            () = playback.cancelled() => {
                halt = Some(stop_reason(shutdown, cancel, Some(playback)));
            }
            () = tokio::time::sleep_until(hard) => {
                halt = Some(stop_reason(shutdown, cancel, Some(playback)));
            }
            () = tokio::time::sleep_until(warm), if window.is_none() => {
                if let Err(problem) = flight.drain_ready(window.as_mut().map(|(w, _, _)| w)) {
                    halt = Some(problem);
                    continue;
                }
                flight.measuring = true;
                if let Err(problem) = flight.fill() {
                    halt = Some(problem);
                    continue;
                }
                if let Err(problem) = flight.reconcile() {
                    halt = Some(problem);
                    continue;
                }
                let now = Instant::now();
                let wire = ledger.spend().received;
                pool.watch_diagnostic_silence(STALL);
                window = Some((Window::start_with(now, wire, cohort.len(), measured), now, wire));
                ticks = tokio::time::interval_at(
                    tokio::time::Instant::from_std(now) + tick_every,
                    tick_every,
                );
                ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                progress(Phase::Measuring, sample(&flight, depth, first, base, now, wire, Some((now, wire))));
            }
            _ = ticks.tick(), if window.is_some() => {
                let Some((w, at, wire)) = &mut window else { continue };
                if let Err(problem) = flight.reconcile() {
                    halt = Some(problem);
                    continue;
                }
                let (now, used) = (Instant::now(), ledger.spend().received);
                if w.tick(now, used) == Tick::Done {
                    end = Some((now, used));
                    break;
                }
                let start = (*at, *wire);
                if let Err(problem) = flight.drain_ready(window.as_mut().map(|(w, _, _)| w))
                    .and_then(|()| flight.fill())
                {
                    halt = Some(problem);
                }
                progress(phase, sample(&flight, depth, first, base, now, used, Some(start)));
                shown = Instant::now();
            }
            Some((sequence, reply)) = flight.pending.next() => {
                let result = flight.complete(sequence, reply, window.as_mut().map(|(w, _, _)| w))
                    .and_then(|()| flight.drain_ready(window.as_mut().map(|(w, _, _)| w)))
                    .and_then(|()| flight.fill())
                    .and_then(|()| flight.reconcile());
                if let Err(problem) = result {
                    halt = Some(problem);
                }
                if shown.elapsed() >= PROGRESS_EVERY {
                    let now = Instant::now();
                    let used = ledger.spend().received;
                    let start = window.as_ref().map(|(_, at, wire)| (*at, *wire));
                    progress(phase, sample(&flight, depth, first, base, now, used, start));
                    shown = now;
                }
            }
        }
    }
    if let Some((w, _, _)) = &mut window {
        let measured = pool.diagnostic_silence();
        let silence = flight
            .cohort
            .iter()
            .map(|id| {
                measured
                    .iter()
                    .find(|(other, _)| other == id)
                    .map_or_default(|(_, silence)| *silence)
            })
            .collect();
        w.hear(silence);
    }
    let start = window.as_ref().map(|(_, at, wire)| (*at, *wire));
    if end.is_none() {
        let _ = flight.reconcile();
    }
    let (now, used) = end.unwrap_or_else(|| (Instant::now(), ledger.spend().received));
    let mut frozen = sample(&flight, depth, first, base, now, used, start);
    if end.is_none() {
        frozen.mb_per_s = None;
        if let Some((w, _, _)) = &mut window {
            w.tick(now, used);
        }
    }
    progress(Phase::CleaningUp, frozen);
    // Preempted diagnostics are cut by the pool within its handover bound; this drain
    // is the backstop, so it tightens to that bound once playback cancelled.
    let drain_hard = if playback.is_cancelled() {
        hard.min(tokio::time::Instant::now() + infinidysk_nntp::HANDOVER_DRAIN + DRAIN_MARGIN)
    } else {
        hard
    };
    while !flight.active.is_empty() {
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(drain_hard) => {
                halt.get_or_insert_with(|| stop_reason(shutdown, cancel, Some(playback)));
                break;
            }
            Some((sequence, reply)) = flight.pending.next() => {
                if let Err(problem) = flight.complete(sequence, reply, window.as_mut().map(|(w, _, _)| w)) {
                    halt.get_or_insert(problem);
                }
            }
        }
    }
    let report = window.map(|(w, _, _)| {
        let mut report = w.finish();
        if end.is_none() {
            report
                .rejection
                .get_or_insert(super::window::Rejection::Incomplete);
            report.buckets.pop();
        }
        report
    });
    Ok(Measurement {
        halt,
        report,
        depth,
    })
}

fn sample(
    flight: &Flight<'_>,
    depth: usize,
    first: Instant,
    base: u64,
    now: Instant,
    used: u64,
    window: Option<(Instant, u64)>,
) -> Sample {
    Sample {
        depth,
        warmup_ms: millis(flight.warmup),
        window_ms: millis(flight.measured),
        elapsed_ms: millis(now.saturating_duration_since(first)),
        warming: window.is_none(),
        bytes: used.saturating_sub(base),
        window_bytes: window.map_or(0, |(_, wire)| used.saturating_sub(wire)),
        mb_per_s: window
            .map(|(at, wire)| rate(used.saturating_sub(wire), now.saturating_duration_since(at))),
        articles: flight.articles,
        ..Sample::default()
    }
}

fn finish_sample(sample: &mut Sample, report: Option<&super::window::Report>, repeats: u64) {
    sample.repeats = repeats;
    let Some(report) = report else {
        return;
    };
    sample.window_bytes = report.wire_bytes;
    sample.window_articles = report.completions;
    sample.decoded_bytes = report.decoded_bytes;
    sample.longest_silence_ms =
        (report.elapsed >= SECOND || report.wire_bytes > 0 || report.completions > 0)
            .then(|| {
                report
                    .workers
                    .iter()
                    .map(|worker| millis(worker.longest_silence))
                    .max()
            })
            .flatten();
    sample.mb_per_s = report.speed().ok();
    sample.seconds_mb_per_s = report
        .buckets
        .iter()
        .map(|bucket| rate(bucket.wire_bytes, bucket.elapsed))
        .collect();
    sample.stalls = report.stalls() as usize;
    let ms = |p: super::window::Percentiles| super::Percentiles {
        p50: p.p50.as_secs_f64() * 1000.0,
        p90: p.p90.as_secs_f64() * 1000.0,
        p99: p.p99.as_secs_f64() * 1000.0,
    };
    sample.status_wait = report.status_wait.map(ms);
    sample.body = report.body.map(ms);
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[allow(clippy::cast_precision_loss)] // Rates do not need integer-exact f64 values.
fn rate(bytes: u64, elapsed: Duration) -> f64 {
    let secs = elapsed.as_secs_f64();
    if secs > 0.0 {
        bytes as f64 / MB / secs
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests;
