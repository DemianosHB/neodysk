//! Per-provider request counters, cheap enough to keep on for every request.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use infinidysk_core::trace::{Outcome, Reason};

use crate::{ConnectionStats, Error};

/// Who asked, so playback is not drowned out by imports and health checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Workload {
    Stream,
    Queue,
    Health,
}

impl Workload {
    pub const ALL: [Self; 3] = [Self::Stream, Self::Queue, Self::Health];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Queue => "queue",
            Self::Health => "health",
        }
    }
}

/// Latency buckets: bucket `i` counts requests under `2^i` microseconds; the last also
/// takes everything slower (about 8.4 s and up).
pub const LATENCY_BUCKETS: usize = 24;

const OUTCOMES: usize = Outcome::ALL.len();
const WORKLOADS: usize = Workload::ALL.len();
/// One unexpected-reply warning per provider and reply code this often.
const LOG_UNEXPECTED_EVERY: Duration = Duration::from_hours(1);
/// Recent outcomes kept per provider, for the per-workload miss-rate demotion.
const RECENT_OUTCOMES: usize = 64;
/// A provider is demoted once this many of its newest outcomes of a workload are all
/// misses; a hit anywhere among them keeps it in place.
const MISS_DEMOTION_SAMPLES: usize = 20;
/// How long a demotion lasts without new outcomes of that workload: a demoted provider
/// gets no requests, so its window ages out and it is examined again.
const MISS_DEMOTION_REEXAMINE: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(crate) struct Stats {
    attempts: [[AtomicU64; OUTCOMES]; WORKLOADS],
    failed: [AtomicU64; WORKLOADS],
    bytes: [AtomicU64; WORKLOADS],
    latency: [[AtomicU64; LATENCY_BUCKETS]; WORKLOADS],
    /// Total non-cancelled request time per workload, microseconds, for the histogram `_sum`.
    latency_sum: [AtomicU64; WORKLOADS],
    connect_failures: AtomicU64,
    trips: AtomicU64,
    hedge_rescued: AtomicU64,
    /// Last warning and warnings held back since, by reply code (`None`: malformed).
    unexpected: Mutex<HashMap<Option<u16>, (Instant, u64)>>,
    /// The newest outcomes per workload, oldest first, for the miss-rate demotion.
    recent: Mutex<VecDeque<(Instant, Workload, Outcome)>>,
}

impl Stats {
    pub(crate) fn record(&self, workload: Workload, outcome: Outcome, bytes: u32, took: Duration) {
        let w = workload as usize;
        self.attempts[w][outcome.index()].fetch_add(1, Ordering::Relaxed);
        if bytes > 0 {
            self.bytes[w].fetch_add(bytes.into(), Ordering::Relaxed);
        }
        // A cancelled request's time says nothing about the provider.
        if outcome != Outcome::Cancelled {
            let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
            let bucket = micros.bit_width() as usize;
            self.latency[w][bucket.min(LATENCY_BUCKETS - 1)].fetch_add(1, Ordering::Relaxed);
            self.latency_sum[w].fetch_add(micros, Ordering::Relaxed);
        }
        self.remember(workload, outcome);
    }

    /// Keeps the newest outcomes per workload, oldest first, for the miss-rate demotion.
    fn remember(&self, workload: Workload, outcome: Outcome) {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.push_back((Instant::now(), workload, outcome));
        while recent.len() > RECENT_OUTCOMES {
            recent.pop_front();
        }
        drop(recent);
    }

    /// The workload's p95 request latency from the histogram buckets, `None` with no
    /// samples. A bucket's boundary stands for everything in it.
    pub(crate) fn latency_p95(&self, workload: Workload) -> Option<Duration> {
        let w = workload as usize;
        let total: u64 = self.latency[w]
            .iter()
            .map(|a| a.load(Ordering::Relaxed))
            .sum();
        if total == 0 {
            return None;
        }
        let mut seen = 0_u64;
        for (bucket, count) in self.latency[w].iter().enumerate() {
            seen += count.load(Ordering::Relaxed);
            if seen * 20 >= total * 19 {
                let micros = 1_u64
                    .checked_shl(u32::try_from(bucket).unwrap_or(0))
                    .unwrap_or(u64::MAX);
                return Some(Duration::from_micros(micros));
            }
        }
        None
    }

    /// Whether the provider is demoted for `workload`: its newest of that workload are all misses, and the newest
    /// is recent enough that the window still speaks for it.
    pub(crate) fn all_missing(&self, workload: Workload) -> bool {
        self.missing_streak(workload)
            .is_some_and(|newest| newest.elapsed() < MISS_DEMOTION_REEXAMINE)
    }

