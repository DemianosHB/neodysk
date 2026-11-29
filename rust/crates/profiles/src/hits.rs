//! Per-indexer API-hit tracking, ported from `backend/Services/IndexerHitTracker.cs`
//! (v1 fork) with NZBHydra2-style windows: a fixed daily reset hour (UTC) or a rolling
//! 24-hour window when no reset hour is set.
//!
//! Persistence (#63): with a database installed ([`HitTracker::set_db`]), every record is
//! also written to `indexer_api_hits` (migration 0020, v1 `IndexerApiHits`) and
//! [`HitTracker::hydrate`] reloads the last 48 h after a restart. Pruning stays
//! deterministic every 20th record (v1 prunes with 5% probability per record) and covers
//! the stored rows too; history is retained for 48h, the same safety buffer as v1.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use infinidysk_db::Db;
use jiff::{SignedDuration, Span, Timestamp};
use tokio::sync::Mutex;

/// v1 `IndexerApiHit.HitType` (Search = 0, Download = 1 in the persisted table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i16)]
pub enum HitType {
    Search = 0,
    Download = 1,
}

/// Decodes a persisted `hit_type` column value.
fn hit_type_from(v: i16) -> HitType {
    match v {
        0 => HitType::Search,
        _ => HitType::Download,
    }
}

/// v1 `HitCheckResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitCheck {
    pub allowed: bool,
    pub current_count: i64,
    pub limit: i64,
    pub reset_at: Timestamp,
}

/// One indexer's limits for [`HitTracker::get_usage`] (v1's anonymous tuple).
#[derive(Debug, Clone)]
pub struct UsageQuery {
    pub name: String,
    pub hit_limit: Option<i64>,
    pub download_limit: Option<i64>,
    pub reset_hour_utc: Option<i32>,
}

/// v1 `UsageSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSnapshot {
    pub indexer_name: String,
    pub api_hits: i64,
    pub api_hit_limit: Option<i64>,
    pub download_hits: i64,
    pub download_hit_limit: Option<i64>,
    pub reset_at: Timestamp,
}

/// Keep at most this much history (longest enforced window is 24h; 48h is the v1 buffer).
const RETAIN_FOR: SignedDuration = SignedDuration::from_hours(48);
/// Deterministic stand-in for v1's 5% probabilistic prune.
const PRUNE_EVERY: u64 = 20;

#[derive(Debug, Default)]
struct Inner {
    hits: HashMap<(String, HitType), Vec<Timestamp>>,
    records: u64,
}

#[derive(Debug, Default)]
pub struct HitTracker {
    inner: Mutex<Inner>,
    /// Persisted store for the hits (#63); `None` keeps them in memory only (tests).
    db: RwLock<Option<Db>>,
}

