//! Mid-stream release failover (#61): when the release a running stream reads fails at
//! every provider, switch the open reader to the next candidate of the same play content
//! group without restarting playback.
//!
//! Decided rule (PORTING.md, "Failover rule"): read-ahead PAR2 repair runs first;
//! failover engages only when the repair did not resolve the failure (repair-first,
//! failover-second). Concretely: faults alone never trigger a swap while a PAR2 repair
//! for the file is pending; a swap engages once faults continue after a finished repair,
//! when the repair ended unrepairable, or when no repair can run (experiment off / no job).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use infinidysk_core::ItemId;
use infinidysk_db::{Db, now_ms, repair::Owner};
use infinidysk_vfs::Vfs;
use tokio_util::sync::CancellationToken;

use crate::play::{self, Play};

/// Distinct faulted segments that mark a release as failing at every provider. One bad
/// segment is repair territory, not a failover.
const FAULT_MIN_SEGMENTS: usize = 2;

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
}

/// Watches playback damage reports and swaps a failing release mid-stream.
pub struct Failover {
    play: Arc<Play>,
    vfs: Arc<Vfs>,
    db: Db,
    items: Mutex<HashMap<ItemId, ItemState>>,
}

pub fn build(play: Arc<Play>, vfs: Arc<Vfs>, db: Db) -> Arc<Failover> {
    Arc::new(Failover {
        play,
        vfs,
        db,
        items: Mutex::new(HashMap::new()),
    })
}

impl Failover {
    /// Records playback damage for `item`; cheap on the hot path, the decision runs
    /// in a spawned task once enough segments faulted.
    pub fn observe(self: &Arc<Self>, item: ItemId, missing: &[usize], corrupt: &[usize]) {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let now = now_ms();
        let state = items.entry(item).or_insert_with(|| ItemState {
            faults: BTreeSet::new(),
            first_fault_at: now,
            last_fault_at: now,
            tried: HashSet::new(),
            engaged: false,
        });
        state.last_fault_at = now;
        state.faults.extend(missing.iter().chain(corrupt).copied());
        if state.engaged || state.faults.len() < FAULT_MIN_SEGMENTS {
            return;
        }
        state.engaged = true;
        drop(items);
        let this = Arc::clone(self);
        tokio::spawn(async move { this.decide(item).await });
    }

    /// Repair-first gate, then swap to the next candidate mid-stream.
    async fn decide(self: &Arc<Self>, item: ItemId) {
        // Only a file someone is actually streaming can fail over mid-stream.
        if !self.vfs.sessions().open().iter().any(|s| s.item == item) {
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
        self.swap(item).await;
    }

    /// Commits the next candidate of the item's play content group and swaps the open
    /// reader to it.
    async fn swap(self: &Arc<Self>, item: ItemId) {
        let Ok(Some(job)) = self.db.item_job(item).await else {
            return;
        };
        let Ok(Some(link)) = self.db.queue_play_link(job).await else {
            return;
        };
        let Some(entry) = self
            .play
            .search
            .service
            .cache()
            .get_by_content_group(&link.content_group_key)
        else {
            return;
        };
        let settings = self.play.config.read().await.settings().clone();
        // The dead release must not be picked again, now or on the next click.
        self.play
            .preflight
            .negative
            .mark_file_name_broken(&link.file_name);
        // The candidate the running job was committed for.
        let current = entry
            .candidates
            .iter()
            .find(|c| crate::search::to_nzb_file_name(&c.title) == link.file_name)
            .map(|c| c.nzb_url.clone())
            .unwrap_or_default();
        let tried = {
            let items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            items
                .get(&item)
                .map(|s| s.tried.clone())
                .unwrap_or_default()
        };
        let deadline = Instant::now()
            + std::time::Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
        let ct = CancellationToken::new();
        let Some((_nzo, next)) = play::commit_fallback(
            &self.play, &entry, &current, &tried, &settings, deadline, &ct,
        )
        .await
        else {
            tracing::warn!(item = %item, reason = "no fallback candidate could be committed", "mid-stream release failover gave up");
            return;
        };
        // Record the attempt so a failure of the new release picks the next candidate.
        {
            let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
            let state = items.entry(item).or_insert_with(|| ItemState {
                faults: BTreeSet::new(),
                first_fault_at: now_ms(),
                last_fault_at: now_ms(),
                tried: HashSet::new(),
                engaged: false,
            });
            state.tried.insert(current);
            let tried = state.tried.clone();
            items.entry(next.id).or_insert_with(|| ItemState {
                faults: BTreeSet::new(),
                first_fault_at: now_ms(),
                last_fault_at: now_ms(),
                tried,
                engaged: false,
            });
        }
        if self.vfs.failover_to(item, next.id) {
            tracing::info!(item = %item, next = %next.id, "switched the running stream to another release");
        }
    }
}
