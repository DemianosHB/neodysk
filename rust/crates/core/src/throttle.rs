//! Progressive lockout for password guessing, shared by the admin login and `WebDAV` Basic
//! auth. Each surface owns its own instance, so a stale password in one client cannot lock
//! the other surface out.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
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

/// The address a client is counted under: IPv6 by its /64 network, since one host usually
/// holds a whole /64 and could otherwise rotate through it.
#[must_use]
pub fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        v4 @ IpAddr::V4(_) => v4,
    }
}

/// Failed sign-ins per client ([`client_key`]) and overall, within [`LOGIN_WINDOW`], with a
/// progressive lockout per client and one global.
///
/// The global lockout only stops clients with failures of their own in the window. A client
/// with the right password (the owner signing in, a player on `WebDAV`) is never locked out
/// by other addresses' guesses, while each fresh address of an attacker gets one guess
/// before the global lockout stops it too.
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
    /// Whether the client `ip` (a [`client_key`]) failed within the window.
    fn failed_recently(&self, ip: IpAddr, now: Instant) -> bool {
        self.per_ip
            .get(&ip)
            .and_then(VecDeque::back)
            .is_some_and(|t| now.duration_since(*t) < LOGIN_WINDOW)
    }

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
        let ip = client_key(ip);
        Self::prune(&mut self.global, now);
        if let Some(until) = self.global_lockout
            && now < until
            && self.failed_recently(ip, now)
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
    /// progressively, and enough overall lock out every address that guessed.
    pub fn failure(&mut self, ip: IpAddr, now: Instant) {
        let ip = client_key(ip);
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
            // A lockout outlives the window (up to `LOCKOUT_MAX`); keep it while it runs.
            self.lockouts
                .retain(|ip, until| self.per_ip.contains_key(ip) || now < *until);
        }
    }

    /// Whether any lockout, per address or global, is still running at `now`.
    pub fn lockout_running(&self, now: Instant) -> bool {
        self.latest_lockout.is_some_and(|until| now < until)
    }

    /// A successful sign-in forgets the address's failures.
    pub fn success(&mut self, ip: IpAddr) {
        let ip = client_key(ip);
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
    fn a_global_lockout_stops_only_addresses_that_guessed() {
        let mut t = LoginThrottle::default();
        let start = Instant::now();
        // One guess each from many addresses trips the global lockout.
        for i in 0..LOGIN_GLOBAL_MAX {
            t.failure(ip(u8::try_from(i + 1).unwrap_or(u8::MAX)), start);
        }
        let at = start + Duration::from_secs(1);
        // An address that guessed is stopped, a clean one (the owner, a player) is not.
        assert_eq!(
            t.check(ip(1), at),
            Some(LOCKOUT_BASE.saturating_sub(at - start))
        );
        assert_eq!(t.check(ip(200), at), None);
        // A fresh attacker address gets one guess, then the global lockout stops it.
        t.failure(ip(201), at);
        assert!(t.check(ip(201), at).is_some());
    }

    #[test]
    fn an_ipv6_network_counts_as_one_client() {
        let mut t = LoginThrottle::default();
        let start = Instant::now();
        let host = |net: u128, host: u128| {
            IpAddr::V6(Ipv6Addr::from((0x2001_0db8 << 96) | (net << 64) | host))
        };
        // Every guess comes from another address of the same /64.
        for i in 0..LOGIN_MAX_FAILURES {
            t.failure(host(1, i as u128), start);
        }
        assert!(t.check(host(1, 999), start).is_some(), "same /64");
        assert_eq!(t.check(host(2, 0), start), None, "another /64");
        // A sign-in from the network forgets its failures, whichever address it uses.
        t.success(host(1, 1000));
        assert_eq!(t.check(host(1, 0), start), None);
    }

    #[test]
    fn a_running_lockout_survives_the_address_cap() {
        let mut t = LoginThrottle::default();
        let start = Instant::now();
        let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        for _ in 0..LOGIN_MAX_FAILURES + 4 {
            t.failure(a, start);
        }
        // The window passes while the lockout (doubled four times) still runs; a scan of
        // fresh addresses then crosses the cap and prunes stale failures.
        let later = start + LOGIN_WINDOW + Duration::from_secs(1);
        for i in 0..=MAX_REMEMBERED_IPS {
            // One address per /64: a whole /64 counts as one client.
            let v6 = Ipv6Addr::from((u128::try_from(i).unwrap() + 1) << 64);
            t.failure(IpAddr::V6(v6), later);
        }
        assert!(t.check(a, later).is_some(), "still locked out");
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
