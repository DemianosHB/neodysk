//! Seekable reads over a file's Usenet segments, fetched ahead of the reader in order.

mod cache;
mod disk;
mod gaps;
mod geometry;
pub mod readahead;

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use infinidysk_core::repair::Omitted;
use infinidysk_core::trace::{Event, Probe, Step, Trace};
use infinidysk_core::wait::{Stage, Wait, Watch};
use infinidysk_nntp::{Client, Demand, Error, Expect, Placement, Progress, RepairKey, Workload};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Sleep, sleep_until};

pub use cache::{Cache, CacheConfig, CacheStats, DiskConfig};
pub use disk::{DiskStats, RESERVE, free_space};
pub use gaps::{GapPlan, Gaps};
pub use geometry::{GeometryCache, HealedGeometry};

/// Least segments fetched ahead right after opening or a far seek, capping the opening
/// floor for large segments.
const MIN_INITIAL_AHEAD: usize = 8;
/// Opening read-ahead byte floor for segments below [`RAMP_SEGMENT_BYTES`] on open-ended
/// reads. Covers a 2 s playback startup buffer at 25 Mbps (6.25 MB) plus worst-case
/// intra-segment start alignment in a single wave, while keeping cold probes and short
/// seeks well below full steady-state prefetch.
const SMALL_INITIAL_AHEAD_BYTES: u64 = 8_000_000;
/// Progressive ramp multiplier (`5 / 2 = 2.5x` delivered bytes) for open-ended reads:
/// reaches 20 MB ahead at 8 MB delivered and full steady-state read-ahead at 24 MB.
const RAMP_NUM: u64 = 5;
const RAMP_DEN: u64 = 2;
/// Cached opening reads stay lazy (one segment in flight, no prewarm) until the caller
/// actually reads past this many delivered bytes, keeping warm header/open probes at zero
/// provider traffic. The memory tier only: disk-cache hits keep their normal semantics.
const LAZY_CACHE_BYTES: u64 = 2_000_000;
/// Open-ended read-ahead caps its per-connection pipeline depth while delivered bytes are
/// below this threshold, then restores full depth for steady-state throughput.
const PIPELINE_RAMP_BYTES: u64 = 12_000_000;
/// Opening read-ahead byte floor for segments at least [`RAMP_SEGMENT_BYTES`] large.
const INITIAL_AHEAD_BYTES: u64 = 16 * 1024 * 1024;
/// Segments at least this large open with [`INITIAL_AHEAD_BYTES`] instead of
/// [`SMALL_INITIAL_AHEAD_BYTES`].
const RAMP_SEGMENT_BYTES: u64 = 1024 * 1024;
/// Reads shorter than this (to end of file) do not prewarm connections.
const MIN_PREWARM_BYTES: u64 = 8 * 1024 * 1024;
/// How long a bulk read waits before it retries while another reader is queued for
/// budget bytes (#473).
const BULK_YIELD: Duration = Duration::from_millis(100);
/// A head fetch slower than this multiple of the reader's median fetch time, and at
/// least [`MIN_HEDGE_DELAY`], is raced by a duplicate once a later segment has arrived,
/// or sooner while it still waits for a response and the preferred provider has room.
const HEDGE_FACTOR: u32 = 2;
const MIN_HEDGE_DELAY: Duration = Duration::from_millis(500);
/// Shortest silence that makes a body transfer hedgeable. A live provider sends a
/// body in small, steady reads; a longer gap is a lost connection or a stuck provider.
const MIN_TRANSFER_STALL: Duration = Duration::from_secs(1);
/// How long a cold window's head gets to deliver its first byte before it is raced.
const COLD_RACE_DELAY: Duration = Duration::from_millis(250);
/// How long a read-ahead fetch may wait on its provider connection without a reply
/// before a duplicate races it, so a stalled successor is already re-fetched when the
/// reader reaches it instead of stalling it for as long as its own hedge takes.
const READ_AHEAD_HEDGE_DELAY: Duration = COLD_RACE_DELAY;
/// How long a read-ahead body may go without a byte before a duplicate may race it, at
/// least. A live provider sends a body in small, steady reads, so a gap this long is a
/// lost connection; the race starts only when the provider is shown to be alive (see
/// [`Stream::provider_alive`]), so a slow provider is not raced.
const READ_AHEAD_SILENCE: Duration = Duration::from_millis(1500);
/// Read-ahead races per reader by default: segments ahead of the reader whose provider
/// has not answered yet are raced by a duplicate request.
pub const DEFAULT_READ_AHEAD_HEDGES: u32 = 2;
/// Allowed read-ahead races: `0` turns them off, so a stalled successor is only raced
/// once the reader waits on it.
pub const READ_AHEAD_HEDGES_RANGE: std::ops::RangeInclusive<u32> = 0..=8;
/// Read-ahead races allowed at once, so a stalled window cannot fan out connections.
const MAX_READ_AHEAD_HEDGES: usize = 2;
/// Fetch times kept for the median.
const LATENCY_SAMPLES: usize = 32;
/// How often a late head checks again for a later arrival or spare capacity.
const HEDGE_RECHECK: Duration = Duration::from_millis(50);
/// Traced reads sample their read-ahead this often, while being read.
const SAMPLE_EVERY: Duration = Duration::from_secs(1);
/// Fetches at the front of the window whose bodies stream in as they arrive, so the
/// next segment's first bytes are ready when the reader gets there. The rest arrive
/// whole: streaming them too would hold a second copy of each body, outside the
/// budget, until it is read.
const STREAMED_FETCHES: usize = 2;

/// Why a segment was zero-filled: no provider has it, or every copy fails to decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Missing,
    Corrupt,
}

/// Told the layout index of every segment zero-filled for a [`Fault`].
pub type Report = Arc<dyn Fn(usize, Fault) + Send + Sync>;

/// Admit a segment before reading repairs, caches, filler or providers.
pub type Access = Arc<
    dyn for<'a> Fn(&'a str) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>
        + Send
        + Sync,
>;

/// Bytes standing in for a segment no provider can serve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filler {
    #[default]
    Zeros,
    /// MPEG-TS null packets, which demuxers drop and resync after.
    Ts188,
    /// M2TS null packets: a zero 4-byte timestamp before each MPEG-TS packet.
    Ts192,
}

const TS_NULL_HEADER: [u8; 4] = [0x47, 0x1F, 0xFF, 0x10];

impl Filler {
    /// The filler for a file named `name`, by extension.
    pub fn for_name(name: &str) -> Self {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        if ext.eq_ignore_ascii_case("ts") {
            Self::Ts188
        } else if ext.eq_ignore_ascii_case("m2ts") || ext.eq_ignore_ascii_case("mts") {
            Self::Ts192
        } else {
            Self::Zeros
        }
    }

    /// `size` bytes for a gap at file offset `at`. Packets cut by the gap's edges stay
    /// zero: marking them null would make a demuxer drop real bytes around the gap.
    pub fn fill(self, at: u64, size: usize) -> Vec<u8> {
        let mut out = vec![0; size];
        let (packet, prefix) = match self {
            Self::Zeros => return out,
            Self::Ts188 => (188_usize, 0),
            Self::Ts192 => (192, 4),
        };
        let skew = usize::try_from(at % packet as u64).expect("below the packet size");
        let first = (packet - skew) % packet;
        for start in (first..).step_by(packet).take_while(|s| s + packet <= size) {
            let header = start + prefix;
            out[header..header + 4].copy_from_slice(&TS_NULL_HEADER);
            out[header + 4..start + packet].fill(0xFF);
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct Segment {
    /// Without angle brackets.
    pub message_id: String,
    /// Exact decoded size.
    pub size: u64,
    /// Where the layout puts the article in its posted file; a provider serving a copy
    /// posted elsewhere then fails over to one that fits.
    pub expect: Option<Expect>,
    /// The layout's sizes are measured, so a copy that fits nowhere is corrupt. Without
    /// it a fitting copy is only preferred, and with none the provider's copy is played.
    /// A provider quorum measuring the posted geometry heals an untrusted run: from
    /// then on its segments are expected where they are posted.
    pub trusted: bool,
}

/// A file's segments in order.
#[derive(Debug)]
pub struct Layout {
    segments: Vec<Segment>,
    /// Cumulative end offset of each segment.
    ends: Vec<u64>,
    omitted: HashMap<usize, Omitted>,
}

impl Layout {
    pub fn new(segments: Vec<Segment>) -> Self {
        let ends = segments
            .iter()
            .scan(0_u64, |end, segment| {
                *end = end.saturating_add(segment.size);
                Some(*end)
            })
            .collect();
        Self {
            segments,
            ends,
            omitted: HashMap::new(),
        }
    }

    /// Attach trusted source identities only to exact, omitted layout slots.
    pub fn with_omitted(
        mut self,
        keys: impl IntoIterator<Item = (usize, Omitted)>,
    ) -> io::Result<Self> {
        for (index, key) in keys {
            let Some(segment) = self.segments.get(index) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "omitted segment index",
                ));
            };
            if !segment.message_id.is_empty()
                || !segment.trusted
                || segment.expect.map(|expect| expect.offset) != Some(key.range.start)
                || key.range.is_empty()
                || segment.size != key.range.len()
                || key.range.end > key.file_length
                || key.generation < 0
                || self.omitted.insert(index, key).is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "omitted segment identity",
                ));
            }
        }
        Ok(self)
    }

    pub fn len(&self) -> u64 {
        self.ends.last().copied().unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn start(&self, index: usize) -> u64 {
        index.checked_sub(1).map_or(0, |prev| self.ends[prev])
    }

    /// Exclusive segment end for the half-open byte range ending at `end`.
    fn end_index(&self, end: u64) -> usize {
        match end.min(self.len()) {
            0 => 0,
            end => self.locate(end - 1) + 1,
        }
    }

    /// Segment holding `offset`, which must be below [`len`](Self::len).
    fn locate(&self, offset: u64) -> usize {
        self.ends.partition_point(|&end| end <= offset)
    }
}

/// Connections one playback session may use at once, on top of the global pool (#569).
///
/// A permit is held only while a fetch is on the wire and never while waiting for another
/// permit of the same session, so a reader waiting on its own read-ahead cannot deadlock:
/// every holder finishes on its own and hands the permit to the next fetch in line (first
/// come, first served). A hedge never waits for a permit; it is skipped when none is free.
#[derive(Debug, Clone)]
pub struct ConnectionCap {
    semaphore: Arc<Semaphore>,
    limit: usize,
}

impl ConnectionCap {
    /// A cap of `limit` connections, or `None` for 0, which means unlimited and costs
    /// nothing.
    #[must_use]
    pub fn new(limit: u32) -> Option<Self> {
        let limit = usize::try_from(limit)
            .unwrap_or(usize::MAX)
            .min(Semaphore::MAX_PERMITS);
        (limit > 0).then(|| Self {
            semaphore: Arc::new(Semaphore::new(limit)),
            limit,
        })
    }

    /// Connections the session may hold at once.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }

    /// Connections the session can take now.
    #[must_use]
    pub fn available(&self) -> usize {
        self.semaphore.available_permits()
    }

    async fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore).acquire_owned().await.ok()
    }

    fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore).try_acquire_owned().ok()
    }
}

/// Takes the session's permit for one fetch, if it has a cap.
async fn connection_permit(cap: Option<&ConnectionCap>) -> Option<OwnedSemaphorePermit> {
    match cap {
        Some(cap) => cap.acquire().await,
        None => None,
    }
}

/// Decoded bytes all readers sharing it may hold, from before a segment's request until
/// the reader moves past it. Waiters are served first come, first served; a segment
/// larger than the whole budget waits until nothing else is held.
///
/// Only read-ahead waits: a segment a read is blocked on stops waiting and goes over
/// budget, so readers that hold their read-ahead without reading (an idle handle, a
/// client blocked on another file) can slow others but never freeze them.
/// Under contention a reader with ample ready data can defer refilling its
/// window. No reader reserves a share or gives up leases it already holds.
#[derive(Debug, Clone)]
pub struct Budget {
    semaphore: Arc<Semaphore>,
    bytes: usize,
    waiting: Arc<AtomicUsize>,
    account: Account,
    #[cfg(test)]
    waiter_entered: Arc<Notify>,
}

#[derive(Clone, Debug, Default)]
struct Account {
    usage: Arc<Mutex<Usage>>,
    /// Set on a playback reader's private clone. Its fetches share the identity.
    reader: Option<u64>,
}

#[derive(Debug, Default)]
struct Usage {
    next_reader: u64,
    playback: Share,
    other: Share,
    readers: HashMap<u64, Share>,
}

#[derive(Debug, Default)]
struct Share {
    bytes: usize,
    waiting: usize,
}

impl Account {
    fn usage(&self) -> std::sync::MutexGuard<'_, Usage> {
        self.usage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep one entry per playback reader holding or waiting for bytes. Strict and
    /// bulk analysis share the semaphore but cannot make playback yield.
    fn update(&self, change: impl Fn(&mut Share)) {
        let mut usage = self.usage();
        let Some(id) = self.reader else {
            change(&mut usage.other);
            return;
        };
        change(&mut usage.playback);
        let share = usage.readers.entry(id).or_default();
        change(share);
        if share.bytes == 0 && share.waiting == 0 {
            usage.readers.remove(&id);
        }
    }
}

impl Budget {
    /// Return the advisory window and our charged bytes while a different
    /// playback reader waits. Stop extending if we already exceed our share.
    fn refill_limit(&self) -> Option<(usize, usize)> {
        let id = self.account.reader?;
        if self.waiters() == 0 {
            return None;
        }
        let usage = self.account.usage();
        let own = usage.readers.get(&id)?;
        if usage.playback.waiting <= own.waiting {
            return None;
        }
        // The successful lookup above guarantees at least this reader in the map.
        let share = self.bytes.saturating_sub(usage.other.bytes) / usage.readers.len();
        Some((if own.bytes > share { 0 } else { share }, own.bytes))
    }

    fn hold(&self, permit: OwnedSemaphorePermit, watch: Option<Arc<Watch>>) -> Held {
        let bytes = permit.num_permits() as u64;
        if let Some(watch) = &watch {
            watch.hold(bytes);
        }
        self.account.update(|s| s.bytes += permit.num_permits());
        Held {
            permit,
            bytes,
            watch,
            account: self.account.clone(),
        }
    }

    pub fn new(bytes: usize) -> Self {
        let bytes = bytes.clamp(1, Semaphore::MAX_PERMITS);
        Self {
            semaphore: Arc::new(Semaphore::new(bytes)),
            bytes,
            waiting: Arc::default(),
            account: Account::default(),
            #[cfg(test)]
            waiter_entered: Arc::default(),
        }
    }

    /// Largest single lease: a lease is a u32, and any real segment is far below that.
    fn max_lease(&self) -> u32 {
        u32::try_from(self.bytes).unwrap_or(u32::MAX)
    }

    /// Bytes a new lease can take now: not held by a reader and not reserved for a
    /// waiting one.
    pub fn available(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// Bytes held by completed leases; excludes bytes reserved for a waiting lease.
    pub fn held(&self) -> usize {
        let usage = self.account.usage();
        usage.playback.bytes + usage.other.bytes
    }

    /// All bytes the budget holds, held or not.
    pub const fn capacity(&self) -> usize {
        self.bytes
    }

    /// Lease acquisitions waiting for bytes to free up.
    pub fn waiters(&self) -> usize {
        self.waiting.load(Ordering::Relaxed)
    }
}

/// Counts a reader waiting on the [`Budget`] until dropped.
struct Waiting<'a>(&'a Budget);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.account.update(|s| s.waiting -= 1);
        self.0.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Budget one segment holds, counted on its reader's [`Watch`] until dropped.
struct Held {
    permit: OwnedSemaphorePermit,
    bytes: u64,
    watch: Option<Arc<Watch>>,
    account: Account,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.account
            .update(|s| s.bytes -= self.permit.num_permits());
        if let Some(watch) = &self.watch {
            watch.release(self.bytes);
        }
    }
}

/// One fetch's claim on the [`Budget`], taken only after the previous fetch of the same
/// reader took its own, so a reader's segments acquire in order and its head is never
/// starved by segments queued behind it.
struct Lease {
    budget: Budget,
    bytes: u32,
    previous: Option<oneshot::Receiver<()>>,
    acquired: oneshot::Sender<()>,
    /// Fires when the reader blocks on this segment: stop waiting, fetch unbudgeted.
    urgent: Arc<Notify>,
    watch: Option<Arc<Watch>>,
}

