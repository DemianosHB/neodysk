//! #828: the persistent block list behind the sign-in throttle (migration 0044).
//!
//! The throttle in `infinidysk-core` locks an address out for minutes. This list is the
//! second line: an address that keeps failing over a longer window is refused for hours or
//! days, and the block survives a restart. [`IpBlocker`] keeps the active blocks in memory,
//! so the check on every sign-in is a lookup, and writes each block through to the database.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sqlx::FromRow;

use crate::{Db, Error, Pool, on};

/// One block as stored.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct IpBlockRow {
    /// The blocked client; an IPv6 client is blocked per /64 and written `<network>/64`.
    pub address: String,
    pub reason: String,
    /// Failed sign-ins in the window that caused the block.
    pub failed_count: i64,
    /// Unix milliseconds; `0` for a block that lasts until an admin lifts it.
    pub blocked_until: i64,
    /// Unix milliseconds.
    pub created_at: i64,
}

impl IpBlockRow {
    fn active(&self, now_ms: i64) -> bool {
        self.blocked_until == 0 || self.blocked_until > now_ms
    }
}

impl Db {
    /// Blocks that have not ended at `now_ms`, newest first.
    pub async fn ip_blocks(&self, now_ms: i64) -> Result<Vec<IpBlockRow>, Error> {
        let sql = "SELECT address, reason, failed_count, blocked_until, created_at \
                   FROM ip_blocks WHERE blocked_until = 0 OR blocked_until > $1 \
                   ORDER BY created_at DESC, address";
        Ok(on!(self, pool => sqlx::query_as(sql)
            .bind(now_ms)
            .fetch_all(pool)
            .await?))
    }

    /// Stores a block, replacing an earlier one of the same address.
    pub async fn put_ip_block(&self, row: &IpBlockRow) -> Result<(), Error> {
        let sql = "INSERT INTO ip_blocks (address, reason, failed_count, blocked_until, created_at) \
                   VALUES ($1, $2, $3, $4, $5) ON CONFLICT (address) DO UPDATE SET \
                   reason = excluded.reason, failed_count = excluded.failed_count, \
                   blocked_until = excluded.blocked_until, created_at = excluded.created_at";
        on!(self, pool => sqlx::query(sql)
            .bind(&row.address)
            .bind(&row.reason)
            .bind(row.failed_count)
            .bind(row.blocked_until)
            .bind(row.created_at)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// Lifts a block. `false` when the address had none.
    pub async fn delete_ip_block(&self, address: &str) -> Result<bool, Error> {
        let done = on!(self, pool => sqlx::query("DELETE FROM ip_blocks WHERE address = $1")
            .bind(address)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done > 0)
    }

    /// Forgets blocks that ended before `now_ms`.
    pub async fn purge_ip_blocks(&self, now_ms: i64) -> Result<u64, Error> {
        Ok(on!(self, pool => sqlx::query(
            "DELETE FROM ip_blocks WHERE blocked_until > 0 AND blocked_until <= $1")
            .bind(now_ms)
            .execute(pool)
            .await?
            .rows_affected()))
    }
}

/// How failures turn into blocks; read from `auth.ip_block` on every attempt, so a
/// settings change applies at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpBlockPolicy {
    pub enabled: bool,
    /// Failures within `window` that block the address.
    pub threshold: usize,
    pub window: Duration,
    /// How long a block lasts; `None` until an admin lifts it.
    pub duration: Option<Duration>,
}

impl Default for IpBlockPolicy {
    /// The defaults of `auth.ip_block`: 20 failures within an hour block for a day.
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 20,
            window: Duration::from_hours(1),
            duration: Some(Duration::from_hours(24)),
        }
    }
}

/// What happened to a block, for the notification and the event log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpBlockEvent {
    Blocked(IpBlockRow),
    Unblocked { address: String },
}

/// Receives block and unblock events; set by the binary.
pub type IpBlockHook = Arc<dyn Fn(IpBlockEvent) + Send + Sync>;

/// The `Retry-After` of a block with no end.
const FOREVER: Duration = Duration::from_hours(24 * 365);
/// Cap on addresses whose failures are remembered, so a scan cannot grow the map without bound.
const MAX_REMEMBERED: usize = 8192;

