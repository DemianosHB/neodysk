//! Reminds the user before a subscription with an end date in the settings runs out
//! (#1376): 14 days before, 3 days before and on the day, each once per date.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use infinidysk_db::Db;
use jiff::civil::Date;
use jiff::{Timestamp, Unit, tz::TimeZone};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::config::ConfigStore;
use crate::notifications::{EventKind, Notifier};

/// Where the sent reminders are kept, so a restart does not send them again.
const KEY: &str = "subscription.reminders";
/// Days before the end at which a reminder is due, widest first.
const STAGES: [i32; 3] = [14, 3, 0];
/// Lets the webhooks subscribe before the first reminder.
const START_DELAY: Duration = Duration::from_secs(30);
/// Often enough that a newly entered date is not silent for a day.
const EVERY: Duration = Duration::from_hours(1);

/// The last reminder sent for one subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Sent {
    date: Date,
    stage: i32,
}

/// One subscription with an end date.
struct Subscription {
    /// Stable id for the stored state.
    key: String,
    /// As the message names it.
    name: String,
    date: Date,
    /// A disabled entry sends nothing and keeps what was sent.
    enabled: bool,
}

pub(crate) async fn run(
    db: Db,
    config: Arc<RwLock<ConfigStore>>,
    notifier: Arc<Notifier>,
    cancel: CancellationToken,
) {
    tokio::select! {
        () = cancel.cancelled() => return,
        () = tokio::time::sleep(START_DELAY) => {}
    }
    let mut tick = tokio::time::interval(EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let today = TimeZone::UTC.to_datetime(Timestamp::now()).date();
        let subscriptions = subscriptions(&config).await;
        if let Err(error) = remind(&db, &notifier, subscriptions, today).await {
            tracing::warn!(reason = %error, "subscription reminders could not be stored");
        }
    }
}

async fn subscriptions(config: &RwLock<ConfigStore>) -> Vec<Subscription> {
    let store = config.read().await;
    let settings = store.settings();
    let indexers = settings.indexers.indexers.iter().filter_map(|x| {
        Some(Subscription {
            // A Prowlarr sync may rename its indexers; its id stays.
            key: x.prowlarr_indexer_id.map_or_else(
                || format!("indexer:{}", x.name),
                |id| format!("prowlarr:{id}"),
            ),
            name: format!("indexer {}", x.name),
            date: x.expires_on?,
            enabled: x.enabled,
        })
    });
    let providers = settings.providers.iter().filter_map(|p| {
        Some(Subscription {
            key: format!("provider:{}", p.id),
            name: format!(
                "provider {}",
                crate::notifications::labels::provider_label(if p.name.is_empty() {
                    &p.hostname
                } else {
                    &p.name
                })
            ),
            date: p.expires_on?,
            enabled: p.enabled,
        })
    });
    let all = indexers.chain(providers).collect();
    drop(store);
    all
}

/// Sends what is due on `today` and remembers it. The state is stored before anything is
/// sent, so a failed write cannot turn into a message every hour.
async fn remind(
    db: &Db,
    notifier: &Notifier,
    subscriptions: Vec<Subscription>,
    today: Date,
) -> Result<(), infinidysk_db::Error> {
    let stored = db.config_value(KEY).await?;
    let mut sent: BTreeMap<String, Sent> = stored
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    let before = sent.clone();
    let messages = due(&mut sent, &subscriptions, today);
    if sent != before {
        let json = serde_json::to_string(&sent).unwrap_or_default();
        db.write_config_durable(&[(KEY, &json)], &[]).await?;
    }
    for message in messages {
        notifier.emit(EventKind::SubscriptionExpiring, message, None);
    }
    Ok(())
}

/// The messages due on `today`; `sent` is updated to match.
fn due(
    sent: &mut BTreeMap<String, Sent>,
    subscriptions: &[Subscription],
    today: Date,
) -> Vec<String> {
    let live: BTreeSet<&str> = subscriptions.iter().map(|s| s.key.as_str()).collect();
    sent.retain(|key, _| live.contains(key.as_str()));
    let mut out = Vec::new();
    for s in subscriptions.iter().filter(|s| s.enabled) {
        let days = today
            .until((Unit::Day, s.date))
            .map_or(i32::MAX, |span| span.get_days());
        // The narrowest stage reached: entering a date two days ahead sends one message.
        let Some(stage) = STAGES.into_iter().rev().find(|stage| days <= *stage) else {
            sent.remove(&s.key);
            continue;
        };
        if sent
            .get(&s.key)
            .is_some_and(|last| last.date == s.date && last.stage <= stage)
        {
            continue;
        }
        sent.insert(
            s.key.clone(),
            Sent {
                date: s.date,
                stage,
            },
        );
        let (name, date) = (&s.name, s.date);
        out.push(match days {
            0 => format!("The subscription of {name} ends today ({date})."),
            1 => format!("The subscription of {name} ends tomorrow ({date})."),
            2.. => format!("The subscription of {name} ends in {days} days ({date})."),
            _ => format!("The subscription of {name} ended on {date}."),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    fn sub(date: Date) -> [Subscription; 1] {
        [Subscription {
            key: "indexer:a".into(),
            name: "indexer a".into(),
            date,
            enabled: true,
        }]
    }

    #[test]
    fn each_stage_is_sent_once_per_date_and_survives_a_restart() {
        let mut sent = BTreeMap::new();
        let end = sub(date(2030, 3, 20));
        let count =
            |sent: &mut BTreeMap<String, Sent>, day| due(sent, &end, date(2030, 3, day)).len();
        assert_eq!(count(&mut sent, 5), 0, "15 days ahead");
        assert_eq!(count(&mut sent, 6), 1, "14 days");
        assert_eq!(count(&mut sent, 7), 0);
        // A restart only has what was stored.
        let mut sent: BTreeMap<String, Sent> =
            serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();
        assert_eq!(count(&mut sent, 17), 1, "3 days");
        assert_eq!(count(&mut sent, 18), 0);
        assert_eq!(count(&mut sent, 20), 1, "the day");
        assert_eq!(count(&mut sent, 25), 0, "past");
    }

    #[test]
    fn disabling_and_enabling_again_sends_nothing_twice() {
        let mut sent = BTreeMap::new();
        let today = date(2030, 3, 1);
        let mut entry = sub(date(2030, 3, 10));
        assert_eq!(due(&mut sent, &entry, today).len(), 1);
        entry[0].enabled = false;
        assert_eq!(due(&mut sent, &entry, today), Vec::<String>::new());
        entry[0].enabled = true;
        assert_eq!(due(&mut sent, &entry, today), Vec::<String>::new());
    }

    #[test]
    fn a_new_date_starts_over_and_a_past_one_says_so_once() {
        let mut sent = BTreeMap::new();
        let today = date(2030, 3, 1);
        let first = due(&mut sent, &sub(date(2030, 2, 1)), today);
        assert_eq!(
            first,
            ["The subscription of indexer a ended on 2030-02-01."]
        );
        assert_eq!(
            due(&mut sent, &sub(date(2030, 2, 1)), today),
            Vec::<String>::new()
        );
        let second = due(&mut sent, &sub(date(2030, 3, 3)), today);
        assert_eq!(
            second,
            ["The subscription of indexer a ends in 2 days (2030-03-03)."]
        );
        assert_eq!(due(&mut sent, &[], today), Vec::<String>::new());
        assert!(sent.is_empty(), "a removed subscription is forgotten");
    }
}
