//! The daily cleanup (import policy §8, §9, §10.4): forgets history past its configured
//! retention (30 days by default, forever when unset), deletes NZBs past their retention
//! window, reconciles with each Arr's library and removes handed-off STRM files no Arr
//! imported. Downloads always stay.

use std::sync::Arc;
use std::time::Duration;

use infinidysk_arr::Arr;
use infinidysk_db::{Db, now_ms};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;
use tracing::{info, warn};
use uuid::Uuid;

use crate::arr::Discovery;
use crate::handoff::Writer;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const RETRY: Duration = Duration::from_hours(1);
const REPEAT_RETRY: Duration = Duration::from_hours(4);
/// When the last full run finished, so a restart does not run it again early.
const LAST_KEY: &str = "cleanup.last_run";

/// Runs when due, then daily. `wake` (a retention change) deletes expired NZBs at once.
pub async fn run(
    db: Db,
    wake: Arc<Notify>,
    discovery: Arc<Discovery>,
    arrs: watch::Receiver<Vec<Arr>>,
    handoff: Arc<Writer>,
) {
    let mut last = match db.config().await {
        Ok(config) => config
            .iter()
            .find(|(k, _)| k == LAST_KEY)
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0),
        Err(error) => {
            warn!(reason = %error, "could not read when cleanup last ran");
            0
        }
    };
    // Retry failed reconciliations after one hour, then every four hours.
    let mut retry = Vec::new();
    // Requested runs outside the daily retry list cannot complete the backfill.
    let mut retry_asked: Vec<Uuid> = Vec::new();
    let mut retry_at = RetryClock::default();
    loop {
        let wait = last + DAY_MS - now_ms();
        if wait <= 0 {
            let writing = db.write_permit().await;
            daily(&db).await;
            drop(writing);
            let enabled = arrs.borrow().clone();
            // Takes a permit around each of its writes: an Arr can take long to answer.
            retry = discovery.reconcile(enabled).await;
            retry_asked.clear();
            retry_at.restart();
            let writing = db.write_permit().await;
            handoff.sweep(&db).await;
            drop(writing);
            last = now_ms();
            continue;
        }
        let now = Instant::now();
        retry_at.track(!retry.is_empty() || !retry_asked.is_empty(), now);
        let daily_at = now + Duration::from_millis(wait.cast_unsigned());
        let until = retry_at.0.map_or(daily_at, |at| at.min(daily_at));
        tokio::select! {
            () = tokio::time::sleep_until(until) => {
                if retry_at.due(Instant::now()) && last + DAY_MS > now_ms() {
                    let pick = |ids: &[Uuid]| -> Vec<Arr> {
                        arrs.borrow().iter().filter(|a| ids.contains(&a.id)).cloned().collect()
                    };
                    let due = pick(&retry);
                    let asked = pick(&retry_asked);
                    retry = discovery.reconcile(due).await;
                    retry_asked = discovery.reconcile_each(asked, &mut retry).await;
                    retry_at.retried(Instant::now());
                    // Retention expiry follows discovery.
                    let _writing = db.write_permit().await;
                    expire(&db).await;
                }
            }
            () = wake.notified() => {
                let _writing = db.write_permit().await;
                expire(&db).await;
            }
            asked = discovery.requested_reconciles() => {
                let due: Vec<Arr> = arrs
                    .borrow()
                    .iter()
                    .filter(|a| asked.contains(&a.id))
                    .cloned()
                    .collect();
                let failed = discovery.reconcile_each(due, &mut retry).await;
                retry_asked.retain(|id| !asked.contains(id));
                retry_asked.extend(failed.into_iter().filter(|id| !retry.contains(id)));
                // Aligned with discovery, so retention expiry follows it.
                let _writing = db.write_permit().await;
                expire(&db).await;
            }
        }
    }
}

/// The most rows of each kind the play cache keeps.
const PLAY_CACHE_ROWS: i64 = 4_096;

async fn daily(db: &Db) {
    forget_history(db).await;
    expire(db).await;
    let now = now_ms().to_string();
    if let Err(error) = db.write_config(&[(LAST_KEY, &now)], &[]).await {
        warn!(reason = %error, "could not record the cleanup run");
    }
}