impl Lease {
    async fn acquire(self) -> Option<Held> {
        let Self {
            budget,
            bytes,
            previous,
            acquired,
            urgent,
            watch,
        } = self;
        // Keep the reader counted through the handoff to Held.
        let mut waiting = None;
        let wait = async {
            if let Some(previous) = previous {
                // An error means the previous fetch is gone, which also unblocks this one.
                let _ = previous.await;
            }
            let semaphore = Arc::clone(&budget.semaphore);
            if let Ok(permit) = Arc::clone(&semaphore).try_acquire_many_owned(bytes) {
                return Some(permit);
            }
            budget.waiting.fetch_add(1, Ordering::Relaxed);
            budget.account.update(|s| s.waiting += 1);
            waiting = Some(Waiting(&budget));
            #[cfg(test)]
            budget.waiter_entered.notify_one();
            semaphore.acquire_many_owned(bytes).await.ok()
        };
        let permit = tokio::select! {
            biased;
            permit = wait => permit,
            () = urgent.notified() => None,
        };
        let _ = acquired.send(());
        permit.map(|permit| budget.hold(permit, watch))
    }
}

/// A segment's bytes, their budget lease, and whether they are filler.
type Fetched = (Bytes, Option<Held>, bool);
type FetchResult = io::Result<(Fetched, Duration)>;

/// A running fetch or its retained result. Fairness inspection may collect a finished
/// task before demand; the normal reader still consumes that result exactly once.
enum FetchTask {
    Running(JoinHandle<FetchResult>),
    Ready(Box<FetchResult>),
    Taken,
}

impl FetchTask {
    fn new(task: JoinHandle<FetchResult>) -> Self {
        Self::Running(task)
    }

    fn is_finished(&self) -> bool {
        match self {
            Self::Running(task) => task.is_finished(),
            _ => true,
        }
    }

    fn abort(&self) {
        if let Self::Running(task) = self {
            task.abort();
        }
    }

    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<FetchResult> {
        match std::mem::replace(self, Self::Taken) {
            Self::Running(mut task) => match Pin::new(&mut task).poll(cx) {
                Poll::Pending => {
                    *self = Self::Running(task);
                    Poll::Pending
                }
                Poll::Ready(result) => {
                    Poll::Ready(result.unwrap_or_else(|error| Err(io::Error::other(error))))
                }
            },
            Self::Ready(result) => Poll::Ready(*result),
            Self::Taken => Poll::Ready(Err(io::Error::other("attempted to poll a consumed fetch"))),
        }
    }

    fn completed(&mut self) -> Option<&FetchResult> {
        if let Self::Running(task) = self
            && task.is_finished()
        {
            let mut cx = Context::from_waker(std::task::Waker::noop());
            let Poll::Ready(result) = self.poll(&mut cx) else {
                return None;
            };
            *self = Self::Ready(Box::new(result));
        }
        match self {
            Self::Ready(result) => Some(result),
            _ => None,
        }
    }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "`waited`, `timeout_retried`, `hedged` and `silent` each track one independent fetch state"
)]
struct Fetch {
    /// Also yields how long the request itself took, for the hedge threshold.
    task: FetchTask,
    started: Instant,
    /// The reader has needed this fetch as its head.
    waited: bool,
    /// This segment already used its one retry after a final-article transfer timeout.
    timeout_retried: bool,
    /// Bytes of a fetch the reader was already waiting on when it started, served
    /// before the whole article is in.
    partial: Option<Partial>,
    /// Its lease's [`Lease::urgent`], until fired.
    urgent: Option<Arc<Notify>>,
    /// Its request's demand, promoted in `poll_head` once the reader blocks here, so the
    /// fetch is served in the blocking lane (#386, #487).
    demand: Arc<Demand>,
    /// What it waits on, for pre-response hedging and the reader's [`Watch`].
    wait: Option<Arc<Wait>>,
    /// Duplicate request racing this fetch while it stalls;
    /// unbudgeted, so its bytes wait here outside the budget until the segment is read.
    hedge: Option<JoinHandle<io::Result<(Bytes, bool)>>>,
    /// The fetch was already replaced by its hedge's bytes, so its own time is no fetch
    /// time to compare later fetches with.
    hedged: bool,
    /// When its racing duplicate started, for how long a win took.
    hedge_at: Option<Instant>,
    /// The duplicate was started for a body that went silent on a provider that still
    /// answers other requests, so its win says nothing against that provider.
    silent: bool,
    /// Set by whoever gets there first: the task once it holds its connection permit and
    /// may request, or a step back that withdraws it while it still waits.
    claimed: Arc<AtomicBool>,
}

/// Whether a segment's bytes may reach the reader before the article has fully decoded and
/// any posted CRC has been checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArticleDelivery {
    /// Bytes stream in as they arrive, so a segment is readable before it completes.
    Streamed,
    /// Nothing is served until the whole article decoded and its posted CRC matched.
    Whole,
}

struct Partial {
    rx: mpsc::UnboundedReceiver<(usize, Bytes)>,
    /// Received chunks in arrival order, each with its offset in the article; together
    /// they hold the bytes from 0 to [`Partial::received`].
    chunks: VecDeque<(usize, Bytes)>,
    /// The fetch's [`Progress::wanted`], set once it is among the first
    /// [`STREAMED_FETCHES`] of the window.
    wanted: Arc<AtomicBool>,
    /// Ranges of the article the reader has taken, sorted and merged; a seek can start
    /// one anywhere in the segment.
    served: Vec<std::ops::Range<usize>>,
    /// A new response began after the reader took bytes of an earlier one, so nothing
    /// more streams: the whole body is awaited and compared with what was served.
    stopped: bool,
}

impl Partial {
    /// Bytes received so far, from the article's start.
    fn received(&self) -> usize {
        self.chunks.back().map_or(0, |(at, chunk)| at + chunk.len())
    }

    /// Drains the progress channel into `chunks`.
    fn poll(&mut self, cx: &mut Context<'_>) {
        while let Poll::Ready(Some((at, chunk))) = self.rx.poll_recv(cx) {
            // A retry, on this provider or another, resends from offset 0. Its bytes
            // may differ from the response that failed.
            if at == 0 && self.received() > 0 && !self.stopped {
                match self.served.last() {
                    None => self.chunks.clear(),
                    Some(last) => {
                        self.stopped = true;
                        self.truncate(last.end);
                    }
                }
            }
            if self.stopped {
                continue;
            }
            if let Some(seen) = self.received().checked_sub(at)
                && let Some(new) = chunk.get(seen..)
                && !new.is_empty()
            {
                self.chunks.push_back((at + seen, chunk.slice(seen..)));
            }
        }
    }

    /// Drops everything past `end`.
    fn truncate(&mut self, end: usize) {
        while self.chunks.back().is_some_and(|(at, _)| *at >= end) {
            self.chunks.pop_back();
        }
        if let Some((at, chunk)) = self.chunks.back_mut()
            && *at + chunk.len() > end
        {
            *chunk = chunk.slice(..end - *at);
        }
    }

    /// Records that the reader took `range` of the streamed bytes.
    fn serve(&mut self, range: std::ops::Range<usize>) {
        self.served.push(range);
        self.served.sort_unstable_by_key(|r| r.start);
        self.served.dedup_by(|next, kept| {
            let joins = next.start <= kept.end;
            if joins {
                kept.end = kept.end.max(next.end);
            }
            joins
        });
    }

    /// Whether `body`, the whole article, holds every byte already served.
    fn served_from(&self, body: &[u8]) -> bool {
        self.served
            .iter()
            .all(|range| self.matches(range.clone(), body))
    }

    /// Whether the received chunks hold exactly `body`'s bytes over `range`.
    fn matches(&self, mut range: std::ops::Range<usize>, body: &[u8]) -> bool {
        for &(at, ref chunk) in &self.chunks {
            if range.start >= range.end {
                return true;
            }
            let end = at + chunk.len();
            if end <= range.start {
                continue;
            }
            let (from, to) = (range.start.max(at), range.end.min(end));
            if to > from && body.get(from..to) != Some(&chunk[from - at..to - at]) {
                return false;
            }
            range.start = range.start.max(to);
        }
        range.start >= range.end
    }
}

/// Read-ahead progress shared by consecutive readers of one file and client.
///
/// The last position and delivered-byte count let a reader that starts exactly where its
/// predecessor stopped keep the grown window. Any other start uses the opening floor.
#[derive(Clone, Debug, Default)]
pub struct Pace(Arc<Mutex<PaceState>>);

#[derive(Debug, Default)]
struct PaceState {
    pos: u64,
    delivered: u64,
    /// Identifies the reader currently allowed to publish progress. A newer reader takes
    /// this over atomically, so an older or parallel reader cannot overwrite its state.
    owner: u64,
    /// When progress was last published, for the registry's expiry.
    active: Option<std::time::Instant>,
}

impl Pace {
    /// When a reader last published progress here; `None` before the first byte.
    #[must_use]
    pub fn last_active(&self) -> Option<std::time::Instant> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).active
    }

    /// Takes ownership of this pace, inheriting progress only at the exact last position.
    /// Only one of two parallel successors gets the previous reader's owner token.
    fn acquire(&self, pos: u64) -> (u64, u64) {
        static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
        // Zero means "not acquired yet" on a reader. Skip it even after the counter wraps.
        let owner = loop {
            let owner = NEXT_OWNER.fetch_add(1, Ordering::Relaxed);
            if owner != 0 {
                break owner;
            }
        };
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let delivered = if state.pos == pos {
            std::mem::take(&mut state.delivered)
        } else {
            state.delivered = 0;
            0
        };
        state.pos = pos;
        state.owner = owner;
        drop(state);
        (owner, delivered)
    }

    /// Publishes progress only while this reader still owns the shared pace.
    fn record(&self, owner: u64, pos: u64, delivered: u64) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.owner == owner {
            state.pos = pos;
            state.delivered = delivered;
            state.active = Some(std::time::Instant::now());
        }
    }
}

/// [`AsyncRead`] + [`AsyncSeek`] over a [`Layout`]. A seek inside the current window
/// keeps the segments already in flight.
#[allow(
    clippy::struct_excessive_bools,
    reason = "`prewarm`, `strict`, `bulk` and `bounded` each switch one independent read mode"
)]
pub struct SegmentReader {
    client: Arc<Client>,
    layout: Arc<Layout>,
    prefetch: usize,
    /// The ramp for open-ended playback may grow past the ordinary window.
    sequential_prefetch: usize,
    prewarm: bool,
    /// Background-priority reads that fail instead of filling, padding or cutting.
    strict: bool,
    /// Reads count no damage: see [`Self::uncounted`].
    uncounted: bool,
    /// Whether segments stream in as they arrive or only once verified.
    delivery: ArticleDelivery,
    budget: Option<Budget>,
    /// Connections this session may use at once; `None` is unlimited.
    cap: Option<ConnectionCap>,
    cache: Option<Arc<Cache>>,
    /// Segments ahead of the reader whose stalled fetch is raced by a duplicate.
    read_ahead_hedges: u32,
    /// Segments from here on are fetched only when read: the caller's range ends before.
    end: usize,
    /// The caller's range end in bytes, so `end` can be recomputed if the run heals.
    end_at: u64,
    /// The caller's range ends before the file does, so it is read whole: the window
    /// opens fully at once unless [`Self::with_paced_read_ahead`] overrides that.
    bounded: bool,
    /// Don't retry a deferred target on every small read of the same segment.
    deferred: Option<usize>,
    /// Bounded player ranges grow with delivered bytes too, capped at `prefetch`.
    paced_read_ahead: bool,
    /// Progress handed between consecutive readers of one file and client, and this
    /// reader's ownership token once its opening window aligns.
    pace: Option<Pace>,
    pace_owner: u64,
    /// The pace is kept at a wrapper's offsets, which [`Self::pace_at`] supplies.
    outer_pace: bool,
    /// Delivered bytes inherited through [`Self::pace_at`], for the window yet to open.
    carried: u64,
    /// Explicit bounded flag from an archive wrapper whose inner layout extends past the
    /// caller's logical end (trailing headers, footers, other members); `None` derives it
    /// from [`Self::end_at`] against the file's length.
    bounded_override: Option<bool>,
    /// Fires once the newest scheduled fetch holds its budget.
    acquired: Option<oneshot::Receiver<()>>,
    pos: u64,
    /// Fetches for segments `head..next`, in order.
    pending: VecDeque<Fetch>,
    head: usize,
    next: usize,
    /// Bytes delivered to the caller since the window last reset on an out-of-window seek.
    consumed_bytes: u64,
    /// Opening read-ahead segment cap for segments at least [`RAMP_SEGMENT_BYTES`] large.
    initial: usize,
    /// The window is serving a warm memory-cache prefix one segment at a time, with no
    /// speculative prefetch and no connection prewarm.
    lazy: bool,
    /// The pipeline-depth cap on this window's read-ahead was lifted at
    /// [`PIPELINE_RAMP_BYTES`] delivered.
    ramp_lifted: bool,
    current: Option<(usize, Fetched)>,
    /// The segment read before `current`, kept outside the budget so reads that arrive
    /// slightly out of order (kernel readahead) do not reset the window.
    previous: Option<(usize, Bytes)>,
    /// Fetch times of the newest `LATENCY_SAMPLES` segments, kept sorted by duration
    /// with their arrival order, so the median is a lookup instead of a per-poll sort.
    latencies: Vec<(Duration, u64)>,
    /// Arrival counter behind the second tuple field of `latencies`.
    latency_seq: u64,
    /// The head a window that just opened (a seek or the first read) is waiting on:
    /// its fetch is raced by a hedge before its first byte, so one slow body cannot
    /// become the player's first byte. `None` once the race is armed or the head served.
    cold: Option<usize>,
    recheck: Option<Pin<Box<Sleep>>>,
    trace: Option<Arc<Trace>>,
    watch: Option<Arc<Watch>>,
    report: Option<Report>,
    access: Option<Access>,
    filler: Filler,
    /// Maps a filled gap's layout offset to the served file's own offset; `None` when
    /// the layout offsets are the file's own.
    fill_map: Option<Arc<dyn Fn(u64) -> u64 + Send + Sync>>,
    gaps: Option<Arc<Gaps>>,
    /// The [`Gaps`] generation the reader's coordinates are in; a heal switches them.
    geometry: u64,
    /// The library item read, for warnings.
    item: Option<Arc<str>>,
    /// Segment the reader has been waiting for, and since when; traced reads only.
    waiting: Option<(usize, Instant)>,
    /// When the last [`Event::Sample`] was recorded.
    sampled: Option<Instant>,
    /// Read-ahead PAR2 repair window (v1 fork `repair.readahead.*`): widens the prefetch
    /// window to the measured delivery rate × window, capped by the budget.
    read_ahead: Option<ReadAhead>,
    /// Bulk work (subtitle extraction, #473): one segment at a time, no prewarm or hedge,
    /// no gating lane, and no permit while another reader waits for one.
    bulk: bool,
    /// The head segment whose whole body differs from streamed bytes the reader
    /// already took; the read fails once and the next is served from the whole body.
    diverged: Option<usize>,
    /// The original head before the window was extended behind it. A geometry heal must
    /// not reuse prepended fetches or held bytes whose offsets belonged to the old
    /// geometry; the boundary clears after the original head and prepended held bodies
    /// are consumed.
    extended: Option<usize>,
}

/// Read-ahead repair state: the configured window and the measured delivery rate.
struct ReadAhead {
    window_seconds: u32,
    rate: readahead::DeliveryRate,
}

impl SegmentReader {
    pub fn new(client: Arc<Client>, layout: Arc<Layout>, prefetch: usize) -> Self {
        let end = layout.segments.len();
        let prefetch = prefetch.max(1);
        let initial = client
            .max_connections()
            .min(prefetch / 2)
            .max(MIN_INITIAL_AHEAD)
            .min(prefetch);
        Self {
            client,
            layout,
            prefetch,
            sequential_prefetch: prefetch,
            prewarm: true,
            strict: false,
            uncounted: false,
            delivery: ArticleDelivery::Streamed,
            budget: None,
            cap: None,
            cache: None,
            read_ahead_hedges: DEFAULT_READ_AHEAD_HEDGES,
            end,
            end_at: u64::MAX,
            bounded: false,
            deferred: None,
            paced_read_ahead: false,
            pace: None,
            pace_owner: 0,
            outer_pace: false,
            carried: 0,
            bounded_override: None,
            acquired: None,
            pos: 0,
            pending: VecDeque::new(),
            // Outside any window, so the first read starts one like a far seek.
            head: usize::MAX,
            next: usize::MAX,
            consumed_bytes: 0,
            initial,
            lazy: false,
            ramp_lifted: false,
            current: None,
            previous: None,
            latencies: Vec::with_capacity(LATENCY_SAMPLES),
            latency_seq: 0,
            cold: None,
            recheck: None,
            trace: None,
            watch: None,
            report: None,
            access: None,
            filler: Filler::Zeros,
            fill_map: None,
            gaps: None,
            geometry: 0,
            item: None,
            waiting: None,
            sampled: None,
            diverged: None,
            read_ahead: None,
            bulk: false,
            extended: None,
        }
    }

