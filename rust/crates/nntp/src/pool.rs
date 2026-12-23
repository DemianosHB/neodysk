use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use infinidysk_core::trace::{Outcome, Probe, Reason, Step, duration_ns};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::account::Account;
use crate::article::{Body, Expect};
use crate::breaker::{Attempt, Outcome as BreakerOutcome};
use crate::client::BodySink;
use crate::connection::{ConnectionStats, Link, Phase, Silence, Timing, validate_message_id};
use crate::connections::{ConnectionSlot, Connections};
use crate::downloads::{Downloads, Lane, Permit};
use crate::io_runtime::{IoRuntime, Shard, ShardContext, ShardLease};
use crate::sim::Instant;
use crate::stall::{PROMPT_REPLY, SLOW_STALL, StallAttempt, StallOutcome};
use crate::stats::{PauseKind, Paused, Stats, Workload, outcome};
use crate::{Connection, Endpoint, Error, Progress, RunBudget, Usage};

/// Retries after this request's own read failed at the connection level (stale idle
/// socket, stall) before giving up.
const MAX_RETRIES: usize = 2;
/// Re-dispatches of requests lost unanswered when their connection died under another
/// request; bounds a provider that drops every connection.
const MAX_UNANSWERED: usize = 16;
/// After a connect fails with no other connection live or connecting, requests fail
/// fast for this long instead of each waiting out its own connect.
const CONNECT_BACKOFF: Duration = Duration::from_secs(1);
/// A connect that never reached the provider while others are open holds back new
/// connects for [`CONNECT_BACKOFF`], doubling up to this while they keep failing.
const MAX_CONNECT_BACKOFF: Duration = Duration::from_secs(30);
/// A refused connect shrinks the limit to the connections we have; it then regrows by
/// one per step.
const THROTTLE_STEP: Duration = Duration::from_secs(5);
/// First pause after the provider refuses a login; it doubles up to
/// [`MAX_LOGIN_PAUSE`] while logins keep failing.
const LOGIN_PAUSE: Duration = Duration::from_secs(60);
const MAX_LOGIN_PAUSE: Duration = Duration::from_secs(600);
/// First pause after the provider has no free connection while none of ours is open.
const LIMIT_PAUSE: Duration = Duration::from_secs(5);
const MAX_LIMIT_PAUSE: Duration = Duration::from_secs(60);
/// Playback gives up waiting for a download slot and connection after this long.
const STREAM_WAIT: Duration = Duration::from_secs(30);
/// A preempted diagnostic reply drains at most this long before its socket is cut, so
/// playback gets the connection back. One deadline per worker, shared by its replies.
pub const HANDOVER_DRAIN: Duration = Duration::from_secs(5);
/// Playback waits at most this long (or half the endpoint timeout) for a new connection
/// while another is live, then pipelines on that one.
const STREAM_CONNECT_WAIT: Duration = Duration::from_secs(3);
/// From this effective limit up, background work leaves one connection slot for playback.
const STREAM_HEADROOM_MIN_CONNECTIONS: usize = 4;
/// A body read's no-progress watchdog budget: k× the provider's p95 latency for the
/// workload, clamped to this range.
const PROGRESS_FACTOR: u32 = 4;
const MIN_PROGRESS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PROGRESS_TIMEOUT: Duration = Duration::from_secs(15);
const NO_SAMPLES_PROGRESS_TIMEOUT: Duration = Duration::from_secs(10);

