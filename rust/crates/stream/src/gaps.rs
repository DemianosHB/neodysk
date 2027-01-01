//! Holes filled in one file, shared by every reader of it, and when to stop filling.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use infinidysk_core::media::{self, Exceeded};
use infinidysk_nntp::{Expect, Placement};
use tokio::time::Instant;

use crate::geometry::{GeometryCache, HealedGeometry};

/// Fills in a row that fail the read in a file without a damage budget.
const MAX_IN_A_ROW: usize = 2;
/// Fills further apart than this are not in a row, so ranges reopened by a player count
/// together while one seeking around does not.
const IN_A_ROW_WINDOW: Duration = Duration::from_secs(30);
/// Holes found by playback are forgotten after this long without a fill or good read.
const EXPIRY: Duration = Duration::from_mins(5);
/// One fill or alignment warning per file this often.
const LOG_EVERY: Duration = Duration::from_secs(60);
/// Segments that fit nowhere before a file's untrusted layout stops being checked: past
/// this the layout is the likelier culprit, and each check costs a provider sweep. A
/// provider quorum measuring the posted geometry heals the layout before that (see
/// [`Gaps::adopt`]), so this stays the fallback when no quorum forms.
const PAUSE_AFTER: usize = 3;
/// The longest a read of an untrusted layout waits for another read's provider sweep to
/// settle where the file's copies are posted, before it sweeps on its own.
const SWEEP_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub struct Gaps {
    state: Mutex<State>,
    /// Woken when a provider sweep of the untrusted layout ends.
    swept: tokio::sync::Notify,
}

/// The one read of a file allowed to check its untrusted layout against the providers
/// at a time; dropping it lets the waiting reads go on.
pub(crate) struct Sweep<'a>(&'a Gaps);

impl Drop for Sweep<'_> {
    fn drop(&mut self) {
        self.0.lock().sweeping = false;
        self.0.swept.notify_waiters();
    }
}

/// Whether a file's time to adopt the posted layout is being measured.
#[derive(Debug, Default)]
enum Adoption {
    #[default]
    Unstarted,
    Since(Instant),
    Done,
}

/// What a filled gap is served as: zeros, but for the few element headers written into it.
/// Kept this small, so a file with long gaps holds no copy of them (#1373).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GapPlan {
    len: u64,
    /// Runs of other bytes, by their offset into the gap.
    patches: Vec<(u64, Vec<u8>)>,
}

impl GapPlan {
    /// A gap of `len` bytes that stays as it was filled.
    #[must_use]
    pub const fn zeros(len: u64) -> Self {
        Self {
            len,
            patches: Vec::new(),
        }
    }

    /// The gap served as `bytes`.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Self {
        let mut patches: Vec<(u64, Vec<u8>)> = Vec::new();
        for (at, &byte) in bytes.iter().enumerate().filter(|(_, b)| **b != 0) {
            let at = at as u64;
            match patches.last_mut() {
                Some((start, run)) if *start + run.len() as u64 == at => run.push(byte),
                _ => patches.push((at, vec![byte])),
            }
        }
        Self {
            len: bytes.len() as u64,
            patches,
        }
    }

    /// The gap's length.
    #[must_use]
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Whether the gap is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Writes the gap's bytes from offset `from` on into `out`.
    pub fn fill(&self, from: u64, out: &mut [u8]) {
        out.fill(0);
        let end = from.saturating_add(out.len() as u64);
        for (at, run) in &self.patches {
            let first = from.max(*at);
            let last = end.min(at + run.len() as u64);
            if first < last {
                // Both offsets lie inside `out` and `run`, so they fit.
                #[expect(clippy::cast_possible_truncation, reason = "bounded by slice lengths")]
                let (to, of, n) = (
                    (first - from) as usize,
                    (first - at) as usize,
                    (last - first) as usize,
                );
                out[to..to + n].copy_from_slice(&run[of..of + n]);
            }
        }
    }
}