/// Forgets finished jobs past `queue.history_retention_days`; kept history is left alone.
async fn forget_history(db: &Db) {
    let retention_ms = db.history_retention_ms();
    let Some(before) = history_cutoff(now_ms(), retention_ms) else {
        return;
    };
    match db.prune_history(before).await {
        Ok(0) => {}
        Ok(jobs) => info!(
            jobs,
            days = retention_ms.unwrap_or(0) / DAY_MS,
            "forgot history past its retention"
        ),
        Err(error) => warn!(reason = %error, "could not prune history"),
    }
}

/// The cutoff [`Db::prune_history`] takes, or `None` when history is kept forever.
fn history_cutoff(now: i64, retention_ms: Option<i64>) -> Option<i64> {
    retention_ms.map(|ms| now - ms)
}

async fn expire(db: &Db) {
    match db.delete_expired_nzbs().await {
        Ok(0) => {}
        Ok(n) => info!(nzbs = n, "deleted NZBs past their retention"),
        Err(error) => warn!(reason = %error, "could not delete expired NZBs"),
    }
    if let Err(error) = db.play_cache_prune(now_ms(), PLAY_CACHE_ROWS).await {
        warn!(reason = %error, "could not prune the play cache");
    }
}

/// Both retry lists share a deadline. Other wakes must not push it back.
#[derive(Default)]
struct RetryClock(Option<Instant>);

impl RetryClock {
    /// Start the first hour when retries appear. Keep the deadline until both lists clear.
    fn track(&mut self, pending: bool, now: Instant) {
        if !pending {
            self.0 = None;
        } else if self.0.is_none() {
            self.0 = Some(now + RETRY);
        }
    }

    /// The next loop clears this deadline if both retry lists are empty.
    fn retried(&mut self, now: Instant) {
        self.0 = Some(now + REPEAT_RETRY);
    }

    fn restart(&mut self) {
        self.0 = None;
    }

    fn due(&self, now: Instant) -> bool {
        self.0.is_some_and(|at| at <= now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_expiry_the_database_refuses_is_only_logged() {
        let path = std::env::temp_dir().join(format!(
            "infinidysk-expire-{}.sqlite",
            infinidysk_core::ItemId::new()
        ));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        db.close().await;
        expire(&db).await;
    }

    #[test]
    fn wakes_for_other_work_do_not_postpone_a_retry() {
        let start = Instant::now();
        let hour = Duration::from_hours(1);
        let mut clock = RetryClock::default();
        clock.track(true, start);
        clock.track(true, start + hour / 2);
        assert!(!clock.due(start + hour - Duration::from_secs(1)));
        assert!(clock.due(start + hour));

        let finished = start + hour + Duration::from_mins(10);
        clock.retried(finished);
        clock.track(true, finished + hour);
        assert!(!clock.due(finished + 4 * hour - Duration::from_secs(1)));
        assert!(clock.due(finished + 4 * hour));

        clock.track(false, finished + 4 * hour);
        assert!(!clock.due(finished + 5 * hour));
        clock.track(true, finished + 5 * hour);
        assert!(clock.due(finished + 6 * hour));

        clock.retried(finished + 6 * hour);
        clock.restart();
        clock.track(true, finished + 7 * hour);
        assert!(clock.due(finished + 8 * hour));
    }

    #[test]
    fn the_history_cutoff_follows_the_retention_or_is_skipped() {
        let now = 1_000 * DAY_MS;
        assert_eq!(
            history_cutoff(now, Some(30 * DAY_MS)),
            Some(now - 30 * DAY_MS),
            "an entry exactly 30 days old is past the cutoff"
        );
        assert_eq!(
            history_cutoff(now, Some(30 * DAY_MS - 1)),
            Some(now - 30 * DAY_MS + 1),
            "one day less keeps a little more"
        );
        assert_eq!(history_cutoff(now, Some(1)), Some(now - 1));
        assert_eq!(
            history_cutoff(now, None),
            None,
            "kept history is never pruned"
        );
    }
}
