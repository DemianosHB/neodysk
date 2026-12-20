//! Open reads of item files, for the dashboard, and their optional traces.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use infinidysk_core::ItemId;
pub use infinidysk_core::trace::ReadStage;
use infinidysk_core::trace::{Event, Reply, Trace};
use infinidysk_core::wait::{Watch, age, now_ns};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio::sync::watch;

use crate::Reader;

/// A session's read handle, shared with the session so that closing the session — an idle
/// reap whose HTTP body may never be polled again — can tear the reader down and release
/// the article budget its read-ahead holds.
pub(crate) type ReaderSlot = Arc<Mutex<Option<Reader>>>;

/// Finished traced reads kept for inspection.
const KEPT_TRACES: usize = 20;
/// Finished reads kept for [`Sessions::take_ended`] before the oldest are dropped.
const KEPT_ENDED: usize = 10_000;
/// Finished reads kept for the sessions panel and the direct-play summary.
const KEPT_RECENT: usize = 100;
/// Finished reads older than this drop out of the recent list.
const RECENT_AGE: Duration = Duration::from_hours(24);
/// Keep a player that closes its file between ranges safe from automatic repair.
const READ_HOLD: Duration = Duration::from_mins(15);
/// Shorter waits for data are covered by a player's buffer, not stalls.
const MIN_STALL: Duration = Duration::from_secs(1);
/// Shorter pauses between a reader's requests are not traced as idle.
const MIN_IDLE: Duration = Duration::from_millis(50);
/// Faster FUSE metadata calls are only counted, not listed, while tracing.
const MIN_OP: Duration = Duration::from_millis(1);
/// Slow FUSE metadata calls listed while tracing; the oldest go first.
const KEPT_OPS: usize = 1000;
/// A read whose predecessor is at least this old is worth persisting again.
const DAY_NS: u64 = 86_400_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Fuse,
    WebDav,
    /// The play URL (`/adapters/.../play/…`, `/api/search/.../play/…`) in direct mode.
    Play,
}

impl Delivery {
    pub const ALL: [Self; 3] = [Self::Fuse, Self::WebDav, Self::Play];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fuse => "fuse",
            Self::WebDav => "webdav",
            Self::Play => "play",
        }
    }
}

// `Sessions::served` is indexed by `delivery as usize`; keep the array in sync with `ALL`.
const _: () = assert!(
    Delivery::ALL.len() == 3,
    "served array size must match Delivery::ALL"
);

/// Called with an item when an external read served bytes and the item's last read is at
/// least a day old; the app persists that as the item's durable last-read.
pub type ReadHook = Arc<dyn Fn(ItemId) + Send + Sync>;

/// Who opened a file.
#[derive(Clone, Debug)]
pub struct Origin {
    pub delivery: Delivery,
    /// Process, pid and uid/gid (FUSE), or user agent and address (`WebDAV`). Best effort.
    pub client: String,
    /// Player id from a `/view` link, which lets the player find its own reads.
    pub player: Option<String>,
}

/// While set and unexpired, every new item read is traced with `capacity` events.
#[derive(Clone, Copy, Debug)]
pub struct Tracing {
    pub until: Instant,
    pub capacity: usize,
}

/// One open of one item file.
pub struct Session {
    pub id: u64,
    pub item: ItemId,
    pub path: String,
    pub delivery: Delivery,
    pub client: String,
    pub player: Option<String>,
    pub opened_at: SystemTime,
    pub size: u64,
    pub trace: Option<Arc<Trace>>,
    /// Opened by [`Vfs::open_adhoc`](crate::Vfs::open_adhoc): a file streamed straight
    /// from its NZB, never imported, so no listing and no health check covers it (#519).
    adhoc: bool,
    /// What a direct-play read streams, as its play link names it; set once by the
    /// caller that opened it.
    label: OnceLock<String>,
    served: AtomicU64,
    pos: AtomicU64,
    /// Nanoseconds the first read that returned bytes waited in the stream: from its
    /// first pending poll to its bytes. `u64::MAX` before it.
    first_byte_ns: AtomicU64,
    /// [`now_ns`] stamp of the last read that returned bytes; 0 for none yet.
    last_served_ns: AtomicU64,
    stall_ns: AtomicU64,
    stalls: AtomicU64,
    seeks: AtomicU64,
    closed_at: OnceLock<SystemTime>,
    watch: Arc<Watch>,
    /// [`now_ns`] stamps: since when a read waits for data, and when one last returned.
    waiting_since: AtomicU64,
    last_read: AtomicU64,
    /// Woken when something a watcher of this session polls for changes: it closes, a read
    /// starts or stops waiting, it seeks, or it has served [`Self::served_mark`] bytes.
    /// One permit is kept, so a change between two awaits is not lost. One watcher owns it.
    events: tokio::sync::Notify,
    /// The served-byte count that wakes [`Self::changed`]; `u64::MAX` for none.
    served_mark: AtomicU64,
    /// FUSE reads not answered yet.
    requests: Mutex<Vec<Listed>>,
    /// The FUSE file handle, once the open replied.
    handle: OnceLock<u64>,
    /// The read handle's reader slot, attached by [`Handle::new`].
    reader_slot: Mutex<Option<ReaderSlot>>,
}

struct Listed {
    id: u64,
    offset: u64,
    size: u32,
    arrived: Instant,
    stage: ReadStage,
    /// When `stage` began.
    since: Instant,
}

/// A read not answered yet.
#[derive(Clone, Copy, Debug)]
pub struct PendingRead {
    /// The FUSE request id (`unique`).
    pub request: u64,
    pub offset: u64,
    pub size: u32,
    /// Since the request reached the daemon.
    pub age: Duration,
    pub stage: ReadStage,
    /// Since it entered `stage`.
    pub stage_age: Duration,
}

impl Session {
    /// Whether this read streams a file that is not in the tree (#519).
    pub fn is_adhoc(&self) -> bool {
        self.adhoc
    }

    /// What this read streams, as its play link named it, once the opener said so.
    pub fn label(&self) -> Option<&str> {
        self.label.get().map(String::as_str)
    }

    /// Names what this read streams. The first name stays; later ones are ignored.
    pub fn set_label(&self, label: &str) {
        let _ = self.label.set(label.to_owned());
    }

    /// Bytes returned to the reader.
    pub fn served(&self) -> u64 {
        self.served.load(Ordering::Relaxed)
    }

    /// Read position.
    pub fn pos(&self) -> u64 {
        self.pos.load(Ordering::Relaxed)
    }

    pub fn closed_at(&self) -> Option<SystemTime> {
        self.closed_at.get().copied()
    }

    /// Stream wait of the first read that returned bytes: from its first pending poll to
    /// its bytes, zero when they were ready. Excludes time before that read reached the
    /// stream (FUSE ordering and handle-lock waits, the kernel, the player): not
    /// click-to-play time.
    pub fn first_byte(&self) -> Option<Duration> {
        match self.first_byte_ns.load(Ordering::Relaxed) {
            u64::MAX => None,
            ns => Some(Duration::from_nanos(ns)),
        }
    }

    /// Waits for data of at least 1 s, other than for the first byte and the first byte
    /// after a seek: how many, and their total.
    pub fn stalls(&self) -> (u64, Duration) {
        (
            self.stalls.load(Ordering::Relaxed),
            Duration::from_nanos(self.stall_ns.load(Ordering::Relaxed)),
        )
    }

