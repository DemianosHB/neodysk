use std::io;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::{SAMPLE_EVERY, now_ms};

const IDLE_FOR: Duration = Duration::from_mins(2);
/// Only call `malloc_trim(0)` when allocator overhead `(RssAnon + VmSwap) - in_use` is at
/// least 64 MB, avoiding unnecessary trims and post-trim page faults on already-clean heaps.
pub(super) const TRIM_OVERHEAD_THRESHOLD: u64 = 64_000_000;
/// Minimum interval between trims when un-trimmable overhead remains above the threshold.
const TRIM_COOLDOWN: Duration = Duration::from_mins(10);

/// Outcome of one idle allocator trim, kept in recent history for support packs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct TrimRecord {
    /// Unix milliseconds when the trim finished.
    pub(super) at: i64,
    pub(super) released: bool,
    pub(super) rss_before_bytes: Option<u64>,
    pub(super) rss_after_bytes: Option<u64>,
    pub(super) rss_drop_bytes: Option<u64>,
    pub(super) elapsed_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReleaseOutcome {
    Trimmed(TrimRecord),
    SkippedBelowThreshold,
    Aborted,
}

pub(super) async fn release(
    sampled_at: Instant,
    cancel: CancellationToken,
    min_overhead_bytes: u64,
) -> ReleaseOutcome {
    tokio::task::spawn_blocking(move || {
        release_with(
            sampled_at,
            &cancel,
            min_overhead_bytes,
            || std::fs::read_to_string("/proc/self/status"),
            || infinidysk_allocator::stats().map(|s| s.in_use_bytes),
            infinidysk_allocator::trim,
        )
    })
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(reason = %error, "idle memory trim did not finish");
        ReleaseOutcome::Aborted
    })
}

fn release_with(
    sampled_at: Instant,
    cancel: &CancellationToken,
    min_overhead_bytes: u64,
    mut read_status: impl FnMut() -> io::Result<String>,
    read_in_use: impl FnOnce() -> Option<u64>,
    run_trim: impl FnOnce() -> bool,
) -> ReleaseOutcome {
    let status_before = read_status();
    if cancel.is_cancelled() || sampled_at.elapsed() >= SAMPLE_EVERY {
        return ReleaseOutcome::Aborted;
    }
    let before = status_before.as_deref().map_or_else(
        |e| Err(io::Error::new(e.kind(), e.to_string())),
        parse_rss_bytes,
    );
    if min_overhead_bytes > 0 {
        let overhead = status_before.ok().as_deref().and_then(|status| {
            let anon = super::kb_field(status, "RssAnon")?;
            let swap = super::kb_field(status, "VmSwap").unwrap_or(0);
            let in_use = read_in_use()?;
            Some(anon.saturating_add(swap).saturating_sub(in_use))
        });
        if overhead.is_none_or(|bytes| bytes < min_overhead_bytes) {
            // Recheck freshness first: `mallinfo2` locks arenas, so a probe that went stale
            // while waiting is not a measured "below threshold" and must not start the
            // cooldown. Playback or shutdown that started meanwhile aborts the trim instead.
            if cancel.is_cancelled() || sampled_at.elapsed() >= SAMPLE_EVERY {
                return ReleaseOutcome::Aborted;
            }
            return ReleaseOutcome::SkippedBelowThreshold;
        }
        // Same recheck after `mallinfo2` before `malloc_trim(0)` runs.
        if cancel.is_cancelled() || sampled_at.elapsed() >= SAMPLE_EVERY {
            return ReleaseOutcome::Aborted;
        }
    }
    let start = Instant::now();
    let released = run_trim();
    let elapsed_ms = super::ms(start.elapsed());
    let after = read_status().and_then(|status| parse_rss_bytes(&status));
    let rss_before_bytes = before.as_ref().ok().copied();
    let rss_after_bytes = after.as_ref().ok().copied();
    let rss_drop_bytes = rss_before_bytes
        .zip(rss_after_bytes)
        .map(|(b, a)| b.saturating_sub(a));
    log_trim(released, elapsed_ms, before, after);
    ReleaseOutcome::Trimmed(TrimRecord {
        at: now_ms(),
        released,
        rss_before_bytes,
        rss_after_bytes,
        rss_drop_bytes,
        elapsed_ms,
    })
}

fn parse_rss_bytes(status: &str) -> io::Result<u64> {
    super::kb_field(status, "VmRSS")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing or invalid VmRSS"))
}