#[derive(Default)]
struct State {
    blocks: HashMap<IpAddr, IpBlockRow>,
    failures: HashMap<IpAddr, VecDeque<i64>>,
}

/// The persistent block list, shared by the web login and `WebDAV` Basic auth.
pub struct IpBlocker {
    db: Db,
    state: Mutex<State>,
    /// True while some block may be active, so the check on a clean instance is one load.
    any: AtomicBool,
    events: RwLock<Option<IpBlockHook>>,
}

/// The address a client is counted and blocked under: IPv6 by its /64 network, like the
/// sign-in throttle, since one host usually holds a whole /64.
#[must_use]
pub fn block_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        v4 @ IpAddr::V4(_) => v4,
    }
}

/// How a key is stored and shown: the address, plus `/64` for an IPv6 network.
#[must_use]
pub fn key_label(key: IpAddr) -> String {
    match key {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("{v6}/64"),
    }
}

/// Reads an address typed by an admin (`203.0.113.9`, `2001:db8::1`, `2001:db8:0:1::/64`)
/// as the key it is blocked under.
#[must_use]
pub fn parse_label(text: &str) -> Option<IpAddr> {
    let text = text.trim();
    let bare = text.strip_suffix("/64").unwrap_or(text);
    bare.parse().ok().map(block_key)
}

/// Unix milliseconds now.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl IpBlocker {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self {
            db,
            state: Mutex::new(State::default()),
            any: AtomicBool::new(false),
            events: RwLock::new(None),
        }
    }

    pub fn set_events(&self, hook: IpBlockHook) {
        *self.events.write().unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    fn emit(&self, event: IpBlockEvent) {
        let hook = self
            .events
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(event);
        }
    }

    /// Reads the blocks that are still active from the database and drops the ended ones.
    pub async fn load(&self) -> Result<usize, Error> {
        let now = now_ms();
        self.db.purge_ip_blocks(now).await?;
        let rows = self.db.ip_blocks(now).await?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.blocks = rows
            .into_iter()
            .filter_map(|row| Some((parse_label(&row.address)?, row)))
            .collect();
        self.any.store(!state.blocks.is_empty(), Ordering::Release);
        Ok(state.blocks.len())
    }

    /// How long `ip` stays blocked, if it is.
    #[must_use]
    pub fn check(&self, ip: IpAddr) -> Option<Duration> {
        self.check_at(ip, now_ms())
    }

    #[must_use]
    pub fn check_at(&self, ip: IpAddr, now_ms: i64) -> Option<Duration> {
        if !self.any.load(Ordering::Acquire) {
            return None;
        }
        let key = block_key(ip);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let row = state.blocks.get(&key)?;
        if row.active(now_ms) {
            return Some(match row.blocked_until {
                0 => FOREVER,
                until => Duration::from_millis(u64::try_from(until - now_ms).unwrap_or(0))
                    .max(Duration::from_secs(1)),
            });
        }
        state.blocks.remove(&key);
        self.any.store(!state.blocks.is_empty(), Ordering::Release);
        None
    }

    /// Counts one failure in memory; the block it starts, if any, is already in the list.
    fn note_failure(
        &self,
        key: IpAddr,
        policy: IpBlockPolicy,
        route: &str,
        now_ms: i64,
    ) -> Option<IpBlockRow> {
        let window = i64::try_from(policy.window.as_millis()).unwrap_or(i64::MAX);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.blocks.get(&key).is_some_and(|b| b.active(now_ms)) {
            return None;
        }
        if state.failures.len() >= MAX_REMEMBERED && !state.failures.contains_key(&key) {
            state
                .failures
                .retain(|_, q| q.back().is_some_and(|t| now_ms - t < window));
            // A scan from many addresses leaves nothing to expire: drop the address whose
            // last failure is oldest, so the map never outgrows the cap.
            if state.failures.len() >= MAX_REMEMBERED
                && let Some(oldest) = state
                    .failures
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied())
                    .map(|(k, _)| *k)
            {
                state.failures.remove(&oldest);
            }
        }
        let queue = state.failures.entry(key).or_default();
        while queue.front().is_some_and(|t| now_ms - t >= window) {
            queue.pop_front();
        }
        queue.push_back(now_ms);
        if queue.len() < policy.threshold {
            return None;
        }
        let failed = queue.len();
        state.failures.remove(&key);
        let row = IpBlockRow {
            address: key_label(key),
            reason: format!(
                "{failed} failed sign-ins within {} minutes ({route})",
                policy.window.as_secs() / 60
            ),
            failed_count: i64::try_from(failed).unwrap_or(i64::MAX),
            blocked_until: policy.duration.map_or(0, |d| {
                now_ms.saturating_add(i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            }),
            created_at: now_ms,
        };
        self.any.store(true, Ordering::Release);
        state.blocks.insert(key, row.clone());
        drop(state);
        Some(row)
    }

    /// Records a failed sign-in. Returns the block when this failure started one.
    pub async fn failure(
        &self,
        ip: IpAddr,
        policy: IpBlockPolicy,
        route: &str,
    ) -> Result<Option<IpBlockRow>, Error> {
        self.failure_at(ip, policy, route, now_ms()).await
    }

    pub async fn failure_at(
        &self,
        ip: IpAddr,
        policy: IpBlockPolicy,
        route: &str,
        now_ms: i64,
    ) -> Result<Option<IpBlockRow>, Error> {
        if !policy.enabled {
            return Ok(None);
        }
        let Some(row) = self.note_failure(block_key(ip), policy, route, now_ms) else {
            return Ok(None);
        };
        self.db.put_ip_block(&row).await?;
        self.emit(IpBlockEvent::Blocked(row.clone()));
        Ok(Some(row))
    }

    /// A successful sign-in forgets the address's failures.
    pub fn success(&self, ip: IpAddr) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failures
            .remove(&block_key(ip));
    }

    /// The active blocks, newest first.
    pub async fn list(&self) -> Result<Vec<IpBlockRow>, Error> {
        self.db.ip_blocks(now_ms()).await
    }

    /// Lifts the block of `address` (as [`parse_label`] reads it). `false` when it had none.
    pub async fn unblock(&self, address: &str) -> Result<bool, Error> {
        let Some(key) = parse_label(address) else {
            return Ok(false);
        };
        let label = key_label(key);
        let removed = self.db.delete_ip_block(&label).await?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let had = state.blocks.remove(&key).is_some();
        state.failures.remove(&key);
        self.any.store(!state.blocks.is_empty(), Ordering::Release);
        drop(state);
        if removed || had {
            self.emit(IpBlockEvent::Unblocked { address: label });
        }
        Ok(removed || had)
    }
}

