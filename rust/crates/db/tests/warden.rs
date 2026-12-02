#![allow(clippy::unwrap_used)] // Assertions in shared database test helpers.

use infinidysk_db::warden::{LOCAL_SOURCE_ID, TRUST_CORROBORATE, TRUST_FULL, TRUST_OBSERVE};
use infinidysk_db::{Db, warden::WardenEntry, warden::WardenSource};

async fn db_with_local() -> Db {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    db.warden_ensure_local_source().await.unwrap();
    db
}

fn source(id: &str, trust: &str) -> WardenSource {
    WardenSource {
        id: id.to_owned(),
        kind: "remote".to_owned(),
        name: format!("src-{id}"),
        url: Some(format!("https://{id}.example/warden")),
        enabled: true,
        trust: trust.to_owned(),
        refresh_hours: 24,
        last_checked: 0,
        last_updated: 0,
        status: None,
        count: 0,
    }
}

#[tokio::test]
async fn local_source_is_seeded_first_and_counts_track_marks() {
    let db = db_with_local().await;
    let sources = db.warden_get_sources().await.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].id, LOCAL_SOURCE_ID);
    assert_eq!(sources[0].trust, TRUST_FULL);

    assert_eq!(db.warden_count().await.unwrap(), 0);
    db.warden_mark_dead("fp-a", "b.example").await.unwrap();
    db.warden_mark_dead("fp-a", "a.example,b.example")
        .await
        .unwrap();
    db.warden_mark_dead("fp-b", "a.example").await.unwrap();

    assert_eq!(db.warden_count().await.unwrap(), 2);
    assert_eq!(db.warden_local_count().await.unwrap(), 2);
    let entries = db.warden_entries_of(LOCAL_SOURCE_ID).await.unwrap();
    let fp_a = entries.iter().find(|e| e.fp == "fp-a").unwrap();
    assert_eq!(fp_a.n, 2, "re-marking increments n");
    assert_eq!(
        fp_a.backbones, "a.example,b.example",
        "backbones merge, sorted"
    );
}

#[tokio::test]
async fn effective_count_needs_full_trust_or_quorum_of_corroborating_sources() {
    let db = db_with_local().await;
    db.warden_add_source(
        "s1",
        "remote",
        "One",
        Some("https://s1.example/w"),
        TRUST_CORROBORATE,
        24,
    )
    .await
    .unwrap();
    db.warden_add_source(
        "s2",
        "remote",
        "Two",
        Some("https://s2.example/w"),
        TRUST_CORROBORATE,
        24,
    )
    .await
    .unwrap();
    db.warden_add_source(
        "s3",
        "remote",
        "Three",
        Some("https://s3.example/w"),
        TRUST_OBSERVE,
        24,
    )
    .await
    .unwrap();

    db.warden_set_source_entries("s1", &[("fp-1".into(), 100, 1, "a".into())], 100, 100)
        .await
        .unwrap();
    db.warden_set_source_entries("s2", &[("fp-1".into(), 100, 1, "a".into())], 100, 100)
        .await
        .unwrap();
    db.warden_set_source_entries("s3", &[("fp-2".into(), 100, 1, "a".into())], 100, 100)
        .await
        .unwrap();

    // fp-1 is corroborated by two enabled sources (quorum 2); fp-2 only by an
    // observe-trust source, which never counts. Local is full trust but has no entries.
    assert_eq!(db.warden_effective_count(2).await.unwrap(), 1);
    assert_eq!(db.warden_effective_count(3).await.unwrap(), 0);

    db.warden_mark_dead("fp-3", "a").await.unwrap();
    assert_eq!(
        db.warden_effective_count(2).await.unwrap(),
        2,
        "local full trust counts"
    );

    let fps = db.warden_effective_fps().await.unwrap();
    assert_eq!(fps, vec!["fp-3".to_owned()], "full-trust fps only");
}