/// Routine, so `debug`: a trim runs every few minutes on an idle server, and support packs keep the recent ones.
/// A failed read stays at `info`: the kept trim only lacks its sizes then, and nothing else tells why.
fn log_trim(released: bool, elapsed_ms: u64, before: io::Result<u64>, after: io::Result<u64>) {
    #[allow(clippy::cast_precision_loss)]
    // A process's RSS is below the exact integer limit of f64.
    let mb = |bytes: u64| bytes as f64 / 1_000_000.0;
    match (before, after) {
        (Ok(before), Ok(after)) => tracing::debug!(
            released,
            rss_drop_mb = mb(before.saturating_sub(after)),
            rss_before_mb = mb(before),
            rss_after_mb = mb(after),
            elapsed_ms,
            "idle memory trim"
        ),
        (Err(error), _) | (_, Err(error)) => {
            tracing::info!(released, elapsed_ms, rss_error = %error, "idle memory trim");
        }
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Disarmed,
    AfterWork,
    Quiet {
        since: Instant,
        last: Instant,
    },
}

#[derive(Default)]
pub(super) struct IdleTrim {
    phase: Phase,
    last_trim: Option<Instant>,
}

impl IdleTrim {
    pub(super) fn mark_trimmed(&mut self, now: Instant) {
        self.phase = Phase::Disarmed;
        self.last_trim = Some(now);
    }

    pub(super) fn rearm(&mut self) {
        self.phase = Phase::AfterWork;
    }

    fn cooldown_elapsed(&self, now: Instant) -> bool {
        self.last_trim
            .is_none_or(|prev| now.saturating_duration_since(prev) >= TRIM_COOLDOWN)
    }

    pub(super) fn sample(&mut self, now: Instant, busy: bool, overhead_high: bool) -> bool {
        self.phase = match self.phase {
            _ if busy => Phase::AfterWork,
            Phase::Disarmed if overhead_high && self.cooldown_elapsed(now) => Phase::Quiet {
                since: now,
                last: now,
            },
            Phase::Disarmed => Phase::Disarmed,
            Phase::Quiet { since, last } if now - last <= SAMPLE_EVERY * 2 => {
                // The cooldown holds every path, not only high-overhead arming: a short busy
                // period after a trim keeps the quiet start and waits it out.
                if now - since >= IDLE_FOR && self.cooldown_elapsed(now) {
                    self.phase = Phase::Disarmed;
                    return true;
                }
                Phase::Quiet { since, last: now }
            }
            Phase::AfterWork | Phase::Quiet { .. } => Phase::Quiet {
                since: now,
                last: now,
            },
        };
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAN: &str = "RssAnon:\t    1000 kB\nVmSwap:\t       0 kB\nVmRSS:\t    1000 kB\n";
    const DIRTY: &str = "RssAnon:\t  900000 kB\nVmSwap:\t       0 kB\nVmRSS:\t  900000 kB\n";

    #[test]
    fn a_clean_heap_is_skipped_and_a_dirty_one_trimmed() {
        // 900 MB resident, only 1 MB live: well above the 64 MB overhead threshold.
        let mut reads = 0;
        let outcome = release_with(
            Instant::now(),
            &CancellationToken::new(),
            TRIM_OVERHEAD_THRESHOLD,
            || {
                reads += 1;
                Ok(DIRTY.to_owned())
            },
            || Some(1_000_000),
            || true,
        );
        assert!(matches!(outcome, ReleaseOutcome::Trimmed(_)));
        assert_eq!(reads, 2, "before and after are both read");

        // Clean heap: skipped without a second read.
        let mut reads = 0;
        let outcome = release_with(
            Instant::now(),
            &CancellationToken::new(),
            TRIM_OVERHEAD_THRESHOLD,
            || {
                reads += 1;
                Ok(CLEAN.to_owned())
            },
            || Some(1_000_000),
            || true,
        );
        assert_eq!(outcome, ReleaseOutcome::SkippedBelowThreshold);
        assert_eq!(reads, 1, "a skip reads status once and never trims");
    }

    #[test]
    fn zero_threshold_trims_without_reading_allocator_stats() {
        let mut reads = 0;
        let outcome = release_with(
            Instant::now(),
            &CancellationToken::new(),
            0,
            || {
                reads += 1;
                Ok(CLEAN.to_owned())
            },
            || None,
            || true,
        );
        assert!(matches!(outcome, ReleaseOutcome::Trimmed(_)));
        assert_eq!(reads, 2);
    }

    #[test]
    fn a_stale_sample_or_a_cancelled_trim_aborts() {
        let stale = Instant::now()
            .checked_sub(SAMPLE_EVERY)
            .expect("past sample");
        let outcome = release_with(
            stale,
            &CancellationToken::new(),
            0,
            || Ok(CLEAN.to_owned()),
            || None,
            || true,
        );
        assert_eq!(outcome, ReleaseOutcome::Aborted);

        let cancel = CancellationToken::new();
        cancel.cancel();
        let outcome = release_with(
            Instant::now(),
            &cancel,
            0,
            || Ok(CLEAN.to_owned()),
            || None,
            || true,
        );
        assert_eq!(outcome, ReleaseOutcome::Aborted);
    }

    fn quiet(trim: &mut IdleTrim, start: Instant, seconds: u32, high: bool) -> Vec<u32> {
        (0..=seconds)
            .step_by(2)
            .filter(|&offset| {
                trim.sample(start + Duration::from_secs(u64::from(offset)), false, high)
            })
            .collect()
    }

    #[test]
    fn idle_trim_only_once_after_each_busy_period() {
        let mut trim = IdleTrim::default();
        let start = Instant::now();
        assert_eq!(quiet(&mut trim, start, 240, false), [0_u32; 0]);
        for offset in [242, 486] {
            let busy = start + Duration::from_secs(offset);
            assert!(!trim.sample(busy, true, false));
            assert_eq!(quiet(&mut trim, busy + SAMPLE_EVERY, 240, false), [120]);
        }
    }

    #[test]
    fn idle_trim_needs_overhead_above_the_threshold() {
        let start = Instant::now();
        // A clean heap never arms, however long it stays idle.
        let mut clean = IdleTrim::default();
        assert_eq!(quiet(&mut clean, start, 240, false), [0_u32; 0]);
        // The same timeline with overhead above the threshold trims once. The window stays
        // shorter than the cooldown because this simulation leaves `mark_trimmed` to the
        // release path, which a real trim always runs.
        let mut dirty = IdleTrim::default();
        assert_eq!(quiet(&mut dirty, start, 240, true), [120]);
    }

    #[test]
    fn idle_trim_waits_out_the_cooldown_after_a_trim() {
        let mut trim = IdleTrim::default();
        let start = Instant::now();
        trim.mark_trimmed(start);
        // Busy right after the trim does not let it come back two minutes later.
        assert!(!trim.sample(start + Duration::from_secs(30), true, true));
        assert_eq!(
            quiet(&mut trim, start + Duration::from_secs(32), 400, true),
            [0_u32; 0]
        );
        // Once the cooldown is over, a fresh idle window trims again.
        let later = start + TRIM_COOLDOWN;
        assert!(!trim.sample(later, true, true));
        assert_eq!(quiet(&mut trim, later + SAMPLE_EVERY, 240, true), [120]);
    }

    #[test]
    fn idle_trim_event_reports_observed_rss_drop_or_read_error() {
        use crate::logs::{Capture, LOGS, Level};
        use tracing_subscriber::layer::SubscriberExt as _;

        let subscriber = tracing_subscriber::registry().with(Capture::MEMORY);
        tracing::subscriber::with_default(subscriber, || {
            let _span = tracing::info_span!("test", task = "trim-rss-test").entered();
            // Another test may have met the `debug` call first, with nobody listening.
            tracing::callsite::rebuild_interest_cache();
            log_trim(true, 21, Ok(12_000_000), Ok(9_500_000));
            log_trim(true, 14, Ok(9_500_000), Ok(10_000_000));
            log_trim(
                false,
                11,
                Ok(10_000_000),
                Err(io::Error::other("unavailable")),
            );
        });
        // The Logs page shows `info` by default, where the routine rows would crowd out the rest.
        let shown = LOGS.snapshot(Level::Info, Some("trim-rss-test"));
        assert_eq!(shown.len(), 1);
        assert_eq!(
            shown[0].fields,
            "released=false elapsed_ms=11 rss_error=unavailable"
        );
        let entries = LOGS.snapshot(Level::Debug, Some("trim-rss-test"));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].message, "idle memory trim");
        assert_eq!(
            entries[0].fields,
            "released=true rss_drop_mb=2.5 rss_before_mb=12.0 rss_after_mb=9.5 elapsed_ms=21"
        );
        assert!(entries[1].fields.contains("rss_drop_mb=0.0 "));
        assert_eq!(
            entries[2].fields,
            "released=false elapsed_ms=11 rss_error=unavailable"
        );
    }

    /// The integration path: `release` goes through `spawn_blocking` and the real allocator.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[tokio::test]
    async fn release_runs_the_real_trim_path() {
        // A threshold of 0 skips the allocator statistics, so a fresh probe always trims.
        let outcome = release(Instant::now(), CancellationToken::new(), 0).await;
        assert!(
            matches!(outcome, ReleaseOutcome::Trimmed(_)),
            "a fresh probe runs malloc_trim through spawn_blocking: {outcome:?}"
        );
        // A stale probe aborts the real path, before the trim runs.
        let stale = Instant::now()
            .checked_sub(SAMPLE_EVERY)
            .expect("a past sample");
        assert_eq!(
            release(stale, CancellationToken::new(), 0).await,
            ReleaseOutcome::Aborted,
            "a stale probe never reaches malloc_trim"
        );
        // A cancelled token aborts it as well.
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            release(Instant::now(), cancel, 0).await,
            ReleaseOutcome::Aborted,
            "a cancelled probe never reaches malloc_trim"
        );
    }
}
