//! Tells the user when a provider has been down for a while, and when it is back.
//!
//! The watcher reads the pool's own samples every [`SAMPLE_EVERY`] and never opens a
//! connection to test a provider. A provider is reported as `provider.unreachable` only
//! after [`GRACE`] of fresh evidence (an open breaker, a pause that blocks new connects,
//! or new connect failures), so a short blip stays quiet. `provider.recovered` follows
//! once, after a provider that was reported has a live connection and a closed breaker.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use infinidysk_nntp::{Client, ProviderStats};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::notifications::{EventKind, Notifier};

/// How often the pool is read.
const SAMPLE_EVERY: Duration = Duration::from_secs(2);
/// How long a provider must be down before the user hears of it.
const GRACE: Duration = Duration::from_mins(5);
/// Samples arrive every two seconds. Leave room for the pool's 30-second reconnect
/// backoff and a handshake before treating a provider as idle.
const MAX_EVIDENCE_GAP: Duration = Duration::from_mins(1);

/// One provider that went down or came back.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Alert {
    pub kind: EventKind,
    pub name: String,
    /// The provider's stable key, as the UI knows it.
    pub key: String,
}

/// What each provider was doing at the last samples.
#[derive(Default)]
pub(crate) struct ProviderAlerts(HashMap<Uuid, Outage>);

struct Outage {
    since: Instant,
    last_evidence: Instant,
    failures: u64,
    reported: bool,
}

#[derive(Clone, Copy)]
enum Sample {
    Blocked(u64),
    Failed(u64),
    Connected,
    Idle,
}

/// Samples the pool until `cancel` fires and emits each outage and recovery.
pub(crate) async fn run(client: Arc<Client>, notifier: Arc<Notifier>, cancel: CancellationToken) {
    let mut alerts = ProviderAlerts::default();
    let mut tick = tokio::time::interval(SAMPLE_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        for alert in alerts.sample(&client.stats(), Instant::now()) {
            let name = crate::notifications::labels::provider_label(&alert.name);
            let message = match alert.kind {
                EventKind::ProviderRecovered => {
                    format!("Provider {name} is reachable again.")
                }
                _ => format!(
                    "Provider {} has been unreachable for {} minutes.",
                    name,
                    GRACE.as_secs() / 60
                ),
            };
            notifier.emit(alert.kind, message, Some(alert.key));
        }
    }
}

impl ProviderAlerts {
    pub(crate) fn sample(&mut self, providers: &[ProviderStats], now: Instant) -> Vec<Alert> {
        // Only enabled providers occur in these samples, so removing a provider cannot
        // look like a recovery. Quota exhaustion alone does not open the breaker.
        self.0
            .retain(|id, _| providers.iter().any(|p| Uuid::try_parse(&p.key) == Ok(*id)));
        let mut out = Vec::new();
        for p in providers {
            let Ok(id) = Uuid::try_parse(&p.key) else {
                continue;
            };
            if let Some(kind) = self.observe_provider(id, p, now) {
                out.push(Alert {
                    kind,
                    name: p.name.clone(),
                    key: p.key.clone(),
                });
            }
        }
        out
    }

    fn observe_provider(&mut self, id: Uuid, p: &ProviderStats, now: Instant) -> Option<EventKind> {
        let sample = if p.open_for.is_some_and(|time| !time.is_zero())
            || (p.live == 0
                && p.paused
                    .as_ref()
                    .is_some_and(|pause| !pause.retry_in.is_zero()))
        {
            Sample::Blocked(p.connect_failures)
        } else if p.open_for.is_some() {
            // Zero means a probe is due or running. An existing socket cannot confirm
            // recovery until the breaker closes.
            return None;
        } else if p.live > 0 {
            Sample::Connected
        } else if p.connect_error.is_some() {
            Sample::Failed(p.connect_failures)
        } else {
            Sample::Idle
        };
        self.observe(id, sample, now)
    }

