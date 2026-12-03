use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

/// Request slots shared by every provider pool. A freed slot goes to the oldest waiting
/// playback request before any background (import, health) request, so imports never
/// make a stream wait behind them; requests already admitted run to completion.
///
/// The free count and the waiter counts are atomics, so the common admission — no waiter
/// queued, slots free — takes no lock at all; the mutex only guards the waiter queues.
#[derive(Debug)]
pub struct Downloads {
    lanes: Mutex<Lanes>,
    free: AtomicUsize,
    total: usize,
    urgent_waiting: AtomicUsize,
    background_waiting: AtomicUsize,
}

type Waiter = (usize, oneshot::Sender<Permit>);

#[derive(Debug, Default)]
struct Lanes {
    urgent: VecDeque<Waiter>,
    background: VecDeque<Waiter>,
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
            lanes: Mutex::new(Lanes::default()),
            free: AtomicUsize::new(permits),
            total: permits,
            urgent_waiting: AtomicUsize::new(0),
            background_waiting: AtomicUsize::new(0),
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
    pub(crate) fn can_acquire(&self, urgent: bool, weight: usize) -> bool {
        let weight = weight.clamp(1, self.total.max(1));
        !self.queued(urgent) && self.free.load(Ordering::Acquire) >= weight
    }

    /// Whether any waiter is queued ahead of an `urgent` request.
    fn queued(&self, urgent: bool) -> bool {
        self.urgent_waiting.load(Ordering::Acquire) > 0
            || (!urgent && self.background_waiting.load(Ordering::Acquire) > 0)
    }

    /// Takes `weight` free slots without locking, if none is owed to a queued waiter.
    /// Returns `None` when the slots are gone or a waiter is queued.
    fn try_take(&self, urgent: bool, weight: usize) -> Option<usize> {
        if self.queued(urgent) {
            return None;
        }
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

    /// Waits for `weight` slots (capped at the total); `urgent` waiters are served
    /// before every background one, each lane strictly in order.
    /// Cancel-safe: slots granted to a waiter that left are handed on.
    pub(crate) async fn acquire(self: &Arc<Self>, urgent: bool, weight: usize) -> Option<Permit> {
        let weight = weight.clamp(1, self.total.max(1));
        if let Some(taken) = self.try_take(urgent, weight) {
            return Some(Permit(Some(Arc::clone(self)), taken));
        }
        let rx = {
            let mut lanes = self.lock();
            // Re-check under the lock: a waiter may have queued since the fast path.
            if let Some(taken) = self.try_take(urgent, weight) {
                return Some(Permit(Some(Arc::clone(self)), taken));
            }
            let (tx, rx) = oneshot::channel();
            let (lane, waiting) = if urgent {
                (&mut lanes.urgent, &self.urgent_waiting)
            } else {
                (&mut lanes.background, &self.background_waiting)
            };
            // Amortised sweep of waiters that gave up.
            if lane.len() >= 64 && lane.len().is_power_of_two() {
                lane.retain(|(_, w)| !w.is_closed());
            }
            lane.push_back((weight, tx));
            waiting.fetch_add(1, Ordering::Release);
            rx
        };
        rx.await.ok()
    }

    fn release(self: Arc<Self>, weight: usize) {
        let mut returned = weight;
        loop {
            let mut guard = self.lock();
            let Lanes { urgent, background } = &mut *guard;
            self.free.fetch_add(returned, Ordering::AcqRel);
            pop_closed(urgent, &self.urgent_waiting);
            pop_closed(background, &self.background_waiting);
            let (lane, waiting) = if urgent.is_empty() {
                (&mut *background, &self.background_waiting)
            } else {
                (&mut *urgent, &self.urgent_waiting)
            };
            let Some(&(next, _)) = lane.front() else {
                return;
            };
            // Reserve the front waiter's slots against concurrent lock-free admissions.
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
            let (next, waiter) = lane.pop_front().expect("front was just checked");
            waiting.fetch_sub(1, Ordering::Release);
            drop(guard);
            returned = match waiter.send(Permit(Some(Arc::clone(&self)), next)) {
                Ok(()) => 0,
                // That waiter left; disarm so its slots are handed on here, not recursively.
                Err(mut permit) => {
                    permit.0 = None;
                    next
                }
            };
        }
    }

    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Drops waiters that gave up from the front of `lane`.
fn pop_closed(lane: &mut VecDeque<Waiter>, waiting: &AtomicUsize) {
    while lane.front().is_some_and(|(_, w)| w.is_closed()) {
        lane.pop_front();
        waiting.fetch_sub(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streams_overtake_waiting_background_requests() {
        let downloads = Downloads::new(1);
        let held = downloads.acquire(false, 1).await;
        let background = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(false, 1).await }
        });
        tokio::task::yield_now().await;
        let abandoned = {
            let d = Arc::clone(&downloads);
            tokio::spawn(async move { d.acquire(true, 1).await })
        };
        tokio::task::yield_now().await;
        abandoned.abort();
        let _ = abandoned.await;
        let stream = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(true, 1).await }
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
        let held = downloads.acquire(true, 2).await;
        assert!(downloads.can_acquire(true, 1));
        assert!(!downloads.can_acquire(true, 4));
        let heavy = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(true, 9).await }
        });
        tokio::task::yield_now().await;
        let light = tokio::spawn({
            let d = Arc::clone(&downloads);
            async move { d.acquire(true, 1).await }
        });
        tokio::task::yield_now().await;
        assert!(
            !light.is_finished(),
            "free slots wait for the older heavy request"
        );
        assert!(
            !downloads.can_acquire(true, 1),
            "an older heavy waiter goes first"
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
        assert!(downloads.can_acquire(true, 9));
    }
}
