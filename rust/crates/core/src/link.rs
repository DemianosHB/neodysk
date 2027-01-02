//! Limits per access link (#1383): streams at the same time, bandwidth, data per month and
//! an end date. State only: the callers own the clock, the sockets and the database.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use uuid::Uuid;

/// How long a stream still counts after its last request ended: a seek or a reconnect
/// opens the next one a moment later.
pub const LINGER: Duration = Duration::from_secs(30);

/// A link's limits; 0 or `None` means none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub max_streams: u32,
    pub max_bytes_per_sec: u64,
    pub monthly_bytes: u64,
    /// Unix milliseconds.
    pub expires_at: Option<i64>,
}

/// The stream id of a read that only the end date applies to: a subtitle.
pub const UNCOUNTED: &str = "-";

/// Why a stream did not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The link is unknown, revoked or past its end date.
    Gone,
    Streams,
    Data,
}

impl Refused {
    /// A short text for the player and the Watchdog log.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Gone => "Link not found.",
            Self::Streams => "This link already plays as many streams as it may.",
            Self::Data => "This link used up its data for this month.",
        }
    }
}

/// The stream id of a piece of content: short, fit for a URL, and the same for every
/// release of it, so a failover does not count twice.
#[must_use]
pub fn stream_id(content: &str) -> String {
    Sha256::digest(content.as_bytes())
        .iter()
        .take(8)
        .fold(String::new(), |mut s, b| {
            use fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
}

struct Stream {
    open: u32,
    /// When the last request ended.
    released: Option<Instant>,
}

struct Link {
    limits: Limits,
    streams: HashMap<String, Stream>,
    /// The month `used` and `unsaved` count, as the clock of [`LinkMeter::new`] names it.
    month: i32,
    used: u64,
    unsaved: u64,
    /// Bytes of an earlier month that are still to be written.
    carry: Option<(i32, u64)>,
    /// The bandwidth bucket: bytes that may leave now; negative is a debt to wait out.
    tokens: f64,
    refilled: Instant,
}

impl Link {
    fn roll(&mut self, month: i32) {
        if self.month != month {
            if self.unsaved > 0 {
                self.carry = Some((self.month, self.unsaved));
            }
            (self.month, self.used, self.unsaved) = (month, 0, 0);
        }
    }

    fn prune(&mut self, now: Instant) {
        self.streams.retain(|_, s| {
            s.open > 0
                || s.released
                    .is_some_and(|at| now.saturating_duration_since(at) < LINGER)
        });
    }
}

/// Bytes counted and not yet written to the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsaved {
    pub link: Uuid,
    pub month: i32,
    pub bytes: u64,
}

/// What every usable access link may still do and has done this month.
/// Told of a request a link's limits turned down: link, reason and what was asked for.
type RefusalHook = Box<dyn Fn(Uuid, Refused, String) + Send + Sync>;

pub struct LinkMeter {
    links: Mutex<HashMap<Uuid, Link>>,
    /// The current calendar month, as `year * 100 + month`.
    month: Box<dyn Fn() -> i32 + Send + Sync>,
    refusals: OnceLock<RefusalHook>,
    /// Unwritten bytes with no link or month to hold them any more.
    closed: Mutex<Vec<Unsaved>>,
}

impl fmt::Debug for LinkMeter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkMeter").finish_non_exhaustive()
    }
}

impl LinkMeter {
    #[must_use]
    pub fn new(month: impl Fn() -> i32 + Send + Sync + 'static) -> Self {
        Self {
            links: Mutex::new(HashMap::new()),
            month: Box::new(month),
            refusals: OnceLock::new(),
            closed: Mutex::default(),
        }
    }

