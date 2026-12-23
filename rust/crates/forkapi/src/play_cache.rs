//! In-memory state the play routes keep between requests:
//!
//! - [`Coalescer`]: one leader per play content group, followers wait for its result (#659).
//! - [`NzbStore`]: the NZBs a click fetched and verified, so followers, sidecar subtitles and
//!   seeks need no second indexer fetch (#657).
//! - [`Inspections`]: the stream an archive inspection found, so a seek or a swap does not
//!   inspect the release again (#662).
//! - [`Pins`]: the stream a play token resolved to, so a seek or reconnect on the same token
//!   serves the same release without resolving the click again (#656).

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use infinidysk_core::{FileMeta, blob};
use infinidysk_stream::HealedGeometry;

use crate::VerdictDto;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// --- Coalescer ---

struct Slot<T> {
    /// `None` = not published yet; `Some(None)` = published with no winner.
    #[expect(
        clippy::option_option,
        reason = "distinguishes pending from published-without-winner"
    )]
    result: Mutex<Option<Option<T>>>,
    done: Notify,
}

/// Leader/follower map keyed by play content group. The first caller of a key leads; the
/// others wait for what the leader publishes.
pub(crate) struct Coalescer<T> {
    slots: Mutex<HashMap<String, Arc<Slot<T>>>>,
}

impl<T> Default for Coalescer<T> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }
}

/// A caller's place in a [`Coalescer`]: the leader of its key, or a follower of it.
pub(crate) struct Lease<T> {
    key: String,
    slot: Arc<Slot<T>>,
    owner: Arc<Coalescer<T>>,
    pub(crate) is_leader: bool,
}

impl<T: Clone> Coalescer<T> {
    /// Joins `key`: leads when nobody does, follows otherwise. Looking the key up and
    /// claiming it is one step under one lock, so two simultaneous callers never both lead.
    pub(crate) fn acquire(self: &Arc<Self>, key: &str) -> Lease<T> {
        let mut slots = locked(&self.slots);
        let (slot, is_leader) = match slots.entry(key.to_owned()) {
            Entry::Occupied(taken) => (Arc::clone(taken.get()), false),
            Entry::Vacant(free) => {
                let slot = Arc::new(Slot {
                    result: Mutex::new(None),
                    done: Notify::new(),
                });
                free.insert(Arc::clone(&slot));
                (slot, true)
            }
        };
        drop(slots);
        Lease {
            key: key.to_owned(),
            slot,
            owner: Arc::clone(self),
            is_leader,
        }
    }
}

impl<T: Clone> Lease<T> {
    /// Waits for the leader's result; `None` when it published no winner or `ct` ended
    /// first. A result published before this call is read at once.
    pub(crate) async fn wait(&self, ct: &CancellationToken) -> Option<T> {
        // Register for the wake-up first and read the result second: `notify_waiters`
        // only wakes futures that already exist, so a publication between the two steps
        // would otherwise be lost and the wait would run until `ct` ended.
        let notified = self.slot.done.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(result) = locked(&self.slot.result).clone() {
            return result;
        }
        tokio::select! {
            () = ct.cancelled() => None,
            () = notified => locked(&self.slot.result).clone().flatten(),
        }
    }

    /// Publishes the leader's result and releases the key. The key leaves the map before
    /// the waiters wake, so a caller that arrives later leads a fresh resolution instead
    /// of joining one that is over.
    pub(crate) fn publish(self, value: Option<T>) {
        self.release(value);
    }
}

impl<T> Lease<T> {
    /// Settles the slot with `value` unless it is settled already, removes the key if it
    /// still names this slot, and wakes the waiters. Safe to run twice: `publish` and the
    /// drop of the lease both end here.
    fn release(&self, value: Option<T>) {
        {
            let mut result = locked(&self.slot.result);
            if result.is_none() {
                *result = Some(value);
            }
        }
        {
            let mut slots = locked(&self.owner.slots);
            if slots
                .get(&self.key)
                .is_some_and(|slot| Arc::ptr_eq(slot, &self.slot))
            {
                slots.remove(&self.key);
            }
        }
        self.slot.done.notify_waiters();
    }
}

// --- Archive inspections in flight ---

/// A video direct play can stream out of an inspected release: the stream and its name.
pub(crate) type Member = (Arc<FileMeta>, String);

/// Every video of an inspected release. Which one a click streams depends on the episode
/// it asks for, so all of them are kept.
pub(crate) type Members = Arc<Vec<Member>>;

