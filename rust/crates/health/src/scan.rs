//! A manual, cancellable availability pass over the whole library, chunked per item
//! batch like the scheduled checks, reusing [`super::availability`]'s STAT plus body
//! spot checks per file.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use infinidysk_core::ItemId;
use infinidysk_db::{HealthResult, HealthState, HealthStatus, Item, Recheck, Repair, now_ms};
use tokio_util::sync::CancellationToken;

use super::availability::{Availability, AvailabilityOptions, AvailabilityProgress, Evidence};
use super::{
    Error, HEALTHY, Health, INCONCLUSIVE, INCONCLUSIVE_RECHECK_MS, SUSPECT_RECHECK_MS, UNHEALTHY,
    cadence,
};

/// Files per listing batch of a library-wide scan.
const BATCH: i64 = 500;
/// Article concurrency of one scanned file; clamped to the provider headroom inside.
const SCAN_CONCURRENCY: usize = 64;
const SCAN_MEMORY_BYTES: usize = 256_000_000;
const SCAN_TRANSFER_BYTES: u64 = 100_000_000_000;
/// How often a scan waiting out playback re-checks whether playback ended.
const PLAYBACK_POLL: Duration = Duration::from_millis(100);

const SCAN_AVAILABLE: &str = "Library scan: articles are available. Body spot checks passed; full byte integrity was not checked.";

/// Live progress of a library-wide availability scan.
#[derive(Default)]
pub struct ScanProgress {
    pub items_total: AtomicU64,
    pub items_done: AtomicU64,
    pub articles_checked: AtomicU64,
    pub body_bytes: AtomicU64,
}

impl ScanProgress {
    pub fn items_total(&self) -> u64 {
        self.items_total.load(Ordering::Relaxed)
    }
    pub fn items_done(&self) -> u64 {
        self.items_done.load(Ordering::Relaxed)
    }
    pub fn articles_checked(&self) -> u64 {
        self.articles_checked.load(Ordering::Relaxed)
    }
    pub fn body_bytes(&self) -> u64 {
        self.body_bytes.load(Ordering::Relaxed)
    }
}

/// Per-result counts of a scan, finished or cancelled partway.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanSummary {
    pub available: u64,
    pub damaged: u64,
    pub inconclusive: u64,
    /// Files whose source changed mid-scan; the repair flow owns them.
    pub skipped: u64,
}

/// How a library-wide scan ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanOutcome {
    Finished(ScanSummary),
    Cancelled(ScanSummary),
}

impl Health {
    /// Runs an availability pass over every library file with stored metadata, in id
    /// order, recording each result in the health history like a routine check and
    /// updating the file's state unless a repair owns it. `cancel` stops the scan
    /// between and inside file checks; playback only pauses a file's check, which
    /// resumes once playback ends without counting as a failed attempt. Call as
    /// top-level work, without holding a database write permit.
    pub async fn scan_library(
        &self,
        cancel: &CancellationToken,
        progress: &ScanProgress,
    ) -> Result<ScanOutcome, Error> {
        progress
            .items_total
            .store(self.db.scannable_count().await?, Ordering::Relaxed);
        let evidence = Arc::new(Evidence::default());
        let mut summary = ScanSummary::default();
        let mut after = ItemId::ROOT;
        loop {
            if cancel.is_cancelled() {
                return Ok(ScanOutcome::Cancelled(summary));
            }
            let batch = self.db.scannable_files(after, BATCH).await?;
            if batch.is_empty() {
                break;
            }
            for item in batch {
                after = item.id;
                if !self
                    .scan_item(&item, cancel, &evidence, progress, &mut summary)
                    .await?
                {
                    return Ok(ScanOutcome::Cancelled(summary));
                }
                progress.items_done.fetch_add(1, Ordering::Release);
            }
        }
        Ok(ScanOutcome::Finished(summary))
    }

