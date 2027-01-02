//! Segment cache shared by every reader: decoded bodies by message-id in memory and
//! optionally on disk, and one fetch in flight per article that concurrent readers join
//! instead of repeating. Each body keeps where it is posted, so a reader whose layout
//! puts the article elsewhere asks providers instead of taking it.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::hash::RandomState;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures_util::future::{BoxFuture, FutureExt, Shared, WeakShared};
use infinidysk_core::trace::{Event, Probe, Step, Tier};
use infinidysk_core::wait::Wait;
use infinidysk_nntp::{Body, Client, Demand, Error, Expect, Progress, Workload};
use quick_cache::sync::DefaultLifecycle;
use quick_cache::{OptionsBuilder, Weighter};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout_at};

use crate::disk::{Disk, DiskStats, Posted, key};

/// Typical article size, to size the cache's index up front.
const TYPICAL_SEGMENT: u64 = 700 * 1024;

/// Bytes a waiter may get ahead of the limit, as time at the limited rate; the same
/// allowance a provider connection's limit gives.
const BURST: Duration = Duration::from_millis(250);

type Served = Result<Bytes, Arc<Error>>;
type Fetched = Result<Entry, Arc<Error>>;
/// A body, and whether it came from the disk tier.
type Landed = Result<(Entry, bool), Arc<Error>>;
type Flight = Shared<BoxFuture<'static, Landed>>;

/// A decoded body and where it is posted.
#[derive(Clone, Debug)]
struct Entry {
    data: Bytes,
    posted: Posted,
}

impl Entry {
    fn new(body: &Body) -> Self {
        Self {
            data: body.data.clone(),
            posted: Posted {
                offset: body.offset,
                announced: body.announced,
            },
        }
    }

    /// Check placement against the decoded bytes kept in the cache.
    fn fits(&self, expect: Option<Expect>) -> bool {
        expect.is_none_or(|expect| expect.admits(self.posted.offset, self.data.len() as u64))
    }
}

#[derive(Clone)]
struct ByLength;

impl Weighter<Arc<str>, Entry> for ByLength {
    fn weight(&self, _: &Arc<str>, entry: &Entry) -> u64 {
        (entry.data.len() as u64).max(1)
    }
}

type Memory = quick_cache::sync::Cache<
    Arc<str>,
    Entry,
    ByLength,
    RandomState,
    DefaultLifecycle<Arc<str>, Entry>,
>;

pub struct Cache {
    memory: Memory,
    enabled: AtomicBool,
    /// Held for reading across an insert's enabled check and the insert, and for writing
    /// while the memory tier is switched, so no insert lands after a disable's clear.
    toggle: RwLock<()>,
    /// Stops the next `remember` between its enabled check and its insert.
    #[cfg(test)]
    pause: Mutex<Option<Pause>>,
    disk: RwLock<Option<Arc<Disk>>>,
    /// The directory and reason the configured disk tier did not start.
    disk_failure: Mutex<Option<(PathBuf, String)>>,
    /// Sharded by article, so concurrent body calls on different articles do not queue
    /// on one lock at high connection fan-out.
    inflight: [Mutex<HashMap<Arc<str>, WeakFlight>>; INFLIGHT_SHARDS],
    /// Bumped for every new flight, so a landing can tell whether it is still current.
    generation: AtomicU64,
    memory_hits: AtomicU64,
    disk_hits: AtomicU64,
    joined: AtomicU64,
    misses: AtomicU64,
    bypassed: AtomicU64,
    bytes_served: AtomicU64,
    /// Global bandwidth limit over provider fetches through this cache.
    scheduler: Scheduler,
}

/// The app-wide token bucket for provider fetches that go through the shared cache, so
/// `FUSE` and `WebDAV` readers share one limit. Bytes are charged when a fetch lands; while
/// the limit is set, background workloads (queue, health) wait for the debt to be paid
/// off at the limited rate before their next fetch starts, so the limit throttles
/// prefetch and background work before active reads, which never wait here. The
/// connection-level limit still paces the reads themselves.
struct Scheduler {
    /// Bytes per second; 0 for no limit.
    rate: AtomicU64,
    /// When the bytes taken so far are paid off at `rate`.
    paid_at: Mutex<Instant>,
    changed: Notify,
}

impl Scheduler {
    fn new() -> Self {
        Self {
            rate: AtomicU64::new(0),
            paid_at: Mutex::new(Instant::now()),
            changed: Notify::new(),
        }
    }

    /// Applies at once, also to fetches already waiting; a new limit forgives the debt.
    fn set_limit(&self, bytes_per_s: Option<u64>) {
        let rate = bytes_per_s.unwrap_or(0);
        if self.rate.swap(rate, Ordering::Relaxed) != rate {
            *self.paid_at.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
            self.changed.notify_waiters();
        }
    }

