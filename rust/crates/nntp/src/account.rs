//! The connection limit of one provider account, shared by every pool that logs in to it.
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::connections::{ConnectionSlot, Connections};
use crate::pool::State;

/// One account's connections. Two provider entries with the same login count against the
/// same limit at the provider, so their pools share this on top of their own limits. The
/// owner keeps it across settings changes: a socket of a replaced pool holds its slot
/// until it has closed.
#[derive(Default)]
pub struct Account {
    slots: Arc<Connections>,
    /// The pools on this account, asked for a connection when all slots are taken.
    pools: Mutex<Vec<Weak<Mutex<State>>>>,
}

impl Account {
    /// An account that allows `limit` connections; 0 for no limit.
    #[must_use]
    pub fn new(limit: usize) -> Arc<Self> {
        let account = Self::default();
        account.set_limit(limit);
        Arc::new(account)
    }

    /// Applies at once; a smaller limit stops new connections until enough have closed.
    pub fn set_limit(&self, limit: usize) {
        self.slots.set_cap(Some(limit));
    }

    /// The account's connection limit, `None` for no limit.
    #[must_use]
    pub fn limit(&self) -> Option<usize> {
        self.slots.cap()
    }

    /// Connections open or connecting on this account.
    #[must_use]
    pub fn used(&self) -> usize {
        self.slots.used()
    }

    /// Waits for a slot for a connection outside the pools, such as a login check, and
    /// has a pool give up a connection when none is free. Dropping it frees the slot.
    pub async fn acquire(&self) -> ConnectionSlot {
        let mut asked = false;
        loop {
            let mut changed = pin!(self.slots.notified());
            changed.as_mut().enable();
            if let Some(slot) = self.slots.try_acquire() {
                return slot;
            }
            // One is enough; a pool that is woken first may still take its slot.
            asked = asked || self.release(None);
            changed.await;
        }
    }

    pub(crate) const fn slots(&self) -> &Arc<Connections> {
        &self.slots
    }

    pub(crate) fn join(&self, pool: &Arc<Mutex<State>>) {
        let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        pools.retain(|pool| pool.strong_count() > 0);
        pools.push(Arc::downgrade(pool));
    }

    /// Has one pool other than `except` give up a connection, an idle one if there is any.
    /// The slot is free once that connection has answered its requests and said QUIT.
    /// `false` when no pool has one to spare. The caller holds no pool's state lock.
    pub(crate) fn release(&self, except: Option<&Arc<Mutex<State>>>) -> bool {
        let pools: Vec<_> = self
            .pools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|pool| except.is_none_or(|except| !Arc::ptr_eq(pool, except)))
            .collect();
        let any = |release: fn(&mut State) -> bool| {
            pools
                .iter()
                .any(|pool| release(&mut pool.lock().unwrap_or_else(PoisonError::into_inner)))
        };
        any(State::release_idle) || any(State::release_busy)
    }
}
