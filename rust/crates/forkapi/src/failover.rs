//! Mid-stream release failover (#61): when the release a running stream reads fails at
//! every provider, switch the open reader to the next candidate of the same play content
//! group without restarting playback.
//!
//! Decided rule (PORTING.md, "Failover rule"): read-ahead PAR2 repair runs first;
//! failover engages only when the repair did not resolve the failure (repair-first,
//! failover-second). Concretely: faults alone never trigger a swap while a PAR2 repair
//! for the file is pending; a swap engages once faults continue after a finished repair,
//! when the repair ended unrepairable, or when no repair can run (experiment off / no job).
//!
//! Direct play streams (`play.stream-mode = direct`, adhoc files outside the tree) swap too:
//! `stream_direct` registers their content-group link in memory ([`Failover::track`]), and
//! `grab.stall-failover-*` calls [`Failover::stall`] when the session's read waits past the
//! stall window. No PAR2 job can run for an adhoc item (no repair owner), so the gate above
//! always falls through to the swap there. The swap of a direct stream is itself direct: it
//! verifies the next candidate and hands the open reader its file meta from memory, without
//! a queue or history row (#660). Library streams swap through the queue.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use infinidysk_core::ItemId;
use infinidysk_db::watchdog::WatchdogOutcome;
use infinidysk_db::{Db, now_ms, repair::Owner};
use infinidysk_vfs::{Session, Vfs};

use crate::play::{self, Play};

/// Distinct faulted segments that mark a release as failing at every provider. One bad
/// segment is repair territory, not a failover.
const FAULT_MIN_SEGMENTS: usize = 2;

/// How soon a session whose read stays stalled past the window is looked at again
/// ([`Failover::watch`]).
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// How long a failover that switched nothing waits before the same release is acted on
/// again: a stream that stays stalled asks every [`POLL_INTERVAL`].
const RETRY_BACKOFF: Duration = Duration::from_secs(30);

/// A direct-play session that served fewer bytes than this and ended without a seek read
/// only the head of its release (#646).
pub const ABANDON_HEAD_BYTES: u64 = 1_000_000;

/// Head-only abandonments of one release, in a row and without progress in between, that
/// mark it (#646).
pub const ABANDON_SESSIONS: u32 = 2;

/// What an ended direct-play session says about the release it streamed (#646).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abandon {
    /// The player read the head only and gave up: no seek, no stall, no full response.
    HeadOnly,
    /// The player made progress (a seek, a full response or more than the head).
    Progressed,
    /// Nothing to learn: no byte served, or a stall, which has its own mark.
    Unknown,
}