    /// Charges `bytes` against the limit.
    fn charge(&self, bytes: u64) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let nanos = u128::from(bytes) * 1_000_000_000 / u128::from(rate);
        let cost = Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX));
        let mut paid_at = self.paid_at.lock().unwrap_or_else(PoisonError::into_inner);
        *paid_at = (*paid_at).max(Instant::now()) + cost;
    }

    /// Waits until the bytes taken so far are paid off under the limit. Callers queue
    /// in order.
    async fn wait_background(&self) {
        loop {
            let changed = self.changed.notified();
            let rate = self.rate.load(Ordering::Relaxed);
            if rate == 0 {
                return;
            }
            let now = Instant::now();
            let ready = self
                .paid_at
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .checked_sub(BURST);
            let Some(ready) = ready.filter(|&ready| ready > now) else {
                return;
            };
            // A new limit forgives the debt; wait again at the new rate.
            if timeout_at(ready, changed).await.is_err() {
                return;
            }
        }
    }
}

/// In-flight shards; a power of two, the article hash spreads over them.
const INFLIGHT_SHARDS: usize = 64;

/// The shard an article's in-flight entry lives in.
fn inflight_shard(key: &str) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    let mask = u64::try_from(INFLIGHT_SHARDS - 1).unwrap_or(0);
    usize::try_from(hasher.finish() & mask).unwrap_or(0)
}

