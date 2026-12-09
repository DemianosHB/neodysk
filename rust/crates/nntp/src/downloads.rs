use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

/// Request slots shared by every provider pool. A freed slot goes to the oldest waiting
/// request of the highest lane first: a fetch whose reader is blocked on it (`Blocking`),
/// then other playback fetches (`Readahead`), then background (import, health) work.
/// Requests already admitted run to completion.
///
/// A fetch's lane is not fixed when it queues: the [`Demand`] it was started with can be
/// promoted while it waits, so a read-ahead fetch the player has caught up with, or one a
/// second stream joined, is served in the `Blocking` lane without re-queueing.
///
/// The free count and the waiter count are atomics, so the common admission — no waiter
/// queued, slots free — takes no lock at all; the mutex only guards the waiter queue.
#[derive(Debug)]
pub struct Downloads {
    waiters: Mutex<Waiters>,
    free: AtomicUsize,
    total: usize,
    queued: AtomicUsize,
}

/// Which lane a request belongs to, highest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lane {
    /// A reader is blocked on this fetch: its first byte answers first (#386, #487).
    Blocking,
    /// Playback read-ahead: behind every blocked read, ahead of background work.
    Readahead,
    /// Imports, health checks and repairs.
    Background,
}

impl Lane {
    /// Lower is served first.
    const fn rank(self) -> u8 {
        match self {
            Self::Blocking => 0,
            Self::Readahead => 1,
            Self::Background => 2,
        }
    }
}

/// Whether a fetch's reader is blocked on it, promotable while the fetch waits for a slot.
///
/// A stream starts one per fetch: read-ahead starts in the [`Lane::Readahead`] lane and is
/// promoted by [`Demand::block`] when the reader reaches it. A fetch that joined another
/// reader's fetch in flight ([`Demand::follow`]) promotes that leader too, because the
/// leader's request is the one holding the slot everybody waits for (#487).
#[derive(Debug, Default)]
pub struct Demand {
    blocking: AtomicBool,
    /// The demand whose fetch serves this one; set once, when this fetch joins a flight.
    leader: Mutex<Option<Arc<Self>>>,
}

impl Demand {
    /// Read-ahead: the reader is not waiting on this fetch yet.
    #[must_use]
    pub fn read_ahead() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// A fetch the reader is already blocked on.
    #[must_use]
    pub fn blocking() -> Arc<Self> {
        let demand = Self::default();
        demand.block();
        Arc::new(demand)
    }

    /// The reader is blocked on this fetch now. Never demoted: playback that has caught up
    /// does not go back to bulk ordering while the same fetch runs.
    pub fn block(&self) {
        self.blocking.store(true, Ordering::Release);
        // The leader's request is the one holding the slot this reader waits for.
        let leader = self
            .leader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(leader) = leader {
            leader.block();
        }
    }

    /// Whether the reader is blocked on this fetch.
    #[must_use]
    pub fn is_blocking(&self) -> bool {
        self.blocking.load(Ordering::Acquire)
    }

    /// This fetch is served by `leader`'s request: a block here promotes it too. Links point
    /// one way — from the joiner to the fetch it joined — so they cannot form a cycle.
    pub fn follow(self: &Arc<Self>, leader: &Arc<Self>) {
        {
            let mut slot = self.leader.lock().unwrap_or_else(PoisonError::into_inner);
            if slot.is_some() {
                return;
            }
            *slot = Some(Arc::clone(leader));
        }
        // The reader may have blocked before the join was known.
        if self.is_blocking() {
            leader.block();
        }
    }
}

/// One queued request, in arrival order.
#[derive(Debug)]
struct Queued {
    /// Arrival order across lanes, so a promoted waiter keeps its place in the queue.
    seq: u64,
    lane: Lane,
    demand: Option<Arc<Demand>>,
    weight: usize,
    w: oneshot::Sender<Permit>,
}

impl Queued {
    /// The lane this request is served in now, which promotion can raise.
    fn lane(&self) -> Lane {
        match &self.demand {
            Some(demand) if demand.is_blocking() => Lane::Blocking,
            _ => self.lane,
        }
    }
}

#[derive(Debug, Default)]
struct Waiters {
    queue: VecDeque<Queued>,
    /// Bumped for every queued request.
    seq: u64,
}