    pub fn seeks(&self) -> u64 {
        self.seeks.load(Ordering::Relaxed)
    }

    /// The segment the reader is blocked on and the read-ahead budget it holds.
    pub fn watch(&self) -> &Watch {
        &self.watch
    }

    /// Shares the handle's reader slot with the session, so closing the session drops it.
    pub(crate) fn attach_reader(&self, slot: ReaderSlot) {
        *self
            .reader_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(slot);
        // Closed before the reader arrived (a read opened during shutdown): the stream
        // ends at once. `close` sets `closed_at` before it takes the reader, so one of the
        // two always sees the other.
        if self.closed_at.get().is_some() {
            drop(self.take_reader());
        }
    }

    /// Takes the reader out of the shared slot, when still there.
    fn take_reader(&self) -> Option<Reader> {
        let slot = self
            .reader_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        slot.and_then(|slot| slot.lock().unwrap_or_else(PoisonError::into_inner).take())
    }

    /// Resolves when the session closed, a read began or stopped waiting, it seeked, or it
    /// reached the byte count of [`notify_when_served`](Self::notify_when_served). The
    /// watcher of a session sleeps on this instead of polling the counters above. It may
    /// resolve with nothing new (a permit kept from an earlier change), so the caller
    /// re-reads what it cares about. Meant for one watcher per session.
    pub async fn changed(&self) {
        self.events.notified().await;
    }

    /// Wakes [`changed`](Self::changed) once the session has served `bytes`, at once when
    /// it already has.
    pub fn notify_when_served(&self, bytes: u64) {
        self.served_mark.store(bytes, Ordering::Relaxed);
        if self.served() >= bytes {
            self.events.notify_one();
        }
    }

    /// How long the current read has waited for data.
    pub fn waiting(&self) -> Option<Duration> {
        age(self.waiting_since.load(Ordering::Relaxed))
    }

    /// Time since a read last returned data.
    pub fn since_read(&self) -> Option<Duration> {
        age(self.last_read.load(Ordering::Relaxed))
    }

    /// FUSE reads not answered yet, oldest first.
    pub fn requests(&self) -> Vec<PendingRead> {
        self.requests_at(Instant::now())
    }

    /// FUSE reads that arrived by `now` and were not answered yet, with ages at `now`.
    pub fn requests_at(&self, now: Instant) -> Vec<PendingRead> {
        let requests = self.lock_requests();
        let mut pending: Vec<_> = requests
            .iter()
            .filter(|r| r.arrived <= now)
            .map(|r| PendingRead {
                request: r.id,
                offset: r.offset,
                size: r.size,
                age: now.saturating_duration_since(r.arrived),
                stage: r.stage,
                stage_age: now.saturating_duration_since(r.since),
            })
            .collect();
        drop(requests);
        pending.sort_by_key(|p| std::cmp::Reverse(p.age));
        pending
    }

    /// The FUSE file handle, once the open replied.
    pub fn handle(&self) -> Option<u64> {
        self.handle.get().copied()
    }

    /// FUSE open `request`, which reached the daemon at `arrived`, replied with `handle`.
    pub fn opened(&self, request: u64, handle: u64, inode: u64, arrived: Instant) {
        let _ = self.handle.set(handle);
        if let Some(trace) = &self.trace {
            let before = trace.started().saturating_duration_since(arrived);
            trace.record(Event::Opened {
                request,
                handle,
                inode,
                before_ns: u64::try_from(before.as_nanos()).unwrap_or(u64::MAX),
            });
        }
    }

    /// Lists FUSE read `id`, which reached the daemon at `arrived`, until the returned
    /// guard ends or drops.
    pub fn request(self: &Arc<Self>, id: u64, offset: u64, size: u32, arrived: Instant) -> Request {
        if let Some(trace) = &self.trace {
            trace.record_at(
                arrived,
                Event::Request {
                    request: id,
                    offset,
                    size,
                },
            );
        }
        self.lock_requests().push(Listed {
            id,
            offset,
            size,
            arrived,
            stage: ReadStage::Order,
            since: arrived,
        });
        Request {
            session: Arc::clone(self),
            id,
            ended: false,
        }
    }

    fn lock_requests(&self) -> MutexGuard<'_, Vec<Listed>> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A FUSE read listed on its session until it ends or drops. Dropped without
/// [`end`](Self::end), it was cancelled (or failed, when dropped by a panic).
pub struct Request {
    session: Arc<Session>,
    id: u64,
    ended: bool,
}

impl Request {
    pub fn stage(&self, stage: ReadStage) {
        if let Some(request) = self
            .session
            .lock_requests()
            .iter_mut()
            .find(|r| r.id == self.id)
        {
            request.stage = stage;
            request.since = Instant::now();
        }
        if let Some(trace) = &self.session.trace {
            trace.record(Event::RequestStage {
                request: self.id,
                stage,
            });
        }
    }

    /// The daemon answers with `bytes`, or an error.
    pub fn end(mut self, bytes: Option<usize>) {
        self.ended = true;
        let result = if bytes.is_some() {
            Reply::Data
        } else {
            Reply::Error
        };
        self.close(result, bytes.unwrap_or(0));
    }

    fn close(&self, result: Reply, bytes: usize) {
        if let Some(trace) = &self.session.trace {
            trace.record(Event::Replied {
                request: self.id,
                bytes: u32::try_from(bytes).unwrap_or(u32::MAX),
                result,
            });
        }
        self.session.lock_requests().retain(|r| r.id != self.id);
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if !self.ended {
            let result = if std::thread::panicking() {
                Reply::Error
            } else {
                Reply::Cancelled
            };
            self.close(result, 0);
        }
    }
}

/// A FUSE metadata call listed while tracing.
#[derive(Clone, Copy, Debug)]
pub struct FuseOp {
    pub op: &'static str,
    /// The FUSE request id (`unique`).
    pub request: u64,
    /// For lookup, the parent directory.
    pub inode: u64,
    /// For lookup, the inode found: the one a later open names.
    pub child: Option<u64>,
    /// Wall clock when it reached the daemon.
    pub arrived: SystemTime,
    pub took: Duration,
    /// `0` for success.
    pub errno: i32,
}

/// A FUSE metadata call in the daemon without a reply yet, while tracing.
#[derive(Clone, Copy, Debug)]
pub struct PendingOp {
    pub op: &'static str,
    pub request: u64,
    pub inode: u64,
    /// Wall clock when it reached the daemon.
    pub arrived: SystemTime,
    pub age: Duration,
}

/// Lists a metadata call as pending until dropped; see [`Sessions::begin_op`].
#[must_use]
pub struct OpInFlight<'a> {
    sessions: &'a Sessions,
    request: u64,
}

impl Drop for OpInFlight<'_> {
    fn drop(&mut self) {
        self.sessions.lock().pending.remove(&self.request);
    }
}

/// Slow FUSE metadata calls while tracing, with counts of what was not listed.
#[derive(Clone, Debug, Default)]
pub struct FuseOps {
    /// Oldest first.
    pub listed: VecDeque<FuseOp>,
    /// Calls seen while tracing, listed or not.
    pub seen: u64,
    /// Calls faster than the listing threshold.
    pub fast: u64,
    /// Listed calls pushed out by newer ones.
    pub dropped: u64,
}

