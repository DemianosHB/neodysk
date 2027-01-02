//! The v1 Play Watchdog log: outcome ordinals, latest-first listing, clearing and the
//! two purge cuts.
#![allow(clippy::unwrap_used)] // Assertions in database test helpers.

use std::time::{SystemTime, UNIX_EPOCH};

use infinidysk_db::Db;
use infinidysk_db::watchdog::{NewWatchdogEntry, WatchdogOutcome};

const OUTCOMES: [(WatchdogOutcome, i16, &str); 11] = [
    (WatchdogOutcome::PreVerifyAvailable, 0, "PreVerifyAvailable"),
    (WatchdogOutcome::PreVerifyDead, 1, "PreVerifyDead"),
    (WatchdogOutcome::PreVerifyTimeout, 2, "PreVerifyTimeout"),
    (WatchdogOutcome::Cancelled, 3, "Cancelled"),
    (WatchdogOutcome::EnqueueFailed, 4, "EnqueueFailed"),
    (WatchdogOutcome::QueueFailed, 5, "QueueFailed"),
    (WatchdogOutcome::QueueCompleted, 6, "QueueCompleted"),
    (WatchdogOutcome::BudgetTimeout, 7, "BudgetTimeout"),
    (WatchdogOutcome::ExcludedByPattern, 8, "ExcludedByPattern"),
    (WatchdogOutcome::Streamed, 9, "Streamed"),
    (WatchdogOutcome::LinkRefused, 10, "LinkRefused"),
];

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn entry(attempted_at: i64) -> NewWatchdogEntry {
    NewWatchdogEntry {
        click_id: format!("click-{attempted_at}"),
        attempted_at,
        content_type: "movie".to_owned(),
        requested_title: "the requested one".to_owned(),
        candidate_title: "the candidate".to_owned(),
        indexer_name: "indexer".to_owned(),
        size: 8 << 30,
        rank_index: 0,
        result: WatchdogOutcome::PreVerifyDead,
        fail_reason: Some("missing articles".to_owned()),
        duration_ms: 1_500,
        is_winner: false,
        provider_host: Some("news.example".to_owned()),
        queue_item_id: None,
        content_group_key: Some("tt1".to_owned()),
        client_label: Some("Anna".to_owned()),
    }
}

#[test]
fn every_outcome_round_trips_through_its_v1_ordinal() {
    for (outcome, ordinal, label) in OUTCOMES {
        assert_eq!(outcome.as_i16(), ordinal);
        assert_eq!(WatchdogOutcome::from_i16(ordinal), outcome);
        assert_eq!(outcome.label(), label);
    }
}

#[test]
fn an_ordinal_outside_the_v1_set_reads_as_available() {
    for unknown in [-1, 11, 42, i16::MAX, i16::MIN] {
        assert_eq!(
            WatchdogOutcome::from_i16(unknown),
            WatchdogOutcome::PreVerifyAvailable,
            "{unknown}"
        );
    }
}

#[tokio::test]
async fn entries_are_listed_latest_first_and_the_limit_is_clamped() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    for at in [1_000, 3_000, 2_000] {
        db.watchdog_record(&entry(at)).await.unwrap();
    }

    let all = db.watchdog_list(10).await.unwrap();
    assert_eq!(
        all.iter().map(|e| e.attempted_at).collect::<Vec<_>>(),
        [3_000, 2_000, 1_000]
    );
    assert_eq!(all[0].click_id, "click-3000");
    assert_eq!(all[0].result, WatchdogOutcome::PreVerifyDead.as_i16());
    assert_eq!(all[0].fail_reason.as_deref(), Some("missing articles"));
    assert_eq!(all[0].provider_host.as_deref(), Some("news.example"));
    assert_eq!(all[0].content_group_key.as_deref(), Some("tt1"));
    assert_eq!(all[0].client_label.as_deref(), Some("Anna"));
    assert!(all[0].queue_item_id.is_none());
    assert!(!all[0].is_winner);

    assert_eq!(db.watchdog_list(0).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_listing_stops_at_five_thousand_entries() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    for at in 1..=5_001 {
        db.watchdog_record(&entry(at)).await.unwrap();
    }

    let listed = db.watchdog_list(10_000).await.unwrap();
    assert_eq!(listed.len(), 5_000, "the upper clamp holds above 5000 rows");
    assert_eq!(listed[0].attempted_at, 5_001, "newest first");
    assert_eq!(
        listed[4_999].attempted_at, 2,
        "the two oldest rows fall away"
    );
}

#[tokio::test]
async fn clearing_removes_every_entry_and_reports_how_many() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    for at in [1_000, 2_000] {
        db.watchdog_record(&entry(at)).await.unwrap();
    }
    assert_eq!(db.watchdog_clear().await.unwrap(), 2);
    assert_eq!(db.watchdog_clear().await.unwrap(), 0);
    assert!(db.watchdog_list(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn purging_drops_the_aged_entries_then_caps_what_is_left() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let now = now_ms();
    let aged = db.watchdog_record(&entry(now - 600_000)).await.unwrap();
    let older = db.watchdog_record(&entry(now)).await.unwrap();
    let newest = db.watchdog_record(&entry(now)).await.unwrap();
    assert!(aged < older && older < newest);

    assert_eq!(db.watchdog_purge(300_000, 100).await.unwrap(), 1);
    let left: Vec<i64> = db
        .watchdog_list(10)
        .await
        .unwrap()
        .iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(
        left,
        [newest, older],
        "the aged row went and both current rows stayed, newest id first"
    );
    assert!(!left.contains(&aged), "the aged row is the one that went");

    assert_eq!(db.watchdog_purge(3_600_000, 1).await.unwrap(), 1);
    assert_eq!(
        db.watchdog_list(10)
            .await
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect::<Vec<_>>(),
        [newest],
        "the cap keeps the newest row, tie-broken by id"
    );
}
