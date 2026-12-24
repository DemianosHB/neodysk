use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};

use infinidysk_core::repair::Omitted;
use infinidysk_core::trace::{self, Probe};
use tokio::sync::OwnedRwLockWriteGuard;
use tokio_util::sync::CancellationToken;

use crate::RunBudget;
use crate::article::{Body, Expect, Placement};
use crate::breaker::{Attempt, Breaker, Outcome};
use crate::connection::validate_message_id;
use crate::downloads::Downloads;
use crate::io_runtime::{IoRuntime, IoRuntimeStats};
use crate::missing::Missing;
use crate::pool::{CachePolicy, Command, Failure, Load, Pool, Retired, Tag, join_all};
use crate::stall::StallGuard;
use crate::stats::{self, ProviderStats, Rescue, Stats, Workload, WorkloadStats};
use crate::{ArticleFuture, Error, Progress};

mod checks;
pub use checks::{CheckSlot, ImportChecks};

/// Sees bodies eligible for caching, with the message-id, who asked, and whether the
/// caller had already left (the reply was drained to keep the connection in sync).
pub type BodySink = Box<dyn Fn(&str, Workload, &Body, bool) + Send + Sync>;

/// None skips the lookup without allocating a future when no repairs can exist.
pub type RepairLookup =
    Box<dyn for<'a> Fn(RepairKey<'a>) -> Option<ArticleFuture<'a, Option<Body>>> + Send + Sync>;

