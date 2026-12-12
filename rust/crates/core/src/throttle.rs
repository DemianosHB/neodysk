//! Progressive lockout for password guessing, shared by the admin login and `WebDAV` Basic
//! auth. Each surface owns its own instance, so a stale password in one client cannot lock
//! the other surface out.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Failed sign-ins remembered per client address, and over all clients, within this window.
pub const LOGIN_WINDOW: Duration = Duration::from_mins(10);
/// Failures per address in the window that start a lockout, and over all clients.
pub const LOGIN_MAX_FAILURES: usize = 5;
pub const LOGIN_GLOBAL_MAX: usize = 50;
/// Lockout after `LOGIN_MAX_FAILURES`, doubled per extra failure, capped at `LOCKOUT_MAX`.
pub const LOCKOUT_BASE: Duration = Duration::from_secs(60);
pub const LOCKOUT_MAX: Duration = Duration::from_mins(15);
/// Cap on remembered client addresses, so a scan cannot grow the map without bound.
pub const MAX_REMEMBERED_IPS: usize = 4096;

/// Failed sign-ins per client address and overall, within [`LOGIN_WINDOW`], with a
/// progressive lockout per address and one global.
#[derive(Debug, Default)]
pub struct LoginThrottle {
    per_ip: HashMap<IpAddr, VecDeque<Instant>>,
    global: VecDeque<Instant>,
    lockouts: HashMap<IpAddr, Instant>,
    global_lockout: Option<Instant>,
    /// The latest end of any lockout, so "is one running" is O(1).
    latest_lockout: Option<Instant>,
}

impl LoginThrottle {
    fn prune(queue: &mut VecDeque<Instant>, now: Instant) {
        while queue
            .front()
            .is_some_and(|t| now.duration_since(*t) >= LOGIN_WINDOW)
        {
            queue.pop_front();
        }
    }

    /// How long the client must wait before another sign-in, if it is locked out.
    pub fn check(&mut self, ip: IpAddr, now: Instant) -> Option<Duration> {
        Self::prune(&mut self.global, now);
        if let Some(until) = self.global_lockout
            && now < until
        {
            return Some(until - now);
        }
        if let Some(until) = self.lockouts.get(&ip)
            && now < *until
        {
            return Some(*until - now);
        }
        None
    }

    /// Records a failed sign-in; enough of them within the window lock the address out,
    /// progressively, and enough overall lock out every address.
    pub fn failure(&mut self, ip: IpAddr, now: Instant) {
        Self::prune(&mut self.global, now);
        self.global.push_back(now);
        let entry = self.per_ip.entry(ip).or_default();
        Self::prune(entry, now);
        entry.push_back(now);
        if entry.len() >= LOGIN_MAX_FAILURES {
            let extra = u32::try_from(entry.len() - LOGIN_MAX_FAILURES).unwrap_or(u32::MAX);
            let until = now + lockout_for(extra);
            self.lockouts.insert(ip, until);
            self.latest_lockout = self.latest_lockout.max(Some(until));
        }
        if self.global.len() >= LOGIN_GLOBAL_MAX {
            let extra = u32::try_from(self.global.len() - LOGIN_GLOBAL_MAX).unwrap_or(u32::MAX);
            let until = now + lockout_for(extra);
            self.global_lockout = Some(until);
            self.latest_lockout = self.latest_lockout.max(Some(until));
        }
        if self.per_ip.len() > MAX_REMEMBERED_IPS {
            self.per_ip.retain(|_, q| {
                q.back()
                    .is_some_and(|t| now.duration_since(*t) < LOGIN_WINDOW)
            });
            self.lockouts.retain(|ip, _| self.per_ip.contains_key(ip));
        }
    }

    /// Whether any lockout, per address or global, is still running at `now`.
    pub fn lockout_running(&self, now: Instant) -> bool {
        self.latest_lockout.is_some_and(|until| now < until)
    }

    /// A successful sign-in forgets the address's failures.
    pub fn success(&mut self, ip: IpAddr) {
        self.per_ip.remove(&ip);
        self.lockouts.remove(&ip);
    }
}

/// The lockout for `extra` failures past the limit: [`LOCKOUT_BASE`] doubled per extra
/// failure, capped at [`LOCKOUT_MAX`].
fn lockout_for(extra: u32) -> Duration {
    let mut wait = LOCKOUT_BASE;
    for _ in 0..extra.min(8) {
        wait = wait.saturating_mul(2);
    }
    wait.min(LOCKOUT_MAX)
}