    /// Read-ahead PAR2 repair: with `window_seconds`, an active stream widens its prefetch
    /// window to the measured delivery rate × window ahead of the read head, capped by the
    /// in-flight article budget, so holes ahead of the reader are fetched — and reported
    /// for repair — before playback reaches them. `None` keeps the stock window.
    #[must_use]
    pub fn with_read_ahead(mut self, window_seconds: Option<u32>) -> Self {
        self.read_ahead = window_seconds.map(|window_seconds| ReadAhead {
            window_seconds,
            rate: readahead::DeliveryRate::default(),
        });
        self
    }

    /// Overrides the measured delivery rate (v1 `SetDeliveryRateForTests`). Tests only.
    #[cfg(test)]
    fn set_delivery_rate_for_tests(&mut self, rate: f64) {
        if let Some(read_ahead) = &mut self.read_ahead {
            read_ahead.rate.set_rate(rate);
        }
    }

    /// Lets sustained playback grow beyond the window used for prewarming and bounded
    /// reads. Bounded, bulk and strict reads keep `prefetch`.
    #[must_use]
    pub fn with_sequential_prefetch(mut self, segments: usize) -> Self {
        self.sequential_prefetch = self.prefetch.max(segments);
        self
    }

    /// Makes a bounded range use the open-ended delivered-byte ramp, capped at `prefetch`
    /// rather than [`Self::sequential_prefetch`]. The range end, prewarm and cache behavior
    /// stay unchanged. Default off: bounded ranges open their full window.
    #[must_use]
    pub const fn with_paced_read_ahead(mut self, paced: bool) -> Self {
        self.paced_read_ahead = paced;
        self
    }

    /// Shares read-ahead progress with consecutive readers of one file and client. A reader
    /// that starts exactly where the last one stopped inherits its delivered-byte count.
    #[must_use]
    pub fn with_pace(mut self, pace: &Pace) -> Self {
        self.pace = Some(pace.clone());
        self
    }

    /// [`Self::with_pace`] for a wrapper whose offsets differ from this layout's, such as an
    /// archive member or plaintext over ciphertext: progress is kept at the offsets the
    /// wrapper passes to [`Self::pace_at`].
    #[must_use]
    pub fn with_outer_pace(mut self, pace: &Pace) -> Self {
        self.outer_pace = true;
        self.with_pace(pace)
    }

    /// Tells a reader built [`Self::with_outer_pace`] the wrapper's position. The first call
    /// on a bounded range takes the pace over at `pos`; later calls publish it. A wrapper
    /// calls this before and after each read. Does nothing on any other reader.
    pub fn pace_at(&mut self, pos: u64) {
        if !(self.outer_pace && self.paced_read_ahead && self.bounded) {
            return;
        }
        let Some(pace) = &self.pace else { return };
        if self.pace_owner == 0 {
            (self.pace_owner, self.carried) = pace.acquire(pos);
            self.consumed_bytes = self.carried;
        } else {
            pace.record(self.pace_owner, pos, self.consumed_bytes);
        }
    }

    /// Whether opening or a far seek opens connections for the window ahead (default on).
    #[must_use]
    pub const fn with_prewarm(mut self, prewarm: bool) -> Self {
        self.prewarm = prewarm;
        self
    }

    /// Read-ahead races: up to `segments` fetches ahead of the reader whose provider has
    /// not answered yet are raced by a duplicate, so a stalled successor is refetched
    /// before the reader reaches it. `0` turns them off.
    #[must_use]
    pub fn with_read_ahead_hedges(mut self, segments: u32) -> Self {
        self.read_ahead_hedges = segments.clamp(
            *READ_AHEAD_HEDGES_RANGE.start(),
            *READ_AHEAD_HEDGES_RANGE.end(),
        );
        self
    }

    /// Reads for analysis: health-priority fetches, no prewarm, hedges or partial bodies,
    /// and an error instead of any byte that is not exactly as posted.
    #[must_use]
    pub fn with_strict(mut self) -> Self {
        self.strict = true;
        if let Some(budget) = &mut self.budget {
            budget.account.reader = None;
        }
        self.prewarm = false;
        self
    }

    /// Serves an article only once it has fully decoded and its posted CRC matched, never
    /// its partial body. For readers whose bytes outlive a failed read, such as FUSE with
    /// the kernel page cache. Prefetch, hedging and gap handling stay as they are. Streams
    /// already in flight stop, and the ranges they served stay for the divergence check.
    #[must_use]
    pub fn with_whole_articles(mut self) -> Self {
        self.delivery = ArticleDelivery::Whole;
        for partial in self
            .pending
            .iter_mut()
            .filter_map(|fetch| fetch.partial.as_mut())
        {
            partial.stopped = true;
            partial.wanted.store(false, Ordering::Relaxed);
        }
        self
    }

    /// Reads bulk work (an embedded subtitle extraction, #473): one segment in flight, no
    /// prewarm or hedging, never the gating lane a blocked player owns (#386), and no
    /// budget permit while another reader waits for one, so a player always goes first.
    #[must_use]
    pub fn with_bulk(mut self) -> Self {
        self.bulk = true;
        if let Some(budget) = &mut self.budget {
            budget.account.reader = None;
        }
        self.prewarm = false;
        self.prefetch = 1;
        self.sequential_prefetch = 1;
        self.initial = 1;
        self
    }

    /// Shares `budget` with other readers to bound decoded bytes held in memory.
    #[must_use]
    pub fn with_budget(mut self, mut budget: Budget) -> Self {
        budget.account.reader = if self.strict || self.bulk {
            None
        } else {
            let mut usage = budget.account.usage();
            usage.next_reader += 1;
            Some(usage.next_reader)
        };
        self.budget = Some(budget);
        self
    }

    /// Caps the connections this session uses at once, shared by every reader built from
    /// the same `cap` (#569). The global pool still bounds all sessions together.
    #[must_use]
    pub fn with_connection_cap(mut self, cap: Option<ConnectionCap>) -> Self {
        self.cap = cap;
        self
    }

    /// Serves and keeps segments through `cache`, shared with other readers.
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<Cache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// The file's length as this reader serves it now: the posted length once a quorum
    /// measured the run (from the geometry cache at open or adopted while reading), else
    /// the layout's. A late measurement changes it.
    #[must_use]
    pub fn effective_len(&self) -> u64 {
        self.file_len()
    }

    /// Limits read-ahead to bytes before `end`, where the caller's range stops. Reads
    /// past it still work, one segment at a time.
    pub fn set_end(&mut self, end: u64) {
        self.end_at = end;
        self.bounded_override = None;
        self.sync_end();
    }

    /// Like [`Self::set_end`], taking whether the caller's logical range stops before its
    /// own end, so an archive wrapper whose inner layout includes trailing headers,
    /// footers or other members keeps an open-ended read on the progressive ramp instead
    /// of turning it bounded.
    pub fn set_end_bounded(&mut self, end: u64, bounded: bool) {
        self.end_at = end;
        self.bounded_override = Some(bounded);
        self.sync_end();
    }

    /// Recomputes the range end in segment indices under the current geometry: a healed
    /// run's posted length can shrink the file after [`Self::set_end`] was called.
    fn sync_end(&mut self) {
        let len = self.file_len();
        self.deferred = None;
        self.bounded = self.bounded_override.unwrap_or(self.end_at < len);
        self.end = match self.end_at.min(len) {
            0 => 0,
            end => self.locate(end - 1) + 1,
        };
    }

    /// Records every segment's fetch steps and the reader's waits into `trace`.
    #[must_use]
    pub fn with_trace(mut self, trace: Arc<Trace>) -> Self {
        self.trace = Some(trace);
        self
    }

    /// Keeps `watch` up to date with the segment the reader is blocked on and the budget
    /// it holds.
    #[must_use]
    pub fn with_watch(mut self, watch: Arc<Watch>) -> Self {
        self.watch = Some(watch);
        self
    }

    /// Tells `report` about every segment zero-filled for a [`Fault`].
    #[must_use]
    pub fn with_report(mut self, report: Report) -> Self {
        self.report = Some(report);
        self
    }

    /// Checks publication admission before fetching each segment, including cache hits.
    #[must_use]
    pub fn with_access(mut self, access: Access) -> Self {
        self.access = Some(access);
        self
    }

    /// Fills unavailable segments with `filler` instead of zeros. Layout offsets must be
    /// the file's own, or packets land off the file's grid; [`Self::with_filler_map`]
    /// serves a file whose layout offsets are another file's.
    #[must_use]
    pub const fn with_filler(mut self, filler: Filler) -> Self {
        self.filler = filler;
        self
    }

    /// Fills unavailable segments with `filler`, at offsets `map` translates from layout
    /// offsets to the served file's own: an archive member's layout offsets are its
    /// volumes'.
    #[must_use]
    pub fn with_filler_map(
        mut self,
        filler: Filler,
        map: Arc<dyn Fn(u64) -> u64 + Send + Sync>,
    ) -> Self {
        self.filler = filler;
        self.fill_map = Some(map);
        self
    }

    /// Shares the file's holes with its other readers: known holes are filled without
    /// asking providers, and reads fail once [`Gaps`] says the damage is too much.
    #[must_use]
    pub fn with_gaps(mut self, gaps: Arc<Gaps>) -> Self {
        self.geometry = gaps.generation();
        self.gaps = Some(gaps);
        self
    }

    /// For a reader that only looks at what surrounds a gap: its reads of filled segments
    /// do not count towards the damage that stops playback.
    #[must_use]
    pub const fn uncounted(mut self) -> Self {
        self.uncounted = true;
        self
    }

    /// The range of the segment holding `pos`, when that segment is a hole.
    #[must_use]
    pub fn hole_at(&self, pos: u64) -> Option<std::ops::Range<u64>> {
        let gaps = self.gaps.as_ref().filter(|_| !self.strict)?;
        let index = self.locate(pos);
        if pos >= self.file_len() || !gaps.is_hole(index) {
            return None;
        }
        let start = self.seg_start(index);
        Some(start..start + self.seg_size(index))
    }

    /// Names the library item read in warnings.
    #[must_use]
    pub fn with_item(mut self, item: impl std::fmt::Display) -> Self {
        self.item = Some(item.to_string().into());
        self
    }

    /// Segments in the file's layout.
    fn segments(&self) -> usize {
        self.layout.segments.len()
    }

    /// Whether segment `index` may take its geometry from a healed layout: only an
    /// untrusted layout is healed.
    fn healable(&self, index: usize) -> bool {
        self.layout
            .segments
            .get(index)
            .is_some_and(|segment| !segment.trusted)
    }

    /// File offset of segment `index`'s first byte: the posted one once a quorum healed
    /// the run, else the layout's.
    fn seg_start(&self, index: usize) -> u64 {
        if self.healable(index)
            && let Some(gaps) = &self.gaps
            && let Some(start) = gaps.start(index)
        {
            return start;
        }
        self.layout.start(index)
    }

    /// Segment `index`'s message id, when the layout has one for it.
    fn message_id(&self, index: usize) -> Option<&str> {
        self.layout
            .segments
            .get(index)
            .map(|segment| segment.message_id.as_str())
            .filter(|id| !id.is_empty())
    }

    /// Segment `index`'s size: the posted one once a quorum measured it or the run.
    fn seg_size(&self, index: usize) -> u64 {
        let claimed = self
            .layout
            .segments
            .get(index)
            .map_or(0, |segment| segment.size);
        if self.healable(index)
            && let Some(gaps) = &self.gaps
            && let Some((_, len)) = gaps.posted(index)
        {
            return len;
        }
        if self.healable(index)
            && let Some(gaps) = &self.gaps
        {
            return gaps.size(index, claimed);
        }
        claimed
    }

    /// The file's length: the posted one once the run was healed, else the layout's.
    fn file_len(&self) -> u64 {
        self.gaps
            .as_ref()
            .and_then(|gaps| gaps.posted_len())
            .unwrap_or_else(|| self.layout.len())
    }

    /// The segment holding file offset `pos`.
    fn locate(&self, pos: u64) -> usize {
        if let Some(gaps) = &self.gaps
            && let Some(index) = gaps.locate(pos)
        {
            return index.min(self.layout.segments.len().saturating_sub(1));
        }
        self.layout.locate(pos)
    }

    fn hole(&self, index: usize) -> Hole {
        let at = self.seg_start(index);
        Hole {
            index,
            segments: self.segments(),
            at: self.fill_map.as_ref().map_or(at, |map| map(at)),
            filler: self.filler,
            report: self.report.clone(),
            access: self.access.clone(),
            gaps: self.gaps.clone(),
            omitted: self.layout.omitted.get(&index).copied(),
            item: self.item.clone(),
        }
    }

    fn note(&self, event: Event) {
        if let Some(trace) = &self.trace {
            trace.record(event);
        }
    }

    /// Records the read-ahead's state at most once per [`SAMPLE_EVERY`], and as each
    /// stall begins.
    fn sample(&mut self) {
        let Some(trace) = &self.trace else { return };
        let now = Instant::now();
        if self
            .sampled
            .is_some_and(|at| now.duration_since(at) < SAMPLE_EVERY)
        {
            return;
        }
        self.sampled = Some(now);
        let ready = self.pending.iter().filter(|f| f.task.is_finished()).count();
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let (connections, idle) = self.client.connections();
        trace.record(Event::Sample {
            in_flight: count(self.pending.len() - ready),
            ready: count(ready),
            budget_free: self.budget.as_ref().map_or(0, |b| b.available() as u64),
            permits_free: count(self.client.free_permits().unwrap_or(0)),
            window: count(self.ahead()),
            connections: count(connections),
            idle_connections: count(idle),
        });
    }

    fn probe(&self, index: usize, wait: Option<Arc<Wait>>, hedge: bool) -> Probe {
        Probe {
            trace: self.trace.clone(),
            wait,
            watch: self.watch.clone(),
            segment: segment_id(index),
            hedge,
            size: u32::try_from(self.seg_size(index)).unwrap_or(u32::MAX),
            held: None,
        }
    }

    fn clear_head(&self) {
        if let Some(watch) = &self.watch {
            watch.set_head(None);
        }
    }

    /// Drops fetches before `index`, or all of them when `index` is outside the window.
    /// A short step back instead extends a non-empty window to the front. A genuinely
    /// lazy window has only its head queued; a larger queue is preserved even when its
    /// newest head happens to be a memory hit.
    fn align(&mut self, index: usize) {
        if index < self.head
            && !self.strict
            && !self.bulk
            && self.head < self.next
            && self.head < self.segments()
            && (!self.lazy || self.next - self.head > 1)
            && self.step_back_within_opening_floor(index)
        {
            let old_head = self.head;
            // The old head is read-ahead again. A cache flight another reader joined keeps
            // its blocking demand, because that reader may still be waiting on it.
            if let Some(old) = self.pending.front() {
                old.demand.read_ahead_again();
            }
            self.head = index;
            self.extended = Some(
                self.extended
                    .map_or(old_head, |boundary| boundary.max(old_head)),
            );
            // A prepended head starts a new offset even though the rest of the window
            // stays open. Race its first byte just like the head of a fresh window.
            self.cold = Some(index);
            // New leases chain behind the existing tail in prepend order. Insert the
            // fetches in reverse so pending covers exactly head..next in reader order,
            // with every fetch that was already in flight kept.
            let mut added = Vec::with_capacity(old_head - index);
            for index in index..old_head {
                added.push(self.make_fetch(index));
            }
            // Fetches still waiting for one of the session's connections would take the
            // next free one before the new head does: queue them again, behind it.
            if self.cap.is_some() {
                self.requeue_unstarted(old_head);
            }
            for fetch in added.into_iter().rev() {
                self.pending.push_front(fetch);
            }
            return;
        }
        if index < self.head || index > self.next {
            self.restart(index);
        }
        while self.head < index {
            if let Some(fetch) = self.pending.pop_front() {
                self.cancel(fetch, self.head);
            }
            self.head += 1;
            self.deferred = None;
        }
    }

    /// Replaces each pending fetch that has no connection permit yet with a new one, so it
    /// waits behind the fetches created since. Such a fetch has asked the provider for
    /// nothing. `first` is the segment of the queue's front.
    fn requeue_unstarted(&mut self, first: usize) {
        for position in 0..self.pending.len() {
            let fetch = &self.pending[position];
            if fetch.hedge.is_some() || fetch.claimed.swap(true, Ordering::AcqRel) {
                continue;
            }
            fetch.task.abort();
            let replacement = self.make_fetch(first + position);
            self.pending[position] = replacement;
        }
    }

    /// Forgets the prepend once the original head and its held bodies are consumed.
    /// Until then, a geometry heal must still invalidate the whole extended window.
    fn clear_consumed_extension(&mut self) {
        let Some(old_head) = self.extended else {
            return;
        };
        if self.head <= old_head
            || self
                .current
                .as_ref()
                .is_some_and(|(held, _)| *held < old_head)
            || self
                .previous
                .as_ref()
                .is_some_and(|(held, _)| *held < old_head)
        {
            return;
        }
        self.extended = None;
    }