#[derive(Debug, Default)]
struct State {
    /// Holes recorded in the file's metadata.
    known: BTreeSet<usize>,
    /// Holes playback found that the metadata did not record when opened.
    found: BTreeSet<usize>,
    /// Recorded holes playback filled, counted even when a repair may still fill them.
    filled: BTreeSet<usize>,
    /// Recorded holes served by a repair or provider for this read version.
    served: BTreeSet<usize>,
    /// Segments no provider has a copy of that fits the untrusted layout.
    unresolved: BTreeSet<usize>,
    /// Posted geometry a provider quorum measured, by segment index: `(offset, len)`.
    posted: HashMap<usize, (u64, u64)>,
    /// The run's posted geometry, once a tiling article measured the whole file.
    uniform: Option<HealedGeometry>,
    /// A process-wide geometry cache and this file's key in it: seeded at open and
    /// written through when a quorum measures the run, so the next reader of the same
    /// file (direct play's ephemeral adhoc item) starts healed (#358).
    shared: Option<(Arc<GeometryCache>, String)>,
    /// How many times a provider quorum adopted posted geometry; readers switch their
    /// coordinates when this changes.
    generation: u64,
    /// A read is checking the untrusted layout against the providers right now.
    sweeping: bool,
    /// A read that carried an untrusted expectation was served: the layout is right (or
    /// close enough), so reads no longer queue behind each other.
    confirmed: bool,
    /// When the file's first read of an untrusted layout began, until its adoption is
    /// timed; measured once per file.
    adoption: Adoption,
    /// Damage is capped as health caps a `degraded` file.
    budget: bool,
    in_a_row: Vec<Instant>,
    /// What each gap is served as, by the file offset it starts at (#1373).
    voids: BTreeMap<u64, Arc<GapPlan>>,
    last_event: Option<Instant>,
    logged: Option<Instant>,
    suppressed: u64,
}

impl Gaps {
    /// Takes the file's recorded holes (flat segment indices) as of this open; `budget`
    /// when the file may play with damage up to health's caps.
    pub fn refresh(&self, mut known: BTreeSet<usize>, budget: bool) {
        let mut state = self.lock();
        state.expire();
        known.retain(|i| !state.served.contains(i));
        let State { found, filled, .. } = &mut *state;
        filled.extend(found.intersection(&known));
        filled.retain(|i| known.contains(i));
        found.retain(|i| !known.contains(i));
        state.known = known;
        state.budget = budget;
    }

    /// Nothing happened for so long that the state may be dropped.
    pub fn stale(&self) -> bool {
        let state = self.lock();
        state.served.is_empty() && state.last_event.is_none_or(|at| at.elapsed() >= EXPIRY)
    }

    /// A hole providers need not be asked about again.
    pub(crate) fn is_hole(&self, index: usize) -> bool {
        let state = self.lock();
        state.known.contains(&index) || state.found.contains(&index)
    }

    pub(crate) fn found(&self, index: usize) {
        let mut state = self.lock();
        state.expire();
        state.found.insert(index);
        state.last_event = Some(Instant::now());
    }

    pub(crate) fn repaired(&self, index: usize) {
        self.served(index);
    }

    /// A provider served this hole, so later reads ask providers again.
    pub(crate) fn served(&self, index: usize) {
        let mut state = self.lock();
        if state.known.contains(&index) || state.found.contains(&index) {
            state.served.insert(index);
        }
        state.known.remove(&index);
        state.found.remove(&index);
        state.filled.remove(&index);
        // A gap that shrank is planned again.
        state.voids.clear();
    }

    /// What is settled for the gap holding file offset `pos`, and where that gap starts.
    #[must_use]
    pub fn plan_at(&self, pos: u64) -> Option<(u64, Arc<GapPlan>)> {
        let state = self.lock();
        let settled = state.voids.range(..=pos).next_back();
        let settled = settled.map(|(&start, plan)| (start, Arc::clone(plan)));
        drop(state);
        settled.filter(|(start, plan)| pos - start < plan.len)
    }

    /// Settles what the gap at `start` is served as. The first answer for a gap stays, so
    /// every read of it gets the same bytes; only a gap that grew is answered again.
    /// `true` when `plan` was kept.
    pub fn settle(&self, start: u64, plan: GapPlan) -> (Arc<GapPlan>, bool) {
        let mut state = self.lock();
        if let Some(settled) = state.voids.get(&start)
            && settled.len >= plan.len
        {
            return (Arc::clone(settled), false);
        }
        let plan = Arc::new(plan);
        state.voids.insert(start, Arc::clone(&plan));
        drop(state);
        (plan, true)
    }