/// A [`LoginThrottle`] for a request hot path. While nothing is locked out, [`Self::check`]
/// is one atomic load: no lock, no allocation. The lock is only taken on a failed attempt, a
/// success that follows a lockout, and while a lockout is running.
#[derive(Debug, Default)]
pub struct SharedThrottle {
    /// True while some lockout may still be running. Cleared lazily by [`Self::check`].
    active: AtomicBool,
    inner: Mutex<LoginThrottle>,
}

impl SharedThrottle {
    /// How long `ip` must wait, if it is locked out. Call before evaluating credentials.
    pub fn check(&self, ip: impl FnOnce() -> IpAddr, now: Instant) -> Option<Duration> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let wait = inner.check(ip(), now);
        if wait.is_none() && !inner.lockout_running(now) {
            self.active.store(false, Ordering::Release);
        }
        drop(inner);
        wait
    }

    /// Records a failed attempt. Returns the lockout it started, if any.
    pub fn failure(&self, ip: IpAddr, now: Instant) -> Option<Duration> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.failure(ip, now);
        let wait = inner.check(ip, now);
        if inner.lockout_running(now) {
            self.active.store(true, Ordering::Release);
        }
        drop(inner);
        wait
    }

    /// Forgets `ip`'s failures after a successful attempt. Free while nothing is locked out.
    pub fn success(&self, ip: impl FnOnce() -> IpAddr) {
        if self.active.load(Ordering::Acquire) {
            self.inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .success(ip());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, last))
    }

    #[test]
    fn login_lockout_grows_progressively_and_expires() {
        let mut t = LoginThrottle::default();
        let start = Instant::now();
        let a = ip(1);
        let mut last = start;
        for i in 0..LOGIN_MAX_FAILURES {
            assert_eq!(t.check(a, start), None);
            last = start + Duration::from_secs(i as u64);
            t.failure(a, last);
        }
        // Locked out for LOCKOUT_BASE from the last failure; even a correct sign-in is
        // refused while it lasts.
        let at = start + Duration::from_secs(10);
        assert_eq!(t.check(a, at), Some(last + LOCKOUT_BASE - at));
        // The next failure doubles the lockout, from that failure's time.
        t.failure(a, at);
        let probe = start + Duration::from_secs(11);
        assert_eq!(t.check(a, probe), Some(at + LOCKOUT_BASE * 2 - probe));
        // Once the lockout and the window have passed, sign-in works again.
        let later = start + LOCKOUT_MAX + LOGIN_WINDOW + Duration::from_secs(1);
        assert_eq!(t.check(a, later), None);
        t.success(a);
        assert_eq!(t.check(a, start), None);
    }

    #[test]
    fn login_global_lockout_covers_every_address() {
        let mut t = LoginThrottle::default();
        let start = Instant::now();
        for i in 0..LOGIN_GLOBAL_MAX {
            t.failure(ip(u8::try_from(i + 1).unwrap_or(u8::MAX)), start);
        }
        assert_eq!(
            t.check(ip(200), start + Duration::from_secs(1)),
            Some(LOCKOUT_BASE.saturating_sub(Duration::from_secs(1)))
        );
        assert_eq!(
            t.check(ip(200), start + LOCKOUT_BASE + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn shared_throttle_locks_one_address_and_clears_when_idle() {
        let t = SharedThrottle::default();
        let start = Instant::now();
        let a = ip(1);
        // Hot path: nothing locked, the address is not even computed.
        assert_eq!(t.check(|| unreachable!("no lock yet"), start), None);
        for _ in 0..LOGIN_MAX_FAILURES - 1 {
            assert_eq!(t.failure(a, start), None);
        }
        let wait = t.failure(a, start).expect("the fifth failure locks out");
        assert_eq!(wait, LOCKOUT_BASE);
        assert!(t.check(|| a, start + Duration::from_secs(1)).is_some());
        assert_eq!(
            t.check(|| ip(2), start + Duration::from_secs(1)),
            None,
            "another address"
        );
        // After the lockout the flag clears and the hot path is lock-free again.
        let later = start + LOCKOUT_BASE + Duration::from_secs(1);
        assert_eq!(t.check(|| a, later), None);
        assert_eq!(t.check(|| unreachable!("flag cleared"), later), None);
    }
}