    /// Cancels the current window and opens a cold one at `index`.
    fn restart(&mut self, index: usize) {
        self.abort_all();
        let carried = if self.outer_pace {
            std::mem::take(&mut self.carried)
        } else if self.paced_read_ahead && self.bounded && self.pace_owner == 0 {
            match self.pace.clone() {
                Some(pace) => {
                    let (owner, carried) = pace.acquire(self.pos);
                    self.pace_owner = owner;
                    carried
                }
                None => 0,
            }
        } else {
            0
        };
        (self.head, self.next, self.consumed_bytes) = (index, index, carried);
        self.ramp_lifted = false;
        self.extended = None;
        self.cold = Some(index);
        self.note(Event::Window {
            segment: segment_id(index),
        });
        // A window opened on a warm memory prefix stays lazy: one segment in flight,
        // no connection prewarm, until the caller reads past LAZY_CACHE_BYTES or the
        // prefix runs dry.
        self.lazy = self.peek_memory_hit(index);
        if !self.lazy {
            self.start_prewarm(index);
        }
    }

    /// Whether a backward step costs no more bytes than the opening floor would queue.
    fn step_back_within_opening_floor(&self, index: usize) -> bool {
        let step = self
            .layout
            .segments
            .first()
            .map_or(1, |_| self.seg_size(0).max(1));
        let floor = if step >= RAMP_SEGMENT_BYTES {
            INITIAL_AHEAD_BYTES
        } else {
            SMALL_INITIAL_AHEAD_BYTES
        };
        self.seg_start(self.head)
            .saturating_sub(self.seg_start(index))
            <= floor
    }

    /// Aborts the fetch of segment `index`, unless the reader already streamed all of it:
    /// that one finishes in the background so a CRC failure is still reported. Its hedge
    /// is always dropped: the fetch it raced is gone.
    fn cancel(&self, mut fetch: Fetch, index: usize) {
        if let Some(hedge) = fetch.hedge.take() {
            hedge.abort();
            self.note_lost_hedge(index);
        }
        let size = usize::try_from(self.seg_size(index)).unwrap_or(usize::MAX);
        if fetch.partial.as_ref().is_none_or(|p| p.received() < size) {
            fetch.task.abort();
        }
    }

    /// Opens connections in the background so the opening burst skips handshakes.
    fn start_prewarm(&self, index: usize) {
        let end = self.end.max(index + 1);
        let after = end - index - 1;
        let target = after.min(self.prefetch);
        if !self.prewarm
            || target < 2
            || self.seg_start(end) - self.seg_start(index) < MIN_PREWARM_BYTES
        {
            return;
        }
        let client = Arc::clone(&self.client);
        infinidysk_nntp::spawn_named("prewarm", async move { client.prewarm(target).await });
    }

    /// Segments to keep in flight ahead of the reader. Open-ended reads ramp smoothly with
    /// delivered bytes (2.5x) from a segment-size-appropriate floor, so short seeks stay
    /// bounded. A 60 MB window fills after 24 MB delivered; sustained playback may ramp on
    /// to [`Self::sequential_prefetch`], strict reads stop at `prefetch`.
    /// Bounded reads keep the full window unless paced; bulk reads keep one segment.
    fn ahead(&self) -> usize {
        if self.bulk {
            return 1;
        }
        let base = if self.bounded && !self.paced_read_ahead {
            self.prefetch
        } else {
            let step = self
                .layout
                .segments
                .first()
                .map_or(1, |_| self.seg_size(0).max(1));
            let ramped = self.consumed_bytes.saturating_mul(RAMP_NUM) / RAMP_DEN;
            // Strict reads (analysis) never grow past the configured window.
            let ceiling = if self.strict || self.bounded {
                self.prefetch
            } else {
                self.sequential_prefetch
            };
            if step >= RAMP_SEGMENT_BYTES {
                let floor = usize::try_from((INITIAL_AHEAD_BYTES / step).max(4))
                    .unwrap_or(usize::MAX)
                    .min(self.initial);
                let ramped_segments = usize::try_from(ramped.div_ceil(step)).unwrap_or(usize::MAX);
                floor.max(ramped_segments).min(ceiling)
            } else {
                let target_bytes = SMALL_INITIAL_AHEAD_BYTES.max(ramped);
                usize::try_from(target_bytes.div_ceil(step))
                    .unwrap_or(usize::MAX)
                    .clamp(1, ceiling)
            }
        };
        self.read_ahead_window(base)
    }

    /// Side-effect-free check for whether `index` is a memory-cache hit right now,
    /// eligible for lazy prefetch deferral: an open-ended, non-strict, non-bulk read below
    /// [`LAZY_CACHE_BYTES`] delivered. The expectation is the one [`fetch`] would use, so
    /// a copy posted elsewhere than the layout expects (or than a healed quorum measured)
    /// does not count. The disk tier is never consulted.
    fn peek_memory_hit(&self, index: usize) -> bool {
        if self.bounded || self.strict || self.bulk || self.consumed_bytes >= LAZY_CACHE_BYTES {
            return false;
        }
        let Some(cache) = &self.cache else {
            return false;
        };
        let Some(segment) = self.layout.segments.get(index) else {
            return false;
        };
        if segment.message_id.is_empty() {
            return false;
        }
        let healed = (!segment.trusted)
            .then(|| {
                self.gaps
                    .as_ref()
                    .and_then(|gaps| gaps.posted_expect(index))
            })
            .flatten();
        let expect = healed.or_else(|| {
            segment.expect.filter(|_| {
                segment.trusted || self.gaps.as_ref().is_none_or(|gaps| gaps.validates(index))
            })
        });
        cache.has_memory_hit(&segment.message_id, expect)
    }

    /// Whether the window stays lazy at this scheduling point: the head segment is a warm
    /// memory-cache hit, so only it is fetched, with no speculative prefetch or prewarm.
    fn lazy_window(&self) -> bool {
        self.peek_memory_hit(self.head)
    }

    /// Whether a read-ahead fetch scheduled now still caps its pipeline depth: an
    /// open-ended read in its initial ramp, below [`PIPELINE_RAMP_BYTES`] delivered, not
    /// serving a warm memory prefix lazily. Blocking heads, hedges, bounded reads, bulk
    /// work and steady-state reads keep full depth.
    fn ramping_read_ahead(&self) -> bool {
        !self.bounded
            && !self.strict
            && !self.bulk
            && !self.lazy
            && self.consumed_bytes < PIPELINE_RAMP_BYTES
    }

    /// Read-ahead repair widening (v1 fork): the window also grows to the measured delivery
    /// rate × window seconds, capped by the in-flight article budget. A paced bounded range
    /// keeps its delivered-byte ramp instead, so repair cannot widen its speculative window.
    fn read_ahead_window(&self, base: usize) -> usize {
        if self.bounded && self.paced_read_ahead {
            // The delivered-byte ramp is a hard bound here: repair widening must not queue
            // extra speculative bodies when a player drops its range early.
            return base;
        }
        let Some(read_ahead) = &self.read_ahead else {
            return base;
        };
        let cap = self.budget.as_ref().map_or(u64::MAX, |b| b.bytes as u64);
        let window =
            readahead::window_bytes(read_ahead.rate.rate(), read_ahead.window_seconds, cap);
        if window == 0 {
            return base;
        }
        let segment = self
            .layout
            .segments
            .first()
            .map_or(1, |_| self.seg_size(0).max(1));
        let wanted = usize::try_from(window.div_ceil(segment)).unwrap_or(usize::MAX);
        base.max(wanted)
    }

    /// Builds one fetch at `index`, including its cache, demand, lease and trace setup.
    /// Only `head` starts in the blocking lane; `poll_head` promotes it when reached.
    fn make_fetch(&mut self, index: usize) -> Fetch {
        let (client, layout, cache, hole, strict, bulk, budget, cap) = (
            Arc::clone(&self.client),
            Arc::clone(&self.layout),
            self.cache.clone(),
            self.hole(index),
            self.strict,
            self.bulk,
            self.budget.clone(),
            self.cap.clone(),
        );
        // What tokio-console calls the task: the segment a read waits for now, one ahead
        // of it, or a segment of a strict read, which checks data instead of playing it.
        let name = if strict {
            "analysis-fetch"
        } else if index == self.head {
            "playback-fetch"
        } else {
            "prefetch"
        };
        if !strict
            && !client.may_repair(match &hole.omitted {
                Some(key) => RepairKey::Omitted(key),
                None => RepairKey::Article(&layout.segments[index].message_id),
            })
            && hole.gaps.as_ref().is_some_and(|g| g.is_hole(index))
        {
            return Fetch {
                task: FetchTask::new(infinidysk_nntp::spawn_named(name, async move {
                    let (data, filled) = fetch(
                        &client,
                        Source::Direct,
                        &layout.segments[index],
                        None,
                        None,
                        &hole,
                        false,
                    )
                    .await?;
                    Ok(((data, None, filled), Duration::ZERO))
                })),
                started: Instant::now(),
                waited: false,
                timeout_retried: false,
                partial: None,
                urgent: None,
                demand: Demand::read_ahead(),
                wait: None,
                hedge: None,
                hedged: false,
                hedge_at: None,
                silent: false,
                claimed: Arc::new(AtomicBool::new(true)),
            };
        }
        let urgent = self.budget.as_ref().map(|_| Arc::new(Notify::new()));
        // The segment the reader is at, or seeks to, is blocking from the start: a seek
        // and a new stream do not queue behind another stream's read-ahead (#487). The
        // rest of the window is read-ahead and is promoted in poll_head once the reader
        // reaches it (#386). A bulk read never claims the player's lane (#473). While
        // the window is still in its initial ramp, read-ahead also caps its pipeline
        // depth until the reader delivers PIPELINE_RAMP_BYTES or blocks on it.
        let demand = if self.bulk || index != self.head {
            if self.ramping_read_ahead() {
                Demand::read_ahead_ramping()
            } else {
                Demand::read_ahead()
            }
        } else {
            Demand::blocking()
        };
        let healed_size = self.seg_size(index);
        let lease = self
            .budget
            .as_ref()
            .zip(urgent.clone())
            .map(|(budget, urgent)| {
                let (acquired, next) = oneshot::channel();
                Lease {
                    budget: budget.clone(),
                    bytes: u32::try_from(healed_size)
                        .unwrap_or(u32::MAX)
                        .min(budget.max_lease()),
                    previous: self.acquired.replace(next),
                    acquired,
                    urgent,
                    watch: self.watch.clone(),
                }
            });
        let wait = (!strict || self.watch.is_some()).then(|| Arc::new(Wait::default()));
        let probe = self.probe(index, wait.clone(), false);
        probe.step(Step::Queued);
        // Bodies stream in once armed below, so a segment is readable before it
        // fully arrives; strict and whole-article reads never stream.
        let (progress, partial) =
            self.partial_fetch(false, Arc::clone(&demand), self.watch.clone(), None);
        let claimed = Arc::new(AtomicBool::new(false));
        let claim = Arc::clone(&claimed);
        Fetch {
            task: FetchTask::new(infinidysk_nntp::spawn_named(name, async move {
                // Waiting for publication must not hold memory needed to drain other readers.
                if let Some(access) = &hole.access {
                    access(&layout.segments[index].message_id).await?;
                }
                if bulk && let Some(budget) = &budget {
                    bulk_yield(budget).await;
                }
                let leased = lease.is_some();
                let permit = match lease {
                    Some(lease) => lease.acquire().await,
                    None => None,
                };
                probe.step(if leased && permit.is_none() {
                    Step::Bypassed
                } else {
                    Step::Budgeted
                });
                // Taken after the budget, so a fetch waiting for memory holds no connection.
                let connection = connection_permit(cap.as_ref()).await;
                if claim.swap(true, Ordering::AcqRel) {
                    // Withdrawn by a step back, which is aborting this task.
                    std::future::pending::<()>().await;
                }
                let started = Instant::now();
                let source = match &cache {
                    Some(cache) => Source::Shared(cache),
                    None => Source::Direct,
                };
                let (data, filled) = fetch(
                    &client,
                    source,
                    &layout.segments[index],
                    Some(&probe),
                    progress,
                    &hole,
                    strict,
                )
                .await?;
                drop(connection);
                Ok(((data, permit, filled), started.elapsed()))
            })),
            started: Instant::now(),
            waited: false,
            timeout_retried: false,
            partial,
            urgent,
            demand,
            wait,
            hedge: None,
            hedged: false,
            hedge_at: None,
            silent: false,
            claimed,
        }
    }

    /// Whether this reader can leave its surplus tail for a playback reader that waits.
    /// Two successors stay scheduled. The retained range must contain 2 MB of successors
    /// and at least half the charged bytes from the current position, with every fetch
    /// through that range complete and serving provider data rather than zero-filled
    /// gaps. A fast reader whose window is mostly still in flight keeps its full tail.
    fn has_ready_lead(&mut self, index: usize, held: usize) -> bool {
        let first = self.head.max(index + 1);
        let last = self
            .seg_start(first)
            .saturating_add(2_000_000 - 1)
            .max(self.pos.saturating_add((held as u64).saturating_sub(1) / 2));
        if self.next < first + 2
            || last >= self.seg_start(self.next)
            || self.current.as_ref().is_some_and(|(_, fetched)| fetched.2)
        {
            return false;
        }
        // Avoid collecting a long prefix when its last fetch is still running.
        let through = self.locate(last).saturating_sub(self.head);
        if self
            .pending
            .get_mut(through)
            .is_none_or(|fetch| fetch.task.completed().is_none())
        {
            return false;
        }
        self.pending.iter_mut().take(through + 1).all(|fetch| {
            !fetch.waited
                && fetch.task.completed().is_some_and(|result| {
                    result
                        .as_ref()
                        .is_ok_and(|((_, _, zero_filled), _)| !zero_filled)
                })
        })
    }

    fn schedule(&mut self, read_index: usize) {
        let lazy = self.lazy_window();
        if self.lazy && !lazy {
            // The warm prefix ran dry before the byte threshold passed: open connections
            // for the ramp wave now.
            self.start_prewarm(read_index);
        }
        self.lazy = lazy;
        let ahead = if lazy { 1 } else { self.ahead() };
        // The segment being read is always fetched, even past the range end.
        let mut end = self.end.max(read_index + 1).min(self.layout.segments.len());
        // FIFO protects the first grant, but a fresh tail can take every later one.
        // Count queued bytes towards the window too, so dipping below our share doesn't
        // put the whole tail back in line. Existing work stays in flight.
        if self.next < end && self.next > read_index && self.next - self.head < ahead {
            if self.deferred == Some(ahead) {
                end = self.next;
            } else if let Some((limit, held)) = self.budget.as_ref().and_then(Budget::refill_limit)
                && self.has_ready_lead(read_index, held)
            {
                let stop = self.seg_start(read_index).saturating_add(limit as u64);
                if stop < self.seg_start(end) {
                    end = self.layout.end_index(stop);
                    self.deferred = Some(ahead);
                }
            }
        }
        while self.next < end && self.next - self.head < ahead {
            let fetch = self.make_fetch(self.next);
            self.pending.push_back(fetch);
            self.next += 1;
        }
        // A finished body is served whole; its streamed copy only costs memory.
        for fetch in self.pending.iter_mut().skip(1) {
            if fetch.partial.is_some() && fetch.task.is_finished() {
                fetch.partial = None;
            }
        }
        // Only the segments read next stream in early: the rest are served whole, and
        // streaming them would hold a second copy of each body until it is read.
        for partial in self
            .pending
            .iter()
            .take(STREAMED_FETCHES)
            .filter_map(|fetch| fetch.partial.as_ref())
        {
            partial.wanted.store(true, Ordering::Relaxed);
        }
    }

    fn abort_all(&mut self) {
        for (i, fetch) in std::mem::take(&mut self.pending).into_iter().enumerate() {
            self.cancel(fetch, self.head + i);
        }
        self.acquired = None;
        self.deferred = None;
        self.clear_head();
    }

    /// Window positions whose stalls are raced while the reader is still on an earlier
    /// one, as [`race_positions`] maps them.
    fn race_positions(&self) -> std::ops::RangeInclusive<usize> {
        race_positions(self.read_ahead_hedges, self.pending.len())
    }

    /// Whether a read-ahead fetch could still be raced: neither settled nor racing yet.
    fn race_pending(&self) -> bool {
        self.race_positions().any(|position| {
            self.pending
                .get(position)
                .is_some_and(|fetch| fetch.hedge.is_none() && !fetch.task.is_finished())
        })
    }