#[derive(Clone, Copy)]
pub enum RepairKey<'a> {
    Article(&'a str),
    Omitted(&'a Omitted),
}

/// One provider's pool and its place in the cascade.
pub struct Provider {
    pub pool: Pool,
    /// Stable across settings edits, so counters survive a [`Client::replace`].
    pub key: String,
    pub name: String,
    /// Lower levels are asked first; providers sharing a level form one pool and the
    /// next level is asked only after this one missed or failed.
    pub priority: u32,
    /// Providers on one backbone store the same articles, so one miss covers all.
    pub backbone: Option<String>,
}

/// Fetches bodies across providers by priority level, least busy first within a level,
/// failing over on misses, corrupt articles and provider failures. After a first miss
/// the remaining providers are STAT-probed in parallel, so setups with three or more
/// backbones do not pay one round trip per provider.
pub struct Client {
    /// Requests work on a snapshot, so a swap never cuts off transfers in flight; the old
    /// pools close once their last request finishes.
    providers: RwLock<Arc<[Entry]>>,
    /// Every provider ever configured; the index is its id.
    known: Mutex<Vec<Known>>,
    missing: Missing,
    sink: Arc<OnceLock<BodySink>>,
    repairs: OnceLock<RepairLookup>,
    /// Rare (a miss followed by a hit), so a lock is fine.
    rescues: Mutex<HashMap<(u16, u16, trace::Outcome), u64>>,
    /// Background requests pass this before being counted; a [`Lease`] holds it shut.
    gate: Arc<tokio::sync::RwLock<()>>,
    /// The current [`Lease`]'s token; playback cancels it instead of waiting.
    preempt: Arc<Mutex<Option<CancellationToken>>>,
    /// Requests admitted and not yet finished.
    admitted: Arc<AtomicUsize>,
    /// Requests that never reached a provider (every one was skipped), by workload.
    skipped: [AtomicU64; Workload::ALL.len()],
    /// Hedge races since start: `[started, won]`.
    hedges: [AtomicU64; 2],
    /// Bodies served from a local repair since start.
    repairs_served: AtomicU64,
    /// Download budgets a [`Client::replace`] swapped out. Requests admitted under them can
    /// still hold their slots, which the current budget does not count.
    retired: Mutex<Vec<Weak<Downloads>>>,
    /// The shared window of import existence checks.
    checks: checks::Checks,
    /// Dedicated NNTP I/O runtime shared across all provider pools on this client.
    io_runtime: Option<Arc<IoRuntime>>,
}

/// Exclusive use of the providers for a diagnostic: background requests wait at
/// admission until it drops, and playback cancels [`token`](Self::token).
pub struct Lease {
    _gate: OwnedRwLockWriteGuard<()>,
    token: CancellationToken,
    preempt: Arc<Mutex<Option<CancellationToken>>>,
}

impl Lease {
    /// Cancelled when playback needs the providers.
    #[must_use]
    pub const fn token(&self) -> &CancellationToken {
        &self.token
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        *self.preempt.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Why a [`Client::diagnose`] could not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    /// Another lease or diagnostic holds the providers.
    Active,
    /// Playback started while the diagnostic waited for the pool to quiet down.
    Playback,
    /// The drain deadline passed with requests still running.
    Deadline,
    /// No provider with this key is configured.
    Unknown,
}

/// Production-worker use of one provider for a diagnostic: background requests wait at
/// admission until it drops, and playback cancels [`token`](Self::token). Unlike
/// [`Lease`], the production sockets stay open and the pool is lent to the caller, so
/// the diagnostic measures the same workers, shared limiter and recovery behavior as
/// playback.
pub struct Diagnostic {
    _gate: OwnedRwLockWriteGuard<()>,
    token: CancellationToken,
    preempt: Arc<Mutex<Option<CancellationToken>>>,
    snapshot: Arc<[Entry]>,
    index: usize,
}

impl Diagnostic {
    /// Cancelled when playback needs the providers.
    #[must_use]
    pub const fn token(&self) -> &CancellationToken {
        &self.token
    }

    /// The provider's production pool, borrowed from the guard's request snapshot; a
    /// settings swap never cuts off transfers in flight.
    #[must_use]
    pub fn pool(&self) -> &Pool {
        &self.snapshot[self.index].provider.pool
    }
}

impl Drop for Diagnostic {
    fn drop(&mut self) {
        *self.preempt.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

struct Known {
    key: String,
    name: String,
    stats: Arc<Stats>,
    /// Open sockets of this provider's replaced pools, shared by every generation.
    retired: Arc<Retired>,
}

struct Entry {
    provider: Provider,
    breaker: Arc<Breaker>,
    /// Playback-only soft demotion within the priority level; never excludes the provider.
    stall: Arc<StallGuard>,
    id: u16,
    stats: Arc<Stats>,
}

impl Entry {
    /// Request order: lower first. A provider whose recent outcomes of `workload` are
    /// all misses goes behind its healthy peers on the same priority level, so a
    /// workload stops paying a round trip to a provider that never serves it.
    fn preference(&self, workload: Workload) -> (u32, bool, bool, bool, bool, usize) {
        // A due probe goes first on its level, or a peer serving every request
        // keeps it from ever being sent. So does the probe after a refused login.
        let stream = workload == Workload::Stream;
        let stall_due = stream && self.stall.probe_due();
        let due = self.breaker.probe_due() || self.provider.pool.probe_due() || stall_due;
        (
            self.provider.priority,
            self.breaker.is_open() && !due,
            !due,
            // A provider that keeps stalling playback goes behind its healthy peers on the
            // same level, but stays ahead of lower levels as the 430 fallback.
            stream && self.stall.is_demoted() && !stall_due,
            self.stats.all_missing(workload),
            self.provider.pool.busy_permille(),
        )
    }
}

/// Why providers were left out of the walk. A transient skip outranks a spent quota,
/// because only the transient one leaves a miss or a corrupt copy inconclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Skipped {
    #[default]
    Nothing,
    /// Only quotas were spent: the user's limit, not a fault, so it never earns a forced
    /// pass and never makes another provider's answer inconclusive.
    Quota,
    /// A provider was skipped for a transient reason: an open circuit, a paused login, a
    /// proxy fault or no download slot.
    Transient,
}

impl Skipped {
    /// Whether a provider was skipped for a transient reason.
    const fn transient(self) -> bool {
        matches!(self, Self::Transient)
    }
}

/// The walk's boolean state.
#[derive(Default)]
struct Flags {
    /// Some attempt ended in a provider failure rather than an answer.
    failed: bool,
    /// Providers were left out of the walk, and why.
    skip: Skipped,
    /// A provider answered that it lacks the article, or it was remembered so.
    saw_miss: bool,
    /// A pool that [`Client::replace`] retired turned the request away.
    retired: bool,
}

impl Flags {
    /// Records a transient skip, which outranks a spent quota.
    fn skip_transient(&mut self) {
        self.skip = Skipped::Transient;
    }

    /// Records a spent quota, which a recorded transient skip outranks.
    fn skip_quota(&mut self) {
        if matches!(self.skip, Skipped::Nothing) {
            self.skip = Skipped::Quota;
        }
    }
}

/// One request's walk over the providers, shared by the sequential attempts and the
/// parallel probes.
struct Walk<'a> {
    /// Backbones whose stored copy is missing or corrupt.
    missed: Vec<&'a str>,
    /// Backbones skipped for a quota, under [`Tag::strict_quota`] only. A sibling's
    /// answer covers its backbone. A provider without a backbone stands alone.
    unchecked_quotas: Vec<Option<&'a str>>,
    /// The first provider that missed or failed, for rescue counts.
    first_miss: Option<(u16, trace::Outcome)>,
    /// The last provider error, with its stats.
    last_error: Option<(Error, &'a Arc<Stats>)>,
    /// Copies posted somewhere other than the caller expects, merged across providers.
    placed: Option<(Box<Placement>, &'a Arc<Stats>)>,
    flags: Flags,
    /// Any provider was asked; reset for each forced pass.
    attempted: bool,
}

impl<'a> Walk<'a> {
    /// Records a spent quota; a strict request remembers the backbone it left
    /// unchecked, so a sibling's miss cannot settle the id for it.
    fn skip_quota(&mut self, base: &Tag, backbone: Option<&'a str>) {
        self.flags.skip_quota();
        if base.strict_quota {
            self.unchecked_quotas.push(backbone);
        }
    }
}

/// What one provider attempt means for the walk.
enum Walked {
    /// The request is answered; the walk stops.
    Answered(Option<Body>),
    /// Keep walking the remaining providers.
    Next,
    /// The run's download budget cannot cover another transfer: the walk stops without
    /// blaming the article or a provider.
    Spent,
}

/// How one walk over a snapshot of the providers ended.
enum Round {
    /// The request's answer.
    Done(Result<Option<Body>, Error>),
    /// A pool that was replaced turned the request away: walk the current providers.
    Replaced,
}

/// How long [`Client::warm_after_retire`] waits for replaced sockets to close.
const RETIRE_WAIT: Duration = Duration::from_secs(30);

/// Settings saves one request follows to the current providers before it gives up.
const MAX_MOVES: usize = 16;

/// What one parallel STAT probe answered.
enum Probed {
    /// The provider has the article.
    Have,
    /// A reply other than "has it", folded into the walk like a sequential attempt.
    Reply {
        outcome: Outcome,
        error: Option<Error>,
    },
    /// The provider is remembered to lack the article; no request was sent.
    KnownMissing,
    /// No breaker admission or no download slot in time; nothing recorded.
    Skipped,
    /// The provider's quota ran out before the probe reached it; nothing recorded.
    Quota,
    /// The provider's pool was replaced by a settings save; nothing recorded.
    Retired,
}

/// One fetch's reply as the walk reads it.
enum Classified {
    Answered(Option<Body>),
    Failed(Outcome, Option<Error>),
}

fn classify(result: Result<Option<Body>, Failure>) -> Classified {
    match result {
        Ok(body) => Classified::Answered(body),
        Err(Failure::Request(Error::NotFound)) => Classified::Failed(Outcome::Miss, None),
        Err(Failure::Request(error)) if error.is_bad_copy() => {
            Classified::Failed(Outcome::Miss, Some(error))
        }
        Err(
            Failure::Connect(error) | Failure::Request(error @ Error::Status { code: 502, .. }),
        ) => Classified::Failed(Outcome::Fatal, Some(error)),
        // A waiting provider says nothing about the provider; callers intercept it before
        // classifying, so it is unreachable in practice.
        Err(Failure::Request(error) | Failure::Paused(error)) => {
            Classified::Failed(Outcome::Failure, Some(error))
        }
    }
}

/// One future driven by [`gather`], with its output slot.
type GatherSlot<F> = (Pin<Box<F>>, Option<<F as Future>::Output>);

/// Drives every future to completion concurrently, returning the outputs in order.
async fn gather<F: Future>(futures: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut slots: Vec<GatherSlot<F>> = futures
        .into_iter()
        .map(|future| (Box::pin(future), None))
        .collect();
    poll_fn(|cx| {
        let mut all_ready = true;
        for (future, output) in &mut slots {
            if output.is_some() {
                continue;
            }
            match future.as_mut().poll(cx) {
                Poll::Ready(value) => *output = Some(value),
                Poll::Pending => all_ready = false,
            }
        }
        if all_ready {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    slots
        .into_iter()
        .map(|(_, output)| output.expect("every future was polled to completion"))
        .collect()
}

impl Client {
    /// Without providers, articles with no repair fail with [`Error::Unavailable`].
    pub fn new(providers: impl IntoIterator<Item = Provider>) -> Self {
        Self::with_io_runtime(providers, None)
    }

    /// Builds a client whose provider pools default to `io_runtime` for NNTP socket I/O
    /// when provided. Pools already bound via [`Pool::with_io_runtime`] keep their
    /// explicit runtime.
    pub fn with_io_runtime(
        providers: impl IntoIterator<Item = Provider>,
        io_runtime: Option<Arc<IoRuntime>>,
    ) -> Self {
        let client = Self {
            providers: RwLock::new(Arc::new([])),
            known: Mutex::default(),
            missing: Missing::default(),
            sink: Arc::default(),
            repairs: OnceLock::new(),
            rescues: Mutex::default(),
            gate: Arc::default(),
            preempt: Arc::default(),
            admitted: Arc::default(),
            skipped: std::array::from_fn(|_| AtomicU64::new(0)),
            hedges: std::array::from_fn(|_| AtomicU64::new(0)),
            repairs_served: AtomicU64::new(0),
            retired: Mutex::default(),
            checks: checks::Checks::default(),
            io_runtime,
        };
        client.replace(providers);
        client
    }

    /// Live utilization and sharding metrics for the dedicated NNTP I/O runtime, if enabled.
    #[must_use]
    pub fn io_runtime_stats(&self) -> Option<IoRuntimeStats> {
        self.io_runtime.as_ref().map(|io| io.stats())
    }

    /// Switches every new request to `providers`, with fresh circuit breakers. The pools it
    /// replaces are retired: their sockets close once their requests are answered, and the
    /// new pools leave room for them under each provider's connection limit.
    pub fn replace(&self, providers: impl IntoIterator<Item = Provider>) {
        let next = {
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            providers
                .into_iter()
                .map(|mut provider| {
                    let index = known
                        .iter()
                        .position(|k| k.key == provider.key)
                        .unwrap_or_else(|| {
                            known.push(Known {
                                key: provider.key.clone(),
                                name: String::new(),
                                stats: Arc::default(),
                                retired: Arc::default(),
                            });
                            known.len() - 1
                        });
                    known[index].name.clone_from(&provider.name);
                    provider.pool.set_stats(Arc::clone(&known[index].stats));
                    provider
                        .pool
                        .share_retired(Arc::clone(&known[index].retired));
                    if let Some(io) = &self.io_runtime {
                        provider.pool.set_io_runtime(Arc::clone(io));
                    }
                    Entry {
                        stats: Arc::clone(&known[index].stats),
                        id: u16::try_from(index).unwrap_or(u16::MAX),
                        provider,
                        breaker: Arc::new(Breaker::new()),
                        stall: Arc::new(StallGuard::new()),
                    }
                })
                .collect::<Arc<[Entry]>>()
        };
        let previous = std::mem::replace(
            &mut *self
                .providers
                .write()
                .unwrap_or_else(PoisonError::into_inner),
            Arc::clone(&next),
        );
        // The sockets of the replaced pools close as their requests finish, and count
        // against each provider's limit until they have. A request still on the old
        // snapshot moves to the new one instead of failing (see `request`).
        for entry in previous.iter() {
            entry.provider.pool.retire();
        }
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        for old in previous.iter().map(|e| e.provider.pool.downloads()) {
            let kept = next
                .iter()
                .any(|e| Arc::ptr_eq(e.provider.pool.downloads(), old));
            let known = retired.iter().any(|r| r.as_ptr() == Arc::as_ptr(old));
            if !kept && !known {
                retired.push(Arc::downgrade(old));
            }
        }
        // `total_permits` takes this lock.
        drop(retired);
        self.refresh_checks();
    }

    /// Connections the first priority level can use now: each pool's effective limit,
    /// without the pools that spent their quota or cannot connect. What an import's
    /// existence checks spread over.
    fn level_connections(&self) -> usize {
        let providers = self.snapshot();
        let Some(level) = providers.iter().map(|e| e.provider.priority).min() else {
            return 0;
        };
        providers
            .iter()
            .filter(|e| e.provider.priority == level)
            .filter(|e| !e.provider.pool.exhausted() && !e.provider.pool.blocked())
            .map(|e| e.provider.pool.effective_limit())
            .sum()
    }

    /// Sets the [`BodySink`]; only the first call takes effect.
    pub fn set_sink(&self, sink: BodySink) {
        let _ = self.sink.set(sink);
    }

    /// Install the verified, committed repair source once, below every delivery method.
    pub fn set_repairs(&self, lookup: RepairLookup) {
        let _ = self.repairs.set(lookup);
    }

    pub fn has_repair_lookup(&self) -> bool {
        self.repairs.get().is_some()
    }

    /// Whether callers must check repairs before bypassing this client with cached/filler bytes.
    pub fn may_repair(&self, key: RepairKey<'_>) -> bool {
        self.repairs.get().and_then(|lookup| lookup(key)).is_some()
    }

    /// Local bytes only. No provider, download permit, provider stats, or body sink.
    pub async fn repaired(&self, id: &str, expect: Option<Expect>) -> Result<Option<Body>, Error> {
        if id.is_empty() {
            return Ok(None);
        }
        let Some(read) = self
            .repairs
            .get()
            .and_then(|lookup| lookup(RepairKey::Article(id)))
        else {
            return Ok(None);
        };
        validate_message_id(id)?;
        let body = read.await?;
        if let Some(body) = &body
            && (body.data.is_empty()
                || body.data.len() > crate::MAX_DECODED_LEN
                || body
                    .offset
                    .checked_add(body.data.len() as u64)
                    .is_none_or(|end| end > body.file_size)
                || expect.is_some_and(|expect| !expect.admits_body(body)))
        {
            return Err(Error::Repair(
                "posted range differs from the requested article",
            ));
        }
        Ok(body)
    }

    pub async fn repaired_omitted(&self, key: &Omitted) -> Result<Option<Body>, Error> {
        if key.generation < 0
            || key.range.is_empty()
            || key.range.end > key.file_length
            || key.range.len() > crate::MAX_DECODED_LEN as u64
        {
            return Err(Error::Repair("invalid omitted article identity"));
        }
        let Some(read) = self
            .repairs
            .get()
            .and_then(|lookup| lookup(RepairKey::Omitted(key)))
        else {
            return Ok(None);
        };
        let body = read.await?;
        if let Some(body) = &body
            && (body.offset != key.range.start
                || body.data.len() as u64 != key.range.len()
                || body.file_size != key.file_length)
        {
            return Err(Error::Repair(
                "posted range differs from the omitted article",
            ));
        }
        Ok(body)
    }

    /// Requests that skipped a provider because it recently lacked the article.
    #[must_use]
    pub fn missing_hits(&self) -> u64 {
        self.missing.hits()
    }

    /// Requests that never reached a provider because every one was skipped (an open
    /// circuit or a used-up quota), indexed like [`Workload::ALL`], since start.
    #[must_use]
    pub fn skipped_requests(&self) -> [u64; Workload::ALL.len()] {
        self.skipped
            .each_ref()
            .map(|count| count.load(Ordering::Relaxed))
    }

    /// Notes a hedge race: `won` when the hedge beat the original fetch.
    pub fn note_hedge(&self, won: bool) {
        self.hedges[usize::from(won)].fetch_add(1, Ordering::Relaxed);
    }

    /// Notes that a hedge on another provider beat a fetch stalled on `provider`. The
    /// rescue counts towards that provider's circuit only while another provider could
    /// take its place: with no other source, opening the circuit would help nothing.
    /// Repeated rescues open the circuit like repeated failures do; the cooldown and
    /// probe ladder close it again.
    pub fn note_hedge_rescue(&self, provider: u16) {
        let providers = self.snapshot();
        let Some(entry) = providers.iter().find(|e| e.id == provider) else {
            return;
        };
        entry.stats.hedge_rescued();
        let another = providers.iter().any(|other| {
            other.id != provider
                && !other.provider.pool.exhausted()
                && !other.provider.pool.blocked()
                && !other.breaker.is_open()
        });
        if another && entry.breaker.stall() {
            entry.stats.tripped();
        }
    }

    /// Notes a body served from a local repair.
    pub fn note_repair_served(&self) {
        self.repairs_served.fetch_add(1, Ordering::Relaxed);
    }

    /// Hedge races since start: `(started, won)`.
    #[must_use]
    pub fn hedges(&self) -> (u64, u64) {
        (
            self.hedges[0].load(Ordering::Relaxed),
            self.hedges[1].load(Ordering::Relaxed),
        )
    }

    /// Bodies served from local repairs since start.
    #[must_use]
    pub fn repairs_served(&self) -> u64 {
        self.repairs_served.load(Ordering::Relaxed)
    }

    /// Display names by provider id, including providers no longer configured.
    #[must_use]
    pub fn provider_names(&self) -> Vec<String> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.iter().map(|k| k.name.clone()).collect()
    }

    /// Counters since start for every configured provider.
    #[must_use]
    pub fn stats(&self) -> Vec<ProviderStats> {
        self.snapshot()
            .iter()
            .map(|e| {
                let (connect_failures, trips, workloads) = e.stats.snapshot();
                let pool = &e.provider.pool;
                let (open, idle) = pool.connections();
                let (connections, connecting) = pool.links();
                let (connected, connect_error) = pool.connect_status();
                ProviderStats {
                    id: e.id,
                    key: e.provider.key.clone(),
                    name: e.provider.name.clone(),
                    priority: e.provider.priority,
                    live: pool.live(),
                    busy: pool.busy(),
                    active: open.saturating_sub(idle),
                    max_connections: pool.max_connections(),
                    pipeline_depth: pool.pipeline_depth(),
                    connections,
                    connecting,
                    connect_failures,
                    trips,
                    hedge_rescued: e.stats.hedge_rescues(),
                    open_for: e.breaker.open_for(),
                    connected,
                    connect_error,
                    paused: pool.paused(),
                    workloads,
                }
            })
            .collect()
    }

    /// The counters this key collected since start, even while no pool runs for it: a
    /// disabled provider keeps them and finds them again when it is enabled again.
    #[must_use]
    pub fn stored_stats(&self, key: &str) -> Option<Vec<WorkloadStats>> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let found = known.iter().find(|k| k.key == key);
        let workloads = found.map(|entry| entry.stats.snapshot().2.to_vec());
        drop(known);
        workloads
    }

    /// Segments a later provider served after an earlier one missed or failed, since
    /// start.
    #[must_use]
    pub fn rescues(&self) -> Vec<Rescue> {
        let rescues = self.rescues.lock().unwrap_or_else(PoisonError::into_inner);
        rescues
            .iter()
            .map(|(&(from, to, reason), &count)| Rescue {
                from,
                to,
                reason,
                count,
            })
            .collect()
    }

    /// Global download permits not in use; `None` without providers.
    #[must_use]
    pub fn free_permits(&self) -> Option<usize> {
        self.snapshot()
            .first()
            .map(|e| e.provider.pool.free_permits())
    }

    /// Global download permits in all. `None` without providers, and while requests
    /// admitted before a [`Client::replace`] still hold slots of the replaced budget:
    /// those slots count against neither budget, so held and total do not compare.
    #[must_use]
    pub fn total_permits(&self) -> Option<usize> {
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.retain(|r| {
            r.upgrade()
                .is_some_and(|d| d.available_permits() < d.total_permits())
        });
        if !retired.is_empty() {
            return None;
        }
        drop(retired);
        self.snapshot()
            .first()
            .map(|e| e.provider.pool.total_permits())
    }

    /// Open connections across providers, and how many have no request on them.
    #[must_use]
    pub fn connections(&self) -> (usize, usize) {
        self.snapshot()
            .iter()
            .map(|e| e.provider.pool.connections())
            .fold((0, 0), |(open, idle), (o, i)| (open + o, idle + i))
    }

    /// Whether the provider a request would try first has room for a [`hedge`](Self::hedge)
    /// of `size` bytes right now: a permit and an idle or new connection. A snapshot, not
    /// a reservation, and no promise that the provider has the article. With `avoid`, the
    /// provider that stalls the fetch being duplicated is left out of the first choice,
    /// as [`provider_hedge`](Self::provider_hedge) leaves it out of the walk.
    #[must_use]
    pub fn can_hedge(&self, size: u32, avoid: Option<u16>) -> bool {
        self.can_hedge_for(None, size, avoid)
    }

    /// Like [`can_hedge`](Self::can_hedge), for the article `message_id` when it is known:
    /// a provider (or backbone) already known to lack that article is left out, since the
    /// hedge would skip it too. The provider chosen is the one the hedge would ask first:
    /// within a priority level one with an idle or new connection comes before one that
    /// would make the race wait, then another backbone before the same one.
    #[must_use]
    pub fn can_hedge_for(&self, message_id: Option<&str>, size: u32, avoid: Option<u16>) -> bool {
        let providers = self.snapshot();
        let avoided = avoid.and_then(|id| providers.iter().find(|e| e.id == id));
        providers
            .iter()
            .filter(|entry| {
                !entry.provider.pool.exhausted()
                    && !entry.provider.pool.blocked()
                    && (!entry.breaker.is_open() || entry.breaker.probe_due())
                    && message_id.is_none_or(|id| !self.known_missing(entry, id))
            })
            .min_by_key(|entry| {
                (
                    entry.provider.priority,
                    !entry.provider.pool.hedge_ready(),
                    diversion(entry, avoided),
                    entry.preference(Workload::Stream),
                )
            })
            .is_some_and(|entry| entry.provider.pool.can_hedge(size))
    }

    /// Whether the miss cache says `entry`, or its backbone, lacks `message_id`. Counts no
    /// hit: it predicts what a request would do and does not answer one.
    fn known_missing(&self, entry: &Entry, message_id: &str) -> bool {
        let group = entry
            .provider
            .backbone
            .as_deref()
            .unwrap_or(&entry.provider.key);
        self.missing.peek(group, message_id)
    }

    /// Connection limit of the first priority level.
    #[must_use]
    pub fn max_connections(&self) -> usize {
        let providers = self.snapshot();
        let level = providers.iter().map(|e| e.provider.priority).min();
        providers
            .iter()
            .filter(|e| Some(e.provider.priority) == level)
            .map(|e| e.provider.pool.max_connections())
            .sum()
    }

    fn snapshot(&self) -> Arc<[Entry]> {
        Arc::clone(
            &self
                .providers
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Opens up to `connections` across the first healthy level, split by connection
    /// limits, so a stream's first reads skip the handshakes.
    pub async fn prewarm(&self, connections: usize) {
        self.cancel_lease();
        let providers = self.snapshot();
        let healthy = || {
            providers.iter().filter(|e| {
                !e.breaker.is_open() && !e.provider.pool.exhausted() && !e.provider.pool.blocked()
            })
        };
        let Some(level) = healthy().map(|e| e.provider.priority).min() else {
            return;
        };
        let pools: Vec<_> = healthy()
            .filter(|e| e.provider.priority == level)
            .map(|e| &e.provider.pool)
            .collect();
        let total: usize = pools.iter().map(|p| p.max_connections()).sum();
        join_all(
            pools
                .iter()
                .map(|p| p.prewarm((connections * p.max_connections()).div_ceil(total.max(1)))),
        )
        .await;
    }

    /// Tops each pool up to its warm floor, skipping open circuits and used-up quotas.
    /// Does nothing while a [`Lease`] is held, and a lease waits for it to finish.
    /// Failed opens are left to the pool's connect backoff, not the circuit breaker.
    pub async fn warm(&self) {
        let Ok(_open) = self.gate.try_read() else {
            return;
        };
        let providers = self.snapshot();
        join_all(
            providers
                .iter()
                .filter(|e| {
                    e.provider.pool.min_connections() > 0
                        && !e.breaker.is_open()
                        && !e.provider.pool.exhausted()
                        && !e.provider.pool.blocked()
                })
                .map(|e| e.provider.pool.prewarm(e.provider.pool.min_connections())),
        )
        .await;
    }

    /// [`warm`](Self::warm) after a [`replace`](Self::replace): tops the new pools up with
    /// the room the limits leave now, waits (up to [`RETIRE_WAIT`]) until the sockets of
    /// the replaced pools have closed, then tops them up again.
    pub async fn warm_after_retire(&self) {
        self.warm().await;
        let deadline = Instant::now() + RETIRE_WAIT;
        while Instant::now() < deadline {
            let providers = self.snapshot();
            if providers
                .iter()
                .all(|e| e.provider.pool.retired_open() == 0)
            {
                self.warm().await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.warm().await;
    }

    /// Tries a login to the provider with settings id `key` now, ending its pause when
    /// it works, and closes its circuit once a connection is open. Shares a login
    /// already being tried. Refused while a [`Lease`] is held, as the login could take
    /// a connection the diagnostic counts on. `None` when no provider in use has that id.
    pub async fn retry(&self, key: &str) -> Option<Result<(), Arc<str>>> {
        let providers = self.snapshot();
        let entry = providers.iter().find(|e| e.provider.key == key)?;
        let Ok(_open) = self.gate.try_read() else {
            return Some(Err(
                "A speed test or tuning run is using the providers; try again when it ends.".into(),
            ));
        };
        let result = entry.provider.pool.retry().await;
        if result.is_ok() {
            entry.breaker.reset();
            entry.stall.reset();
        }
        Some(result)
    }

    /// Stops provider pools from accepting work. Waits up to `wait` for handshakes
    /// and sockets to close; a handshake finishing later cannot publish a worker.
    pub async fn close(&self, wait: Duration) {
        let providers = self.snapshot();
        for entry in providers.iter() {
            entry.provider.pool.close();
        }
        let deadline = Instant::now() + wait;
        while providers.iter().any(|e| e.provider.pool.occupied() > 0) && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Fetches and decodes one body (message-id without angle brackets); `probe` traces
    /// each provider attempt.
    ///
    /// [`Error::NotFound`] only when every eligible provider (or a backbone sibling)
    /// answered that it lacks the article, or the id is empty (an article the NZB never
    /// listed); otherwise the last provider error, [`Error::Unavailable`] when a provider
    /// was skipped for a transient reason (open circuit, paused login, proxy fault or
    /// slot timeout), or [`Error::QuotaExhausted`] when every provider that could still
    /// have the article has used up its download quota. A final corrupt copy becomes
    /// [`Error::Unavailable`] when another provider was transiently skipped or failed.
    pub async fn body(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
    ) -> Result<Body, Error> {
        self.body_with(message_id, workload, probe, None, None)
            .await
    }

    /// [`body`](Self::body) for a one-time import that sizes a file from its articles: one
    /// without `=ybegin size=` counts as corrupt and the next provider is tried.
    pub async fn sized_body(&self, message_id: &str) -> Result<Body, Error> {
        let tag = Tag {
            workload: Workload::Queue,
            needs_size: true,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.body_tagged(&message_id, tag).await
    }

    /// Fetch a one-time import probe. Leave the file retryable if a quota kept
    /// a possible copy unchecked, even when a different backbone returned 430.
    /// Like [`sized_body`](Self::sized_body), it needs the posted file size.
    pub async fn migration_body(&self, message_id: &str) -> Result<Body, Error> {
        let tag = Tag {
            workload: Workload::Queue,
            strict_quota: true,
            needs_size: true,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        match self.body_tagged(&message_id, tag).await {
            Err(Error::PartialQuota(_)) => Err(Error::QuotaExhausted),
            result => result,
        }
    }

    /// [`body`](Self::body), sending decoded bytes to `progress` as they arrive once it is
    /// wanted. With `expect` (where the caller's layout puts the article), a provider
    /// serving a copy posted elsewhere counts as corrupt and the next provider is tried.
    /// When no provider has a fitting copy the error is [`Error::Placement`], unless a
    /// provider was skipped or failed.
    pub async fn body_with(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
        progress: Option<&Progress>,
        expect: Option<Expect>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            workload,
            probe: probe.cloned(),
            progress: progress.cloned(),
            expect,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.body_tagged(&message_id, tag).await
    }

    /// [`provider_body_with`](Self::provider_body_with) charging every transfer, retries
    /// and other providers included, to `run` when given. Once `run` cannot cover another
    /// transfer the request ends with [`Error::BudgetSpent`]: no further provider is
    /// tried, and no miss or provider failure is recorded for it.
    pub async fn provider_body_within(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
        run: Option<&Arc<RunBudget>>,
    ) -> Result<Body, Error> {
        self.provider_body_placed_within(message_id, workload, probe, run, None)
            .await
    }

    /// Keep the transfer budget across providers when a repaired layout requires
    /// a particular copy of a message ID. Repair places and proves articles by their posted
    /// file size, so one without it counts as corrupt.
    pub async fn provider_body_placed_within(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
        run: Option<&Arc<RunBudget>>,
        expect: Option<Expect>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            expect,
            workload,
            probe: probe.cloned(),
            run: run.cloned(),
            needs_size: true,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.provider_body_tagged(&message_id, tag).await
    }

    /// [`provider_body_placed_within`](Self::provider_body_placed_within) for a PAR2 repair
    /// that reads an article again. A miss or corrupt copy is evidence of new damage here,
    /// so it comes back as [`Error::PartialQuota`] while a provider skipped for its quota
    /// may still hold the article. An answer from the same backbone covers that provider.
    pub async fn repair_body(
        &self,
        message_id: &str,
        probe: Option<&Probe>,
        run: Option<&Arc<RunBudget>>,
        expect: Option<Expect>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            workload: Workload::Health,
            probe: probe.cloned(),
            run: run.cloned(),
            expect,
            strict_quota: true,
            needs_size: true,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.provider_body_tagged(&message_id, tag).await
    }

    /// Scan queue articles without filling the playback cache. The initial read
    /// includes committed repairs. A subsequent placement probe (`expect` set)
    /// asks providers alone, since the local copy's range is already known.
    pub async fn scan_body(
        &self,
        message_id: &str,
        workload: Workload,
        probe: &Probe,
        expect: Option<Expect>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            workload,
            probe: Some(probe.clone()),
            expect,
            cache: CachePolicy::SkipBody,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        if expect.is_some() {
            self.provider_body_tagged(&message_id, tag).await
        } else {
            self.body_tagged(&message_id, tag).await
        }
    }

    /// Provider-only BODY after a caller has checked repairs, or for diagnostics.
    pub async fn provider_body_with(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
        progress: Option<&Progress>,
        expect: Option<Expect>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            workload,
            probe: probe.cloned(),
            progress: progress.cloned(),
            expect,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.provider_body_tagged(&message_id, tag).await
    }

    /// [`body_with`](Self::body_with) reading only the article's yEnc header: `data` is
    /// empty and `announced` carries the announced part length. For measuring multi-part
    /// files without downloading every body. A provider's miss is not remembered.
    pub async fn body_head(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
        begin: Option<u64>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            workload,
            probe: probe.cloned(),
            begin,
            cache: CachePolicy::SkipMiss,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.request(Command::Head, &message_id, tag)
            .await?
            .ok_or(Error::Protocol)
    }

    /// [`body_with`](Self::body_with) for a dry run: a provider's miss is not remembered,
    /// so later requests still ask that provider. Misses remembered earlier are skipped
    /// as usual.
    pub async fn body_unremembered(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
        expect: Option<Expect>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            workload,
            probe: probe.cloned(),
            expect,
            cache: CachePolicy::SkipMiss,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.body_tagged(&message_id, tag).await
    }

    /// A playback body racing a slow fetch of the same article: waits for an idle
    /// connection rather than pipeline behind another request. `avoid` is the provider
    /// that fetch is on, asked last so the race is a second source and not a second
    /// request to the same one.
    pub async fn hedge(
        &self,
        message_id: &str,
        probe: Option<&Probe>,
        expect: Option<Expect>,
        avoid: Option<u16>,
    ) -> Result<Body, Error> {
        let local = match self.repaired(message_id, expect).await {
            Ok(Some(body)) => {
                self.note_repair_served();
                return Ok(body);
            }
            Ok(None) => None,
            Err(error) => Some(error),
        };
        // A damaged local repair must not hide a provider's copy; report it if none has one.
        self.provider_hedge(message_id, probe, expect, avoid)
            .await
            .map_err(|error| local.unwrap_or(error))
    }

    /// Race a provider read after the caller has checked and validated repairs. `avoid`
    /// is asked last, so the duplicate starts on another provider or backbone.
    pub async fn provider_hedge(
        &self,
        message_id: &str,
        probe: Option<&Probe>,
        expect: Option<Expect>,
        avoid: Option<u16>,
    ) -> Result<Body, Error> {
        let tag = Tag {
            probe: probe.cloned(),
            expect,
            fresh: true,
            avoid,
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.provider_body_tagged(&message_id, tag).await
    }

    async fn body_tagged(&self, message_id: &Arc<str>, tag: Tag) -> Result<Body, Error> {
        // During import the layout is still a guess. A valid repair at another range is
        // placement evidence if no provider can match it.
        let requested = tag.expect.filter(|_| tag.workload != Workload::Queue);
        let local = match self.repaired(message_id, requested).await {
            Ok(Some(body)) if tag.expect.is_some_and(|e| !e.admits_body(&body)) => {
                let mut local = Placement {
                    offset: body.offset,
                    len: body.announced,
                    decoded: Some(body.data.len() as u64),
                    file_size: body.file_size,
                    part: body.part,
                    total: body.total,
                    provider: 0,
                    providers: 0,
                    agree: true,
                };
                return self.provider_body_tagged(message_id, tag).await.map_err(
                    |error| match error {
                        Error::Placement(mut p) => {
                            // The framer rejects a wrong offset before decoding. In that
                            // case only the posted headers can be compared.
                            if p.decoded.is_none() {
                                local.decoded = None;
                            }
                            p.agree &= same_place(&p, &local);
                            Error::Placement(p)
                        }
                        Error::NotFound => Error::Placement(Box::new(local)),
                        e if e.is_bad_copy() => Error::Placement(Box::new(local)),
                        e => e,
                    },
                );
            }
            Ok(Some(body)) => {
                self.note_repair_served();
                return Ok(body);
            }
            Ok(None) => None,
            Err(error) => Some(error),
        };
        // A damaged local repair must not hide a provider's copy. Playback reports the
        // damage if none has one; imports and health checks take the providers' answer,
        // because a lost repair file never comes back.
        let playback = tag.workload == Workload::Stream;
        self.provider_body_tagged(message_id, tag)
            .await
            .map_err(|error| match local {
                Some(Error::DamagedRepair(_)) if !playback => error,
                other => other.unwrap_or(error),
            })
    }

    async fn provider_body_tagged(&self, message_id: &Arc<str>, tag: Tag) -> Result<Body, Error> {
        let workload = tag.workload;
        let cache = tag.cache;
        let body = self
            .request(Command::Body, message_id, tag)
            .await?
            .ok_or(Error::Protocol)?;
        if cache != CachePolicy::SkipBody
            && let Some(sink) = self.sink.get()
        {
            sink(message_id, workload, &body, false);
        }
        Ok(body)
    }

    /// Whether a verified repair or a provider can serve the article.
    /// [`provider_stat`](Self::provider_stat) checks providers alone.
    pub async fn stat(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
    ) -> Result<(), Error> {
        match self.repaired(message_id, None).await {
            Ok(Some(_)) => return Ok(()),
            Err(Error::DamagedRepair(_)) if workload != Workload::Stream => {}
            // A storage outage is no verdict: a provider may still answer, and its miss
            // must not stand in for the repair that could not be read.
            Err(Error::RepairUnavailable) => {
                return self
                    .provider_stat(message_id, workload, probe)
                    .await
                    .map_err(|_| Error::RepairUnavailable);
            }
            Err(error) => return Err(error),
            Ok(None) => {}
        }
        self.provider_stat(message_id, workload, probe).await
    }

    /// Provider availability only, for diagnostics that must not count local repairs.
    pub async fn provider_stat(
        &self,
        message_id: &str,
        workload: Workload,
        probe: Option<&Probe>,
    ) -> Result<(), Error> {
        let tag = Tag {
            workload,
            probe: probe.cloned(),
            ..Tag::UNTRACKED
        };
        let message_id = Arc::<str>::from(message_id);
        self.request(Command::Stat, &message_id, tag)
            .await
            .map(drop)
    }

    /// Takes a [`Lease`] once every admitted request has finished and closes the idle
    /// connections of provider `close`, so a diagnostic can open its own within the
    /// provider's limit. `None` if work is still running after `drain` or playback
    /// started meanwhile.
    pub async fn exclusive(&self, close: &str, drain: Duration) -> Option<Lease> {
        self.exclusive_inner(Some(close), drain).await
    }

    pub async fn exclusive_all(&self, drain: Duration) -> Option<Lease> {
        self.exclusive_inner(None, drain).await
    }

    async fn exclusive_inner(&self, close: Option<&str>, drain: Duration) -> Option<Lease> {
        let gate = Arc::clone(&self.gate).write_owned().await;
        let token = CancellationToken::new();
        *self.preempt.lock().unwrap_or_else(PoisonError::into_inner) = Some(token.clone());
        let lease = Lease {
            _gate: gate,
            token,
            preempt: Arc::clone(&self.preempt),
        };
        let deadline = Instant::now() + drain;
        let providers = self.snapshot();
        while self.admitted.load(Ordering::SeqCst) > 0
            || providers.iter().any(|e| e.provider.pool.busy() > 0)
        {
            if lease.token.is_cancelled() || Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let selected: Vec<_> = providers
            .iter()
            .filter(|entry| close.is_none_or(|key| entry.provider.key == key))
            .collect();
        // Sockets of pools a settings save replaced still count against the provider.
        let holding = |entry: &&Entry| {
            entry.provider.pool.occupied() + entry.provider.pool.retired_open() > 0
        };
        while selected.iter().any(holding) && Instant::now() < deadline {
            if lease.token.is_cancelled() {
                return None;
            }
            for entry in &selected {
                entry.provider.pool.close_idle();
            }
            if !selected.iter().any(holding) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if selected.iter().any(holding) || lease.token.is_cancelled() {
            return None;
        }
        Some(lease)
    }

    /// Lends one provider's production pool to a diagnostic, waiting up to `drain` for
    /// admitted requests and the pool's own transfers to finish. Unlike [`Lease`], the
    /// production sockets stay open and the pool is lent to the caller, so the
    /// diagnostic measures the same workers, shared limiter and recovery behavior as
    /// playback. Background requests wait at the gate until the returned [`Diagnostic`]
    /// drops; playback cancels its [`token`](Diagnostic::token) instead of waiting.
    pub async fn diagnose(&self, close: &str, drain: Duration) -> Result<Diagnostic, Busy> {
        if self
            .preempt
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
        {
            return Err(Busy::Active);
        }
        let gate = Arc::clone(&self.gate).write_owned().await;
        let token = CancellationToken::new();
        *self.preempt.lock().unwrap_or_else(PoisonError::into_inner) = Some(token.clone());
        match self.diagnose_inner(close, drain, &token).await {
            Ok((snapshot, index)) => Ok(Diagnostic {
                _gate: gate,
                token,
                preempt: Arc::clone(&self.preempt),
                snapshot,
                index,
            }),
            Err(busy) => {
                *self.preempt.lock().unwrap_or_else(PoisonError::into_inner) = None;
                Err(busy)
            }
        }
    }

    async fn diagnose_inner(
        &self,
        close: &str,
        drain: Duration,
        token: &CancellationToken,
    ) -> Result<(Arc<[Entry]>, usize), Busy> {
        let locate = |snapshot: &Arc<[Entry]>| {
            snapshot
                .iter()
                .position(|entry| entry.provider.key == close)
                .ok_or(Busy::Unknown)
        };
        let deadline = Instant::now() + drain;
        let snapshot = self.snapshot();
        let index = locate(&snapshot)?;
        while self.admitted.load(Ordering::SeqCst) > 0 || snapshot[index].provider.pool.busy() > 0 {
            if token.is_cancelled() {
                return Err(Busy::Playback);
            }
            if Instant::now() >= deadline {
                return Err(Busy::Deadline);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // A settings swap may have replaced the pool while waiting; lend the current one.
        let snapshot = self.snapshot();
        let index = locate(&snapshot)?;
        if token.is_cancelled() {
            return Err(Busy::Playback);
        }
        Ok((snapshot, index))
    }

    fn cancel_lease(&self) {
        if let Some(token) = &*self.preempt.lock().unwrap_or_else(PoisonError::into_inner) {
            token.cancel();
        }
    }

    /// Playback preempts a [`Lease`]; other work waits for it.
    async fn admit(&self, workload: Workload) -> Load {
        if workload == Workload::Stream {
            self.cancel_lease();
            return Load::acquire(&self.admitted);
        }
        // Counted before the gate opens again, so a lease sees it.
        let _open = self.gate.read().await;
        Load::acquire(&self.admitted)
    }

    async fn request(
        &self,
        command: Command,
        message_id: &Arc<str>,
        base: Tag,
    ) -> Result<Option<Body>, Error> {
        if message_id.is_empty() {
            return Err(Error::NotFound);
        }
        validate_message_id(message_id)?;
        let workload = base.workload;
        let _admitted = self.admit(workload).await;
        let mut moved = 0;
        loop {
            let providers = self.snapshot();
            match self
                .walk_providers(&providers, command, message_id, &base)
                .await
            {
                Round::Done(result) => return result,
                Round::Replaced if moved < MAX_MOVES => moved += 1,
                Round::Replaced => return Err(Error::Unavailable),
            }
        }
    }

    /// One walk over `providers`, a snapshot taken for this request.
    #[allow(clippy::significant_drop_tightening)] // False positive: `order` holds only references.
    async fn walk_providers(
        &self,
        providers: &Arc<[Entry]>,
        command: Command,
        message_id: &Arc<str>,
        base: &Tag,
    ) -> Round {
        let workload = base.workload;
        if providers.is_empty() {
            return Round::Done(Err(Error::Unavailable));
        }
        let avoided = base
            .avoid
            .and_then(|id| providers.iter().find(|e| e.id == id));
        let mut order: Vec<_> = providers.iter().collect();
        // A hedge duplicates a fetch that is stuck: it asks first the provider that can
        // start at once, not one that would make it wait for a free connection.
        let hedge = base.fresh;
        order.sort_by_cached_key(|entry| {
            (
                entry.provider.priority,
                hedge && !entry.provider.pool.hedge_ready(),
                diversion(entry, avoided),
                entry.preference(workload),
            )
        });

        let mut walk = Walk {
            missed: Vec::new(),
            unchecked_quotas: Vec::new(),
            first_miss: None,
            last_error: None,
            placed: None,
            flags: Flags::default(),
            attempted: false,
        };
        // When every circuit is open, try them anyway: the fault is likely ours.
        for force in [false, true] {
            walk.attempted = false;
            let mut probed = false;
            let mut next = 0;
            while next < order.len() {
                let entry = &order[next];
                next += 1;
                match self
                    .attempt(entry, command, message_id, base, force, &mut walk)
                    .await
                {
                    Walked::Answered(body) => return Round::Done(Ok(body)),
                    Walked::Spent => return Round::Done(Err(Error::BudgetSpent)),
                    Walked::Next => {}
                }
                if placement_quorum(&walk) {
                    break;
                }
                // A misplaced copy needs one agreeing provider before the run is healed:
                // ask the remaining providers concurrently instead of walking them one
                // at a time, so a cold heal costs one round trip, not a sequential sweep
                // (#358). Providers lacking the article answer a miss just as fast.
                if walk.placed.is_some() && !placement_quorum(&walk) {
                    let mut began = Vec::new();
                    for entry in &order[next..] {
                        if let Some((attempt, tag)) =
                            self.begin_attempt(entry, command, message_id, base, force, &mut walk)
                        {
                            began.push((*entry, attempt, tag));
                        }
                    }
                    if began.len() >= 2 {
                        let replies =
                            gather(began.into_iter().map(|(entry, attempt, tag)| async move {
                                let result =
                                    Self::run_attempt(entry, command, message_id, &tag).await;
                                (entry, attempt, result)
                            }))
                            .await;
                        for (entry, attempt, result) in replies {
                            match self
                                .fold_attempt(entry, message_id, base, &mut walk, &attempt, result)
                            {
                                Walked::Answered(body) => return Round::Done(Ok(body)),
                                Walked::Spent => return Round::Done(Err(Error::BudgetSpent)),
                                Walked::Next => {}
                            }
                        }
                        // Every reply is folded, so misses are remembered and failures
                        // counted even past the quorum.
                        next = order.len();
                    }
                }
                // After a first miss, ask the remaining providers in parallel whether
                // they have the article instead of walking them one at a time.
                if walk.flags.saw_miss && !probed && command != Command::Stat {
                    // Eligibility only, no side effects: a provider that would be
                    // skipped is left to the walk below unless a probe round runs.
                    let mut candidate_at = Vec::new();
                    for (at, entry) in order[next..].iter().enumerate() {
                        let backbone = entry.provider.backbone.as_deref();
                        if backbone.is_some_and(|b| walk.missed.contains(&b))
                            // Never forced: a used-up quota is the user's limit.
                            || entry.provider.pool.exhausted()
                            // An open circuit would be skipped anyway; probing it
                            // only adds a round trip before the next provider.
                            || (entry.breaker.is_open() && !force && !entry.breaker.probe_due())
                        {
                            continue;
                        }
                        candidate_at.push(next + at);
                    }
                    // One remaining provider is asked directly; two or more are probed.
                    if candidate_at.len() >= 2 {
                        probed = true;
                        for (at, entry) in order[next..].iter().enumerate() {
                            if candidate_at.contains(&(next + at)) {
                                continue;
                            }
                            if entry.provider.pool.exhausted() {
                                walk.skip_quota(base, entry.provider.backbone.as_deref());
                            } else if entry.breaker.is_open()
                                && !force
                                && !entry.breaker.probe_due()
                            {
                                walk.flags.skip_transient();
                            }
                        }
                        let candidates: Vec<&Entry> =
                            candidate_at.iter().map(|&at| order[at]).collect();
                        let have = self
                            .probe_all(&candidates, message_id, base, force, &mut walk)
                            .await;
                        for entry in have {
                            match self
                                .attempt(entry, command, message_id, base, force, &mut walk)
                                .await
                            {
                                Walked::Answered(body) => return Round::Done(Ok(body)),
                                Walked::Spent => return Round::Done(Err(Error::BudgetSpent)),
                                Walked::Next => {}
                            }
                            if placement_quorum(&walk) {
                                break;
                            }
                        }
                        next = order.len();
                    }
                }
            }
            if walk.attempted || !walk.flags.skip.transient() || force || placement_quorum(&walk) {
                break;
            }
            walk.flags.skip = Skipped::Nothing;
            if base.strict_quota && workload == Workload::Health {
                // The forced pass checks every provider again, and a quota may have reset.
                walk.unchecked_quotas.clear();
            }
        }
        // The pools of an earlier snapshot turned this request away: ask the current one.
        if walk.flags.retired && !Arc::ptr_eq(&self.snapshot(), providers) {
            return Round::Replaced;
        }
        // A misplaced copy outranks another provider's corrupt one: it is the evidence
        // that the layout and the provider disagree.
        let last_error = match (walk.last_error.take(), walk.placed.take()) {
            // A quorum posted the copy at the same place: conclusive, the layout and the
            // providers disagree, so the placement outranks any other error.
            (_, Some((placement, stats))) if placement.quorum() => {
                Some((Error::Placement(placement), stats))
            }
            (Some((error, _)), Some((placement, stats))) if error.is_bad_copy() => {
                Some((Error::Placement(placement), stats))
            }
            (last, _) => last,
        };
        // A sibling may have answered after we skipped its exhausted peer: a quota-kept
        // backbone no miss covered still may hold the article, so a strict request
        // reports its answer as inconclusive.
        let pending_quota = walk
            .unchecked_quotas
            .iter()
            .any(|backbone| backbone.is_none_or(|name| !walk.missed.contains(&name)));
        Round::Done(Err(match last_error {
            // A quorum's misplaced copy is conclusive, not downgraded: no intact copy can
            // be where the layout looks when a quorum posted it elsewhere.
            Some((error, stats)) if matches!(&error, Error::Placement(p) if p.quorum()) => {
                stats.failed(workload);
                error
            }
            // A transiently skipped or failed provider may hold an intact copy.
            Some((error, stats))
                if error.is_bad_copy() && (walk.flags.skip.transient() || walk.flags.failed) =>
            {
                stats.failed(workload);
                Error::Unavailable
            }
            // A quota-kept copy may still hold the article: retryable, not a bad copy.
            Some((error, _)) if error.is_bad_copy() && pending_quota => {
                Error::PartialQuota(Box::new(error))
            }
            Some((error, stats)) => {
                stats.failed(workload);
                error
            }
            None if walk.flags.skip.transient() => {
                // No provider was reached; no provider's own counters can hold this.
                self.skipped[workload as usize].fetch_add(1, Ordering::Relaxed);
                Error::Unavailable
            }
            // Every provider that could still have the article is over its quota and no
            // remembered miss settles the id: the user's limit, not a missing article.
            None if walk.flags.skip == Skipped::Quota && walk.first_miss.is_none() => {
                // No provider was reached here either, so it shares the counter.
                self.skipped[workload as usize].fetch_add(1, Ordering::Relaxed);
                Error::QuotaExhausted
            }
            None if pending_quota => Error::PartialQuota(Box::new(Error::NotFound)),
            None => Error::NotFound,
        }))
    }

    /// One attempt on `entry`: fetches `command` and folds the reply into `walk`.
    async fn attempt<'a>(
        &self,
        entry: &'a Entry,
        command: Command,
        message_id: &Arc<str>,
        base: &Tag,
        force: bool,
        walk: &mut Walk<'a>,
    ) -> Walked {
        let Some((attempt, tag)) =
            self.begin_attempt(entry, command, message_id, base, force, walk)
        else {
            return Walked::Next;
        };
        let result = Self::run_attempt(entry, command, message_id, &tag).await;
        self.fold_attempt(entry, message_id, base, walk, &attempt, result)
    }

    /// Eligibility and breaker admission for one attempt; folds skips and remembered
    /// misses into `walk`. Returns the breaker guard and the request tag when the
    /// provider may be asked.
    fn begin_attempt<'a>(
        &self,
        entry: &'a Entry,
        command: Command,
        message_id: &Arc<str>,
        base: &Tag,
        force: bool,
        walk: &mut Walk<'a>,
    ) -> Option<(Attempt, Tag)> {
        let backbone = entry.provider.backbone.as_deref();
        if backbone.is_some_and(|b| walk.missed.contains(&b)) {
            return None;
        }
        let group = backbone.unwrap_or(&entry.provider.key);
        if self.missing.contains(group, message_id) {
            walk.missed.extend(backbone);
            walk.first_miss
                .get_or_insert((entry.id, trace::Outcome::NotFound));
            walk.flags.saw_miss = true;
            return None;
        }
        // Never force a request past the user's quota.
        if entry.provider.pool.exhausted() {
            walk.skip_quota(base, backbone);
            return None;
        }
        let Some(attempt) = entry.breaker.attempt(force) else {
            walk.flags.skip_transient();
            return None;
        };
        // Only a playback BODY counts towards (or recovers from) a stall demotion. A
        // demoted provider is still asked here: the sort put it behind its peers, so the
        // walk reaches it only once they missed or failed.
        let stall = (command == Command::Body && base.workload == Workload::Stream)
            .then(|| entry.stall.attempt(true))
            .flatten();
        walk.attempted = true;
        let tag = Tag {
            provider: entry.id,
            stats: Some(Arc::clone(&entry.stats)),
            attempt: Some(attempt.clone()),
            stall,
            sink: (base.cache != CachePolicy::SkipBody).then(|| Arc::clone(&self.sink)),
            ..base.clone()
        };
        Some((attempt, tag))
    }

    /// Runs one admitted attempt on `entry`'s pool.
    async fn run_attempt(
        entry: &Entry,
        command: Command,
        message_id: &Arc<str>,
        tag: &Tag,
    ) -> Result<Option<Body>, Failure> {
        entry.provider.pool.fetch(command, message_id, tag).await
    }

    /// Folds a finished attempt into the walk, exactly as the sequential walk does.
    fn fold_attempt<'a>(
        &self,
        entry: &'a Entry,
        message_id: &Arc<str>,
        base: &Tag,
        walk: &mut Walk<'a>,
        attempt: &Attempt,
        result: Result<Option<Body>, Failure>,
    ) -> Walked {
        // A pool the settings replaced says nothing about the provider, which the current
        // pool still serves: the attempt drops unrecorded and the request moves on.
        if matches!(result, Err(Failure::Request(Error::Closed)))
            && entry.provider.pool.is_retired()
        {
            walk.flags.retired = true;
            return Walked::Next;
        }
        // No slot in time, a failed proxy or a provider whose new connects wait says
        // nothing about the provider: the attempt drops unrecorded.
        if matches!(
            result,
            Err(Failure::Request(Error::Unavailable) | Failure::Paused(_))
        ) {
            walk.flags.skip_transient();
            return Walked::Next;
        }
        // The caller's limit, not the provider's: the attempt drops unrecorded.
        if matches!(result, Err(Failure::Request(Error::BudgetSpent))) {
            return Walked::Spent;
        }
        // The quota ran out while the request waited for a permit: nothing reached the
        // provider, and the user's limit says nothing about the article.
        if matches!(result, Err(Failure::Request(Error::QuotaExhausted))) {
            walk.skip_quota(base, entry.provider.backbone.as_deref());
            return Walked::Next;
        }
        if let Err(Failure::Request(
            error @ (Error::Status { .. } | Error::Protocol | Error::WrongArticle),
        )) = &result
        {
            let code = match error {
                Error::Status { code, .. } => Some(*code),
                _ => None,
            };
            if let Some(suppressed) = entry.stats.unexpected(code, Instant::now()) {
                tracing::warn!(
                    provider = entry.provider.name.as_str(),
                    reason = %error,
                    suppressed,
                    "provider sent an unexpected reply; trying the next provider"
                );
            }
        }
        match classify(result) {
            Classified::Answered(body) => {
                // Only a delivered body proves the provider fully healthy.
                attempt.finish(if body.is_some() {
                    Outcome::Success
                } else {
                    Outcome::Miss
                });
                if let Some((placement, _)) = &walk.placed {
                    tracing::debug!(
                        provider = entry.provider.name.as_str(),
                        offset = placement.offset,
                        len = placement.len,
                        providers = placement.providers,
                        "served a copy that fits after another provider's did not"
                    );
                }
                if let Some((from, reason)) = walk.first_miss {
                    *self
                        .rescues
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .entry((from, entry.id, reason))
                        .or_default() += 1;
                }
                Walked::Answered(body)
            }
            Classified::Failed(outcome, error) => {
                if attempt.finish(outcome) {
                    entry.stats.tripped();
                }
                self.fold_failure(entry, message_id, outcome, error, base.cache, walk);
                Walked::Next
            }
        }
    }

    /// Folds a failed attempt into the walk: remembers clean misses, counts failures,
    /// and keeps the first miss and the last error.
    fn fold_failure<'a>(
        &self,
        entry: &'a Entry,
        message_id: &Arc<str>,
        outcome: Outcome,
        mut error: Option<Error>,
        cache: CachePolicy,
        walk: &mut Walk<'a>,
    ) {
        let backbone = entry.provider.backbone.as_deref();
        let group = backbone.unwrap_or(&entry.provider.key);
        walk.flags.failed |= matches!(outcome, Outcome::Failure | Outcome::Fatal);
        if matches!(outcome, Outcome::Miss) {
            walk.missed.extend(backbone);
            walk.flags.saw_miss = true;
            if error.is_none() && cache != CachePolicy::SkipMiss {
                self.missing.insert(group, message_id);
            }
        }
        walk.first_miss.get_or_insert_with(|| {
            let reason = error
                .as_ref()
                .map_or(trace::Outcome::NotFound, stats::outcome);
            (entry.id, reason)
        });
        if let Some(Error::Placement(placement)) = &mut error {
            placement.provider = entry.id;
            walk.placed = Some(match walk.placed.take() {
                None => (placement.clone(), &entry.stats),
                // The first copy stays the sample, with the provider that sent it
                // and that provider's statistics.
                Some((mut merged, stats)) => {
                    merged.agree &= same_place(&merged, placement);
                    merged.providers = merged.providers.saturating_add(1);
                    (merged, stats)
                }
            });
        }
        let previous = walk.last_error.take();
        walk.last_error = error.map(|e| (e, &entry.stats)).or(previous);
    }

    /// One STAT probe of `entry`, folded into the walk by [`probe_all`](Self::probe_all).
    async fn probe_one(
        &self,
        entry: &Entry,
        message_id: &Arc<str>,
        base: &Tag,
        force: bool,
    ) -> Probed {
        let backbone = entry.provider.backbone.as_deref();
        let group = backbone.unwrap_or(&entry.provider.key);
        if self.missing.contains(group, message_id) {
            return Probed::KnownMissing;
        }
        let Some(attempt) = entry.breaker.attempt(force) else {
            return Probed::Skipped;
        };
        // A STAT moves almost no bytes: probes are never charged to a run.
        let tag = Tag {
            provider: entry.id,
            stats: Some(Arc::clone(&entry.stats)),
            attempt: Some(attempt.clone()),
            run: None,
            ..base.clone()
        };
        let result = entry
            .provider
            .pool
            .fetch(Command::Stat, message_id, &tag)
            .await;
        // A pool the settings replaced: the walk asks the current providers instead.
        if matches!(result, Err(Failure::Request(Error::Closed)))
            && entry.provider.pool.is_retired()
        {
            return Probed::Retired;
        }
        // No slot in time, a failed proxy or a provider whose new connects wait says
        // nothing about the provider: the probe drops unrecorded.
        if matches!(
            result,
            Err(Failure::Request(Error::Unavailable) | Failure::Paused(_))
        ) {
            return Probed::Skipped;
        }
        if matches!(result, Err(Failure::Request(Error::QuotaExhausted))) {
            return Probed::Quota;
        }
        match classify(result) {
            Classified::Answered(_) => {
                // A clean answer proves liveness, but no body was delivered.
                attempt.finish(Outcome::Miss);
                Probed::Have
            }
            Classified::Failed(outcome, error) => {
                if attempt.finish(outcome) {
                    entry.stats.tripped();
                }
                Probed::Reply { outcome, error }
            }
        }
    }

    /// STATs `entries` in parallel after a first miss and folds every reply into
    /// `walk`, in request order; returns the providers that have the article, in
    /// request order.
    async fn probe_all<'a>(
        &self,
        entries: &[&'a Entry],
        message_id: &Arc<str>,
        base: &Tag,
        force: bool,
        walk: &mut Walk<'a>,
    ) -> Vec<&'a Entry> {
        let replies = gather(entries.iter().map(|&entry| async move {
            (entry, self.probe_one(entry, message_id, base, force).await)
        }))
        .await;
        let mut have = Vec::new();
        for (entry, probed) in replies {
            match probed {
                Probed::Have => {
                    walk.attempted = true;
                    have.push(entry);
                }
                Probed::Skipped => walk.flags.skip = Skipped::Transient,
                Probed::Quota => {
                    walk.flags.skip = Skipped::Quota;
                    if base.strict_quota {
                        walk.unchecked_quotas
                            .push(entry.provider.backbone.as_deref());
                    }
                }
                Probed::Retired => walk.flags.retired = true,
                Probed::KnownMissing => {
                    walk.missed.extend(entry.provider.backbone.as_deref());
                    walk.first_miss
                        .get_or_insert((entry.id, trace::Outcome::NotFound));
                    walk.flags.saw_miss = true;
                }
                Probed::Reply { outcome, error } => {
                    walk.attempted = true;
                    self.fold_failure(entry, message_id, outcome, error, base.cache, walk);
                }
            }
        }
        have
    }
}

/// How far down the walk `entry` belongs among the providers of its own priority level
/// when the request names a provider to avoid: `0` for another article source, `1` for
/// another provider on the same backbone, and `2` for the provider itself. A backbone
/// stores the same articles, so a duplicate on it repeats the answer it races quicker
/// than one on a different backbone. The level stays ahead of this rank: a hedge never
/// reaches into a fallback level that the user put behind the first one.
fn diversion(entry: &Entry, avoided: Option<&Entry>) -> u8 {
    let Some(avoided) = avoided else { return 0 };
    if entry.id == avoided.id {
        return 2;
    }
    u8::from(
        entry.provider.backbone.is_some() && entry.provider.backbone == avoided.provider.backbone,
    )
}

/// The walk holds a quorum of providers agreeing where the copy is posted: the posted
/// geometry is measured, not one provider's wrong post, so the walk may stop.
fn placement_quorum(walk: &Walk<'_>) -> bool {
    walk.placed
        .as_ref()
        .is_some_and(|(placement, _)| placement.quorum())
}

/// Two misplaced copies are posted at the same place with the same length.
fn same_place(a: &Placement, b: &Placement) -> bool {
    (a.offset, a.len, a.decoded, a.file_size, a.part, a.total)
        == (b.offset, b.len, b.decoded, b.file_size, b.part, b.total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Downloads, Endpoint, PauseKind, PoolConfig, TlsMode, Usage};
    use infinidysk_testkit::{Corpus, Impairment, LoopbackServer};

    #[allow(clippy::unwrap_used)] // Test helper; panics are the assertions.
    fn provider(server: &LoopbackServer, downloads: &Arc<Downloads>) -> Provider {
        let port = server.addr().port();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        Provider {
            pool: Pool::new(endpoint, config, Arc::clone(downloads)).unwrap(),
            key: port.to_string(),
            name: port.to_string(),
            priority: 0,
            backbone: None,
        }
    }

    #[allow(clippy::unwrap_used)] // Test helper; panics are the assertions.
    fn login_provider(
        server: &LoopbackServer,
        downloads: &Arc<Downloads>,
        priority: u32,
    ) -> Provider {
        let mut provider = provider(server, downloads);
        let credentials = crate::Credentials {
            username: "user".into(),
            password: "secret".into(),
        };
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            Some(credentials),
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 4,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 2,
        };
        provider.pool = Pool::new(endpoint, config, Arc::clone(downloads)).unwrap();
        provider.priority = priority;
        provider
    }

    #[tokio::test]
    async fn diagnose_lends_the_production_pool_and_playback_cancels_the_token() {
        let corpus = Corpus::generate(1025, 2, 64 * 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Arc::new(Client::new([provider(&server, &downloads)]));
        let key = server.addr().port().to_string();

        let diagnostic = client.diagnose(&key, Duration::from_secs(5)).await.unwrap();
        // The lent pool is the production pool: a diagnostic request runs on it.
        let id = corpus.articles[0].message_id.clone();
        let reply = diagnostic
            .pool()
            .body_diagnostic(&id, diagnostic.token().clone(), None)
            .unwrap()
            .await;
        assert!(reply.result.unwrap().is_some());
        assert!(reply.wire_bytes > 0);
        assert!(!diagnostic.token().is_cancelled());

        // Playback cancels the token instead of waiting for the gate.
        let playback = tokio::spawn({
            let (client, id) = (Arc::clone(&client), id.clone());
            async move { client.body(&id, Workload::Stream, None).await }
        });
        playback.await.unwrap().unwrap();
        assert!(diagnostic.token().is_cancelled());

        // Dropping the guard frees the slot: a new diagnostic can start.
        drop(diagnostic);
        assert!(client.diagnose(&key, Duration::from_secs(5)).await.is_ok());
    }

    #[tokio::test]
    async fn prewarm_preempts_a_diagnostic() {
        let corpus = Corpus::generate(1025, 1, 64 * 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Arc::new(Client::new([provider(&server, &downloads)]));
        let key = server.addr().port().to_string();

        let diagnostic = client.diagnose(&key, Duration::from_secs(5)).await.unwrap();
        assert!(!diagnostic.token().is_cancelled());

        // Prewarm preempts without waiting for the gate, like playback does.
        client.prewarm(1).await;
        assert!(diagnostic.token().is_cancelled());
        drop(diagnostic);
    }

    #[tokio::test]
    async fn sustained_capped_playback_preempts_repeatedly_and_restores_permits() {
        // Every connection is paced at 1 MB/s, so playback is sustained rather than
        // instant, and each round's cut is observable against that trickle.
        let corpus = Corpus::generate(1025, 4, 256 * 1024);
        let server = LoopbackServer::start_impaired(
            corpus.articles.clone(),
            Impairment {
                bandwidth: Some(1_000_000),
                ..Impairment::default()
            },
        )
        .await
        .unwrap();
        let downloads = Downloads::new(4);
        let port = server.addr().port();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(1),
            min_connections: 0,
        };
        let client = Arc::new(Client::new([Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            key: port.to_string(),
            name: port.to_string(),
            priority: 0,
            backbone: None,
        }]));
        let key = port.to_string();
        let total = downloads.total_permits();

        for round in 0..2 {
            let diagnostic = client.diagnose(&key, Duration::from_secs(5)).await.unwrap();
            // A held diagnostic body occupies one connection of the lent pool.
            let article = &corpus.articles[round];
            let (arrived, release) = server.hold_trailer(&article.message_id);
            let held = diagnostic
                .pool()
                .body_diagnostic(&article.message_id, diagnostic.token().clone(), None)
                .unwrap();
            let mut held = Box::pin(held);
            tokio::select! {
                _ = arrived => {}
                reply = &mut held => panic!("round {round}: the held reply finished early: {reply:?}"),
            }

            // Sustained playback on the second connection; its first admit preempts.
            let playback = tokio::spawn({
                let client = Arc::clone(&client);
                let ids: Vec<String> = corpus
                    .articles
                    .iter()
                    .map(|a| a.message_id.clone())
                    .collect();
                async move {
                    let mut served = 0usize;
                    for id in ids.iter().cycle() {
                        if client.body(id, Workload::Stream, None).await.is_err() {
                            break;
                        }
                        served += 1;
                        if served >= 2 {
                            break;
                        }
                    }
                    served
                }
            });
            let start = Instant::now();
            let reply = held.await;
            let elapsed = start.elapsed();
            assert!(
                reply.result.is_err(),
                "round {round}: the preempted reply ends: {reply:?}"
            );
            assert!(
                elapsed < crate::HANDOVER_DRAIN + Duration::from_secs(2),
                "round {round}: the cut took {elapsed:?}"
            );
            let served = playback.await.unwrap();
            assert!(
                served > 0,
                "round {round}: capped playback made progress during the test"
            );
            // Let the server's held write hit the cut socket so its task ends.
            drop(release);
            drop(diagnostic);

            // Permits and connection slots come back after every cancellation.
            assert_eq!(
                downloads.available_permits(),
                total,
                "round {round}: download permits restored"
            );
            for _ in 0..100 {
                if server.open_connections() == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(
                server.open_connections(),
                0,
                "round {round}: no connection slot leaks"
            );
        }

        // The gate is free and the pool still serves after repeated cancellation.
        let diagnostic = client.diagnose(&key, Duration::from_secs(5)).await.unwrap();
        let reply = diagnostic
            .pool()
            .body_diagnostic(
                &corpus.articles[3].message_id,
                diagnostic.token().clone(),
                None,
            )
            .unwrap()
            .await;
        assert!(reply.result.is_ok(), "{reply:?}");
        drop(diagnostic);
    }

    #[tokio::test]
    async fn diagnose_refuses_an_unknown_provider() {
        let corpus = Corpus::generate(1025, 1, 64 * 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Client::new([provider(&server, &downloads)]);
        assert!(matches!(
            client.diagnose("missing", Duration::from_secs(1)).await,
            Err(Busy::Unknown)
        ));
    }

    #[tokio::test]
    async fn diagnose_refuses_a_second_diagnostic_while_one_holds() {
        let corpus = Corpus::generate(1025, 1, 64 * 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Client::new([provider(&server, &downloads)]);
        let key = server.addr().port().to_string();

        let diagnostic = client.diagnose(&key, Duration::from_secs(5)).await.unwrap();
        assert!(matches!(
            client.diagnose(&key, Duration::from_secs(1)).await,
            Err(Busy::Active)
        ));
        drop(diagnostic);
        assert!(client.diagnose(&key, Duration::from_secs(5)).await.is_ok());
    }

    #[tokio::test]
    async fn diagnose_playback_during_the_wait_wins() {
        let corpus = Corpus::generate(1025, 2, 64 * 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let (arrived, release) = server.drop_midway(&corpus.articles[0].message_id);
        let downloads = Downloads::new(4);
        let client = Arc::new(Client::new([provider(&server, &downloads)]));
        let key = server.addr().port().to_string();

        // A background request in flight keeps the pool busy, so diagnose waits.
        let background = tokio::spawn({
            let (client, id) = (Arc::clone(&client), corpus.articles[0].message_id.clone());
            async move { client.body(&id, Workload::Health, None).await }
        });
        arrived.await.unwrap();
        let waiting = tokio::spawn({
            let client = Arc::clone(&client);
            async move { client.diagnose(&key, Duration::from_secs(5)).await }
        });
        // Give the wait a moment to start, then let playback in: it cancels the token.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let id = corpus.articles[1].message_id.clone();
        client.body(&id, Workload::Stream, None).await.unwrap();
        assert!(matches!(waiting.await.unwrap(), Err(Busy::Playback)));

        release.send(()).unwrap();
        let _ = background.await;
    }

    #[tokio::test]
    async fn abandoned_silent_mid_body_probe_restarts_breaker_cooldown() {
        let corpus = Corpus::generate(1025, 1, 64 * 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let id = corpus.articles[0].message_id.clone();
        let (arrived, _release) = server.drop_midway(&id);
        let downloads = Downloads::new(4);
        let client = Arc::new(Client::new([provider(&server, &downloads)]));
        let providers = client.snapshot();
        let breaker = Arc::clone(&providers[0].breaker);
        assert!(breaker.attempt(true).unwrap().finish(Outcome::Fatal));
        breaker.lapse();
        assert!(breaker.probe_due());

        let probe = tokio::spawn({
            let (client, id) = (Arc::clone(&client), id.clone());
            async move { client.body(&id, Workload::Stream, None).await }
        });
        arrived.await.unwrap();
        probe.abort();
        // While the abandoned probe drains, it still owns the probe slot.
        assert!(!breaker.probe_due());

        let started = Instant::now();
        while client.stats()[0].busy != 0 {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "probe drain did not finish in time"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(breaker.is_open());
        assert!(!breaker.probe_due());
        assert!(
            breaker.open_for().unwrap() > Duration::from_secs(60),
            "abandoned mid-body probe timeout must restart and double cooldown: {:?}",
            breaker.open_for()
        );
    }

    #[tokio::test]
    async fn a_refused_login_pauses_the_provider_and_one_probe_decides() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let id = &corpus.articles[0].message_id;
        let refusing = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        refusing.refuse_logins(Some("481 Authentication failed"));
        let fallback = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(8);
        let client = Client::new([
            login_provider(&refusing, &downloads, 0),
            login_provider(&fallback, &downloads, 1),
        ]);

        client.body(id, Workload::Stream, None).await.unwrap();
        let first = refusing.logins();
        assert!(first >= 1);
        let stats = client.stats();
        let paused = stats[0].paused.as_ref().expect("paused");
        assert_eq!(paused.kind, PauseKind::Login);
        assert!(
            paused.reason.contains("rejected the login"),
            "{}",
            paused.reason
        );
        assert!(
            !client.snapshot()[0].breaker.is_open(),
            "the pause paces logins"
        );

        // Playback, background work, warm-up and the forced pass add no login.
        for workload in [Workload::Stream, Workload::Queue, Workload::Health] {
            client.body(id, workload, None).await.unwrap();
        }
        client.warm().await;
        client.prewarm(4).await;
        for entry in client.snapshot().iter() {
            assert!(entry.breaker.attempt(true).unwrap().finish(Outcome::Fatal));
        }
        client.body(id, Workload::Stream, None).await.unwrap();
        assert_eq!(refusing.logins(), first);
        for entry in client.snapshot().iter() {
            entry.breaker.reset();
        }

        // When the pause ends, racing callers and a retry send exactly one login.
        client.snapshot()[0].provider.pool.lapse_pause();
        let key = client.snapshot()[0].provider.key.clone();
        let (retried, ..) = tokio::join!(
            client.retry(&key),
            client.body(id, Workload::Stream, None),
            client.body(id, Workload::Queue, None),
            client.warm(),
        );
        let reason = retried.expect("provider").expect_err("still refused");
        assert!(reason.contains("rejected the login"), "{reason}");
        assert_eq!(refusing.logins(), first + 1);
        let retry_in = client.stats()[0].paused.as_ref().unwrap().retry_in;
        assert!(retry_in > Duration::from_secs(100), "{retry_in:?}");

        // Fixed at the provider: a retry ends the pause before it would have.
        refusing.refuse_logins(None);
        assert_eq!(client.retry(&key).await, Some(Ok(())));
        assert_eq!(refusing.logins(), first + 2);
        assert!(client.stats()[0].paused.is_none());
        assert!(client.stats()[0].connect_error.is_none());
        let served = refusing.body_commands();
        client.body(id, Workload::Stream, None).await.unwrap();
        assert_eq!(refusing.body_commands(), served + 1);
        assert_eq!(client.retry("unknown").await, None);
    }

    #[tokio::test]
    async fn a_full_connection_limit_with_none_open_pauses_briefly() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let id = &corpus.articles[0].message_id;
        let full = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        full.refuse_logins(Some("481 Too many connections for this user"));
        let fallback = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(8);
        let client = Client::new([
            login_provider(&full, &downloads, 0),
            login_provider(&fallback, &downloads, 1),
        ]);
        client.body(id, Workload::Stream, None).await.unwrap();
        let paused = client.stats()[0].paused.clone().expect("paused");
        assert_eq!(paused.kind, PauseKind::Limit);
        assert!(paused.retry_in <= LIMIT_PAUSE_FOR_TESTS);
        let logins = full.logins();
        client.body(id, Workload::Stream, None).await.unwrap();
        assert_eq!(full.logins(), logins);
    }

    #[tokio::test]
    async fn a_due_login_probe_goes_before_a_serving_peer() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let id = &corpus.articles[0].message_id;
        let refusing = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        refusing.refuse_logins(Some("481 Authentication failed"));
        let peer = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(8);
        let client = Client::new([
            login_provider(&peer, &downloads, 0),
            login_provider(&refusing, &downloads, 0),
        ]);
        client.body(id, Workload::Stream, None).await.unwrap();
        let key = client.snapshot()[1].provider.key.clone();
        assert!(client.retry(&key).await.unwrap().is_err());
        assert!(client.stats()[1].paused.is_some());

        refusing.refuse_logins(None);
        client.snapshot()[1].provider.pool.lapse_pause();
        let logins = refusing.logins();
        for _ in 0..8 {
            client.body(id, Workload::Stream, None).await.unwrap();
        }
        assert!(refusing.logins() > logins, "the probe was sent");
        assert!(client.stats()[1].paused.is_none());
    }

    #[tokio::test]
    async fn a_retry_waits_for_no_diagnostic() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let client = Client::new([login_provider(&server, &Downloads::new(4), 0)]);
        let key = client.snapshot()[0].provider.key.clone();
        let lease = client
            .exclusive(&key, Duration::from_secs(1))
            .await
            .unwrap();
        let reason = client.retry(&key).await.unwrap().expect_err("busy");
        assert!(reason.contains("speed test"), "{reason}");
        assert_eq!(server.logins(), 0);
        drop(lease);
        assert_eq!(client.retry(&key).await, Some(Ok(())));
        assert_eq!(server.logins(), 1);
    }

    const LIMIT_PAUSE_FOR_TESTS: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn a_stat_probe_closes_without_resetting_the_back_off() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let client = Client::new([provider(&server, &Downloads::new(4))]);
        let providers = client.snapshot();
        let breaker = &providers[0].breaker;
        let trip = || breaker.attempt(true).unwrap().finish(Outcome::Fatal);

        assert!(trip());
        breaker.lapse();
        client
            .stat(&corpus.articles[0].message_id, Workload::Health, None)
            .await
            .unwrap();
        assert!(!breaker.is_open());
        assert!(trip());
        assert!(breaker.open_for().unwrap() > Duration::from_secs(60));
    }

    #[tokio::test]
    async fn a_tripped_provider_is_probed_once_its_cooldown_ends() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let peer = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let tripped = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Client::new([provider(&peer, &downloads), provider(&tripped, &downloads)]);
        let providers = client.snapshot();
        let breaker = &providers[1].breaker;
        assert!(breaker.attempt(true).unwrap().finish(Outcome::Fatal));
        breaker.lapse();

        client
            .body(&corpus.articles[0].message_id, Workload::Stream, None)
            .await
            .unwrap();
        assert_eq!((tripped.body_commands(), peer.body_commands()), (1, 0));
        assert!(!breaker.is_open());
    }

    #[tokio::test]
    async fn repeated_hedge_rescues_open_the_circuit_of_the_stalled_provider() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let slow = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let fast = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Client::new([provider(&slow, &downloads), provider(&fast, &downloads)]);
        let providers = client.snapshot();
        let (slow_id, fast_id) = (providers[0].id, providers[1].id);
        for _ in 0..4 {
            client.note_hedge_rescue(slow_id);
        }
        assert!(!providers[0].breaker.is_open());
        client.note_hedge_rescue(slow_id);
        assert!(providers[0].breaker.is_open());
        assert!(!providers[1].breaker.is_open());
        let stats = client.stats();
        assert_eq!((stats[0].hedge_rescued, stats[0].trips), (5, 1));
        assert_eq!(stats[1].hedge_rescued, 0);
        // A forced attempt still passes the open circuit.
        assert!(providers[0].breaker.attempt(true).is_some());
        // The provider that stays open is not the one left to rescue the other.
        for _ in 0..5 {
            client.note_hedge_rescue(fast_id);
        }
        assert!(
            !providers[1].breaker.is_open(),
            "no other source to move to"
        );
    }

    #[tokio::test]
    async fn hedge_rescues_of_a_single_provider_never_open_its_circuit() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let only = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Client::new([provider(&only, &downloads)]);
        let providers = client.snapshot();
        for _ in 0..10 {
            client.note_hedge_rescue(providers[0].id);
        }
        assert!(!providers[0].breaker.is_open());
        assert_eq!(client.stats()[0].hedge_rescued, 10);
    }

    #[tokio::test]
    async fn a_corrupt_copy_is_not_final_while_a_provider_was_skipped() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let mut corrupt = corpus.articles[0].clone();
        let at = corrupt
            .wire
            .windows(7)
            .position(|w| w == b"pcrc32=")
            .unwrap()
            + 7;
        corrupt.wire[at] = if corrupt.wire[at] == b'0' { b'1' } else { b'0' };
        let bad = LoopbackServer::start([corrupt]).await.unwrap();
        let skipped = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Client::new([provider(&skipped, &downloads), provider(&bad, &downloads)]);
        let providers = client.snapshot();
        assert!(
            providers[0]
                .breaker
                .attempt(true)
                .unwrap()
                .finish(Outcome::Fatal)
        );

        let result = client
            .body(&corpus.articles[0].message_id, Workload::Stream, None)
            .await;
        assert!(
            matches!(result, Err(Error::Unavailable)),
            "{:?}",
            result.err()
        );
        assert_eq!(bad.body_commands(), 1);
    }

    #[tokio::test]
    async fn a_stream_read_gives_up_without_a_download_slot() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(1);
        let held = downloads
            .acquire_weighted(crate::Lane::Background, 1, 1, None)
            .await;
        let mut provider = provider(&server, &downloads);
        provider.pool = provider.pool.with_stream_wait(Duration::from_millis(100));
        let client = Client::new([provider]);
        let providers = client.snapshot();
        let breaker = &providers[0].breaker;
        assert!(breaker.attempt(true).unwrap().finish(Outcome::Fatal));
        breaker.lapse();

        let result = client
            .body(&corpus.articles[0].message_id, Workload::Stream, None)
            .await;
        assert!(matches!(result, Err(Error::Unavailable)));
        assert!(
            breaker.probe_due(),
            "the probe recorded nothing and freed its slot"
        );
        drop(held);
    }

    #[allow(clippy::unwrap_used)] // Test helper; panics are the assertions.
    fn timed(
        server: &LoopbackServer,
        downloads: &Arc<Downloads>,
        timeout: Duration,
        wait: Duration,
    ) -> Provider {
        let mut provider = provider(server, downloads);
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            timeout,
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        provider.pool = Pool::new(endpoint, config, Arc::clone(downloads))
            .unwrap()
            .with_stream_wait(wait);
        provider
    }

    #[tokio::test]
    async fn a_cold_hung_handshake_counts_against_the_provider_for_playback() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let id = &corpus.articles[0].message_id;
        // Accepts and never greets.
        let hung =
            LoopbackServer::start_hanging(corpus.articles.clone(), 0, usize::MAX, Duration::ZERO)
                .await
                .unwrap();
        let downloads = Downloads::new(4);
        let client = Client::new([timed(
            &hung,
            &downloads,
            Duration::from_millis(300),
            Duration::from_millis(100),
        )]);

        let started = Instant::now();
        let result = client.body(id, Workload::Stream, None).await;
        assert!(matches!(result, Err(Error::Timeout)), "{:?}", result.err());
        // Its own connect ran to the endpoint timeout, past the 100 ms admission wait.
        assert!(started.elapsed() >= Duration::from_millis(300));
        let stats = &client.stats()[0];
        assert_eq!((stats.connect_failures, stats.connecting), (1, 0));
        assert!(client.snapshot()[0].breaker.is_open());
        assert_eq!(downloads.available_permits(), 4);

        // A connect admitted just before the deadline may finish after it.
        let slow = LoopbackServer::start_impaired(
            corpus.articles.clone(),
            Impairment {
                handshake_delay: Duration::from_millis(800),
                ..Impairment::default()
            },
        )
        .await
        .unwrap();
        let downloads = Downloads::new(1);
        let held = downloads
            .acquire_weighted(crate::Lane::Background, 1, 1, None)
            .await;
        let client = Client::new([timed(
            &slow,
            &downloads,
            Duration::from_secs(5),
            Duration::from_millis(500),
        )]);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(held);
        });
        let body = client.body(id, Workload::Stream, None).await.unwrap();
        assert_eq!(body.data, corpus.data);
        let stats = &client.stats()[0];
        assert_eq!(stats.connect_failures, 0);
        assert!(!client.snapshot()[0].breaker.is_open());
    }

    #[tokio::test]
    async fn a_first_miss_probes_the_remaining_providers_then_fetches_from_one_that_has_it() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let id = corpus.articles[0].message_id.clone();
        let empty_a = LoopbackServer::start([]).await.unwrap();
        let empty_b = LoopbackServer::start([]).await.unwrap();
        let full = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(16);
        let client = Client::new([
            provider(&empty_a, &downloads),
            provider(&empty_b, &downloads),
            provider(&full, &downloads),
        ]);

        let body = client.body(&id, Workload::Stream, None).await.unwrap();
        assert_eq!(body.data, corpus.data);
        // The first miss is walked with the BODY; both remaining providers are probed
        // with STAT, and only the one that has the article gets the BODY.
        assert_eq!((empty_a.body_commands(), empty_a.stat_commands()), (1, 0));
        assert_eq!((empty_b.body_commands(), empty_b.stat_commands()), (0, 1));
        assert_eq!((full.body_commands(), full.stat_commands()), (1, 1));
        let rescues = client.rescues();
        assert_eq!(rescues.len(), 1, "the first miss to the serving provider");
        assert_eq!(rescues[0].count, 1);
        assert_eq!(downloads.available_permits(), 16);
    }

    #[tokio::test]
    async fn the_parallel_probes_answer_in_one_round_not_one_after_another() {
        let delay = Duration::from_secs(1);
        let slow = || async {
            LoopbackServer::start_impaired(
                [],
                Impairment {
                    response_delay: delay,
                    ..Impairment::default()
                },
            )
            .await
            .unwrap()
        };
        let fast = LoopbackServer::start([]).await.unwrap();
        let slow_b = slow().await;
        let slow_c = slow().await;
        let downloads = Downloads::new(16);
        let client = Client::new([
            provider(&fast, &downloads),
            provider(&slow_b, &downloads),
            provider(&slow_c, &downloads),
        ]);

        let started = Instant::now();
        let result = client.body("missing@test", Workload::Stream, None).await;
        assert!(matches!(result, Err(Error::NotFound)));
        // Both slow providers were probed concurrently: walking them one at a time
        // would take at least 2 * delay on top of the first miss.
        assert!(started.elapsed() < delay * 2, "{:?}", started.elapsed());
        assert_eq!(fast.body_commands(), 1);
        assert_eq!((slow_b.stat_commands(), slow_b.body_commands()), (1, 0));
        assert_eq!((slow_c.stat_commands(), slow_c.body_commands()), (1, 0));
    }

    #[tokio::test]
    async fn a_request_that_reached_no_provider_is_counted_on_the_client() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let usage = Arc::new(Usage::default());
        usage.set_cap(Some(1));
        usage.set_used(1);
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap()
        .with_usage(usage);
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let metered = Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            key: "metered".to_owned(),
            name: "metered".to_owned(),
            priority: 0,
            backbone: None,
        };
        let client = Client::new([metered]);

        let result = client
            .body(&corpus.articles[0].message_id, Workload::Stream, None)
            .await;
        assert!(matches!(result, Err(Error::QuotaExhausted)), "{result:?}");
        assert_eq!(
            server.body_commands(),
            0,
            "the used-up quota was never forced"
        );
        assert_eq!(client.skipped_requests(), [1, 0, 0]);
    }

    #[tokio::test]
    async fn an_exhausted_provider_with_an_open_circuit_still_answers_unavailable() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let id = &corpus.articles[0].message_id;

        let mut corrupt = corpus.articles[0].clone();
        let at = corrupt
            .wire
            .windows(7)
            .position(|w| w == b"pcrc32=")
            .unwrap()
            + 7;
        corrupt.wire[at] = if corrupt.wire[at] == b'0' { b'1' } else { b'0' };

        let full = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let empty = LoopbackServer::start([]).await.unwrap();
        let bad = LoopbackServer::start([corrupt]).await.unwrap();
        let tripped = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();

        let downloads = Downloads::new(8);
        let usage = Arc::new(Usage::default());
        usage.set_cap(Some(1));
        usage.set_used(1);

        let exhausted = || {
            let endpoint = Endpoint::new(
                "127.0.0.1",
                full.addr().port(),
                TlsMode::Plain,
                None,
                Duration::from_secs(5),
            )
            .unwrap()
            .with_usage(Arc::clone(&usage));
            let config = PoolConfig {
                max_connections: 2,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            };
            Provider {
                pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
                key: "quota".into(),
                name: "quota".into(),
                priority: 0,
                backbone: None,
            }
        };

        // Exhausted + healthy 430 + open circuit -> Unavailable (not NotFound).
        let client = Client::new([
            exhausted(),
            provider(&empty, &downloads),
            provider(&tripped, &downloads),
        ]);
        let snap = client.snapshot();
        assert!(
            snap[2]
                .breaker
                .attempt(true)
                .unwrap()
                .finish(Outcome::Fatal)
        );
        let result = client.body(id, Workload::Stream, None).await;
        assert!(matches!(result, Err(Error::Unavailable)), "{result:?}");
        assert_eq!(full.body_commands(), 0);
        assert_eq!(empty.body_commands(), 1);
        assert_eq!(tripped.body_commands(), 0);

        // Exhausted + corrupt copy + open circuit -> Unavailable (not CrcMismatch).
        let client = Client::new([
            exhausted(),
            provider(&bad, &downloads),
            provider(&tripped, &downloads),
        ]);
        let snap = client.snapshot();
        assert!(
            snap[2]
                .breaker
                .attempt(true)
                .unwrap()
                .finish(Outcome::Fatal)
        );
        let result = client.body(id, Workload::Stream, None).await;
        assert!(matches!(result, Err(Error::Unavailable)), "{result:?}");
        assert_eq!(bad.body_commands(), 1);
        assert_eq!(tripped.body_commands(), 0);
    }

    #[tokio::test]
    async fn a_quota_that_runs_out_during_the_permit_wait_still_lets_the_fallback_answer() {
        let corpus = Corpus::generate(1025, 1, 1024);
        let id = &corpus.articles[0].message_id;
        let primary = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let empty = LoopbackServer::start([]).await.unwrap();
        let downloads = Downloads::new(1);

        let usage = Arc::new(Usage::default());
        usage.set_cap(Some(100));
        let endpoint = Endpoint::new(
            "127.0.0.1",
            primary.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap()
        .with_usage(Arc::clone(&usage));
        let config = PoolConfig {
            max_connections: 1,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let metered = Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            key: "metered".into(),
            name: "metered".into(),
            priority: 0,
            backbone: None,
        };
        let mut fallback = provider(&empty, &downloads);
        fallback.key = "fallback".into();
        fallback.priority = 1;
        let client = Arc::new(Client::new([metered, fallback]));

        let held = downloads
            .acquire_weighted(crate::Lane::Background, 1, 1, None)
            .await
            .unwrap();
        let fetch = tokio::spawn({
            let client = Arc::clone(&client);
            let id = id.clone();
            async move { client.body(&id, Workload::Stream, None).await }
        });
        // Let the request park on the permit before the quota runs out.
        tokio::time::sleep(Duration::from_millis(50)).await;
        usage.set_used(100);
        drop(held);

        let result = tokio::time::timeout(Duration::from_secs(2), fetch)
            .await
            .expect("fetch finished")
            .unwrap();
        assert!(matches!(result, Err(Error::NotFound)), "{result:?}");
        assert_eq!(primary.body_commands(), 0);
        assert_eq!(empty.body_commands(), 1);
    }

    #[tokio::test]
    async fn a_run_budget_charges_every_transfer_and_stops_without_blaming_a_provider() {
        use crate::usage::wire_estimate;
        const RESERVE: u64 = RunBudget::RESERVE;
        let corpus = Corpus::generate(1025, 1, 64 * 1024);
        let id = corpus.articles[0].message_id.clone();
        let primary = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let backup = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let mut fallback = provider(&backup, &downloads);
        fallback.priority = 1;
        let client = Arc::new(Client::new([provider(&primary, &downloads), fallback]));
        let body = wire_estimate(corpus.data.len());

        // A body costs its estimate, a clean miss on every provider nothing, and a
        // dropped transfer its whole reservation before the retry's body.
        let run = Arc::new(RunBudget::new(4 * RESERVE));
        let read = client.provider_body_within(&id, Workload::Health, None, Some(&run));
        assert_eq!(read.await.unwrap().data, corpus.data);
        assert_eq!(run.spent(), body);
        let missing =
            client.provider_body_within("gone@loopback", Workload::Health, None, Some(&run));
        assert!(matches!(missing.await, Err(Error::NotFound)));
        assert_eq!(backup.body_commands(), 1, "the miss failed over");
        assert_eq!(run.spent(), body);
        assert_eq!(run.spent(), body);
        assert_eq!(run.remaining(), 4 * RESERVE - run.spent());

        // A run with room for one transfer: its body spends enough that no further
        // transfer fits, so the next request stops without asking any provider and
        // records nothing against one.
        let run = Arc::new(RunBudget::new(RESERVE + 1));
        let first = client.provider_body_within(&id, Workload::Health, None, Some(&run));
        assert_eq!(first.await.unwrap().data, corpus.data);
        assert!(run.exhausted());
        let (sent, backup_sent) = (primary.body_commands(), backup.body_commands());
        let spent = client.provider_body_within(&id, Workload::Health, None, Some(&run));
        assert!(matches!(spent.await, Err(Error::BudgetSpent)));
        assert_eq!(
            (primary.body_commands(), backup.body_commands()),
            (sent, backup_sent),
            "a spent run sends nothing"
        );
        assert_eq!(client.stats()[0].workloads[2].failed, 0);

        // Requests without the budget are untouched, and no miss was remembered.
        let body = client.provider_body_with(&id, Workload::Health, None, None, None);
        assert_eq!(body.await.unwrap().data, corpus.data);
        assert_eq!(primary.body_commands(), sent + 1);
    }

    #[tokio::test]
    async fn a_run_budget_holds_transfers_in_flight_and_charges_abandoned_ones() {
        use crate::usage::wire_estimate;
        const RESERVE: u64 = RunBudget::RESERVE;
        let corpus = Corpus::generate(1025, 1, 64 * 1024);
        let id = corpus.articles[0].message_id.clone();
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let downloads = Downloads::new(4);
        let client = Arc::new(Client::new([provider(&server, &downloads)]));
        let body = wire_estimate(corpus.data.len());
        let run = Arc::new(RunBudget::new(RESERVE + RESERVE / 2));
        let read = || {
            let (client, id, run) = (Arc::clone(&client), id.clone(), Arc::clone(&run));
            tokio::spawn(async move {
                client
                    .provider_body_within(&id, Workload::Health, None, Some(&run))
                    .await
            })
        };

        // Room for one transfer at a time: the second waits for the first to settle.
        let (arrived, release) = server.hold_article(&id);
        let first = read();
        arrived.await.unwrap();
        let second = read();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(server.body_commands(), 1);
        assert_eq!(run.remaining(), RESERVE / 2);
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap().data, corpus.data);
        assert_eq!(second.await.unwrap().unwrap().data, corpus.data);
        assert_eq!(run.spent(), 2 * body);

        // A caller that leaves mid-transfer is charged the whole reservation.
        let (arrived, release) = server.hold_article(&id);
        let third = read();
        arrived.await.unwrap();
        third.abort();
        assert!(third.await.unwrap_err().is_cancelled());
        assert_eq!(run.spent(), 2 * body + RESERVE);
        assert!(run.exhausted());
        drop(release);
    }
}