/// The type, query and season/episode of a title search.
type TitleSearch = (&'static str, String, Option<(i32, i32)>);

/// What to search for the release a file or job is named after: `SxxEyy` makes it an
/// episode, else a year after the title a movie. `None` when the name says neither.
fn library_search(name: &str) -> Option<TitleSearch> {
    let words: Vec<&str> = name
        .split(['.', ' ', '_', '(', ')', '[', ']'])
        .filter(|word| !word.is_empty())
        .collect();
    let episode = |word: &str| {
        let (season, episode) = word.strip_prefix(['S', 's'])?.split_once(['E', 'e'])?;
        Some((season.parse::<i32>().ok()?, episode.parse::<i32>().ok()?))
    };
    // The title comes first, so the first word is never the marker.
    for (at, word) in words.iter().enumerate().skip(1) {
        if let Some(numbers) = episode(word) {
            return Some(("series", words[..at].join(" "), Some(numbers)));
        }
    }
    let year = words.iter().enumerate().skip(1).rev().find(|(_, word)| {
        word.len() == 4 && word.parse::<u32>().is_ok_and(|y| (1900..2100).contains(&y))
    })?;
    Some(("movie", words[..=year.0].join(" "), None))
}

/// Classifies an ended session that was asked for `expected` bytes.
#[must_use]
pub fn classify_abandon(served: u64, seeks: u64, stalls: u64, expected: u64) -> Abandon {
    // Proven progress counts even when a stall followed it.
    if seeks > 0 || served >= expected || served >= ABANDON_HEAD_BYTES {
        return Abandon::Progressed;
    }
    if stalls > 0 || served == 0 {
        return Abandon::Unknown;
    }
    Abandon::HeadOnly
}

/// Upper bound for following a swap chain ([`Failover::current_item`]); a corrupt cycle
/// must not spin.
const MAX_SWAP_CHAIN: usize = 128;

/// How long fault state for an item that is no longer open is kept: a mid-stream failover
/// chain reports faults under the swap target's item id, which is not the open session's
/// item, so closed entries are pruned by age, not immediately. Bounds the map.
const CLOSED_STATE_RETENTION_MS: i64 = 15 * 60 * 1000;

/// Play linkage of a direct (`play.stream-mode = direct`) stream: the adhoc item is not in
/// the tree, so the queue-job lookup cannot find it — play registers it here instead. The
/// click context lets a swap record itself in the watchdog trail of the click that started
/// the stream (#388).
#[derive(Clone)]
pub struct DirectLink {
    pub content_group_key: String,
    pub file_name: String,
    pub nzb_url: String,
    pub click_id: String,
    pub content_type: String,
    pub requested_title: String,
    /// The profile token and play token the stream was opened on: a swap re-pins the play
    /// token to the release the stream reads after it (#656).
    pub profile_token: String,
    pub nzb_token: String,
    /// The stream reads an adhoc release held in memory, so a swap needs no queue import
    /// (#660). `false` for a library item a swap installed through the queue.
    pub direct: bool,
}

struct ItemState {
    /// Distinct faulted segment indices (flat across parts).
    faults: BTreeSet<usize>,
    /// Unix ms of the first and newest fault.
    first_fault_at: i64,
    last_fault_at: i64,
    /// Candidate NZB URLs already tried for this stream.
    tried: HashSet<String>,
    /// A swap decision is running or done.
    engaged: bool,
    /// Unix ms before which a failover that switched nothing is not tried again.
    retry_at: i64,
    /// The stream played on from a stall before its backup was ready. That is forgiven
    /// once: a release that stalls again is swapped even if it recovers again.
    recovered: bool,
    /// In-memory play link of a direct stream; `None` for tree items (looked up in the DB).
    link: Option<DirectLink>,
    /// The item whose failover inbox the open reader listens on: the stream's root. A
    /// swap target inherits it, so every swap of a chain delivers on the root's inbox
    /// (the reader subscribed once, when the stream was opened).
    root: Option<ItemId>,
    /// The release a successful swap installed after this one; chains `tried` across
    /// hops so a second stall fails over again (#382).
    swapped_to: Option<ItemId>,
}

impl ItemState {
    fn new(now: i64) -> Self {
        Self {
            faults: BTreeSet::new(),
            first_fault_at: now,
            last_fault_at: now,
            tried: HashSet::new(),
            engaged: false,
            retry_at: 0,
            recovered: false,
            link: None,
            root: None,
            swapped_to: None,
        }
    }
}

/// Watches playback damage reports and swaps a failing release mid-stream.
pub struct Failover {
    play: Arc<Play>,
    vfs: Arc<Vfs>,
    db: Db,
    items: Mutex<HashMap<ItemId, ItemState>>,
    retry_backoff_ms: AtomicU64,
    /// When the library failovers of the last hour searched (#1257).
    searches: Mutex<VecDeque<Instant>>,
}

/// What made a failover start.
enum Cause {
    /// Articles of the release are missing or corrupt everywhere.
    Fault,
    /// A read waits too long. With the session, the swap checks it still does before it
    /// takes the release away.
    Stall(Option<(Arc<Session>, Duration)>),
}

impl Cause {
    /// Whether the stream that stalled is playing on again.
    fn is_over(&self) -> bool {
        matches!(self, Self::Stall(Some((session, window)))
            if session.waiting().is_none_or(|waited| waited < *window))
    }
}

/// How a swap attempt ended.
enum Swap {
    Switched,
    /// Nothing to switch to, or nobody to switch.
    Failed,
    /// The stall ended before the backup was ready.
    Recovered,
}

pub fn build(play: Arc<Play>, vfs: Arc<Vfs>, db: Db) -> Arc<Failover> {
    Arc::new(Failover {
        play,
        vfs,
        db,
        items: Mutex::new(HashMap::new()),
        retry_backoff_ms: AtomicU64::new(RETRY_BACKOFF.as_secs() * 1000),
        searches: Mutex::new(VecDeque::new()),
    })
}

impl Failover {
    /// Sets how long a failover that switched nothing waits before a later stall or fault
    /// of the same release is acted on again (default 30 s). Tests shorten it.
    pub fn set_retry_backoff(&self, backoff: Duration) {
        self.retry_backoff_ms.store(
            u64::try_from(backoff.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// Records playback damage for `item`; cheap on the hot path, the decision runs
    /// in a spawned task once enough segments faulted.
    /// Drops state for reads that ended long ago, so the map cannot grow for the process
    /// lifetime when entries are never claimed by [`Failover::track`].
    fn prune_closed(&self, items: &mut HashMap<ItemId, ItemState>) {
        let now = now_ms();
        let is_stale = |state: &ItemState| {
            now.saturating_sub(state.last_fault_at) >= CLOSED_STATE_RETENTION_MS
        };
        // The open sessions are listed only when an entry is old enough to go: most
        // fault reports find none (#664).
        if !items.values().any(is_stale) {
            return;
        }
        let open: HashSet<ItemId> = self.vfs.sessions().open().iter().map(|s| s.item).collect();
        items.retain(|id, state| open.contains(id) || !is_stale(state));
    }

    pub fn observe(self: &Arc<Self>, item: ItemId, missing: &[usize], corrupt: &[usize]) {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        self.prune_closed(&mut items);
        let now = now_ms();
        let state = items.entry(item).or_insert_with(|| ItemState::new(now));
        state.last_fault_at = now;
        state.faults.extend(missing.iter().chain(corrupt).copied());
        if state.engaged || now < state.retry_at || state.faults.len() < FAULT_MIN_SEGMENTS {
            return;
        }
        state.engaged = true;
        drop(items);
        let this = Arc::clone(self);
        tokio::spawn(async move { this.decide(item).await });
    }

    /// Registers the play linkage of a direct stream so a mid-stream failure can swap it (#61).
    pub fn track(self: &Arc<Self>, item: ItemId, link: DirectLink) {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        self.prune_closed(&mut items);
        let state = items
            .entry(item)
            .or_insert_with(|| ItemState::new(now_ms()));
        state.link = Some(link);
        // The adhoc item is the stream's root: its reader subscribed its failover inbox.
        state.root = Some(item);
        drop(items);
    }

    /// The release a tracked stream currently serves: follows [`ItemState::swapped_to`]
    /// from `stream` to the chain head (#382).
    fn current_item(&self, stream: ItemId) -> ItemId {
        let items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let mut current = stream;
        for _ in 0..MAX_SWAP_CHAIN {
            let Some(next) = items.get(&current).and_then(|s| s.swapped_to) else {
                break;
            };
            if next == current {
                break;
            }
            current = next;
        }
        drop(items);
        current
    }

    /// Watches one direct-play session until it ends, as one task that sleeps on the
    /// session's events ([`Session::changed`]) instead of polling it (#727).
    ///
    /// With `stall_window` it runs the stall watch (`grab.stall-failover-*`): while the
    /// session's read waits longer than the window, it stalls the release the stream
    /// currently serves. Watched per session, not per item id, so a mid-stream swap
    /// re-arms the watch on the swapped-to release and a second stall fails over again
    /// (#382). The watch ends with the session, which is the response body's lifetime: a
    /// stream that plays for an hour is watched for an hour (#526).
    ///
    /// It used to end with the play budget token too, to keep a session nobody reads from
    /// leaking a task (#305, #383). That bound is `play.total_budget_seconds`, 30 s by
    /// default, so it disarmed the watch for all but the first half minute of playback.
    /// A body nobody polls is the idle guard's job (`webdav.idle_timeout_seconds`, which
    /// logs when it fires); with reaping off, the open session is the leak, and a task
    /// that sleeps until the session changes costs nothing while it idles.
    ///
    /// With `abandon` (the release URL and the number of bytes the request asked for) it
    /// records what the session says about the release it streamed (#646): a player that
    /// reads only the head and gives up, [`ABANDON_SESSIONS`] times in a row, marks the
    /// release so the next click serves the next candidate. A session that made progress
    /// clears the count.
    pub fn watch(
        self: &Arc<Self>,
        session: Arc<Session>,
        stream: ItemId,
        stall_window: Option<Duration>,
        abandon: Option<(String, u64)>,
    ) -> tokio::task::JoinHandle<()> {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let ctx = &this.play.ctx;
            let mut abandon = abandon;
            if abandon.is_some() {
                session.notify_when_served(ABANDON_HEAD_BYTES);
            }
            while session.closed_at().is_none() {
                // Progress counts the moment it happens, not when the session ends: a
                // tail read that seeks may stay open while a later head-only request of
                // the same release ends.
                if let Some((url, _)) = &abandon
                    && (session.seeks() > 0 || session.served() >= ABANDON_HEAD_BYTES)
                {
                    ctx.preflight_clear_abandoned(url);
                    abandon = None;
                }
                // How long until the stall window can run out: the wait is re-read on
                // every event, and a read that ends its wait is an event. A read that
                // stays stalled is looked at again, because the swap it started may have
                // re-armed `engaged` on a release that stalls too.
                let timer = match (stall_window, session.waiting()) {
                    (Some(window), Some(waited)) if waited >= window => {
                        this.engage_stall(stream, Some((Arc::clone(&session), window)));
                        Some(POLL_INTERVAL)
                    }
                    (Some(window), Some(waited)) => Some(window.saturating_sub(waited)),
                    _ => None,
                };
                match timer {
                    Some(left) => {
                        tokio::select! {
                            () = session.changed() => {}
                            () = tokio::time::sleep(left) => {}
                        }
                    }
                    None => session.changed().await,
                }
            }
            let Some((nzb_url, expected)) = abandon else {
                return;
            };
            match classify_abandon(
                session.served(),
                session.seeks(),
                session.stalls().0,
                expected,
            ) {
                Abandon::Progressed => ctx.preflight_clear_abandoned(&nzb_url),
                Abandon::HeadOnly => {
                    if ctx.preflight_note_abandoned(&nzb_url, ABANDON_SESSIONS) {
                        tracing::warn!(
                            reason = "player_abandoned_head_only",
                            url = %infinidysk_core::redact::credentials(&nzb_url),
                            served_bytes = session.served(),
                            sessions = ABANDON_SESSIONS,
                            "the player read only the head of a release and gave up again; \
                             the next play of this content tries the next candidate"
                        );
                        if let Some(wt) = &this.play.watchtower {
                            wt.note_play_mark(&nzb_url, crate::watchtower::PlayMark::Abandoned)
                                .await;
                        }
                    }
                }
                Abandon::Unknown => {}
            }
        })
    }

    /// Stall failover on a direct stream (`grab.stall-failover-*`): swap to the next candidate
    /// without the fault threshold of [`Failover::observe`]. `stream` is the session's root
    /// item; the stall engages on the release the stream currently serves (#382).
    pub fn stall(self: &Arc<Self>, stream: ItemId) {
        self.engage_stall(stream, None);
    }

    fn engage_stall(self: &Arc<Self>, stream: ItemId, probe: Option<(Arc<Session>, Duration)>) {
        let current = self.current_item(stream);
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let state = items
            .entry(current)
            .or_insert_with(|| ItemState::new(now_ms()));
        if state.engaged || now_ms() < state.retry_at {
            return;
        }
        state.engaged = true;
        // The stalled release must not be picked again on the next click.
        if let Some(link) = &state.link {
            self.play.ctx.preflight_mark_stalled(&link.nzb_url);
            // Feed the mark back into the watchtower's shortlists, so a wanted item whose
            // winner stalled gets a backup promoted at its next keep-fresh.
            if let Some(wt) = &self.play.watchtower {
                let wt = Arc::clone(wt);
                let nzb_url = link.nzb_url.clone();
                tokio::spawn(async move {
                    wt.note_play_mark(&nzb_url, crate::watchtower::PlayMark::Stalled)
                        .await;
                });
            }
        }
        drop(items);
        let this = Arc::clone(self);
        tokio::spawn(async move { this.swap(stream, Cause::Stall(probe)).await });
    }

    /// Repair-first gate, then swap to the next candidate mid-stream.
    async fn decide(self: &Arc<Self>, item: ItemId) {
        // Only a file someone is actually streaming can fail over mid-stream. After a
        // swap the reader reports faults under the swapped-to item while the session
        // stays on the stream's root, so chain heads count as streaming too (#382).
        let streaming = {
            let open: Vec<ItemId> = self.vfs.sessions().open().iter().map(|s| s.item).collect();
            open.contains(&item) || open.iter().any(|root| self.current_item(*root) == item)
        };
        if !streaming {
            return;
        }
        let (first_fault_at, last_fault_at) = {
            let items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(state) = items.get(&item) else {
                return;
            };
            let faults = (state.first_fault_at, state.last_fault_at);
            drop(items);
            faults
        };
        let par2 = infinidysk_core::experiment("par2-repair");
        let repair = self
            .db
            .par2_result(Owner::Item(item), false)
            .await
            .ok()
            .flatten();
        let engage = if par2 {
            match repair {
                // Still pending: repair runs first, the swap waits for its outcome.
                Some(job) if job.pending() => false,
                // Finished after the faults: failover only if faults continued past it.
                Some(job) if job.updated_at >= first_fault_at => last_fault_at > job.updated_at,
                // No repair can run or it never started: the failure stands.
                _ => true,
            }
        } else {
            true
        };
        if !engage {
            let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(state) = items.get_mut(&item) {
                state.engaged = false;
            }
            drop(items);
            return;
        }
        self.swap(item, Cause::Fault).await;
    }

    /// Runs a swap and releases the release again when nothing was switched, so a later
    /// stall or fault is acted on.
    async fn swap(self: &Arc<Self>, stream: ItemId, cause: Cause) {
        let current = self.current_item(stream);
        let outcome = self.try_swap(stream, current, &cause).await;
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(state) = items.get_mut(&current) else {
            return;
        };
        match outcome {
            Swap::Switched => {}
            Swap::Failed => {
                state.engaged = false;
                let backoff = self.retry_backoff_ms.load(Ordering::Relaxed);
                state.retry_at =
                    now_ms().saturating_add(i64::try_from(backoff).unwrap_or(i64::MAX));
            }
            Swap::Recovered => {
                state.engaged = false;
                state.recovered = true;
            }
        }
        drop(items);
    }

    /// Whether another library failover may search now, counting it if so.
    fn take_search(&self, per_hour: u32) -> bool {
        let mut searches = self.searches.lock().unwrap_or_else(PoisonError::into_inner);
        searches.retain(|at| at.elapsed() < Duration::from_hours(1));
        let free = searches.len() < usize::try_from(per_hour).unwrap_or(usize::MAX);
        if free {
            searches.push_back(Instant::now());
        }
        free
    }

    /// Searches another release for a failing library file and moves the open reader to
    /// one of exactly its size (#1257). Nothing is queued: the file in the library stays,
    /// and the health check its faults ask for replaces it through the Arr.
    async fn library_swap(&self, root: ItemId, current: ItemId, cause: &Cause) -> Swap {
        let settings = self.play.view().await;
        let per_hour = settings.play.library_failover_per_hour;
        // A slow release is not worth a search: the library file itself is fine.
        if per_hour == 0 || !matches!(cause, Cause::Fault) {
            return Swap::Failed;
        }
        let Ok(Some(item)) = self.db.item(current).await else {
            return Swap::Failed;
        };
        let Some(size) = item.size else {
            return Swap::Failed;
        };
        // `/content/<category>/<job>/…`: the job is named after its release.
        let job = item.path.split('/').nth(3).unwrap_or(&item.name);
        let Some((kind, query, episode)) =
            library_search(&item.name).or_else(|| library_search(job))
        else {
            return Swap::Failed;
        };
        let service = &self.play.search.service;
        let profiles = service.profiles().await;
        let Some(profile) = profiles.first() else {
            return Swap::Failed;
        };
        if !self.take_search(per_hour) {
            return Swap::Failed;
        }
        // The release that just failed must not be offered back.
        self.play
            .ctx
            .preflight_mark_file_name_broken(&crate::search::to_nzb_file_name(job));
        let budget = Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
        let deadline = Instant::now() + budget;
        let ct = play::budget_token(budget);
        let id = format!("library:{query}");
        let found = service
            .search_text(&profile.token, kind, &id, &query, episode, &ct, false)
            .await;
        let entry = found
            .as_ref()
            .and_then(|outcome| outcome.play_tokens.first())
            .and_then(|token| service.cache().get(token));
        let Some(entry) = entry else {
            return Swap::Failed;
        };
        // Without the start of the failing file there is nothing to compare with.
        let Ok(meta) = self.vfs.item_meta(&item).await else {
            return Swap::Failed;
        };
        let Some(head) = play::file_start(&self.play, &meta, deadline, &ct).await else {
            tracing::warn!(item = %current, reason = "the file's start cannot be read", "library failover gave up");
            return Swap::Failed;
        };
        let Some((resolved, _)) = play::resolve_same_size(
            &self.play, &entry, &item.name, size, &head, &settings, deadline, &ct,
        )
        .await
        else {
            tracing::warn!(item = %current, reason = "no release holds the same file", "library failover gave up");
            return Swap::Failed;
        };
        let next = self.vfs.adhoc_swap_target(
            Arc::clone(resolved.meta()),
            resolved.name(),
            resolved.geometry_key(),
        );
        // Advanced before the reader hears of it, as in [`Failover::try_swap`].
        self.set_swapped_to(current, Some(next));
        if self.vfs.failover_to(root, next) {
            tracing::info!(item = %current, next = %next, "switched the library file to another release of the same size");
            Swap::Switched
        } else {
            self.vfs.drop_adhoc_swap_target(next);
            self.set_swapped_to(current, None);
            Swap::Failed
        }
    }

    fn set_swapped_to(&self, item: ItemId, to: Option<ItemId>) {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(state) = items.get_mut(&item) {
            state.swapped_to = to;
        }
        drop(items);
    }

    /// Commits the next candidate of the stream's play content group and swaps the open
    /// reader to it. `stream` is the session's root item; the swap runs on the release
    /// the stream currently serves and delivers on the root's failover inbox, so a chain
    /// of swaps advances one hop per stall (#382).
    async fn try_swap(self: &Arc<Self>, stream: ItemId, current: ItemId, cause: &Cause) -> Swap {
        let state = self
            .items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&current)
            .map(|s| (s.link.clone(), s.root));
        let (link, root) = match state {
            Some((link, root)) => (link, root.unwrap_or(current)),
            None => (None, current),
        };
        let direct_link = link.clone().filter(|link| link.direct);
        // The exact click this stream serves, when the link carries it: the play token and
        // its profile. A swap reads that token's entry and no other (#944).
        let exact = link
            .as_ref()
            .filter(|link| !link.nzb_token.is_empty())
            .map(|link| (link.nzb_token.clone(), link.profile_token.clone()));
        // A direct stream is not in the tree; its play link is tracked in memory. Tree
        // items resolve theirs through the queue job.
        let (content_group_key, file_name, tracked_url, click) = if let Some(link) = link {
            (
                link.content_group_key,
                link.file_name,
                Some(link.nzb_url),
                Some((link.click_id, link.content_type, link.requested_title)),
            )
        } else {
            let Ok(Some(job)) = self.db.item_job(current).await else {
                return Swap::Failed;
            };
            let link = match self.db.queue_play_link(job).await {
                Ok(Some(link)) => link,
                // An Arr imported it: no play ever chose releases to fall back to.
                Ok(None) => return self.library_swap(root, current, cause).await,
                Err(_) => return Swap::Failed,
            };
            (link.content_group_key, link.file_name, None, None)
        };
        let cache = self.play.search.service.cache();
        let entry = match &exact {
            // A stream that knows its play token reads that token's entry, checked against
            // its profile and content group.
            Some((token, profile_token)) => {
                cache.get_exact(token, profile_token, &content_group_key)
            }
            // A library item committed by an earlier click knows only its content group and
            // file name: the entry that holds this release, chosen the same way every time.
            None => cache.find_for_release(&content_group_key, |c| {
                crate::search::to_nzb_file_name(&c.title) == file_name
            }),
        };
        let Some(entry) = entry else {
            return Swap::Failed;
        };
        let settings = self.play.view().await;
        // A release whose articles are missing must not be picked again, now or on the next
        // click. A stall is only a slow release: it leaves its advisory mark and no more.
        if matches!(cause, Cause::Fault) {
            self.play.ctx.preflight_mark_file_name_broken(&file_name);
        }
        // The candidate the running stream was started for.
        let current_url = tracked_url.unwrap_or_else(|| {
            entry
                .candidates
                .iter()
                .find(|c| crate::search::to_nzb_file_name(&c.title) == file_name)
                .map_or_default(|c| c.nzb_url.clone())
        });
        let tried = {
            let items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            items.get(&current).map_or_default(|s| s.tried.clone())
        };
        let budget = Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
        let deadline = Instant::now() + budget;
        // The swap's own work is bounded by the same budget-sleeper wiring as the leader,
        // so its token is always cancelled in the end (#383).
        let ct = play::budget_token(budget);
        // A direct stream swaps to an adhoc release held in memory: nothing is queued, so
        // the swap waits for a verification and no import (#660). A library stream
        // commits the next release to the queue.
        let direct = direct_link.as_ref();
        let swapped = if let Some(direct) = direct {
            play::resolve_fallback(&self.play, &entry, direct, &tried, &settings, deadline, &ct)
                .await
                .map(|(resolved, candidate)| {
                    let id = self.vfs.adhoc_swap_target(
                        Arc::clone(resolved.meta()),
                        resolved.name(),
                        resolved.geometry_key(),
                    );
                    (id, candidate, Some(resolved))
                })
        } else {
            play::commit_fallback(
                &self.play,
                &entry,
                &current_url,
                &tried,
                &settings,
                deadline,
                &ct,
            )
            .await
            .map(|(_nzo, item, candidate)| (item.id, candidate, None))
        };
        let Some((next_id, next_candidate, resolved)) = swapped else {
            tracing::warn!(stream = %stream, item = %current, reason = "no fallback candidate could be committed", "mid-stream release failover gave up");
            return Swap::Failed;
        };
        // A swap onto another encode ends the open response: the player reconnects with a
        // byte offset of the old file. The seek indexes that map it to the same time in the
        // new file are built before the swap, so the pin knows them when the player
        // returns; without them the swap goes on as before (#742).
        let plan = match (&direct_link, &resolved) {
            (Some(direct), Some(resolved)) => play::plan_resume(&self.play, direct, resolved).await,
            _ => None,
        };
        // Resolving and indexing take a while: a stream that plays on again by now keeps
        // the release it has, unless it has already recovered once before.
        let forgiven = self
            .items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&current)
            .is_some_and(|state| state.recovered);
        if cause.is_over() && !forgiven {
            if resolved.is_some() {
                self.vfs.drop_adhoc_swap_target(next_id);
            }
            tracing::info!(stream = %stream, item = %current, "the stall ended before the backup was ready; keeping the release");
            return Swap::Recovered;
        }
        // Record the attempt so a failure of the new release picks the next candidate,
        // and carry the play link, the root and the tried set to the swap target, so a
        // later stall of the new release fails over again along the same stream (#382).
        {
            let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            let now = now_ms();
            let state = items.entry(current).or_insert_with(|| ItemState::new(now));
            state.tried.insert(current_url);
            state.root = Some(root);
            let mut tried = state.tried.clone();
            tried.insert(next_candidate.nzb_url.clone());
            let next_state = items.entry(next_id).or_insert_with(|| ItemState::new(now));
            next_state.tried = tried;
            next_state.root = Some(root);
            next_state.link = Some(DirectLink {
                content_group_key: content_group_key.clone(),
                file_name: crate::search::to_nzb_file_name(&next_candidate.title),
                nzb_url: next_candidate.nzb_url.clone(),
                click_id: click
                    .as_ref()
                    .map_or_else(String::new, |(click_id, _, _)| click_id.clone()),
                content_type: click
                    .as_ref()
                    .map_or_else(String::new, |(_, content_type, _)| content_type.clone()),
                requested_title: click
                    .as_ref()
                    .map_or_else(String::new, |(_, _, title)| title.clone()),
                // The entry this swap read: the next hop finds the same one again, also for
                // a library stream that started with only its content group (#944).
                profile_token: entry.profile_token.clone(),
                nzb_token: entry.token.clone(),
                direct: resolved.is_some(),
            });
            drop(items);
        }
        // Advance the chain before notifying the reader: a stall that observes the
        // swap must already see the new chain head, otherwise it is dropped by the
        // engaged flag of the previous head and the chain stops one hop early (#382).
        {
            let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(state) = items.get_mut(&current) {
                state.swapped_to = Some(next_id);
            }
            drop(items);
        }
        let position = self.vfs.read_position(root);
        // The open reader subscribed the root's inbox when the stream was opened; every
        // swap of the chain delivers there.
        if self.vfs.failover_to(root, next_id) {
            // The play token now streams the release the reader swapped to, so the next
            // seek serves what the player reads (#656).
            if let (Some(direct), Some(resolved)) = (&direct_link, resolved) {
                let swapped_link = resolved.link().cloned().unwrap_or_else(|| direct.clone());
                play::follow_swap(&self.play, &swapped_link, resolved, plan, position);
            }
            // The swap served this click from another release: the watchdog trail of the
            // click that opened the stream keeps that attempt (#388).
            if let Some((click_id, content_type, requested_title)) = click {
                let rank = entry
                    .candidates
                    .iter()
                    .position(|c| c.nzb_url == next_candidate.nzb_url)
                    .map_or(0, |at| i32::try_from(at).unwrap_or(0));
                play::record_attempt(
                    &self.play,
                    &click_id,
                    &next_candidate,
                    &content_type,
                    &requested_title,
                    rank,
                    WatchdogOutcome::Streamed,
                    None,
                    &HashMap::new(),
                    true,
                    Some(&content_group_key),
                    None,
                    None,
                );
            }
            tracing::info!(stream = %stream, item = %current, next = %next_id, "switched the running stream to another release");
            Swap::Switched
        } else {
            self.vfs.drop_adhoc_swap_target(next_id);
            // Nobody is reading the root's inbox: roll the chain back so a later
            // stall of this stream retries the same hop instead of skipping it.
            let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(state) = items.get_mut(&current)
                && state.swapped_to == Some(next_id)
            {
                state.swapped_to = None;
            }
            drop(items);
            Swap::Failed
        }
    }
}