    /// When the newest [`MISS_DEMOTION_SAMPLES`] outcomes of `workload` are all misses,
    /// how recent the newest of them is; `None` when a delivery among them, or fewer
    /// than that many outcomes of the workload, keeps the provider in place.
    fn missing_streak(&self, workload: Workload) -> Option<Instant> {
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let of_workload: Vec<(Instant, Outcome)> = recent
            .iter()
            .rev()
            .filter(|(_, of, _)| *of == workload)
            .take(MISS_DEMOTION_SAMPLES)
            .map(|(at, _, outcome)| (*at, *outcome))
            .collect();
        drop(recent);
        let enough = of_workload.len() >= MISS_DEMOTION_SAMPLES;
        let mut newest = None;
        for (at, outcome) in of_workload {
            if outcome != Outcome::NotFound {
                return None;
            }
            newest = Some(at);
        }
        enough.then_some(newest?)
    }

    pub(crate) fn failed(&self, workload: Workload) {
        self.failed[workload as usize].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn connect_failed(&self) {
        self.connect_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn hedge_rescued(&self) {
        self.hedge_rescued.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn hedge_rescues(&self) -> u64 {
        self.hedge_rescued.load(Ordering::Relaxed)
    }

    pub(crate) fn tripped(&self) {
        self.trips.fetch_add(1, Ordering::Relaxed);
    }

    /// `Some(held back)` when an unexpected reply with this code should be logged now.
    pub(crate) fn unexpected(&self, code: Option<u16>, now: Instant) -> Option<u64> {
        let mut logged = self
            .unexpected
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let log = match logged.get_mut(&code) {
            None => {
                logged.insert(code, (now, 0));
                Some(0)
            }
            Some((at, held)) if now.duration_since(*at) < LOG_UNEXPECTED_EVERY => {
                *held += 1;
                None
            }
            Some((at, held)) => {
                *at = now;
                Some(std::mem::take(held))
            }
        };
        drop(logged);
        log
    }

    /// Connect failures, circuit trips and per-workload counters.
    pub(crate) fn snapshot(&self) -> (u64, u64, [WorkloadStats; WORKLOADS]) {
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let workloads = std::array::from_fn(|w| WorkloadStats {
            attempts: self.attempts[w].each_ref().map(load),
            failed: load(&self.failed[w]),
            bytes: load(&self.bytes[w]),
            latency: self.latency[w].each_ref().map(load),
            latency_sum: load(&self.latency_sum[w]),
        });
        (load(&self.connect_failures), load(&self.trips), workloads)
    }
}

/// Totals since start for one workload on one provider.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkloadStats {
    /// Indexed like [`Outcome::ALL`].
    pub attempts: [u64; OUTCOMES],
    /// Requests that failed for the caller after every retry and fallback, ending on
    /// this provider's error. Missing articles are not counted.
    pub failed: u64,
    /// Decoded bytes received, including replies whose caller had stopped waiting.
    pub bytes: u64,
    /// See [`LATENCY_BUCKETS`]; cancelled requests are left out.
    pub latency: [u64; LATENCY_BUCKETS],
    /// Sum of the non-cancelled request times in `latency`, microseconds.
    pub latency_sum: u64,
}

/// Why a provider's new connects wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseKind {
    /// The provider refused the login: the credentials or the account.
    Login,
    /// The provider had no free connection while none of ours was open.
    Limit,
}

/// A provider whose new connects wait. One connect tries again when `retry_in` ends.
#[derive(Clone, Debug)]
pub struct Paused {
    pub kind: PauseKind,
    pub retry_in: Duration,
    /// The refusal, worded for the person who set the provider up.
    pub reason: Arc<str>,
}

#[derive(Clone, Debug)]
pub struct ProviderStats {
    /// Stable for the process lifetime; matches trace `provider` fields.
    pub id: u16,
    /// Stable across restarts and settings edits.
    pub key: String,
    pub name: String,
    pub priority: u32,
    /// Open connections.
    pub live: usize,
    /// Requests in flight or queued on a connection.
    pub busy: usize,
    /// Open connections with at least one request on them.
    pub active: usize,
    pub max_connections: usize,
    pub pipeline_depth: usize,
    /// Every open connection.
    pub connections: Vec<ConnectionStats>,
    /// Connects in progress.
    pub connecting: usize,
    /// Connects that failed, background ones included.
    pub connect_failures: u64,
    /// Times the circuit breaker opened.
    pub trips: u64,
    /// Fetches stalled on this provider that a hedge on another provider won since start.
    pub hedge_rescued: u64,
    /// Cooldown left while the circuit is open.
    pub open_for: Option<Duration>,
    /// A connection opened since the provider was (re)configured.
    pub connected: bool,
    /// Why the last connect failed with no connection open; cleared when one opens.
    pub connect_error: Option<Arc<str>>,
    /// Set while new connects wait after the provider refused the login or had no free
    /// connection.
    pub paused: Option<Paused>,
    /// Indexed like [`Workload::ALL`].
    pub workloads: [WorkloadStats; WORKLOADS],
}

/// Segments one provider missed or failed and a later one served, since start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rescue {
    /// Provider ids, as in [`ProviderStats::id`].
    pub from: u16,
    pub to: u16,
    /// How `from`'s attempt ended.
    pub reason: Outcome,
    pub count: u64,
}