/// What a finished archive inspection found, or `None` when the release has nothing direct
/// play can stream.
pub(crate) type Found = Option<Members>;

type Watch = tokio::sync::watch::Receiver<Option<Found>>;

/// The archive inspections running right now, by inspection key. An inspection reads
/// gigabytes, and a player that times out starts the click again, so it runs as a task of
/// its own: the request that started it may end (the client hung up, its budget ran out)
/// and the work still lands in [`Inspections`], and a repeat click joins the running one
/// instead of starting it over (#911).
#[derive(Default)]
pub(crate) struct Flights {
    running: Mutex<HashMap<String, Watch>>,
}

/// The place a click has in an inspection: the one that must run it, or a joiner of the
/// run under way.
pub(crate) enum Join {
    Run(Flight),
    Wait(Watch),
}

/// The right to run one inspection. Ending it, by [`Flight::finish`] or by drop (a task
/// that panicked or was cancelled), frees the key and wakes every joiner, so a key can
/// never stay held by a run that is gone.
pub(crate) struct Flight {
    key: String,
    owner: Arc<Flights>,
    tx: Option<tokio::sync::watch::Sender<Option<Found>>>,
    rx: Watch,
}

impl Flights {
    pub(crate) fn join(self: &Arc<Self>, key: &str) -> Join {
        let mut running = locked(&self.running);
        if let Some(rx) = running.get(key) {
            return Join::Wait(rx.clone());
        }
        let (tx, rx) = tokio::sync::watch::channel(None);
        running.insert(key.to_owned(), rx.clone());
        drop(running);
        Join::Run(Flight {
            key: key.to_owned(),
            owner: Arc::clone(self),
            tx: Some(tx),
            rx,
        })
    }
}

impl Flight {
    /// A receiver for the result, for the click that started the run.
    pub(crate) fn watch(&self) -> Watch {
        self.rx.clone()
    }

    /// Ends the run with what it found.
    pub(crate) fn finish(mut self, found: Found) {
        self.end(found);
    }

    fn end(&mut self, found: Found) {
        // The result goes out before the key is freed: a click that joins in between gets
        // the finished run, never a second run of the same reads.
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(found));
        }
        locked(&self.owner.running).remove(&self.key);
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        if self.tx.is_some() {
            self.end(None);
        }
    }
}

/// A leader that goes away without publishing (its request was cancelled when the client
/// hung up, or it returned early) must not leave its key held: every later click of the
/// content group would follow a leader that never answers and wait out the whole play
/// budget before it resolves anything (#911). Dropping the leader's lease publishes "no
/// winner", so the followers wake and resolve for themselves.
impl<T> Drop for Lease<T> {
    fn drop(&mut self) {
        if self.is_leader {
            self.release(None);
        }
    }
}

/// Waits for the result of a running inspection; `None` when it found nothing or its run
/// is gone.
pub(crate) async fn await_found(mut rx: Watch) -> Found {
    rx.wait_for(Option::is_some)
        .await
        .ok()
        .and_then(|done| done.clone().flatten())
}

// --- NZB store ---

/// The most NZBs the store keeps, and their bytes. A remux NZB is 10–20 MB of XML.
const NZB_STORE_ENTRIES: usize = 32;
const NZB_STORE_BYTES: u64 = 192_000_000;

/// An NZB a click fetched, with what the verifier said about it.
#[derive(Clone)]
pub(crate) struct StoredNzb {
    pub bytes: Arc<Vec<u8>>,
    pub verdict: VerdictDto,
    pub responder_host: Option<String>,
    /// When the verdict was reached. A verdict is reused only while it is young; the
    /// bytes outlive it.
    pub verified_at: Instant,
}

struct Held {
    stored: StoredNzb,
    ttl: Duration,
    expires_at: Instant,
    last_used: Instant,
}

#[derive(Default)]
struct StoreState {
    held: HashMap<String, Held>,
    bytes: u64,
}

/// The NZBs of recently played releases, by NZB URL. A hit keeps its entry alive for its
/// `ttl`; a full store drops the entry unused the longest.
#[derive(Default)]
pub(crate) struct NzbStore {
    state: Mutex<StoreState>,
}

fn size_of(bytes: &Arc<Vec<u8>>) -> u64 {
    bytes.len() as u64
}