/// A flight's generation, future, leader wait, the leader's demand, starting workload and
/// the expectation it fetches with. The future and the demand are weak, so a fetch every
/// reader abandoned is dropped (and its request cancelled).
type WeakFlight = (
    u64,
    WeakShared<BoxFuture<'static, Landed>>,
    Option<Arc<Wait>>,
    Option<Weak<Demand>>,
    Workload,
    Option<Expect>,
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheConfig {
    pub memory_enabled: bool,
    pub memory_bytes: u64,
    pub disk: Option<DiskConfig>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskConfig {
    pub dir: PathBuf,
    /// Lowered to keep 1 GB of the volume free.
    pub max_bytes: u64,
    /// Files unused this long are deleted.
    pub max_age: Duration,
    /// Mode cached files are chmodded to; `None` leaves what the process umask gives them.
    pub file_mode: Option<u32>,
    /// Budget of the edge class inside `max_bytes` (#1379); `0` turns it off.
    pub edge_bytes: u64,
}

/// Counters since start, and what the tiers hold now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub memory_enabled: bool,
    pub memory_bytes: u64,
    pub memory_capacity: u64,
    pub memory_items: u64,
    pub memory_hits: u64,
    /// The disk tier while it runs (configured and its directory writable).
    pub disk: Option<DiskStats>,
    /// The directory and reason the configured disk tier did not start.
    pub disk_failure: Option<(PathBuf, String)>,
    pub disk_hits: u64,
    /// Segments taken from a fetch another reader already had in flight.
    pub joined: u64,
    /// Segments fetched from providers.
    pub misses: u64,
    /// Bodies held for an article but posted elsewhere than a reader's layout expects,
    /// so that reader asked providers.
    pub bypassed: u64,
    /// Bytes served without a provider request of their own.
    pub bytes_served: u64,
}

impl Cache {
    pub fn new(memory_enabled: bool, memory_bytes: u64) -> Self {
        let items = usize::try_from(memory_bytes / TYPICAL_SEGMENT)
            .unwrap_or(usize::MAX)
            .saturating_add(16);
        let mut options = OptionsBuilder::new();
        // quick_cache reduces the shard count below 32 estimated items per
        // shard. Keep the old hot target then. The hot budget per
        // shard also caps article size, and resizing keeps the shard count.
        if items.div_ceil(4) < 32 {
            options.shards(4);
        } else {
            // A scan can fill the hot list with one-off reads. Leave half
            // for recent imports and halve the shards to preserve admission.
            options.shards(2).hot_allocation(0.5);
        }
        let options = options
            .estimated_items_capacity(items)
            .weight_capacity(memory_bytes)
            .build()
            .expect("both required options are set");
        Self {
            memory: Memory::with_options(
                options,
                ByLength,
                RandomState::new(),
                DefaultLifecycle::default(),
            ),
            enabled: AtomicBool::new(memory_enabled),
            toggle: RwLock::new(()),
            #[cfg(test)]
            pause: Mutex::default(),
            disk: RwLock::default(),
            disk_failure: Mutex::default(),
            inflight: std::array::from_fn(|_| Mutex::default()),
            generation: AtomicU64::new(0),
            memory_hits: AtomicU64::new(0),
            disk_hits: AtomicU64::new(0),
            joined: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            bypassed: AtomicU64::new(0),
            bytes_served: AtomicU64::new(0),
            scheduler: Scheduler::new(),
        }
    }

    /// Sets the global bandwidth limit over provider fetches through this cache, in
    /// bytes per second; `None` for no limit. Applies at once to waiting fetches.
    pub fn set_bandwidth_limit(&self, bytes_per_s: Option<u64>) {
        self.scheduler.set_limit(bytes_per_s);
    }

    /// Replaces the set of articles the disk tier exempts from eviction, persisted in the
    /// cache directory. `message_ids` are every pinned file's articles.
    pub fn set_pinned_articles<'a>(&self, message_ids: impl IntoIterator<Item = &'a str>) {
        if let Some(disk) = self.disk() {
            disk.set_pinned(message_ids.into_iter().map(key).collect());
        }
    }

    /// Puts these articles of file `owner` in the disk tier's edge class (#1379), which
    /// eviction keeps longer than other articles, up to the configured budget. Articles a
    /// read stores later belong to the class as well.
    pub fn add_edge<'a>(&self, owner: u128, message_ids: impl IntoIterator<Item = &'a str>) {
        if let Some(disk) = self.disk() {
            disk.add_edge(owner, message_ids.into_iter().map(key));
        }
    }

    /// Reads the stored edge class, once; returns when it is there.
    pub async fn load_edge(&self) {
        if let Some(disk) = self.disk() {
            disk.load_edge().await;
        }
    }

    /// Takes the articles of these files out of the edge class.
    pub fn remove_edge_owners(&self, owners: &HashSet<u128>) {
        if let Some(disk) = self.disk() {
            disk.remove_edge_owners(owners);
        }
    }

    /// The files that have articles in the edge class.
    pub fn edge_owners(&self) -> HashSet<u128> {
        self.disk()
            .map_or_else(HashSet::new, |disk| disk.edge_owners())
    }

    /// Marks that playback reads now; background fills hold back for a while.
    pub fn note_playback(&self) {
        if let Some(disk) = self.disk() {
            disk.note_playback();
        }
    }

    /// Whether no playback read asked for an article during the last `quiet`.
    pub fn stream_quiet_for(&self, quiet: Duration) -> bool {
        self.disk().is_none_or(|disk| disk.quiet_for(quiet))
    }

    /// Fetches one article from providers for a pin job and keeps it in the disk tier,
    /// replacing a misplaced copy through the checked [`keep`](Self::keep) path. A fitting
    /// copy already on disk needs no provider request. Runs as a background workload, so
    /// the global bandwidth limit throttles it before active reads.
    pub async fn prefetch(
        self: &Arc<Self>,
        client: &Arc<Client>,
        message_id: &str,
        expect: Option<Expect>,
    ) -> Served {
        if let Some(disk) = self.disk()
            && let Some((data, posted)) = disk.get(message_id, None).await
        {
            let entry = Entry { data, posted };
            if entry.fits(expect) {
                return Ok(entry.data);
            }
        }
        let entry = self
            .provided(message_id, Workload::Queue, expect, true, async {
                client
                    .provider_body_with(message_id, Workload::Queue, None, None, expect)
                    .await
            })
            .await?;
        Ok(entry.data)
    }

    /// Applies new settings to the running cache; disabling a tier drops what it holds
    /// in memory. A new disk directory starts empty; one that cannot be written leaves
    /// the disk tier off with a warning.
    pub async fn configure(&self, config: &CacheConfig) {
        self.set_memory(config.memory_enabled, config.memory_bytes);
        let current = self.disk();
        let mut failure = None;
        let next = match (&config.disk, current) {
            (None, _) => None,
            (Some(want), Some(disk)) if disk.dir() == want.dir => {
                disk.set_limits(want.max_bytes, want.max_age.as_secs());
                disk.set_file_mode(want.file_mode);
                disk.set_edge_limit(want.edge_bytes);
                Some(disk)
            }
            (Some(want), current) => {
                match Disk::open(
                    want.dir.clone(),
                    want.max_bytes,
                    want.max_age.as_secs(),
                    want.file_mode,
                    want.edge_bytes,
                )
                .await
                {
                    Ok(disk) => {
                        // A symlinked or relative path reopens the same instance.
                        if current.is_some_and(|current| !Arc::ptr_eq(&current, &disk)) {
                            tracing::warn!(
                                dir = %want.dir.display(),
                                reason = "cache directory changed",
                                "starting an empty disk cache"
                            );
                        }
                        Some(disk)
                    }
                    Err(error) => {
                        tracing::warn!(
                            dir = %want.dir.display(),
                            reason = %error,
                            "disk cache disabled: directory is not writable"
                        );
                        failure = Some((want.dir.clone(), error.to_string()));
                        None
                    }
                }
            }
        };
        *self.disk.write().unwrap_or_else(PoisonError::into_inner) = next;
        *self
            .disk_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = failure;
    }

    fn set_memory(&self, enabled: bool, bytes: u64) {
        let _toggle = self.toggle.write().unwrap_or_else(PoisonError::into_inner);
        self.enabled.store(enabled, Ordering::Relaxed);
        self.memory.set_capacity(bytes);
        if !enabled {
            self.memory.clear();
        }
    }

    fn disk(&self) -> Option<Arc<Disk>> {
        self.disk
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// After the benchmark's readers stop, check for detached timestamp updates.
    #[cfg(feature = "bench")]
    pub fn disk_touches_pending(&self) -> bool {
        self.disk()
            .is_some_and(|disk| Arc::strong_count(&disk.touches) > 1)
    }

    /// Keeps a decoded body for later readers, unless one is held: a body no layout
    /// checked never replaces one.
    pub fn insert(&self, message_id: &str, body: &Body) {
        let entry = Entry::new(body);
        if let Some(disk) = self.disk() {
            disk.offer(message_id, entry.posted, entry.data.clone());
        }
        self.remember(message_id, entry, false);
    }

    /// Keeps `entry` in memory; `replace` drops a body held for the article.
    fn remember(&self, message_id: &str, entry: Entry, replace: bool) {
        let _toggle = self.toggle.read().unwrap_or_else(PoisonError::into_inner);
        if self.enabled.load(Ordering::Relaxed) {
            #[cfg(test)]
            self.paused();
            if replace {
                self.memory.insert(message_id.into(), entry);
            } else {
                // Insert-if-absent in one step: a checked insert that lands first wins.
                let key: Arc<str> = message_id.into();
                let _ = self
                    .memory
                    .get_or_insert_with(&key, || Ok::<_, Infallible>(entry));
            }
        }
    }

    /// Keeps a body a provider served. One that fit the caller's layout replaces what
    /// is held, on disk too when the caller found that copy there and passed it over.
    fn keep(&self, message_id: &str, entry: &Entry, checked: bool, replace_disk: bool) {
        if let Some(disk) = self.disk() {
            if checked && replace_disk {
                disk.replace(message_id, entry.posted, entry.data.clone());
            } else {
                disk.offer(message_id, entry.posted, entry.data.clone());
            }
        }
        self.remember(message_id, entry.clone(), checked);
    }

    /// Counts and traces a held body a reader passed over.
    fn bypass(&self, message_id: &str, entry: &Entry, expect: Option<Expect>, tier: Tier) {
        self.bypassed.fetch_add(1, Ordering::Relaxed);
        tracing::debug!(
            message_id,
            ?tier,
            offset = entry.posted.offset,
            announced = entry.posted.announced,
            len = entry.data.len(),
            ?expect,
            "passing over a cached copy posted elsewhere"
        );
    }

    #[cfg(test)]
    fn paused(&self) {
        let pause = self
            .pause
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(Pause { entered, release }) = pause {
            entered.send(()).ok();
            release.recv().ok();
        }
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            memory_enabled: self.enabled.load(Ordering::Relaxed),
            memory_bytes: self.memory.weight(),
            memory_capacity: self.memory.capacity(),
            memory_items: self.memory.len() as u64,
            memory_hits: self.memory_hits.load(Ordering::Relaxed),
            disk: self.disk().map(|disk| disk.stats()),
            disk_failure: self
                .disk_failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            disk_hits: self.disk_hits.load(Ordering::Relaxed),
            joined: self.joined.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            bypassed: self.bypassed.load(Ordering::Relaxed),
            bytes_served: self.bytes_served.load(Ordering::Relaxed),
        }
    }

    /// Side-effect-free check for whether a fitting copy sits in the memory tier right now:
    /// no hit is counted, no recency moves, and the disk tier is never consulted, so a
    /// reader can defer speculative prefetch on a warm memory prefix without touching
    /// the cache's own accounting.
    pub(crate) fn has_memory_hit(&self, message_id: &str, expect: Option<Expect>) -> bool {
        self.enabled.load(Ordering::Relaxed)
            && self
                .memory
                .peek(message_id)
                .is_some_and(|entry| entry.fits(expect))
    }

    /// The article's body from memory, another reader's fetch in flight, or providers.
    /// Only a fetch this call starts sends to `progress`.
    pub(crate) async fn body(
        self: &Arc<Self>,
        client: &Arc<Client>,
        message_id: &str,
        workload: Workload,
        expect: Option<Expect>,
        probe: Option<&Probe>,
        progress: Option<Progress>,
    ) -> Served {
        if workload == Workload::Stream {
            self.note_playback();
        }
        let cached = self
            .enabled
            .load(Ordering::Relaxed)
            .then(|| self.memory.get(message_id))
            .flatten();
        if let Some(entry) = cached {
            if entry.fits(expect) {
                self.served(&self.memory_hits, &entry.data, Tier::Memory, probe);
                return Ok(entry.data);
            }
            self.bypass(message_id, &entry, expect, Tier::Memory);
        }
        let (flight, joined) = self.flight(
            client,
            message_id,
            workload,
            expect,
            probe,
            progress.clone(),
        );
        let landed = flight.await;
        let Some(Joined { expect: theirs }) = joined else {
            let (entry, from_disk) = landed?;
            if from_disk {
                self.served(&self.disk_hits, &entry.data, Tier::Disk, probe);
            }
            return Ok(entry.data);
        };
        // Another reader's fetch checked its own layout, not this one.
        match landed {
            Ok((entry, _)) if entry.fits(expect) => {
                self.served(&self.joined, &entry.data, Tier::Shared, probe);
                Ok(entry.data)
            }
            Ok((entry, _)) => {
                self.bypass(message_id, &entry, expect, Tier::Shared);
                let fetched = self
                    .direct(
                        client,
                        message_id,
                        workload,
                        expect,
                        probe,
                        progress.as_ref(),
                    )
                    .await;
                fetched.map(|entry| entry.data)
            }
            // A fetch with another expectation may have rejected a copy that fits this
            // one, as misplaced or behind a provider that failed after it. Only a miss
            // everywhere holds for every expectation.
            Err(error) if theirs != expect && !matches!(*error, Error::NotFound) => {
                let fetched = self
                    .direct(
                        client,
                        message_id,
                        workload,
                        expect,
                        probe,
                        progress.as_ref(),
                    )
                    .await;
                fetched.map(|entry| entry.data)
            }
            Err(error) => Err(error),
        }
    }

    /// Fetches from providers outside any shared flight, keeping the result.
    async fn direct(
        &self,
        client: &Client,
        message_id: &str,
        workload: Workload,
        expect: Option<Expect>,
        probe: Option<&Probe>,
        progress: Option<&Progress>,
    ) -> Fetched {
        self.provided(message_id, workload, expect, false, async {
            client
                .provider_body_with(message_id, workload, probe, progress, expect)
                .await
        })
        .await
    }

    /// Races a slow fetch from providers outside any shared flight, keeping the result.
    /// A playback hedge is active reading: it never waits on the global limit. `avoid` is
    /// the provider the stalled fetch is on, asked last by the race.
    pub(crate) async fn hedge(
        &self,
        client: &Client,
        message_id: &str,
        expect: Option<Expect>,
        probe: Option<&Probe>,
        avoid: Option<u16>,
    ) -> Served {
        let fetched = self
            .provided(message_id, Workload::Stream, expect, false, async {
                client
                    .provider_hedge(message_id, probe, expect, avoid)
                    .await
            })
            .await;
        fetched.map(|entry| entry.data)
    }

    /// The body `request` gets from providers, kept for later readers. Background
    /// workloads wait out the global bandwidth limit first, so it throttles them
    /// before active reads.
    async fn provided(
        &self,
        message_id: &str,
        workload: Workload,
        expect: Option<Expect>,
        replace_disk: bool,
        request: impl Future<Output = Result<Body, Error>>,
    ) -> Fetched {
        self.misses.fetch_add(1, Ordering::Relaxed);
        if workload != Workload::Stream {
            self.scheduler.wait_background().await;
        }
        let body = request.await.map_err(Arc::new)?;
        self.scheduler.charge(body.data.len() as u64);
        let entry = Entry::new(&body);
        self.keep(message_id, &entry, expect.is_some(), replace_disk);
        Ok(entry)
    }

    fn served(&self, counter: &AtomicU64, data: &Bytes, tier: Tier, probe: Option<&Probe>) {
        counter.fetch_add(1, Ordering::Relaxed);
        self.bytes_served
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        if let Some(probe) = probe {
            probe.record(Event::Cached {
                segment: probe.segment,
                tier,
            });
        }
    }

    /// The fetch in flight for `message_id`, and the expectation it was started with when
    /// it was already running.
    fn flight(
        self: &Arc<Self>,
        client: &Arc<Client>,
        message_id: &str,
        workload: Workload,
        expect: Option<Expect>,
        probe: Option<&Probe>,
        progress: Option<Progress>,
    ) -> (Flight, Option<Joined>) {
        let mut flights = self.inflight[inflight_shard(message_id)]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((generation, flight, leader, demand, theirs)) = flights
            .get(message_id)
            .filter(|(_, _, _, _, started, _)| {
                workload != Workload::Stream || *started == Workload::Stream
            })
            .and_then(|(generation, weak, leader, demand, _, theirs)| {
                Some((
                    *generation,
                    weak.upgrade()?,
                    leader.clone(),
                    demand.clone(),
                    *theirs,
                ))
            })
        {
            drop(flights);
            if let Some(probe) = probe {
                probe.step(Step::Joined { flight: generation });
                if let (Some(wait), Some(leader)) = (&probe.wait, leader) {
                    wait.follow(leader);
                }
            }
            // A reader that joins another reader's fetch blocks on that fetch's permit, so
            // its demand promotes the leader too (#487).
            if let (Some(progress), Some(leader)) =
                (&progress, demand.and_then(|demand| demand.upgrade()))
            {
                progress.demand.follow(&leader);
            }
            return (flight, Some(Joined { expect: theirs }));
        }
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let leader = probe.and_then(|p| p.wait.clone());
        if let Some(wait) = &leader {
            wait.lead(generation);
        }
        let demand = progress
            .as_ref()
            .map(|progress| Arc::downgrade(&progress.demand));
        let landing = Landing {
            cache: Arc::downgrade(self),
            key: message_id.into(),
            generation,
        };
        let (cache, client, probe) = (Arc::clone(self), Arc::clone(client), probe.cloned());
        let flight = async move {
            let mut passed_over = false;
            if let Some(disk) = cache.disk()
                && let Some((data, posted)) = disk.get(&landing.key, probe.as_ref()).await
            {
                let entry = Entry { data, posted };
                if entry.fits(expect) {
                    // Only a checked hit replaces what a concurrent fetch kept meanwhile.
                    cache.remember(&landing.key, entry.clone(), expect.is_some());
                    return Ok((entry, true));
                }
                cache.bypass(&landing.key, &entry, expect, Tier::Disk);
                passed_over = true;
            }
            let body = cache
                .provided(&landing.key, workload, expect, passed_over, async {
                    client
                        .provider_body_with(
                            &landing.key,
                            workload,
                            probe.as_ref(),
                            progress.as_ref(),
                            expect,
                        )
                        .await
                })
                .await;
            drop(landing);
            Ok((body?, false))
        }
        .boxed()
        .shared();
        if let Some(weak) = flight.downgrade() {
            flights.insert(
                message_id.into(),
                (generation, weak, leader, demand, workload, expect),
            );
        }
        drop(flights);
        (flight, None)
    }
}