    /// Polls the window's read-ahead hedges and races the fetches that stall on their
    /// provider, so a slow successor is already re-fetched when the reader reaches it
    /// instead of stalling it for a hedge delay of its own.
    fn poll_read_ahead(&mut self, cx: &mut Context<'_>) {
        if self.strict || self.pending.len() < 2 {
            return;
        }
        let mut settled = Vec::new();
        let mut lost = Vec::new();
        for position in self.race_positions() {
            let Some(fetch) = self.pending.get_mut(position) else {
                continue;
            };
            // The fetch itself settled: its race has nothing left to win.
            if fetch.task.is_finished() {
                if let Some(hedge) = fetch.hedge.take() {
                    hedge.abort();
                    lost.push(self.head + position);
                }
                continue;
            }
            let Some(hedge) = fetch.hedge.as_mut() else {
                continue;
            };
            match Pin::new(hedge).poll(cx) {
                Poll::Pending => {}
                Poll::Ready(Ok(Ok((data, filled)))) => {
                    settled.push((position, Some((data, filled))));
                }
                // A failed hedge leaves the fetch to finish on its own.
                Poll::Ready(_) => settled.push((position, None)),
            }
        }
        for (position, won) in settled {
            match won {
                Some((data, filled)) => self.serve_hedged(position, data, filled),
                None => {
                    if let Some(fetch) = self.pending.get_mut(position)
                        && fetch.hedge.take().is_some()
                    {
                        lost.push(self.head + position);
                    }
                }
            }
        }
        for index in lost {
            self.note_lost_hedge(index);
        }
        self.race_stalled();
    }

    /// Races up to [`MAX_READ_AHEAD_HEDGES`] read-ahead fetches whose provider has not
    /// answered for [`READ_AHEAD_HEDGE_DELAY`].
    fn race_stalled(&mut self) {
        let mut racing = self
            .race_positions()
            .filter(|position| {
                self.pending
                    .get(*position)
                    .is_some_and(|fetch| fetch.hedge.is_some())
            })
            .count();
        for position in self.race_positions() {
            if racing >= MAX_READ_AHEAD_HEDGES {
                return;
            }
            let silent = if self.pending.get(position).is_some_and(stalled) {
                false
            } else if self.silent_transfer(position) {
                true
            } else {
                continue;
            };
            let index = self.head + position;
            let size = u32::try_from(self.seg_size(index)).unwrap_or(u32::MAX);
            // A provider that answers other requests is not asked to be avoided: the
            // duplicate may take another connection of it. The silent connection holds a
            // request, so a hedge, which never pipelines, cannot land on it.
            let avoid = if silent {
                None
            } else {
                self.stalled_provider(position)
            };
            if !self
                .client
                .can_hedge_for(self.message_id(index), size, avoid)
            {
                continue;
            }
            self.spawn_hedge(position, avoid, silent);
            racing += 1;
        }
    }

    /// Whether the read-ahead body at `position` started arriving and then went quiet on
    /// a provider that is still alive: no byte for [`READ_AHEAD_SILENCE`] (or the hedge
    /// delay, if longer), and no download limit holding it back. A slow body keeps sending
    /// bytes, so it is never raced.
    fn silent_transfer(&self, position: usize) -> bool {
        let Some(fetch) = self.pending.get(position) else {
            return false;
        };
        if fetch.hedge.is_some() || fetch.task.is_finished() {
            return false;
        }
        let Some(view) = fetch.wait.as_ref().map(|wait| wait.view()) else {
            return false;
        };
        view.stage == Stage::Transfer
            && !view.joined
            && view.provider.is_some()
            && view.connection.is_some()
            && view.quiet >= self.hedge_delay().max(READ_AHEAD_SILENCE)
            && self.provider_alive(position, &view)
    }

    /// Whether the provider a silent body is on served one of the next two segments
    /// through another connection after the silence began: the provider works and this
    /// connection does not. Without it the provider may just be slow, and a duplicate
    /// would only compete with the fetch for its bandwidth.
    fn provider_alive(&self, position: usize, silent: &infinidysk_core::wait::WaitView) -> bool {
        (position + 1..=position + 2).any(|later| {
            self.pending.get(later).is_some_and(|fetch| {
                if !fetch.task.is_finished() {
                    return false;
                }
                let Some(done) = fetch.wait.as_ref().map(|wait| wait.view()) else {
                    return false;
                };
                done.stage == Stage::Done
                    && !done.joined
                    && done.provider == silent.provider
                    && done.connection.is_some()
                    && done.connection != silent.connection
                    // It finished after the silence began, not before.
                    && done.elapsed < silent.quiet
            })
        })
    }

    /// Serves a read-ahead segment from a hedge that beat its fetch: the fetch is dropped
    /// and its bytes wait for the reader in its place.
    fn serve_hedged(&mut self, position: usize, data: Bytes, filled: bool) {
        let index = self.head + position;
        // The fetch the hedge beat stalled on this provider: tell its circuit (#738).
        let stalled = self.stalled_provider(position);
        let Some(fetch) = self.pending.get_mut(position) else {
            return;
        };
        let took = fetch.hedge_at.take().map_or(0, elapsed_ns);
        fetch.hedge = None;
        fetch.hedged = true;
        // A body that went silent on a provider that serves other requests is a dead
        // connection, not a failing provider: its rescue is not counted against it (#738).
        if let Some(provider) = stalled.filter(|_| !fetch.silent) {
            self.client.note_hedge_rescue(provider);
        }
        fetch.task.abort();
        fetch.task = FetchTask::new(infinidysk_nntp::spawn_named("hedge-fetch", async move {
            Ok(((data, None, filled), Duration::ZERO))
        }));
        self.note(Event::HedgeWon {
            segment: segment_id(index),
            ns: took,
        });
        self.client.note_hedge(true);
    }

    /// Notes that the duplicate for segment `index` ended without serving it.
    fn note_lost_hedge(&self, index: usize) {
        self.note(Event::HedgeLost {
            segment: segment_id(index),
        });
    }

    /// The provider fetch `position` of the window waits on, when it got that far: the one
    /// a hedge of it should not ask again.
    fn stalled_provider(&self, position: usize) -> Option<u16> {
        self.pending
            .get(position)
            .and_then(|fetch| fetch.wait.as_ref())
            .and_then(|wait| wait.view().provider)
    }

    /// Starts a duplicate request racing the fetch at `position` of the window, asking a
    /// provider other than the one that fetch stalled on, if `avoid` names it. `silent`
    /// marks a race for a body that went quiet on a working provider.
    fn spawn_hedge(&mut self, position: usize, avoid: Option<u16>, silent: bool) {
        let index = self.head + position;
        // A hedge is a second connection: with none free under the cap, the fetch it would
        // race keeps running alone.
        let connection = match &self.cap {
            Some(cap) => match cap.try_acquire() {
                Some(permit) => Some(permit),
                None => return,
            },
            None => None,
        };
        let demand = self
            .pending
            .get(position)
            .map_or_else(Demand::read_ahead, |fetch| {
                let demand = Arc::clone(&fetch.demand);
                if demand.is_ramping() {
                    // A hedge keeps full pipeline depth: it never inherits the read-ahead ramp
                    // cap. A ramping fetch is read-ahead (a head is never ramped), so no
                    // blocked reader is coupled to this demand yet.
                    Demand::read_ahead()
                } else {
                    demand
                }
            });
        let (client, layout, cache, hole) = (
            Arc::clone(&self.client),
            Arc::clone(&self.layout),
            self.cache.clone(),
            self.hole(index),
        );
        tracing::debug!(segment = index, position, "hedging a stalled fetch");
        self.note(Event::Hedge {
            segment: segment_id(index),
        });
        self.client.note_hedge(false);
        let probe = self.probe(index, None, true);
        // The hedge races the fetch the reader is already waiting on, so it queues in the
        // same lane: a blocked read's hedge is blocking too (#487).
        let (tx, _rx) = mpsc::unbounded_channel();
        let progress = Progress {
            tx,
            wanted: Arc::new(AtomicBool::new(false)),
            demand,
            watch: None,
        };
        let hedge = infinidysk_nntp::spawn_named("hedge-fetch", async move {
            let source = Source::Hedge {
                cache: cache.as_ref(),
                avoid,
            };
            let result = fetch(
                &client,
                source,
                &layout.segments[index],
                Some(&probe),
                Some(progress),
                &hole,
                false,
            )
            .await;
            drop(connection);
            result
        });
        match self.pending.get_mut(position) {
            Some(fetch) => {
                fetch.hedge = Some(hedge);
                fetch.hedge_at = Some(Instant::now());
                fetch.silent = silent;
            }
            None => hedge.abort(),
        }
    }

    fn hedge_delay(&self) -> Duration {
        self.latencies
            .get(self.latencies.len() / 2)
            .map_or(MIN_HEDGE_DELAY, |(median, _)| {
                (*median * HEDGE_FACTOR).max(MIN_HEDGE_DELAY)
            })
    }