/// One admitted request holding `.1` slots; dropping it hands them to the next waiters.
#[derive(Debug)]
pub(crate) struct Permit(Option<Arc<Downloads>>, usize);

impl Permit {
    /// Slots this permit holds.
    pub(crate) const fn slots(&self) -> usize {
        self.1
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Some(owner) = self.0.take() {
            owner.release(self.1);
        }
    }
}

impl Downloads {
    #[must_use]
    pub fn new(permits: usize) -> Arc<Self> {
        Arc::new(Self {
            waiters: Mutex::new(Waiters::default()),
            free: AtomicUsize::new(permits),
            total: permits,
            queued: AtomicUsize::new(0),
        })
    }

    /// Slots nobody holds.
    #[must_use]
    pub fn available_permits(&self) -> usize {
        self.free.load(Ordering::Relaxed)
    }

    /// Every slot, held or not.
    #[must_use]
    pub fn total_permits(&self) -> usize {
        self.total
    }

    /// Whether [`Self::acquire`] would admit this request right now. A snapshot, not a
    /// reservation.
    pub(crate) fn can_acquire(
        &self,
        lane: Lane,
        weight: usize,
        demand: Option<&Arc<Demand>>,
    ) -> bool {
        let weight = weight.clamp(1, self.total.max(1));
        if self.queued.load(Ordering::Acquire) == 0 {
            return self.free.load(Ordering::Acquire) >= weight;
        }
        let waiters = self.lock();
        !shares_ahead(&waiters, lane, demand) && self.free.load(Ordering::Acquire) >= weight
    }

    /// Waits for `weight` slots (capped at the total): [`Lane::Blocking`] before
    /// [`Lane::Readahead`] before [`Lane::Background`], each strictly in arrival order, and
    /// a waiter promoted by its [`Demand`] while queued moves up without losing its place.
    /// Cancel-safe: slots granted to a waiter that left are handed on.
    pub(crate) async fn acquire(
        self: &Arc<Self>,
        lane: Lane,
        weight: usize,
        demand: Option<&Arc<Demand>>,
    ) -> Option<Permit> {
        let weight = weight.clamp(1, self.total.max(1));
        let demand = demand.map(Arc::clone);
        if self.queued.load(Ordering::Acquire) == 0
            && let Some(taken) = self.take_free(weight)
        {
            return Some(Permit(Some(Arc::clone(self)), taken));
        }
        match self.queue(lane, weight, demand) {
            Either::Took(taken) => Some(Permit(Some(Arc::clone(self)), taken)),
            Either::Queued(rx) => rx.await.ok(),
        }
    }

    /// The slow path of [`Self::acquire`]: takes free slots if nobody with an equal or
    /// better claim is queued, else queues the request and returns its receiver.
    fn queue(&self, lane: Lane, weight: usize, demand: Option<Arc<Demand>>) -> Either<usize> {
        let mut waiters = self.lock();
        // Re-check under the lock: a waiter may have queued since the fast path.
        if !shares_ahead(&waiters, lane, demand.as_ref())
            && let Some(taken) = self.take_free(weight)
        {
            drop(waiters);
            return Either::Took(taken);
        }
        let seq = waiters.seq;
        waiters.seq = waiters.seq.wrapping_add(1);
        let (tx, rx) = oneshot::channel();
        // Amortised sweep of waiters that gave up.
        let len = waiters.queue.len();
        if len >= 64 && len.is_power_of_two() {
            let live = waiters.queue.len();
            waiters.queue.retain(|waiter| !waiter.w.is_closed());
            let dropped = live - waiters.queue.len();
            self.queued.fetch_sub(dropped, Ordering::Release);
        }
        waiters.queue.push_back(Queued {
            seq,
            lane,
            demand,
            weight,
            w: tx,
        });
        self.queued.fetch_add(1, Ordering::Release);
        drop(waiters);
        Either::Queued(rx)
    }

    /// Takes `weight` free slots without locking, if the pool has them.
    fn take_free(&self, weight: usize) -> Option<usize> {
        let mut free = self.free.load(Ordering::Acquire);
        loop {
            if free < weight {
                return None;
            }
            match self.free.compare_exchange_weak(
                free,
                free - weight,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(weight),
                Err(actual) => free = actual,
            }
        }
    }