impl FuseOps {
    /// Calls from this long are listed.
    pub const MIN: Duration = MIN_OP;
    /// Listed calls kept at most.
    pub const KEPT: usize = KEPT_OPS;
}

pub struct Sessions {
    next: AtomicU64,
    /// Bytes served since start, indexed like [`Delivery::ALL`].
    served: [AtomicU64; 3],
    /// A tracing window was set, so metadata calls take the lock to be noted.
    traced: AtomicBool,
    /// Deliveries whose reads open already closed, one bit each, indexed like
    /// [`Delivery::ALL`]. Set by [`close_for_shutdown`](Self::close_for_shutdown).
    closing: AtomicU8,
    /// Fired when an external read is worth persisting again.
    read_hook: RwLock<Option<ReadHook>>,
    /// Fires on every tracked read start; a provider test watches it to preempt.
    started: watch::Sender<()>,
    inner: Mutex<Inner>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            next: AtomicU64::default(),
            served: Default::default(),
            traced: AtomicBool::default(),
            closing: AtomicU8::default(),
            read_hook: RwLock::default(),
            started: watch::Sender::new(()),
            inner: Mutex::default(),
        }
    }
}

#[derive(Default)]
struct Inner {
    open: Vec<Arc<Session>>,
    /// Newest last.
    finished: VecDeque<Arc<Session>>,
    /// Every finished read since the last [`Sessions::take_ended`].
    ended: VecDeque<Arc<Session>>,
    /// Set during final shutdown accounting; refuses any new tracked read.
    sealed: bool,
    /// Finished reads for display, newest last, with the instant each one closed. Unlike
    /// `ended` nothing drains it, so the recorder's drain never empties the panel.
    recent: VecDeque<(Instant, Arc<Session>)>,
    playback: Playback,
    tracing: Option<Tracing>,
    ops: FuseOps,
    /// Metadata calls without a reply, by request id: op, inode, arrival.
    pending: HashMap<u64, (&'static str, u64, Instant)>,
}

/// Only the last positive read of an item matters here. The display lists above can be
/// drained or evicted, so repair never reads them.
struct Playback {
    started: Instant,
    swept: Instant,
    recent: HashMap<ItemId, Instant>,
}

impl Default for Playback {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            swept: now,
            recent: HashMap::new(),
        }
    }
}

impl Playback {
    fn prune(&mut self, now: Instant) {
        if now.saturating_duration_since(self.swept) >= READ_HOLD {
            self.recent
                .retain(|_, at| now.saturating_duration_since(*at) < READ_HOLD);
            self.swept = now;
        }
    }
}

impl Inner {
    /// Drops the reads that closed `RECENT_AGE` or longer before `now`.
    fn prune_recent(&mut self, now: Instant) {
        while self
            .recent
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= RECENT_AGE)
        {
            self.recent.pop_front();
        }
    }

    /// The finished reads still kept for display.
    fn recent_reads(&self) -> impl Iterator<Item = &Arc<Session>> {
        self.recent.iter().map(|(_, s)| s)
    }
}

impl Sessions {
    /// Finished reads [`take_ended`](Self::take_ended) holds at most; a full list may
    /// have dropped older ones.
    pub const ENDED_CAPACITY: usize = KEPT_ENDED;

    /// Bytes served since start by `delivery`.
    pub fn served(&self, delivery: Delivery) -> u64 {
        self.served[delivery as usize].load(Ordering::Relaxed)
    }

    /// Reads finished since the last call, oldest first.
    pub fn take_ended(&self) -> Vec<Arc<Session>> {
        self.lock().ended.drain(..).collect()
    }

    /// Stops any future tracked read from starting and returns whether none is still open.
    /// Runs under the same lock as registration and `Guard::drop`, so `true` proves every
    /// tracked read has already moved into [`take_ended`](Self::take_ended) and none can follow.
    pub fn seal_and_check_empty(&self) -> bool {
        let mut inner = self.lock();
        inner.sealed = true;
        inner.open.is_empty()
    }

    /// Whether a read of one of `ids` is open, or finished and not yet taken by
    /// [`take_ended`](Self::take_ended); also `true` while that list is full, since it may
    /// have dropped one. Takes nothing.
    /// Time until Health may try a destructive action on `item`, or `None` when it may
    /// go ahead. An open handle and a read that returned bytes within [`READ_HOLD`] both
    /// protect the file, because a player may close it between two ranges. A file nobody
    /// read since startup waits out the same hold from the start, so a restart never
    /// races a player that is about to reconnect. A `manual` request skips that grace.
    #[must_use]
    pub fn repair_delay(&self, item: ItemId, manual: bool) -> Option<Duration> {
        self.repair_delay_at(item, manual, Instant::now())
    }

    fn repair_delay_at(&self, item: ItemId, manual: bool, now: Instant) -> Option<Duration> {
        let mut inner = self.lock();
        if inner.open.iter().any(|s| s.item == item) {
            return Some(READ_HOLD);
        }
        let playback = &mut inner.playback;
        playback.prune(now);
        let since = playback
            .recent
            .get(&item)
            .copied()
            .or_else(|| (!manual).then_some(playback.started))?;
        drop(inner);
        READ_HOLD
            .checked_sub(now.saturating_duration_since(since))
            .filter(|d| !d.is_zero())
    }

    pub fn has_unread_activity(&self, ids: &HashSet<ItemId>) -> bool {
        let inner = self.lock();
        inner.ended.len() >= KEPT_ENDED
            || inner
                .open
                .iter()
                .chain(&inner.ended)
                .any(|s| ids.contains(&s.item))
    }

    pub fn set_tracing(&self, tracing: Option<Tracing>) {
        let mut inner = self.lock();
        self.traced.store(tracing.is_some(), Ordering::Relaxed);
        inner.tracing = tracing;
    }

    /// Sets the hook fired when an external read is worth persisting again.
    pub fn set_read_hook(&self, hook: ReadHook) {
        *self
            .read_hook
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    fn read_hook(&self) -> Option<ReadHook> {
        self.read_hook
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The tracing window, if still running.
    pub fn tracing(&self) -> Option<Tracing> {
        self.lock().tracing.filter(|t| t.until > Instant::now())
    }

    /// Lists FUSE metadata call `op` as pending while tracing, until the guard drops, so
    /// a pack exported during a hang shows calls that never finished.
    pub fn begin_op(
        &self,
        op: &'static str,
        request: u64,
        inode: u64,
        arrived: Instant,
    ) -> Option<OpInFlight<'_>> {
        if !self.traced.load(Ordering::Relaxed) {
            return None;
        }
        let mut inner = self.lock();
        if inner.tracing.is_none_or(|t| t.until <= Instant::now()) {
            return None;
        }
        // The kernel bounds the requests in flight, so this map stays small.
        inner.pending.insert(request, (op, inode, arrived));
        drop(inner);
        Some(OpInFlight {
            sessions: self,
            request,
        })
    }

    /// Metadata calls without a reply, oldest first.
    pub fn pending_ops(&self) -> Vec<PendingOp> {
        let now = Instant::now();
        let wall = SystemTime::now();
        let mut pending: Vec<_> = self
            .lock()
            .pending
            .iter()
            .map(|(&request, &(op, inode, arrived))| {
                let age = now.saturating_duration_since(arrived);
                PendingOp {
                    op,
                    request,
                    inode,
                    arrived: wall.checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH),
                    age,
                }
            })
            .collect();
        pending.sort_by_key(|p| std::cmp::Reverse(p.age));
        pending
    }