    /// Records a fetch time: binary-search insert keeps `latencies` sorted, and the
    /// oldest sample is evicted once `LATENCY_SAMPLES` are kept. Runs once per completed
    /// fetch, so its O(n) eviction scan never lands in `poll_head`.
    fn note_latency(&mut self, took: Duration) {
        self.latency_seq += 1;
        let pos = self.latencies.partition_point(|(d, _)| *d <= took);
        self.latencies.insert(pos, (took, self.latency_seq));
        if self.latencies.len() > LATENCY_SAMPLES {
            let oldest = self
                .latencies
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, seq))| *seq)
                .map_or(0, |(i, _)| i);
            self.latencies.remove(oldest);
        }
    }

    /// The progress channel and [`Partial`] of a fetch that streams its body in, or
    /// `(None, None)` for a reader that serves only whole verified articles or fails on
    /// anything not exactly as posted. `armed` starts the stream at once.
    /// Partial-body progress channel for a fetch, or `(None, None)` when this reader
    /// serves only whole verified articles. On a retry after bytes were already served,
    /// streaming stops and the prior partial state stays for the divergence check, also
    /// when the reader switched to whole articles after serving them.
    fn partial_fetch(
        &self,
        armed: bool,
        demand: Arc<Demand>,
        watch: Option<Arc<Watch>>,
        previous: Option<Partial>,
    ) -> (Option<Progress>, Option<Partial>) {
        if self.strict {
            return (None, None);
        }
        if let Some(mut old) = previous.filter(|p| !p.served.is_empty()) {
            // Compare the replacement with every byte already delivered before serving more.
            old.stopped = true;
            return (None, Some(old));
        }
        if self.delivery == ArticleDelivery::Whole {
            return (None, None);
        }
        let wanted = Arc::new(AtomicBool::new(armed));
        let (tx, rx) = mpsc::unbounded_channel();
        let progress = Progress {
            tx,
            wanted: Arc::clone(&wanted),
            demand,
            watch,
        };
        let partial = Partial {
            rx,
            chunks: VecDeque::new(),
            wanted,
            served: Vec::new(),
            stopped: false,
        };
        (Some(progress), Some(partial))
    }

    /// Replaces the head fetch with a new one that skips the budget, as a fetch the
    /// reader waits on may. A retry after bytes were already served streams nothing
    /// new: the prior partial state stays for the divergence check.
    fn refetch_head(&mut self, previous: Option<Partial>, timeout_retried: bool) {
        let (client, layout, cache, hole, index, cap) = (
            Arc::clone(&self.client),
            Arc::clone(&self.layout),
            self.cache.clone(),
            self.hole(self.head),
            self.head,
            self.cap.clone(),
        );
        let wait = Some(Arc::new(Wait::default()));
        let probe = self.probe(index, wait.clone(), false);
        probe.step(Step::Queued);
        // The reader is blocked on this refetch from the start (#386).
        let (progress, partial) =
            self.partial_fetch(true, Demand::blocking(), self.watch.clone(), previous);
        let task = FetchTask::new(infinidysk_nntp::spawn_named("playback-fetch", async move {
            probe.step(Step::Bypassed);
            let connection = connection_permit(cap.as_ref()).await;
            let started = Instant::now();
            let source = match &cache {
                Some(cache) => Source::Shared(cache),
                None => Source::Direct,
            };
            let (data, filled) = fetch(
                &client,
                source,
                &layout.segments[index],
                Some(&probe),
                progress,
                &hole,
                false,
            )
            .await?;
            drop(connection);
            Ok(((data, None, filled), started.elapsed()))
        }));
        self.recheck = None;
        if let Some(watch) = &self.watch {
            watch.set_head(Some((segment_id(index), wait.clone())));
        }
        let head = self
            .pending
            .front_mut()
            .expect("called with the failed head fetch still queued");
        let raced = head.hedge.is_some();
        if let Some(hedge) = head.hedge.take() {
            hedge.abort();
        }
        *head = Fetch {
            task,
            started: Instant::now(),
            waited: true,
            timeout_retried,
            partial,
            urgent: None,
            demand: Demand::blocking(),
            wait,
            hedge: None,
            hedged: false,
            hedge_at: None,
            silent: false,
            claimed: Arc::new(AtomicBool::new(true)),
        };
        if raced {
            self.note_lost_hedge(index);
        }
    }

    /// The head segment, from its fetch or from a hedge that beat it.
    fn poll_head(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<Fetched>> {
        let now = Instant::now();
        let head = self
            .pending
            .front_mut()
            .expect("index is below the segment count, so schedule queued it");
        // A bulk read never claims the player's lane: it blocks on every fetch by design
        // (#473), and neither the gating permit nor the unbudgeted bypass may preempt a
        // player for it.
        if !self.bulk {
            if let Some(urgent) = head.urgent.take() {
                urgent.notify_one();
            }
            // The reader is blocked on this fetch: its download permit outranks the
            // read-ahead bulk of parallel connections, so the first byte answers first
            // (#386). A fetch another stream joined promotes that stream's fetch too (#487).
            head.demand.block();
        }
        let first = !head.waited;
        if first && let Some(watch) = &self.watch {
            watch.set_head(Some((segment_id(self.head), head.wait.clone())));
        }
        head.waited = true;
        let started = head.started;
        let hedged = head.hedged;
        let view = head.wait.as_ref().map(|wait| wait.view());
        // The provider the head fetch is on, when it has connected to one: the cold
        // window's race waits for it, so it races a body already on a connection.
        let stuck = view.and_then(|view| view.provider);
        // Bytes of the streamed body so far; the cold window's race stops at the first.
        let received = head.partial.as_ref().map_or(usize::MAX, Partial::received);
        if let Poll::Ready(result) = head.task.poll(cx) {
            // The window's first head answered before a race could help.
            self.cold = None;
            if !self.strict
                && let Err(error) = &result
                && is_transient(error)
            {
                // No later completion can expose a trickle at the range end. Retry a
                // transfer timeout once, even if a seek has yet to reach its first byte.
                // refetch_head keeps any served ranges for the divergence check.
                let tail_timeout = self.head + 1 == self.end
                    && matches!(provider_error(error), Some(Error::Timeout))
                    && head.wait.as_ref().is_some_and(|w| w.transfer_timed_out());
                // A replacement's second transfer timeout reaches the caller. Only the
                // timeout retry counts toward that limit, so an earlier demand retry
                // (after `Closed`) still leaves it for the replacement.
                let retry = if tail_timeout {
                    !head.timeout_retried || first
                } else {
                    // Also retry failed read-ahead on demand.
                    first
                };
                if retry {
                    let timeout_retried = head.timeout_retried || tail_timeout;
                    let previous = head.partial.take();
                    self.refetch_head(previous, timeout_retried);
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
            }
            let mut head = self.pending.pop_front().expect("front was just polled");
            // Out of the head's way: its fetch already answered.
            if let Some(hedge) = head.hedge.take() {
                hedge.abort();
                self.note_lost_hedge(self.head);
            }
            let (fetched, took) = result?;
            self.clear_head();
            self.diverged = diverged(head.partial.as_ref(), &fetched).then_some(self.head);
            if !fetched.2 && !hedged {
                self.note_latency(took);
            }
            return Poll::Ready(Ok(fetched));
        }
        if self.strict {
            return Poll::Pending;
        }
        // A hedge already racing the head settles it, or leaves the head fetch to do so.
        let mut racing = false;
        if let Some(hedge) = self
            .pending
            .front_mut()
            .and_then(|head| head.hedge.as_mut())
        {
            match Pin::new(hedge).poll(cx) {
                Poll::Ready(Ok(Ok((data, filled)))) => return self.serve_hedged_head(data, filled),
                // A failed hedge leaves the head fetch to finish on its own.
                Poll::Ready(_) => {
                    if let Some(head) = self.pending.front_mut()
                        && head.hedge.take().is_some()
                    {
                        self.note_lost_hedge(self.head);
                    }
                }
                Poll::Pending => racing = true,
            }
        }
        let size = u32::try_from(self.seg_size(self.head)).unwrap_or(u32::MAX);
        let can_hedge = self.client.can_hedge_for(
            self.message_id(self.head),
            size,
            view.and_then(|view| view.provider),
        );
        let hedge_delay = self.hedge_delay();
        let due = started + hedge_delay;
        // No reply yet, or a body that stopped arriving: either way the provider, not the
        // link, holds it up, so spare capacity elsewhere may win.
        let held_up = view.is_some_and(|view| match view.stage {
            Stage::Pipeline | Stage::Reply => true,
            Stage::Transfer => view.quiet >= hedge_delay.max(MIN_TRANSFER_STALL),
            _ => false,
        });
        // With nothing behind the head (end of file) there is no later arrival to wait for.
        let later =
            self.pending.len() == 1 || self.pending.iter().skip(1).any(|f| f.task.is_finished());
        // A cold window's head is raced once it is past a healthy provider's first-byte
        // time and still has not delivered one: a slow body on a fresh offset must not
        // become the player's first byte.
        let cold_race = self.cold.is_some()
            && stuck.is_some()
            && received == 0
            && now >= started + COLD_RACE_DELAY;
        if !racing
            && ((now >= due && (later || (held_up && can_hedge))) || (cold_race && can_hedge))
        {
            self.cold = None;
            let avoid = self.stalled_provider(0);
            self.spawn_hedge(0, avoid, false);
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let mut at = if now >= due { now + HEDGE_RECHECK } else { due };
        // A read-ahead fetch that is not being raced yet still needs its own look.
        if self.race_pending() {
            at = at.min(now + HEDGE_RECHECK);
        }
        let recheck = self
            .recheck
            .get_or_insert_with(|| Box::pin(sleep_until(at)));
        recheck.as_mut().reset(at);
        if recheck.as_mut().poll(cx).is_ready() {
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    }

    /// Serves the head from a hedge that beat its fetch.
    fn serve_hedged_head(&mut self, data: Bytes, filled: bool) -> Poll<io::Result<Fetched>> {
        let mut head = self
            .pending
            .pop_front()
            .expect("the front fetch holds the hedge that won");
        head.hedge = None;
        // The fetch the hedge beat stalled on this provider: tell its circuit (#738).
        if let Some(provider) = head.wait.as_ref().and_then(|wait| wait.view().provider) {
            self.client.note_hedge_rescue(provider);
        }
        head.task.abort();
        self.diverged =
            diverged(head.partial.as_ref(), &(data.clone(), None, filled)).then_some(self.head);
        self.clear_head();
        let took = head.hedge_at.take().map_or(0, elapsed_ns);
        self.note(Event::HedgeWon {
            segment: segment_id(self.head),
            ns: took,
        });
        self.client.note_hedge(true);
        Poll::Ready(Ok((data, None, filled)))
    }
}

impl AsyncRead for SegmentReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.get_mut().read_into(cx, buf)
    }
}

impl SegmentReader {
    /// Adopts a new posted geometry. An extended window cannot reuse fetches or held
    /// bytes whose offsets belonged to the old geometry, so it restarts at `pos`.
    fn update_geometry(&mut self, generation: u64) {
        if generation == self.geometry {
            return;
        }
        self.geometry = generation;
        self.sync_end();
        if self.extended.is_some() {
            self.current = None;
            self.previous = None;
            let index = self.locate(self.pos);
            self.restart(index);
        }
    }

    fn read_into(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.pos >= self.file_len() || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let generation = self.gaps.as_ref().map_or(0, |gaps| gaps.generation());
        self.update_geometry(generation);
        self.sample();
        // A stalled successor is raced while the reader is still on an earlier segment.
        self.poll_read_ahead(cx);
        let index = self.locate(self.pos);
        let data = match (&self.current, &self.previous) {
            (Some((held, (data, _, _))), _) | (_, Some((held, data))) if *held == index => data,
            _ => {
                if let Some((held, (data, _, _))) = self.current.take() {
                    // Its budget must not block the segment replacing it.
                    self.previous = Some((held, data));
                }
                self.align(index);
                self.schedule(index);
                let Poll::Ready(result) = self.poll_head(cx) else {
                    let n = self.read_partial(cx, index, buf);
                    if n > 0 {
                        // Bytes reached the reader: the wait ends here, not when the body does.
                        if let Some((at, since)) = self.waiting.take()
                            && at == index
                        {
                            let ns = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
                            self.note(Event::Stall {
                                segment: segment_id(index),
                                ns,
                            });
                        }
                        self.record_delivered(index, n);
                        return Poll::Ready(Ok(()));
                    }
                    if self.trace.is_some() && self.waiting.is_none_or(|(at, _)| at != index) {
                        // Sampled first so the summary finds it at or before the stall.
                        self.sampled = None;
                        self.sample();
                        self.waiting = Some((index, Instant::now()));
                    }
                    return Poll::Pending;
                };
                self.head += 1;
                self.deferred = None;
                if let Some(read_ahead) = &mut self.read_ahead {
                    read_ahead.rate.sample(self.pos, std::time::Instant::now());
                }
                // A failed segment is fetched again by the next read at this position.
                let data = result?;
                if let Some(gaps) = self
                    .gaps
                    .as_ref()
                    .filter(|_| !self.strict && !self.uncounted)
                {
                    if data.2 {
                        let layout = &self.layout;
                        let sizes = || {
                            (0..layout.segments.len())
                                .map(|i| self.seg_size(i))
                                .collect()
                        };
                        let client = &self.client;
                        let may_repair = |i: usize| {
                            layout.segments.get(i).is_some_and(|segment| {
                                client.may_repair(match layout.omitted.get(&i) {
                                    Some(key) => RepairKey::Omitted(key),
                                    None => RepairKey::Article(&segment.message_id),
                                })
                            })
                        };
                        if let Err(error) = gaps.filled(index, sizes, may_repair) {
                            if let Some(suppressed) = gaps.log() {
                                tracing::warn!(reason = %error, suppressed, "stopping a read over too much damage");
                            }
                            return Poll::Ready(Err(error));
                        }
                    } else {
                        gaps.good();
                    }
                }
                let segment = segment_id(index);
                if let Some((at, since)) = self.waiting.take()
                    && at == index
                {
                    let ns = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    self.note(Event::Stall { segment, ns });
                }
                self.note(Event::Served { segment });
                self.current = Some((index, data));
                self.schedule(index);
                if self.diverged.take().is_some() {
                    tracing::warn!(
                        segment = index,
                        reason = "a provider's copy differs from bytes already read",
                        "failing a read that would mix two copies of a segment"
                    );
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "segment bytes already read differ from the article",
                    )));
                }
                self.clear_consumed_extension();
                &self.current.as_ref().expect("held segment set above").1.0
            }
        };
        let start = self.seg_start(index);
        let offset = self
            .pos
            .checked_sub(start)
            .filter(|offset| *offset < data.len() as u64);
        if let Some(offset) = offset {
            let offset = usize::try_from(offset).expect("offset fits a segment in memory");
            let n = buf.remaining().min(data.len() - offset);
            buf.put_slice(&data[offset..offset + n]);
            self.record_delivered(index, n);
            return Poll::Ready(Ok(()));
        }
        let relocated = self.locate(self.pos);
        if relocated != index {
            // The run healed while this segment was fetched, so the posted
            // geometry moved it: re-locate `pos` and serve from there instead.
            self.current = None;
            self.previous = None;
            self.align(relocated);
            self.schedule(relocated);
            return self.read_into(cx, buf);
        }
        // `pos` is below the file's end, yet the segment `locate` names for it starts
        // after `pos` or ends before it: the geometry moved under the bytes this reader
        // holds (a quorum healed the run mid-read). Answering EOF here looks like a
        // clean end of data and loses the cause — a head read reports only "ended
        // before any byte" (#916) — so name the state.
        tracing::warn!(
            segment = index,
            position = self.pos,
            start,
            bytes = data.len(),
            file_len = self.file_len(),
            "no segment serves the read position; answering end of data"
        );
        Poll::Ready(Ok(()))
    }

    /// Serves the head segment's bytes already received; `0` when none are new.
    /// Streamed bytes are served before the article's CRC is checked; a copy that fails
    /// later stops the stream, and the whole body must start with what was served. Bytes
    /// already handed to the kernel's socket buffer cannot be recalled, which is the
    /// accepted ceiling here, not a ponytail.
    fn read_partial(&mut self, cx: &mut Context<'_>, index: usize, buf: &mut ReadBuf<'_>) -> usize {
        let size = usize::try_from(self.seg_size(index)).unwrap_or(usize::MAX);
        let Some(offset) = self
            .pos
            .checked_sub(self.seg_start(index))
            .and_then(|offset| usize::try_from(offset).ok())
        else {
            return 0;
        };
        let Some(partial) = self.pending.front_mut().and_then(|f| f.partial.as_mut()) else {
            return 0;
        };
        partial.poll(cx);
        // The last byte waits for the whole article, so the reader cannot finish a
        // segment whose copy may still fail and be replaced.
        let available = partial.received().min(size.saturating_sub(1));
        if available <= offset {
            return 0;
        }
        let n = buf.remaining().min(available - offset);
        // Straight from the received chunks into the ReadBuf, no intermediate copy.
        let mut done = 0;
        for &(at, ref chunk) in &partial.chunks {
            if done == n {
                break;
            }
            let end = at + chunk.len();
            let (from, to) = ((offset + done).max(at), (offset + n).min(end));
            if to > from {
                buf.put_slice(&chunk[from - at..to - at]);
                done += to - from;
            }
        }
        partial.serve(offset..offset + n);
        n
    }

    /// Advances the position and delivered-byte progress after handing `n` bytes of
    /// segment `index` to the caller. Leaving the lazy cache window opens connection
    /// prewarm, crossing [`PIPELINE_RAMP_BYTES`] lifts the pipeline-depth cap on every
    /// fetch still queued, and a ramped window that can grow schedules the new fetches.
    fn record_delivered(&mut self, index: usize, n: usize) {
        self.pos += n as u64;
        self.consumed_bytes = self.consumed_bytes.saturating_add(n as u64);
        if self.paced_read_ahead
            && self.bounded
            && !self.outer_pace
            && self.pace_owner != 0
            && let Some(pace) = &self.pace
        {
            pace.record(self.pace_owner, self.pos, self.consumed_bytes);
        }
        if self.lazy && self.consumed_bytes >= LAZY_CACHE_BYTES {
            // The caller read past the warm probe: open connections for the ramp wave.
            self.lazy = false;
            self.start_prewarm(index);
        }
        if !self.ramp_lifted && self.consumed_bytes >= PIPELINE_RAMP_BYTES {
            self.ramp_lifted = true;
            for fetch in &self.pending {
                fetch.demand.unramp();
            }
        }
        if !self.lazy && self.next < self.end && {
            let target = self.ahead();
            self.next.saturating_sub(self.head) < target && self.deferred != Some(target)
        } {
            self.schedule(index);
        }
    }
}

impl AsyncSeek for SegmentReader {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        self.deferred = None;
        let pos = match position {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(delta) => self.file_len().checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        self.pos = pos.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek before start of file")
        })?;
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(self.pos))
    }
}

impl Drop for SegmentReader {
    fn drop(&mut self) {
        self.abort_all();
    }
}

/// Window positions to race for `hedges` read-ahead races over a window of `window`
/// fetches. The head is left out, it has its own race, and no position passes the last
/// fetch of the window.
fn race_positions(hedges: u32, window: usize) -> std::ops::RangeInclusive<usize> {
    let hedges = usize::try_from(hedges).unwrap_or(usize::MAX);
    1..=hedges.min(window.saturating_sub(1))
}

/// Whether a read-ahead fetch is still waiting for its provider's reply after
/// [`READ_AHEAD_HEDGE_DELAY`]: the one stall a successor shows without being read. A
/// fetch queued behind another article on its connection swaps at [`Stage::Pipeline`],
/// which waits by design, and one at [`Stage::Transfer`] is already receiving.
fn stalled(fetch: &Fetch) -> bool {
    if fetch.hedge.is_some() || fetch.task.is_finished() {
        return false;
    }
    fetch.wait.as_ref().is_some_and(|wait| {
        let view = wait.view();
        view.stage == Stage::Reply
            && view.provider.is_some()
            && view.elapsed >= READ_AHEAD_HEDGE_DELAY
    })
}

/// Whether the reader took streamed bytes that `fetched` does not start with. Filler
/// replaces only what is not yet read, so it never diverges.
fn diverged(partial: Option<&Partial>, fetched: &Fetched) -> bool {
    !fetched.2 && partial.is_some_and(|partial| !partial.served_from(&fetched.0))
}

/// Segment index as recorded in traces.
fn segment_id(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// Time since `at`, in ns.
fn elapsed_ns(at: Instant) -> u64 {
    u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// The provider error an io error wraps, when it has one.
fn provider_error(error: &io::Error) -> Option<&Error> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Arc<Error>>())
        .map(AsRef::as_ref)
}

/// A failure another request may not repeat: a dropped or stalled connection, no
/// provider free in time, or every provider over its download quota.
fn is_transient(error: &io::Error) -> bool {
    provider_error(error).is_some_and(|error| {
        matches!(
            *error,
            Error::Closed
                | Error::Io(_)
                | Error::Timeout
                | Error::Unavailable
                | Error::QuotaExhausted
        )
    })
}

/// Where [`fetch`] gets a body.
#[derive(Clone, Copy)]
enum Source<'a> {
    Direct,
    /// Through the cache, joining a fetch already in flight.
    Shared(&'a Arc<Cache>),
    /// From providers even when a fetch is in flight, keeping the result when cached.
    /// The provider that stalls the fetch being duplicated is asked last.
    Hedge {
        cache: Option<&'a Arc<Cache>>,
        avoid: Option<u16>,
    },
}

/// Where a segment sits, should it need filling.
struct Hole {
    index: usize,
    /// Segments in the file's layout, for healing an untrusted run.
    segments: usize,
    /// File offset of the segment's first byte.
    at: u64,
    filler: Filler,
    report: Option<Report>,
    access: Option<Access>,
    gaps: Option<Arc<Gaps>>,
    omitted: Option<Omitted>,
    item: Option<Arc<str>>,
}

/// Holds a bulk read back while any other reader waits for budget bytes (#473): an
/// embedded subtitle extraction may take minutes, but it must never take the memory a
/// player is queued for.
async fn bulk_yield(budget: &Budget) {
    while budget.waiters() > 0 {
        tokio::time::sleep(BULK_YIELD).await;
    }
}