#[tokio::test]
async fn dead_rows_skip_empty_fp_and_disabled_or_observe_sources() {
    let db = db_with_local().await;
    assert_eq!(db.warden_dead_rows("").await.unwrap(), Vec::new());

    db.warden_add_source(
        "s1",
        "remote",
        "One",
        Some("https://s1.example/w"),
        TRUST_FULL,
        24,
    )
    .await
    .unwrap();
    db.warden_add_source(
        "s2",
        "remote",
        "Two",
        Some("https://s2.example/w"),
        TRUST_OBSERVE,
        24,
    )
    .await
    .unwrap();
    db.warden_set_source_entries("s1", &[("fp-x".into(), 1, 1, "a".into())], 10, 1)
        .await
        .unwrap();
    db.warden_set_source_entries("s2", &[("fp-x".into(), 1, 1, "b".into())], 10, 1)
        .await
        .unwrap();
    db.warden_mark_dead("fp-x", "local.example").await.unwrap();

    let mut rows = db.warden_dead_rows("fp-x").await.unwrap();
    rows.sort();
    assert_eq!(
        rows,
        vec![
            (TRUST_FULL.to_owned(), "a".to_owned(), "s1".to_owned()),
            (
                TRUST_FULL.to_owned(),
                "local.example".to_owned(),
                LOCAL_SOURCE_ID.to_owned()
            ),
        ],
        "observe-trust rows are excluded"
    );

    db.warden_update_source("s1", None, None, Some(false), None, None)
        .await
        .unwrap();
    let rows = db.warden_dead_rows("fp-x").await.unwrap();
    assert_eq!(rows.len(), 1, "disabled sources are excluded");
}

#[tokio::test]
async fn sources_can_be_updated_partially_and_deleted_with_their_entries() {
    let db = db_with_local().await;
    db.warden_add_source(
        "s1",
        "remote",
        "One",
        Some("https://s1.example/w"),
        TRUST_FULL,
        24,
    )
    .await
    .unwrap();
    db.warden_set_source_entries("s1", &[("fp-1".into(), 5, 2, "a".into())], 10, 5)
        .await
        .unwrap();

    assert!(
        db.warden_update_source(
            "s1",
            Some("Renamed"),
            None,
            None,
            Some(TRUST_CORROBORATE),
            Some(48)
        )
        .await
        .unwrap()
    );
    assert!(
        !db.warden_update_source("missing", Some("x"), None, None, None, None)
            .await
            .unwrap()
    );

    let s = db
        .warden_get_sources()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == "s1")
        .unwrap();
    assert_eq!(s.name, "Renamed");
    assert_eq!(s.trust, TRUST_CORROBORATE);
    assert_eq!(s.refresh_hours, 48);
    assert_eq!(
        s.url.as_deref(),
        Some("https://s1.example/w"),
        "untouched fields stay"
    );
    assert_eq!(s.count, 1);
    assert_eq!(
        s.status.as_deref(),
        Some("ok"),
        "set_source_entries marks the source ok"
    );

    assert!(
        !db.warden_delete_source(LOCAL_SOURCE_ID).await.unwrap(),
        "local cannot be deleted"
    );
    assert!(db.warden_delete_source("s1").await.unwrap());
    assert_eq!(
        db.warden_entries_of("s1").await.unwrap().len(),
        0,
        "entries cascade"
    );
    assert!(!db.warden_delete_source("s1").await.unwrap());
}

#[tokio::test]
async fn remote_source_import_skips_duplicate_and_empty_urls_case_insensitively() {
    let db = db_with_local().await;
    let specs = vec![
        (
            "a".to_owned(),
            "Alpha".to_owned(),
            Some("https://a.example/w".to_owned()),
            TRUST_FULL.to_owned(),
            12,
        ),
        (
            "b".to_owned(),
            "Dup".to_owned(),
            Some("https://A.example/w".to_owned()),
            TRUST_FULL.to_owned(),
            12,
        ),
        (
            "c".to_owned(),
            "  ".to_owned(),
            Some("https://c.example/w".to_owned()),
            TRUST_FULL.to_owned(),
            12,
        ),
        (
            "d".to_owned(),
            "Empty".to_owned(),
            Some("  ".to_owned()),
            TRUST_FULL.to_owned(),
            12,
        ),
        (
            "e".to_owned(),
            "NoUrl".to_owned(),
            None,
            TRUST_FULL.to_owned(),
            12,
        ),
    ];
    let (added, skipped) = db.warden_import_remote_sources(&specs).await.unwrap();
    assert_eq!((added, skipped), (2, 3));

    let sources = db.warden_get_sources().await.unwrap();
    let c = sources.iter().find(|s| s.id == "c").unwrap();
    assert_eq!(c.name, "c.example", "empty name falls back to the URL host");

    let (added, skipped) = db.warden_import_remote_sources(&specs).await.unwrap();
    assert_eq!((added, skipped), (0, 5), "a second import adds nothing");

    assert_eq!(db.warden_import_remote_sources(&[]).await.unwrap(), (0, 0));
}