/// A fetch another reader had already started, and the expectation it fetches with.
struct Joined {
    expect: Option<Expect>,
}

/// Removes its flight from the in-flight map when the fetch ends or every reader
/// waiting on it has gone.
struct Landing {
    cache: std::sync::Weak<Cache>,
    key: Arc<str>,
    generation: u64,
}

impl Drop for Landing {
    fn drop(&mut self) {
        let Some(cache) = self.cache.upgrade() else {
            return;
        };
        let mut flights = cache.inflight[inflight_shard(&self.key)]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if flights
            .get(&self.key)
            .is_some_and(|(generation, ..)| *generation == self.generation)
        {
            flights.remove(&self.key);
        }
    }
}

#[cfg(test)]
struct Pause {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
mod tests {
    use std::sync::{TryLockError, mpsc};
    use std::time::Instant;

    use infinidysk_nntp::{Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_testkit::{Corpus, LoopbackServer};

    use super::*;

    fn entry(data: Bytes) -> Entry {
        Entry {
            posted: Posted {
                offset: 0,
                announced: data.len() as u64,
            },
            data,
        }
    }

    #[test]
    fn small_caches_still_admit_large_articles_after_resize() {
        // The shard count is fixed at creation, even when the budget shrinks.
        for (initial_mb, article_mb) in [(64, 6), (16, 12)] {
            let cache = Cache::new(true, initial_mb * 1_000_000);
            if initial_mb > 16 {
                cache.set_memory(true, 16_000_000);
            }
            let body = entry(vec![0; article_mb * 1_000_000].into());
            cache.remember("large", body, false);
            assert!(
                cache.has_memory_hit("large", None),
                "initial {initial_mb} MB"
            );
        }
    }

    #[test]
    fn a_scan_leaves_room_for_the_next_import() {
        let cache = Cache::new(true, 128_000_000);
        let body = entry(vec![0; 1_000_000].into());
        for i in 0..512 {
            cache.remember(&format!("scan-{i}"), body.clone(), true);
        }
        // Even if they all land in the same shard, the recent articles must fit.
        for i in 0..32 {
            cache.remember(&format!("import-{i}"), body.clone(), false);
        }
        for i in 0..32 {
            assert!(cache.has_memory_hit(&format!("import-{i}"), None));
        }
    }

    /// A reader that joins another reader's fetch blocks on that fetch's permit, so its
    /// demand promotes the leader's: the joined request is then served in the blocking
    /// lane (#487).
    #[test]
    fn a_joining_reader_promotes_the_fetch_it_joined() {
        let progress = |demand: Arc<Demand>| {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            Progress {
                tx,
                wanted: Arc::new(AtomicBool::new(false)),
                demand,
                watch: None,
            }
        };
        let client = Arc::new(Client::new([]));
        let cache = Arc::new(Cache::new(true, 1 << 20));
        let leader = Demand::read_ahead();
        let (flight, joined) = cache.flight(
            &client,
            "joined@test",
            Workload::Stream,
            None,
            None,
            Some(progress(Arc::clone(&leader))),
        );
        assert!(joined.is_none(), "the first reader starts the fetch");
        let joiner = Demand::read_ahead();
        let (follower, joined) = cache.flight(
            &client,
            "joined@test",
            Workload::Stream,
            None,
            None,
            Some(progress(Arc::clone(&joiner))),
        );
        assert!(joined.is_some(), "the second reader joins it");
        assert!(!leader.is_blocking(), "read-ahead nobody waits on");
        joiner.block();
        assert!(
            leader.is_blocking(),
            "the joiner's blocked read promotes the leader's fetch"
        );
        drop((flight, follower));
    }

    #[test]
    fn replacing_background_flights_preserves_sharing_and_cleanup() {
        for background in [Workload::Health, Workload::Queue] {
            let client = Arc::new(Client::new([]));
            let cache = Arc::new(Cache::new(true, 1 << 20));
            let flight =
                |workload| cache.flight(&client, "priority@test", workload, None, None, None);
            let (original, joined) = flight(background);
            assert!(joined.is_none());
            let (follower, joined) = flight(background);
            assert!(joined.is_some(), "background readers still share");
            let (playback, joined) = flight(Workload::Stream);
            assert!(joined.is_none(), "playback replaces the background flight");
            drop((original, follower));
            assert!(
                flight(Workload::Stream).1.is_some(),
                "old cleanup preserves playback"
            );
            assert!(
                flight(background).1.is_some(),
                "background can join playback"
            );
            drop(playback);
            assert!(
                cache
                    .inflight
                    .iter()
                    .all(|shard| shard.lock().unwrap().is_empty())
            );
        }
    }

    #[test]
    fn disable_clears_an_insertion_paused_after_its_enabled_check() {
        let cache = Arc::new(Cache::new(true, 1 << 20));
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        *cache.pause.lock().unwrap() = Some(Pause {
            entered: entered_tx,
            release: release_rx,
        });
        let inserting = std::thread::spawn({
            let cache = Arc::clone(&cache);
            move || cache.remember("<old@test>", entry("old".into()), false)
        });
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            matches!(cache.toggle.try_write(), Err(TryLockError::WouldBlock)),
            "disable must wait for the paused insertion"
        );
        release.send(()).unwrap();
        inserting.join().unwrap();
        cache.set_memory(false, 1 << 20);

        assert_eq!(cache.memory.weight(), 0);
        assert_eq!(cache.memory.len(), 0);

        cache.set_memory(true, 1 << 20);
        assert!(cache.memory.get("<old@test>").is_none());
        cache.remember("<new@test>", entry("new".into()), false);
        assert!(cache.memory.get("<new@test>").is_some());
    }