    /// Lets one read at a time check segment `index`'s untrusted layout against the
    /// providers (#634): while no quorum has measured where the file is posted, every
    /// concurrent read would walk all providers and fail with a placement error. A read
    /// that finds a sweep in flight waits for it, at most [`SWEEP_WAIT`], and returns
    /// `None` once the layout was adopted, was confirmed right, or the wait ran out; the
    /// caller then reads as before. `Some` is the lead: hold it for the read.
    pub(crate) async fn sweep(&self, index: usize) -> Option<Sweep<'_>> {
        let started = Instant::now();
        loop {
            let notified = self.swept.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let lead = {
                let mut state = self.lock();
                if matches!(state.adoption, Adoption::Unstarted) {
                    state.adoption = Adoption::Since(started);
                }
                let settled = state.confirmed
                    || state.uniform.is_some()
                    || !state.posted.is_empty()
                    || state.unresolved.len() >= PAUSE_AFTER
                    || state.unresolved.contains(&index);
                if settled {
                    return None;
                }
                let lead = !state.sweeping;
                state.sweeping = true;
                lead
            };
            if lead {
                return Some(Sweep(self));
            }
            let left = SWEEP_WAIT.saturating_sub(started.elapsed());
            if left.is_zero() || tokio::time::timeout(left, notified).await.is_err() {
                return None;
            }
        }
    }

    /// A read with an untrusted expectation was served by a provider.
    pub(crate) fn confirm(&self) {
        let mut state = self.lock();
        if !state.confirmed {
            // Only the sweep coordination ends: a correct prefix says nothing about a
            // later segment, whose adoption is still timed.
            state.confirmed = true;
        }
        drop(state);
        self.swept.notify_waiters();
    }

    /// The time from this file's first untrusted read to its adoption, once.
    pub(crate) fn take_adoption(&self) -> Option<Duration> {
        let (took, cache) = {
            let mut state = self.lock();
            let Adoption::Since(since) = std::mem::replace(&mut state.adoption, Adoption::Done)
            else {
                return None;
            };
            let took = since.elapsed();
            (
                took,
                state.shared.as_ref().map(|(cache, _)| Arc::clone(cache)),
            )
        };
        if let Some(cache) = cache {
            cache.stats().record_adoption(took);
        }
        Some(took)
    }

    /// Whether a read of segment `index` still checks where its copy is posted against
    /// the file's untrusted layout.
    pub(crate) fn validates(&self, index: usize) -> bool {
        let mut state = self.lock();
        state.expire();
        state.unresolved.len() < PAUSE_AFTER && !state.unresolved.contains(&index)
    }

    /// No provider has a copy of segment `index` that fits the untrusted layout; `true`
    /// when this stops the file's checks.
    pub(crate) fn unresolved(&self, index: usize) -> bool {
        let mut state = self.lock();
        state.expire();
        let before = state.unresolved.len();
        state.unresolved.insert(index);
        state.last_event = Some(Instant::now());
        let paused = before < PAUSE_AFTER && state.unresolved.len() == PAUSE_AFTER;
        drop(state);
        if paused {
            // The layout is no longer checked: reads waiting on a sweep go on, whether
            // or not this read held it.
            self.swept.notify_waiters();
        }
        paused
    }

    /// Seeds the run's posted geometry from `cache` under `key` and shares this file's
    /// later quorum measurements back into it, so the next reader of the same file
    /// (direct play's ephemeral adhoc item, a new UUID per request) starts healed
    /// instead of re-paying the provider walk (#358, #360).
    pub fn share_geometry(&self, cache: &Arc<GeometryCache>, key: &str) {
        let mut state = self.lock();
        state.expire();
        state.shared = Some((Arc::clone(cache), key.to_owned()));
        if let Some(geometry) = cache.get(key) {
            state.uniform = Some(geometry);
            state.generation = state.generation.wrapping_add(1);
            state.last_event = Some(Instant::now());
        }
    }

    /// Adopts the posted geometry of `placement` when a quorum of providers measured it:
    /// segment `index` of a run of `segments` articles. A multipart article whose part
    /// tiles its posted offset (part p at (p-1)*len), with as many parts as segments and
    /// a consistent file size, measures the whole run.
    pub(crate) fn adopt(&self, index: usize, placement: &Placement, segments: usize) -> bool {
        if !placement.quorum() {
            return false;
        }
        let (offset, len) = (placement.offset, placement.decoded.unwrap_or(placement.len));
        let mut state = self.lock();
        state.expire();
        state.posted.insert(index, (offset, len));
        state.last_event = Some(Instant::now());
        state.generation = state.generation.wrapping_add(1);
        if let Some(uniform) = HealedGeometry::from_placement(placement, segments) {
            state.uniform = Some(uniform);
            if let Some((cache, key)) = &state.shared {
                cache.store(key, uniform);
            }
        }
        drop(state);
        // Reads waiting on a sweep go on, whoever measured: a hedge holds no sweep.
        self.swept.notify_waiters();
        true
    }

    /// The posted geometry a quorum measured for segment `index`, when adopted.
    pub(crate) fn posted(&self, index: usize) -> Option<(u64, u64)> {
        let state = self.lock();
        state.posted.get(&index).copied()
    }

    /// The expectation for segment `index` once its posted geometry was adopted: the
    /// segment's own copy, or the run's uniform geometry.
    pub(crate) fn posted_expect(&self, index: usize) -> Option<Expect> {
        let state = self.lock();
        let posted = state.posted.get(&index).copied();
        let uniform = state.uniform;
        drop(state);
        if let Some((offset, len)) = posted {
            return Some(Expect::exact(
                offset,
                u32::try_from(len).unwrap_or(u32::MAX),
            ));
        }
        let uniform = uniform?;
        let offset = uniform.part_len * u64::try_from(index).unwrap_or(u64::MAX);
        let len = if index + 1 >= uniform.segments {
            uniform.file_size.saturating_sub(offset)
        } else {
            uniform.part_len
        };
        Some(Expect::exact(
            offset,
            u32::try_from(len).unwrap_or(u32::MAX),
        ))
    }

    /// The file's posted length once a quorum measured the whole run.
    pub(crate) fn posted_len(&self) -> Option<u64> {
        let state = self.lock();
        state.uniform.map(|uniform| uniform.file_size)
    }

    /// How many times a quorum adopted posted geometry since the file opened.
    pub(crate) fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// The posted start of segment `index` once the run was measured uniformly.
    pub(crate) fn start(&self, index: usize) -> Option<u64> {
        let state = self.lock();
        state
            .uniform
            .map(|uniform| uniform.part_len * u64::try_from(index).unwrap_or(u64::MAX))
    }

    /// Segment `index`'s posted size once the run was measured uniformly: the last
    /// segment holds the rest of the file.
    pub(crate) fn size(&self, index: usize, claimed: u64) -> u64 {
        let state = self.lock();
        let uniform = state.uniform;
        drop(state);
        let Some(uniform) = uniform else {
            return claimed;
        };
        let offset = uniform.part_len * u64::try_from(index).unwrap_or(0);
        if index + 1 >= uniform.segments {
            uniform.file_size.saturating_sub(offset)
        } else {
            uniform.part_len
        }
    }

    /// The segment holding posted offset `offset` once the run was measured uniformly.
    pub(crate) fn locate(&self, offset: u64) -> Option<usize> {
        let state = self.lock();
        let uniform = state.uniform;
        drop(state);
        let uniform = uniform?;
        if uniform.part_len == 0 {
            return None;
        }
        Some(usize::try_from(offset / uniform.part_len).unwrap_or(usize::MAX))
    }

    /// The reader moved onto a good segment.
    pub(crate) fn good(&self) {
        let mut state = self.lock();
        state.in_a_row.clear();
        state.last_event = Some(Instant::now());
    }

    /// The reader moved onto the filled segment `index` of a file with segment `sizes`;
    /// fails once the file has more damage than playback should paper over. Recorded
    /// holes that `may_repair` are not counted until playback fills them.
    pub(crate) fn filled(
        &self,
        index: usize,
        sizes: impl FnOnce() -> Vec<u64>,
        may_repair: impl Fn(usize) -> bool,
    ) -> io::Result<()> {
        let mut state = self.lock();
        state.expire();
        let now = Instant::now();
        state.found.insert(index);
        state.last_event = Some(now);
        state
            .in_a_row
            .retain(|&at| now.duration_since(at) < IN_A_ROW_WINDOW);
        state.in_a_row.push(now);
        let limit = if state.budget {
            media::MAX_RUN
        } else {
            MAX_IN_A_ROW
        };
        let fills = state.in_a_row.len();
        if fills > limit {
            return Err(io::Error::other(format!(
                "{fills} unavailable segments in a row"
            )));
        }
        if state.budget {
            let (found, filled) = (&state.found, &state.filled);
            let damaged: Vec<usize> = state
                .known
                .iter()
                .filter(|&&i| found.contains(&i) || filled.contains(&i) || !may_repair(i))
                .chain(found)
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            drop(state);
            if let Err(exceeded) = media::within_caps(&damaged, &sizes()) {
                let reason = match exceeded {
                    Exceeded::First => "the first segment is unavailable".to_owned(),
                    Exceeded::Run(run) => format!("{run} unavailable segments in a row"),
                    Exceeded::Count => format!("{} segments unavailable", damaged.len()),
                    Exceeded::Bytes => "more than 2 % of the file is unavailable".to_owned(),
                };
                return Err(io::Error::other(reason));
            }
        }
        Ok(())
    }

    /// Whether to warn about this file now, and how many warnings were held back before it.
    pub(crate) fn log(&self) -> Option<u64> {
        let mut state = self.lock();
        let now = Instant::now();
        if state
            .logged
            .is_some_and(|at| now.duration_since(at) < LOG_EVERY)
        {
            state.suppressed += 1;
            return None;
        }
        state.logged = Some(now);
        Some(std::mem::take(&mut state.suppressed))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn expire(&mut self) {
        if self.last_event.is_some_and(|at| at.elapsed() >= EXPIRY) {
            self.found.clear();
            self.filled.clear();
            self.unresolved.clear();
            self.in_a_row.clear();
            self.last_event = None;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const SIZES: fn() -> Vec<u64> = || vec![10; 10_000];

    #[test]
    fn reopening_does_not_restore_a_provider_served_hole() {
        let gaps = Gaps::default();
        gaps.refresh([5].into(), false);
        gaps.served(5);
        assert!(!gaps.stale());
        gaps.refresh([5].into(), false);
        assert!(!gaps.is_hole(5));
    }

    #[tokio::test(start_paused = true)]
    async fn a_files_adoption_is_timed_once() {
        let gaps = Gaps::default();
        let lead = gaps.sweep(1).await;
        assert!(lead.is_some(), "the first read leads the sweep");
        tokio::time::advance(Duration::from_secs(2)).await;
        drop(lead);
        assert_eq!(gaps.take_adoption(), Some(Duration::from_secs(2)));
        // A later read (a seek that adopts again) neither restarts nor repeats it.
        drop(gaps.sweep(2).await);
        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(gaps.take_adoption(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_correct_prefix_does_not_end_the_adoption_timing() {
        let gaps = Gaps::default();
        drop(gaps.sweep(1).await);
        gaps.confirm();
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(gaps.take_adoption(), Some(Duration::from_secs(1)));
    }

    #[tokio::test(start_paused = true)]
    async fn reads_take_turns_and_a_stuck_sweep_is_not_waited_on_forever() {
        let gaps = Arc::new(Gaps::default());
        let lead = gaps.sweep(1).await;
        assert!(lead.is_some());
        let waiting = {
            let gaps = Arc::clone(&gaps);
            tokio::spawn(async move { gaps.sweep(2).await.is_some() })
        };
        tokio::task::yield_now().await;
        drop(lead);
        assert!(waiting.await.unwrap(), "the next read leads once it ends");
        // The new lead is held by nobody now; hold one and let a waiter time out.
        let held = gaps.sweep(3).await;
        assert!(held.is_some());
        let started = Instant::now();
        assert!(gaps.sweep(4).await.is_none());
        assert_eq!(started.elapsed(), SWEEP_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn pausing_the_checks_wakes_the_reads_waiting_on_a_sweep() {
        let gaps = Arc::new(Gaps::default());
        let lead = gaps.sweep(1).await;
        assert!(lead.is_some());
        let waiting = {
            let gaps = Arc::clone(&gaps);
            tokio::spawn(async move { gaps.sweep(9).await.is_none() })
        };
        tokio::task::yield_now().await;
        let started = Instant::now();
        assert!(!gaps.unresolved(2));
        assert!(!gaps.unresolved(3));
        assert!(gaps.unresolved(4), "the third stops the checks");
        assert!(waiting.await.unwrap(), "the wait ends, settled");
        assert!(started.elapsed() < SWEEP_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn an_adoption_wakes_the_reads_waiting_on_a_sweep() {
        let gaps = Arc::new(Gaps::default());
        let lead = gaps.sweep(1).await;
        assert!(lead.is_some());
        let waiting = {
            let gaps = Arc::clone(&gaps);
            tokio::spawn(async move { gaps.sweep(2).await.is_none() })
        };
        tokio::task::yield_now().await;
        let started = Instant::now();
        // Someone without the sweep (a hedge) measured the layout.
        assert!(gaps.adopt(1, &placement(2, 6, 1000, 1000, 6000, 2, true), 6));
        assert!(waiting.await.unwrap(), "the wait ends, settled");
        assert!(started.elapsed() < SWEEP_WAIT);
        assert!(gaps.take_adoption().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn fails_fills_in_a_row_until_a_good_read_or_expiry() {
        let gaps = Gaps::default();
        gaps.refresh(BTreeSet::new(), false);
        assert!(gaps.filled(5, SIZES, |_| false).is_ok());
        assert!(gaps.filled(9, SIZES, |_| false).is_ok());
        gaps.good();
        assert!(gaps.filled(20, SIZES, |_| false).is_ok());
        assert!(gaps.filled(21, SIZES, |_| false).is_ok());
        assert!(gaps.filled(22, SIZES, |_| false).is_err(), "third in a row");
        assert!(gaps.is_hole(22));

        tokio::time::advance(IN_A_ROW_WINDOW).await;
        assert!(
            gaps.filled(23, SIZES, |_| false).is_ok(),
            "older fills left the run"
        );
        tokio::time::advance(EXPIRY).await;
        assert!(gaps.stale());
        gaps.refresh(BTreeSet::new(), false);
        assert!(!gaps.is_hole(22), "found holes expire");
    }

    #[tokio::test(start_paused = true)]
    async fn stops_checking_a_layout_that_fits_nowhere_until_expiry() {
        let gaps = Gaps::default();
        assert!(gaps.validates(4));
        assert!(!gaps.unresolved(4));
        assert!(
            !gaps.validates(4),
            "a segment that fit nowhere is asked once"
        );
        assert!(gaps.validates(5));
        assert!(!gaps.unresolved(5));
        assert!(gaps.unresolved(9), "the third pauses the file");
        assert!(!gaps.validates(20));
        assert!(!gaps.unresolved(21), "pausing is reported once");

        tokio::time::advance(EXPIRY).await;
        assert!(gaps.validates(4), "checks resume once the file is idle");
    }

    #[tokio::test(start_paused = true)]
    async fn caps_damage_like_health_when_budgeted() {
        let gaps = Gaps::default();
        gaps.refresh((1..=63).map(|i| i * 10).collect(), true);
        assert!(
            gaps.filled(700, SIZES, |_| false).is_ok(),
            "64 holes are within the cap"
        );
        gaps.good();
        assert!(gaps.filled(710, SIZES, |_| false).is_err(), "65 are not");

        gaps.refresh(BTreeSet::new(), true);
        assert!(
            gaps.filled(0, SIZES, |_| false).is_err(),
            "the first segment"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn repairable_holes_count_only_once_playback_fills_them() {
        // 100 equal segments: three holes are 3 %, over the 2 % byte cap.
        let sizes = || vec![10; 100];
        let gaps = Gaps::default();
        gaps.refresh([5, 50, 70].into(), true);
        let repairable = |i| i == 50 || i == 70;
        assert!(gaps.filled(5, sizes, repairable).is_ok());
        gaps.good();
        assert!(gaps.filled(50, sizes, repairable).is_ok());
        gaps.good();
        assert!(
            gaps.filled(70, sizes, repairable).is_err(),
            "repairs that are not there count once filled"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_found_hole_metadata_records_and_then_clears_is_asked_about_again() {
        let gaps = Gaps::default();
        gaps.refresh(BTreeSet::new(), false);
        assert!(gaps.filled(5, SIZES, |_| false).is_ok());
        gaps.refresh([5].into(), false);
        assert!(gaps.is_hole(5));
        gaps.refresh(BTreeSet::new(), false);
        assert!(
            !gaps.is_hole(5),
            "providers are asked once health clears it"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_filled_repairable_hole_stays_counted_once_metadata_records_it() {
        let sizes = || vec![10; 100];
        let gaps = Gaps::default();
        gaps.refresh(BTreeSet::new(), true);
        assert!(gaps.filled(50, sizes, |_| true).is_ok());
        gaps.good();
        gaps.refresh([50, 70].into(), true);
        assert!(gaps.filled(5, sizes, |_| true).is_ok());
        gaps.good();
        assert!(
            gaps.filled(70, sizes, |_| true).is_err(),
            "the hole filled before the refresh still counts"
        );
    }

    pub(crate) fn placement(
        part: u32,
        total: u32,
        offset: u64,
        len: u64,
        file_size: u64,
        providers: u16,
        agree: bool,
    ) -> Placement {
        Placement {
            offset,
            len,
            decoded: Some(len),
            file_size,
            part: Some(part),
            total: Some(total),
            provider: 0,
            providers,
            agree,
        }
    }

    #[test]
    fn a_quorum_placement_heals_a_uniform_run() {
        let gaps = Gaps::default();
        // Ten segments claimed; part 3 is posted at 2000 with 1000 bytes, so the run is
        // uniform: part p at (p-1)*1000, ten parts, 10000 bytes in all.
        assert!(gaps.adopt(2, &placement(3, 10, 2000, 1000, 10_000, 2, true), 10));
        assert_eq!(gaps.posted_expect(2), Some(Expect::exact(2000, 1000)));
        assert_eq!(gaps.posted_expect(9), Some(Expect::exact(9000, 1000)));
        assert_eq!(gaps.start(5), Some(5000));
        assert_eq!(gaps.size(9, 1000), 1000);
        assert_eq!(gaps.posted_len(), Some(10_000));
        assert_eq!(gaps.locate(5500), Some(5));
    }

    #[test]
    fn a_placement_without_a_quorum_adopts_nothing() {
        let gaps = Gaps::default();
        for (providers, agree) in [(1, true), (2, false)] {
            assert!(!gaps.adopt(
                2,
                &placement(3, 10, 2000, 1000, 10_000, providers, agree),
                10
            ));
        }
        assert_eq!(gaps.posted(2), None);
        assert_eq!(gaps.start(2), None);
        assert_eq!(gaps.posted_len(), None);
    }

    #[test]
    fn a_non_tiling_placement_adopts_only_the_segment() {
        let gaps = Gaps::default();
        // Part 3 posted at 2004: not (p-1)*len, so only this segment's geometry is known.
        assert!(gaps.adopt(2, &placement(3, 10, 2004, 1000, 10_000, 2, true), 10));
        assert_eq!(gaps.posted(2), Some((2004, 1000)));
        assert_eq!(gaps.posted_expect(2), Some(Expect::exact(2004, 1000)));
        assert_eq!(gaps.start(2), None, "the run was not measured");
        assert_eq!(gaps.size(2, 999), 999, "the claimed size stands");
    }

    #[test]
    fn a_shared_geometry_cache_seeds_and_receives_a_quorum_measurement() {
        let cache = Arc::new(GeometryCache::new(Duration::from_secs(60)));
        let gaps = Gaps::default();
        gaps.share_geometry(&cache, "file-key");
        assert_eq!(gaps.start(5), None, "an empty cache seeds nothing");

        // A quorum measures a uniform run: written through to the shared cache.
        assert!(gaps.adopt(2, &placement(3, 10, 2000, 1000, 10_000, 2, true), 10));
        assert_eq!(
            cache.get("file-key"),
            Some(HealedGeometry {
                part_len: 1000,
                file_size: 10_000,
                segments: 10,
            })
        );

        // A fresh reader of the same file (a new adhoc item) starts healed.
        let next = Gaps::default();
        next.share_geometry(&cache, "file-key");
        assert_eq!(next.posted_expect(0), Some(Expect::exact(0, 1000)));
        assert_eq!(next.posted_expect(9), Some(Expect::exact(9000, 1000)));
        assert_eq!(next.posted_len(), Some(10_000));
        assert_eq!(next.start(5), Some(5000));
        assert_eq!(next.locate(5500), Some(5));

        // A placement without a quorum is not shared.
        let other = Gaps::default();
        other.share_geometry(&cache, "other-key");
        assert!(!other.adopt(2, &placement(3, 10, 2000, 1000, 10_000, 1, true), 10));
        assert_eq!(cache.get("other-key"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_same_version_refresh_keeps_repaired_holes_out() {
        let sizes = || vec![10; 100];
        let gaps = Gaps::default();
        gaps.refresh([0, 50].into(), true);
        gaps.repaired(0);
        // A second open of the same revision still reads both holes from metadata.
        gaps.refresh([0, 50].into(), true);
        assert!(!gaps.is_hole(0));
        assert!(gaps.filled(50, sizes, |_| false).is_ok());
    }
}