    /// Checks one file and records the outcome; `false` when the scan was cancelled.
    async fn scan_item(
        &self,
        item: &Item,
        cancel: &CancellationToken,
        evidence: &Arc<Evidence>,
        progress: &ScanProgress,
        summary: &mut ScanSummary,
    ) -> Result<bool, Error> {
        let item_progress = Arc::new(AvailabilityProgress::default());
        let options = AvailabilityOptions {
            concurrency: SCAN_CONCURRENCY,
            memory_bytes: SCAN_MEMORY_BYTES,
            decoded_bytes: SCAN_TRANSFER_BYTES,
            evidence: Some(Arc::clone(evidence)),
            progress: Arc::clone(&item_progress),
        };
        let result = loop {
            if cancel.is_cancelled() {
                return Ok(false);
            }
            match self
                .check_availability(item.id, cancel, options.clone())
                .await?
            {
                // Playback has priority; resume this file once it ends. The
                // interrupted check counts as no attempt.
                Availability::Yielded => self.wait_for_playback(cancel).await,
                Availability::Cancelled => return Ok(false),
                other => break other,
            }
        };
        progress.articles_checked.fetch_add(
            item_progress.checked.load(Ordering::Relaxed),
            Ordering::Release,
        );
        progress.body_bytes.fetch_add(
            item_progress.body_bytes.load(Ordering::Relaxed),
            Ordering::Release,
        );
        let now = now_ms();
        match result {
            Availability::Available { .. } => {
                summary.available += 1;
                self.count(HEALTHY);
                self.record(item, HealthResult::Healthy, Repair::None, SCAN_AVAILABLE)
                    .await?;
                let posted = item.release_date.unwrap_or(item.created_at);
                self.scan_state(item, |status| HealthStatus {
                    state: HealthState::Healthy,
                    last_check: Some(now),
                    next_check: Some(cadence(posted, now)),
                    ..status
                })
                .await?;
            }
            Availability::Damaged { missing, corrupt } => {
                summary.damaged += 1;
                self.count(UNHEALTHY);
                let message = format!(
                    "Library scan found {missing} missing and {corrupt} corrupt articles; re-checking in 15 minutes"
                );
                self.record(item, HealthResult::Missing, Repair::None, &message)
                    .await?;
                self.scan_state(item, |status| HealthStatus {
                    state: HealthState::Suspect,
                    last_check: Some(now),
                    next_check: Some(now + SUSPECT_RECHECK_MS),
                    suspect_since: Some(now),
                    ..status
                })
                .await?;
            }
            Availability::Source(error) => {
                summary.inconclusive += 1;
                self.count(INCONCLUSIVE);
                self.record(
                    item,
                    HealthResult::Inconclusive,
                    Repair::None,
                    &error.to_string(),
                )
                .await?;
                self.scan_state(item, |status| HealthStatus {
                    last_check: Some(now),
                    next_check: Some(now + INCONCLUSIVE_RECHECK_MS),
                    ..status
                })
                .await?;
            }
            Availability::Unavailable(reason) => {
                summary.inconclusive += 1;
                self.count(INCONCLUSIVE);
                self.record(item, HealthResult::Inconclusive, Repair::None, reason)
                    .await?;
            }
            Availability::Changed => {
                summary.skipped += 1;
            }
            Availability::Cancelled | Availability::Yielded => return Ok(false),
        }
        Ok(true)
    }

    /// Applies `update` to the file's health state unless a repair owns it, under a
    /// write permit taken only for the write.
    async fn scan_state(
        &self,
        item: &Item,
        update: impl FnOnce(HealthStatus) -> HealthStatus,
    ) -> Result<(), Error> {
        let _writing = self.db.write_permit().await;
        let Some((_, status)) = self.db.health(item.id).await? else {
            return Ok(());
        };
        if matches!(status.state, HealthState::Repairing | HealthState::Hidden) {
            return Ok(());
        }
        self.db
            .set_health(item.id, &update(status), Recheck::None)
            .await?;
        Ok(())
    }

    /// Waits until playback ends or the scan is cancelled.
    async fn wait_for_playback(&self, cancel: &CancellationToken) {
        loop {
            if !self.playback_active() {
                return;
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(PLAYBACK_POLL) => {}
            }
        }
    }
}