    fn observe(&mut self, id: Uuid, sample: Sample, now: Instant) -> Option<EventKind> {
        if let Sample::Blocked(failures) | Sample::Failed(failures) = sample {
            let outage = self.0.entry(id).or_insert(Outage {
                since: now,
                last_evidence: now,
                failures,
                reported: false,
            });
            // A stored error is not evidence of another failure. Keep its counter as a
            // baseline so a fresh failure can start a new window.
            let fresh = failures > outage.failures;
            if failures < outage.failures {
                outage.since = now;
            }
            outage.failures = failures;
            if outage.reported || !(matches!(sample, Sample::Blocked(_)) || fresh) {
                return None;
            }
            if now.duration_since(outage.last_evidence) > MAX_EVIDENCE_GAP {
                outage.since = now;
            }
            outage.last_evidence = now;
            if now.duration_since(outage.since) >= GRACE {
                outage.reported = true;
                return Some(EventKind::ProviderUnreachable);
            }
        } else if let Some(outage) = self.0.get(&id) {
            if !outage.reported {
                self.0.remove(&id);
            } else if matches!(sample, Sample::Connected) {
                self.0.remove(&id);
                return Some(EventKind::ProviderRecovered);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: Uuid) -> ProviderStats {
        ProviderStats {
            id: 1,
            key: id.to_string(),
            name: "primary".into(),
            priority: 0,
            live: 1,
            busy: 0,
            active: 0,
            max_connections: 1,
            pipeline_depth: 1,
            connections: vec![],
            connecting: 0,
            connect_failures: 0,
            trips: 1,
            hedge_rescued: 0,
            open_for: Some(Duration::from_secs(30)),
            connected: true,
            connect_error: None,
            paused: None,
            workloads: Default::default(),
        }
    }

    #[test]
    fn an_existing_connection_does_not_prove_recovery_while_a_probe_is_due() {
        let mut alerts = ProviderAlerts::default();
        let id = Uuid::new_v4();
        let start = Instant::now();
        let mut p = provider(id);
        for minute in 0..=5 {
            assert_eq!(
                alerts.observe_provider(id, &p, start + Duration::from_mins(minute)),
                (minute == 5).then_some(EventKind::ProviderUnreachable)
            );
        }
        let due = start + GRACE + Duration::from_secs(30);
        p.open_for = Some(Duration::ZERO);
        assert_eq!(alerts.observe_provider(id, &p, due), None);
        p.open_for = None;
        assert_eq!(
            alerts.observe_provider(id, &p, due),
            Some(EventKind::ProviderRecovered)
        );
        assert_eq!(alerts.observe_provider(id, &p, due), None);
    }

    #[test]
    fn an_idle_backup_starts_a_new_window_when_failures_resume() {
        let mut alerts = ProviderAlerts::default();
        let id = Uuid::new_v4();
        let start = Instant::now();
        assert_eq!(alerts.observe(id, Sample::Failed(1), start), None);
        let resumed = start + Duration::from_mins(6);
        assert_eq!(
            alerts.observe(
                id,
                Sample::Failed(1),
                resumed.checked_sub(Duration::from_secs(2)).expect("later")
            ),
            None
        );
        assert_eq!(alerts.observe(id, Sample::Failed(2), resumed), None);
        // Reconnects can be spaced farther apart than individual samples.
        for i in 1..=10 {
            let now = resumed + Duration::from_secs(i * 30);
            assert_eq!(
                alerts.observe(
                    id,
                    Sample::Failed(i + 1),
                    now.checked_sub(Duration::from_secs(2)).expect("later")
                ),
                None
            );
            assert_eq!(
                alerts.observe(id, Sample::Failed(i + 2), now),
                (i == 10).then_some(EventKind::ProviderUnreachable)
            );
        }
    }

    #[test]
    fn only_sustained_outages_report_and_recover_once() {
        let mut alerts = ProviderAlerts::default();
        let id = Uuid::new_v4();
        let start = Instant::now();
        assert_eq!(alerts.observe(id, Sample::Blocked(0), start), None);
        assert_eq!(alerts.observe(id, Sample::Connected, start), None);
        for cycle in 0..2 {
            let since = start + GRACE * cycle;
            for minute in 0..5 {
                assert_eq!(
                    alerts.observe(id, Sample::Blocked(0), since + Duration::from_mins(minute)),
                    None
                );
            }
            let reported = since + GRACE;
            assert_eq!(
                alerts.observe(id, Sample::Blocked(0), reported),
                Some(EventKind::ProviderUnreachable)
            );
            assert_eq!(alerts.observe(id, Sample::Idle, reported), None);
            assert_eq!(alerts.observe(id, Sample::Blocked(0), reported), None);
            assert_eq!(
                alerts.observe(id, Sample::Connected, reported),
                Some(EventKind::ProviderRecovered)
            );
            assert_eq!(alerts.observe(id, Sample::Connected, reported), None);
        }
    }

    #[test]
    fn a_removed_provider_is_not_reported_as_recovered() {
        let mut alerts = ProviderAlerts::default();
        let id = Uuid::new_v4();
        let start = Instant::now();
        let mut p = provider(id);
        for minute in 0..5 {
            let now = start + Duration::from_mins(minute);
            assert_eq!(alerts.sample(std::slice::from_ref(&p), now), vec![]);
        }
        assert_eq!(
            alerts.sample(std::slice::from_ref(&p), start + GRACE),
            vec![Alert {
                kind: EventKind::ProviderUnreachable,
                name: "primary".into(),
                key: id.to_string(),
            }]
        );
        // The provider is removed, then added back healthy: no recovery is reported.
        assert_eq!(alerts.sample(&[], start + GRACE), vec![]);
        p.open_for = None;
        assert_eq!(alerts.sample(&[p], start + GRACE), vec![]);
    }
}