    fn release(self: Arc<Self>, weight: usize) {
        let mut returned = weight;
        loop {
            let mut guard = self.lock();
            self.free.fetch_add(returned, Ordering::AcqRel);
            let Waiters { queue, .. } = &mut *guard;
            while queue.front().is_some_and(|waiter| waiter.w.is_closed()) {
                queue.pop_front();
                self.queued.fetch_sub(1, Ordering::Release);
            }
            // Highest lane first, then arrival order: a promoted waiter is served in the
            // lane its reader is blocked in, and the oldest blocked read wins its lane.
            let best = queue
                .iter()
                .enumerate()
                .filter(|(_, waiter)| !waiter.w.is_closed())
                .min_by_key(|(at, waiter)| (waiter.lane().rank(), waiter.seq, *at))
                .map(|(at, _)| at);
            let Some(at) = best else {
                return;
            };
            let next = queue[at].weight;
            // Reserve the waiter's slots against concurrent lock-free admissions; on a
            // miss it keeps its lane position, exactly as the front one did before.
            let mut free = self.free.load(Ordering::Acquire);
            let reserved = loop {
                if next > free {
                    break false;
                }
                match self.free.compare_exchange_weak(
                    free,
                    free - next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break true,
                    Err(actual) => free = actual,
                }
            };
            if !reserved {
                return;
            }
            let waiter = queue.remove(at).expect("position was just peeked");
            self.queued.fetch_sub(1, Ordering::Release);
            drop(guard);
            returned = match waiter.w.send(Permit(Some(Arc::clone(&self)), next)) {
                Ok(()) => 0,
                // That waiter left; disarm so its slots are handed on here, not recursively.
                Err(mut permit) => {
                    permit.0 = None;
                    next
                }
            };
        }
    }