/// A user name as the failure log line carries it: one token, so a crafted name cannot
/// add fields or lines. Anything outside letters, digits and `._@+-` becomes `_`.
fn log_token(user: &str) -> String {
    let token: String = user
        .chars()
        .take(64)
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if token.is_empty() {
        "-".to_owned()
    } else {
        token
    }
}

/// Logs one failed sign-in as `neodysk-auth-fail ip=<addr> user=<name> route=web|webdav`,
/// the line the `fail2ban` and `CrowdSec` examples in `deploy/` parse, then counts it towards
/// a block. `ip` is the real client address, so IPv6 clients appear in full. The password
/// never reaches this function.
pub async fn record_failure(
    blocker: &IpBlocker,
    ip: IpAddr,
    user: &str,
    route: &str,
    policy: IpBlockPolicy,
) -> Result<Option<IpBlockRow>, Error> {
    tracing::warn!(
        "neodysk-auth-fail ip={ip} user={} route={route}",
        log_token(user)
    );
    let blocked = blocker.failure(ip, policy, route).await?;
    if let Some(row) = &blocked {
        tracing::warn!(
            "neodysk-ip-blocked ip={} failed={} route={route} until={}",
            row.address,
            row.failed_count,
            row.blocked_until
        );
    }
    Ok(blocked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(duration: Option<Duration>) -> IpBlockPolicy {
        IpBlockPolicy {
            enabled: true,
            threshold: 3,
            window: Duration::from_mins(60),
            duration,
        }
    }

    async fn db() -> Db {
        let path = std::env::temp_dir().join(format!(
            "infinidysk-ipblock-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("connect")
    }

    async fn blocker() -> IpBlocker {
        IpBlocker::new(db().await)
    }

    #[tokio::test]
    async fn threshold_blocks_and_expiry_unblocks() {
        let b = blocker().await;
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let p = policy(Some(Duration::from_mins(10)));
        assert!(b.failure_at(ip, p, "web", 1_000).await.unwrap().is_none());
        assert!(b.failure_at(ip, p, "web", 2_000).await.unwrap().is_none());
        let row = b.failure_at(ip, p, "web", 3_000).await.unwrap().unwrap();
        assert_eq!(row.address, "203.0.113.9");
        assert_eq!(row.failed_count, 3);
        assert_eq!(row.blocked_until, 3_000 + 600_000);
        assert_eq!(b.check_at(ip, 4_000), Some(Duration::from_secs(599)));
        assert_eq!(b.check_at(ip, 603_000), None);
        assert_eq!(b.check_at(ip, 4_000), None, "expired blocks are dropped");
    }

    #[tokio::test]
    async fn failures_outside_the_window_do_not_count() {
        let b = blocker().await;
        let ip: IpAddr = "198.51.100.1".parse().unwrap();
        let p = policy(None);
        let hour = 3_600_000;
        for i in 0..2 {
            assert!(b.failure_at(ip, p, "web", i).await.unwrap().is_none());
        }
        assert!(
            b.failure_at(ip, p, "web", hour + 5)
                .await
                .unwrap()
                .is_none()
        );
        assert!(b.check_at(ip, hour + 6).is_none());
    }

    #[tokio::test]
    async fn blocks_survive_a_reload_and_forever_has_no_end() {
        let db = db().await;
        let first = IpBlocker::new(db.clone());
        let ip: IpAddr = "203.0.113.5".parse().unwrap();
        let p = policy(None);
        for t in 0..3 {
            first.failure_at(ip, p, "webdav", t).await.unwrap();
        }
        let second = IpBlocker::new(db);
        assert_eq!(second.load().await.unwrap(), 1);
        assert!(second.check(ip).is_some());
        assert!(second.unblock("203.0.113.5").await.unwrap());
        assert!(second.check(ip).is_none());
        assert!(!second.unblock("203.0.113.5").await.unwrap());
    }

    #[tokio::test]
    async fn ipv6_is_blocked_per_64() {
        let b = blocker().await;
        let p = policy(None);
        for (i, host) in ["2001:db8:0:1::1", "2001:db8:0:1::2", "2001:db8:0:1:ffff::3"]
            .into_iter()
            .enumerate()
        {
            b.failure_at(host.parse().unwrap(), p, "web", i64::try_from(i).unwrap())
                .await
                .unwrap();
        }
        assert!(b.check("2001:db8:0:1::99".parse().unwrap()).is_some());
        assert!(b.check("2001:db8:0:2::1".parse().unwrap()).is_none());
        let rows = b.list().await.unwrap();
        assert_eq!(rows[0].address, "2001:db8:0:1::/64");
        assert!(b.unblock("2001:db8:0:1::/64").await.unwrap());
    }

    #[test]
    fn log_tokens_are_one_word() {
        assert_eq!(log_token("ann@example.org"), "ann@example.org");
        assert_eq!(log_token("a b\nroute=x"), "a_b_route_x");
        assert_eq!(log_token(""), "-");
        assert_eq!(log_token(&"x".repeat(200)).len(), 64);
    }

    #[tokio::test]
    async fn a_scan_from_many_addresses_cannot_outgrow_the_cap() {
        let b = blocker().await;
        let p = policy(None);
        for i in 0..(MAX_REMEMBERED + 50) {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(
                u32::try_from(i).unwrap() + 0x0a00_0000,
            ));
            b.failure_at(ip, p, "web", i64::try_from(i).unwrap())
                .await
                .unwrap();
        }
        let len = b.state.lock().unwrap().failures.len();
        assert_eq!(len, MAX_REMEMBERED);
    }

    #[tokio::test]
    async fn disabled_policy_counts_nothing() {
        let b = blocker().await;
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let mut p = policy(None);
        p.enabled = false;
        for t in 0..10 {
            assert!(b.failure_at(ip, p, "web", t).await.unwrap().is_none());
        }
    }
}
