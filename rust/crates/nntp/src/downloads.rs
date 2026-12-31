use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker};

use tokio::sync::oneshot;

/// Serializes new cache-flight links while their leader chains are checked. Demand changes
/// and drops do not take this lock; they only follow links that are already acyclic.
static FOLLOW: Mutex<()> = Mutex::new(());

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
    /// Slots lent beyond `total` to fetches their reader waits for; paid back first.
    /// Changed only under the waiters lock.
    over: AtomicUsize,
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
    /// Effective lane from this reader and its followers, published while `links` is held.
    /// Queue admission reads this atomic snapshot without taking that lock.
    blocking: AtomicBool,
    /// This fetch's own reader is blocked on it now. For a follower this is set only while
    /// that reader blocks on the shared request; a joined read-ahead fetch claims no lane.
    direct: AtomicBool,
    /// Open-ended read-ahead still in its initial ramp: its request holds a full
    /// connection's depth of slots until [`Demand::unramp`] or [`Demand::block`] lifts
    /// the cap, so an aborted short seek drains at most one body per socket.
    ramping: AtomicBool,
    /// Cache-flight links. A pair is locked in address order, so concurrent joins cannot
    /// deadlock or pass between a follower check and its registration.
    links: Mutex<Links>,
    /// The queue this demand's request waits in, set just before it queues, so
    /// [`Demand::unramp`] can wake it. Never held while the queue's own lock is taken.
    queued: Mutex<Option<Weak<Downloads>>>,
    /// The connection worker that holds this fetch unsent.
    worker: Mutex<Option<Waker>>,
}

#[derive(Debug, Default)]
struct Links {
    /// Joining readers whose demand may still block on this fetch.
    followers: Vec<Weak<Demand>>,
    /// The demand whose fetch serves this one; set once, when this fetch joins a flight.
    leader: Option<Arc<Demand>>,
}

impl Demand {
    /// Read-ahead: the reader is not waiting on this fetch yet.
    #[must_use]
    pub fn read_ahead() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Read-ahead still in its initial ramp: the pool caps this request's pipeline depth
    /// until [`Demand::unramp`] lifts the cap or [`Demand::block`] promotes it.
    #[must_use]
    pub fn read_ahead_ramping() -> Arc<Self> {
        let demand = Self::default();
        demand.ramping.store(true, Ordering::Release);
        Arc::new(demand)
    }

    /// A fetch the reader is already blocked on.
    #[must_use]
    pub fn blocking() -> Arc<Self> {
        let demand = Self::default();
        demand.block();
        Arc::new(demand)
    }

    /// The reader is blocked on this fetch now. Ordinarily never demoted: playback that
    /// has caught up does not go back to bulk ordering while the same fetch runs. A short
    /// step back may demote its old head with [`Demand::read_ahead_again`], unless another
    /// reader joined the fetch.
    pub fn block(&self) {
        let leader = {
            let links = self.links.lock().unwrap_or_else(PoisonError::into_inner);
            self.direct.store(true, Ordering::Release);
            self.refresh(&links);
            links.leader.clone()
        };
        // Promote the request this reader actually waits on after releasing its own lock.
        // This changes the leader's shared state, not its own reader's direct demand.
        if let Some(leader) = leader {
            leader.followers_changed();
        }
        // A queued waiter moves up and drops its ramp weight now, not at the next release.
        self.wake();
    }

    /// Returns this reader's fetch to read-ahead when it steps back. A fetch another
    /// reader still shares stays blocking; once that reader leaves too, the demotion
    /// reaches the leader whose request serves the shared flight.
    pub fn read_ahead_again(&self) {
        let leader = {
            let links = self.links.lock().unwrap_or_else(PoisonError::into_inner);
            self.direct.store(false, Ordering::Release);
            self.refresh(&links);
            links.leader.clone()
        };
        if let Some(leader) = leader {
            leader.followers_changed();
        }
        self.wake();
    }