    fn lock(&self) -> MutexGuard<'_, Waiters> {
        self.waiters.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What [`Downloads::queue`] did: took slots now, or queued and waits.
enum Either<T> {
    Took(T),
    Queued(oneshot::Receiver<Permit>),
}

/// Whether a queued request has the same claim or a better one, so a newcomer may not jump
/// over it: its lane's rank is at least as high.
fn shares_ahead(waiters: &Waiters, lane: Lane, demand: Option<&Arc<Demand>>) -> bool {
    let mine = match demand {
        Some(demand) if demand.is_blocking() => Lane::Blocking,
        _ => lane,
    };
    waiters
        .queue
        .iter()
        .any(|waiter| waiter.lane().rank() <= mine.rank())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streams_overtake_waiting_background_requests() {
        let downloads = Downloads::new(1);
        let held = downloads.acquire(Lane::Background, 1, None).await;
        let background = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Background, 1, None).await }
        });
        tokio::task::yield_now().await;
        let abandoned = {
            let d = Arc::clone(&downloads);
            tokio::spawn(async move { d.acquire(Lane::Readahead, 1, None).await })
        };
        tokio::task::yield_now().await;
        abandoned.abort();
        let _ = abandoned.await;
        let stream = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Readahead, 1, None).await }
        });
        tokio::task::yield_now().await;

        drop(held);
        let stream = stream.await.unwrap();
        assert!(stream.is_some(), "the stream is served first");
        assert!(!background.is_finished());
        drop(stream);
        drop(background.await.unwrap());
        assert_eq!(downloads.available_permits(), 1, "no slot leaked");
    }

    #[tokio::test]
    async fn a_heavy_waiter_is_not_overtaken_by_lighter_ones() {
        let downloads = Downloads::new(4);
        let held = downloads.acquire(Lane::Readahead, 2, None).await;
        assert!(held.is_some());
        let heavy = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Readahead, 9, None).await }
        });
        tokio::task::yield_now().await;
        let light = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Readahead, 1, None).await }
        });
        tokio::task::yield_now().await;
        assert!(
            !light.is_finished(),
            "free slots wait for the older heavy request"
        );

        drop(held);
        let heavy = heavy.await.unwrap();
        assert_eq!(
            downloads.available_permits(),
            0,
            "weight is capped at the total"
        );
        drop(heavy);
        drop(light.await.unwrap());
        assert_eq!(downloads.available_permits(), 4, "no slot leaked");
    }

    /// A fetch whose reader is blocked on it is served before read-ahead that queued
    /// earlier: the gating head read answers before parallel read-ahead bulk (#386).
    #[tokio::test]
    async fn a_blocked_reader_overtakes_earlier_read_ahead() {
        let downloads = Downloads::new(1);
        let held = downloads.acquire(Lane::Readahead, 1, None).await;
        let bulk = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Readahead, 1, None).await }
        });
        tokio::task::yield_now().await;
        let demand = Demand::read_ahead();
        let head = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&demand);
            tokio::spawn(async move { d.acquire(Lane::Readahead, 1, Some(&demand)).await })
        };
        tokio::task::yield_now().await;
        assert!(!head.is_finished(), "both wait while the slot is held");
        // The reader blocks on the head fetch only now, after it queued.
        demand.block();

        drop(held);
        let head = head.await.unwrap();
        assert!(head.is_some(), "the blocked read is served first");
        assert!(!bulk.is_finished(), "read-ahead bulk waits");
        drop(head);
        drop(bulk.await.unwrap());
        assert_eq!(downloads.available_permits(), 1, "no slot leaked");
    }

    /// A read-ahead fetch the player has caught up with is promoted in place: it is served
    /// before read-ahead that queued after it, without requeueing and without losing its
    /// place among the blocked reads (#487).
    #[tokio::test]
    async fn a_read_ahead_waiter_promoted_while_queued_moves_up() {
        let downloads = Downloads::new(1);
        let held = downloads.acquire(Lane::Readahead, 1, None).await;
        let caught_up = Demand::read_ahead();
        let behind = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Readahead, 1, None).await }
        });
        tokio::task::yield_now().await;
        let caught_up_task = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&caught_up);
            tokio::spawn(async move { d.acquire(Lane::Readahead, 1, Some(&demand)).await })
        };
        tokio::task::yield_now().await;
        caught_up.block();

        drop(held);
        let first = caught_up_task.await.unwrap();
        assert!(
            first.is_some(),
            "the promoted waiter is served before read-ahead that queued after it"
        );
        assert!(!behind.is_finished());
        drop(first);
        drop(behind.await.unwrap());
    }

    /// A fetch that joined another reader's fetch promotes the leader it joined, because
    /// the leader's request is the one holding the slot both wait for (#487).
    #[tokio::test]
    async fn a_joiner_promotes_the_fetch_it_followed() {
        let downloads = Downloads::new(1);
        let held = downloads.acquire(Lane::Readahead, 1, None).await;
        let leader = Demand::read_ahead();
        let leader_task = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&leader);
            tokio::spawn(async move { d.acquire(Lane::Readahead, 1, Some(&demand)).await })
        };
        tokio::task::yield_now().await;
        let bulk = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Readahead, 1, None).await }
        });
        tokio::task::yield_now().await;

        // A second stream joined the leader's fetch and its reader blocks on it.
        let joiner = Demand::read_ahead();
        joiner.follow(&leader);
        joiner.block();

        drop(held);
        let first = leader_task.await.unwrap();
        assert!(first.is_some(), "the leader's request is served first");
        assert!(!bulk.is_finished());
        drop(first);
        drop(bulk.await.unwrap());
    }

    /// A blocked follower is served in the blocking lane itself, ahead of read-ahead that
    /// queued earlier.
    #[tokio::test]
    async fn a_blocked_joiner_overtakes_earlier_read_ahead() {
        let downloads = Downloads::new(1);
        let held = downloads.acquire(Lane::Readahead, 1, None).await;
        let bulk = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(Lane::Readahead, 1, None).await }
        });
        tokio::task::yield_now().await;
        let leader = Demand::read_ahead();
        let joiner = Demand::read_ahead();
        joiner.follow(&leader);
        let joined_task = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&joiner);
            tokio::spawn(async move { d.acquire(Lane::Readahead, 1, Some(&demand)).await })
        };
        tokio::task::yield_now().await;
        joiner.block();

        drop(held);
        let first = joined_task.await.unwrap();
        assert!(first.is_some());
        assert!(!bulk.is_finished());
        assert!(leader.is_blocking(), "the leader is promoted as well");
    }
}