impl NzbStore {
    /// Keeps `bytes` for `ttl` after the last use.
    pub(crate) fn put(
        &self,
        nzb_url: &str,
        bytes: Arc<Vec<u8>>,
        verdict: VerdictDto,
        responder_host: Option<String>,
        ttl: Duration,
    ) {
        let len = size_of(&bytes);
        if len > NZB_STORE_BYTES {
            return;
        }
        let now = Instant::now();
        let mut state = locked(&self.state);
        Self::sweep(&mut state, now);
        if let Some(old) = state.held.remove(nzb_url) {
            state.bytes = state.bytes.saturating_sub(size_of(&old.stored.bytes));
        }
        while (state.held.len() >= NZB_STORE_ENTRIES || state.bytes + len > NZB_STORE_BYTES)
            && let Some(oldest) = state
                .held
                .iter()
                .min_by_key(|(_, held)| held.last_used)
                .map(|(url, _)| url.clone())
        {
            if let Some(dropped) = state.held.remove(&oldest) {
                state.bytes = state.bytes.saturating_sub(size_of(&dropped.stored.bytes));
            }
        }
        state.bytes += len;
        state.held.insert(
            nzb_url.to_owned(),
            Held {
                stored: StoredNzb {
                    bytes,
                    verdict,
                    responder_host,
                    verified_at: now,
                },
                ttl,
                expires_at: now + ttl,
                last_used: now,
            },
        );
    }

    /// The stored NZB of `nzb_url`, when it is still held. A hit extends its life.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the guard is borrowed by the entry until the end"
    )]
    pub(crate) fn get(&self, nzb_url: &str) -> Option<StoredNzb> {
        let now = Instant::now();
        let mut state = locked(&self.state);
        Self::sweep(&mut state, now);
        let held = state.held.get_mut(nzb_url)?;
        held.last_used = now;
        held.expires_at = now + held.ttl;
        Some(held.stored.clone())
    }

    fn sweep(state: &mut StoreState, now: Instant) {
        let mut freed = 0;
        state.held.retain(|_, held| {
            let live = now < held.expires_at;
            if !live {
                freed += size_of(&held.stored.bytes);
            }
            live
        });
        state.bytes = state.bytes.saturating_sub(freed);
    }
}

// --- Pins ---

/// The most pins kept. A pin holds the segment list of one release.
const PIN_ENTRIES: usize = 64;

struct Pinned<V> {
    value: V,
    expires_at: Instant,
    last_used: Instant,
}

/// Values by `(profile token, play token)`, each kept for `ttl` after its last use.
pub(crate) struct Pins<V> {
    ttl: Duration,
    held: Mutex<HashMap<(String, String), Pinned<V>>>,
}

impl<V: Clone> Pins<V> {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            held: Mutex::new(HashMap::new()),
        }
    }

    /// The pinned value of a play token; a hit extends its life.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the guard is borrowed by the entry until the end"
    )]
    pub(crate) fn get(&self, profile_token: &str, play_token: &str) -> Option<V> {
        let now = Instant::now();
        let mut held = locked(&self.held);
        held.retain(|_, pinned| now < pinned.expires_at);
        let pinned = held.get_mut(&(profile_token.to_owned(), play_token.to_owned()))?;
        pinned.last_used = now;
        pinned.expires_at = now + self.ttl;
        Some(pinned.value.clone())
    }

    /// Pins `value` to a play token, replacing what it was pinned to.
    pub(crate) fn put(&self, profile_token: &str, play_token: &str, value: V) {
        let now = Instant::now();
        let key = (profile_token.to_owned(), play_token.to_owned());
        let mut held = locked(&self.held);
        held.retain(|_, pinned| now < pinned.expires_at);
        while held.len() >= PIN_ENTRIES
            && !held.contains_key(&key)
            && let Some(oldest) = held
                .iter()
                .min_by_key(|(_, pinned)| pinned.last_used)
                .map(|(key, _)| key.clone())
        {
            held.remove(&oldest);
        }
        held.insert(
            key,
            Pinned {
                value,
                expires_at: now + self.ttl,
                last_used: now,
            },
        );
    }

    /// Re-pins a play token that is pinned now; a token without a pin stays without one.
    pub(crate) fn replace(&self, profile_token: &str, play_token: &str, value: V) {
        let now = Instant::now();
        let mut held = locked(&self.held);
        if let Some(pinned) = held.get_mut(&(profile_token.to_owned(), play_token.to_owned())) {
            pinned.value = value;
            pinned.last_used = now;
            pinned.expires_at = now + self.ttl;
        }
    }

    /// Drops the pin of a play token.
    pub(crate) fn remove(&self, profile_token: &str, play_token: &str) {
        locked(&self.held).remove(&(profile_token.to_owned(), play_token.to_owned()));
    }
}