    /// Re-evaluates this demand and its leader after a follower changed or left.
    fn followers_changed(&self) {
        let leader = {
            let links = self.links.lock().unwrap_or_else(PoisonError::into_inner);
            self.refresh(&links);
            links.leader.clone()
        };
        if let Some(leader) = leader {
            leader.followers_changed();
        }
        self.wake();
    }

    /// Recomputes the effective lane from this reader and its live followers. The caller
    /// holds `links`; follower demand is read atomically, never under a second lock.
    fn refresh(&self, links: &Links) {
        let was_blocking = self.is_blocking();
        let shared = links.followers.iter().any(|follower| {
            follower
                .upgrade()
                .is_some_and(|follower| follower.is_blocking())
        });
        let direct = self.direct.load(Ordering::Acquire);
        self.blocking.store(direct || shared, Ordering::Release);
        if !was_blocking && self.is_blocking() {
            // A blocked read keeps full pipeline depth, including through a shared flight.
            // This lifts the ramp without marking the leader's own reader as blocked.
            self.ramping.store(false, Ordering::Release);
            let worker = self
                .worker
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(worker) = worker {
                worker.wake();
            }
        }
    }

    /// Whether the reader is blocked on this fetch.
    #[must_use]
    pub fn is_blocking(&self) -> bool {
        self.blocking.load(Ordering::Acquire)
    }

    /// Wakes `cx` once a reader blocks on this fetch, for the worker that holds it
    /// unsent. Only the last caller is woken.
    pub(crate) fn poll_blocking(&self, cx: &Context<'_>) -> Poll<()> {
        let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        // Read under the lock: a `block` that follows takes the waker stored here.
        if self.is_blocking() {
            return Poll::Ready(());
        }
        match &mut *worker {
            Some(worker) => worker.clone_from(cx.waker()),
            None => *worker = Some(cx.waker().clone()),
        }
        Poll::Pending
    }

    /// Whether this fetch's initial read-ahead pipeline-depth cap still holds.
    #[must_use]
    pub fn is_ramping(&self) -> bool {
        self.ramping.load(Ordering::Acquire)
    }

    /// Lifts the initial read-ahead pipeline-depth cap, waking a queued waiter whose
    /// lowered weight now fits the free slots instead of waiting for the next release.
    pub fn unramp(&self) {
        if !self.ramping.swap(false, Ordering::AcqRel) {
            return;
        }
        self.wake();
    }

    /// Wakes the queue this demand's request waits in, if any: a promotion or an unramp
    /// can lower the waiter's weight onto slots that are free right now. The demand's
    /// mutex is dropped before the queue's lock is taken.
    fn wake(&self) {
        let queued = self
            .queued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(downloads) = queued.and_then(|weak| weak.upgrade()) {
            downloads.nudge();
        }
    }

    /// Records the queue this demand's request is about to wait in. Called before the
    /// request queues, so the queue's lock is never held while this mutex is taken.
    fn track(&self, downloads: &Arc<Downloads>) {
        *self.queued.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Arc::downgrade(downloads));
    }

    /// This fetch is served by `leader`'s request: a block here promotes it too. A proposed
    /// leader whose chain already reaches this fetch is rejected, so notifications always
    /// follow an acyclic chain.
    pub fn follow(self: &Arc<Self>, leader: &Arc<Self>) {
        if Arc::ptr_eq(self, leader) {
            return;
        }
        // A reverse join on another thread must not pass the chain check before this link
        // is visible. Pair locks alone cannot prevent that check-then-link race.
        let join = FOLLOW.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ancestor = Some(Arc::clone(leader));
        while let Some(demand) = ancestor.take() {
            if Arc::ptr_eq(&demand, self) {
                return;
            }
            ancestor.clone_from(
                &demand
                    .links
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .leader,
            );
        }
        // Lock both demands in address order. A step back cannot pass between the link and
        // follower registration; the join gate above keeps chain creation acyclic.
        let self_first = (Arc::as_ptr(self) as usize) < (Arc::as_ptr(leader) as usize);
        let (first, second) = if self_first {
            (self, leader)
        } else {
            (leader, self)
        };
        let first = first.links.lock().unwrap_or_else(PoisonError::into_inner);
        let second = second.links.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut own, mut other) = if self_first {
            (first, second)
        } else {
            (second, first)
        };
        if own.leader.is_some() {
            return;
        }
        own.leader = Some(Arc::clone(leader));
        other.followers.push(Arc::downgrade(self));
        self.refresh(&own);
        leader.refresh(&other);
        drop(other);
        drop(own);
        // The reader may have blocked before the join was known. Its own refresh above
        // already covers that case; this also lifts a newly promoted leader's ramp.
        // Notify after releasing the join gate: the walk takes demand locks in chain order.
        drop(join);
        leader.followers_changed();
    }
}