    fn links(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Link>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Installs the receiver of [`Self::report_refused`]; the first one stays.
    pub fn on_refused(&self, hook: impl Fn(Uuid, Refused, String) + Send + Sync + 'static) {
        let _ = self.refusals.set(Box::new(hook));
    }

    /// A request for `name` was refused outside the play route, which writes its own record.
    pub fn report_refused(&self, link: Uuid, refused: Refused, name: String) {
        if let Some(hook) = self.refusals.get() {
            hook(link, refused, name);
        }
    }

    /// The current month.
    #[must_use]
    pub fn month(&self) -> i32 {
        (self.month)()
    }

    /// Adds a link or changes its limits; counts and streams stay.
    pub fn set_limits(&self, link: Uuid, limits: Limits) {
        let month = self.month();
        self.links()
            .entry(link)
            .and_modify(|l| l.limits = limits)
            .or_insert_with(|| Link {
                limits,
                streams: HashMap::new(),
                month,
                used: 0,
                unsaved: 0,
                carry: None,
                tokens: 0.0,
                refilled: Instant::now(),
            });
    }

    /// Adds what the database holds for this month of a link.
    pub fn load_usage(&self, link: Uuid, month: i32, bytes: u64) {
        let now = self.month();
        if let Some(l) = self.links().get_mut(&link) {
            l.roll(now);
            if month == now {
                l.used = l.used.saturating_add(bytes);
            }
        }
    }

    /// Forgets a revoked or deleted link: its running streams end at their next chunk.
    pub fn remove(&self, link: Uuid) {
        let Some(l) = self.links().remove(&link) else {
            return;
        };
        let pending = l
            .carry
            .into_iter()
            .chain(Some((l.month, l.unsaved)).filter(|&(_, bytes)| bytes > 0));
        self.closed()
            .extend(pending.map(|(month, bytes)| Unsaved { link, month, bytes }));
    }

    fn closed(&self) -> std::sync::MutexGuard<'_, Vec<Unsaved>> {
        self.closed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The link's limits; `None` for a link that is not usable.
    #[must_use]
    pub fn limits(&self, link: Uuid) -> Option<Limits> {
        self.links().get(&link).map(|l| l.limits)
    }

    /// Whether the link is known and not past its end date.
    #[must_use]
    pub fn usable(&self, link: Uuid, now_ms: i64) -> bool {
        self.limits(link)
            .is_some_and(|l| l.expires_at.is_none_or(|at| now_ms < at))
    }

    /// Bytes served to the link this month.
    #[must_use]
    pub fn used(&self, link: Uuid) -> u64 {
        let month = self.month();
        self.links().get_mut(&link).map_or(0, |l| {
            l.roll(month);
            l.used
        })
    }

    /// Takes a place for a request of `stream`, freed when the returned [`Slot`] drops.
    /// Another request of a stream that already counts always gets one: it is a range, a
    /// seek, a reconnect or a failover of it, and a running stream may finish.
    #[allow(
        clippy::significant_drop_tightening,
        reason = "the lock covers the check and the change"
    )]
    pub fn acquire(
        self: &Arc<Self>,
        link: Uuid,
        stream: &str,
        now_ms: i64,
        now: Instant,
    ) -> Result<Slot, Refused> {
        let month = self.month();
        let mut links = self.links();
        let l = links.get_mut(&link).ok_or(Refused::Gone)?;
        if l.limits.expires_at.is_some_and(|at| now_ms >= at) {
            return Err(Refused::Gone);
        }
        l.roll(month);
        l.prune(now);
        if !l.streams.contains_key(stream) {
            if l.limits.monthly_bytes > 0 && l.used >= l.limits.monthly_bytes {
                return Err(Refused::Data);
            }
            let max = usize::try_from(l.limits.max_streams).unwrap_or(usize::MAX);
            if max > 0 && l.streams.len() >= max {
                return Err(Refused::Streams);
            }
        }
        let fresh = !l.streams.contains_key(stream);
        let s = l.streams.entry(stream.to_owned()).or_insert(Stream {
            open: 0,
            released: None,
        });
        s.open += 1;
        s.released = None;
        Ok(Slot {
            meter: Arc::clone(self),
            link,
            stream: stream.to_owned(),
            fresh,
        })
    }

    /// Says how long to hold `bytes` back so the link stays within its bandwidth. All
    /// streams of a link share one bucket. `None` once the link is gone or past its end
    /// date at `now_ms`. [`Self::served`] counts the bytes once they leave.
    #[allow(
        clippy::cast_precision_loss,
        reason = "a bandwidth bucket needs no exact bytes"
    )]
    #[allow(
        clippy::significant_drop_tightening,
        reason = "the lock covers the check and the change"
    )]
    pub fn take(&self, link: Uuid, bytes: u64, now_ms: i64, now: Instant) -> Option<Duration> {
        let mut links = self.links();
        let l = links.get_mut(&link)?;
        if l.limits.expires_at.is_some_and(|at| now_ms >= at) {
            return None;
        }
        let rate = l.limits.max_bytes_per_sec as f64;
        if rate <= 0.0 {
            return Some(Duration::ZERO);
        }
        let elapsed = now.saturating_duration_since(l.refilled).as_secs_f64();
        // At most one second of traffic is saved up.
        l.tokens = elapsed.mul_add(rate, l.tokens).min(rate) - bytes as f64;
        l.refilled = now;
        Some(if l.tokens < 0.0 {
            Duration::from_secs_f64(-l.tokens / rate)
        } else {
            Duration::ZERO
        })
    }

    /// Puts back what [`Self::take`] charged for bytes that were dropped before they left.
    #[allow(
        clippy::cast_precision_loss,
        reason = "one chunk is far below 2^52 bytes"
    )]
    pub fn refund(&self, link: Uuid, bytes: u64) {
        if let Some(l) = self.links().get_mut(&link) {
            l.tokens += bytes as f64;
        }
    }

    /// Counts `bytes` on their way to the player against the link's month.
    pub fn served(&self, link: Uuid, bytes: u64) {
        let month = self.month();
        if let Some(l) = self.links().get_mut(&link) {
            l.roll(month);
            l.used = l.used.saturating_add(bytes);
            l.unsaved = l.unsaved.saturating_add(bytes);
        }
    }

    /// Hands out the bytes to write; [`Self::give_back`] returns what could not be written.
    pub fn take_unsaved(&self) -> Vec<Unsaved> {
        let mut out = std::mem::take(&mut *self.closed());
        for (&link, l) in self.links().iter_mut() {
            if let Some((month, bytes)) = l.carry.take() {
                out.push(Unsaved { link, month, bytes });
            }
            if l.unsaved > 0 {
                out.push(Unsaved {
                    link,
                    month: l.month,
                    bytes: std::mem::take(&mut l.unsaved),
                });
            }
        }
        out
    }

    pub fn give_back(&self, unsaved: Unsaved) {
        match self.links().get_mut(&unsaved.link) {
            Some(l) if l.month == unsaved.month => {
                l.unsaved = l.unsaved.saturating_add(unsaved.bytes);
            }
            _ => self.closed().push(unsaved),
        }
    }
}