/// The watchdog budget for a request on a provider with `stats`: scaled by the p95 of
/// the provider's own latency samples for `workload`, so a slow provider keeps a slower
/// body than a fast one may.
fn watchdog_budget(stats: Option<&Stats>, workload: Workload) -> Duration {
    match stats.and_then(|stats| stats.latency_p95(workload)) {
        None => NO_SAMPLES_PROGRESS_TIMEOUT,
        Some(p95) => p95
            .saturating_mul(PROGRESS_FACTOR)
            .clamp(MIN_PROGRESS_TIMEOUT, MAX_PROGRESS_TIMEOUT),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PoolConfig {
    /// Provider connection limit; never exceeded.
    pub max_connections: usize,
    /// BODY requests in flight per connection.
    pub pipeline_depth: usize,
    /// Connections with nothing to do for this long are closed with QUIT, down to
    /// `min_connections`; those stay open and silent until the provider drops them.
    pub idle_timeout: Duration,
    /// Warm floor: idle connections are not closed below this many while the quota
    /// lasts. [`Client::warm`](crate::Client::warm) reopens the ones that die.
    pub min_connections: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolConnectErrorKind {
    ConnectionLimit,
    AuthRejected,
    Unsupported,
    /// The connection broke before login: reset, closed or a failed TLS handshake. It says
    /// something about this port and security setting, not about the account.
    Endpoint,
    Timeout,
    Other,
}

#[derive(Clone, Debug)]
pub struct PoolConnectError {
    pub kind: PoolConnectErrorKind,
    pub message: String,
}

impl PoolConnectError {
    fn new(error: &Error) -> Self {
        let kind = match error {
            Error::ConnectionLimit { .. } => PoolConnectErrorKind::ConnectionLimit,
            Error::AuthRejected { .. } => PoolConnectErrorKind::AuthRejected,
            Error::Timeout => PoolConnectErrorKind::Timeout,
            Error::Io(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                PoolConnectErrorKind::Unsupported
            }
            Error::Status { reply, .. } if unsupported_reply(reply) => {
                PoolConnectErrorKind::Unsupported
            }
            Error::Io(error) if broken_endpoint(error) => PoolConnectErrorKind::Endpoint,
            Error::Closed | Error::Protocol | Error::Tls(_) => PoolConnectErrorKind::Endpoint,
            _ => PoolConnectErrorKind::Other,
        };
        Self {
            kind,
            message: error.connect_problem(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PrewarmReport {
    pub requested: usize,
    pub opened: usize,
    pub last_error: Option<PoolConnectError>,
    /// An explicit login or connection-limit refusal during this prewarm, even when a
    /// later, concurrent dial failed for another reason.
    pub fatal_error: Option<PoolConnectError>,
}

/// A connect-time I/O error that ends the connection or its TLS handshake: the endpoint
/// does not speak what the setting says (a TLS reset on a plain port, say).
fn broken_endpoint(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    matches!(
        error.kind(),
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof
    ) || error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<rustls::Error>().is_some())
}

fn unsupported_reply(reply: &str) -> bool {
    let reply = reply.to_ascii_lowercase();
    [
        "not supported",
        "unsupported",
        "does not support",
        "not available on this port",
    ]
    .iter()
    .any(|phrase| reply.contains(phrase))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuitReport {
    pub succeeded: usize,
    pub failed: usize,
    /// The socket closed without a QUIT exchange, for example after an abort.
    pub skipped: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct ShutdownReport {
    pub clean: bool,
    pub aborted: bool,
    pub closing: usize,
    pub closed: usize,
    pub remaining: usize,
    pub quit: QuitReport,
}

/// How long a request waits for a connection that another pool of its account gives up.
const YIELD_WAIT: Duration = Duration::from_secs(2);

/// Sockets of retired pools of one provider that are still open, shared by every
/// generation of that provider. The current pool counts them against its connection
/// limit, so saving settings never has the provider see more sockets than it allows.
#[derive(Default)]
pub(crate) struct Retired {
    open: AtomicUsize,
    /// The current pool's `changed`, woken when a retired socket has closed.
    wake: Mutex<Option<Arc<Notify>>>,
}

impl Retired {
    pub(crate) fn open(&self) -> usize {
        self.open.load(Ordering::Acquire)
    }

    fn closed(&self) {
        self.open.fetch_sub(1, Ordering::AcqRel);
        if let Some(wake) = &*self.wake.lock().unwrap_or_else(PoisonError::into_inner) {
            wake.notify_waiters();
        }
    }
}

/// Connections to one provider. Each connection is owned by its own task, which
/// pipelines requests and reads every reply to completion, so a caller that stops
/// waiting never desynchronises the connection.
pub struct Pool {
    endpoint: Endpoint,
    config: PoolConfig,
    downloads: Arc<Downloads>,
    /// Global connection cap shared with the other providers' pools; uncapped when
    /// the pool stands alone.
    connections: Arc<Connections>,
    /// The provider account's limit, shared with the other pools that log in to it;
    /// unlimited when the pool stands alone.
    account: Arc<Account>,
    /// Requests holding a ticket.
    busy: Arc<AtomicUsize>,
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    shutdown: CancellationToken,
    /// Counts every failed connect, background ones included.
    stats: Arc<Stats>,
    /// Open sockets of the pools this one replaced; see [`Pool::retire`].
    retired: Arc<Retired>,
    stream_wait: Duration,
    /// `weight-large` experiment: articles of [`LARGE_ARTICLE`] or more weigh a full depth.
    weight_large: bool,
    /// Dedicated single-thread / adaptively core-sharded NNTP I/O runtime when enabled.
    io_runtime: Option<Arc<IoRuntime>>,
}

/// Articles this large are never pipelined under `weight-large`.
const LARGE_ARTICLE: u32 = 2_097_152;

#[derive(Default)]
pub(crate) struct State {
    workers: Vec<Worker>,
    /// Reserved from before the handshake until the socket closes, including QUIT.
    slots: usize,
    connecting: usize,
    closing: bool,
    /// The pool was replaced: its sockets count in [`Retired`] until each one closes.
    retiring: bool,
    /// `(limit, since)` after the provider turned a connect away while others were up.
    throttle: Option<(usize, Instant)>,
    /// Set when a connect could not reach the provider while others were up.
    backoff: Option<Backoff>,
    /// Last connect failure on a pool with nothing else live.
    failed_at: Option<Instant>,
    /// Why that connect failed; cleared once one succeeds.
    connect_error: Option<Arc<str>>,
    connected: bool,
    /// New connects wait: the provider refused the login, or had no free connection,
    /// while none of ours was open. Cleared when a connect succeeds.
    pause: Option<Pause>,
    /// Numbers probes, so only the probe that holds a pause's flag can release it.
    probes: u64,
    /// [`Pool::retry`] logins in flight; another retry waits for them.
    retrying: usize,
    last_connect_failure: Option<PoolConnectError>,
    last_fatal_connect_failure: Option<(u64, PoolConnectError)>,
    connect_failure_serial: u64,
    /// Detached dials started by a request, so shutdown can abort them too.
    detached_dials: Vec<tokio::task::AbortHandle>,
    quit_succeeded: usize,
    quit_failed: usize,
    quit_skipped: usize,
    /// Open connections that ended without this pool closing them.
    lost: usize,
    /// How long a lost connection keeps its slot; see [`Pool::with_redial_hold`].
    redial_hold: Option<Duration>,
    /// When the slot of each lost connection may be dialed again.
    cooling: Vec<Instant>,
    /// When to stop waiting for the connection another pool of the account gives up.
    yielding: Option<tokio::time::Instant>,
}

impl State {
    /// Lets go of one connection nothing runs on; it says QUIT and closes.
    pub(crate) fn release_idle(&mut self) -> bool {
        let idle = self
            .workers
            .iter()
            .position(|w| !w.tx.is_closed() && w.load.load(Ordering::Relaxed) == 0);
        idle.map(|index| self.workers.remove(index)).is_some()
    }

    /// Lets go of the least busy connection, unless it is the only one. It answers what it
    /// was asked for, then says QUIT and closes.
    pub(crate) fn release_busy(&mut self) -> bool {
        let open = self.workers.iter().filter(|w| !w.tx.is_closed()).count();
        let least = (0..self.workers.len())
            .filter(|&index| !self.workers[index].tx.is_closed())
            .min_by_key(|&index| self.workers[index].load.load(Ordering::Relaxed));
        match least {
            Some(index) if open > 1 => {
                self.workers.remove(index);
                true
            }
            _ => false,
        }
    }

    /// Slots still held for lost connections.
    fn cooling(&mut self, now: Instant) -> usize {
        self.cooling.retain(|until| *until > now);
        self.cooling.len()
    }

    fn quit_report(&self) -> QuitReport {
        QuitReport {
            succeeded: self.quit_succeeded,
            failed: self.quit_failed,
            skipped: self.quit_skipped,
        }
    }
}

struct Pause {
    kind: PauseKind,
    set_at: Instant,
    until: Instant,
    delay: Duration,
    reason: Arc<str>,
    /// The one connect allowed after the pause ended, while it runs.
    probing: Option<u64>,
}

impl PauseKind {
    const fn ladder(self) -> (Duration, Duration) {
        match self {
            Self::Login => (LOGIN_PAUSE, MAX_LOGIN_PAUSE),
            Self::Limit => (LIMIT_PAUSE, MAX_LIMIT_PAUSE),
        }
    }
}

#[derive(Clone, Copy)]
struct Backoff {
    until: Instant,
    delay: Duration,
    failures: u32,
    /// Whether any failure in this retry sequence reached the provider (post-accept).
    reached: bool,
}

impl State {
    fn reserve(&mut self, slots: usize) {
        self.slots += slots;
        self.connecting += slots;
    }

    /// Until when new connects wait; never while nothing is open, so an outage still
    /// gets noticed.
    fn held(&self, open: usize) -> Option<Instant> {
        self.backoff
            .map(|backoff| backoff.until)
            .filter(|&until| open > 0 && Instant::now() < until)
    }

    /// Whether a connect may start now: nothing paused, or a pause that ended with its
    /// probe not yet sent.
    fn may_dial(&self, now: Instant) -> bool {
        self.pause.is_none() || self.probe_due(now)
    }

    /// A pause ended and its probe is not yet sent.
    fn probe_due(&self, now: Instant) -> bool {
        self.pause
            .as_ref()
            .is_some_and(|pause| now >= pause.until && pause.probing.is_none())
    }

    /// Takes up to `want` connects, and the probe id when the first is the probe: after
    /// a pause ends, one connect goes alone and decides.
    fn take_dials(&mut self, want: usize, now: Instant) -> (usize, Option<u64>) {
        match &mut self.pause {
            _ if want == 0 => (0, None),
            None => (want, None),
            Some(pause) if now >= pause.until && pause.probing.is_none() => {
                self.probes += 1;
                pause.probing = Some(self.probes);
                (1, Some(self.probes))
            }
            Some(_) => (0, None),
        }
    }

    /// Pauses new connects after a refusal by a connect that `started`. Returns whether
    /// this starts a run of refusals, and the pause left.
    fn pause(
        &mut self,
        kind: PauseKind,
        reason: &str,
        started: Instant,
        now: Instant,
    ) -> (bool, Duration) {
        let (first, max) = kind.ladder();
        let (new_run, delay) = match &self.pause {
            // Started before the pause, so refused in the same burst: no extra step.
            Some(pause) if pause.kind == kind && started < pause.set_at => {
                return (false, pause.until.saturating_duration_since(now));
            }
            Some(pause) if pause.kind == kind => (false, (pause.delay * 2).min(max)),
            _ => (true, first),
        };
        self.pause = Some(Pause {
            kind,
            set_at: now,
            until: now + delay,
            delay,
            reason: reason.into(),
            probing: None,
        });
        (new_run, delay)
    }

    /// Probe `id` ended; if it failed, the pause was already set again. A newer probe
    /// keeps its flag.
    fn end_probe(&mut self, id: u64) {
        if let Some(pause) = &mut self.pause
            && pause.probing == Some(id)
        {
            pause.probing = None;
        }
    }

    fn live(&self) -> usize {
        self.workers.iter().filter(|w| !w.tx.is_closed()).count()
    }

    /// Effective connection limit, regrowing one per [`THROTTLE_STEP`] after a throttle.
    fn limit(&self, max: usize) -> usize {
        self.throttle.map_or(max, |(limit, since)| {
            let steps = since.elapsed().as_secs() / THROTTLE_STEP.as_secs();
            limit
                .saturating_add(usize::try_from(steps).unwrap_or(usize::MAX))
                .min(max)
        })
    }

    /// Holds back new connects after one that `started` failed to reach the provider;
    /// `true` when this starts a new run of failures. `reached` records whether the
    /// failure happened after the provider accepted the socket.
    fn back_off(&mut self, started: Instant, now: Instant, reached: bool) -> bool {
        match &mut self.backoff {
            // Judged by start time: a slow failure is still a retry, not a new run.
            Some(backoff) if started < backoff.until + backoff.delay => {
                backoff.failures += 1;
                backoff.reached |= reached;
                // A burst started before the hold fails within it; only a retry after it lengthens it.
                if started >= backoff.until {
                    backoff.delay = (backoff.delay * 2).min(MAX_CONNECT_BACKOFF);
                    backoff.until = now + backoff.delay;
                }
                false
            }
            _ => {
                self.backoff = Some(Backoff {
                    until: now + CONNECT_BACKOFF,
                    delay: CONNECT_BACKOFF,
                    failures: 1,
                    reached,
                });
                true
            }
        }
    }
}

/// Why [`Pool::fetch`] failed.
pub(crate) enum Failure {
    /// No connection could be opened and none was live: the provider is unreachable.
    Connect(Error),
    /// New connects wait after a refused login or a full connection limit, and none is
    /// open. Requests move on to the next provider; the circuit breaker is not told.
    Paused(Error),
    Request(Error),
}

struct Worker {
    tx: mpsc::Sender<Request>,
    load: Arc<AtomicUsize>,
    task: tokio::task::AbortHandle,
    link: Arc<Link>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Body,
    Stat,
    /// A BODY read for its yEnc header only; see `Connection::read_head_with`.
    Head,
}

/// Live transport evidence of one diagnostic STAT or BODY request.
#[derive(Debug)]
pub struct ReplyMeter {
    consumed: Arc<AtomicU64>,
    sent: AtomicBool,
    connection: AtomicU32,
    status_wait: AtomicU64,
    body_wait: AtomicU64,
    completed: Mutex<Option<Instant>>,
}

impl Default for ReplyMeter {
    fn default() -> Self {
        Self {
            consumed: Arc::default(),
            sent: AtomicBool::new(false),
            connection: AtomicU32::new(0),
            status_wait: AtomicU64::new(u64::MAX),
            body_wait: AtomicU64::new(0),
            completed: Mutex::new(None),
        }
    }
}

impl ReplyMeter {
    /// NNTP bytes of this reply consumed by the reader so far, framing included.
    #[must_use]
    pub fn wire_bytes(&self) -> u64 {
        self.consumed.load(Ordering::Acquire)
    }

    /// Whether the command reached a connection's write buffer.
    #[must_use]
    pub fn sent(&self) -> bool {
        self.sent.load(Ordering::Acquire)
    }

    /// The connection reading the reply, or 0 before one was assigned.
    #[must_use]
    pub fn connection(&self) -> u32 {
        self.connection.load(Ordering::Acquire)
    }

    fn status_wait(&self) -> Option<Duration> {
        match self.status_wait.load(Ordering::Acquire) {
            u64::MAX => None,
            nanos => Some(Duration::from_nanos(nanos)),
        }
    }

    fn body_wait(&self) -> Option<Duration> {
        self.status_wait()
            .map(|_| Duration::from_nanos(self.body_wait.load(Ordering::Acquire)))
    }

    fn mark_complete(&self) {
        *self
            .completed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn completed(&self) -> Option<Instant> {
        *self
            .completed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The completed transport result of a diagnostic request. Errors carry their wire
/// evidence too, so partial and abandoned replies reconcile exactly once.
#[derive(Debug)]
pub struct DiagnosticReply {
    pub result: Result<Option<Body>, Error>,
    /// When the connection worker finished this reply.
    pub at: Instant,
    pub wire_bytes: u64,
    pub sent: bool,
    pub connection: u32,
    pub status_wait: Option<Duration>,
    pub body_time: Option<Duration>,
}

/// A STAT or BODY future with live wire progress. Diagnostic requests do not retry
/// internally: every reservation corresponds to exactly one command and one reply.
pub struct TrackedRequest<'a> {
    meter: Arc<ReplyMeter>,
    future: Pin<Box<dyn Future<Output = Result<Option<Body>, Error>> + Send + 'a>>,
}

impl TrackedRequest<'_> {
    #[must_use]
    pub fn meter(&self) -> Arc<ReplyMeter> {
        Arc::clone(&self.meter)
    }
}

impl Future for TrackedRequest<'_> {
    type Output = DiagnosticReply;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let result = match self.future.as_mut().poll(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(result) => result,
        };
        Poll::Ready(DiagnosticReply {
            result,
            at: self.meter.completed().unwrap_or_else(Instant::now),
            wire_bytes: self.meter.wire_bytes(),
            sent: self.meter.sent(),
            connection: self.meter.connection(),
            status_wait: self.meter.status_wait(),
            body_time: self.meter.body_wait(),
        })
    }
}

/// Which results a request can add to the shared caches.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CachePolicy {
    Normal,
    /// Cache successful bodies, but leave misses retryable.
    SkipMiss,
    /// Remember misses, but keep scan bodies out of the playback cache.
    SkipBody,
}

/// Who a request is for, so its completion lands in the right counters and trace.
#[derive(Clone)]
pub(crate) struct Tag {
    pub(crate) workload: Workload,
    pub(crate) provider: u16,
    pub(crate) stats: Option<Arc<Stats>>,
    /// Breaker attempt for this request, settled from the drain outcome if the caller leaves.
    pub(crate) attempt: Option<Attempt>,
    /// Playback stall attempt for this request, settled on terminal BODY outcomes.
    pub(crate) stall: Option<StallAttempt>,
    pub(crate) probe: Option<Probe>,
    pub(crate) progress: Option<Progress>,
    /// Where the article must be posted; see [`Connection::read_body_with`].
    pub(crate) expect: Option<Expect>,
    /// An article without `=ybegin size=` counts as a corrupt copy.
    pub(crate) needs_size: bool,
    /// Expected `=ypart` offset for a header-only read; see [`Connection::read_head_with`].
    pub(crate) begin: Option<u64>,
    /// Gets bodies whose caller left before they arrived.
    pub(crate) sink: Option<Arc<OnceLock<BodySink>>>,
    /// Waits for a connection with nothing in flight rather than pipeline behind
    /// another request: a hedge queued behind a slow article is as slow as it.
    pub(crate) fresh: bool,
    pub(crate) cache: CachePolicy,
    /// A provider skipped for its quota leaves a miss inconclusive, unless a backbone
    /// sibling answered for it.
    pub(crate) strict_quota: bool,
    /// The provider that stalled the fetch this request duplicates, asked last within its
    /// priority level: a hedge repeats a provider's answer instead of racing it when it
    /// lands on the same one.
    pub(crate) avoid: Option<u16>,
    /// Charged for every transfer of this request, retries included.
    pub(crate) run: Option<Arc<RunBudget>>,
    /// Wire progress for one dedicated diagnostic request; disables internal retries.
    pub(crate) diagnostic: Option<Arc<ReplyMeter>>,
    /// Preempts this diagnostic request: playback cancelled it, so no new command may
    /// go out and an in-flight reply drains only within the handover bound.
    pub(crate) preempt: Option<CancellationToken>,
    /// Runs this diagnostic request on one of these open connections only: it never opens
    /// another one, so a test cannot take the connections it leaves to playback.
    pub(crate) cohort: Option<Arc<[u32]>>,
}

impl Tag {
    pub(crate) const UNTRACKED: Self = Self {
        workload: Workload::Stream,
        provider: 0,
        stats: None,
        attempt: None,
        stall: None,
        probe: None,
        progress: None,
        expect: None,
        needs_size: false,
        begin: None,
        sink: None,
        fresh: false,
        cache: CachePolicy::Normal,
        strict_quota: false,
        avoid: None,
        run: None,
        diagnostic: None,
        preempt: None,
        cohort: None,
    };

    fn step(&self, step: Step) {
        if let Some(probe) = &self.probe {
            probe.step(step);
        }
    }
}

type Reply = Result<Option<Body>, Error>;

/// One attempt on one connection. Records its outcome exactly once: when answered,
/// before the caller sees the reply, or else when dropped. The ticket then releases
/// the permit and connection load.
struct Request {
    command: Command,
    /// Shared with the caller's request, so each attempt is a refcount bump.
    message_id: Arc<str>,
    /// `None` answers a STAT. Taken by [`answer`](Self::answer).
    reply: Option<oneshot::Sender<Reply>>,
    tag: Tag,
    started: Instant,
    recorded: bool,
    _ticket: Ticket,
}

impl Request {
    fn answer(
        mut self,
        result: Reply,
        decode: Duration,
        transfer: Duration,
        reply_wait: Option<Duration>,
        drain_cut: bool,
    ) {
        let reply = self.reply.take();
        let replied = reply_wait.is_some();
        let bytes = match &result {
            Ok(Some(body)) => u32::try_from(body.data.len()).unwrap_or(u32::MAX),
            _ => 0,
        };
        let left = reply.as_ref().is_none_or(oneshot::Sender::is_closed);
        let local_cutoff = left && matches!(result, Err(Error::Timeout)) && drain_cut && !replied;
        let ended = match &result {
            // Local pre-reply cleanup cutoff on an abandoned request: close the socket
            // without counting it as a provider failure.
            _ if local_cutoff => Outcome::Cancelled,
            // The caller stopped waiting, and the drain lost the connection.
            Err(error) if left && !error.is_connection_reusable() => outcome(error),
            // The caller stopped waiting; the reply was drained anyway.
            _ if left => Outcome::Cancelled,
            Ok(_) => Outcome::Retrieved,
            Err(error) => outcome(error),
        };
        self.record(ended, bytes, decode, transfer);
        let abandoned_outcome = match &result {
            Ok(Some(_)) => Some(BreakerOutcome::Success),
            Ok(None) | Err(Error::NotFound) => Some(BreakerOutcome::Miss),
            Err(error) if error.is_bad_copy() => Some(BreakerOutcome::Miss),
            Err(Error::Timeout) if drain_cut && !replied => None,
            Err(Error::Timeout) => Some(BreakerOutcome::Failure),
            _ => None,
        };
        let stall_outcome =
            if self.command == Command::Body && self.tag.workload == Workload::Stream {
                let stalled = reply_wait.is_some_and(|w| w >= SLOW_STALL);
                let slow = reply_wait.is_some_and(|w| w >= PROMPT_REPLY);
                let by_wait = |prompt| {
                    if stalled {
                        StallOutcome::Timeout
                    } else if slow {
                        StallOutcome::Slow
                    } else {
                        prompt
                    }
                };
                match &result {
                    Ok(Some(_)) => Some(by_wait(StallOutcome::PromptSuccess)),
                    Ok(None) | Err(Error::NotFound) => Some(by_wait(StallOutcome::PromptMiss)),
                    Err(error) if error.is_bad_copy() => Some(by_wait(StallOutcome::PromptMiss)),
                    Err(Error::Timeout) => Some(StallOutcome::Timeout),
                    // A status line slower than the stall threshold counts even when the
                    // reply then fails (a late 400 the transport retries, say).
                    _ if stalled => Some(StallOutcome::Timeout),
                    _ => None,
                }
            } else {
                None
            };
        // Settled before the caller sees the reply, so a failover read that starts right
        // after a demoting timeout already ranks this provider behind its peers.
        if let Some(outcome) = stall_outcome
            && let Some(stall) = &self.tag.stall
            && stall.finish(outcome)
        {
            tracing::debug!(
                provider = self.tag.provider,
                "demoting stalled playback provider"
            );
        }
        let delivered = if let Some(reply) = reply.filter(|r| !r.is_closed()) {
            reply.send(result).is_ok()
        } else {
            if let (Ok(Some(body)), Some(sink)) =
                (&result, self.tag.sink.as_ref().and_then(|s| s.get()))
            {
                sink(&self.message_id, self.tag.workload, body, true);
            }
            false
        };
        // Settle the original breaker attempt (preserving probe identity) when the caller
        // left before receiving the reply. A local pre-reply cleanup cutoff is dropped
        // unrecorded so a healthy slow provider is not penalized by ordinary seeks.
        if !delivered
            && let Some(outcome) = abandoned_outcome
            && let Some(attempt) = &self.tag.attempt
            && attempt.finish(outcome)
            && let Some(stats) = &self.tag.stats
        {
            stats.tripped();
        }
    }

    fn record(&mut self, outcome: Outcome, bytes: u32, decode: Duration, transfer: Duration) {
        self.recorded = true;
        if let Some(stats) = &self.tag.stats {
            stats.record(self.tag.workload, outcome, bytes, self.started.elapsed());
        }
        self.tag.step(Step::Done {
            provider: self.tag.provider,
            outcome,
            bytes,
            decode_ns: duration_ns(decode),
            transfer_ns: duration_ns(transfer),
        });
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if self.recorded {
            return;
        }
        // Unanswered: the connection died, or the caller left before it was sent.
        if self.reply.as_ref().is_none_or(oneshot::Sender::is_closed) {
            self.record(Outcome::Cancelled, 0, Duration::ZERO, Duration::ZERO);
        } else {
            // Re-dispatched, so not a provider failure; the error that ended the
            // connection is counted on the request it hit.
            self.tag.stats = None;
            self.record(
                Outcome::NotRetrieved(Reason::Network),
                0,
                Duration::ZERO,
                Duration::ZERO,
            );
        }
    }
}

/// Held for exactly the life of one request; dropping it is the completion.
struct Ticket {
    // Before `_download`, so the count drops before the slots go to the next waiter.
    _held: Option<Held>,
    _download: Permit,
    _load: Load,
    _busy: Load,
}

/// A permit's slots counted in its requester's [`Probe::held`] for as long as it holds
/// them, so the count cannot drift from the permits.
struct Held(Arc<AtomicUsize>, usize);

impl Held {
    fn count(probe: Option<&Probe>, download: &Permit) -> Option<Self> {
        let held = probe?.held.as_ref()?;
        let slots = download.slots();
        held.fetch_add(slots, Ordering::Relaxed);
        Some(Self(Arc::clone(held), slots))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

pub(crate) struct Load(Arc<AtomicUsize>, Option<Arc<Notify>>);

impl Load {
    pub(crate) fn acquire(load: &Arc<AtomicUsize>) -> Self {
        load.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(load), None)
    }

    /// A connection's load; its release wakes requests waiting for an idle one.
    fn watched(load: &Arc<AtomicUsize>, changed: &Arc<Notify>) -> Self {
        load.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(load), Some(Arc::clone(changed)))
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
        if let Some(changed) = &self.1 {
            changed.notify_waiters();
        }
    }
}

impl Pool {
    /// `downloads` caps in-flight requests across every provider sharing it.
    pub fn new(
        endpoint: Endpoint,
        config: PoolConfig,
        downloads: Arc<Downloads>,
    ) -> Result<Self, Error> {
        if config.max_connections == 0 || config.pipeline_depth == 0 {
            return Err(Error::InvalidArgument("pool config"));
        }
        Ok(Self {
            endpoint,
            config,
            downloads,
            connections: Connections::new(None),
            account: Arc::default(),
            busy: Arc::default(),
            state: Arc::default(),
            changed: Arc::default(),
            shutdown: CancellationToken::new(),
            stats: Arc::default(),
            retired: Arc::default(),
            stream_wait: STREAM_WAIT,
            weight_large: false,
            io_runtime: None,
        })
    }

    pub(crate) fn set_stats(&mut self, stats: Arc<Stats>) {
        self.stats = stats;
    }

    /// Makes this pool the one that [`Retired`] wakes, and counts the sockets of the pools
    /// it replaces against its limit.
    pub(crate) fn share_retired(&mut self, retired: Arc<Retired>) {
        *retired.wake.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Arc::clone(&self.changed));
        self.retired = retired;
    }

    /// Sockets of replaced pools of this provider that have not closed yet.
    pub(crate) fn retired_open(&self) -> usize {
        self.retired.open()
    }

    /// Whether [`Pool::retire`] ended this pool.
    pub(crate) fn is_retired(&self) -> bool {
        self.lock().retiring
    }

    /// Ends a pool its provider's settings replaced. It takes no new connection or
    /// request: idle sockets say QUIT now, busy ones after their requests are answered.
    /// Each open socket stays counted in [`Retired`] until it has closed, so the pool that
    /// follows never goes over the provider's connection limit while they finish.
    pub(crate) fn retire(&self) {
        let mut state = self.lock();
        if !state.retiring {
            state.retiring = true;
            self.retired.open.fetch_add(state.slots, Ordering::AcqRel);
        }
        state.closing = true;
        state.workers.clear();
        drop(state);
        self.changed.notify_waiters();
    }

    #[cfg(test)]
    pub(crate) const fn with_stream_wait(mut self, wait: Duration) -> Self {
        self.stream_wait = wait;
        self
    }

    /// The `weight-large` experiment: articles of 2,097,152 bytes or more take a whole
    /// connection's permits whatever the depth.
    #[must_use]
    pub const fn with_weight_large(mut self, on: bool) -> Self {
        self.weight_large = on;
        self
    }

    /// Runs this pool's NNTP connection dials and socket workers on `runtime`.
    #[must_use]
    pub fn with_io_runtime(mut self, runtime: Arc<IoRuntime>) -> Self {
        self.io_runtime = Some(runtime);
        self
    }

    pub(crate) fn set_io_runtime(&mut self, runtime: Arc<IoRuntime>) {
        if self.io_runtime.is_none() {
            self.io_runtime = Some(runtime);
        }
    }

    /// Shares a global connection cap with the other providers' pools: this pool never
    /// holds more of its slots than the cap allows across all of them.
    #[must_use]
    pub fn with_connections(mut self, connections: Arc<Connections>) -> Self {
        self.connections = connections;
        self
    }

    /// Shares the provider account's connection limit with the other pools on it.
    #[must_use]
    pub fn with_account(mut self, account: Arc<Account>) -> Self {
        account.join(&self.state);
        self.account = account;
        self
    }

    /// Keeps the slot of a lost connection for `hold` before another one is dialed in its
    /// place: a provider may count the old connection for a while and refuse the new one.
    #[must_use]
    pub fn with_redial_hold(self, hold: Duration) -> Self {
        self.lock().redial_hold = Some(hold);
        self
    }

    /// Open connections that ended without this pool closing them.
    #[must_use]
    pub fn lost_connections(&self) -> usize {
        self.lock().lost
    }

    /// Connections the global cap and the account still allow.
    fn free_slots(&self) -> usize {
        self.connections.free().min(self.account.slots().free())
    }

    /// One slot under both caps; `None` when either is reached.
    fn reserve_slot(&self) -> Option<Reserved> {
        Some(Reserved {
            _account: self.account.slots().try_acquire()?,
            _global: Some(self.connections.try_acquire()?),
        })
    }

    /// Fetches and decodes one body (message-id without angle brackets).
    pub async fn body(&self, message_id: &str) -> Result<Body, Error> {
        validate_message_id(message_id)?;
        let message_id = Arc::<str>::from(message_id);
        match self
            .fetch(Command::Body, &message_id, &Tag::UNTRACKED)
            .await
        {
            Ok(body) => body.ok_or(Error::Protocol),
            Err(Failure::Connect(error) | Failure::Paused(error) | Failure::Request(error)) => {
                Err(error)
            }
        }
    }

    /// Whether the provider has the article: `Ok` if so, [`Error::NotFound`] if not.
    pub async fn stat(&self, message_id: &str) -> Result<(), Error> {
        validate_message_id(message_id)?;
        let message_id = Arc::<str>::from(message_id);
        match self
            .fetch(Command::Stat, &message_id, &Tag::UNTRACKED)
            .await
        {
            Ok(_) => Ok(()),
            Err(Failure::Connect(error) | Failure::Paused(error) | Failure::Request(error)) => {
                Err(error)
            }
        }
    }

    /// A BODY whose exact wire progress can be reconciled while it is in flight.
    /// `preempt` is cancelled when playback takes the pool back: no new command goes
    /// out then, and an in-flight reply drains only within the handover bound.
    /// With a `cohort` of [`diagnostic_connection_ids`](Self::diagnostic_connection_ids)
    /// it runs on those connections only and never opens one; once all of them are gone
    /// it fails unsent with [`Error::Closed`].
    pub fn body_diagnostic<'a>(
        &'a self,
        message_id: &'a str,
        preempt: CancellationToken,
        cohort: Option<&Arc<[u32]>>,
    ) -> Result<TrackedRequest<'a>, Error> {
        self.tracked(Command::Body, message_id, preempt, cohort)
    }

    /// A STAT whose exact wire progress can be reconciled while it is in flight; see
    /// [`body_diagnostic`](Self::body_diagnostic).
    pub fn stat_diagnostic<'a>(
        &'a self,
        message_id: &'a str,
        preempt: CancellationToken,
        cohort: Option<&Arc<[u32]>>,
    ) -> Result<TrackedRequest<'a>, Error> {
        self.tracked(Command::Stat, message_id, preempt, cohort)
    }

    fn tracked<'a>(
        &'a self,
        command: Command,
        message_id: &'a str,
        preempt: CancellationToken,
        cohort: Option<&Arc<[u32]>>,
    ) -> Result<TrackedRequest<'a>, Error> {
        validate_message_id(message_id)?;
        let meter = Arc::new(ReplyMeter::default());
        let tag = Tag {
            workload: Workload::Health,
            diagnostic: Some(Arc::clone(&meter)),
            preempt: Some(preempt),
            cohort: cohort.cloned(),
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        let future = Box::pin(async move {
            match self.fetch(command, &message_id, &tag).await {
                Ok(body) => Ok(body),
                Err(Failure::Connect(error) | Failure::Paused(error) | Failure::Request(error)) => {
                    Err(error)
                }
            }
        });
        Ok(TrackedRequest { meter, future })
    }

    /// Ids of the currently open connections, in pool order.
    #[must_use]
    pub fn diagnostic_connection_ids(&self) -> Vec<u32> {
        self.lock()
            .workers
            .iter()
            .filter(|worker| !worker.tx.is_closed())
            .map(|worker| worker.link.id)
            .collect()
    }

    /// Starts measuring wire silence on every current connection.
    pub fn watch_diagnostic_silence(&self, stall: Duration) {
        for worker in &self.lock().workers {
            worker.link.watch(stall);
        }
    }

    /// Wire silence of every current connection, in pool order.
    #[must_use]
    pub fn diagnostic_silence(&self) -> Vec<(u32, Silence)> {
        self.lock()
            .workers
            .iter()
            .filter(|worker| !worker.tx.is_closed())
            .map(|worker| (worker.link.id, worker.link.silence()))
            .collect()
    }

    /// Opens connections concurrently until `connections` (capped at the limit) are open
    /// or connecting. Best effort: failures are left to the next request.
    pub async fn prewarm(&self, want: usize) {
        let mut globals = Vec::new();
        let probe = {
            let mut state = self.lock();
            if state.closing {
                return;
            }
            state.workers.retain(|w| !w.tx.is_closed());
            let open = state.slots;
            let backoff = open == 0
                && state
                    .failed_at
                    .is_some_and(|at| at.elapsed() < CONNECT_BACKOFF);
            let mut probe = None;
            if !(backoff || state.held(open).is_some()) {
                let cooling = state.cooling(Instant::now());
                let want = want
                    .min(self.limit(&state))
                    .saturating_sub(open + cooling + self.retired.open());
                // The global cap bounds the total across every provider's pool, the
                // account's limit that of the pools that log in to it.
                let want = want.min(self.free_slots());
                while globals.len() < want {
                    let Some(slot) = self.reserve_slot() else {
                        break;
                    };
                    globals.push(slot);
                }
                let (reserved, dialing) = state.take_dials(globals.len(), Instant::now());
                globals.truncate(reserved);
                probe = dialing;
                state.reserve(globals.len());
            }
            probe
        };
        // Dropping a new connection's load leaves it idle in the pool.
        join_all(
            globals.into_iter().enumerate().map(|(i, global)| {
                self.open(self.slot(Some(global), probe.filter(|_| i == 0)), None)
            }),
        )
        .await;
    }

    /// Opens up to `want` authenticated connections and reports the capacity actually
    /// available. Unlike production prewarming, callers can require every requested
    /// connection before starting a measurement.
    pub async fn prewarm_report(&self, want: usize) -> PrewarmReport {
        let serial = self.lock().connect_failure_serial;
        self.prewarm(want).await;
        let state = self.lock();
        let last_error = if state.connect_failure_serial == serial {
            None
        } else {
            state.last_connect_failure.clone()
        };
        let fatal_error = state
            .last_fatal_connect_failure
            .as_ref()
            .filter(|(failed, _)| *failed > serial)
            .map(|(_, error)| error.clone());
        PrewarmReport {
            requested: want,
            opened: state.live(),
            last_error,
            fatal_error,
        }
    }

    /// Ends every connection now, abandoning the requests on them.
    pub fn abort(&self) {
        let (workers, dials) = {
            let mut state = self.lock();
            (
                std::mem::take(&mut state.workers),
                std::mem::take(&mut state.detached_dials),
            )
        };
        for worker in workers {
            worker.task.abort();
        }
        for dial in dials {
            dial.abort();
        }
    }

    /// Closes connections with no request on them.
    pub(crate) fn close_idle(&self) {
        self.lock()
            .workers
            .retain(|w| !w.tx.is_closed() && w.load.load(Ordering::Relaxed) > 0);
    }

    /// Lets go of every connection: each says QUIT once its requests are answered.
    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closing = true;
        state.workers.clear();
        drop(state);
        self.changed.notify_waiters();
    }

    fn close_for_shutdown(&self) -> (Vec<tokio::task::AbortHandle>, QuitReport) {
        self.shutdown.cancel();
        let (workers, handles, before) = {
            let mut state = self.lock();
            let before = state.quit_report();
            state.closing = true;
            let workers = std::mem::take(&mut state.workers);
            let mut handles: Vec<_> = workers.iter().map(|worker| worker.task.clone()).collect();
            handles.extend(std::mem::take(&mut state.detached_dials));
            drop(state);
            (workers, handles, before)
        };
        drop(workers);
        self.changed.notify_waiters();
        (handles, before)
    }

    /// Stops new requests, drains running ones and waits for QUIT and socket close.
    /// Aborts workers and connecting dials left after `wait`; `clean` is false when an
    /// abort was needed or any socket remains. The QUIT outcome is reported separately.
    pub async fn shutdown(&self, wait: Duration) -> ShutdownReport {
        let (handles, before) = self.close_for_shutdown();
        let closing = self.occupied();
        let deadline = Instant::now() + wait;
        while self.occupied() > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let aborted = self.occupied() > 0;
        if aborted {
            for handle in handles {
                handle.abort();
            }
            let abort_deadline = Instant::now() + Duration::from_millis(100);
            while self.occupied() > 0 && Instant::now() < abort_deadline {
                tokio::task::yield_now().await;
            }
        }
        let remaining = self.occupied();
        let after = self.lock().quit_report();
        let quit = QuitReport {
            succeeded: after.succeeded.saturating_sub(before.succeeded),
            failed: after.failed.saturating_sub(before.failed),
            skipped: after.skipped.saturating_sub(before.skipped),
        };
        ShutdownReport {
            clean: remaining == 0 && !aborted,
            aborted,
            closing,
            closed: closing.saturating_sub(remaining),
            remaining,
            quit,
        }
    }

    /// Why the last connect failed while none was open; `None` once one opens.
    #[must_use]
    pub fn connect_error(&self) -> Option<Arc<str>> {
        self.lock().connect_error.clone()
    }

    /// Why new connects wait, while they do.
    #[must_use]
    pub fn paused(&self) -> Option<Paused> {
        self.lock().pause.as_ref().map(|pause| Paused {
            kind: pause.kind,
            retry_in: pause.until.saturating_duration_since(Instant::now()),
            reason: Arc::clone(&pause.reason),
        })
    }

    /// A pause ended and its probe is not yet sent. The probe goes first on its level,
    /// or a peer serving every request keeps it from ever being sent.
    pub(crate) fn probe_due(&self) -> bool {
        self.lock().probe_due(Instant::now())
    }

    /// Whether requests skip this provider: new connects wait and none is open.
    pub(crate) fn blocked(&self) -> bool {
        let state = self.lock();
        !state.may_dial(Instant::now()) && state.live() == 0
    }

    /// Tries a login now, as the next probe of a paused provider would, and ends the
    /// pause when it works. Joins a probe or retry already running rather than send
    /// another. `Ok` once a connection is open; else why none could be.
    pub async fn retry(&self) -> Result<(), Arc<str>> {
        let mut joined = false;
        loop {
            let mut changed = pin!(self.changed.notified());
            changed.as_mut().enable();
            let probe = {
                let mut state = self.lock();
                if state.closing {
                    return Err("The provider settings changed; try again.".into());
                }
                state.workers.retain(|w| !w.tx.is_closed());
                if !state.workers.is_empty() {
                    return Ok(());
                }
                let probing = state.pause.as_ref().is_some_and(|p| p.probing.is_some());
                let busy = probing
                    || state.retrying > 0
                    || state.slots + self.retired.open() >= self.config.max_connections;
                if joined && !busy {
                    // The probe this joined ended without opening a connection.
                    return Err(state
                        .connect_error
                        .clone()
                        .unwrap_or_else(|| "The provider could not be reached.".into()));
                }
                if busy {
                    joined = true;
                    None
                } else {
                    let now = Instant::now();
                    if let Some(pause) = &mut state.pause {
                        pause.until = pause.until.min(now);
                    }
                    let (reserved, probe) = state.take_dials(1, now);
                    state.reserve(reserved);
                    state.retrying += 1;
                    drop(state);
                    Some(probe)
                }
            };
            let Some(probe) = probe else {
                changed.await;
                continue;
            };
            let _retrying = Retrying(self);
            let mut slot = self.slot(None, probe);
            let Some(account) = self.account.slots().try_acquire() else {
                self.account.release(Some(&self.state));
                return Err("Every connection of this account is in use; try again.".into());
            };
            slot.reserved = Some(Reserved {
                _account: account,
                _global: None,
            });
            return match self.open(slot, None).await {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err(self
                    .connect_error()
                    .unwrap_or_else(|| "The provider refused the connection.".into())),
                Err(Failure::Connect(error) | Failure::Paused(error) | Failure::Request(error)) => {
                    Err(error.connect_problem().into())
                }
            };
        }
    }

    /// Ends a pause now, so the next connect is its probe.
    #[cfg(test)]
    pub(crate) fn lapse_pause(&self) {
        if let Some(pause) = &mut self.lock().pause {
            pause.until = Instant::now();
        }
    }

    pub(crate) fn occupied(&self) -> usize {
        self.lock().slots
    }

    pub(crate) const fn max_connections(&self) -> usize {
        self.config.max_connections
    }

    /// Connections this pool may open now: its limit less any throttle still in force.
    pub(crate) fn effective_limit(&self) -> usize {
        self.limit(&self.lock())
    }

    pub(crate) const fn min_connections(&self) -> usize {
        self.config.min_connections
    }

    /// Whether the endpoint's [`Usage`](crate::Usage) reached its cap.
    #[must_use]
    pub fn exhausted(&self) -> bool {
        self.endpoint.usage().is_some_and(|u| u.exhausted())
    }

    pub(crate) const fn pipeline_depth(&self) -> usize {
        self.config.pipeline_depth
    }

    /// Download slots one request holds: one per started MB of article, up to the pipeline
    /// depth, so large articles keep about one connection's worth of bytes in flight each
    /// (a seek then waits behind less) while small ones still pipeline.
    fn weight(&self, size: Option<u32>) -> usize {
        const UNIT: u32 = 1_000_000;
        size.map_or(1, |size| {
            if self.weight_large && size >= LARGE_ARTICLE {
                return self.config.pipeline_depth;
            }
            (size.div_ceil(UNIT) as usize).clamp(1, self.config.pipeline_depth)
        })
    }

    /// Admission weight for read-ahead requests. While a reader is still in its initial
    /// open-ended ramp, hold wire depth to 1 per connection on pools with more than 8
    /// connections (and depth 2 on smaller pools) so an aborted short seek drains at most
    /// one body per socket instead of a full pipeline. Blocking heads, hedges, bounded
    /// reads and steady-state read-ahead keep the plain [`Self::weight`].
    fn readahead_weight(&self, size: Option<u32>, ramping: bool) -> usize {
        const RAMP_DEPTH_ONE_MIN_CONNS: usize = 9;
        let base = self.weight(size);
        if !ramping {
            return base;
        }
        let target_depth = if self.config.max_connections >= RAMP_DEPTH_ONE_MIN_CONNS {
            1
        } else {
            2.min(self.config.pipeline_depth).max(1)
        };
        let depth_weight = self.config.pipeline_depth.div_ceil(target_depth);
        base.max(depth_weight)
    }

    /// Whether a playback hedge of `size` bytes would get a permit and an idle or new
    /// connection right now. A snapshot, not a reservation.
    pub(crate) fn can_hedge(&self, size: u32) -> bool {
        // A hedge serves a reader already blocked on the fetch it races.
        self.downloads
            .can_acquire(Lane::Blocking, self.weight(Some(size)), None)
            && self.hedge_ready()
    }

    /// Whether a playback hedge would find an idle or new connection right now, whatever
    /// its size: the part of [`can_hedge`](Self::can_hedge) that differs between providers,
    /// since the download permits are shared. A request on a provider where this is `false`
    /// waits for a connection to free up.
    pub(crate) fn hedge_ready(&self) -> bool {
        let state = self.lock();
        if state.closing {
            return false;
        }
        let idle = state
            .workers
            .iter()
            .any(|w| !w.tx.is_closed() && w.load.load(Ordering::Relaxed) == 0);
        let open = state.slots;
        let backed_off = open == 0
            && state
                .failed_at
                .is_some_and(|at| at.elapsed() < CONNECT_BACKOFF);
        let spare = open + self.retired.open() < self.limit(&state)
            && !backed_off
            && state.held(open).is_none()
            && state.may_dial(Instant::now())
            && self.account.slots().free() > 0;
        drop(state);
        idle || spare
    }

    /// Download permits not in use, across every pool sharing them.
    pub(crate) fn free_permits(&self) -> usize {
        self.downloads.available_permits()
    }

    /// Download permits in all, across every pool sharing them.
    pub(crate) fn total_permits(&self) -> usize {
        self.downloads.total_permits()
    }

    /// The budget this pool shares with the others.
    pub(crate) const fn downloads(&self) -> &Arc<Downloads> {
        &self.downloads
    }

    /// In-flight requests per mille of capacity.
    pub(crate) fn busy_permille(&self) -> usize {
        let capacity = self.config.max_connections * self.config.pipeline_depth;
        self.busy().saturating_mul(1000) / capacity
    }

    /// Requests in flight or queued on a connection.
    pub(crate) fn busy(&self) -> usize {
        self.busy.load(Ordering::Relaxed)
    }

    /// Open connections.
    pub(crate) fn live(&self) -> usize {
        let state = self.lock();
        state.slots - state.connecting
    }

    /// Connection tasks taking requests, and how many of them have none.
    pub(crate) fn connections(&self) -> (usize, usize) {
        let state = self.lock();
        let open = state.workers.iter().filter(|w| !w.tx.is_closed());
        let idle = open
            .clone()
            .filter(|w| w.load.load(Ordering::Relaxed) == 0)
            .count();
        let open = open.count();
        drop(state);
        (open, idle)
    }

    /// Whether a connection ever opened, and why the last connect failed while none was
    /// open (cleared when one opens).
    pub(crate) fn connect_status(&self) -> (bool, Option<Arc<str>>) {
        let state = self.lock();
        (state.connected, state.connect_error.clone())
    }

    /// Open connections, and connects in progress.
    pub(crate) fn links(&self) -> (Vec<ConnectionStats>, usize) {
        let state = self.lock();
        let links = state
            .workers
            .iter()
            .filter(|w| !w.tx.is_closed())
            .map(|w| w.link.view(w.load.load(Ordering::Relaxed)))
            .collect();
        let connecting = state.connecting;
        drop(state);
        (links, connecting)
    }

    /// [`body`](Self::body) or [`stat`](Self::stat) for a validated message-id.
    #[allow(clippy::significant_drop_tightening)] // False positive: the permit moves into the ticket.
    pub(crate) async fn fetch(
        &self,
        command: Command,
        message_id: &Arc<str>,
        tag: &Tag,
    ) -> Result<Option<Body>, Failure> {
        let (mut failed, mut unanswered) = (0, 0);
        let provider = tag.provider;
        let stream = tag.workload == Workload::Stream;
        // Playback read-ahead queues behind every blocked read; other work queues behind
        // playback (#487). The demand promotes a read-ahead fetch in place once its reader
        // reaches it.
        let lane = if stream {
            Lane::Readahead
        } else {
            Lane::Background
        };
        // Shared by retries; only admission waits spend it, not transfers.
        let mut budget = self.stream_wait;
        loop {
            // Reserved before admission, so a spent run takes no permit or connection.
            let mut charge = match &tag.run {
                Some(run) => Some(
                    run.reserve()
                        .await
                        .ok_or(Failure::Request(Error::BudgetSpent))?,
                ),
                None => None,
            };
            let admitted = tokio::time::Instant::now();
            let deadline = stream.then(|| admitted + budget);
            // A fetch whose reader is blocked on it outranks read-ahead bulk in the
            // permit queue (#386), and a fetch that joined another reader's promotes that
            // one (#487); the wait lands on the read's metrics.
            let progress = tag.progress.as_ref();
            let size = tag.probe.as_ref().map(|probe| probe.size);
            // Open-ended read-ahead still in its initial ramp holds a full connection's
            // depth of slots, capping per-socket wire depth until it promotes or unramps.
            let ramping = progress.is_some_and(|progress| progress.demand.is_ramping());
            let acquire = self.downloads.acquire_weighted(
                lane,
                self.weight(size),
                self.readahead_weight(size, ramping),
                progress.map(|progress| &progress.demand),
            );
            let download = match deadline {
                Some(deadline) => tokio::time::timeout_at(deadline, acquire)
                    .await
                    .map_err(|_| Failure::Request(Error::Unavailable))?,
                None => acquire.await,
            }
            .ok_or(Failure::Request(Error::Closed))?;
            // The quota may have run out while this request waited for a permit: the body
            // says nothing about the article, only that the user's limit is spent.
            if self.exhausted() {
                return Err(Failure::Request(Error::QuotaExhausted));
            }
            if let Some(watch) = progress.and_then(|progress| progress.watch.as_ref()) {
                watch.wait_permit(admitted.elapsed());
            }
            let held = Held::count(tag.probe.as_ref(), &download);
            tag.step(Step::Permitted { provider });
            let (tx, load, ahead, connection) = match &tag.cohort {
                Some(cohort) => self
                    .cohort_worker(cohort)
                    .ok_or(Failure::Request(Error::Closed))?,
                None => self.worker(stream, tag.fresh, deadline).await?,
            };
            budget = budget.saturating_sub(admitted.elapsed());
            tag.step(Step::Connected {
                provider,
                ahead: u16::try_from(ahead).unwrap_or(u16::MAX),
                connection,
            });
            let ticket = Ticket {
                _held: held,
                _download: download,
                _load: load,
                _busy: Load::acquire(&self.busy),
            };
            let request = Request {
                command,
                message_id: Arc::clone(message_id),
                reply: None,
                tag: tag.clone(),
                started: Instant::now(),
                recorded: false,
                _ticket: ticket,
            };
            if let Some(charge) = &mut charge {
                charge.send();
            }
            let reply = dispatch(tx, request).await;
            if let Some(charge) = charge {
                charge.settle(reply.as_ref());
            }
            if tag.diagnostic.is_some() {
                return match reply {
                    Some(result) => result.map_err(Failure::Request),
                    None => Err(Failure::Request(Error::Closed)),
                };
            }
            match reply {
                // Playback fails over to the next provider rather than wait out another stall.
                Some(Err(Error::Timeout)) if stream => {
                    return Err(Failure::Request(Error::Timeout));
                }
                // A 400 ends the session (RFC 3977 §3.2.1); the server closes after it. A
                // wrong article retires a connection out of step; another one answers.
                Some(Err(
                    Error::Closed
                    | Error::Io(_)
                    | Error::Timeout
                    | Error::WrongArticle
                    | Error::Status { code: 400, .. },
                )) if failed < MAX_RETRIES => {
                    failed += 1;
                }
                Some(result) => return result.map_err(Failure::Request),
                None if unanswered < MAX_UNANSWERED => unanswered += 1,
                None => return Err(Failure::Request(Error::Closed)),
            }
        }
    }

    /// The least loaded open connection of a diagnostic `cohort`; `None` when all are gone.
    /// It neither dials nor keeps headroom: the caller already left playback its share.
    fn cohort_worker(&self, cohort: &[u32]) -> Option<(mpsc::Sender<Request>, Load, usize, u32)> {
        let state = self.lock();
        let worker = state
            .workers
            .iter()
            .filter(|worker| !worker.tx.is_closed() && cohort.contains(&worker.link.id))
            .min_by_key(|worker| worker.load.load(Ordering::Relaxed))?;
        let ahead = worker.load.load(Ordering::Relaxed);
        let taken = (
            worker.tx.clone(),
            Load::watched(&worker.load, &self.changed),
            ahead,
            worker.link.id,
        );
        drop(state);
        Some(taken)
    }

    /// An idle connection, else a new one while the limit allows, else the least loaded;
    /// with the requests already on it and its id. A `stream` request that tires of a
    /// connect leaves it running in its own task and pipelines on a live connection
    /// instead. A `fresh` request never pipelines: it waits for an idle connection instead.
    /// For limits of four or more, background work leaves one idle or unopened slot for
    /// playback and waits for pending connections before pipelining.
    /// Past the admission `deadline` it fails as [`Error::Unavailable`], except that a
    /// cold connect it started itself runs on, so a hung provider is blamed for it.
    async fn worker(
        &self,
        stream: bool,
        fresh: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(mpsc::Sender<Request>, Load, usize, u32), Failure> {
        let (mut impatient, mut first) = (false, true);
        loop {
            // A spent budget still takes a connection that is free right away.
            if !std::mem::take(&mut first)
                && deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
            {
                return Err(Failure::Request(Error::Unavailable));
            }
            let mut changed = pin!(self.changed.notified());
            changed.as_mut().enable();
            let mut global_changed = pin!(self.connections.notified());
            global_changed.as_mut().enable();
            let mut account_changed = pin!(self.account.slots().notified());
            account_changed.as_mut().enable();
            let (reserved, live, held, crowded) = {
                let mut state = self.lock();
                if state.closing {
                    return Err(Failure::Request(Error::Closed));
                }
                state.workers.retain(|w| !w.tx.is_closed());
                let open = state.slots;
                // Sockets of the pool this one replaced count until they have closed.
                let retired = self.retired.open();
                let cooling = state.cooling(Instant::now());
                let taken = open + cooling + retired;
                let limit = self.limit(&state);
                let held = state.held(open);
                let dial = state.may_dial(Instant::now());
                let hold_headroom = !stream && limit >= STREAM_HEADROOM_MIN_CONNECTIONS && {
                    let idle = state
                        .workers
                        .iter()
                        .filter(|worker| worker.load.load(Ordering::Relaxed) == 0)
                        .count();
                    idle + limit.saturating_sub(taken) <= 1
                };
                // The shared caps' own headroom: with a cap of four or more, background
                // work leaves one slot across its pools for playback, as it does within
                // one pool.
                let holds = |caps: &Connections| {
                    !stream
                        && caps
                            .cap()
                            .is_some_and(|cap| cap >= STREAM_HEADROOM_MIN_CONNECTIONS)
                        && caps.free() <= 1
                };
                let account = self.account.slots();
                let global_hold = holds(&self.connections);
                let account_full = account.free() == 0 || holds(account);
                let spare = taken < limit
                    && !hold_headroom
                    && !global_hold
                    && !account_full
                    && self.connections.free() > 0
                    && held.is_none()
                    && dial;
                let live = !state.workers.is_empty();
                let best = state
                    .workers
                    .iter()
                    .filter(|worker| !hold_headroom || worker.load.load(Ordering::Relaxed) > 0)
                    .min_by_key(|w| w.load.load(Ordering::Relaxed));
                let reserved = match best {
                    // Spread before pipelining: providers cap bandwidth per connection,
                    // and a slot still connecting is idle soon (a cold start's prewarm).
                    Some(w)
                        if (!hold_headroom && w.load.load(Ordering::Relaxed) == 0)
                            || (impatient || (!fresh && !spare && state.connecting == 0)) =>
                    {
                        let ahead = w.load.load(Ordering::Relaxed);
                        return Ok((
                            w.tx.clone(),
                            Load::watched(&w.load, &self.changed),
                            ahead,
                            w.link.id,
                        ));
                    }
                    _ if deadline
                        .is_some_and(|deadline| tokio::time::Instant::now() >= deadline) =>
                    {
                        return Err(Failure::Request(Error::Unavailable));
                    }
                    // Paused with nothing open: the next provider, not a wait.
                    _ if !dial && !live => return Err(Failure::Paused(Error::Unavailable)),
                    _ if open == 0
                        && state
                            .failed_at
                            .is_some_and(|at| at.elapsed() < CONNECT_BACKOFF) =>
                    {
                        return Err(Failure::Connect(Error::Unavailable));
                    }
                    _ if spare => {
                        let (reserved, probe) = state.take_dials(1, Instant::now());
                        match self.reserve_slot() {
                            Some(slot) if reserved == 1 => {
                                state.reserve(1);
                                state.yielding = None;
                                Some((slot, probe))
                            }
                            _ => None,
                        }
                    }
                    // Every slot is still connecting.
                    _ => None,
                };
                // Other pools hold the account's connections and this one has none of its own.
                let crowded = account_full && open + cooling + retired == 0;
                let held = [held, state.cooling.iter().min().copied()]
                    .into_iter()
                    .flatten()
                    .min();
                drop(state);
                (reserved, live, held, crowded)
            };
            if let Some((global, probe)) = reserved {
                let now = tokio::time::Instant::now();
                // A detached connect keeps only the endpoint's own deadline.
                let until = deadline
                    .filter(|_| !(stream && live))
                    .map(|deadline| deadline.max(now + STREAM_CONNECT_WAIT));
                let mut open = Box::pin(self.open(self.slot(Some(global), probe), until));
                let opened = if (stream || fresh) && live {
                    let mut patience = now + STREAM_CONNECT_WAIT.min(self.endpoint.timeout() / 2);
                    if let Some(deadline) = deadline {
                        patience = patience.min(deadline);
                    }
                    if let Ok(opened) = tokio::time::timeout_at(patience, &mut open).await {
                        opened
                    } else {
                        // Joins the pool idle if it ever connects. Register the task while
                        // checking `closing`, so shutdown cannot miss a just-spawned dial.
                        let task = crate::spawn_named("nntp-connection", open);
                        let mut state = self.lock();
                        if state.closing {
                            task.abort();
                        } else {
                            state.detached_dials.retain(|dial| !dial.is_finished());
                            state.detached_dials.push(task.abort_handle());
                        }
                        drop(state);
                        impatient = true;
                        continue;
                    }
                } else {
                    open.await
                };
                if let Some((tx, load, id)) = opened? {
                    return Ok((tx, load, 0, id));
                }
                continue;
            }
            // Another pool gives up a connection for this one. When none can, or it takes
            // too long, the next provider answers sooner than a wait here.
            let yielding = if crowded {
                Some(
                    self.ask_for_room()
                        .ok_or(Failure::Paused(Error::Unavailable))?,
                )
            } else {
                None
            };
            let wake = [held.map(crate::sim::deadline), deadline, yielding]
                .into_iter()
                .flatten()
                .min();
            match wake {
                Some(until) => {
                    tokio::select! {
                        _ = tokio::time::timeout_at(until, &mut changed) => {}
                        // Another provider's pool freed a shared slot.
                        () = &mut global_changed => {}
                        () = &mut account_changed => {}
                    }
                }
                None => {
                    tokio::select! {
                        () = &mut changed => {}
                        () = &mut global_changed => {}
                        () = &mut account_changed => {}
                    }
                }
            }
        }
    }

    /// Has another pool of the account give up one connection, and says until when to wait
    /// for it. Requests that wait together ask for one, not for one each. `None` when no
    /// pool can spare one or it did not come in time.
    fn ask_for_room(&self) -> Option<tokio::time::Instant> {
        let now = tokio::time::Instant::now();
        let mut state = self.lock();
        if let Some(until) = state.yielding {
            if until > now {
                return Some(until);
            }
            state.yielding = None;
            return None;
        }
        let until = now + YIELD_WAIT;
        state.yielding = Some(until);
        // The other pool's lock is only taken without this one.
        drop(state);
        if self.account.release(Some(&self.state)) {
            return Some(until);
        }
        self.lock().yielding = None;
        None
    }

    fn limit(&self, state: &State) -> usize {
        state.limit(self.config.max_connections)
    }

    /// `None` when the connect was refused but other connections can take the request.
    /// The connect ends by `until` or the endpoint timeout, whichever comes first.
    fn open(
        &self,
        mut slot: Slot,
        until: Option<tokio::time::Instant>,
    ) -> impl Future<Output = Result<Option<(mpsc::Sender<Request>, Load, u32)>, Failure>> + Send + 'static
    {
        let (endpoint, config) = (self.endpoint.clone(), self.config);
        let usage = endpoint.usage().cloned();
        let stats = Arc::clone(&self.stats);
        let shutdown = self.shutdown.clone();
        let io_runtime = self.io_runtime.clone();
        async move {
            let started = Instant::now();
            // Capture whether this dial is a retry within the same failure sequence after
            // a prior post-accept failure (not an unrelated TCP failure or stale backoff).
            let retry_after_reached_backoff = {
                let state = slot.lock();
                if state.closing {
                    return Err(Failure::Request(Error::Closed));
                }
                state
                    .backoff
                    .is_some_and(|b| b.reached && started >= b.until && started < b.until + b.delay)
            };
            let limit = tokio::time::Instant::now() + endpoint.timeout();
            let until = until.map_or(limit, |until| until.min(limit));
            let (shard_ctx, connected) = if let Some(io) = &io_runtime {
                let (shard, lease) = io.pick_shard();
                let on_shard = shard.is_primary()
                    && tokio::runtime::Handle::try_current()
                        .is_ok_and(|h| h.id() == shard.handle().id());
                if on_shard {
                    let connected = tokio::select! {
                        () = shutdown.cancelled() => return Err(Failure::Request(Error::Closed)),
                        connected = Connection::connect_staged_until(&endpoint, until) => connected,
                    };
                    (Some(ShardContext::new(io, shard, lease)), connected)
                } else {
                    let dial_endpoint = endpoint.clone();
                    let dial_shutdown = shutdown.clone();
                    let ctx = ShardContext::new(io, Arc::clone(&shard), lease);
                    let task = crate::spawn_named_on(
                        "nntp-connection",
                        shard.handle(),
                        async move {
                            let result = tokio::select! {
                                () = dial_shutdown.cancelled() => None,
                                connected = Connection::connect_staged_until(&dial_endpoint, until) => Some(connected),
                            };
                            (result, ctx)
                        },
                    );
                    match task.await {
                        Ok((Some(connected), ctx)) => (Some(ctx), connected),
                        Ok((None, _ctx)) => return Err(Failure::Request(Error::Closed)),
                        Err(_) => return Err(Failure::Request(Error::Closed)),
                    }
                }
            } else {
                let connected = tokio::select! {
                    () = shutdown.cancelled() => return Err(Failure::Request(Error::Closed)),
                    connected = Connection::connect_staged_until(&endpoint, until) => connected,
                };
                (None, connected)
            };
            let conn = match connected {
                Ok(conn) => conn,
                Err((stage, error)) => {
                    let mut state = slot.lock();
                    if state.closing {
                        return Err(Failure::Request(Error::Closed));
                    }
                    state.connect_failure_serial = state.connect_failure_serial.wrapping_add(1);
                    let serial = state.connect_failure_serial;
                    let failure = PoolConnectError::new(&error);
                    state.last_connect_failure = Some(failure.clone());
                    if matches!(
                        failure.kind,
                        PoolConnectErrorKind::ConnectionLimit | PoolConnectErrorKind::AuthRejected
                    ) {
                        state.last_fatal_connect_failure = Some((serial, failure));
                    }
                    stats.connect_failed();
                    let live = state.workers.iter().filter(|w| !w.tx.is_closed()).count();
                    // Excludes this handshake's reservation.
                    let others = live + state.connecting - 1;
                    let now = Instant::now();
                    let (host, port) = (endpoint.host(), endpoint.port());
                    let reason = error.connect_problem();
                    let stage_label = stage.label();
                    // A refused login or a full connection limit with none of ours open
                    // pauses new connects.
                    let refusal = match &error {
                        Error::AuthRejected { .. } => Some(PauseKind::Login),
                        Error::ConnectionLimit { .. } => Some(PauseKind::Limit),
                        _ => None,
                    };
                    // A probe that failed for another reason, such as an unreachable
                    // server, ends the pause: that failure is reported and paced as any
                    // other connect failure, not as another refusal.
                    if refusal.is_none() && slot.probe.is_some() {
                        state.pause = None;
                    }
                    // Not while another connect is in flight: it may still get in, so
                    // the last of a burst decides.
                    if let Some(kind) = refusal.filter(|_| others == 0) {
                        let (new_run, wait) = state.pause(kind, &reason, started, now);
                        state.connect_error = Some(reason.as_str().into());
                        let retry_in_s = wait.as_secs();
                        match kind {
                            PauseKind::Login if new_run => tracing::warn!(
                                host,
                                port,
                                stage = stage_label,
                                reason,
                                retry_in_s,
                                "provider refused the login; new connections wait"
                            ),
                            PauseKind::Limit if new_run => tracing::warn!(
                                host,
                                port,
                                stage = stage_label,
                                reason,
                                retry_in_s,
                                "provider has no free connection; new connections wait"
                            ),
                            _ => tracing::debug!(
                                host,
                                port,
                                stage = stage_label,
                                reason,
                                retry_in_s,
                                "provider still refuses new connections"
                            ),
                        }
                        drop(state);
                        return Err(Failure::Paused(error));
                    }
                    let result = if others == 0 {
                        // Warn once per outage; retries while it lasts are debug.
                        if state.failed_at.replace(now).is_none() {
                            tracing::warn!(
                                host,
                                port,
                                stage = stage_label,
                                reason,
                                "cannot connect to provider"
                            );
                        } else {
                            tracing::debug!(
                                host,
                                port,
                                stage = stage_label,
                                reason,
                                "provider connect retry failed"
                            );
                        }
                        state.connect_error = Some(reason.into());
                        Err(Failure::Connect(error))
                    } else {
                        let refusal = is_refusal(&error);
                        // A retry within the same backoff sequence after a recent
                        // post-accept failure behaves like a silent connection limit
                        // (accept-then-EOF or silent greeting), whereas a single transient
                        // blip or an old/TCP-only backoff only backs off.
                        let repeated_after_accept = stage.reached()
                            && retry_after_reached_backoff
                            && state.backoff.is_some();
                        if stage.reached() && (refusal || repeated_after_accept) {
                            // Explicitly turned away after accepting, or repeatedly dropped
                            // after backoff while other connections are live. Pace retries
                            // except on an explicit connection-limit reply (throttle governs).
                            if !matches!(error, Error::ConnectionLimit { .. }) {
                                state.back_off(started, now, true);
                            }
                            let limit = live.max(1);
                            if state
                                .throttle
                                .replace((limit, now))
                                .is_none_or(|(old, _)| old != limit)
                            {
                                tracing::warn!(
                                    host,
                                    port,
                                    connections = limit,
                                    stage = stage_label,
                                    reason,
                                    "provider refused more connections; limiting pool"
                                );
                            } else {
                                tracing::debug!(
                                    host,
                                    port,
                                    connections = limit,
                                    stage = stage_label,
                                    reason,
                                    "provider still refuses more connections"
                                );
                            }
                        } else if state.back_off(started, now, stage.reached()) {
                            tracing::warn!(
                                host,
                                port,
                                connections = live,
                                stage = stage_label,
                                reason,
                                "cannot open more connections to provider; retrying later"
                            );
                        } else {
                            tracing::debug!(
                                host,
                                port,
                                connections = live,
                                stage = stage_label,
                                reason,
                                "provider connect retry failed"
                            );
                        }
                        // A hung handshake is a provider fault the breaker must hear of.
                        match error {
                            Error::Timeout if stage.reached() => Err(Failure::Request(error)),
                            _ => Ok(None),
                        }
                    };
                    drop(state);
                    return result;
                }
            };
            {
                let shared = Arc::clone(&slot.state);
                let changed = Arc::clone(&slot.changed);
                let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
                if !state.closing {
                    if let Some(backoff) = state.backoff.take() {
                        tracing::info!(
                            host = endpoint.host(),
                            port = endpoint.port(),
                            failures = backoff.failures,
                            "provider connects work again"
                        );
                    }
                    if state.pause.take().is_some() {
                        tracing::info!(
                            host = endpoint.host(),
                            port = endpoint.port(),
                            "provider accepts new connections again"
                        );
                    }
                    let worker = slot.start(
                        &mut state,
                        conn,
                        config,
                        usage,
                        endpoint.host().to_owned(),
                        shard_ctx,
                    );
                    drop(state);
                    changed.notify_waiters();
                    return Ok(Some(worker));
                }
            }
            // Shutdown won the race with the handshake. Never publish its sender.
            if shutdown.is_cancelled() {
                finish_skipped(&mut slot, conn, endpoint.host());
            } else {
                finish_quit(&mut slot, conn, endpoint.host()).await;
            }
            Err(Failure::Request(Error::Closed))
        }
    }

    /// Reserves nothing itself: the caller already counted the slot in `connecting`.
    /// `reserved` are the shared caps' slots this connection holds until it closes; `probe`
    /// was taken by [`State::take_dials`] after a pause.
    fn slot(&self, reserved: Option<Reserved>, probe: Option<u64>) -> Slot {
        Slot {
            state: Arc::clone(&self.state),
            changed: Arc::clone(&self.changed),
            connecting: true,
            quit_recorded: false,
            reserved,
            probe,
            released: false,
            retired: Arc::clone(&self.retired),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // Workers hold their slot's state, so explicitly release the senders.
        self.close();
    }
}

/// Drives every future to completion concurrently, discarding outputs.
pub(crate) async fn join_all<F: Future>(futures: impl IntoIterator<Item = F>) {
    let mut pending: Vec<Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    poll_fn(|cx| {
        pending.retain_mut(|future| future.as_mut().poll(cx).is_pending());
        if pending.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// `None` when the connection went away before this request was answered.
async fn dispatch(tx: mpsc::Sender<Request>, mut request: Request) -> Option<Reply> {
    let (reply, response) = oneshot::channel();
    request.reply = Some(reply);
    tx.send(request).await.ok()?;
    drop(tx);
    response.await.ok()
}

/// What one connection holds of the caps its pool shares with others.
struct Reserved {
    _account: ConnectionSlot,
    /// `None` for a [`Pool::retry`] login, which the global cap does not hold back.
    _global: Option<ConnectionSlot>,
}

/// One provider slot, owned first by the handshake and then by the worker. Dropping it
/// frees the pool's slot and its global-cap slot.
struct Slot {
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    connecting: bool,
    quit_recorded: bool,
    reserved: Option<Reserved>,
    /// The one connect after a pause, by id; ending it in any way lets the next one go.
    probe: Option<u64>,
    /// Its bookkeeping is already undone ([`Slot::release`]), so dropping it does nothing.
    released: bool,
    /// Counts this socket while its pool is retired.
    retired: Arc<Retired>,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(
        mut self,
        state: &mut State,
        conn: Connection,
        config: PoolConfig,
        usage: Option<Arc<Usage>>,
        host: String,
        shard: Option<ShardContext>,
    ) -> (mpsc::Sender<Request>, Load, u32) {
        state.connecting -= 1;
        self.connecting = false;
        if let Some(id) = self.probe.take() {
            state.end_probe(id);
        }
        let (tx, rx) = mpsc::channel(config.pipeline_depth);
        let load = Arc::new(AtomicUsize::new(0));
        let acquired = Load::watched(&load, &self.changed);
        let link = Arc::clone(conn.link());
        let id = link.id;
        let spawn_handle = shard.as_ref().map(|ctx| ctx.shard.handle().clone());
        let task = spawn_owning(self, state, spawn_handle.as_ref(), move |slot| {
            run(slot, conn, rx, config, usage, host, shard)
        });
        state.failed_at = None;
        state.connect_error = None;
        state.connected = true;
        state.workers.push(Worker {
            tx: tx.clone(),
            load,
            task,
            link,
        });
        // A throttle set while these connects were pending must not hold below them.
        let open = state.workers.iter().filter(|w| !w.tx.is_closed()).count();
        if state.throttle.is_some() && open > state.limit(config.max_connections) {
            state.throttle = Some((open, Instant::now()));
        }
        (tx, acquired, id)
    }

    fn retire(&self, rx: &mut mpsc::Receiver<Request>, floor: usize) -> bool {
        let state = self.lock();
        if state.workers.iter().filter(|w| !w.tx.is_closed()).count() <= floor {
            return false;
        }
        // Remove it from dispatch under the same lock that protects the warm floor.
        rx.close();
        drop(state);
        true
    }
}

impl Slot {
    /// Undoes the slot's bookkeeping on a state the caller already holds.
    fn release_in(&mut self, state: &mut State) {
        // Together with the pool's slot: a request that sees that one free must not find
        // the account still full.
        self.reserved = None;
        self.released = true;
        state.slots -= 1;
        if state.retiring {
            self.retired.closed();
        }
        if self.connecting {
            state.connecting -= 1;
        } else if !self.quit_recorded {
            if state.closing {
                state.quit_skipped += 1;
            } else {
                state.lost += 1;
                if let Some(hold) = state.redial_hold {
                    state.cooling.push(Instant::now() + hold);
                }
            }
        }
        if let Some(id) = self.probe {
            state.end_probe(id);
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let shared = Arc::clone(&self.state);
        let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
        self.release_in(&mut state);
        drop(state);
        self.changed.notify_waiters();
    }
}

/// Spawns the task that owns `slot`, while the caller holds the pool's state lock.
///
/// A runtime that is shutting down cancels a new task inside `tokio::spawn`, which drops
/// whatever the task owns right there. Dropping a [`Slot`] takes the state lock, which the
/// caller holds, so the slot travels to the task through a channel instead: a task that
/// never starts hands it back, and it is released on the state in hand.
fn spawn_owning<F>(
    slot: Slot,
    state: &mut State,
    handle: Option<&tokio::runtime::Handle>,
    task: impl FnOnce(Slot) -> F + Send + 'static,
) -> tokio::task::AbortHandle
where
    F: Future<Output = ()> + Send + 'static,
{
    let (give, taken) = oneshot::channel::<Slot>();
    let fut = async move {
        if let Ok(slot) = taken.await {
            task(slot).await;
        }
    };
    let joined = match handle {
        Some(handle) => crate::spawn_named_on("nntp-connection", handle, fut),
        None => crate::spawn_named("nntp-connection", fut),
    };
    if let Err(mut slot) = give.send(slot) {
        slot.release_in(state);
    }
    joined.abort_handle()
}

/// Counts a [`Pool::retry`] login while it runs, and wakes retries that joined it.
struct Retrying<'a>(&'a Pool);

impl Drop for Retrying<'_> {
    fn drop(&mut self) {
        self.0.lock().retrying -= 1;
        self.0.changed.notify_waiters();
    }
}

/// Explicit provider refusal errors that immediately clamp the pool's connection limit.
const fn is_refusal(error: &Error) -> bool {
    matches!(
        error,
        Error::ConnectionLimit { .. } | Error::AuthRejected { .. }
    )
}

/// What ended an idle wait.
enum Idle {
    /// The request channel yielded; `None` means the pool let go of the connection.
    Received,
    HungUp,
    TimedOut,
}

fn finish_skipped(slot: &mut Slot, conn: Connection, host: &str) {
    let connection = conn.link().id;
    slot.quit_recorded = true;
    let mut state = slot.lock();
    if state.closing {
        state.quit_skipped += 1;
    }
    drop(state);
    drop(conn);
    tracing::debug!(
        host,
        connection,
        outcome = "skipped",
        "provider connection closed"
    );
}

async fn finish_quit(slot: &mut Slot, conn: Connection, host: &str) {
    let connection = conn.link().id;
    let result = conn.quit_inner().await;
    let (outcome, reason) = match &result {
        Ok(true) => ("succeeded", None),
        Ok(false) => ("skipped", None),
        Err(error) => ("failed", Some(error.connect_problem())),
    };
    slot.quit_recorded = true;
    let mut state = slot.lock();
    if state.closing {
        match result {
            Ok(true) => state.quit_succeeded += 1,
            Ok(false) => state.quit_skipped += 1,
            Err(_) => state.quit_failed += 1,
        }
    }
    drop(state);
    tracing::debug!(
        host,
        connection,
        outcome,
        reason = reason.as_deref().unwrap_or(""),
        "provider connection closed"
    );
}

/// Live state of one connection worker, bundled so it can migrate cleanly across
/// NNTP I/O shards between replies without dropping the socket or TLS state.
///
/// Field order is load-bearing: Rust drops fields in declaration order, so `conn`
/// and `shard` must precede `slot` so the socket, TLS buffer accounting, and shard
/// lease finish tearing down before `Slot::drop` frees occupancy.
struct WorkerRun {
    conn: Connection,
    rx: mpsc::Receiver<Request>,
    config: PoolConfig,
    usage: Option<Arc<Usage>>,
    host: String,
    in_flight: VecDeque<Request>,
    shard: Option<ShardContext>,
    slot: Slot,
    /// Shared handover deadline once playback preempted a diagnostic on this worker.
    handover: Option<tokio::time::Instant>,
}

/// Owns one connection: keeps up to `pipeline_depth` requests in flight and answers
/// them in order. On idle timeout above the warm floor or when the pool lets go of it,
/// it says QUIT and exits; it also exits when the provider hangs up or on a
/// connection-level error. Any requests still queued are dropped, which callers see
/// as unanswered and retry.
///
/// `shard` holds the worker's shard lease so the I/O runtime's connection count stays
/// up for the worker's lifetime, and lets the worker migrate to another shard between
/// replies when the runtime rebalances load (#1042).
async fn run(
    slot: Slot,
    conn: Connection,
    rx: mpsc::Receiver<Request>,
    config: PoolConfig,
    usage: Option<Arc<Usage>>,
    host: String,
    shard: Option<ShardContext>,
) {
    let in_flight = VecDeque::with_capacity(config.pipeline_depth);
    run_loop(WorkerRun {
        conn,
        rx,
        config,
        usage,
        host,
        in_flight,
        shard,
        slot,
        handover: None,
    })
    .await;
}

/// Moves a live worker's TCP socket to `target` shard while keeping `Pool::abort` and
/// `Slot` release invariants intact. Returns `Some(state)` to stay on the current shard,
/// or `None` if migration succeeded or the socket failed to detach/re-attach.
fn try_migrate(
    mut state: WorkerRun,
    target: Arc<Shard>,
    target_lease: ShardLease,
) -> Option<WorkerRun> {
    let link_id = state.conn.link().id;
    let listed = {
        let pool = state.slot.lock();
        !pool.closing && pool.workers.iter().any(|w| w.link.id == link_id)
    };
    if !listed {
        return Some(state);
    }
    if state.conn.detach_tcp().is_err() {
        return None;
    }
    let (give, take) = oneshot::channel::<WorkerRun>();
    let pool_lock = Arc::clone(&state.slot.state);
    let mut pool = pool_lock.lock().unwrap_or_else(PoisonError::into_inner);
    let inner = &mut *pool;
    if inner.closing {
        drop(pool);
        return state.conn.attach_tcp().ok().map(|()| state);
    }
    let worker = inner.workers.iter_mut().find(|w| w.link.id == link_id);
    let Some(worker) = worker else {
        drop(pool);
        return state.conn.attach_tcp().ok().map(|()| state);
    };
    let task = crate::spawn_named_on("nntp-connection", target.handle(), async move {
        if let Ok(mut migrated) = take.await
            && migrated.conn.attach_tcp().is_ok()
        {
            run_loop(migrated).await;
        }
    });
    worker.task = task.abort_handle();
    drop(pool);
    let runtime = state.shard.as_ref().and_then(|ctx| ctx.runtime.upgrade());
    if let Some(ctx) = state.shard.as_mut() {
        ctx.swap(target, target_lease);
    }
    if give.send(state).is_ok()
        && let Some(runtime) = runtime
    {
        runtime.record_migration();
    }
    None
}

async fn run_loop(mut state: WorkerRun) {
    loop {
        if state.in_flight.is_empty() {
            state.conn.link().set(Phase::Idle);
            let mut received = None;
            let idle = tokio::select! {
                biased;
                request = state.rx.recv() => {
                    received = request;
                    Idle::Received
                }
                () = state.conn.hung_up() => Idle::HungUp,
                () = tokio::time::sleep(state.config.idle_timeout) => Idle::TimedOut,
            };
            match idle {
                Idle::Received => match received {
                    Some(request) => enqueue(&mut state.conn, &mut state.in_flight, request),
                    None => {
                        return finish_quit(&mut state.slot, state.conn, &state.host).await;
                    }
                },
                Idle::HungUp => {
                    drop(state.rx);
                    state.slot.changed.notify_waiters();
                    let reason = state.conn.hang_up_reason().await;
                    tracing::debug!(
                        host = state.host.as_str(),
                        %reason,
                        "provider closed an idle connection"
                    );
                    return;
                }
                Idle::TimedOut => {
                    let floor = if state.usage.as_ref().is_some_and(|u| u.exhausted()) {
                        0
                    } else {
                        state.config.min_connections
                    };
                    if state.slot.retire(&mut state.rx, floor) {
                        // Closed before QUIT, so no request is sent to this connection.
                        drop(state.rx);
                        return finish_quit(&mut state.slot, state.conn, &state.host).await;
                    }
                    // A warm connection waits on, silent like a downloader's.
                    if let Some(ctx) = state.shard.as_mut()
                        && let Some((target, target_lease)) = ctx.maybe_rebalance()
                    {
                        match try_migrate(state, target, target_lease) {
                            Some(stayed) => state = stayed,
                            None => return,
                        }
                    }
                    continue;
                }
            }
        }
        while state.in_flight.len() < state.config.pipeline_depth {
            match state.rx.try_recv() {
                Ok(request) => enqueue(&mut state.conn, &mut state.in_flight, request),
                Err(_) => break,
            }
        }
        if let Err(error) = state.conn.flush().await {
            let head = state.in_flight.pop_front();
            dropped(&state.host, &error, state.in_flight.len() + state.rx.len());
            if let Some(request) = head {
                request.answer(Err(error), Duration::ZERO, Duration::ZERO, None, false);
            }
            return;
        }
        let Some(mut request) = state.in_flight.pop_front() else {
            continue;
        };
        let provider = request.tag.provider;
        request.tag.step(Step::Reading { provider });
        let abandoned = request
            .reply
            .as_ref()
            .is_none_or(oneshot::Sender::is_closed);
        let link = Arc::clone(state.conn.link());
        link.set(if abandoned {
            Phase::Draining
        } else {
            Phase::Reply
        });
        // A body read may not stall: no bytes for the watchdog budget ends it, so the
        // walk fails over to the next provider instead of waiting out a silent body.
        state.conn.arm_watchdog(Some(watchdog_budget(
            request.tag.stats.as_deref(),
            request.tag.workload,
        )));
        // The fetch's own wait hears of each byte, so its reader can tell a silent
        // transfer from a slow one.
        let wait = request.tag.probe.as_ref().and_then(|p| p.wait.clone());
        let diagnostic = request.tag.diagnostic.clone();
        if let Some(meter) = &diagnostic {
            meter.connection.store(link.id, Ordering::Release);
        }
        let progress = diagnostic.as_ref().map(|meter| Arc::clone(&meter.consumed));
        state
            .conn
            .serve(wait, abandoned, progress.is_some(), progress);
        // The reply arrived here: how long the body then takes is its own throughput.
        let mut replied_at = None;
        let mut reply_wait = None;
        let mut cut = false;
        let result = {
            let (command, tag) = (&request.command, &request.tag);
            let read = async {
                match command {
                    Command::Body => state
                        .conn
                        .read_body_for(
                            tag.workload,
                            tag.progress.as_ref(),
                            tag.expect,
                            tag.needs_size,
                            |wait| {
                                reply_wait = Some(wait);
                                tag.step(Step::Receiving { provider });
                                replied_at = Some(Instant::now());
                            },
                        )
                        .await
                        .map(Some),
                    Command::Head => state
                        .conn
                        .read_head_with(tag.begin, || {
                            reply_wait = Some(Duration::ZERO);
                            tag.step(Step::Receiving { provider });
                            replied_at = Some(Instant::now());
                        })
                        .await
                        .map(Some),
                    Command::Stat => state.conn.read_stat().await.map(|()| None),
                }
            };
            let mut read = pin!(read);
            // A caller that leaves mid-read shortens the wait for a silent provider.
            let wait = async {
                match request.reply.as_mut().filter(|_| !abandoned) {
                    Some(reply) => tokio::select! {
                        biased;
                        result = &mut read => result,
                        () = reply.closed() => {
                            link.leave();
                            read.await
                        }
                    },
                    None => read.await,
                }
            };
            let mut wait = pin!(wait);
            // Playback preempting a diagnostic bounds the wait: the reply drains within
            // the worker's shared handover deadline, then the socket is cut so playback
            // gets the connection back.
            match &tag.preempt {
                Some(token) => tokio::select! {
                    biased;
                    result = &mut wait => result,
                    () = token.cancelled() => {
                        let deadline = *state.handover.get_or_insert_with(|| {
                            tokio::time::Instant::now() + HANDOVER_DRAIN
                        });
                        if let Ok(result) = tokio::time::timeout_at(deadline, wait).await {
                            result
                        } else {
                            cut = true;
                            Err(Error::Closed)
                        }
                    }
                },
                None => wait.await,
            }
        };
        if cut {
            // The handover bound elapsed: cut the socket. Every request still owed a
            // reply is answered exactly once; requests still queued in the pool are
            // dropped, which their callers see as unanswered and retry.
            if let Some(meter) = &diagnostic {
                meter.mark_complete();
            }
            request.answer(
                Err(Error::Closed),
                Duration::ZERO,
                Duration::ZERO,
                None,
                false,
            );
            while let Some(queued) = state.in_flight.pop_front() {
                if let Some(meter) = &queued.tag.diagnostic {
                    meter.mark_complete();
                }
                queued.answer(
                    Err(Error::Closed),
                    Duration::ZERO,
                    Duration::ZERO,
                    None,
                    false,
                );
            }
            dropped(&state.host, &Error::Closed, state.rx.len());
            return;
        }
        let drain_cut = state.conn.served();
        state.conn.arm_watchdog(None);
        let timing = match request.command {
            Command::Body => state.conn.timing(),
            Command::Head | Command::Stat => Timing::default(),
        };
        let reusable = result
            .as_ref()
            .map_or_else(Error::is_connection_reusable, |_| true);
        if let Err(error) = &result
            && !reusable
        {
            dropped(&state.host, error, state.in_flight.len() + state.rx.len());
        }
        // A dropped receiver means the caller was cancelled; the reply is drained anyway.
        let transfer = replied_at.map_or(Duration::ZERO, |at| at.elapsed());
        if let Some(meter) = &diagnostic {
            meter.mark_complete();
        }
        if let Some(meter) = &diagnostic
            && let Some(wait) = reply_wait
        {
            meter.status_wait.store(
                u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX - 1),
                Ordering::Release,
            );
            meter.body_wait.store(
                u64::try_from(transfer.as_nanos()).unwrap_or(u64::MAX - 1),
                Ordering::Release,
            );
        }
        request.answer(result, timing.decode, transfer, reply_wait, drain_cut);
        if !reusable {
            return;
        }
        if let Some(ctx) = state.shard.as_mut()
            && let Some((target, target_lease)) = ctx.maybe_rebalance()
        {
            match try_migrate(state, target, target_lease) {
                Some(stayed) => state = stayed,
                None => return,
            }
        }
    }
}

/// Expected now and then (provider resets, stalls); the requests are re-dispatched.
fn dropped(host: &str, error: &Error, requeued: usize) {
    tracing::debug!(host, reason = %error, requeued, "provider connection dropped");
}

fn enqueue(conn: &mut Connection, in_flight: &mut VecDeque<Request>, request: Request) {
    // The caller left while it was queued: sending it would only delay the requests
    // behind it. Dropping records it cancelled.
    if request
        .reply
        .as_ref()
        .is_none_or(oneshot::Sender::is_closed)
    {
        return;
    }
    // Playback preempted this diagnostic while it was queued: the command must not go
    // out. Answering unsent keeps the exactly-once completion; the meter never saw a
    // send, so the reply reads sent = false.
    if request
        .tag
        .preempt
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
    {
        request.answer(
            Err(Error::Closed),
            Duration::ZERO,
            Duration::ZERO,
            None,
            false,
        );
        return;
    }
    let sent = match request.command {
        Command::Body | Command::Head => conn.send_body(&request.message_id),
        Command::Stat => conn.send_stat(&request.message_id),
    };
    match sent {
        Ok(()) => {
            if let Some(diagnostic) = &request.tag.diagnostic {
                diagnostic.sent.store(true, Ordering::Release);
            }
            in_flight.push_back(request);
        }
        Err(error) => request.answer(Err(error), Duration::ZERO, Duration::ZERO, None, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io_runtime::IoRuntimeConfig;

    /// Ramping read-ahead holds a full connection's depth of slots: depth 1 per socket on
    /// pools with more than 8 connections, depth 2 on smaller ones; everything else keeps
    /// the plain article weight.
    #[test]
    fn ramping_readahead_caps_wire_depth_by_connection_count() {
        let make_pool = |max_connections: usize| {
            let endpoint = Endpoint::new(
                "127.0.0.1",
                119,
                crate::TlsMode::Plain,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            Pool::new(
                endpoint,
                PoolConfig {
                    max_connections,
                    pipeline_depth: 4,
                    idle_timeout: Duration::from_secs(5),
                    min_connections: 0,
                },
                Downloads::new(max_connections * 4),
            )
            .unwrap()
        };

        let large = make_pool(10);
        assert_eq!(large.readahead_weight(Some(750_000), true), 4);
        assert_eq!(large.readahead_weight(Some(750_000), false), 1);
        assert_eq!(large.readahead_weight(Some(4_000_000), true), 4);
        assert_eq!(large.readahead_weight(None, true), 4);

        let small = make_pool(6);
        assert_eq!(small.readahead_weight(Some(750_000), true), 2);
        assert_eq!(small.readahead_weight(Some(750_000), false), 1);
        assert_eq!(small.readahead_weight(Some(4_000_000), true), 4);

        // A single-connection pool still caps at depth 2, not the full pipeline.
        let tiny = make_pool(1);
        assert_eq!(tiny.readahead_weight(Some(750_000), true), 2);
    }

    #[tokio::test]
    async fn expired_admission_reuses_an_idle_connection_but_never_opens_one() {
        let server = infinidysk_testkit::LoopbackServer::start(Vec::new())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        };
        let pool = Pool::new(endpoint, config, Downloads::new(4)).unwrap();
        let deadline = Some(tokio::time::Instant::now());
        assert!(matches!(
            pool.worker(true, false, deadline).await,
            Err(Failure::Request(Error::Unavailable))
        ));
        assert_eq!(server.peak_connections(), 0);
        assert_eq!(pool.lock().connecting, 0);

        let Ok((_, load, _, connection)) = pool.worker(true, false, None).await else {
            panic!("a connection opens before admission expires");
        };
        drop(load);
        let Ok((_, load, _, reused)) = pool.worker(true, false, deadline).await else {
            panic!("an idle connection is reusable after admission expires");
        };
        assert_eq!(reused, connection);
        assert_eq!(server.peak_connections(), 1);
        drop(load);
        pool.abort();
    }

    fn login_pool(port: u16, max_connections: usize) -> Pool {
        let credentials = crate::Credentials {
            username: "user".into(),
            password: "secret".into(),
        };
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            crate::TlsMode::Plain,
            Some(credentials),
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        };
        Pool::new(endpoint, config, Downloads::new(max_connections)).unwrap()
    }

    #[test]
    fn a_refused_burst_counts_once_and_each_failed_probe_doubles_the_pause() {
        let start = Instant::now();
        let mut state = State::default();
        let at = |secs| start + Duration::from_secs(secs);
        assert_eq!(
            state.pause(PauseKind::Login, "no", start, at(1)),
            (true, LOGIN_PAUSE)
        );
        // Connects started with the first are refused in the same burst.
        let (new_run, _) = state.pause(PauseKind::Login, "no", start, at(2));
        assert!(!new_run);
        assert_eq!(state.pause.as_ref().map(|p| p.delay), Some(LOGIN_PAUSE));
        assert!(!state.may_dial(at(30)));
        assert_eq!(state.take_dials(4, at(30)), (0, None));

        // One probe once the pause ends; the rest wait for it.
        assert_eq!(state.take_dials(4, at(61)), (1, Some(1)));
        assert_eq!(state.take_dials(4, at(61)), (0, None));
        let mut probe = at(61);
        for expected in [120, 240, 480, 600, 600] {
            state.end_probe(state.probes);
            let (new_run, wait) = state.pause(PauseKind::Login, "no", probe, probe);
            assert!(!new_run);
            assert_eq!(wait, Duration::from_secs(expected));
            probe += wait;
        }
        // A different refusal starts its own ladder and warning.
        assert_eq!(
            state.pause(PauseKind::Limit, "full", probe, probe),
            (true, LIMIT_PAUSE)
        );
    }

    #[test]
    fn a_finished_probe_never_releases_a_newer_one() {
        let now = Instant::now();
        let mut state = State::default();
        state.pause(PauseKind::Login, "no", now, now);
        state.pause.as_mut().unwrap().until = now;
        let (_, old) = state.take_dials(1, now);
        // The old probe is refused: a new pause, and a retry takes the next probe
        // before the old slot is dropped.
        state.pause(PauseKind::Login, "no", now, now);
        state.pause.as_mut().unwrap().until = now;
        let (_, new) = state.take_dials(1, now);
        assert_ne!(old, new);
        state.end_probe(old.unwrap());
        assert!(!state.may_dial(now), "the newer probe still runs");
        assert_eq!(state.take_dials(1, now), (0, None));
        state.end_probe(new.unwrap());
        assert!(state.may_dial(now));
    }

    /// Accepts two connects: the first logs in after `slow`, the second is refused at once.
    async fn one_slow_login_one_refused(slow: Duration) -> u16 {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for accepted in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    write.write_all(b"200 ready\r\n").await.unwrap();
                    let mut lines = tokio::io::BufReader::new(read).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let reply: &[u8] = if !line.contains("PASS") {
                            b"381 more\r\n"
                        } else if accepted == 0 {
                            tokio::time::sleep(slow).await;
                            b"281 ok\r\n"
                        } else {
                            b"481 Authentication failed\r\n"
                        };
                        if write.write_all(reply).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn a_login_finishing_after_a_refusal_ends_the_pause() {
        let port = one_slow_login_one_refused(Duration::from_millis(300)).await;
        let pool = login_pool(port, 2);
        pool.prewarm(2).await;
        let state = pool.lock();
        assert!(state.pause.is_none(), "a working login outranks a refusal");
        assert_eq!(state.live(), 1);
        drop(state);
        assert!(!pool.blocked());
        pool.abort();
    }

    #[tokio::test]
    async fn a_refused_login_with_a_live_connection_throttles_and_paces() {
        let server = infinidysk_testkit::LoopbackServer::start(Vec::new())
            .await
            .unwrap();
        let pool = login_pool(server.addr().port(), 4);
        pool.prewarm(1).await;
        assert_eq!(server.logins(), 1);
        server.refuse_logins(Some("481 Authentication failed"));
        pool.prewarm(2).await;
        assert_eq!(server.logins(), 2);
        {
            let state = pool.lock();
            assert!(
                state.pause.is_none(),
                "the live connection proves the login"
            );
            assert!(state.throttle.is_some() && state.backoff.is_some());
            assert_eq!(state.live(), 1);
        }
        // Held by the backoff: no login until it ends.
        pool.prewarm(4).await;
        assert_eq!(server.logins(), 2);
        assert!(!pool.blocked());
        pool.abort();
    }

    #[tokio::test]
    async fn a_cancelled_probe_lets_the_next_one_go() {
        let server = infinidysk_testkit::LoopbackServer::start_impaired(
            Vec::new(),
            infinidysk_testkit::Impairment {
                handshake_delay: Duration::from_millis(500),
                ..infinidysk_testkit::Impairment::default()
            },
        )
        .await
        .unwrap();
        let pool = login_pool(server.addr().port(), 2);
        let now = Instant::now();
        pool.lock().pause(PauseKind::Login, "refused", now, now);
        pool.lapse_pause();
        let cancelled = tokio::time::timeout(Duration::from_millis(50), pool.retry()).await;
        assert!(cancelled.is_err());
        assert!(
            pool.lock()
                .pause
                .as_ref()
                .is_some_and(|p| p.probing.is_none())
        );
        assert!(!pool.blocked(), "the next connect may still probe");
        assert_eq!(pool.retry().await, Ok(()));
        assert!(pool.paused().is_none());
        pool.abort();
    }

    #[tokio::test]
    async fn a_probe_that_cannot_reach_the_server_ends_the_pause() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let pool = login_pool(port, 2);
        let now = Instant::now();
        pool.lock().pause(PauseKind::Login, "refused", now, now);
        let reason = pool.retry().await.expect_err("unreachable");
        assert!(reason.contains("Could not reach"), "{reason}");
        assert!(pool.paused().is_none(), "not another refused login");
        assert_eq!(pool.connect_error().as_deref(), Some(&*reason));
    }

    #[tokio::test]
    async fn concurrent_retries_share_one_login() {
        let server = infinidysk_testkit::LoopbackServer::start(Vec::new())
            .await
            .unwrap();
        let pool = login_pool(server.addr().port(), 2);
        let (first, second) = tokio::join!(pool.retry(), pool.retry());
        assert_eq!((first, second), (Ok(()), Ok(())));
        assert_eq!(server.logins(), 1);
        pool.abort();
    }

    /// A STAT pool on `listener`'s port: one connection, four requests deep.
    fn stat_pool(listener: &tokio::net::TcpListener) -> Arc<Pool> {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            listener.local_addr().unwrap().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 1,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        };
        Arc::new(Pool::new(endpoint, config, Downloads::new(8)).unwrap())
    }

    /// A tag whose steps land in `trace` under `segment` and whose permit is counted.
    fn traced(trace: &Arc<infinidysk_core::trace::Trace>, segment: u32) -> Tag {
        Tag {
            workload: Workload::Health,
            probe: Some(Probe {
                trace: Some(Arc::clone(trace)),
                wait: None,
                watch: None,
                segment,
                hedge: false,
                size: 0,
                held: Some(Arc::new(AtomicUsize::new(0))),
            }),
            ..Tag::UNTRACKED
        }
    }

    /// Each attempt of `segment`: its permit grant and how it ended, exactly once each.
    fn attempts(trace: &infinidysk_core::trace::Trace, segment: u32) -> (usize, Vec<Outcome>) {
        let (records, dropped) = trace.records();
        assert_eq!(dropped, 0);
        let (mut permitted, mut done) = (0, Vec::new());
        for record in records {
            match record.event {
                infinidysk_core::trace::Event::Segment {
                    segment: s,
                    step: Step::Permitted { .. },
                    ..
                } if s == segment => permitted += 1,
                infinidysk_core::trace::Event::Segment {
                    segment: s,
                    step: Step::Done { outcome, .. },
                    ..
                } if s == segment => done.push(outcome),
                _ => {}
            }
        }
        (permitted, done)
    }

    /// Every permit is back and no request still counts one as held.
    async fn released(pool: &Pool, tags: &[&Tag]) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while pool.free_permits() != pool.total_permits() || pool.busy() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("every permit is released");
        for tag in tags {
            let held = tag.probe.as_ref().and_then(|p| p.held.as_ref()).unwrap();
            assert_eq!(held.load(Ordering::Relaxed), 0);
        }
    }

    /// Greets, then answers each STAT with `223 0 <answer(id)>` until the socket closes.
    async fn answer_stats(
        stream: tokio::net::TcpStream,
        answer: impl Fn(&str) -> String,
    ) -> Vec<String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (read, mut write) = stream.into_split();
        write.write_all(b"200 ready\r\n").await.unwrap();
        let mut lines = tokio::io::BufReader::new(read).lines();
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let id = line
                .strip_prefix("STAT <")
                .and_then(|l| l.strip_suffix('>'));
            let id = id.expect("only STAT is sent").to_owned();
            let reply = format!("223 0 <{}>\r\n", answer(&id));
            if write.write_all(reply.as_bytes()).await.is_err() {
                break;
            }
            seen.push(id);
        }
        seen
    }

    #[tokio::test]
    async fn a_swapped_reply_retires_the_socket_and_each_request_completes_once() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = stat_pool(&listener);
        let server = {
            let pool = Arc::clone(&pool);
            tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                write.write_all(b"200 ready\r\n").await.unwrap();
                let mut lines = tokio::io::BufReader::new(read).lines();
                assert_eq!(lines.next_line().await.unwrap().unwrap(), "STAT <h@test>");
                // `h` holds the connection until `x` and `y` are queued behind it, so the
                // worker sends both before it reads a reply to either.
                while pool.busy() < 3 {
                    tokio::task::yield_now().await;
                }
                write.write_all(b"223 0 <h@test>\r\n").await.unwrap();
                assert_eq!(lines.next_line().await.unwrap().unwrap(), "STAT <x@test>");
                assert_eq!(lines.next_line().await.unwrap().unwrap(), "STAT <y@test>");
                // `y`'s reply first: `x` must not take it as its own.
                write.write_all(b"223 0 <y@test>\r\n").await.unwrap();
                // The client drops this socket rather than read on.
                assert!(lines.next_line().await.unwrap().is_none());
                let (fresh, _) = listener.accept().await.unwrap();
                let mut seen = answer_stats(fresh, str::to_owned).await;
                seen.sort();
                assert_eq!(seen, ["x@test", "y@test"]);
                assert!(
                    tokio::time::timeout(Duration::from_millis(50), listener.accept())
                        .await
                        .is_err()
                );
            })
        };
        pool.prewarm(1).await;

        let trace = Arc::new(infinidysk_core::trace::Trace::new(1024));
        let (h, x, y) = (traced(&trace, 0), traced(&trace, 1), traced(&trace, 2));
        let (h_id, x_id, y_id) = (
            Arc::from("h@test"),
            Arc::from("x@test"),
            Arc::from("y@test"),
        );
        let (rh, rx, ry) = tokio::join!(
            pool.fetch(Command::Stat, &h_id, &h),
            pool.fetch(Command::Stat, &x_id, &x),
            pool.fetch(Command::Stat, &y_id, &y),
        );
        assert!(matches!((rh, rx, ry), (Ok(None), Ok(None), Ok(None))));
        released(&pool, &[&h, &x, &y]).await;
        pool.abort();
        server.await.unwrap();

        assert_eq!(attempts(&trace, 0), (1, vec![Outcome::Retrieved]));
        // `x` got the wrong article; `y`, queued behind it, was lost with the socket.
        let wrong = Outcome::NotRetrieved(Reason::Protocol);
        assert_eq!(attempts(&trace, 1), (2, vec![wrong, Outcome::Retrieved]));
        let lost = Outcome::NotRetrieved(Reason::Network);
        assert_eq!(attempts(&trace, 2), (2, vec![lost, Outcome::Retrieved]));
    }

    #[tokio::test]
    async fn a_provider_that_keeps_answering_another_article_stops_at_the_retry_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = stat_pool(&listener);
        let accepts = Arc::new(AtomicUsize::new(0));
        let server = {
            let accepts = Arc::clone(&accepts);
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    accepts.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(answer_stats(stream, |_| "other@test".to_owned()));
                }
            })
        };

        let trace = Arc::new(infinidysk_core::trace::Trace::new(1024));
        let tag = traced(&trace, 0);
        // Bounded, so retries that never stop fail the test instead of hanging it.
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            pool.fetch(Command::Stat, &Arc::from("x@test"), &tag),
        )
        .await
        .expect("retries stop at the limit");
        assert!(matches!(result, Err(Failure::Request(Error::WrongArticle))));
        released(&pool, &[&tag]).await;
        pool.abort();
        server.abort();

        assert_eq!(accepts.load(Ordering::SeqCst), MAX_RETRIES + 1);
        let wrong = Outcome::NotRetrieved(Reason::Protocol);
        assert_eq!(
            attempts(&trace, 0),
            (MAX_RETRIES + 1, vec![wrong; MAX_RETRIES + 1])
        );
    }

    #[test]
    fn slow_failing_retries_keep_doubling_the_backoff() {
        let start = Instant::now();
        let mut state = State::default();
        assert!(state.back_off(start, start, false));
        // Each retry starts as the hold ends and takes 6 s to fail.
        let mut retry = start + CONNECT_BACKOFF;
        for _ in 0..6 {
            assert!(!state.back_off(retry, retry + Duration::from_secs(6), false));
            retry = state.backoff.map_or(retry, |b| b.until);
        }
        let backoff = state.backoff.map(|b| (b.delay, b.failures));
        assert_eq!(backoff, Some((MAX_CONNECT_BACKOFF, 7)));
    }

    /// One dial of the pool, as `worker` takes one: a reserved global slot and the pool's
    /// own reservation.
    fn dial_one(pool: &Pool) -> Slot {
        let global = pool.reserve_slot().expect("a free slot");
        let mut state = pool.lock();
        let (reserved, probe) = state.take_dials(1, Instant::now());
        state.reserve(reserved);
        drop(state);
        assert_eq!(reserved, 1);
        pool.slot(Some(global), probe)
    }

    #[test]
    fn a_task_cancelled_while_spawning_releases_its_slot_under_the_held_lock() {
        // The runtime a connect finishes on is already shutting down: `tokio::spawn`
        // cancels the task and drops its captures before it returns, with the pool's
        // state lock still held by the caller. That used to lock it a second time.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let handle = runtime.handle().clone();
        let (pool, slot) = runtime.block_on(async {
            let endpoint = Endpoint::new(
                "127.0.0.1",
                9,
                crate::TlsMode::Plain,
                None,
                Duration::from_secs(1),
            )
            .unwrap();
            let pool = Pool::new(
                endpoint,
                PoolConfig {
                    max_connections: 1,
                    pipeline_depth: 1,
                    idle_timeout: Duration::from_secs(5),
                    min_connections: 0,
                },
                Downloads::new(4),
            )
            .unwrap();
            let slot = dial_one(&pool);
            (pool, slot)
        });
        drop(runtime);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _entered = handle.enter();
            let mut state = pool.lock();
            assert_eq!(state.slots, 1);
            spawn_owning(slot, &mut state, None, |slot| async move { drop(slot) });
            assert_eq!(state.slots, 0, "released on the state in hand");
            assert_eq!(state.connecting, 0);
            drop(state);
            done.send(()).unwrap();
        });
        finished
            .recv_timeout(Duration::from_secs(10))
            .expect("the spawn must not wait on the lock it was called under");
    }

    /// A pool of one healthy connection whose server drops each new connection silently.
    async fn dropping_server(drops: usize) -> (Pool, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            first.write_all(b"200 ready\r\n").await.unwrap();
            first.flush().await.unwrap();
            for _ in 0..drops {
                let Ok((dropped, _)) = listener.accept().await else {
                    return;
                };
                drop(dropped);
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(first);
        });
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(2),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 4,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        };
        let pool = Pool::new(endpoint, config, Downloads::new(8)).unwrap();
        pool.prewarm(1).await;
        assert_eq!(pool.live(), 1);
        (pool, server)
    }

    #[tokio::test]
    async fn transient_eof_after_accept_does_not_throttle_pool_limit() {
        let (pool, server) = dropping_server(1).await;
        let opened = pool.open(dial_one(&pool), None).await;
        assert!(
            matches!(opened, Ok(None)),
            "connection limit refusal returns Ok(None)"
        );
        let state = pool.lock();
        let (throttle, backed_off) = (state.throttle, state.backoff.is_some());
        let limit = state.limit(4);
        drop(state);
        assert!(
            throttle.is_none(),
            "transient EOF must not clamp pool limit: {throttle:?}"
        );
        assert!(backed_off, "transient failure still paces retries");
        assert_eq!(limit, 4);
        pool.abort();
        server.abort();
    }

    #[tokio::test]
    async fn explicit_connection_limit_still_throttles_pool_limit() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            first.write_all(b"200 ready\r\n").await.unwrap();
            first.flush().await.unwrap();
            let (mut second, _) = listener.accept().await.unwrap();
            second
                .write_all(b"502 too many connections\r\n")
                .await
                .unwrap();
            second.flush().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(first);
        });
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(2),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 4,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        };
        let pool = Pool::new(endpoint, config, Downloads::new(8)).unwrap();
        pool.prewarm(1).await;
        assert_eq!(pool.live(), 1);

        let opened = pool.open(dial_one(&pool), None).await;
        assert!(
            matches!(opened, Ok(None)),
            "connection limit refusal returns Ok(None)"
        );
        {
            let state = pool.lock();
            let (throttle, limit) = (state.throttle.map(|(limit, _)| limit), state.limit(4));
            drop(state);
            assert_eq!(
                throttle,
                Some(1),
                "502 connection limit must clamp throttle to live connections"
            );
            assert_eq!(limit, 1);
        }
        pool.abort();
        server.abort();
    }

    #[tokio::test]
    async fn greeting_timeout_does_not_throttle_pool_limit() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            first.write_all(b"200 ready\r\n").await.unwrap();
            first.flush().await.unwrap();
            // Connection 2 accepts TCP and never greets (Timeout at Stage::Greeting).
            let (second, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop((first, second));
        });
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            crate::TlsMode::Plain,
            None,
            Duration::from_millis(250),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 4,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        };
        let pool = Pool::new(endpoint, config, Downloads::new(8)).unwrap();
        pool.prewarm(1).await;
        let opened = pool.open(dial_one(&pool), None).await;
        assert!(matches!(opened, Err(Failure::Request(Error::Timeout))));
        {
            let state = pool.lock();
            let backed_off = state.backoff.is_some();
            let throttled = state.throttle.is_some();
            drop(state);
            assert!(!throttled);
            assert!(backed_off, "a failed handshake paces retries");
        }
        pool.abort();
        server.abort();
    }

    #[test]
    fn only_an_explicit_refusal_clamps_immediately() {
        assert!(is_refusal(&Error::ConnectionLimit {
            code: 502,
            reply: "too many connections".into(),
        }));
        assert!(is_refusal(&Error::AuthRejected {
            code: 481,
            reply: "authentication failed".into(),
        }));
        assert!(!is_refusal(&Error::Status {
            code: 502,
            reply: "service unavailable".into(),
        }));
        assert!(!is_refusal(&Error::Status {
            code: 503,
            reply: "temporary error".into(),
        }));
        assert!(!is_refusal(&Error::Closed));
        assert!(!is_refusal(&Error::Timeout));
    }

    #[test]
    fn unsupported_classification_needs_concrete_error_or_provider_text() {
        assert_eq!(
            PoolConnectError::new(&Error::Status {
                code: 502,
                reply: "port not supported".into(),
            })
            .kind,
            PoolConnectErrorKind::Unsupported
        );
        assert_eq!(
            PoolConnectError::new(&Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "closed port",
            )))
            .kind,
            PoolConnectErrorKind::Unsupported
        );
        for kind in [
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::UnexpectedEof,
        ] {
            assert_eq!(
                PoolConnectError::new(&Error::Io(std::io::Error::new(kind, "reset"))).kind,
                PoolConnectErrorKind::Endpoint
            );
        }
        assert_eq!(
            PoolConnectError::new(&Error::Closed).kind,
            PoolConnectErrorKind::Endpoint
        );
        for reply in ["service unavailable", "download quota exceeded"] {
            assert_eq!(
                PoolConnectError::new(&Error::Status {
                    code: 502,
                    reply: reply.into(),
                })
                .kind,
                PoolConnectErrorKind::Other
            );
        }
    }

    #[tokio::test]
    async fn repeated_silent_eof_after_backoff_throttles_pool_limit() {
        let (pool, server) = dropping_server(2).await;
        // First silent EOF: backs off without clamping the pool limit.
        assert!(matches!(pool.open(dial_one(&pool), None).await, Ok(None)));
        {
            let mut state = pool.lock();
            assert!(state.throttle.is_none());
            // Expire the backoff window so the second connect starts as a post-backoff retry.
            let backoff = state.backoff.as_mut().expect("backoff set");
            backoff.until = Instant::now();
            drop(state);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;

        // Second silent EOF after backoff: clamps pool limit to live connections (1).
        assert!(matches!(pool.open(dial_one(&pool), None).await, Ok(None)));
        {
            let state = pool.lock();
            let (throttle, limit) = (state.throttle.map(|(limit, _)| limit), state.limit(4));
            drop(state);
            assert_eq!(throttle, Some(1));
            assert_eq!(limit, 1);
        }
        pool.abort();
        server.abort();
    }

    #[tokio::test]
    async fn old_or_tcp_backoff_does_not_clamp_single_post_accept_eof() {
        let (pool, server) = dropping_server(2).await;
        // 1. A recent TCP-only backoff (`reached == false`) must NOT cause a single
        //    post-accept greeting EOF to clamp the pool.
        {
            let mut state = pool.lock();
            let now = Instant::now();
            state.back_off(now, now, false);
            state.backoff.as_mut().expect("backoff set").until = now;
            drop(state);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(matches!(pool.open(dial_one(&pool), None).await, Ok(None)));
        {
            let state = pool.lock();
            let throttled = state.throttle.is_some();
            drop(state);
            assert!(
                !throttled,
                "TCP-only backoff must not cause post-accept clamp"
            );
        }

        // 2. A stale post-accept backoff (`started >= b.until + b.delay`) must NOT cause
        //    a later single greeting EOF to clamp the pool.
        {
            let mut state = pool.lock();
            let now = Instant::now();
            let backoff = state.backoff.as_mut().expect("backoff set");
            backoff.reached = true;
            backoff.delay = Duration::from_millis(1);
            backoff.until = now;
            drop(state);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(matches!(pool.open(dial_one(&pool), None).await, Ok(None)));
        {
            let state = pool.lock();
            let throttled = state.throttle.is_some();
            drop(state);
            assert!(!throttled, "stale backoff must not cause post-accept clamp");
        }
        pool.abort();
        server.abort();
    }

    #[tokio::test]
    async fn diagnostic_reply_reports_live_and_exact_wire_bytes() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 100_000);
        let article = &corpus.articles[0];
        let server = infinidysk_testkit::LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 1,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            },
            Downloads::new(1),
        )
        .unwrap();
        pool.prewarm(1).await;
        let (arrived, release) = server.hold_trailer(&article.message_id);
        let request = pool
            .body_diagnostic(&article.message_id, CancellationToken::new(), None)
            .unwrap();
        let meter = request.meter();
        let mut task = Box::pin(request);
        tokio::select! {
            _ = arrived => {}
            reply = &mut task => panic!("the held reply finished early: {reply:?}"),
        }
        assert!(meter.sent());
        for _ in 0..100 {
            if meter.wire_bytes() > 0 {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
                reply = &mut task => panic!("the held reply finished early: {reply:?}"),
            }
        }
        assert!(meter.wire_bytes() > 0);
        assert_ne!(meter.connection(), 0);
        release.send(()).unwrap();
        let reply = task.await;
        let expected = format!("222 0 <{}> body follows\r\n", article.message_id).len() as u64
            + article.wire.len() as u64;
        assert_eq!(reply.wire_bytes, expected);
        assert_eq!(reply.connection, meter.connection());
        assert!(reply.result.is_ok());
        pool.abort();
    }

    #[tokio::test]
    async fn diagnostic_reply_does_not_retry_a_lost_connection() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 100_000);
        let article = &corpus.articles[0];
        let server = infinidysk_testkit::LoopbackServer::start_dropping(corpus.articles.clone(), 1)
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 1,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            },
            Downloads::new(1),
        )
        .unwrap();
        pool.prewarm(1).await;
        let first = pool
            .body_diagnostic(&article.message_id, CancellationToken::new(), None)
            .unwrap()
            .await;
        assert!(first.result.is_ok());
        let second = pool
            .body_diagnostic(&article.message_id, CancellationToken::new(), None)
            .unwrap()
            .await;
        assert!(second.result.is_err(), "{second:?}");
        assert_eq!(server.body_commands(), 1);
        pool.abort();
    }

    #[tokio::test]
    async fn a_diagnostic_cohort_never_opens_another_connection() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 100_000);
        let id = &corpus.articles[0].message_id;
        let server = infinidysk_testkit::LoopbackServer::start_impaired(
            corpus.articles.clone(),
            infinidysk_testkit::Impairment {
                response_delay: Duration::from_millis(50),
                ..infinidysk_testkit::Impairment::default()
            },
        )
        .await
        .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 8,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        };
        let pool = Pool::new(endpoint, config, Downloads::new(32)).unwrap();
        pool.prewarm(3).await;
        let cohort: Arc<[u32]> = pool.diagnostic_connection_ids()[..2].into();
        let request = || {
            pool.body_diagnostic(id, CancellationToken::new(), Some(&cohort))
                .unwrap()
        };
        // More requests than connections: they pipeline, though the pool has room to dial.
        join_all((0..8).map(|_| async {
            let reply = request().await;
            assert!(reply.result.is_ok(), "{reply:?}");
            assert!(cohort.contains(&reply.connection));
        }))
        .await;
        assert_eq!(server.peak_connections(), 3);

        pool.abort();
        let reply = request().await;
        assert!(matches!(reply.result, Err(Error::Closed)), "{reply:?}");
        assert!(!reply.sent);
        assert_eq!(server.peak_connections(), 3);
    }

    #[tokio::test]
    async fn preempted_diagnostic_never_sends_a_queued_command() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 100_000);
        let article = &corpus.articles[0];
        let server = infinidysk_testkit::LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 1,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            },
            Downloads::new(1),
        )
        .unwrap();
        pool.prewarm(1).await;
        let preempt = CancellationToken::new();
        preempt.cancel();
        let reply = pool
            .body_diagnostic(&article.message_id, preempt, None)
            .unwrap()
            .await;
        assert!(!reply.sent, "a preempted command never goes out: {reply:?}");
        assert!(reply.result.is_err(), "{reply:?}");
        assert_eq!(server.body_commands(), 0);
        pool.abort();
    }

    #[tokio::test]
    async fn preempted_diagnostic_drains_within_the_handover_bound() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 100_000);
        let article = &corpus.articles[0];
        let server = infinidysk_testkit::LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 1,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            },
            Downloads::new(1),
        )
        .unwrap();
        pool.prewarm(1).await;
        let (arrived, release) = server.hold_trailer(&article.message_id);
        let preempt = CancellationToken::new();
        let request = pool
            .body_diagnostic(&article.message_id, preempt.clone(), None)
            .unwrap();
        let mut task = Box::pin(request);
        tokio::select! {
            _ = arrived => {}
            reply = &mut task => panic!("the held reply finished early: {reply:?}"),
        }
        preempt.cancel();
        release.send(()).unwrap();
        let reply = task.await;
        assert!(reply.result.is_ok(), "{reply:?}");
        assert!(reply.sent);
        assert_eq!(
            server.open_connections(),
            1,
            "the drained connection stays open"
        );
        pool.abort();
    }

    #[tokio::test]
    async fn preempted_diagnostic_is_cut_after_the_handover_bound() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 100_000);
        let article = &corpus.articles[0];
        let server = infinidysk_testkit::LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 1,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            },
            Downloads::new(1),
        )
        .unwrap();
        pool.prewarm(1).await;
        let (arrived, release) = server.hold_trailer(&article.message_id);
        let preempt = CancellationToken::new();
        let request = pool
            .body_diagnostic(&article.message_id, preempt.clone(), None)
            .unwrap();
        let mut task = Box::pin(request);
        tokio::select! {
            _ = arrived => {}
            reply = &mut task => panic!("the held reply finished early: {reply:?}"),
        }
        let start = Instant::now();
        preempt.cancel();
        let reply = task.await;
        let elapsed = start.elapsed();
        assert!(reply.result.is_err(), "{reply:?}");
        assert!(reply.sent, "the command was on the wire before the preempt");
        assert!(
            reply.wire_bytes > 0,
            "partial wire evidence survives the cut"
        );
        assert!(
            elapsed < HANDOVER_DRAIN + Duration::from_secs(2),
            "the cut came after {elapsed:?}"
        );
        // Let the server's held write hit the cut socket so its task ends.
        drop(release);
        for _ in 0..100 {
            if server.open_connections() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(server.open_connections(), 0, "the cut closes the socket");
        // The pool recovers: a fresh connection serves the next request.
        pool.stat(&article.message_id).await.unwrap();
        pool.abort();
    }

    #[tokio::test]
    async fn preempt_cut_answers_every_owed_reply_within_one_bound() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 2, 100_000);
        let server = infinidysk_testkit::LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 1,
                pipeline_depth: 2,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            },
            Downloads::new(2),
        )
        .unwrap();
        pool.prewarm(1).await;
        // Both articles are held, so whichever command the worker reads first stays
        // in flight until the cut; the other waits queued behind it. Every order ends
        // the same way: both replies terminal within one handover bound.
        let (arrived_first, _release_first) = server.hold_trailer(&corpus.articles[0].message_id);
        let (arrived_second, _release_second) = server.hold_trailer(&corpus.articles[1].message_id);
        let preempt = CancellationToken::new();
        let first = pool
            .body_diagnostic(&corpus.articles[0].message_id, preempt.clone(), None)
            .unwrap();
        let second = pool
            .body_diagnostic(&corpus.articles[1].message_id, preempt.clone(), None)
            .unwrap();
        let mut first = Box::pin(first);
        let mut second = Box::pin(second);
        tokio::select! {
            _ = arrived_first => {}
            _ = arrived_second => {}
            reply = &mut first => panic!("a held reply finished early: {reply:?}"),
            reply = &mut second => panic!("a held reply finished early: {reply:?}"),
        }
        let start = Instant::now();
        preempt.cancel();
        let (first, second) = tokio::join!(first, second);
        let elapsed = start.elapsed();
        assert!(first.result.is_err(), "{first:?}");
        assert!(second.result.is_err(), "{second:?}");
        assert!(
            elapsed < HANDOVER_DRAIN + Duration::from_secs(2),
            "both replies took {elapsed:?}"
        );
        pool.abort();
    }

    #[tokio::test]
    async fn preempt_fences_a_command_queued_behind_a_draining_reply() {
        let corpus = infinidysk_testkit::Corpus::generate(1025, 2, 100_000);
        let server = infinidysk_testkit::LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 1,
                pipeline_depth: 2,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            },
            Downloads::new(2),
        )
        .unwrap();
        pool.prewarm(1).await;
        let (arrived, release) = server.hold_trailer(&corpus.articles[0].message_id);
        let preempt = CancellationToken::new();
        let first = pool
            .body_diagnostic(&corpus.articles[0].message_id, preempt.clone(), None)
            .unwrap();
        let mut first = Box::pin(first);
        tokio::select! {
            _ = arrived => {}
            reply = &mut first => panic!("the held reply finished early: {reply:?}"),
        }
        preempt.cancel();
        // Queued while the worker is busy reading: it must never reach the wire.
        let second = pool
            .body_diagnostic(&corpus.articles[1].message_id, preempt.clone(), None)
            .unwrap();
        let second = Box::pin(second);
        release.send(()).unwrap();
        let first = first.await;
        assert!(
            first.result.is_ok(),
            "the drained reply completes: {first:?}"
        );
        let second = second.await;
        assert!(second.result.is_err(), "{second:?}");
        assert!(
            !second.sent,
            "the fenced command never goes out: {second:?}"
        );
        assert_eq!(server.body_commands(), 1);
        pool.abort();
    }

    #[tokio::test]
    async fn dedicated_io_runtime_serves_bodies_and_cleans_up() {
        const ARTICLE_SIZE: usize = 64 * 1024;
        let corpus = infinidysk_testkit::Corpus::generate(1025, 4, ARTICLE_SIZE);
        let server = infinidysk_testkit::LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let io = Arc::new(IoRuntime::new(IoRuntimeConfig::fixed(1)).expect("io runtime"));
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 2,
                pipeline_depth: 2,
                idle_timeout: Duration::from_secs(30),
                min_connections: 0,
            },
            Downloads::new(4),
        )
        .unwrap()
        .with_io_runtime(Arc::clone(&io));

        pool.prewarm(2).await;
        assert_eq!(io.stats().active_shards, 1);
        assert_eq!(io.stats().shard_connections, vec![2]);
        for (index, article) in corpus.articles.iter().enumerate() {
            let body = pool.body(&article.message_id).await.unwrap();
            let start = index * ARTICLE_SIZE;
            assert_eq!(body.data, corpus.data[start..start + ARTICLE_SIZE]);
        }

        let report = pool.shutdown(Duration::from_secs(5)).await;
        assert!(report.clean, "{report:?}");
        assert_eq!(
            io.stats().shard_connections,
            vec![0],
            "every worker released its shard lease"
        );
        io.shutdown_and_join();
    }

    #[tokio::test]
    async fn closed_io_runtime_fails_connect_and_releases_slot() {
        let server = infinidysk_testkit::LoopbackServer::start(Vec::new())
            .await
            .unwrap();
        let io = Arc::new(IoRuntime::new(IoRuntimeConfig::fixed(1)).expect("io runtime"));
        io.shutdown_and_join();
        let pool = login_pool(server.addr().port(), 2).with_io_runtime(Arc::clone(&io));
        let error = pool.stat("missing@test").await.unwrap_err();
        assert!(
            matches!(error, Error::Closed),
            "unexpected error: {error:?}"
        );
        let state = pool.lock();
        assert_eq!(state.slots, 0);
        assert_eq!(state.connecting, 0);
        drop(state);
        assert_eq!(io.stats().shard_connections, vec![0]);
    }

    #[tokio::test]
    async fn dedicated_io_runtime_migrates_live_tls_socket_and_preserves_abort() {
        const ARTICLE_SIZE: usize = 64 * 1024;
        let corpus = infinidysk_testkit::Corpus::generate(1025, 24, ARTICLE_SIZE);
        let server = infinidysk_testkit::LoopbackServer::start_tls(corpus.articles.clone())
            .await
            .unwrap();
        let io = Arc::new(
            IoRuntime::new(IoRuntimeConfig {
                min_shards: 1,
                max_shards: 2,
                scale_up_busy_pct: 1,
                scale_up_window: Duration::from_millis(10),
            })
            .expect("io runtime"),
        );
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            crate::TlsMode::Unverified,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(30),
                min_connections: 0,
            },
            Downloads::new(16),
        )
        .unwrap()
        .with_io_runtime(Arc::clone(&io));
        // Open 4 sockets upfront while shard 0 is idle so all 4 land on shard 0.
        pool.prewarm(4).await;
        assert_eq!(io.stats().active_shards, 1);
        assert_eq!(io.stats().shard_connections, vec![4]);

        // Drive continuous pipelined TLS reads so shard 0 crosses the busy threshold
        // and live sockets migrate to shard 1 between replies.
        let started = Instant::now();
        while io.stats().migrations == 0 {
            for (index, article) in corpus.articles.iter().enumerate() {
                let body = pool.body(&article.message_id).await.unwrap();
                let start = index * ARTICLE_SIZE;
                assert_eq!(body.data, corpus.data[start..start + ARTICLE_SIZE]);
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "no migration under sustained load: {:?}",
                io.stats()
            );
        }
        let stats = io.stats();
        assert_eq!(stats.active_shards, 2, "scaled up to 2 shards: {stats:?}");
        assert!(
            stats.migrations > 0,
            "migrated at least one live socket: {stats:?}"
        );

        // `abort()` must still abort every worker, including migrated ones, and every
        // completion must release its slot and shard lease exactly once.
        pool.abort();
        let report = pool.shutdown(Duration::from_secs(5)).await;
        assert_eq!(report.remaining, 0, "all workers released: {report:?}");
        assert_eq!(io.stats().shard_connections, vec![0, 0]);
        io.shutdown_and_join();
    }
}
