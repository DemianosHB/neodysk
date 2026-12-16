//! One window for import existence checks across every job using this client.
//!
//! Each import used to run a fixed 16 `STAT`s at a time, so a provider pool of 45 or 100
//! connections sat mostly idle during the check (#812). The window is sized from the
//! first priority level's connections instead and shared by all imports: one FIFO
//! queue, resized before a slot is handed on, so playback, provider changes and
//! throttling take effect at the next refill. Provider admission still applies on every
//! request; the window only bounds how many checks are issued at once.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use tokio::sync::oneshot;

use super::Client;

/// Bounds speculative work even for very large configured connection limits.
const MAX_CHECKS: usize = 256;
/// What one import may always check at once, as before the shared window: small pools
/// rely on pipelining, and playback shrinks the window back to it.
const JOB_CHECKS: usize = 16;
/// Connections left to playback startup on the first priority level.
const STARTUP_RESERVE: usize = 8;

/// The width of the window for `jobs` imports on a first level of `connections`, with
/// `permits` download slots in all. During playback it falls back to `JOB_CHECKS` per
/// import; otherwise it spreads across the sockets, leaving [`STARTUP_RESERVE`] free.
fn width(connections: usize, permits: usize, jobs: usize, streaming: bool) -> usize {
    let baseline = jobs.saturating_mul(JOB_CHECKS);
    let spread = if streaming {
        0
    } else {
        connections.saturating_sub(STARTUP_RESERVE)
    };
    baseline.max(spread).min(permits).clamp(1, MAX_CHECKS)
}

#[derive(Default)]
struct Slots {
    limit: usize,
    held: usize,
    /// Arrival order. A waiter that left is skipped when its turn comes.
    waiters: VecDeque<oneshot::Sender<()>>,
}

impl Slots {
    /// Hands free slots to the oldest waiters still there.
    fn grant(&mut self) {
        while self.held < self.limit {
            let Some(waiter) = self.waiters.pop_front() else {
                return;
            };
            // Counted only when the send lands: the waiter owns the slot once it is sent.
            if waiter.send(()).is_ok() {
                self.held += 1;
            }
        }
    }
}

pub(super) struct Checks {
    slots: Mutex<Slots>,
    jobs: Mutex<usize>,
    streaming: OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            slots: Mutex::new(Slots {
                limit: 1,
                ..Slots::default()
            }),
            jobs: Mutex::new(0),
            streaming: OnceLock::new(),
        }
    }
}

impl Checks {
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One import running its existence sample, including its time waiting for a slot.
pub struct ImportChecks<'a>(&'a Client);

impl Drop for ImportChecks<'_> {
    fn drop(&mut self) {
        self.0.update_checks(|jobs| *jobs -= 1);
    }
}

/// A queued claim: dropped while waiting, or just after the grant, it gives a sent slot back.
struct Claim<'a> {
    client: &'a Client,
    granted: Option<oneshot::Receiver<()>>,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if let Some(mut granted) = self.granted.take() {
            granted.close();
            if granted.try_recv().is_ok() {
                self.client.release_check();
            }
        }
    }
}

/// One slot of the window; dropping it frees the slot for the next waiter.
pub struct CheckSlot<'a>(&'a Client);

impl Drop for CheckSlot<'_> {
    fn drop(&mut self) {
        self.0.release_check();
    }
}

impl ImportChecks<'_> {
    /// Upper bound for one import's unordered set of queued checks.
    pub const MAX: usize = MAX_CHECKS;

    /// Waits for a turn, in arrival order, before the probe is issued. The slot spans the
    /// probe's retries and fallback to the next provider.
    pub async fn acquire(&self) -> CheckSlot<'_> {
        // Playback can start while the initial burst still has room.
        self.0.refresh_checks();
        let (tx, rx) = oneshot::channel();
        {
            let mut slots = self.0.checks.slots();
            slots.waiters.push_back(tx);
            slots.grant();
        }
        let mut claim = Claim {
            client: self.0,
            granted: Some(rx),
        };
        if let Some(granted) = claim.granted.as_mut() {
            // The sender stays in the queue until it is granted, and the client owns the queue.
            let _ = granted.await;
        }
        claim.granted = None;
        CheckSlot(self.0)
    }
}

impl Client {
    /// Tells the window whether playback is active, to hold imports to their own limit.
    /// Install once before starting the queue.
    pub fn set_check_streaming(&self, streaming: impl Fn() -> bool + Send + Sync + 'static) {
        let _ = self.checks.streaming.set(Box::new(streaming));
    }

