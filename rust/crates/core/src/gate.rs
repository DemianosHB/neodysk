//! In-memory gate that suspends background NNTP work (queue imports, health checks,
//! watchtower) while a provider benchmark runs, so the test gets the provider's full
//! connection budget instead of contending with everything else.
//!
//! In-memory by design: a crash or restart clears it, so background work can never get
//! permanently stuck paused. Counter-based, so overlapping tests nest correctly.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The shared pause; clone freely, all clones share one counter.
#[derive(Clone, Debug, Default)]
pub struct BenchmarkGate {
    active: Arc<AtomicUsize>,
}

impl BenchmarkGate {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// True while at least one benchmark holds the gate.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.active.load(Ordering::Acquire) > 0
    }

    /// Marks a benchmark as running; dropping the returned guard releases it.
    #[must_use]
    pub fn enter(&self) -> GateGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        GateGuard { gate: self.clone() }
    }
}

/// Releases the gate on drop.
pub struct GateGuard {
    gate: BenchmarkGate,
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.gate.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpaused_by_default_and_paused_while_held() {
        let gate = BenchmarkGate::new();
        assert!(!gate.is_paused());
        let guard = gate.enter();
        assert!(gate.is_paused());
        drop(guard);
        assert!(!gate.is_paused());
    }

    #[test]
    fn overlapping_entries_nest_and_release_in_order() {
        let gate = BenchmarkGate::new();
        let first = gate.enter();
        let second = gate.enter();
        assert!(gate.is_paused());
        drop(first);
        assert!(gate.is_paused());
        drop(second);
        assert!(!gate.is_paused());
    }

    #[test]
    fn clones_share_one_counter() {
        let gate = BenchmarkGate::new();
        let clone = gate.clone();
        let guard = clone.enter();
        assert!(gate.is_paused());
        drop(guard);
        assert!(!clone.is_paused());
    }
}
