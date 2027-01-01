//! Tells the user when an indexer fails, and when it works again (#1376).
//!
//! The state itself is kept by [`infinidysk_profiles::health::IndexerHealth`], which only
//! watches the requests made anyway. This sends its alerts and forgets the indexers whose
//! settings changed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use infinidysk_profiles::SearchService;
use infinidysk_profiles::health::{Alert, fingerprint};
use tokio::sync::RwLock;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::config::ConfigStore;
use crate::notifications::{EventKind, Notifier};

/// How often the settings are read for a removed, disabled or changed indexer.
const SETTINGS_EVERY: Duration = Duration::from_secs(5);

/// Takes the alerts from now on, so a search that fails before the task first runs is told
/// too; the returned future keeps the settings in step.
pub(crate) fn run(
    search: Arc<SearchService>,
    config: Arc<RwLock<ConfigStore>>,
    notifier: Arc<Notifier>,
    cancel: CancellationToken,
) -> impl Future<Output = ()> + Send {
    search
        .indexer_health()
        .set_sink(move |alert| emit(&notifier, alert));
    watch_settings(search, config, cancel)
}

async fn watch_settings(
    search: Arc<SearchService>,
    config: Arc<RwLock<ConfigStore>>,
    cancel: CancellationToken,
) {
    let mut tick = tokio::time::interval(SETTINGS_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let live: HashMap<String, u64> = config
            .read()
            .await
            .settings()
            .indexers
            .indexers
            .iter()
            .filter(|x| x.enabled)
            .map(|x| (x.name.clone(), fingerprint(&x.url, &x.api_key)))
            .collect();
        search.indexer_health().retain(&live);
    }
}

fn emit(notifier: &Notifier, alert: Alert) {
    let name = alert.indexer;
    let (kind, message) = match alert.failing {
        Some(reason) => (
            EventKind::IndexerFailing,
            format!("Indexer {name} is failing: {reason}."),
        ),
        None => (
            EventKind::IndexerRecovered,
            format!("Indexer {name} works again."),
        ),
    };
    notifier.emit(kind, message, Some(name));
}