    /// Counts an import in its existence sample, including the time before its first slot.
    pub fn begin_import_checks(&self) -> ImportChecks<'_> {
        self.update_checks(|jobs| *jobs += 1);
        ImportChecks(self)
    }

    /// Resizes before the slot goes on, so a stream that opened or a provider that
    /// throttled meanwhile shrinks the window instead of refilling it.
    fn release_check(&self) {
        self.refresh_checks();
        let mut slots = self.checks.slots();
        slots.held = slots.held.saturating_sub(1);
        slots.grant();
    }

    pub(super) fn refresh_checks(&self) {
        self.update_checks(|_| {});
    }

    /// Serializes the snapshot and the resize, including against provider changes. While
    /// slots of a replaced budget are still held, the totals do not compare and the
    /// window keeps its size.
    #[allow(clippy::significant_drop_tightening)] // The jobs lock keeps snapshot and resize in order.
    fn update_checks(&self, change: impl FnOnce(&mut usize)) {
        let mut jobs = self
            .checks
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        change(&mut jobs);
        if *jobs == 0 {
            return;
        }
        let Some(permits) = self.total_permits() else {
            return;
        };
        let streaming = self.checks.streaming.get().is_some_and(|f| f());
        let limit = width(self.level_connections(), permits, *jobs, streaming);
        let mut slots = self.checks.slots();
        slots.limit = limit;
        slots.grant();
    }
}

#[cfg(test)]
mod tests {
    use super::width;

    #[test]
    fn the_window_keeps_small_pools_and_playback_at_the_job_limit() {
        // (connections, permits, jobs, idle width, streaming width)
        for (connections, permits, jobs, idle, streaming) in [
            (0, 0, 1, 1, 1),
            (1, 4, 1, 4, 4),
            (3, 12, 1, 12, 12),
            (10, 36, 1, 16, 16),
            (10, 36, 2, 32, 32),
            (10, 36, 10, 36, 36),
            // Past the job limit the window follows the connections, less eight.
            (32, 31, 1, 24, 16),
            (40, 152, 1, 32, 16),
            (50, 196, 1, 42, 16),
            (50, 196, 2, 42, 32),
            (100, 396, 1, 92, 16),
            (1000, 3996, 1, 256, 16),
        ] {
            assert_eq!(
                width(connections, permits, jobs, false),
                idle,
                "{connections} idle"
            );
            assert_eq!(
                width(connections, permits, jobs, true),
                streaming,
                "{connections} streaming"
            );
        }
    }

    fn client(permits: usize, connections: usize) -> std::sync::Arc<crate::Client> {
        use crate::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
        use std::time::Duration;

        let endpoint =
            Endpoint::new("127.0.0.1", 1, TlsMode::Plain, None, Duration::from_secs(5)).unwrap();
        let config = PoolConfig {
            max_connections: connections,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        std::sync::Arc::new(Client::new([Provider {
            pool: Pool::new(endpoint, config, Downloads::new(permits)).unwrap(),
            key: "a".into(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]))
    }

    #[tokio::test]
    async fn a_waiter_that_leaves_does_not_keep_the_slot_it_was_sent() {
        use std::time::Duration;

        let client = client(2, 4);
        let checks = client.begin_import_checks();
        // Two permits cap the window at two.
        assert_eq!(client.checks.slots().limit, 2);
        let first = checks.acquire().await;
        let second = checks.acquire().await;
        let mut third = Box::pin(checks.acquire());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut third)
                .await
                .is_err()
        );
        drop(third);
        drop(first);
        let regained = tokio::time::timeout(Duration::from_secs(1), checks.acquire())
            .await
            .expect("the freed slot is not lost to the cancelled waiter");
        drop((second, regained));
        assert_eq!(client.checks.slots().held, 0);
    }

    #[tokio::test]
    async fn the_window_follows_the_pool_and_shrinks_for_playback() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let client = client(400, 50);
        let playing = std::sync::Arc::new(AtomicBool::new(false));
        client.set_check_streaming({
            let playing = std::sync::Arc::clone(&playing);
            move || playing.load(Ordering::Relaxed)
        });
        let checks = client.begin_import_checks();
        // 50 connections less the eight left to playback startup.
        assert_eq!(client.checks.slots().limit, 42);
        playing.store(true, Ordering::Relaxed);
        drop(checks.acquire().await);
        assert_eq!(client.checks.slots().limit, 16);
        playing.store(false, Ordering::Relaxed);
        drop(checks.acquire().await);
        assert_eq!(client.checks.slots().limit, 42);
        drop(checks);
    }
}