// --- Kept across restarts ---

/// Layout version of the values this build writes to the `play_cache` table. A value of
/// another version, or one that does not decode, is ignored.
const KEPT_VERSION: u16 = 1;

fn versioned<T: serde::de::DeserializeOwned>(value: &[u8]) -> Option<T> {
    let (version, body) = postcard::take_from_bytes::<u16>(value).ok()?;
    if version != KEPT_VERSION {
        return None;
    }
    postcard::from_bytes(body).ok()
}

pub(crate) fn encode_geometry(geometry: HealedGeometry) -> Option<Vec<u8>> {
    let segments = u64::try_from(geometry.segments).ok()?;
    let body = (geometry.part_len, geometry.file_size, segments);
    postcard::to_allocvec(&(KEPT_VERSION, body)).ok()
}

pub(crate) fn decode_geometry(value: &[u8]) -> Option<HealedGeometry> {
    let (part_len, file_size, segments) = versioned::<(u64, u64, u64)>(value)?;
    Some(HealedGeometry {
        part_len,
        file_size,
        segments: usize::try_from(segments).ok()?,
    })
}

/// The members of an inspection, each name with its metadata blob (which carries its own
/// version too). `None` for a release too big to be kept at all.
pub(crate) fn encode_members(members: &[Member]) -> Option<Vec<u8>> {
    // A derived layout is only as good as the checks its readers run, and those are not
    // stored (#1217).
    let derived = members
        .iter()
        .any(|(meta, _)| matches!(&**meta, FileMeta::Multipart(f) if f.unverified.is_some()));
    if derived || weight_of_members(members) > INSPECTION_BYTES {
        return None;
    }
    let items = members
        .iter()
        .map(|(meta, name)| Some((name.as_str(), blob::encode_meta(meta).ok()?)))
        .collect::<Option<Vec<_>>>()?;
    postcard::to_allocvec(&(KEPT_VERSION, items)).ok()
}

pub(crate) fn decode_members(value: &[u8]) -> Option<Members> {
    let members = versioned::<Vec<(String, Vec<u8>)>>(value)?
        .into_iter()
        .map(|(name, meta)| Some((Arc::new(blob::decode_meta(&meta).ok()?), name)))
        .collect::<Option<Vec<Member>>>()?;
    (!members.is_empty()).then(|| Arc::new(members))
}

// --- Inspections ---

/// Entries the inspection store holds.
const INSPECTION_ENTRIES: usize = 32;
/// Estimated memory of the streams the inspection store holds, in decimal bytes.
const INSPECTION_BYTES: u64 = 64_000_000;
/// What one segment of a stream costs to keep: its id, size and the list slot.
const INSPECTION_SEGMENT_BYTES: u64 = 160;

struct Inspected {
    members: Members,
    weight: u64,
    expires_at: Instant,
    last_used: Instant,
}

/// The videos an archive inspection found in a release, by NZB URL: the inspection reads
/// archive headers over NNTP, so a seek, a HEAD or a failover swap onto a release already
/// inspected must not repeat it (#662). Bounded by entries and estimated bytes; each entry
/// lives for the `ttl` it was stored with.
#[derive(Default)]
pub(crate) struct Inspections {
    held: Mutex<HashMap<String, Inspected>>,
}

fn weight_of(meta: &FileMeta) -> u64 {
    let segments: usize = meta.segment_lists().iter().map(|l| l.items.len()).sum();
    (segments as u64)
        .saturating_mul(INSPECTION_SEGMENT_BYTES)
        .saturating_add(1_024)
}

/// Whether a reader found a derived volume of `meta` not to hold what was derived for it.
pub(crate) fn disproved(meta: &FileMeta) -> bool {
    matches!(meta, FileMeta::Multipart(f) if f.unverified.as_ref().is_some_and(|u| u.failed()))
}

fn weight_of_members(members: &[Member]) -> u64 {
    members.iter().fold(0, |total: u64, (meta, _)| {
        total.saturating_add(weight_of(meta))
    })
}

impl Inspections {
    pub(crate) fn remove(&self, key: &str) {
        locked(&self.held).remove(key);
    }

