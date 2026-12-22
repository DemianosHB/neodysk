use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::Notify;

/// A global cap on provider connections, shared by every pool. Per-provider
/// `PoolConfig::max_connections` still apply on top; this caps the total across
/// all providers, so neither a provider's limit nor the sum is exceeded.
/// `None` (or 0) means no global cap.
#[derive(Debug, Default)]
pub struct Connections {
    /// 0 for no cap.
    cap: AtomicUsize,
    /// Slots reserved across every pool sharing this, connecting included.
    used: AtomicUsize,
    changed: Notify,
}

/// One reserved connection slot; dropping it frees the slot.
#[must_use = "dropping the slot frees it"]
#[derive(Debug)]
pub struct ConnectionSlot {
    owner: Arc<Connections>,
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.owner.used.fetch_sub(1, Ordering::Relaxed);
        self.owner.changed.notify_waiters();
    }
}

impl Connections {
    #[must_use]
    pub fn new(cap: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            cap: AtomicUsize::new(cap.unwrap_or(0)),
            used: AtomicUsize::new(0),
            changed: Notify::new(),
        })
    }

    /// Applies at once: a smaller cap stops new connections until enough close,
    /// a larger one lets waiting connects start.
    pub fn set_cap(&self, cap: Option<usize>) {
        let cap = cap.unwrap_or(0);
        if self.cap.swap(cap, Ordering::Relaxed) != cap {
            self.changed.notify_waiters();
        }
    }

    /// The configured cap, `None` for no cap.
    #[must_use]
    pub fn cap(&self) -> Option<usize> {
        match self.cap.load(Ordering::Relaxed) {
            0 => None,
            cap => Some(cap),
        }
    }

    /// Slots reserved across every pool sharing this.
    #[must_use]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    /// Slots a new connection may still take, `usize::MAX` when uncapped.
    #[must_use]
    pub fn free(&self) -> usize {
        match self.cap() {
            None => usize::MAX,
            Some(cap) => cap.saturating_sub(self.used()),
        }
    }

    /// Reserves one slot, `None` when the cap is reached.
    pub(crate) fn try_acquire(self: &Arc<Self>) -> Option<ConnectionSlot> {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let cap = self.cap.load(Ordering::Relaxed);
            if cap != 0 && used >= cap {
                return None;
            }
            match self.used.compare_exchange_weak(
                used,
                used + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Some(ConnectionSlot {
                        owner: Arc::clone(self),
                    });
                }
                Err(actual) => used = actual,
            }
        }
    }

    /// A future woken when the cap or its use changes; `enable` it before checking.
    pub(crate) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.changed.notified()
    }
}