/// Body sized exactly to the segment. Articles unusable on every provider are filled
/// so playback continues and later offsets stay right, and reported with their layout
/// index; `strict` fails instead.
async fn fetch(
    client: &Arc<Client>,
    source: Source<'_>,
    segment: &Segment,
    probe: Option<&Probe>,
    progress: Option<Progress>,
    hole: &Hole,
    strict: bool,
) -> io::Result<(Bytes, bool)> {
    if let Some(access) = &hole.access {
        access(&segment.message_id).await?;
    }
    let claimed = segment.size;
    // A healed segment's size is the posted one a provider quorum measured.
    let posted_size = |hole: &Hole| {
        if segment.trusted {
            claimed
        } else {
            hole.gaps.as_ref().map_or(claimed, |gaps| {
                gaps.posted(hole.index)
                    .map_or_else(|| gaps.size(hole.index, claimed), |(_, len)| len)
            })
        }
    };
    // While the untrusted layout is unchecked, one read at a time asks the providers
    // where the file is posted; the others wait for its answer instead of each walking
    // every provider (#634). Held until that read's first answer is in.
    let mut sweep = match &hole.gaps {
        // A hedge exists to overtake a slow fetch, which may hold the sweep itself.
        Some(gaps)
            if !segment.trusted
                && !strict
                && segment.expect.is_some()
                && !matches!(source, Source::Hedge { .. }) =>
        {
            gaps.sweep(hole.index).await
        }
        _ => None,
    };
    let mut size = usize::try_from(posted_size(hole))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "segment too large"))?;
    let id = &segment.message_id;
    // A healed segment is expected where the quorum measured it; an untrusted layout's
    // guess is checked until the file has shown it is wrong.
    let healed = (!segment.trusted)
        .then(|| {
            hole.gaps
                .as_ref()
                .and_then(|gaps| gaps.posted_expect(hole.index))
        })
        .flatten();
    // A strict read always enforces the layout, even if earlier playback stopped
    // checking an untrusted guess: only normal playback may retry without it.
    let expect = if strict {
        segment.expect
    } else {
        healed.or_else(|| {
            segment.expect.filter(|_| {
                segment.trusted
                    || hole
                        .gaps
                        .as_ref()
                        .is_none_or(|gaps| gaps.validates(hole.index))
            })
        })
    };
    let allow_unplaced = !strict && !segment.trusted;
    // An untrusted layout whose size is a lower bound (`at_least`) vouches only for a
    // prefix of the article: a strict read keeps those bytes and drops the rest.
    let strict_prefix = strict
        && !segment.trusted
        && expect.is_some_and(|e| {
            e.min_len != 0 && u64::from(e.min_len) == segment.size && e.max_len == u32::MAX
        });
    let repaired = match &hole.omitted {
        Some(key) => client.repaired_omitted(key).await,
        None if strict => client.repaired(id, expect).await,
        None => {
            // Placed by offset on trusted runs, as before; the size decides below.
            let placed = segment.expect.filter(|_| segment.trusted);
            client
                .repaired(id, placed.map(|expect| Expect::at(expect.offset)))
                .await
        }
    };
    // A damaged local repair must not hide a provider's copy. Its error is reported only
    // when no provider has the article, and it skips the gap filler: a repair existed.
    let (repaired, mut local) = match repaired {
        Ok(repaired) => (repaired, None),
        Err(error) => (None, Some(io::Error::other(Arc::new(error)))),
    };
    // A repair that misses an untrusted guess is a copy as posted: a provider copy that
    // fits is preferred, and the repair plays when no provider has one.
    let mut as_posted = None;
    if let Some(mut body) = repaired {
        if strict_prefix {
            body.data.truncate(size);
        }
        if body.data.len() == size {
            if let Some(gaps) = &hole.gaps {
                gaps.repaired(hole.index);
            }
            client.note_repair_served();
            return Ok((body.data, false));
        }
        if !segment.trusted && !strict {
            as_posted = Some(body.data);
        }
        local = Some(io::Error::new(
            io::ErrorKind::InvalidData,
            "repair size differs from layout",
        ));
    }
    if local.is_none() && !strict && hole.gaps.as_ref().is_some_and(|g| g.is_hole(hole.index)) {
        return Ok((hole.filler.fill(hole.at, size).into(), true));
    }
    let workload = if strict {
        Workload::Health
    } else {
        Workload::Stream
    };
    let cached = matches!(
        source,
        Source::Shared(_) | Source::Hedge { cache: Some(_), .. }
    );
    let body = if id.is_empty() {
        Err(Arc::new(Error::NotFound))
    } else {
        let resend = progress.clone();
        let body = request(client, source, id, workload, expect, probe, progress).await;
        // A hit at a non-zero offset shows the layout's cumulative sizes hold up to it;
        // the first segment fits any layout and says nothing.
        if body.is_ok()
            && expect.is_some_and(|expect| expect.offset > 0)
            && let Some(gaps) = hole.gaps.as_ref().filter(|_| !segment.trusted)
        {
            gaps.confirm();
        }
        if !matches!(&body, Err(error) if matches!(&**error, Error::Placement(_))) {
            drop(sweep.take());
        }
        match body {
            Ok(mut data) if strict_prefix => {
                data.truncate(size);
                Ok((data, false))
            }
            // No provider has a copy that fits an untrusted guess: play one as posted.
            Err(error) if allow_unplaced => match &*error {
                Error::Placement(placement) => {
                    // A quorum measured the posted geometry: expect this segment
                    // where it is posted, so the first provider's copy fits at once.
                    let adopted = adopt(hole, placement);
                    // The sweep is over either way: the waiting reads go on.
                    drop(sweep.take());
                    if adopted {
                        size = usize::try_from(posted_size(hole)).unwrap_or(usize::MAX);
                        if let Some(suppressed) = hole.gaps.as_ref().and_then(|gaps| gaps.log()) {
                            tracing::warn!(
                                item = hole.item.as_deref(),
                                segment = hole.index,
                                offset = placement.offset,
                                len = placement.len,
                                providers = placement.providers,
                                suppressed,
                                "adopted the posted layout a provider quorum measured"
                            );
                        }
                        let healed = hole
                            .gaps
                            .as_ref()
                            .and_then(|gaps| gaps.posted_expect(hole.index));
                        request(client, source, id, workload, healed, probe, resend)
                            .await
                            .map(|data| (data, false))
                    } else {
                        unresolved(segment, hole, expect, placement);
                        request(client, source, id, workload, None, probe, resend)
                            .await
                            .map(|data| (data, true))
                    }
                }
                _ => Err(error),
            },
            body => body.map(|data| (data, false)),
        }
    };
    if let Some(local) = local {
        // A wrong-size cache entry must not stand in for a provider's copy of a repair.
        // It is asked again as the copy was found: a copy that fit nowhere, without
        // the layout's guess.
        let body = match body {
            Ok((data, explained)) if cached && data.len() != size => {
                let expect = expect.filter(|_| !explained);
                match client
                    .provider_body_with(id, workload, probe, None, expect)
                    .await
                {
                    // As above: no copy fits an untrusted guess, so play one as posted.
                    Err(Error::Placement(placement)) if allow_unplaced => {
                        if adopt(hole, &placement) {
                            size = usize::try_from(posted_size(hole)).unwrap_or(usize::MAX);
                            let healed = hole
                                .gaps
                                .as_ref()
                                .and_then(|gaps| gaps.posted_expect(hole.index));
                            client
                                .provider_body_with(id, workload, probe, None, healed)
                                .await
                                .map(|body| (body.data, false))
                                .map_err(Arc::new)
                        } else {
                            unresolved(segment, hole, expect, &placement);
                            client
                                .provider_body_with(id, workload, probe, None, None)
                                .await
                                .map(|body| (body.data, true))
                                .map_err(Arc::new)
                        }
                    }
                    body => body.map(|body| (body.data, explained)).map_err(Arc::new),
                }
            }
            body => body,
        };
        let (data, explained) = match body.map_err(io::Error::other) {
            Ok(body) => body,
            // A provider outage stays transient, so read-ahead still refetches.
            Err(error) if is_transient(&error) => return Err(error),
            Err(_) => match as_posted {
                Some(data) => {
                    if let Some(gaps) = &hole.gaps {
                        gaps.repaired(hole.index);
                    }
                    client.note_repair_served();
                    // Warns, throttled, that the repair is aligned to the layout.
                    return sized(&data, segment, size, hole, strict);
                }
                None => return Err(local),
            },
        };
        if data.len() == size {
            // A later read whose repair is gone must ask providers, not fill.
            if let Some(gaps) = &hole.gaps {
                gaps.served(hole.index);
            }
            return Ok((data, false));
        }
        if !strict && (explained || expect.is_some()) {
            if let Some(gaps) = &hole.gaps {
                gaps.served(hole.index);
            }
            return Ok((resized(&data, size), false));
        }
        return sized(&data, segment, size, hole, strict);
    }
    match body {
        Ok((data, _)) if data.len() == size => Ok((data, false)),
        // The copy fits the layout's guess (the end of untrusted data needs only the bytes
        // a reader uses), or it was named above as fitting nowhere.
        Ok((data, explained)) if !strict && (explained || expect.is_some()) => {
            Ok((resized(&data, size), false))
        }
        Ok((data, _)) => sized(&data, segment, size, hole, strict),
        Err(error)
            if !strict
                && matches!(
                    *error,
                    Error::NotFound
                        | Error::CrcMismatch { .. }
                        | Error::Yenc(_)
                        | Error::Placement(_)
                ) =>
        {
            let suppressed = hole.gaps.as_ref().map_or(Some(0), |gaps| {
                gaps.found(hole.index);
                gaps.log()
            });
            if let Some(suppressed) = suppressed {
                tracing::warn!(
                    message_id = %segment.message_id,
                    size,
                    reason = %error,
                    suppressed,
                    "filling unavailable segment"
                );
            }
            if let Some(report) = &hole.report {
                let fault = match *error {
                    Error::NotFound => Fault::Missing,
                    _ => Fault::Corrupt,
                };
                report(hole.index, fault);
            }
            Ok((hole.filler.fill(hole.at, size).into(), true))
        }
        Err(error) => Err(io::Error::other(error)),
    }
}

/// A body from `source`; `expect` as in [`Client::body_with`].
async fn request(
    client: &Arc<Client>,
    source: Source<'_>,
    id: &str,
    workload: Workload,
    expect: Option<Expect>,
    probe: Option<&Probe>,
    progress: Option<Progress>,
) -> Result<Bytes, Arc<Error>> {
    match source {
        Source::Direct => client
            .provider_body_with(id, workload, probe, progress.as_ref(), expect)
            .await
            .map(|body| body.data)
            .map_err(Arc::new),
        Source::Shared(cache) => {
            cache
                .body(client, id, workload, expect, probe, progress)
                .await
        }
        Source::Hedge {
            cache: Some(cache),
            avoid,
        } => cache.hedge(client, id, expect, probe, avoid).await,
        Source::Hedge { cache: None, avoid } => client
            .provider_hedge(id, probe, expect, avoid)
            .await
            .map(|body| body.data)
            .map_err(Arc::new),
    }
}

/// No provider has a copy of an untrusted segment posted where the layout guesses: the
/// guess or every provider is wrong. Remembered for the file so it is asked once.
/// Adopts the posted geometry a provider quorum measured for `hole`'s segment. The
/// file's first adoption, from either read path, is timed and logged.
fn adopt(hole: &Hole, placement: &Placement) -> bool {
    let Some(gaps) = hole.gaps.as_ref() else {
        return false;
    };
    let adopted = gaps.adopt(hole.index, placement, hole.segments);
    if adopted && let Some(took) = gaps.take_adoption() {
        log_adoption(hole.item.as_deref(), took, placement.providers);
    }
    adopted
}

/// Once per file and not throttled, so a report shows how long the first reads of a
/// fresh release really waited for the posted layout.
fn log_adoption(item: Option<&str>, took: Duration, providers: u16) {
    let took_ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
    tracing::info!(item, took_ms, providers, "the posted layout was adopted");
}

fn unresolved(segment: &Segment, hole: &Hole, expect: Option<Expect>, placement: &Placement) {
    let paused = hole
        .gaps
        .as_ref()
        .is_some_and(|gaps| gaps.unresolved(hole.index));
    let expect = expect.unwrap_or(Expect::at(0));
    // Analysis reads share no file state; playback names the file once a minute.
    if let Some(suppressed) = hole.gaps.as_ref().and_then(|gaps| gaps.log()) {
        tracing::warn!(
            item = hole.item.as_deref(),
            segment = hole.index,
            expected_offset = expect.offset,
            expected_min_len = expect.min_len,
            expected_max_len = expect.max_len,
            offset = placement.offset,
            len = placement.len,
            decoded = placement.decoded,
            file_size = placement.file_size,
            part = placement.part,
            total = placement.total,
            layout_offset = hole.at,
            basis = "untrusted",
            provider = placement.provider,
            providers = placement.providers,
            agree = placement.agree,
            size = segment.size,
            reason = "no provider has a copy posted where the layout guesses",
            suppressed,
            "playing a segment as posted"
        );
    }
    if paused {
        tracing::warn!(
            item = hole.item.as_deref(),
            reason = "segments disagree with the file's untrusted layout",
            "no longer checking where this file's segments are posted until it is idle"
        );
    }
}

/// A provider body whose size disagrees with the layout: strict reads fail, playback aligns it.
fn sized(
    data: &[u8],
    segment: &Segment,
    size: usize,
    hole: &Hole,
    strict: bool,
) -> io::Result<(Bytes, bool)> {
    if strict {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "decoded size differs from layout",
        ));
    }
    let suppressed = hole.gaps.as_ref().map_or(Some(0), |gaps| {
        gaps.found(hole.index);
        gaps.log()
    });
    if let Some(suppressed) = suppressed {
        tracing::warn!(
            message_id = %segment.message_id,
            size,
            decoded = data.len(),
            reason = "decoded size differs from layout",
            suppressed,
            "filling segment whose decoded size differs from layout"
        );
    }
    // A size that still disagrees without an expectation is padded or cut with a
    // throttled warning: playback alignment is the accepted ceiling here, strict reads
    // already fail above, and the hole was marked when the disagreement was logged.
    Ok((resized(data, size), false))
}