    /// Notes FUSE metadata call `op` that reached the daemon at `arrived`, while tracing.
    pub fn fuse_op(
        &self,
        op: &'static str,
        request: u64,
        inode: u64,
        child: Option<u64>,
        arrived: Instant,
        errno: i32,
    ) {
        if !self.traced.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let took = now.saturating_duration_since(arrived);
        let op = (took >= MIN_OP).then(|| FuseOp {
            op,
            request,
            inode,
            child,
            arrived: SystemTime::now()
                .checked_sub(took)
                .unwrap_or(SystemTime::UNIX_EPOCH),
            took,
            errno,
        });
        let mut inner = self.lock();
        if inner.tracing.is_none_or(|t| t.until <= now) {
            return;
        }
        let ops = &mut inner.ops;
        ops.seen += 1;
        let Some(op) = op else {
            ops.fast += 1;
            return;
        };
        if ops.listed.len() == KEPT_OPS {
            ops.listed.pop_front();
            ops.dropped += 1;
        }
        ops.listed.push_back(op);
        drop(inner);
    }

    /// Slow FUSE metadata calls noted while tracing.
    pub fn fuse_ops(&self) -> FuseOps {
        self.lock().ops.clone()
    }

    /// Whether any file session is open, without copying the session list.
    pub fn has_open(&self) -> bool {
        !self.lock().open.is_empty()
    }

    /// A watch that fires when the next tracked read starts, taken only while no read is
    /// open. The check and the subscription run under the registry lock, so no start can
    /// slip between them; `send_replace` marks every start, even one already closed
    /// again before the receiver polls. `None` while a read is open or the registry is
    /// sealed for shutdown. The watch only notifies; it blocks no new read.
    pub fn watch_while_idle(&self) -> Option<watch::Receiver<()>> {
        let inner = self.lock();
        if inner.sealed || !inner.open.is_empty() {
            return None;
        }
        // Subscribed under the same lock as the check, so no start slips between them.
        let watch = self.started.subscribe();
        drop(inner);
        Some(watch)
    }

    pub fn open(&self) -> Vec<Arc<Session>> {
        self.lock().open.clone()
    }

    /// Closes `session` if it is still open: stamps `closed_at`, drops its reader (freeing
    /// the article budget its read-ahead held), and moves it from the open list to the
    /// ended one. Idempotent, so a read reaped while its handle was still alive (idle
    /// timeout) is recorded once, when the handle drops.
    pub fn close(&self, session: &Arc<Session>) {
        if session.closed_at.set(SystemTime::now()).is_err() {
            return;
        }
        session.events.notify_one();
        // Tear the reader down now: a reaped body may never be polled again, and the
        // read-ahead its reader holds would keep the shared article budget pinned.
        drop(session.take_reader());
        let mut inner = self.lock();
        inner.open.retain(|s| !Arc::ptr_eq(s, session));
        if inner.ended.len() == KEPT_ENDED {
            inner.ended.pop_front();
        }
        inner.ended.push_back(Arc::clone(session));
        let now = Instant::now();
        // Two handles can close in reverse read order, so keep the latest read.
        if let Some(since) = age(session.last_served_ns.load(Ordering::Relaxed))
            && since < READ_HOLD
            && let Some(at) = now.checked_sub(since)
        {
            inner.playback.prune(now);
            let last = inner.playback.recent.entry(session.item).or_insert(at);
            *last = (*last).max(at);
        }
        inner.prune_recent(now);
        if inner.recent.len() == KEPT_RECENT {
            inner.recent.pop_front();
        }
        inner.recent.push_back((now, Arc::clone(session)));
        if let Some(trace) = &session.trace {
            trace.record(Event::End {
                bytes: session.served(),
            });
            if inner.finished.len() == KEPT_TRACES {
                inner.finished.pop_front();
            }
            inner.finished.push_back(Arc::clone(session));
        }
    }

    /// Closes every open read of `deliveries` and closes later ones as they open, for a
    /// graceful stop: a streaming response never ends on its own, so the server could not
    /// drain it. A closed read hands its final byte count to the recorder like any other
    /// and its next poll reads EOF. Returns how many reads it closed.
    pub fn close_for_shutdown(&self, deliveries: &[Delivery]) -> usize {
        let mask = deliveries.iter().fold(0, |m, d| m | 1 << (*d as u8));
        self.closing.fetch_or(mask, Ordering::SeqCst);
        let open: Vec<_> = self
            .lock()
            .open
            .iter()
            .filter(|s| mask & (1 << (s.delivery as u8)) != 0)
            .cloned()
            .collect();
        // `close` takes the lock itself and drops the reader: never with `inner` held.
        for session in &open {
            self.close(session);
        }
        open.len()
    }

    /// Traced reads, open and finished, newest first.
    pub fn traced(&self) -> Vec<Arc<Session>> {
        let inner = self.lock();
        let mut traced: Vec<_> = inner
            .finished
            .iter()
            .chain(inner.open.iter().filter(|s| s.trace.is_some()))
            .cloned()
            .collect();
        drop(inner);
        traced.sort_by_key(|s| std::cmp::Reverse(s.id));
        traced
    }

    pub fn get(&self, id: u64) -> Option<Arc<Session>> {
        let inner = self.lock();
        inner
            .open
            .iter()
            .chain(&inner.finished)
            .find(|s| s.id == id)
            .cloned()
    }

    /// Open reads plus the newest finished reads of the last 24 hours (at most 100),
    /// newest first. The finished part is its own list, so the recorder's
    /// [`take_ended`](Self::take_ended) does not empty it.
    pub fn list(&self) -> Vec<Arc<Session>> {
        self.list_at(Instant::now())
    }

    fn list_at(&self, now: Instant) -> Vec<Arc<Session>> {
        let mut inner = self.lock();
        inner.prune_recent(now);
        newest(inner.open.iter().chain(inner.recent_reads()))
    }

    /// Direct-play reads — open ones and recently finished ones, newest first. They
    /// stream files that were never imported, so this is the only place they are listed
    /// besides [`list`](Self::list) (#519).
    pub fn adhoc(&self) -> Vec<Arc<Session>> {
        let mut inner = self.lock();
        inner.prune_recent(Instant::now());
        newest(
            inner
                .open
                .iter()
                .chain(inner.recent_reads())
                .filter(|s| s.is_adhoc()),
        )
    }

    /// Finds a read by id among open, traced-finished and recently finished reads.
    pub fn find(&self, id: u64) -> Option<Arc<Session>> {
        let mut inner = self.lock();
        inner.prune_recent(Instant::now());
        inner
            .open
            .iter()
            .chain(&inner.finished)
            .chain(inner.recent_reads())
            .find(|s| s.id == id)
            .cloned()
    }

    /// `None` once [`seal_and_check_empty`](Self::seal_and_check_empty) has run: the
    /// server is shutting down and no new tracked read may begin.
    pub(crate) fn start(
        self: &Arc<Self>,
        item: ItemId,
        path: String,
        size: u64,
        origin: Origin,
    ) -> Option<Guard> {
        self.start_inner(item, path, size, origin, false)
    }