/// How a request that got this error ended.
pub(crate) const fn outcome(error: &Error) -> Outcome {
    let reason = match error {
        Error::NotFound => return Outcome::NotFound,
        Error::Timeout => Reason::Timeout,
        Error::AuthRejected { .. } => Reason::Auth,
        Error::Io(_)
        | Error::Closed
        | Error::Tls(_)
        | Error::Proxy(_)
        | Error::ConnectionLimit { .. } => Reason::Network,
        Error::Protocol | Error::WrongArticle | Error::Status { .. } => Reason::Protocol,
        Error::Yenc(_) | Error::CrcMismatch { .. } | Error::TooLarge => Reason::Corrupt,
        Error::Placement(_) => Reason::Placement,
        Error::Unavailable
        | Error::QuotaExhausted
        | Error::PartialQuota(_)
        | Error::BudgetSpent
        | Error::InvalidArgument(_)
        | Error::Repair(_)
        | Error::DamagedRepair(_)
        | Error::RepairUnavailable => Reason::Other,
    };
    Outcome::NotRetrieved(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misplaced_copy_is_its_own_reason_not_corrupt() {
        let placement = Error::Placement(Box::new(crate::Placement {
            offset: 0,
            len: 1,
            decoded: None,
            file_size: 1,
            part: None,
            total: None,
            provider: 0,
            providers: 1,
            agree: true,
        }));
        assert_eq!(
            outcome(&placement),
            Outcome::NotRetrieved(Reason::Placement)
        );
        assert_eq!(
            outcome(&Error::CrcMismatch {
                expected: 0,
                actual: 1
            }),
            Outcome::NotRetrieved(Reason::Corrupt)
        );
    }

    #[test]
    fn latency_sum_counts_only_non_cancelled_requests() {
        let stats = Stats::default();
        stats.record(
            Workload::Stream,
            Outcome::Retrieved,
            10,
            Duration::from_micros(1500),
        );
        stats.record(
            Workload::Stream,
            Outcome::Cancelled,
            0,
            Duration::from_secs(9),
        );
        let (_, _, workloads) = stats.snapshot();
        assert_eq!(workloads[Workload::Stream as usize].latency_sum, 1500);
    }

    #[test]
    fn latency_p95_reads_the_histogram_buckets() {
        let stats = Stats::default();
        assert_eq!(stats.latency_p95(Workload::Stream), None);
        for micros in [100, 150, 200, 250, 300, 10_000] {
            stats.record(
                Workload::Stream,
                Outcome::Retrieved,
                10,
                Duration::from_micros(micros),
            );
        }
        // The 95th percentile of six samples is the slowest one's bucket.
        assert_eq!(
            stats.latency_p95(Workload::Stream),
            Some(Duration::from_micros(16_384))
        );
    }

    #[test]
    fn a_provider_is_demoted_only_on_a_recent_run_of_misses() {
        let stats = Stats::default();
        for _ in 0..MISS_DEMOTION_SAMPLES {
            stats.record(
                Workload::Stream,
                Outcome::NotFound,
                0,
                Duration::from_millis(1),
            );
        }
        assert!(stats.all_missing(Workload::Stream));
        // One delivery anywhere among the recent outcomes keeps the provider in place.
        stats.record(
            Workload::Stream,
            Outcome::Retrieved,
            10,
            Duration::from_millis(1),
        );
        assert!(!stats.all_missing(Workload::Stream));
        // Other workloads' outcomes do not demote a stream read's order.
        let fresh = Stats::default();
        for _ in 0..MISS_DEMOTION_SAMPLES {
            fresh.record(
                Workload::Queue,
                Outcome::NotFound,
                0,
                Duration::from_millis(1),
            );
        }
        assert!(!fresh.all_missing(Workload::Stream));
    }

    #[test]
    fn unexpected_replies_are_logged_once_an_hour_per_code() {
        let stats = Stats::default();
        let now = Instant::now();
        assert_eq!(stats.unexpected(Some(400), now), Some(0));
        assert_eq!(stats.unexpected(Some(400), now), None);
        assert_eq!(stats.unexpected(Some(400), now), None);
        assert_eq!(stats.unexpected(None, now), Some(0));
        let later = now + LOG_UNEXPECTED_EVERY;
        assert_eq!(stats.unexpected(Some(400), later), Some(2));
        assert_eq!(stats.unexpected(Some(400), later), None);
    }
}