impl HitTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the database handle: `record` then also persists each hit and `hydrate`
    /// reloads them after a restart (#63).
    pub fn set_db(&self, db: Db) {
        *self.db.write().unwrap_or_else(PoisonError::into_inner) = Some(db);
    }

    fn db(&self) -> Option<Db> {
        self.db
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Loads the hits persisted within the retention window into memory (v1 restart
    /// hydration, #63). Returns how many rows were loaded, 0 without a database; a failed
    /// load is logged and yields 0, the tracker still works in memory.
    pub async fn hydrate(&self) -> usize {
        let Some(db) = self.db() else { return 0 };
        let since = (Timestamp::now() - RETAIN_FOR).as_millisecond();
        let rows = match db.api_hits_since(since).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(reason = %e, "could not load persisted indexer API hits");
                return 0;
            }
        };
        let loaded = rows.len();
        let mut inner = self.inner.lock().await;
        for row in rows {
            inner
                .hits
                .entry((row.indexer_name, hit_type_from(row.hit_type)))
                .or_default()
                .push(
                    Timestamp::from_millisecond(row.accessed_at)
                        .unwrap_or_else(|_| Timestamp::now()),
                );
        }
        inner.records = u64::try_from(loaded).unwrap_or(u64::MAX);
        loaded
    }

    /// v1 `ComputeWindow`: fixed daily reset hour (UTC) when given, else rolling 24h.
    #[must_use]
    pub fn compute_window(now: Timestamp, reset_hour_utc: Option<i32>) -> (Timestamp, Timestamp) {
        match reset_hour_utc {
            Some(hour) if (0..=23).contains(&hour) => {
                let secs = now.as_second();
                let day_start = now - SignedDuration::from_secs(secs.rem_euclid(86_400));
                let today_at_hour = day_start + SignedDuration::from_secs(i64::from(hour) * 3_600);
                let window_start = if today_at_hour <= now {
                    today_at_hour
                } else {
                    today_at_hour - SignedDuration::from_secs(86_400)
                };
                let next_reset = window_start + SignedDuration::from_secs(86_400);
                (window_start, next_reset)
            }
            _ => (now - Span::new().hours(24), now + Span::new().hours(24)),
        }
    }

    /// v1 `CheckAsync`: `None` when no limit is configured (always allowed).
    pub async fn check(
        &self,
        indexer_name: &str,
        hit_type: HitType,
        limit: Option<i64>,
        reset_hour_utc: Option<i32>,
        now: Timestamp,
    ) -> Option<HitCheck> {
        let limit = limit?;
        if limit <= 0 {
            return None;
        }
        let (window_start, next_reset_at) = Self::compute_window(now, reset_hour_utc);
        let count = {
            let inner = self.inner.lock().await;
            inner
                .hits
                .get(&(indexer_name.to_owned(), hit_type))
                .map_or(0, |v| {
                    i64::try_from(v.iter().filter(|t| **t >= window_start).count())
                        .unwrap_or(i64::MAX)
                })
        };
        Some(HitCheck {
            allowed: count < limit,
            current_count: count,
            limit,
            reset_at: next_reset_at,
        })
    }

    /// v1 `RecordAsync`: in-memory always; with a database installed (#63) also persisted
    /// to `indexer_api_hits`, best-effort — a failed write is logged and only loses the
    /// count across a restart. Prunes memory and, every 20th record, the stored rows.
    pub async fn record(&self, indexer_name: &str, hit_type: HitType, now: Timestamp) {
        let prune = {
            let mut inner = self.inner.lock().await;
            inner
                .hits
                .entry((indexer_name.to_owned(), hit_type))
                .or_default()
                .push(now);
            inner.records += 1;
            let prune = inner.records % PRUNE_EVERY == 0;
            if prune {
                let cutoff = now - RETAIN_FOR;
                for v in inner.hits.values_mut() {
                    v.retain(|t| *t >= cutoff);
                }
                inner.hits.retain(|_, v| !v.is_empty());
            }
            prune
        };
        if let Some(db) = self.db() {
            if let Err(e) = db
                .record_api_hit(indexer_name, hit_type as i16, now.as_millisecond())
                .await
            {
                tracing::warn!(
                    reason = %e,
                    "could not persist the indexer API hit; its count resets on restart"
                );
            }
            if prune
                && let Err(e) = db
                    .prune_api_hits_before((now - RETAIN_FOR).as_millisecond())
                    .await
            {
                tracing::warn!(reason = %e, "could not prune persisted indexer API hits");
            }
        }
    }

    /// v1 `GetUsageAsync`: one snapshot per requested indexer for the current window.
    pub async fn get_usage(&self, indexers: &[UsageQuery], now: Timestamp) -> Vec<UsageSnapshot> {
        let inner = self.inner.lock().await;
        indexers
            .iter()
            .map(|q| {
                let (window_start, next_reset_at) = Self::compute_window(now, q.reset_hour_utc);
                let count = |t: HitType| {
                    inner.hits.get(&(q.name.clone(), t)).map_or(0, |v| {
                        i64::try_from(v.iter().filter(|ts| **ts >= window_start).count())
                            .unwrap_or(i64::MAX)
                    })
                };
                UsageSnapshot {
                    indexer_name: q.name.clone(),
                    api_hits: count(HitType::Search),
                    api_hit_limit: q.hit_limit.filter(|l| *l > 0),
                    download_hits: count(HitType::Download),
                    download_hit_limit: q.download_limit.filter(|l| *l > 0),
                    reset_at: next_reset_at,
                }
            })
            .collect()
    }

    /// v1 `FormatSkipReason`.
    #[must_use]
    pub fn format_skip_reason(check: &HitCheck, hit_type: HitType, now: Timestamp) -> String {
        let type_label = match hit_type {
            HitType::Search => "API hit",
            HitType::Download => "download",
        };
        let remaining = check.reset_at - now;
        let total_secs = remaining.as_secs();
        let human = if total_secs >= 3_600 {
            let h = total_secs / 3_600;
            let m = (total_secs % 3_600) / 60;
            format!("{h}h {m}m")
        } else {
            let m = total_secs / 60;
            format!("{}m", m.max(1))
        };
        format!(
            "{type_label} limit reached ({}/{}, resets in {human})",
            check.current_count, check.limit
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().expect("timestamp")
    }

    #[test]
    fn window_rolling_24h_without_reset_hour() {
        let now = ts("2026-01-10T12:00:00Z");
        let (start, reset) = HitTracker::compute_window(now, None);
        assert_eq!(start, ts("2026-01-09T12:00:00Z"));
        assert_eq!(reset, ts("2026-01-11T12:00:00Z"));
    }

    #[test]
    fn window_fixed_hour_today_and_yesterday() {
        let now = ts("2026-01-10T12:00:00Z");
        let (start, reset) = HitTracker::compute_window(now, Some(6));
        assert_eq!(start, ts("2026-01-10T06:00:00Z"));
        assert_eq!(reset, ts("2026-01-11T06:00:00Z"));
        // Before the reset hour: the window started yesterday.
        let early = ts("2026-01-10T03:00:00Z");
        let (start, reset) = HitTracker::compute_window(early, Some(6));
        assert_eq!(start, ts("2026-01-09T06:00:00Z"));
        assert_eq!(reset, ts("2026-01-10T06:00:00Z"));
        // Out-of-range hours fall back to rolling 24h.
        let (start, _) = HitTracker::compute_window(now, Some(24));
        assert_eq!(start, ts("2026-01-09T12:00:00Z"));
    }

    #[tokio::test]
    async fn check_and_record_enforce_the_limit_within_the_window() {
        let tracker = HitTracker::new();
        let now = ts("2026-01-10T12:00:00Z");
        assert!(
            tracker
                .check("a", HitType::Search, None, None, now)
                .await
                .is_none()
        );
        assert!(
            tracker
                .check("a", HitType::Search, Some(0), None, now)
                .await
                .is_none()
        );

        tracker.record("a", HitType::Search, now).await;
        let c = tracker
            .check("a", HitType::Search, Some(2), None, now)
            .await
            .expect("check");
        assert!(c.allowed);
        assert_eq!(c.current_count, 1);
        tracker.record("a", HitType::Search, now).await;
        let c = tracker
            .check("a", HitType::Search, Some(2), None, now)
            .await
            .expect("check");
        assert!(!c.allowed);
        assert_eq!(c.current_count, 2);
        // Hits outside the window do not count.
        let c = tracker
            .check(
                "a",
                HitType::Search,
                Some(2),
                None,
                now + Span::new().hours(25),
            )
            .await
            .expect("check");
        assert!(c.allowed);
        assert_eq!(c.current_count, 0);
        // Download hits are tracked separately: the two search hits do not count here.
        let d = tracker
            .check("a", HitType::Download, Some(1), None, now)
            .await
            .expect("check");
        assert_eq!(d.current_count, 0);
        assert!(d.allowed);
    }

    #[tokio::test]
    async fn record_prunes_old_history() {
        let tracker = HitTracker::new();
        let now = ts("2026-01-10T12:00:00Z");
        let old = now - Span::new().hours(72);
        for _ in 0..20 {
            tracker.record("a", HitType::Search, old).await;
        }
        let usage = tracker
            .get_usage(
                &[UsageQuery {
                    name: "a".to_owned(),
                    hit_limit: None,
                    download_limit: None,
                    reset_hour_utc: None,
                }],
                now,
            )
            .await;
        assert_eq!(usage[0].api_hits, 0);
    }

    #[tokio::test]
    async fn usage_snapshots_report_both_types() {
        let tracker = HitTracker::new();
        let now = ts("2026-01-10T12:00:00Z");
        tracker.record("a", HitType::Search, now).await;
        tracker.record("a", HitType::Search, now).await;
        tracker.record("a", HitType::Download, now).await;
        let usage = tracker
            .get_usage(
                &[UsageQuery {
                    name: "a".to_owned(),
                    hit_limit: Some(5),
                    download_limit: Some(1),
                    reset_hour_utc: Some(6),
                }],
                now,
            )
            .await;
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].api_hits, 2);
        assert_eq!(usage[0].api_hit_limit, Some(5));
        assert_eq!(usage[0].download_hits, 1);
        assert_eq!(usage[0].download_hit_limit, Some(1));
    }

    #[test]
    fn format_skip_reason_humanises_the_reset() {
        let now = ts("2026-01-10T12:00:00Z");
        let check = HitCheck {
            allowed: false,
            current_count: 5,
            limit: 5,
            reset_at: now + Span::new().hours(2).minutes(30),
        };
        assert_eq!(
            HitTracker::format_skip_reason(&check, HitType::Search, now),
            "API hit limit reached (5/5, resets in 2h 30m)"
        );
        let check = HitCheck {
            allowed: false,
            current_count: 1,
            limit: 1,
            reset_at: now + Span::new().minutes(10),
        };
        assert_eq!(
            HitTracker::format_skip_reason(&check, HitType::Download, now),
            "download limit reached (1/1, resets in 10m)"
        );
    }

    #[tokio::test]
    async fn hits_survive_a_restart_through_the_database() {
        let path =
            std::env::temp_dir().join(format!("infinidysk-hits-{}.sqlite", uuid::Uuid::new_v4()));
        let url = format!("sqlite:{}", path.display());
        let now = Timestamp::now();
        let db = infinidysk_db::Db::connect(&url).await.expect("connect");
        let tracker = HitTracker::new();
        tracker.set_db(db.clone());
        tracker.record("a", HitType::Search, now).await;
        tracker.record("a", HitType::Download, now).await;
        drop(tracker);
        drop(db);
        // "Restart": a fresh tracker over the same database file hydrates the hits (#63).
        let db = infinidysk_db::Db::connect(&url).await.expect("reconnect");
        let tracker = HitTracker::new();
        tracker.set_db(db);
        assert_eq!(tracker.hydrate().await, 2);
        let usage = tracker
            .get_usage(
                &[UsageQuery {
                    name: "a".to_owned(),
                    hit_limit: Some(10),
                    download_limit: Some(5),
                    reset_hour_utc: None,
                }],
                Timestamp::now(),
            )
            .await;
        assert_eq!(usage[0].api_hits, 1);
        assert_eq!(usage[0].download_hits, 1);
        // The limit check sees the hydrated count, so enforcement survives too.
        let c = tracker
            .check("a", HitType::Search, Some(1), None, Timestamp::now())
            .await
            .expect("check");
        assert!(!c.allowed);
        assert_eq!(c.current_count, 1);
    }
}