    /// Like [`start`](Self::start), for a file that is not in the tree: its read is marked
    /// [`adhoc`](Session::is_adhoc) so the health summary can report it (#519).
    pub(crate) fn start_adhoc(
        self: &Arc<Self>,
        item: ItemId,
        path: String,
        size: u64,
        origin: Origin,
    ) -> Option<Guard> {
        self.start_inner(item, path, size, origin, true)
    }

    fn start_inner(
        self: &Arc<Self>,
        item: ItemId,
        path: String,
        size: u64,
        origin: Origin,
        adhoc: bool,
    ) -> Option<Guard> {
        // One lock for the seal check and the registration, so a read cannot slip in after
        // `seal_and_check_empty` reported the registry empty.
        let mut inner = self.lock();
        if inner.sealed {
            return None;
        }
        let trace = inner
            .tracing
            .filter(|t| t.until > Instant::now())
            .map(|t| Arc::new(Trace::new(t.capacity)));
        if let Some(trace) = &trace {
            trace.record(Event::Open { size });
        }
        let session = Arc::new(Session {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            item,
            path,
            delivery: origin.delivery,
            client: origin.client,
            player: origin.player,
            opened_at: SystemTime::now(),
            size,
            trace,
            adhoc,
            label: OnceLock::new(),
            served: AtomicU64::new(0),
            pos: AtomicU64::new(0),
            first_byte_ns: AtomicU64::new(u64::MAX),
            last_served_ns: AtomicU64::new(0),
            stall_ns: AtomicU64::new(0),
            stalls: AtomicU64::new(0),
            seeks: AtomicU64::new(0),
            closed_at: OnceLock::new(),
            watch: Arc::default(),
            waiting_since: AtomicU64::new(0),
            last_read: AtomicU64::new(0),
            events: tokio::sync::Notify::new(),
            served_mark: AtomicU64::new(u64::MAX),
            requests: Mutex::default(),
            handle: OnceLock::new(),
            reader_slot: Mutex::default(),
        });
        inner.open.push(Arc::clone(&session));
        // Under the same lock as the registration, so a watch taken while idle cannot
        // miss this start.
        self.started.send_replace(());
        drop(inner);
        // A request that arrives after the sweep (a pipelined one on a kept-alive
        // connection) must not open a stream that never ends.
        if self.closing.load(Ordering::SeqCst) & (1 << (session.delivery as u8)) != 0 {
            self.close(&session);
        }
        Some(Guard {
            session,
            sessions: Arc::clone(self),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `reads` newest first.
fn newest<'a>(reads: impl Iterator<Item = &'a Arc<Session>>) -> Vec<Arc<Session>> {
    let mut all: Vec<_> = reads.cloned().collect();
    all.sort_by_key(|s| std::cmp::Reverse(s.id));
    all
}

/// Keeps a session listed as open until dropped.
pub(crate) struct Guard {
    session: Arc<Session>,
    sessions: Arc<Sessions>,
}

impl Guard {
    pub(crate) fn trace(&self) -> Option<Arc<Trace>> {
        self.session.trace.clone()
    }

    pub(crate) fn watch(&self) -> Arc<Watch> {
        Arc::clone(&self.session.watch)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.sessions.close(&self.session);
    }
}

/// An open file: its [`Reader`] behind a shared slot, and for item files the session
/// counting its reads. Closing the session takes the reader out of the slot, which ends
/// reads on this handle and releases its read-ahead budget.
pub struct Handle {
    reader: ReaderSlot,
    session: Option<Guard>,
    /// Since when the reader has been waiting for data.
    waiting: Option<Instant>,
    /// When the last read returned, to trace pauses between reads.
    returned: Option<Instant>,
    /// A seek moved the position and no byte came since: the wait is seek latency.
    seeked: bool,
}

impl Handle {
    pub(crate) fn new(reader: Reader, session: Option<Guard>) -> Self {
        let slot: ReaderSlot = Arc::new(Mutex::new(Some(reader)));
        if let Some(guard) = &session {
            guard.session.attach_reader(Arc::clone(&slot));
        }
        Self {
            reader: slot,
            session,
            waiting: None,
            returned: None,
            seeked: false,
        }
    }

    pub fn session(&self) -> Option<&Arc<Session>> {
        self.session.as_ref().map(|g| &g.session)
    }

    /// The caller reads no further than `end`, so read-ahead stops there.
    pub fn set_end(&mut self, end: u64) {
        if let Some(reader) = self
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            reader.set_end(end);
        }
    }
}

#[allow(clippy::significant_drop_tightening)] // False positive: `this` borrows, it drops nothing.
impl AsyncRead for Handle {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = {
            let mut slot = this.reader.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.as_mut() {
                Some(reader) => Pin::new(reader).poll_read(cx, buf),
                // The session was closed and took the reader: the stream ends.
                None => Poll::Ready(Ok(())),
            }
        };
        let Some(guard) = &this.session else {
            return result;
        };
        let session = &guard.session;
        let now = Instant::now();
        if let (Some(trace), Some(returned)) = (&session.trace, this.returned.take()) {
            let idle = now.saturating_duration_since(returned);
            if idle >= MIN_IDLE {
                trace.record(Event::Idle {
                    ns: u64::try_from(idle.as_nanos()).unwrap_or(u64::MAX),
                });
            }
        }
        match &result {
            Poll::Pending => {
                if this.waiting.is_none() {
                    session.waiting_since.store(now_ns(), Ordering::Relaxed);
                    session.events.notify_one();
                }
                this.waiting.get_or_insert(now);
            }
            Poll::Ready(Ok(())) => {
                session.waiting_since.store(0, Ordering::Relaxed);
                let previous = session.last_read.swap(now_ns(), Ordering::Relaxed);
                let n = (buf.filled().len() - before) as u64;
                if n > 0
                    && (previous == 0 || now_ns().saturating_sub(previous) >= DAY_NS)
                    && let Some(hook) = guard.sessions.read_hook()
                {
                    hook(session.item);
                }
                let before_served = session.served.fetch_add(n, Ordering::Relaxed);
                if before_served < session.served_mark.load(Ordering::Relaxed)
                    && before_served + n >= session.served_mark.load(Ordering::Relaxed)
                {
                    session.events.notify_one();
                }
                session.pos.fetch_add(n, Ordering::Relaxed);
                guard.sessions.served[session.delivery as usize].fetch_add(n, Ordering::Relaxed);
                let waited = this
                    .waiting
                    .take()
                    .map(|at| now.saturating_duration_since(at));
                if waited.is_some() {
                    session.events.notify_one();
                }
                if n > 0 && session.first_byte_ns.load(Ordering::Relaxed) == u64::MAX {
                    let ns = waited.unwrap_or_default().as_nanos();
                    session
                        .first_byte_ns
                        .store(u64::try_from(ns).unwrap_or(u64::MAX - 1), Ordering::Relaxed);
                } else if let Some(waited) = waited.filter(|w| *w >= MIN_STALL && !this.seeked) {
                    let ns = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX);
                    session.stall_ns.fetch_add(ns, Ordering::Relaxed);
                    session.stalls.fetch_add(1, Ordering::Relaxed);
                }
                if n > 0 {
                    session.last_served_ns.store(now_ns(), Ordering::Relaxed);
                    this.seeked = false;
                }
                this.returned = Some(now);
            }
            Poll::Ready(Err(_)) => {
                session.waiting_since.store(0, Ordering::Relaxed);
                if this.waiting.take().is_some() {
                    session.events.notify_one();
                }
            }
        }
        result
    }
}