impl Drop for Demand {
    fn drop(&mut self) {
        let leader = self
            .links
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .leader
            .take();
        if let Some(leader) = leader {
            leader.followers_changed();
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
    /// Slots this request holds in its steady state: promoted, unramped, or queued in a
    /// lane other than read-ahead.
    weight: usize,
    /// Slots it holds while its demand is still ramping read-ahead: a full connection's
    /// depth, so an aborted seek drains at most one body per socket.
    ramp_weight: usize,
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

    /// The slots this request holds now: the ramp weight while its demand is still
    /// ramping read-ahead, the steady weight once it promotes, unramps or sits in
    /// another lane. Read at dispatch, so a state change takes effect without re-queueing.
    fn effective_weight(&self) -> usize {
        match &self.demand {
            Some(demand) if demand.is_ramping() && self.lane() == Lane::Readahead => {
                self.ramp_weight
            }
            _ => self.weight,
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
            over: AtomicUsize::new(0),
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

    /// Whether [`Self::acquire_weighted`] would admit this request right now. A snapshot, not a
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

    /// Waits for slots (capped at the total): [`Lane::Blocking`] before
    /// [`Lane::Readahead`] before [`Lane::Background`], each strictly in arrival order, and
    /// a waiter promoted by its [`Demand`] while queued moves up without losing its place.
    /// Cancel-safe: dropping a queued wait nudges admission, so waiters behind a
    /// cancelled request are served from slots that are free now instead of waiting for
    /// the next unrelated release; slots granted to a waiter that left are handed on.
    /// Holds `ramp_weight` slots while the demand is still ramping read-ahead and `weight`
    /// once it promotes, unramps or queues in another lane; a queued waiter's weight is
    /// read at dispatch, so [`Demand::unramp`] lowers it in place.
    pub(crate) async fn acquire_weighted(
        self: &Arc<Self>,
        lane: Lane,
        weight: usize,
        ramp_weight: usize,
        demand: Option<&Arc<Demand>>,
    ) -> Option<Permit> {
        let weight = weight.clamp(1, self.total.max(1));
        let ramp_weight = ramp_weight.clamp(1, self.total.max(1));
        let demand = demand.map(Arc::clone);
        if self.queued.load(Ordering::Acquire) == 0
            && let Some(taken) =
                self.take_free(current_weight(lane, weight, ramp_weight, demand.as_ref()))
        {
            return Some(Permit(Some(Arc::clone(self)), taken));
        }
        if let Some(demand) = &demand {
            // Before queueing, so the queue's lock is never held while the demand's
            // mutex is taken.
            demand.track(self);
        }
        match self.queue(lane, weight, ramp_weight, demand) {
            Either::Took(taken) => Some(Permit(Some(Arc::clone(self)), taken)),
            Either::Queued(rx) => {
                let mut wait = QueuedWait {
                    downloads: self,
                    rx: Some(rx),
                };
                wait.permit().await
            }
        }
    }

    /// The slow path of [`Self::acquire_weighted`]: takes free slots if nobody with an
    /// equal or better claim is queued, else queues the request and returns its receiver.
    fn queue(
        &self,
        lane: Lane,
        weight: usize,
        ramp_weight: usize,
        demand: Option<Arc<Demand>>,
    ) -> Either<usize> {
        let mut waiters = self.lock();
        // Re-check under the lock: a waiter may have queued since the fast path.
        if !shares_ahead(&waiters, lane, demand.as_ref())
            && let Some(taken) =
                self.take_free(current_weight(lane, weight, ramp_weight, demand.as_ref()))
        {
            drop(waiters);
            return Either::Took(taken);
        }
        let current = current_weight(lane, weight, ramp_weight, demand.as_ref());
        if lane == Lane::Readahead
            && demand.as_ref().is_some_and(|demand| demand.is_blocking())
            && !shares_ahead(&waiters, lane, demand.as_ref())
            && self.borrow(current)
        {
            drop(waiters);
            return Either::Took(current);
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
            ramp_weight,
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

    /// Takes `weight` slots, going up to a quarter over the total, for a fetch a reader
    /// waits for: after a seek, replies nobody wants any more hold their slots until
    /// they are drained. Connection limits still hold. The caller holds the waiters lock.
    fn borrow(&self, weight: usize) -> bool {
        let over = self.over.load(Ordering::Acquire);
        let room = (self.total / 4).saturating_sub(over);
        let mut free = self.free.load(Ordering::Acquire);
        loop {
            if weight > free + room {
                return false;
            }
            let from_free = weight.min(free);
            match self.free.compare_exchange_weak(
                free,
                free - from_free,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.over
                        .store(over + weight - from_free, Ordering::Release);
                    return true;
                }
                Err(actual) => free = actual,
            }
        }
    }

    fn release(self: Arc<Self>, weight: usize) {
        self.dispatch(weight);
    }

    /// Re-runs admission with no newly freed slots: a waiter whose weight dropped (an
    /// [`Demand::unramp`]) takes free slots now instead of waiting for the next release.
    /// Same ordering as [`Self::dispatch`]: only the best waiter is served, and only when
    /// it fits, so a heavy waiter is still never overtaken by lighter ones.
    fn nudge(self: &Arc<Self>) {
        self.dispatch(0);
    }

    fn dispatch(self: &Arc<Self>, mut returned: usize) {
        loop {
            let mut guard = self.lock();
            // What was lent beyond the total is paid back before anything is admitted.
            let over = self.over.load(Ordering::Acquire);
            let repaid = over.min(returned);
            self.over.store(over - repaid, Ordering::Release);
            self.free.fetch_add(returned - repaid, Ordering::AcqRel);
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
            let next = queue[at].effective_weight();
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
            let waiter = &queue[at];
            let awaited = waiter.lane == Lane::Readahead
                && waiter
                    .demand
                    .as_ref()
                    .is_some_and(|demand| demand.is_blocking());
            if !(reserved || awaited && self.borrow(next)) {
                return;
            }
            let waiter = queue.remove(at).expect("position was just peeked");
            self.queued.fetch_sub(1, Ordering::Release);
            drop(guard);
            returned = match waiter.w.send(Permit(Some(Arc::clone(self)), next)) {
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

/// A queued acquire still waiting for its permit. Dropping it before the permit arrives
/// nudges admission: the cancelled request's sender closes, and the queue re-runs so
/// waiters behind it are served from slots that are free now instead of waiting for the
/// next unrelated release (#2310).
struct QueuedWait<'a> {
    downloads: &'a Arc<Downloads>,
    rx: Option<oneshot::Receiver<Permit>>,
}

impl QueuedWait<'_> {
    /// Waits for the permit and disarms the drop nudge once the receiver delivered.
    async fn permit(&mut self) -> Option<Permit> {
        let permit = self
            .rx
            .as_mut()
            .expect("a queued wait holds its receiver")
            .await
            .ok();
        self.rx = None;
        permit
    }
}

impl Drop for QueuedWait<'_> {
    fn drop(&mut self) {
        let Some(rx) = self.rx.take() else {
            return;
        };
        // Close the sender before the nudge prunes this request. A permit already sent
        // into the receiver drops with it and releases its slots through `Permit::drop`.
        drop(rx);
        self.downloads.nudge();
    }
}

/// The weight a request holds right now: the ramp weight while its demand is still
/// ramping read-ahead, the steady weight once it promotes, unramps or queues in another
/// lane.
fn current_weight(
    lane: Lane,
    weight: usize,
    ramp_weight: usize,
    demand: Option<&Arc<Demand>>,
) -> usize {
    match demand {
        Some(demand) if demand.is_ramping() && lane == Lane::Readahead => ramp_weight,
        _ => weight,
    }
}

/// Whether a queued request that is still waiting has the same claim or a better one, so
/// a newcomer may not jump over it: its lane's rank is at least as high. Cancelled
/// waiters (their receiver is dropped) no longer block newcomers.
fn shares_ahead(waiters: &Waiters, lane: Lane, demand: Option<&Arc<Demand>>) -> bool {
    let mine = match demand {
        Some(demand) if demand.is_blocking() => Lane::Blocking,
        _ => lane,
    };
    waiters
        .queue
        .iter()
        .any(|waiter| !waiter.w.is_closed() && waiter.lane().rank() <= mine.rank())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(
        downloads: &Arc<Downloads>,
        lane: Lane,
        weight: usize,
        demand: Option<&Arc<Demand>>,
    ) -> Option<Permit> {
        let mut acquire = std::pin::pin!(downloads.acquire_weighted(lane, weight, weight, demand));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match acquire.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(permit) => permit,
            std::task::Poll::Pending => None,
        }
    }

    #[test]
    fn only_a_fetch_its_reader_waits_for_goes_over_the_capacity() {
        let downloads = Downloads::new(8);
        let abandoned = now(&downloads, Lane::Readahead, 8, None).unwrap();
        let (ahead, second, third) = (Demand::read_ahead(), Demand::blocking(), Demand::blocking());
        let stream = |demand| now(&downloads, Lane::Readahead, 1, Some(demand));
        assert!(stream(&ahead).is_none(), "read-ahead");
        assert!(
            now(&downloads, Lane::Blocking, 1, None).is_none(),
            "a hedge"
        );
        assert!(
            now(&downloads, Lane::Background, 1, None).is_none(),
            "an import"
        );
        ahead.block();
        let first = stream(&ahead).expect("a seek goes over");
        let second = stream(&second).unwrap();
        assert!(
            stream(&third).is_none(),
            "two slots are a quarter of the capacity"
        );
        assert_eq!(downloads.available_permits(), 0);
        // What it borrowed is paid back before anything else is admitted.
        drop(first);
        assert!(now(&downloads, Lane::Blocking, 1, None).is_none());
        drop(abandoned);
        assert_eq!(downloads.available_permits(), 7);
        drop(second);
        assert_eq!(downloads.available_permits(), 8);
    }

    /// The same rule for a fetch that was queued before its reader got there.
    #[tokio::test]
    async fn a_queued_fetch_goes_over_the_capacity_once_its_reader_waits() {
        let downloads = Downloads::new(8);
        let held = now(&downloads, Lane::Readahead, 8, None).unwrap();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let demands = [(); 3].map(|()| Demand::read_ahead());
        let mut waiting: Vec<_> = demands
            .iter()
            .map(|demand| Box::pin(downloads.acquire_weighted(Lane::Readahead, 1, 1, Some(demand))))
            .collect();
        for waiter in &mut waiting {
            assert!(waiter.as_mut().poll(&mut cx).is_pending(), "read-ahead");
        }
        for demand in &demands {
            demand.block();
        }
        let admitted: Vec<_> = waiting
            .iter_mut()
            .map(|waiter| waiter.as_mut().poll(&mut cx))
            .collect();
        assert!(admitted[0].is_ready() && admitted[1].is_ready());
        assert!(admitted[2].is_pending(), "a quarter is two slots");
        drop(admitted);
        assert!(waiting[2].as_mut().poll(&mut cx).is_ready());
        drop(held);
        assert_eq!(downloads.available_permits(), 8);
    }

    #[test]
    fn a_reader_does_not_go_over_the_capacity_past_an_older_one() {
        let downloads = Downloads::new(8);
        let held = now(&downloads, Lane::Readahead, 8, None).unwrap();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let (older, newer) = (Demand::blocking(), Demand::blocking());
        let mut older =
            std::pin::pin!(downloads.acquire_weighted(Lane::Readahead, 3, 3, Some(&older)));
        assert!(older.as_mut().poll(&mut cx).is_pending(), "3 do not fit");
        let mut newer =
            std::pin::pin!(downloads.acquire_weighted(Lane::Readahead, 1, 1, Some(&newer)));
        assert!(newer.as_mut().poll(&mut cx).is_pending(), "it queues");
        drop(held);
        assert!(older.as_mut().poll(&mut cx).is_ready());
        assert!(newer.as_mut().poll(&mut cx).is_ready());
    }

    #[tokio::test]
    async fn streams_overtake_waiting_background_requests() {
        let downloads = Downloads::new(1);
        let held = downloads
            .acquire_weighted(Lane::Background, 1, 1, None)
            .await;
        let background = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Background, 1, 1, None).await }
        });
        tokio::task::yield_now().await;
        let abandoned = {
            let d = Arc::clone(&downloads);
            tokio::spawn(async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await })
        };
        tokio::task::yield_now().await;
        abandoned.abort();
        let _ = abandoned.await;
        let stream = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await }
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
        let held = downloads
            .acquire_weighted(Lane::Readahead, 2, 2, None)
            .await;
        assert!(held.is_some());
        let heavy = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 9, 9, None).await }
        });
        tokio::task::yield_now().await;
        let light = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await }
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
        let held = downloads
            .acquire_weighted(Lane::Readahead, 1, 1, None)
            .await;
        let bulk = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await }
        });
        tokio::task::yield_now().await;
        let demand = Demand::read_ahead();
        let head = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&demand);
            tokio::spawn(async move {
                d.acquire_weighted(Lane::Readahead, 1, 1, Some(&demand))
                    .await
            })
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
        let held = downloads
            .acquire_weighted(Lane::Readahead, 1, 1, None)
            .await;
        let caught_up = Demand::read_ahead();
        let behind = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await }
        });
        tokio::task::yield_now().await;
        let caught_up_task = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&caught_up);
            tokio::spawn(async move {
                d.acquire_weighted(Lane::Readahead, 1, 1, Some(&demand))
                    .await
            })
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
        let held = downloads
            .acquire_weighted(Lane::Readahead, 1, 1, None)
            .await;
        let leader = Demand::read_ahead();
        let leader_task = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&leader);
            tokio::spawn(async move {
                d.acquire_weighted(Lane::Readahead, 1, 1, Some(&demand))
                    .await
            })
        };
        tokio::task::yield_now().await;
        let bulk = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await }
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
        let held = downloads
            .acquire_weighted(Lane::Readahead, 1, 1, None)
            .await;
        let bulk = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await }
        });
        tokio::task::yield_now().await;
        let leader = Demand::read_ahead();
        let joiner = Demand::read_ahead();
        joiner.follow(&leader);
        let joined_task = {
            let d = Arc::clone(&downloads);
            let demand = Arc::clone(&joiner);
            tokio::spawn(async move {
                d.acquire_weighted(Lane::Readahead, 1, 1, Some(&demand))
                    .await
            })
        };
        tokio::task::yield_now().await;
        joiner.block();

        drop(held);
        let first = joined_task.await.unwrap();
        assert!(first.is_some());
        assert!(!bulk.is_finished());
        assert!(leader.is_blocking(), "the leader is promoted as well");
    }

    /// A step back demotes its old head and the leader of its former shared flight, but
    /// not while another reader is still blocked on that flight.
    #[test]
    fn a_step_back_demotes_only_an_unshared_old_head() {
        let demand = Demand::blocking();
        demand.read_ahead_again();
        assert!(!demand.is_blocking());

        let leader = Demand::blocking();
        let follower = Demand::read_ahead();
        follower.follow(&leader);
        follower.block();
        leader.read_ahead_again();
        assert!(leader.is_blocking());
        follower.read_ahead_again();
        assert!(!follower.is_blocking());
        assert!(!leader.is_blocking());

        let leader = Demand::blocking();
        let follower = Demand::read_ahead();
        follower.follow(&leader);
        follower.block();
        leader.read_ahead_again();
        assert!(leader.is_blocking());
        drop(follower);
        assert!(!leader.is_blocking());

        // A read-ahead leader promoted only by its follower must demote with that follower.
        let leader = Demand::read_ahead();
        let follower = Demand::blocking();
        follower.follow(&leader);
        assert!(leader.is_blocking());
        follower.read_ahead_again();
        assert!(!follower.is_blocking());
        assert!(!leader.is_blocking());

        let leader = Demand::read_ahead();
        let follower = Demand::blocking();
        follower.follow(&leader);
        assert!(leader.is_blocking());
        drop(follower);
        assert!(!leader.is_blocking());
    }

    /// A follower promotes a ramping leader without making the leader's own reader blocked.
    #[test]
    fn a_follower_promotes_a_ramping_leader_without_a_direct_block() {
        let leader = Demand::read_ahead_ramping();
        let follower = Demand::blocking();
        follower.follow(&leader);
        assert!(leader.is_blocking());
        assert!(!leader.is_ramping());
        assert!(!leader.direct.load(Ordering::Acquire));
        follower.read_ahead_again();
        assert!(!leader.is_blocking());
    }

    /// A repeated join does not register a stale follower on a second leader.
    #[test]
    fn a_repeated_join_leaves_no_follower_on_the_second_leader() {
        let first = Demand::blocking();
        let second = Demand::blocking();
        let follower = Demand::read_ahead();
        follower.follow(&first);
        follower.follow(&second);
        first.read_ahead_again();
        second.read_ahead_again();
        assert!(!first.is_blocking());
        assert!(!second.is_blocking());
    }

    /// A reverse join is rejected instead of making leader notifications recurse forever.
    #[test]
    fn a_reverse_join_does_not_create_a_leader_cycle() {
        let first = Demand::read_ahead();
        let second = Demand::read_ahead();
        let third = Demand::read_ahead();
        second.follow(&first);
        third.follow(&second);

        first.follow(&third);
        first.follow(&second);

        assert!(first.links.lock().unwrap().leader.is_none());
        assert!(second.links.lock().unwrap().leader.is_some());
        assert!(third.links.lock().unwrap().leader.is_some());
        third.block();
        assert!(first.is_blocking());
        assert!(second.is_blocking());
        assert!(third.is_blocking());
        third.read_ahead_again();
        assert!(!first.is_blocking());
        assert!(!second.is_blocking());
        assert!(!third.is_blocking());
    }

    /// A ramping read-ahead waiter holds its ramp weight until it promotes, unramps or
    /// the slots free up, and each switch takes effect in place without re-queueing.
    #[tokio::test]
    async fn a_ramping_waiter_switches_weight_on_promotion_and_unramp() {
        let downloads = Downloads::new(4);
        let held = downloads
            .acquire_weighted(Lane::Blocking, 3, 3, None)
            .await
            .unwrap();
        assert_eq!(downloads.available_permits(), 1);

        // Ramp weight 4 queues while only 1 slot is free; the steady weight is 1.
        let demand = Demand::read_ahead_ramping();
        let waiter = tokio::spawn({
            let downloads = Arc::clone(&downloads);
            let demand = Arc::clone(&demand);
            async move {
                downloads
                    .acquire_weighted(Lane::Readahead, 1, 4, Some(&demand))
                    .await
            }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "4 slots are not free");

        // Promoting to blocking drops the weight to 1 and dispatches immediately.
        demand.block();
        let permit = tokio::time::timeout(std::time::Duration::from_millis(200), waiter)
            .await
            .expect("promoting to blocking switches to the steady weight")
            .unwrap()
            .unwrap();
        assert_eq!(permit.slots(), 1);
        assert_eq!(downloads.available_permits(), 0);
        drop((permit, held));
        assert_eq!(downloads.available_permits(), 4);

        // Unramping a queued ramping waiter lowers its weight in place and wakes it.
        let held = downloads
            .acquire_weighted(Lane::Blocking, 3, 3, None)
            .await
            .unwrap();
        let demand = Demand::read_ahead_ramping();
        let waiter = tokio::spawn({
            let downloads = Arc::clone(&downloads);
            let demand = Arc::clone(&demand);
            async move {
                downloads
                    .acquire_weighted(Lane::Readahead, 1, 4, Some(&demand))
                    .await
            }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "4 slots are not free");
        demand.unramp();
        let permit = tokio::time::timeout(std::time::Duration::from_millis(200), waiter)
            .await
            .expect("unramp drops the weight to 1 and dispatches immediately")
            .unwrap()
            .unwrap();
        assert_eq!(permit.slots(), 1);
        assert!(!demand.is_ramping());
        drop((permit, held));
        assert_eq!(downloads.available_permits(), 4, "no slot leaked");

        // A ramping waiter that fits takes its ramp weight, not the steady one.
        let demand = Demand::read_ahead_ramping();
        let permit = downloads
            .acquire_weighted(Lane::Readahead, 1, 4, Some(&demand))
            .await
            .unwrap();
        assert_eq!(permit.slots(), 4);
        drop(permit);
        assert_eq!(downloads.available_permits(), 4, "no slot leaked");
    }

    /// A cancelled queued request must not hold up the waiters behind it: aborting the
    /// heavy waiter nudges admission, and the light one is served from the slots that are
    /// free now, without the held permit being dropped (#2310).
    #[tokio::test]
    async fn a_cancelled_waiter_nudges_the_queue() {
        let downloads = Downloads::new(4);
        let held = downloads
            .acquire_weighted(Lane::Blocking, 2, 2, None)
            .await
            .unwrap();
        assert_eq!(downloads.available_permits(), 2);
        let heavy = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 4, 4, None).await }
        });
        tokio::task::yield_now().await;
        let light = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 1, 1, None).await }
        });
        tokio::task::yield_now().await;
        assert!(!light.is_finished(), "the heavy waiter is ahead");

        heavy.abort();
        let _ = heavy.await;
        let permit = tokio::time::timeout(std::time::Duration::from_millis(200), light)
            .await
            .expect("the light waiter is served once the heavy one is cancelled")
            .unwrap()
            .unwrap();
        assert_eq!(permit.slots(), 1);
        assert_eq!(
            downloads.available_permits(),
            1,
            "the held permit is untouched"
        );
        drop(permit);
        drop(held);
        assert_eq!(downloads.available_permits(), 4, "no slot leaked");
    }

    /// A cancelled waiter no longer blocks newcomers: with the dead waiter still queued,
    /// a new request takes the free slots instead of queueing behind it (#2310).
    #[tokio::test]
    async fn a_cancelled_waiter_does_not_block_newcomers() {
        let downloads = Downloads::new(2);
        let held = downloads
            .acquire_weighted(Lane::Blocking, 1, 1, None)
            .await
            .unwrap();
        let heavy = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire_weighted(Lane::Readahead, 2, 2, None).await }
        });
        tokio::task::yield_now().await;
        heavy.abort();
        let _ = heavy.await;

        let permit = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            downloads.acquire_weighted(Lane::Readahead, 1, 1, None),
        )
        .await
        .expect("a newcomer is not queued behind the cancelled waiter")
        .unwrap();
        assert_eq!(permit.slots(), 1);
        drop((permit, held));
        assert_eq!(downloads.available_permits(), 2, "no slot leaked");
    }
}