#[tokio::test]
async fn set_source_entries_replaces_caps_and_stamps_the_source() {
    let db = db_with_local().await;
    db.warden_add_source(
        "s1",
        "remote",
        "One",
        Some("https://s1.example/w"),
        TRUST_FULL,
        24,
    )
    .await
    .unwrap();
    let entries: Vec<_> = (0..5)
        .map(|i| (format!("fp-{i}"), 100 + i, 1, "a".to_owned()))
        .collect();
    let inserted = db
        .warden_set_source_entries("s1", &entries, 3, 42)
        .await
        .unwrap();
    assert_eq!(inserted, 3, "capped at max_entries");

    let kept = db.warden_entries_of("s1").await.unwrap();
    assert_eq!(kept.len(), 3);
    assert_eq!(kept[0].fp, "fp-2", "ordered by dead_at DESC");

    let s = db
        .warden_get_sources()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == "s1")
        .unwrap();
    assert_eq!(
        (s.last_checked, s.last_updated, s.status.as_deref()),
        (42, 42, Some("ok"))
    );

    let inserted = db
        .warden_set_source_entries("s1", &[("fp-new".into(), 7, 1, "b".into())], 10, 50)
        .await
        .unwrap();
    assert_eq!(inserted, 1);
    assert_eq!(
        db.warden_entries_of("s1").await.unwrap().len(),
        1,
        "old entries are replaced"
    );
}

#[tokio::test]
async fn source_status_keeps_the_old_etag_when_none_is_given() {
    let db = db_with_local().await;
    db.warden_source_status(LOCAL_SOURCE_ID, "ok", Some("v1"), 10)
        .await
        .unwrap();
    db.warden_source_status(LOCAL_SOURCE_ID, "fetching", None, 20)
        .await
        .unwrap();
    let s = &db.warden_get_sources().await.unwrap()[0];
    assert_eq!(
        (s.last_checked, s.status.as_deref()),
        (20, Some("fetching"))
    );
}

#[tokio::test]
async fn replace_all_keeps_local_and_swaps_remote_sources_and_entries() {
    let db = db_with_local().await;
    db.warden_add_source(
        "old",
        "remote",
        "Old",
        Some("https://old.example/w"),
        TRUST_FULL,
        24,
    )
    .await
    .unwrap();
    db.warden_set_source_entries("old", &[("fp-old".into(), 1, 1, "a".into())], 10, 1)
        .await
        .unwrap();
    db.warden_mark_dead("fp-local", "a").await.unwrap();

    db.warden_replace_all(
        &[source("new", TRUST_CORROBORATE)],
        &[WardenEntry {
            source_id: "new".to_owned(),
            fp: "fp-new".to_owned(),
            dead_at: 9,
            n: 3,
            backbones: "b".to_owned(),
        }],
    )
    .await
    .unwrap();

    let sources = db.warden_get_sources().await.unwrap();
    assert_eq!(sources.len(), 2, "local plus the imported one");
    assert!(sources.iter().any(|s| s.id == "new"));
    assert_eq!(db.warden_entries_of("old").await.unwrap().len(), 0);
    assert_eq!(
        db.warden_local_count().await.unwrap(),
        1,
        "local entries survive"
    );
    let new_entries = db.warden_entries_of("new").await.unwrap();
    assert_eq!(new_entries[0].fp, "fp-new");
}

#[tokio::test]
async fn prune_keeps_the_newest_entries_and_reports_the_deleted_count() {
    let db = db_with_local().await;
    db.warden_add_source(
        "s1",
        "remote",
        "One",
        Some("https://s1.example/w"),
        TRUST_FULL,
        24,
    )
    .await
    .unwrap();
    let entries: Vec<_> = (0..5)
        .map(|i| (format!("fp-{i}"), 100 + i, 1, "a".to_owned()))
        .collect();
    db.warden_set_source_entries("s1", &entries, 5, 1)
        .await
        .unwrap();

    let deleted = db.warden_prune_source_entries("s1", 2).await.unwrap();
    assert_eq!(deleted, 3);
    let kept: Vec<_> = db
        .warden_entries_of("s1")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.fp)
        .collect();
    assert_eq!(
        kept,
        vec!["fp-4".to_owned(), "fp-3".to_owned()],
        "newest survive"
    );

    assert_eq!(db.warden_prune_source_entries("s1", 0).await.unwrap(), 2);
    assert_eq!(db.warden_prune_source_entries("s1", 10).await.unwrap(), 0);
}