/// One request's place among a link's streams.
#[derive(Debug)]
pub struct Slot {
    meter: Arc<LinkMeter>,
    link: Uuid,
    stream: String,
    /// This request started the stream.
    fresh: bool,
}

impl Slot {
    #[must_use]
    pub fn stream(&self) -> &str {
        &self.stream
    }

    /// Frees the place of a request that served nothing: a stream it started itself does
    /// not linger.
    pub fn discard(mut self) {
        if !self.fresh {
            return;
        }
        if let Some(l) = self.meter.links().get_mut(&self.link)
            && l.streams.get(&self.stream).is_some_and(|s| s.open == 1)
        {
            l.streams.remove(&self.stream);
        }
        self.fresh = false;
    }

    #[must_use]
    pub const fn link(&self) -> Uuid {
        self.link
    }

    #[must_use]
    pub const fn meter(&self) -> &Arc<LinkMeter> {
        &self.meter
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(s) = self
            .meter
            .links()
            .get_mut(&self.link)
            .and_then(|l| l.streams.get_mut(&self.stream))
        {
            s.open = s.open.saturating_sub(1);
            if s.open == 0 {
                s.released = Some(Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI32, Ordering};

    use super::*;

    const NOW: i64 = 1_000;

    fn meter(limits: Limits) -> (Arc<LinkMeter>, Uuid, Arc<AtomicI32>) {
        let month = Arc::new(AtomicI32::new(202_701));
        let clock = Arc::clone(&month);
        let meter = Arc::new(LinkMeter::new(move || clock.load(Ordering::Relaxed)));
        let link = Uuid::new_v4();
        meter.set_limits(link, limits);
        (meter, link, month)
    }

    fn streams(max_streams: u32) -> Limits {
        Limits {
            max_streams,
            ..Limits::default()
        }
    }

    #[test]
    fn requests_of_one_stream_count_once_and_a_second_one_is_refused() {
        let (meter, link, _) = meter(streams(1));
        let t = Instant::now();
        let first = meter.acquire(link, "a", NOW, t).unwrap();
        let seek = meter.acquire(link, "a", NOW, t).unwrap();
        assert_eq!(
            meter.acquire(link, "b", NOW, t).unwrap_err(),
            Refused::Streams
        );
        drop(first);
        drop(seek);
        // Still counted for a moment, so that a reconnect finds its place.
        assert_eq!(
            meter.acquire(link, "b", NOW, t).unwrap_err(),
            Refused::Streams
        );
        drop(meter.acquire(link, "a", NOW, t).expect("its own place"));
        assert!(
            meter
                .acquire(link, "b", NOW, Instant::now() + LINGER)
                .is_ok()
        );
    }

    #[test]
    fn a_request_that_served_nothing_does_not_linger() {
        let (meter, link, _) = meter(streams(1));
        let t = Instant::now();
        meter.acquire(link, "a", NOW, t).unwrap().discard();
        let running = meter.acquire(link, "b", NOW, t).expect("free at once");
        // A failed seek of a running stream must not end it.
        meter.acquire(link, "b", NOW, t).unwrap().discard();
        assert_eq!(
            meter.acquire(link, "c", NOW, t).unwrap_err(),
            Refused::Streams
        );
        drop(running);
    }

    #[test]
    fn a_slot_is_freed_when_a_panic_drops_it() {
        let (meter, link, _) = meter(streams(1));
        let slot = meter.acquire(link, "a", NOW, Instant::now()).unwrap();
        let joined = std::thread::spawn(move || {
            let _slot = slot;
            panic!("the body failed");
        })
        .join();
        assert!(joined.is_err());
        assert!(
            meter
                .acquire(link, "b", NOW, Instant::now() + LINGER)
                .is_ok()
        );
    }

    #[test]
    fn a_used_up_month_refuses_new_streams_until_the_next_one() {
        let (meter, link, month) = meter(Limits {
            monthly_bytes: 100,
            ..Limits::default()
        });
        let t = Instant::now();
        let running = meter.acquire(link, "a", NOW, t).unwrap();
        meter.served(link, 150);
        assert_eq!(meter.acquire(link, "b", NOW, t).unwrap_err(), Refused::Data);
        assert!(meter.acquire(link, "a", NOW, t).is_ok(), "may finish");
        drop(running);
        month.store(202_702, Ordering::Relaxed);
        assert_eq!(meter.used(link), 0);
        assert!(meter.acquire(link, "b", NOW, t).is_ok());
    }

    #[test]
    fn stored_usage_counts_after_a_restart_and_unsaved_bytes_are_handed_out_once() {
        let (meter, link, _) = meter(Limits::default());
        meter.load_usage(link, 202_612, 7);
        meter.load_usage(link, 202_701, 40);
        meter.served(link, 2);
        assert_eq!(meter.used(link), 42);
        let unsaved = meter.take_unsaved();
        assert_eq!((unsaved.len(), unsaved[0].bytes), (1, 2));
        assert_eq!(meter.take_unsaved(), []);
        meter.give_back(unsaved[0]);
        assert_eq!(meter.take_unsaved()[0].bytes, 2);
    }

    #[test]
    fn unsaved_bytes_survive_a_new_month_and_a_revocation() {
        let (meter, link, month) = meter(Limits::default());
        meter.served(link, 5);
        month.store(202_702, Ordering::Relaxed);
        meter.served(link, 7);
        meter.remove(link);
        let unsaved = meter.take_unsaved();
        assert_eq!(
            unsaved
                .iter()
                .map(|u| (u.month, u.bytes))
                .collect::<Vec<_>>(),
            [(202_701, 5), (202_702, 7)]
        );
        meter.give_back(unsaved[0]);
        assert_eq!(meter.take_unsaved(), [unsaved[0]]);
    }

    #[test]
    fn streams_of_one_link_share_its_bandwidth_and_other_links_keep_theirs() {
        let limits = Limits {
            max_bytes_per_sec: 1_000,
            ..Limits::default()
        };
        let (meter, link, _) = meter(limits);
        let other = Uuid::new_v4();
        meter.set_limits(other, limits);
        let t = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            meter.take(link, 1_000, NOW, t),
            Some(Duration::ZERO),
            "burst"
        );
        assert_eq!(
            meter.take(link, 500, NOW, t),
            Some(Duration::from_millis(500))
        );
        assert_eq!(meter.take(link, 500, NOW, t), Some(Duration::from_secs(1)));
        assert_eq!(meter.take(other, 400, NOW, t), Some(Duration::ZERO));
    }

    #[test]
    fn bytes_that_were_never_sent_cost_no_bandwidth() {
        let (meter, link, _) = meter(Limits {
            max_bytes_per_sec: 1_000,
            ..Limits::default()
        });
        let t = Instant::now() + Duration::from_secs(1);
        assert_eq!(meter.take(link, 1_000, NOW, t), Some(Duration::ZERO));
        assert_eq!(
            meter.take(link, 2_000, NOW, t),
            Some(Duration::from_secs(2))
        );
        meter.refund(link, 2_000);
        assert_eq!(
            meter.take(link, 500, NOW, t),
            Some(Duration::from_millis(500))
        );
    }

    #[test]
    fn a_change_applies_at_once_and_an_ended_or_removed_link_is_gone() {
        let (meter, link, _) = meter(streams(1));
        let t = Instant::now();
        let _a = meter.acquire(link, "a", NOW, t).unwrap();
        meter.set_limits(link, streams(2));
        assert!(meter.acquire(link, "b", NOW, t).is_ok());
        meter.set_limits(
            link,
            Limits {
                expires_at: Some(NOW),
                ..Limits::default()
            },
        );
        assert_eq!(meter.acquire(link, "a", NOW, t).unwrap_err(), Refused::Gone);
        // A response already running ends too.
        assert_eq!(meter.take(link, 1, NOW, t), None);
        assert_eq!(
            meter.used(link),
            0,
            "nothing counts for a chunk that never left"
        );
        meter.remove(link);
        assert_eq!(meter.take(link, 1, NOW, t), None);
    }
}