#[cfg(test)]
mod abandon_tests {
    use super::{ABANDON_HEAD_BYTES, Abandon, classify_abandon};

    const FILE: u64 = 4_000_000_000;

    #[test]
    fn a_head_only_read_without_seek_or_stall_is_an_abandonment() {
        assert_eq!(classify_abandon(750_000, 0, 0, FILE), Abandon::HeadOnly);
        assert_eq!(
            classify_abandon(ABANDON_HEAD_BYTES - 1, 0, 0, FILE),
            Abandon::HeadOnly
        );
    }

    #[test]
    fn a_seek_more_than_the_head_or_a_full_response_is_progress() {
        assert_eq!(classify_abandon(300_000, 1, 0, FILE), Abandon::Progressed);
        assert_eq!(
            classify_abandon(ABANDON_HEAD_BYTES, 0, 0, FILE),
            Abandon::Progressed
        );
        // A probe that asked for 4 KB and got them is not an abandonment.
        assert_eq!(classify_abandon(4096, 0, 0, 4096), Abandon::Progressed);
    }

    #[test]
    fn a_stall_or_an_empty_session_says_nothing() {
        assert_eq!(classify_abandon(100_000, 0, 1, FILE), Abandon::Unknown);
        // Progress before the stall still counts as progress.
        assert_eq!(
            classify_abandon(ABANDON_HEAD_BYTES, 0, 1, FILE),
            Abandon::Progressed
        );
        assert_eq!(classify_abandon(300_000, 1, 1, FILE), Abandon::Progressed);
        assert_eq!(classify_abandon(0, 0, 0, FILE), Abandon::Unknown);
    }
}