    /// A loopback-backed client and cache; `rate` is the cache's global limit in bytes/s.
    async fn loopback(rate: Option<u64>) -> (Arc<Client>, Arc<Cache>, Arc<Corpus>, LoopbackServer) {
        const ARTICLE_SIZE: usize = 16 * 1024;
        let corpus = Arc::new(Corpus::generate(1025, 4, ARTICLE_SIZE));
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool: Pool::new(
                endpoint,
                PoolConfig {
                    max_connections: 2,
                    pipeline_depth: 2,
                    idle_timeout: Duration::from_secs(5),
                    min_connections: 0,
                },
                Downloads::new(8),
            )
            .unwrap(),
            key: "p0".to_owned(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let cache = Arc::new(Cache::new(true, 1 << 20));
        cache.set_bandwidth_limit(rate);
        (client, cache, corpus, server)
    }

    #[tokio::test]
    async fn the_global_limit_throttles_background_before_active_reads() {
        // One 16,384-byte article at 16,000 bytes/s costs about 1 s of debt.
        let (client, cache, corpus, _server) = loopback(Some(16_000)).await;
        let first = &corpus.articles[0].message_id;
        let second = &corpus.articles[1].message_id;

        // An active read pays into the bucket but never waits on it.
        let started = Instant::now();
        cache
            .body(&client, first, Workload::Stream, None, None, None)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_millis(400));

        // The same read as playback again stays fast while the debt is outstanding.
        let started = Instant::now();
        cache
            .body(&client, second, Workload::Stream, None, None, None)
            .await
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "active reads are not throttled by the scheduler: {:?}",
            started.elapsed()
        );