#[allow(clippy::significant_drop_tightening)] // False positive: `this` borrows, it drops nothing.
impl AsyncSeek for Handle {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let mut slot = self
            .get_mut()
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match slot.as_mut() {
            Some(reader) => Pin::new(reader).start_seek(position),
            None => Ok(()),
        }
    }

    fn poll_complete(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        let this = self.get_mut();
        let result = {
            let mut slot = this.reader.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.as_mut() {
                Some(reader) => Pin::new(reader).poll_complete(cx),
                None => Poll::Ready(Ok(0)),
            }
        };
        if let (Some(guard), Poll::Ready(Ok(to))) = (&this.session, &result) {
            let session = &guard.session;
            let from = session.pos.swap(*to, Ordering::Relaxed);
            if from != *to {
                session.seeks.fetch_add(1, Ordering::Relaxed);
                session.events.notify_one();
                // A seek is the reader's request, not a pause.
                this.returned = None;
                this.seeked = true;
                if let Some(trace) = &session.trace {
                    trace.record(Event::Seek { from, to: *to });
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    use super::*;

    /// Reads one byte after a simulated wait of `MIN_STALL`.
    async fn read_after_wait(handle: &mut Handle) {
        handle.waiting = Instant::now().checked_sub(MIN_STALL);
        handle.read_exact(&mut [0; 1]).await.unwrap();
    }

    #[tokio::test]
    async fn the_wait_after_a_seek_is_not_a_stall() {
        let sessions = Arc::new(Sessions::default());
        let origin = Origin {
            delivery: Delivery::WebDav,
            client: "test".into(),
            player: None,
        };
        let guard = sessions
            .start(ItemId::new(), "/f".into(), 8, origin)
            .expect("session open");
        let mut handle = Handle::new(Reader::Memory(Cursor::new(vec![0; 8])), Some(guard));
        let session = Arc::clone(handle.session().unwrap());
        handle.read_exact(&mut [0; 1]).await.unwrap();

        handle.seek(SeekFrom::Start(4)).await.unwrap();
        read_after_wait(&mut handle).await;
        assert_eq!(session.stalls().0, 0, "first byte after a seek");

        read_after_wait(&mut handle).await;
        assert_eq!(session.stalls().0, 1, "bytes clear the seek");
    }

    #[tokio::test]
    async fn closing_a_session_tears_down_its_reader_while_the_handle_lives() {
        let sessions = Arc::new(Sessions::default());
        let origin = Origin {
            delivery: Delivery::WebDav,
            client: "test".into(),
            player: None,
        };
        let guard = sessions
            .start(ItemId::new(), "/f".into(), 8, origin)
            .expect("session open");
        let mut handle = Handle::new(Reader::Memory(Cursor::new(vec![0; 8])), Some(guard));
        let session = Arc::clone(handle.session().unwrap());
        handle.read_exact(&mut [0; 1]).await.unwrap();

        // An idle reap closes the session without dropping the handle (or its body).
        sessions.close(&session);
        assert!(sessions.open().is_empty());

        // The reader is gone anyway: further reads hit EOF instead of the data.
        let mut buf = [0u8; 8];
        assert_eq!(handle.read(&mut buf).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn close_for_shutdown_ends_http_reads_and_refuses_new_ones() {
        let sessions = Arc::new(Sessions::default());
        let open = |delivery: Delivery| {
            let origin = Origin {
                delivery,
                client: "player".into(),
                player: None,
            };
            let guard = sessions
                .start(ItemId::new(), "/f".into(), 8, origin)
                .expect("session open");
            Handle::new(Reader::Memory(Cursor::new(vec![0; 8])), Some(guard))
        };
        let mut dav = open(Delivery::WebDav);
        let mut play = open(Delivery::Play);
        let mut fuse = open(Delivery::Fuse);
        dav.read_exact(&mut [0; 3]).await.unwrap();

        let closed = sessions.close_for_shutdown(&[Delivery::WebDav, Delivery::Play]);
        assert_eq!(closed, 2);
        let still_open = sessions.open();
        assert_eq!(still_open.len(), 1, "the FUSE read stays open");
        assert_eq!(still_open[0].delivery, Delivery::Fuse);

        let mut buf = [0u8; 8];
        assert_eq!(dav.read(&mut buf).await.unwrap(), 0, "the stream ends");
        assert_eq!(play.read(&mut buf).await.unwrap(), 0);
        assert_eq!(fuse.read(&mut buf).await.unwrap(), 8, "FUSE is untouched");

        // The recorder gets the bytes served before the close.
        let ended = sessions.take_ended();
        assert_eq!(ended.len(), 2);
        let served: Vec<_> = ended.iter().map(|s| s.served()).collect();
        assert!(served.contains(&3) && served.contains(&0), "{served:?}");

        // A read opened after the sweep is born closed; FUSE still opens normally.
        let mut late = open(Delivery::WebDav);
        assert!(late.session().unwrap().closed_at().is_some());
        assert_eq!(late.read(&mut buf).await.unwrap(), 0);
        let late_fuse = open(Delivery::Fuse);
        assert!(late_fuse.session().unwrap().closed_at().is_none());
        assert_eq!(sessions.close_for_shutdown(&[Delivery::WebDav]), 0);
    }

    /// What a session watcher sleeps on (#727): a change resolves `changed()` without a timer.
    #[tokio::test]
    async fn changed_wakes_on_close_seek_and_the_served_mark() {
        use std::time::Duration;
        use tokio::io::AsyncSeekExt;
        let sessions = Arc::new(Sessions::default());
        let origin = Origin {
            delivery: Delivery::Play,
            client: "player".into(),
            player: None,
        };
        let guard = sessions
            .start(ItemId::new(), "/f".into(), 64, origin)
            .expect("session open");
        let session = Arc::clone(&guard.session);
        let mut handle = Handle::new(Reader::Memory(Cursor::new(vec![0; 64])), Some(guard));
        let woken = |session: &Arc<Session>| {
            let session = Arc::clone(session);
            async move {
                tokio::time::timeout(Duration::from_secs(2), session.changed())
                    .await
                    .is_ok()
            }
        };
        let quiet = |session: &Arc<Session>| {
            let session = Arc::clone(session);
            async move {
                tokio::time::timeout(Duration::from_millis(100), session.changed())
                    .await
                    .is_err()
            }
        };

        // Reads that cross no mark and wait for nothing wake nobody.
        session.notify_when_served(40);
        handle.read_exact(&mut [0; 8]).await.unwrap();
        assert!(
            quiet(&session).await,
            "a read below the mark is not an event"
        );

        // The read that reaches the mark wakes the watcher.
        handle.read_exact(&mut [0; 40]).await.unwrap();
        assert!(
            woken(&session).await,
            "reaching the served mark is an event"
        );

        // A mark the session already passed wakes at once.
        session.notify_when_served(10);
        assert!(woken(&session).await);

        // A seek is an event.
        assert!(quiet(&session).await);
        handle.seek(SeekFrom::Start(0)).await.unwrap();
        assert!(woken(&session).await, "a seek is an event");

        // So is the close, and it keeps its permit for a watcher that was busy.
        sessions.close(&session);
        assert!(woken(&session).await, "closing is an event");
    }

    #[test]
    fn list_and_find_cover_open_and_recently_finished_reads() {
        let sessions = Arc::new(Sessions::default());
        let origin = Origin {
            delivery: Delivery::Play,
            client: "player".into(),
            player: None,
        };
        let open_guard = sessions
            .start(ItemId::new(), "/a".into(), 8, origin.clone())
            .expect("session open");
        let open_id = open_guard.session.id;
        let finished = sessions
            .start(ItemId::new(), "/b".into(), 8, origin)
            .expect("session open");
        let finished_id = finished.session.id;
        drop(finished); // Guard::drop closes the session into `ended`.

        // `list` shows the still-open read and the finished one, newest first, and does
        // not drain the finished list.
        let listed = sessions.list();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, finished_id);
        assert_eq!(listed[1].id, open_id);
        assert_eq!(sessions.list().len(), 2, "list must not drain `ended`");

        // `find` resolves open and finished reads by id, unlike `get` (traced only).
        assert!(sessions.find(open_id).is_some());
        assert!(sessions.find(finished_id).is_some());
        assert!(sessions.find(999_999).is_none());
        assert_eq!(sessions.take_ended().len(), 1, "take_ended still works");

        // The recorder's drain does not empty the panel's list, and a second drain gets
        // nothing: the recorder sees each finished read exactly once.
        assert_eq!(sessions.list().len(), 2, "list outlives take_ended");
        assert!(
            sessions.find(finished_id).is_some(),
            "find outlives take_ended"
        );
        assert!(sessions.take_ended().is_empty());
    }

    fn finish_reads(sessions: &Arc<Sessions>, count: usize) -> Vec<u64> {
        let origin = Origin {
            delivery: Delivery::WebDav,
            client: "player".into(),
            player: None,
        };
        (0..count)
            .map(|i| {
                let guard = sessions
                    .start(ItemId::new(), format!("/f{i}"), 8, origin.clone())
                    .expect("session open");
                guard.session.id
            })
            .collect()
    }

    #[test]
    fn recent_keeps_the_newest_reads_while_the_recorder_gets_all() {
        let sessions = Arc::new(Sessions::default());
        let ids = finish_reads(&sessions, KEPT_RECENT + 1);

        let listed: Vec<u64> = sessions.list().iter().map(|s| s.id).collect();
        assert_eq!(listed.len(), KEPT_RECENT);
        assert_eq!(listed[0], ids[KEPT_RECENT], "newest first");
        assert!(!listed.contains(&ids[0]), "the oldest read was pushed out");
        assert!(sessions.find(ids[0]).is_none());
        assert_eq!(sessions.take_ended().len(), KEPT_RECENT + 1);
    }

    #[test]
    fn recent_drops_reads_older_than_the_age_cap() {
        let sessions = Arc::new(Sessions::default());
        finish_reads(&sessions, 2);
        let now = Instant::now();

        assert_eq!(sessions.list_at(now).len(), 2);
        let almost = now + RECENT_AGE.saturating_sub(Duration::from_secs(60));
        assert_eq!(sessions.list_at(almost).len(), 2, "still inside 24 h");
        let later = now + RECENT_AGE + Duration::from_secs(60);
        assert!(
            sessions.list_at(later).is_empty(),
            "past 24 h they drop out"
        );
        assert_eq!(
            sessions.take_ended().len(),
            2,
            "the recorder is not affected"
        );
    }

    #[test]
    fn unread_activity_does_not_depend_on_the_recent_list() {
        let sessions = Arc::new(Sessions::default());
        let guard = traced_session(&sessions);
        let ids = HashSet::from([guard.session.item]);
        drop(guard);
        assert!(sessions.has_unread_activity(&ids));

        sessions.take_ended();
        assert_eq!(sessions.list().len(), 1, "still shown in the panel");
        assert!(
            !sessions.has_unread_activity(&ids),
            "a drained read no longer counts, even while the panel keeps it"
        );
    }

    fn traced_session(sessions: &Arc<Sessions>) -> Guard {
        sessions.set_tracing(Some(Tracing {
            until: Instant::now() + Duration::from_secs(60),
            capacity: 100,
        }));
        let origin = Origin {
            delivery: Delivery::Fuse,
            client: "test".into(),
            player: None,
        };
        sessions
            .start(ItemId::new(), "/f".into(), 8, origin)
            .expect("session open")
    }

    #[test]
    fn unread_snapshot_sees_a_close_until_drain() {
        let sessions = Arc::new(Sessions::default());
        let guard = traced_session(&sessions);
        let member = guard.session.item;
        let ids = HashSet::from([member]);
        let other = HashSet::from([ItemId::new()]);
        assert!(sessions.has_unread_activity(&ids), "open");
        assert!(!sessions.has_unread_activity(&other));
        drop(guard);
        assert!(sessions.has_unread_activity(&ids), "closed, not taken yet");
        assert!(!sessions.has_unread_activity(&other));
        let ended = sessions.take_ended();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].item, member);
        assert!(!sessions.has_unread_activity(&ids), "taken");
    }

    #[test]
    fn requests_trace_their_stages_and_a_drop_is_a_cancellation() {
        let sessions = Arc::new(Sessions::default());
        let guard = traced_session(&sessions);
        let session = &guard.session;
        let arrived = Instant::now();
        session.opened(7, 3, 42, arrived);
        assert_eq!(session.handle(), Some(3));

        let done = session.request(8, 0, 4096, Instant::now());
        let dropped = session.request(9, 4096, 4096, Instant::now());
        done.stage(ReadStage::Lock);
        let pending = session.requests();
        assert_eq!(pending.len(), 2);
        let first = pending.iter().find(|p| p.request == 8).unwrap();
        assert_eq!(first.stage, ReadStage::Lock);
        assert!(first.stage_age <= first.age);

        done.stage(ReadStage::Read);
        done.end(Some(4096));
        drop(dropped);
        assert!(session.requests().is_empty());

        let summary = session.trace.as_ref().unwrap().summary();
        assert_eq!(summary.requests, 2);
        assert_eq!(summary.requests_cancelled, 1);
        assert_eq!(summary.requests_failed, 0);
        assert_eq!(summary.requests_pending, 0);
        assert!(summary.first_reply_ns.is_some());
        assert!(summary.open_before_ns.is_some());
    }

    #[test]
    fn metadata_calls_are_listed_only_while_tracing_and_when_slow() {
        let sessions = Arc::new(Sessions::default());
        let slow = Instant::now()
            .checked_sub(Duration::from_millis(5))
            .unwrap();
        sessions.fuse_op("lookup", 1, 1, None, slow, 0);
        assert_eq!(sessions.fuse_ops().seen, 0, "not tracing");
        assert!(sessions.begin_op("lookup", 1, 1, slow).is_none());

        let _guard = traced_session(&sessions);
        sessions.fuse_op("lookup", 2, 1, Some(7), Instant::now(), 0);
        sessions.fuse_op("lookup", 3, 5, Some(8), slow, 2);
        let ops = sessions.fuse_ops();
        assert_eq!(ops.seen, 2);
        let op = ops.listed.iter().find(|op| op.request == 3).unwrap();
        assert_eq!(
            (op.op, op.request, op.inode, op.child, op.errno),
            ("lookup", 3, 5, Some(8), 2)
        );
        assert!(op.took >= Duration::from_millis(5));
    }

    #[test]
    fn metadata_calls_without_a_reply_are_pending_until_they_finish() {
        let sessions = Arc::new(Sessions::default());
        let _guard = traced_session(&sessions);
        let slow = Instant::now()
            .checked_sub(Duration::from_millis(5))
            .unwrap();
        let stuck = sessions.begin_op("open", 4, 9, slow).unwrap();
        let fresh = sessions.begin_op("getattr", 5, 9, Instant::now()).unwrap();
        let pending = sessions.pending_ops();
        let listed: Vec<_> = pending.iter().map(|p| (p.op, p.request, p.inode)).collect();
        assert_eq!(listed, [("open", 4, 9), ("getattr", 5, 9)], "oldest first");
        assert!(pending[0].age >= Duration::from_millis(5));
        drop(fresh);
        drop(stuck);
        assert!(sessions.pending_ops().is_empty());
    }

    #[test]
    fn direct_play_reads_are_adhoc_and_library_reads_are_not() {
        let sessions = Arc::new(Sessions::default());
        let origin = Origin {
            delivery: Delivery::Play,
            client: "player".into(),
            player: None,
        };
        let library = sessions
            .start(
                ItemId::new(),
                "/content/movies/a/a.mkv".into(),
                8,
                origin.clone(),
            )
            .expect("session open");
        let open = sessions
            .start_adhoc(ItemId::new(), "/adhoc/a.mkv".into(), 8, origin.clone())
            .expect("session open");
        let open_id = open.session.id;
        let finished = sessions
            .start_adhoc(ItemId::new(), "/adhoc/b.mkv".into(), 8, origin)
            .expect("session open");
        let finished_id = finished.session.id;
        drop(finished);

        // Adhoc reads come newest first, finished ones included; the library read stays out.
        let adhoc = sessions.adhoc();
        let ids: Vec<u64> = adhoc.iter().map(|s| s.id).collect();
        assert_eq!(ids, [finished_id, open_id]);
        assert!(adhoc.iter().all(|s| s.is_adhoc()));
        assert_eq!(sessions.list().len(), 3, "the library read is still a read");
        drop(library);
    }

    #[test]
    fn seal_and_check_empty_rejects_future_opens_and_reports_active_reads() {
        let sessions = Arc::new(Sessions::default());
        let origin = |delivery| Origin {
            delivery,
            client: "test".into(),
            player: None,
        };
        let dav = sessions
            .start(ItemId::new(), "/dav".into(), 8, origin(Delivery::WebDav))
            .expect("dav open before seal");
        let fuse = sessions
            .start(ItemId::new(), "/fuse".into(), 8, origin(Delivery::Fuse))
            .expect("fuse open before seal");

        assert!(
            !sessions.seal_and_check_empty(),
            "open sessions keep the check false"
        );
        assert!(
            sessions
                .start(
                    ItemId::new(),
                    "/late-dav".into(),
                    8,
                    origin(Delivery::WebDav)
                )
                .is_none(),
            "WebDAV opens are refused after sealing"
        );
        assert!(
            sessions
                .start(
                    ItemId::new(),
                    "/late-fuse".into(),
                    8,
                    origin(Delivery::Fuse)
                )
                .is_none(),
            "FUSE opens are refused after sealing"
        );

        drop(dav);
        assert!(!sessions.seal_and_check_empty(), "FUSE read is still open");
        drop(fuse);
        assert!(
            sessions.seal_and_check_empty(),
            "all tracked reads closed and registry stays sealed"
        );
        assert_eq!(sessions.take_ended().len(), 2);
        assert!(
            sessions
                .start(ItemId::new(), "/after".into(), 8, origin(Delivery::WebDav))
                .is_none()
        );
    }

    #[tokio::test]
    async fn watch_while_idle_refuses_open_reads_or_sees_the_next_start() {
        let sessions = Arc::new(Sessions::default());
        let origin = |delivery| Origin {
            delivery,
            client: "test".into(),
            player: None,
        };
        let open = sessions
            .start(ItemId::new(), "/open".into(), 8, origin(Delivery::WebDav))
            .expect("session open");
        assert!(
            sessions.watch_while_idle().is_none(),
            "an open read refuses the watch"
        );
        drop(open);

        let mut watch = sessions
            .watch_while_idle()
            .expect("the idle registry watches");
        assert!(!watch.has_changed().unwrap(), "no start has happened yet");

        // A read that opens and closes again before the receiver polls still fires.
        let brief = sessions
            .start(ItemId::new(), "/brief".into(), 8, origin(Delivery::WebDav))
            .expect("session open");
        drop(brief);
        assert!(watch.has_changed().unwrap(), "the start is not lost");
        watch.changed().await.unwrap();

        // A fresh watch sees no past start.
        let fresh = sessions.watch_while_idle().expect("idle again");
        assert!(!fresh.has_changed().unwrap());

        assert!(sessions.seal_and_check_empty());
        assert!(
            sessions.watch_while_idle().is_none(),
            "a sealed registry refuses the watch"
        );
        drop(fresh);
    }

    #[tokio::test]
    async fn repair_waits_from_the_latest_bytes_across_range_closes() {
        let sessions = Arc::new(Sessions::default());
        let item = ItemId::new();
        let start = sessions.lock().playback.started;
        let delay = |at| sessions.repair_delay_at(item, false, at);
        assert_eq!(delay(start), Some(READ_HOLD), "startup grace");
        assert_eq!(sessions.repair_delay_at(item, true, start), None);
        let open = |delivery| {
            let origin = Origin {
                delivery,
                client: String::new(),
                player: None,
            };
            let guard = sessions.start(item, "/f".into(), 2, origin).unwrap();
            Handle::new(Reader::Memory(Cursor::new(vec![1, 2])), Some(guard))
        };
        let mut first = open(Delivery::WebDav);
        assert_eq!(first.read_u8().await.unwrap(), 1);
        let mut second = open(Delivery::Fuse);
        second.seek(SeekFrom::Start(1)).await.unwrap();
        assert_eq!(second.read_u8().await.unwrap(), 2);
        assert_eq!(second.read(&mut [0]).await.unwrap(), 0);
        // An open handle protects the file for the whole hold.
        assert_eq!(delay(Instant::now() + READ_HOLD * 2), Some(READ_HOLD));
        drop(second);
        drop(first);
        // A drained dashboard history changes nothing: the hold comes from the last read.
        for _ in 0..=KEPT_ENDED {
            drop(sessions.start(
                ItemId::new(),
                "/x".into(),
                1,
                Origin {
                    delivery: Delivery::Fuse,
                    client: String::new(),
                    player: None,
                },
            ));
        }
        assert!(sessions.take_ended().iter().all(|s| s.item != item));
        let now = Instant::now();
        let left = delay(now).expect("still held after the close");
        assert!(left <= READ_HOLD && left > READ_HOLD / 2, "{left:?}");
        assert!(sessions.repair_delay_at(item, true, now).is_some());
        assert_eq!(delay(now + READ_HOLD), None);
        assert_eq!(delay(now + READ_HOLD * 2), None);
        assert!(sessions.lock().playback.recent.is_empty());
    }
}