    /// The videos inspected for `key`, if they are still held.
    pub(crate) fn get(&self, key: &str) -> Option<Members> {
        let now = Instant::now();
        let mut held = locked(&self.held);
        held.retain(|_, e| now < e.expires_at);
        let entry = held.get_mut(key)?;
        entry.last_used = now;
        let members = Arc::clone(&entry.members);
        drop(held);
        Some(members)
    }

    /// Keeps `members` for `ttl`. A release too big for the bound is not kept.
    pub(crate) fn put(&self, key: &str, members: &Members, ttl: Duration) {
        let weight = weight_of_members(members);
        if weight > INSPECTION_BYTES {
            return;
        }
        let now = Instant::now();
        let mut held = locked(&self.held);
        held.retain(|_, e| now < e.expires_at);
        held.remove(key);
        loop {
            let total: u64 = held.values().map(|e| e.weight).sum();
            if held.len() < INSPECTION_ENTRIES && total + weight <= INSPECTION_BYTES {
                break;
            }
            let Some(oldest) = held
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            held.remove(&oldest);
        }
        held.insert(
            key.to_owned(),
            Inspected {
                members: Arc::clone(members),
                weight,
                expires_at: now + ttl,
                last_used: now,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinidysk_core::{NzbFile, Segments};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_second_click_joins_the_inspection_under_way() {
        let flights: Arc<Flights> = Arc::default();
        let Join::Run(flight) = flights.join("release|false") else {
            panic!("the first click runs the inspection");
        };
        let Join::Wait(rx) = flights.join("release|false") else {
            panic!("the second click joins it");
        };
        let waiting = tokio::spawn(await_found(rx));
        tokio::task::yield_now().await;
        flight.finish(None);
        assert!(waiting.await.expect("join").is_none());
        // The key is free again once the run ended.
        assert!(matches!(flights.join("release|false"), Join::Run(_)));
    }

    #[tokio::test]
    async fn the_run_goes_on_when_the_click_that_started_it_stops_waiting() {
        let flights: Arc<Flights> = Arc::default();
        let Join::Run(flight) = flights.join("k") else {
            panic!("runs");
        };
        let click = tokio::spawn(await_found(flight.watch()));
        click.abort();
        let _ = click.await;
        // The click is gone, the run still holds its key and a later click joins it.
        assert!(matches!(flights.join("k"), Join::Wait(_)));
        flight.finish(None);
    }

    #[tokio::test]
    async fn a_run_that_ends_without_a_result_frees_its_key_and_wakes_joiners() {
        let flights: Arc<Flights> = Arc::default();
        let Join::Run(flight) = flights.join("k") else {
            panic!("runs");
        };
        let Join::Wait(rx) = flights.join("k") else {
            panic!("joins");
        };
        let waiting = tokio::spawn(await_found(rx));
        tokio::task::yield_now().await;
        drop(flight);
        let found = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("a joiner must not wait for a run that is gone")
            .expect("join");
        assert!(found.is_none());
        assert!(matches!(flights.join("k"), Join::Run(_)));
    }

    #[tokio::test]
    async fn a_leader_dropped_without_publishing_releases_its_key() {
        // The request of a leader is cancelled when its client hangs up: the lease is
        // dropped without a publish. The next caller must lead, not follow a ghost (#911).
        let coalescer: Arc<Coalescer<u32>> = Arc::default();
        let leader = coalescer.acquire("series:tt1:1");
        assert!(leader.is_leader);
        drop(leader);
        assert!(coalescer.acquire("series:tt1:1").is_leader);
    }

    #[tokio::test]
    async fn a_waiting_follower_wakes_when_its_leader_is_dropped() {
        let coalescer: Arc<Coalescer<u32>> = Arc::default();
        let leader = coalescer.acquire("series:tt1:1");
        let follower = coalescer.acquire("series:tt1:1");
        assert!(!follower.is_leader);
        let ct = CancellationToken::new();
        let waiting = tokio::spawn(async move { follower.wait(&ct).await });
        tokio::task::yield_now().await;
        drop(leader);
        let woke = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the follower must not wait out its budget")
            .expect("join");
        assert_eq!(woke, None, "a dropped leader published no winner");
    }

    #[tokio::test]
    async fn a_dropped_old_leader_does_not_release_the_key_of_a_new_one() {
        let coalescer: Arc<Coalescer<u32>> = Arc::default();
        let first = coalescer.acquire("movie:tt1");
        let stale = coalescer.acquire("movie:tt1");
        first.publish(Some(7));
        let second = coalescer.acquire("movie:tt1");
        assert!(second.is_leader);
        // A follower of the first round going away must not touch the second round.
        drop(stale);
        assert!(!coalescer.acquire("movie:tt1").is_leader);
        drop(second);
    }

    #[tokio::test]
    async fn a_published_result_is_kept_when_the_lease_drops_afterwards() {
        let coalescer: Arc<Coalescer<u32>> = Arc::default();
        let leader = coalescer.acquire("movie:tt1");
        let follower = coalescer.acquire("movie:tt1");
        leader.publish(Some(7));
        let ct = CancellationToken::new();
        assert_eq!(follower.wait(&ct).await, Some(7));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn simultaneous_callers_elect_exactly_one_leader() {
        for round in 0..200 {
            let coalescer: Arc<Coalescer<u32>> = Arc::default();
            let callers = 8;
            let barrier = Arc::new(tokio::sync::Barrier::new(callers));
            let leaders = Arc::new(AtomicUsize::new(0));
            let mut tasks = Vec::new();
            for _ in 0..callers {
                let (coalescer, barrier, leaders) = (
                    Arc::clone(&coalescer),
                    Arc::clone(&barrier),
                    Arc::clone(&leaders),
                );
                tasks.push(tokio::spawn(async move {
                    barrier.wait().await;
                    let lease = coalescer.acquire("movie:tt1");
                    if lease.is_leader {
                        leaders.fetch_add(1, Ordering::SeqCst);
                    }
                    lease
                }));
            }
            let mut leases = Vec::new();
            for task in tasks {
                leases.push(task.await.expect("join"));
            }
            assert_eq!(leaders.load(Ordering::SeqCst), 1, "round {round}");
            // The one leader's publication reaches every follower.
            let leader = leases.iter().position(|l| l.is_leader).expect("a leader");
            let leader = leases.swap_remove(leader);
            leader.publish(Some(7));
            let ct = CancellationToken::new();
            for follower in &leases {
                assert_eq!(follower.wait(&ct).await, Some(7), "round {round}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_follower_that_waits_after_the_leader_published_is_not_stalled() {
        for round in 0..200 {
            let coalescer: Arc<Coalescer<u32>> = Arc::default();
            let leader = coalescer.acquire("movie:tt2");
            let follower = coalescer.acquire("movie:tt2");
            assert!(leader.is_leader && !follower.is_leader);
            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let publish = tokio::spawn({
                let barrier = Arc::clone(&barrier);
                async move {
                    barrier.wait().await;
                    leader.publish(Some(round));
                }
            });
            barrier.wait().await;
            // Never cancelled: a lost wake-up would hang here for the whole budget.
            let ct = CancellationToken::new();
            let waited = tokio::time::timeout(Duration::from_secs(5), follower.wait(&ct))
                .await
                .expect("the follower must not wait for a publication that already happened");
            assert_eq!(waited, Some(round));
            publish.await.expect("join");
        }
    }

    #[tokio::test]
    async fn a_published_key_is_free_for_the_next_leader() {
        let coalescer: Arc<Coalescer<u32>> = Arc::default();
        let first = coalescer.acquire("k");
        first.publish(None);
        let second = coalescer.acquire("k");
        assert!(second.is_leader);
        // A published key stays free: the old slot's removal cannot take the new one.
        let third = coalescer.acquire("k");
        assert!(!third.is_leader);
        second.publish(Some(1));
        assert!(coalescer.acquire("k").is_leader);
    }

    #[tokio::test]
    async fn a_follower_ends_with_its_token() {
        let coalescer: Arc<Coalescer<u32>> = Arc::default();
        let _leader = coalescer.acquire("k");
        let follower = coalescer.acquire("k");
        let ct = CancellationToken::new();
        ct.cancel();
        assert_eq!(follower.wait(&ct).await, None);
    }

    fn nzb(len: usize) -> Arc<Vec<u8>> {
        Arc::new(vec![0; len])
    }

    #[test]
    fn the_nzb_store_keeps_bytes_and_verdict() {
        let store = NzbStore::default();
        assert!(store.get("u").is_none());
        store.put(
            "u",
            nzb(10),
            VerdictDto::Available,
            Some("host".to_owned()),
            Duration::from_secs(60),
        );
        let hit = store.get("u").expect("stored");
        assert_eq!(hit.bytes.len(), 10);
        assert_eq!(hit.verdict, VerdictDto::Available);
        assert_eq!(hit.responder_host.as_deref(), Some("host"));
    }

    #[test]
    fn the_nzb_store_expires_idle_entries_and_a_hit_extends_them() {
        let store = NzbStore::default();
        store.put(
            "idle",
            nzb(1),
            VerdictDto::Available,
            None,
            Duration::from_millis(100),
        );
        store.put(
            "used",
            nzb(1),
            VerdictDto::Available,
            None,
            Duration::from_millis(600),
        );
        std::thread::sleep(Duration::from_millis(60));
        assert!(store.get("used").is_some());
        std::thread::sleep(Duration::from_millis(60));
        std::thread::sleep(Duration::from_millis(60));
        assert!(store.get("idle").is_none(), "expired without a use");
        assert!(store.get("used").is_some(), "the use extended its life");
    }

    #[test]
    fn the_nzb_store_drops_the_entry_unused_the_longest_when_full() {
        let store = NzbStore::default();
        let ttl = Duration::from_secs(60);
        for n in 0..NZB_STORE_ENTRIES {
            store.put(&format!("u{n}"), nzb(1), VerdictDto::Available, None, ttl);
        }
        // Touch the oldest, so the next-oldest is the one to go.
        assert!(store.get("u0").is_some());
        store.put("new", nzb(1), VerdictDto::Available, None, ttl);
        assert!(store.get("u0").is_some());
        assert!(store.get("u1").is_none());
        assert!(store.get("new").is_some());
    }

    #[test]
    fn the_nzb_store_ignores_an_nzb_larger_than_its_whole_budget() {
        let store = NzbStore::default();
        let too_big = usize::try_from(NZB_STORE_BYTES).expect("fits") + 1;
        store.put(
            "huge",
            nzb(too_big),
            VerdictDto::Available,
            None,
            Duration::from_secs(60),
        );
        assert!(store.get("huge").is_none());
    }

    #[test]
    fn a_pin_follows_its_token_and_replaces_only_while_pinned() {
        let pins: Pins<u32> = Pins::new(Duration::from_secs(60));
        assert_eq!(pins.get("p", "t"), None);
        pins.replace("p", "t", 1);
        assert_eq!(pins.get("p", "t"), None, "replace never creates a pin");
        pins.put("p", "t", 1);
        assert_eq!(pins.get("p", "t"), Some(1));
        assert_eq!(pins.get("other", "t"), None, "another profile has no pin");
        pins.replace("p", "t", 2);
        assert_eq!(pins.get("p", "t"), Some(2));
        pins.remove("p", "t");
        assert_eq!(pins.get("p", "t"), None);
    }

    #[test]
    fn a_pin_expires_after_its_idle_ttl() {
        let pins: Pins<u32> = Pins::new(Duration::from_secs(60));
        // Moves the expiry instead of sleeping: a busy machine oversleeps a short TTL.
        let idle = |secs| {
            for pinned in locked(&pins.held).values_mut() {
                pinned.expires_at -= Duration::from_secs(secs);
            }
        };
        pins.put("p", "t", 1);
        idle(40);
        assert_eq!(pins.get("p", "t"), Some(1), "a hit refreshes the pin");
        idle(40);
        assert_eq!(pins.get("p", "t"), Some(1));
        idle(60);
        assert_eq!(pins.get("p", "t"), None);
    }

    #[test]
    fn a_full_pin_map_drops_the_pin_unused_the_longest() {
        let pins: Pins<usize> = Pins::new(Duration::from_secs(60));
        for n in 0..PIN_ENTRIES {
            pins.put("p", &format!("t{n}"), n);
        }
        assert_eq!(pins.get("p", "t0"), Some(0));
        pins.put("p", "new", 99);
        assert_eq!(pins.get("p", "t0"), Some(0));
        assert_eq!(pins.get("p", "t1"), None);
        assert_eq!(pins.get("p", "new"), Some(99));
    }

    #[test]
    fn inspections_expire_and_stay_bounded() {
        let meta = Arc::new(FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: Vec::new(),
                sizes_trusted: false,
                missing: Vec::new(),
                corrupt: Vec::new(),
            },
            proof: None,
        }));
        let store = Inspections::default();
        let members = |name: &str| Arc::new(vec![(Arc::clone(&meta), name.to_owned())]);
        store.put("a", &members("a.mkv"), Duration::from_secs(60));
        assert_eq!(
            store.get("a").map(|found| found[0].1.clone()).as_deref(),
            Some("a.mkv")
        );
        store.put("gone", &members("g.mkv"), Duration::ZERO);
        assert!(
            store.get("gone").is_none(),
            "an expired entry is not served"
        );
        for i in 0..(INSPECTION_ENTRIES + 5) {
            store.put(&format!("k{i}"), &members("m.mkv"), Duration::from_secs(60));
        }
        assert!(locked(&store.held).len() <= INSPECTION_ENTRIES);
    }
}

/// A cold start in progress: a release whose archive set is being inspected before its
/// first byte can be served (#915). It lives in the registry for as long as the inspection
/// runs, whatever became of the click that started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColdStart {
    /// The release title, as the Sessions page names a read.
    pub title: String,
    /// What the phase is doing: `inspecting-archive`.
    pub phase: &'static str,
    /// The size the NZB declares, in bytes.
    pub declared_bytes: u64,
    /// Seconds since the inspection began.
    pub elapsed_secs: u64,
}

struct ColdStartRow {
    title: String,
    phase: &'static str,
    declared_bytes: u64,
    started: Instant,
}

/// The cold starts running now, for the admin API (#915).
#[derive(Default)]
pub(crate) struct ColdStarts {
    next: AtomicU64,
    running: Mutex<HashMap<u64, ColdStartRow>>,
}

/// Keeps one row in [`ColdStarts`] until it is dropped, so a task that ends in any way
/// (finished, panicked, cancelled) never leaves a cold start showing.
pub(crate) struct ColdStartGuard {
    owner: Arc<ColdStarts>,
    id: u64,
}

impl ColdStarts {
    pub(crate) fn begin(
        self: &Arc<Self>,
        title: &str,
        phase: &'static str,
        declared_bytes: u64,
    ) -> ColdStartGuard {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        locked(&self.running).insert(
            id,
            ColdStartRow {
                title: title.to_owned(),
                phase,
                declared_bytes,
                started: Instant::now(),
            },
        );
        ColdStartGuard {
            owner: Arc::clone(self),
            id,
        }
    }

    /// The running cold starts, longest running first.
    pub(crate) fn snapshot(&self) -> Vec<ColdStart> {
        let now = Instant::now();
        let mut rows: Vec<(Instant, ColdStart)> = locked(&self.running)
            .values()
            .map(|r| {
                (
                    r.started,
                    ColdStart {
                        title: r.title.clone(),
                        phase: r.phase,
                        declared_bytes: r.declared_bytes,
                        elapsed_secs: now.saturating_duration_since(r.started).as_secs(),
                    },
                )
            })
            .collect();
        rows.sort_by_key(|(started, _)| *started);
        rows.into_iter().map(|(_, row)| row).collect()
    }
}

impl Drop for ColdStartGuard {
    fn drop(&mut self) {
        locked(&self.owner.running).remove(&self.id);
    }
}

#[cfg(test)]
mod cold_start_tests {
    use super::*;

    #[test]
    fn a_cold_start_shows_until_its_guard_is_dropped() {
        let starts = Arc::new(ColdStarts::default());
        assert_eq!(starts.snapshot(), Vec::<ColdStart>::new());
        let first = starts.begin("one", "inspecting-archive", 10);
        let second = starts.begin("two", "inspecting-archive", 20);
        let shown = starts.snapshot();
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[0].title, "one", "longest running first");
        drop(first);
        let shown = starts.snapshot();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].declared_bytes, 20);
        drop(second);
        assert_eq!(starts.snapshot(), Vec::<ColdStart>::new());
    }

    #[test]
    fn kept_values_of_another_version_or_damaged_are_ignored() {
        let geometry = HealedGeometry {
            part_len: 700,
            file_size: 6_900,
            segments: 10,
        };
        let mut value = encode_geometry(geometry).unwrap();
        assert_eq!(decode_geometry(&value), Some(geometry));
        value[0] = 2;
        assert_eq!(decode_geometry(&value), None);
        assert_eq!(decode_geometry(&value[..1]), None);
        assert!(decode_members(&value).is_none());
        assert!(decode_members(&[]).is_none());
        // A member blob this version cannot read drops the whole inspection.
        let items = vec![("generic.mkv", vec![0xff_u8])];
        let damaged = postcard::to_allocvec(&(KEPT_VERSION, items)).unwrap();
        assert!(decode_members(&damaged).is_none());
    }
}