        // A background read of a segment not yet cached waits out the debt
        // (two articles at 16,000 bytes/s, minus the 250 ms burst).
        let started = Instant::now();
        cache
            .body(
                &client,
                &corpus.articles[2].message_id,
                Workload::Health,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(400),
            "background waits behind the limit: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn lifting_the_global_limit_lets_waiting_background_fetches_through() {
        let (client, cache, corpus, _server) = loopback(Some(1)).await;
        let id = &corpus.articles[0].message_id;
        let background_id = corpus.articles[1].message_id.clone();
        cache
            .body(&client, id, Workload::Stream, None, None, None)
            .await
            .unwrap();
        let waiting = tokio::spawn({
            let (client, cache, id) = (Arc::clone(&client), Arc::clone(&cache), background_id);
            async move {
                cache
                    .body(&client, &id, Workload::Queue, None, None, None)
                    .await
            }
        });
        // The background fetch counts as a miss before it waits on the limit.
        tokio::time::timeout(Duration::from_secs(5), async {
            while cache.stats().misses < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the background fetch starts");
        assert!(
            !waiting.is_finished(),
            "background waits at the 1 byte/s limit"
        );
        cache.set_bandwidth_limit(None);
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the limit lift wakes the waiting background fetch")
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn prefetch_lands_the_article_on_disk_and_skips_a_fitting_copy() {
        let (client, cache, corpus, _server) = loopback(None).await;
        let dir =
            std::env::temp_dir().join(format!("infinidysk-cache-prefetch-{}", std::process::id()));
        cache
            .configure(&CacheConfig {
                memory_enabled: true,
                memory_bytes: 1 << 20,
                disk: Some(DiskConfig {
                    dir: dir.clone(),
                    max_bytes: 1 << 30,
                    max_age: Duration::from_secs(3600),
                    file_mode: None,
                    edge_bytes: 0,
                }),
            })
            .await;
        let id = &corpus.articles[0].message_id;
        cache.prefetch(&client, id, None).await.unwrap();
        let disk = cache.disk().unwrap();
        for _ in 0..500 {
            if disk.get(id, None).await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            disk.get(id, None).await.is_some(),
            "prefetch wrote the disk"
        );

        // A fitting copy already on disk needs no provider request.
        let misses = cache.stats().misses;
        cache.prefetch(&client, id, None).await.unwrap();
        assert_eq!(cache.stats().misses, misses, "the disk copy was reused");

        cache.set_pinned_articles([id.as_str()]);
        assert_eq!(cache.stats().disk.unwrap().pinned_items, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn switching_the_disk_cache_keeps_live_writes() {
        let base =
            std::env::temp_dir().join(format!("infinidysk-cache-switch-{}", std::process::id()));
        let config = |dir: Option<&str>| CacheConfig {
            memory_enabled: true,
            memory_bytes: 1 << 20,
            disk: dir.map(|dir| DiskConfig {
                dir: base.join(dir),
                max_bytes: 1 << 30,
                max_age: Duration::from_secs(3600),
                file_mode: None,
                edge_bytes: 0,
            }),
        };
        let cache = Cache::new(true, 1 << 20);
        cache.configure(&config(Some("a"))).await;
        // A write the first instance is still finishing through every switch below.
        let writer = cache.disk().unwrap();
        let writing = writer.tmp_path(1);
        std::fs::create_dir_all(writing.parent().unwrap()).unwrap();
        std::fs::write(&writing, b"").unwrap();

        for step in [None, Some("a"), Some("b"), Some("a")] {
            cache.configure(&config(step)).await;
            for _ in 0..500 {
                if cache.stats().disk.is_none_or(|disk| !disk.indexing) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                writing.exists(),
                "switching to {step:?} removed a live write"
            );
        }
        std::fs::remove_dir_all(base).unwrap();
    }
}