/// `data` padded with zeros or cut to `size`.
fn resized(data: &[u8], size: usize) -> Bytes {
    let mut data = data.to_vec();
    data.resize(size, 0);
    data.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_a_consumed_fetch_returns_an_error() {
        let result = Ok(((Bytes::new(), None, false), Duration::ZERO));
        let mut task = FetchTask::Ready(Box::new(result));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(matches!(task.poll(&mut cx), Poll::Ready(Ok(_))));
        let Poll::Ready(Err(error)) = task.poll(&mut cx) else {
            panic!("a consumed fetch must return an error");
        };
        assert_eq!(error.to_string(), "attempted to poll a consumed fetch");
    }

    #[test]
    fn pace_is_handed_to_only_one_consecutive_reader() {
        let pace = Pace::default();
        let (first, carried) = pace.acquire(64);
        assert_eq!(carried, 0);
        pace.record(first, 128, 4096);

        let (stale, carried) = pace.acquire(64);
        assert_eq!(carried, 0, "a gap opens at the floor");
        pace.record(stale, 65, 1);
        let (second, carried) = pace.acquire(128);
        assert_eq!(carried, 0, "a stale reader cannot overwrite newer progress");

        pace.record(second, 129, 1);
        let (third, carried) = pace.acquire(129);
        assert_eq!(carried, 1);
        let (_, carried) = pace.acquire(129);
        assert_eq!(carried, 0, "only one parallel successor inherits progress");
        pace.record(third, 130, 2);
        let (_, carried) = pace.acquire(130);
        assert_eq!(carried, 0, "a superseded owner cannot publish progress");
    }

    #[test]
    fn sequential_prefetch_preserves_opening_seek_and_bounded_windows() {
        let layout = Arc::new(Layout::new(vec![
            Segment {
                message_id: "large@test".into(),
                size: 4_194_304,
                expect: None,
                trusted: true,
            };
            100
        ]));
        let mut reader = SegmentReader::new(Arc::new(Client::new([])), layout, 14)
            .with_sequential_prefetch(40)
            .with_prewarm(false);
        reader.align(0);
        assert_eq!(reader.ahead(), 4);
        reader.consumed_bytes = 8_000_000;
        assert_eq!(reader.ahead(), 5);
        reader.consumed_bytes = 32_000_000;
        assert_eq!(reader.ahead(), 20);
        reader.consumed_bytes = 80_000_000;
        assert_eq!(reader.ahead(), 40);
        reader.align(50);
        assert_eq!(reader.ahead(), 4);
        reader.set_end(400_000_000);
        assert_eq!(reader.ahead(), 14);
        reader.set_end(reader.layout.len());
        reader.consumed_bytes = 80_000_000;
        assert_eq!(reader.with_strict().ahead(), 14);
    }

    #[test]
    fn the_step_back_limit_is_the_opening_floor_in_bytes() {
        let layout = Arc::new(Layout::new(vec![
            Segment {
                message_id: "large@test".into(),
                size: 1024 * 1024,
                expect: None,
                trusted: true,
            };
            40
        ]));
        let mut reader = SegmentReader::new(Arc::new(Client::new([])), layout, 32);
        reader.head = 20;
        assert!(reader.step_back_within_opening_floor(4));
        assert!(!reader.step_back_within_opening_floor(3));

        reader.layout = Arc::new(Layout::new(vec![
            Segment {
                message_id: "small@test".into(),
                size: 100,
                expect: None,
                trusted: true,
            };
            100_000
        ]));
        reader.head = 80_001;
        assert!(reader.step_back_within_opening_floor(1));
        assert!(!reader.step_back_within_opening_floor(0));
    }

    #[tokio::test]
    async fn a_short_step_back_marks_its_new_head_cold() {
        let layout = Arc::new(Layout::new(vec![
            Segment {
                message_id: "cold@test".into(),
                size: 1000,
                expect: None,
                trusted: false,
            };
            8
        ]));
        let mut reader =
            SegmentReader::new(Arc::new(Client::new([])), layout, 6).with_prewarm(false);
        reader.align(4);
        reader.schedule(4);
        reader.cold = None;

        reader.align(2);
        tokio::task::yield_now().await;

        assert_eq!((reader.head, reader.next), (2, 8));
        assert_eq!(reader.pending.len(), 6);
        assert_eq!(reader.cold, Some(2));
        assert_eq!(reader.extended, Some(4));
        assert!(reader.pending[0].demand.is_blocking());
        assert!(!reader.pending[2].demand.is_blocking());

        reader.align(1);
        assert_eq!(
            reader.extended,
            Some(4),
            "a repeated step keeps the oldest boundary"
        );
        reader.head = 5;
        reader.current = Some((3, (Bytes::new(), None, false)));
        reader.clear_consumed_extension();
        assert_eq!(
            reader.extended,
            Some(4),
            "a held prepended body stays protected"
        );
        reader.current = Some((4, (Bytes::new(), None, false)));
        reader.clear_consumed_extension();
        assert_eq!(reader.extended, None);
    }

    #[tokio::test]
    async fn an_empty_or_lazy_window_restarts_on_a_step_back() {
        let layout = Arc::new(Layout::new(vec![
            Segment {
                message_id: "restart@test".into(),
                size: 1000,
                expect: None,
                trusted: false,
            };
            8
        ]));
        let mut reader =
            SegmentReader::new(Arc::new(Client::new([])), layout, 6).with_prewarm(false);
        reader.head = 4;
        reader.next = 4;
        reader.align(0);
        assert_eq!((reader.head, reader.next), (0, 0));
        assert_eq!(reader.extended, None);

        reader.lazy = true;
        reader.head = 4;
        reader.next = 5;
        let fetch = reader.make_fetch(4);
        reader.pending.push_back(fetch);
        reader.align(2);
        tokio::task::yield_now().await;
        assert_eq!((reader.head, reader.next), (2, 2));
        assert!(reader.pending.is_empty());
        assert_eq!(reader.extended, None);

        reader.lazy = true;
        reader.align(4);
        reader.schedule(4);
        reader.align(2);
        assert_eq!(reader.extended, Some(4));
        assert_eq!(reader.pending.len(), reader.next - 2);
    }

    #[tokio::test]
    async fn a_geometry_heal_restarts_an_extended_window_at_the_new_position() {
        let layout = Arc::new(Layout::new(vec![
            Segment {
                message_id: "geometry@test".into(),
                size: 1000,
                expect: None,
                trusted: false,
            };
            8
        ]));
        let gaps = Arc::new(Gaps::default());
        let trace = Arc::new(Trace::new(100));
        let mut reader = SegmentReader::new(Arc::new(Client::new([])), layout, 6)
            .with_gaps(Arc::clone(&gaps))
            .with_prewarm(false)
            .with_trace(Arc::clone(&trace));
        reader.align(4);
        reader.schedule(4);
        let next = reader.next;
        reader.align(2);
        assert_eq!(reader.extended, Some(4));
        assert_eq!((reader.head, reader.next), (2, next));
        assert_eq!(reader.pending.len(), next - 2);
        reader.pos = 2500;
        reader.consumed_bytes = 1234;
        reader.ramp_lifted = true;
        reader.current = Some((3, (Bytes::new(), None, false)));
        reader.previous = Some((2, Bytes::new()));

        let cache = Arc::new(GeometryCache::new(Duration::from_secs(60)));
        cache.store(
            "file",
            HealedGeometry {
                part_len: 500,
                file_size: 4000,
                segments: 8,
            },
        );
        gaps.share_geometry(&cache, "file");
        let generation = gaps.generation();
        reader.update_geometry(generation);
        tokio::task::yield_now().await;

        assert_eq!((reader.head, reader.next), (5, 5));
        assert!(reader.pending.is_empty());
        assert!(reader.current.is_none() && reader.previous.is_none());
        assert!(reader.extended.is_none() && !reader.ramp_lifted);
        assert_eq!(reader.consumed_bytes, 0);
        assert!(
            trace
                .records()
                .0
                .iter()
                .any(|record| matches!(record.event, Event::Window { segment: 5 }))
        );
    }

    #[tokio::test]
    async fn a_geometry_heal_after_the_extension_is_consumed_keeps_the_window() {
        let layout = Arc::new(Layout::new(vec![
            Segment {
                message_id: "settled@test".into(),
                size: 1000,
                expect: None,
                trusted: false,
            };
            8
        ]));
        let gaps = Arc::new(Gaps::default());
        let trace = Arc::new(Trace::new(100));
        let mut reader = SegmentReader::new(Arc::new(Client::new([])), layout, 6)
            .with_gaps(Arc::clone(&gaps))
            .with_prewarm(false)
            .with_trace(Arc::clone(&trace));
        reader.align(4);
        reader.schedule(4);
        let next = reader.next;
        reader.align(2);
        reader.head = 5;
        reader.current = Some((4, (Bytes::new(), None, false)));
        reader.clear_consumed_extension();
        assert_eq!(reader.extended, None);
        let pending = reader.pending.len();
        reader.consumed_bytes = 1234;
        reader.ramp_lifted = true;
        reader.current = Some((5, (Bytes::new(), None, false)));
        reader.previous = Some((4, Bytes::new()));

        let cache = Arc::new(GeometryCache::new(Duration::from_secs(60)));
        cache.store(
            "file",
            HealedGeometry {
                part_len: 500,
                file_size: 4000,
                segments: 8,
            },
        );
        gaps.share_geometry(&cache, "file");
        reader.update_geometry(gaps.generation());
        tokio::task::yield_now().await;

        assert_eq!((reader.head, reader.next), (5, next));
        assert_eq!(reader.pending.len(), pending);
        assert!(reader.current.is_some() && reader.previous.is_some());
        assert_eq!(reader.consumed_bytes, 1234);
        assert!(reader.ramp_lifted);
    }

    #[test]
    fn a_spent_quota_is_transient_but_a_missing_article_is_not() {
        let wrap = |error: Error| io::Error::other(Arc::new(error));
        assert!(is_transient(&wrap(Error::QuotaExhausted)));
        assert!(is_transient(&wrap(Error::Unavailable)));
        assert!(!is_transient(&wrap(Error::NotFound)));
    }

    #[test]
    fn read_ahead_repair_widens_window_by_measured_rate_capped_by_budget() {
        // Ported from ReadAheadRepairCeilingTests.Ceiling_ExtendsWithDeliveryRate_WhenReadAheadRepairEnabled.
        let client = Arc::new(Client::new([]));
        let segments: Vec<Segment> = (0..8)
            .map(|i| Segment {
                message_id: format!("seg-{i}@test"),
                size: 100_000,
                expect: None,
                trusted: false,
            })
            .collect();
        let layout = Arc::new(Layout::new(segments));
        let budget = Budget::new(4_000_000);
        let reader =
            SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 2).with_budget(budget);
        let stock = reader.ahead();
        assert!(stock > 0);

        // Enabled but no delivery rate yet: the stock window applies unchanged.
        let mut reader = reader.with_read_ahead(Some(60));
        assert_eq!(reader.ahead(), stock);

        // 1 MB/s × 60 s = 60 MB, capped by the 4 MB article budget → 40 segments of 100 kB.
        reader.set_delivery_rate_for_tests(1_000_000.0);
        assert_eq!(reader.ahead(), 40);

        // 1 kB/s × 60 s = 60 kB, below one segment: no widening past the stock window.
        reader.set_delivery_rate_for_tests(1_000.0);
        assert_eq!(reader.ahead(), stock);

        // A paced bounded range keeps its ramp instead of repair widening.
        reader.set_end(reader.layout.len() - 1);
        let paced = reader.with_paced_read_ahead(true);
        assert_eq!(paced.ahead(), 2, "repair cannot widen the paced ramp");

        // Disabled again: rate never widens.
        let reader = paced.with_paced_read_ahead(false).with_read_ahead(None);
        assert_eq!(reader.ahead(), 2, "the default bounded window is unchanged");
    }

    #[test]
    fn read_ahead_races_follow_the_configured_window() {
        // Off: nothing ahead of the head is raced.
        assert!(race_positions(0, 8).is_empty());
        assert_eq!(race_positions(2, 8).collect::<Vec<_>>(), [1, 2]);
        // Never past the last fetch the window actually queued.
        assert_eq!(race_positions(8, 3).collect::<Vec<_>>(), [1, 2]);
        assert!(race_positions(8, 1).is_empty());
        assert!(race_positions(8, 0).is_empty());
    }

    #[test]
    fn the_read_ahead_race_builder_clamps_to_its_range() {
        let reader = |hedges: u32| {
            let segments = (0..4)
                .map(|i| Segment {
                    message_id: format!("seg-{i}@test"),
                    size: 100,
                    expect: None,
                    trusted: false,
                })
                .collect();
            SegmentReader::new(
                Arc::new(Client::new([])),
                Arc::new(Layout::new(segments)),
                4,
            )
            .with_read_ahead_hedges(hedges)
        };
        assert_eq!(reader(0).read_ahead_hedges, 0);
        assert_eq!(reader(99).read_ahead_hedges, *READ_AHEAD_HEDGES_RANGE.end());
        assert_eq!(reader(3).read_ahead_hedges, 3);
    }

    #[test]
    fn a_budget_above_4_gb_keeps_its_full_capacity_but_caps_one_lease() {
        let budget = Budget::new(8_000_000_000);
        assert_eq!(budget.capacity(), 8_000_000_000);
        assert_eq!(budget.available(), 8_000_000_000);
        assert_eq!(budget.max_lease(), u32::MAX);
        assert_eq!(Budget::new(2_000_000_000).max_lease(), 2_000_000_000);
    }

    #[test]
    fn playback_identity_follows_the_readers_final_mode() {
        let layout = Arc::new(Layout::new(vec![Segment {
            message_id: "mode@test".into(),
            size: 1,
            expect: None,
            trusted: true,
        }]));
        let reader = || SegmentReader::new(Arc::new(Client::new([])), layout.clone(), 1);
        let budget = Budget::new(100);

        let playback = reader().with_budget(budget.clone());
        assert_eq!(playback.budget.as_ref().unwrap().account.reader, Some(1));
        let analysis = playback.with_strict();
        assert_eq!(analysis.budget.as_ref().unwrap().account.reader, None);

        let bulk = reader().with_budget(budget.clone()).with_bulk();
        assert_eq!(bulk.budget.as_ref().unwrap().account.reader, None);
        let bulk = reader().with_bulk().with_budget(budget.clone());
        assert_eq!(bulk.budget.as_ref().unwrap().account.reader, None);
        let strict = reader().with_strict().with_budget(budget);
        assert_eq!(strict.budget.as_ref().unwrap().account.reader, None);
    }

    #[test]
    fn a_contested_refill_stops_at_the_exclusive_range_boundary() {
        let layout = Layout::new(vec![
            Segment {
                message_id: "boundary@test".into(),
                size: 100,
                expect: None,
                trusted: true,
            };
            4
        ]);
        assert_eq!(layout.end_index(0), 0);
        assert_eq!(layout.end_index(1), 1);
        assert_eq!(layout.end_index(100), 1);
        assert_eq!(layout.end_index(101), 2);
        assert_eq!(layout.end_index(400), 4);
        assert_eq!(layout.end_index(500), 4);
    }

    #[tokio::test]
    async fn a_late_reader_can_build_lead_before_its_next_demand() {
        use tokio::io::AsyncReadExt;

        // Warm, disjoint entries remove provider timing. Even a cache hit needs
        // a byte lease before fetching. Each reader can fill the entire budget.
        const SIZE: usize = 1_000_000;
        const AHEAD: usize = 7;
        // Observe successful prefetch without polling the head (which would
        // make it urgent and let it bypass the budget).
        async fn ready(fetch: &mut Fetch, tag: u8) {
            let result = std::future::poll_fn(|cx| fetch.task.poll(cx))
                .await
                .unwrap();
            let ((body, permit, filled), _) = &result;
            assert!(!filled && permit.is_some());
            assert_eq!(body[0], tag);
            fetch.task = FetchTask::Ready(Box::new(Ok(result)));
        }

        let budget = Budget::new((AHEAD + 1) * SIZE);
        // Either cache shard must fit all 56 entries regardless of the hash split.
        let cache = Arc::new(Cache::new(true, 128_000_000));
        let open = |tag: u8| {
            let body = infinidysk_nntp::Body {
                data: Bytes::from(vec![tag; SIZE]),
                offset: 0,
                file_size: SIZE as u64,
                part: None,
                total: None,
                announced: SIZE as u64,
            };
            let layout = Layout::new(
                (0..28)
                    .map(|i| {
                        let message_id = format!("{tag}-{i}@test");
                        cache.insert(&message_id, &body);
                        Segment {
                            message_id,
                            size: SIZE as u64,
                            expect: None,
                            trusted: true,
                        }
                    })
                    .collect(),
            );
            SegmentReader::new(Arc::new(Client::new([])), Arc::new(layout), AHEAD)
                .with_whole_articles()
                .with_budget(budget.clone())
                .with_cache(cache.clone())
        };

        let mut donor = open(1);
        let mut peer = open(2);
        let mut buf = vec![0; SIZE];
        tokio::time::timeout(Duration::from_secs(5), async {
            for _ in 0..12 {
                donor.read_exact(&mut buf).await.unwrap();
            }
            for fetch in &mut donor.pending {
                ready(fetch, 1).await;
            }
            assert_eq!(budget.available(), 0);
            for _ in 0..12 {
                peer.read_exact(&mut buf).await.unwrap();
            }
            assert_eq!(buf[0], 2);

            // Arm each successor before releasing the next article. The
            // first grant alone would pass even without the refill guard.
            let end = donor.next;
            // The fourth release leaves exactly half the budget with the donor.
            for fetch in peer.pending.range_mut(..4) {
                while budget.waiters() == 0 {
                    budget.waiter_entered.notified().await;
                }
                donor.read_exact(&mut buf).await.unwrap();
                assert_eq!(buf[0], 1);
                assert_eq!(donor.next, end);
                ready(fetch, 2).await;
            }
            drop((donor, peer));
            let _drained = budget
                .semaphore
                .acquire_many(u32::try_from(budget.capacity()).unwrap())
                .await
                .unwrap();
            assert_eq!((budget.held(), budget.waiters()), (0, 0));
            assert!(budget.account.usage().readers.is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn held_budget_counts_completed_leases_not_bytes_reserved_for_a_waiter() {
        use futures_util::FutureExt;

        fn lease(budget: &Budget, bytes: u32) -> Lease {
            Lease {
                budget: budget.clone(),
                bytes,
                previous: None,
                acquired: oneshot::channel().0,
                urgent: Arc::new(Notify::new()),
                watch: None,
            }
        }
        let budget = Budget::new(100);
        let mut donor = budget.clone();
        donor.account.reader = Some(1);
        let mut peer = budget.clone();
        peer.account.reader = Some(2);

        let first = lease(&donor, 60).acquire().await.unwrap();
        let small = lease(&peer, 1).acquire().await.unwrap();
        for other in [&budget, &donor, &peer] {
            let mut cancelled = std::pin::pin!(lease(other, 80).acquire());
            assert!(cancelled.as_mut().now_or_never().is_none());
            // Neither analysis nor our own waiter can ask us to yield.
            assert_eq!(
                donor.refill_limit(),
                (other.account.reader == Some(2)).then_some((0, 60))
            );
        }
        drop(small);
        assert_eq!(donor.refill_limit(), None);
        assert_eq!(budget.waiters(), 0);
        assert_eq!(budget.available(), 40);
        let mut waiter = std::pin::pin!(lease(&peer, 80).acquire());
        assert!(waiter.as_mut().now_or_never().is_none());
        // Tokio reserves the free 40 bytes for the waiter, but nothing holds them yet.
        assert_eq!(budget.available(), 0);
        assert_eq!(budget.held(), 60);

        drop(first);
        let second = waiter.await.unwrap();
        assert_eq!(budget.held(), 80);
        drop(second);
        assert_eq!(budget.held(), 0);
        assert_eq!(budget.available(), 100);
        assert!(budget.account.usage().readers.is_empty());
    }

    #[test]
    fn fills_whole_ts_packets_inside_the_gap_only() {
        assert_eq!(Filler::for_name("a.MKV").fill(5, 400), vec![0; 400]);

        // Gap 100..600: packets at 188 and 376 fit, 564 runs past the end.
        let ts = Filler::for_name("a.ts").fill(100, 500);
        let null = |at: usize| {
            ts[at..at + 4] == TS_NULL_HEADER && ts[at + 4..at + 188].iter().all(|&b| b == 0xFF)
        };
        assert!(null(88) && null(276));
        assert!(ts[..88].iter().all(|&b| b == 0));
        assert!(ts[464..].iter().all(|&b| b == 0));

        let m2ts = Filler::for_name("a.m2ts").fill(0, 384);
        assert_eq!(m2ts[..4], [0; 4]);
        assert_eq!(m2ts[4..8], TS_NULL_HEADER);
        assert_eq!(m2ts[196..200], TS_NULL_HEADER);
    }

    #[test]
    fn a_retry_after_switching_to_whole_articles_keeps_served_ranges() {
        let layout = Arc::new(Layout::new(vec![Segment {
            message_id: "whole@test".into(),
            size: 3,
            expect: None,
            trusted: true,
        }]));
        let reader = SegmentReader::new(Arc::new(Client::new([])), layout, 1).with_whole_articles();
        let partial = |served: Vec<std::ops::Range<usize>>| {
            let (_tx, rx) = mpsc::unbounded_channel();
            Partial {
                rx,
                chunks: VecDeque::new(),
                wanted: Arc::new(AtomicBool::new(false)),
                served,
                stopped: false,
            }
        };
        let served: Vec<std::ops::Range<usize>> = std::iter::once(0..2).collect();
        let (progress, kept) =
            reader.partial_fetch(true, Demand::blocking(), None, Some(partial(served)));
        assert!(progress.is_none(), "whole articles stream nothing new");
        let kept = kept.expect("served ranges stay for the divergence check");
        assert!(kept.stopped);
        assert_eq!(kept.served.len(), 1);
        assert_eq!(kept.served[0], 0..2);
        let (progress, kept) =
            reader.partial_fetch(true, Demand::blocking(), None, Some(partial(Vec::new())));
        assert!(progress.is_none() && kept.is_none());
    }
}
