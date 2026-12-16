//! The v1-fork Watchtower tables: list sources, wanted items, the due queries that drive
//! the cycles, and the filtered get / recheck forms.
#![allow(clippy::unwrap_used)] // Assertions in database test helpers.

use uuid::Uuid;

use infinidysk_db::Db;
use infinidysk_db::watchtower::{
    KIND_MANUAL, KIND_STREMIO_CATALOG, KIND_URL_LIST, ListSourceRow, STATE_EXPANDER, STATE_PARKED,
    STATE_READY, STATE_SCOUTING, STATE_UNAVAILABLE, WantedItemRow, is_bare_series,
};

async fn db() -> Db {
    Db::connect("sqlite::memory:").await.unwrap()
}

fn source(name: &str, kind: &str, created_at: i64) -> ListSourceRow {
    ListSourceRow {
        id: Uuid::new_v4(),
        kind: kind.to_owned(),
        name: name.to_owned(),
        url: Some(format!("https://{name}.example/list")),
        enabled: true,
        cap: 25,
        series_scope: Some("latest-season".to_owned()),
        created_at,
        last_synced_at: None,
        last_sync_error: None,
    }
}

fn wanted(key: &str, state: &str, created_at: i64) -> WantedItemRow {
    WantedItemRow {
        id: Uuid::new_v4(),
        key: key.to_owned(),
        r#type: "series".to_owned(),
        content_id: format!("tv:{key}"),
        title: key.to_owned(),
        state: state.to_owned(),
        provenance: "[]".to_owned(),
        shortlist: "[]".to_owned(),
        winner_nzb: None,
        responder_host: None,
        fail_reason: None,
        created_at,
        updated_at: created_at,
        last_resolved_at: None,
        last_verified_at: None,
        next_check_at: None,
    }
}

fn paged(
    key: &str,
    state: &str,
    updated_at: i64,
    title: &str,
    content_id: &str,
    provenance: &str,
    next_check_at: Option<i64>,
) -> WantedItemRow {
    WantedItemRow {
        title: title.to_owned(),
        content_id: content_id.to_owned(),
        provenance: provenance.to_owned(),
        updated_at,
        next_check_at,
        ..wanted(key, state, updated_at)
    }
}

fn sorted_keys(mut rows: Vec<WantedItemRow>) -> Vec<String> {
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    rows.into_iter().map(|w| w.key).collect()
}

#[tokio::test]
async fn list_sources_are_ordered_by_creation_and_split_by_kind() {
    let db = db().await;
    let manual = source("mine", KIND_MANUAL, 20);
    let catalog = source("stremio", KIND_STREMIO_CATALOG, 10);
    let disabled = ListSourceRow {
        enabled: false,
        ..source("urls", KIND_URL_LIST, 30)
    };
    for s in [&manual, &catalog, &disabled] {
        db.upsert_source(s).await.unwrap();
    }

    let all = db.list_sources_all().await.unwrap();
    assert_eq!(
        all.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["stremio", "mine", "urls"]
    );
    assert_eq!(all[0], catalog, "every column round-trips");

    let remote = db.enabled_remote_sources().await.unwrap();
    assert_eq!(
        remote,
        [catalog],
        "the manual and the disabled one drop out"
    );
}

#[tokio::test]
async fn upsert_replaces_a_source_in_place_and_delete_removes_it_once() {
    let db = db().await;
    let mut row = source("mine", KIND_URL_LIST, 1);
    db.upsert_source(&row).await.unwrap();

    row.name = "renamed".to_owned();
    row.cap = 42;
    row.series_scope = None;
    db.upsert_source(&row).await.unwrap();
    assert_eq!(db.list_sources_all().await.unwrap(), [row.clone()]);

    assert_eq!(db.delete_source(row.id).await.unwrap(), 1);
    assert_eq!(db.delete_source(row.id).await.unwrap(), 0);
    assert_eq!(
        db.list_sources_all().await.unwrap(),
        [] as [infinidysk_db::watchtower::ListSourceRow; 0]
    );
}

#[tokio::test]
async fn sync_bookkeeping_is_written_and_its_timestamp_cleared_alone() {
    let db = db().await;
    let row = source("mine", KIND_URL_LIST, 1);
    db.upsert_source(&row).await.unwrap();

    db.update_source_sync(row.id, 9_000, Some("timed out"))
        .await
        .unwrap();
    let synced = db.list_sources_all().await.unwrap().remove(0);
    assert_eq!(synced.last_synced_at, Some(9_000));
    assert_eq!(synced.last_sync_error.as_deref(), Some("timed out"));

    db.clear_source_sync(row.id).await.unwrap();
    let cleared = db.list_sources_all().await.unwrap().remove(0);
    assert_eq!(cleared.last_synced_at, None);
    assert_eq!(
        cleared.last_sync_error.as_deref(),
        Some("timed out"),
        "clearing the sync time keeps the error the UI shows"
    );

    db.update_source_sync(row.id, 9_500, None).await.unwrap();
    let clean = db.list_sources_all().await.unwrap().remove(0);
    assert_eq!(clean.last_synced_at, Some(9_500));
    assert_eq!(clean.last_sync_error, None);
}

#[tokio::test]
async fn a_wanted_item_round_trips_by_key_and_the_key_is_unique() {
    let db = db().await;
    let mut row = wanted("k1", STATE_SCOUTING, 100);
    row.winner_nzb = Some(vec![1, 2, 3]);
    row.responder_host = Some("news.example".to_owned());
    row.fail_reason = Some("all dead".to_owned());
    row.next_check_at = Some(500);
    db.insert_wanted(&row).await.unwrap();

    assert_eq!(db.wanted_by_key("k1").await.unwrap(), Some(row.clone()));
    assert_eq!(
        db.wanted_by_key("k1").await.unwrap().unwrap().winner_nzb,
        Some(vec![1, 2, 3])
    );
    assert_eq!(db.wanted_by_key("missing").await.unwrap(), None);
    let mut duplicate = row.clone();
    duplicate.id = Uuid::new_v4();
    assert!(
        db.insert_wanted(&duplicate).await.is_err(),
        "the unique key index refuses a second row with a fresh id"
    );
}

#[tokio::test]
async fn batch_lookups_and_deletes_chunk_at_four_hundred_rows() {
    let db = db().await;
    let rows: Vec<WantedItemRow> = (0..401)
        .map(|i| wanted(&format!("k{i}"), STATE_READY, i))
        .collect();
    for row in &rows {
        db.insert_wanted(row).await.unwrap();
    }

    let survivor = wanted("survivor", STATE_READY, 999);
    db.insert_wanted(&survivor).await.unwrap();

    let keys: Vec<String> = rows.iter().map(|r| r.key.clone()).collect();
    assert_eq!(db.wanted_by_keys(&keys).await.unwrap().len(), 401);
    assert!(
        db.wanted_by_keys(&[]).await.unwrap().is_empty(),
        "an empty batch asks the database nothing"
    );
    assert_eq!(
        db.wanted_by_keys(&["k0".to_owned(), "nope".to_owned()])
            .await
            .unwrap()
            .len(),
        1
    );

    assert_eq!(db.delete_wanted_by_ids(&[]).await.unwrap(), 0);
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    assert_eq!(db.delete_wanted_by_ids(&ids).await.unwrap(), 401);
    assert_eq!(db.wanted_by_key("k0").await.unwrap(), None);
    assert_eq!(
        db.wanted_by_key("survivor").await.unwrap(),
        Some(survivor),
        "only the requested ids go, in both chunks"
    );
}

#[tokio::test]
async fn due_expanders_skip_a_future_check_and_obey_the_limit() {
    let db = db().await;
    for (key, state, next) in [
        ("expander-due", STATE_EXPANDER, None),
        ("expander-past", STATE_EXPANDER, Some(50)),
        ("expander-future", STATE_EXPANDER, Some(500)),
        ("scouting", STATE_SCOUTING, Some(50)),
    ] {
        let mut row = wanted(key, state, 10);
        row.next_check_at = next;
        db.insert_wanted(&row).await.unwrap();
    }

    assert_eq!(
        sorted_keys(db.wanted_due_expanders(100, 10).await.unwrap()),
        ["expander-due", "expander-past"]
    );
    assert_eq!(db.wanted_due_expanders(100, 1).await.unwrap().len(), 1);
    assert_eq!(
        sorted_keys(db.wanted_due_expanders(0, 10).await.unwrap()),
        ["expander-due"]
    );
}

#[tokio::test]
async fn due_resolve_takes_scouting_always_and_unavailable_only_when_due() {
    let db = db().await;
    let mut due = wanted("unavailable-due", STATE_UNAVAILABLE, 300);
    due.next_check_at = Some(50);
    let mut future = wanted("unavailable-future", STATE_UNAVAILABLE, 200);
    future.next_check_at = Some(500);
    let never = wanted("unavailable-never", STATE_UNAVAILABLE, 400);
    let scouting = wanted("scouting", STATE_SCOUTING, 100);
    let ready = wanted("ready", STATE_READY, 500);
    for row in [&due, &future, &never, &scouting, &ready] {
        db.insert_wanted(row).await.unwrap();
    }

    let resolved = db.wanted_due_resolve(100, 10).await.unwrap();
    assert_eq!(
        resolved.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(),
        ["unavailable-due", "scouting"],
        "newest first, and no row without a due check"
    );
    assert_eq!(db.wanted_due_resolve(100, 1).await.unwrap().len(), 1);
}

#[tokio::test]
async fn due_keepfresh_only_returns_ready_rows_whose_check_is_due() {
    let db = db().await;
    let mut due = wanted("ready-due", STATE_READY, 10);
    due.next_check_at = Some(50);
    let mut future = wanted("ready-future", STATE_READY, 20);
    future.next_check_at = Some(500);
    let never = wanted("ready-never", STATE_READY, 30);
    let scouting = wanted("scouting", STATE_SCOUTING, 5);
    for row in [&due, &future, &never, &scouting] {
        db.insert_wanted(row).await.unwrap();
    }

    assert_eq!(
        sorted_keys(db.wanted_due_keepfresh(100, 10).await.unwrap()),
        ["ready-due"]
    );
    assert_eq!(db.wanted_due_keepfresh(100, 1).await.unwrap().len(), 1);
}

#[tokio::test]
async fn claimed_by_matches_the_provenance_and_escapes_its_wildcards() {
    let db = db().await;
    for (key, provenance) in [
        ("stremio", "[\"stremio:abc\"]"),
        ("percent", "[\"url:100%\"]"),
        ("percent-lookalike", "[\"url:100anything\"]"),
        ("underscore", "[\"a_b\"]"),
        ("underscore-lookalike", "[\"axb\"]"),
    ] {
        let mut row = wanted(key, STATE_READY, 10);
        row.provenance = provenance.to_owned();
        db.insert_wanted(&row).await.unwrap();
    }

    assert_eq!(
        sorted_keys(db.wanted_claimed_by("stremio").await.unwrap()),
        ["stremio"]
    );
    assert_eq!(
        sorted_keys(db.wanted_claimed_by("100%").await.unwrap()),
        ["percent"],
        "a percent sign in the needle is literal"
    );
    assert_eq!(
        sorted_keys(db.wanted_claimed_by("a_b").await.unwrap()),
        ["underscore"],
        "an underscore in the needle is literal"
    );
    assert_eq!(
        db.wanted_claimed_by("nothing").await.unwrap(),
        [] as [infinidysk_db::watchtower::WantedItemRow; 0]
    );
}

#[tokio::test]
async fn shortlist_contains_matches_the_nzb_url_and_escapes_wildcards() {
    let db = db().await;
    for (key, shortlist) in [
        ("a", "[{\"NzbUrl\":\"https://nzb/winner\"}]"),
        ("b", "[{\"NzbUrl\":\"https://nzb/100%\"}]"),
        ("c", "[{\"NzbUrl\":\"https://nzb/a_b\"}]"),
        ("d", "[{\"NzbUrl\":\"https://nzb/axb\"}]"),
    ] {
        let mut row = wanted(key, STATE_READY, 10);
        row.shortlist = shortlist.to_owned();
        db.insert_wanted(&row).await.unwrap();
    }

    assert_eq!(
        sorted_keys(
            db.wanted_shortlist_contains("https://nzb/winner")
                .await
                .unwrap()
        ),
        ["a"]
    );
    assert_eq!(
        sorted_keys(
            db.wanted_shortlist_contains("https://nzb/100%")
                .await
                .unwrap()
        ),
        ["b"],
        "a percent sign in the needle is literal"
    );
    assert_eq!(
        sorted_keys(
            db.wanted_shortlist_contains("https://nzb/a_b")
                .await
                .unwrap()
        ),
        ["c"],
        "an underscore in the needle is literal"
    );
    assert_eq!(
        db.wanted_shortlist_contains("https://nzb/nope")
            .await
            .unwrap(),
        [] as [infinidysk_db::watchtower::WantedItemRow; 0]
    );
}

#[tokio::test]
async fn season_ids_with_prefix_filter_the_type_the_state_and_the_wildcards() {
    let db = db().await;
    for (key, state, content_id) in [
        ("parked", STATE_PARKED, "tv:42:1"),
        ("ready-42", STATE_READY, "tv:42:2"),
        ("lookalike", STATE_READY, "tv:4_2:1"),
        ("other-series", STATE_READY, "tv:43:1"),
    ] {
        let mut row = wanted(key, state, 10);
        row.r#type = "season".to_owned();
        row.content_id = content_id.to_owned();
        db.insert_wanted(&row).await.unwrap();
    }
    let mut series = wanted("series", STATE_READY, 40);
    series.content_id = "tv:42".to_owned();
    db.insert_wanted(&series).await.unwrap();

    let mut ids = db.season_ids_with_prefix("tv:42", None).await.unwrap();
    ids.sort_unstable();
    assert_eq!(ids, ["tv:42:1", "tv:42:2"]);

    assert_eq!(
        db.season_ids_with_prefix("tv:42", Some(STATE_PARKED))
            .await
            .unwrap(),
        ["tv:42:1"]
    );
    assert_eq!(
        db.season_ids_with_prefix("tv:4_", None).await.unwrap(),
        ["tv:4_2:1"],
        "an underscore in the prefix is literal"
    );
    assert_eq!(
        db.season_ids_with_prefix("movie:", None).await.unwrap(),
        [] as [std::string::String; 0]
    );
}

#[tokio::test]
async fn update_wanted_rewrites_every_mutable_column() {
    let db = db().await;
    let mut row = wanted("old-key", STATE_SCOUTING, 100);
    db.insert_wanted(&row).await.unwrap();

    row.key = "new-key".to_owned();
    row.r#type = "movie".to_owned();
    row.content_id = "tt9".to_owned();
    row.title = "a title".to_owned();
    row.state = STATE_READY.to_owned();
    row.provenance = "[\"stremio\"]".to_owned();
    row.shortlist = "[{\"id\":1}]".to_owned();
    row.winner_nzb = Some(vec![7, 8]);
    row.responder_host = Some("news.example".to_owned());
    row.fail_reason = Some("gone".to_owned());
    row.created_at = 200;
    row.updated_at = 300;
    row.last_resolved_at = Some(400);
    row.last_verified_at = Some(500);
    row.next_check_at = Some(600);
    db.update_wanted(&row).await.unwrap();

    assert_eq!(
        db.wanted_by_key("new-key").await.unwrap(),
        Some(row.clone())
    );
    assert_eq!(db.wanted_by_key("old-key").await.unwrap(), None);
}

async fn page_dataset() -> Db {
    let db = db().await;
    for row in [
        paged(
            "unavailable-1",
            STATE_UNAVAILABLE,
            5,
            "zeta",
            "tv:5",
            "[\"stremio:tok\"]",
            None,
        ),
        paged("ready-1", STATE_READY, 10, "alpha", "tt:1", "[]", Some(500)),
        paged("ready-2", STATE_READY, 20, "beta", "tt:2", "[]", Some(50)),
        paged(
            "scouting-1",
            STATE_SCOUTING,
            30,
            "gamma",
            "tt:3",
            "[]",
            None,
        ),
        paged(
            "expander-1",
            STATE_EXPANDER,
            40,
            "delta",
            "tv:42",
            "[]",
            None,
        ),
    ] {
        db.insert_wanted(&row).await.unwrap();
    }
    db
}

#[tokio::test]
async fn wanted_page_leaves_expanders_out_unless_asked() {
    let db = page_dataset().await;

    let (rows, total) = db
        .wanted_page(None, None, None, false, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(total, 4);
    assert_eq!(
        rows.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(),
        ["scouting-1", "ready-2", "ready-1", "unavailable-1"],
        "newest update first"
    );

    let (rows, total) = db
        .wanted_page(None, None, None, true, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(total, 5, "the expander counts when it is included");
    assert!(rows.iter().any(|w| w.key == "expander-1"));
}

#[tokio::test]
async fn wanted_page_filters_by_state_search_and_provenance_tag() {
    let db = page_dataset().await;

    let (rows, total) = db
        .wanted_page(Some(STATE_READY), None, None, false, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(sorted_keys(rows), ["ready-1", "ready-2"]);

    let (rows, total) = db
        .wanted_page(None, Some("tt:3"), None, false, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(
        (total, sorted_keys(rows)),
        (1, vec!["scouting-1".to_owned()])
    );

    let (rows, total) = db
        .wanted_page(None, Some("AL"), None, false, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(sorted_keys(rows), ["ready-1"], "the search ignores case");
    assert_eq!(total, 1);

    let (rows, total) = db
        .wanted_page(None, Some("lt"), None, true, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(
        sorted_keys(rows),
        ["expander-1"],
        "an expander is searchable once it is included"
    );
    assert_eq!(total, 1);

    let (rows, total) = db
        .wanted_page(None, Some("lt"), None, false, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(rows, [] as [infinidysk_db::watchtower::WantedItemRow; 0]);
    assert_eq!(total, 0);

    let (_, total) = db
        .wanted_page(None, Some("   "), None, false, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(total, 4, "a blank search is no condition at all");

    let (rows, total) = db
        .wanted_page(None, None, Some("stremio"), false, "updated", 0, 50)
        .await
        .unwrap();
    assert_eq!(
        (total, sorted_keys(rows)),
        (1, vec!["unavailable-1".to_owned()])
    );

    let (rows, total) = db
        .wanted_page(
            Some(STATE_READY),
            Some("tt:2"),
            Some("["),
            false,
            "updated",
            0,
            50,
        )
        .await
        .unwrap();
    assert_eq!((total, sorted_keys(rows)), (1, vec!["ready-2".to_owned()]));
}

#[tokio::test]
async fn wanted_page_sorts_by_the_three_named_orders_and_pages_by_offset() {
    let db = page_dataset().await;

    let (rows, _) = db
        .wanted_page(None, None, None, false, "title", 0, 50)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|w| w.title.as_str()).collect::<Vec<_>>(),
        ["alpha", "beta", "gamma", "zeta"]
    );

    let (rows, _) = db
        .wanted_page(None, None, None, false, "recheck", 0, 50)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(),
        ["ready-2", "ready-1", "scouting-1", "unavailable-1"],
        "the soonest check first, rows without one last"
    );

    let (rows, _) = db
        .wanted_page(None, None, None, false, "status", 0, 50)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(),
        ["unavailable-1", "scouting-1", "ready-2", "ready-1"]
    );

    let (rows, total) = db
        .wanted_page(None, None, None, false, "updated", 1, 2)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(),
        ["ready-2", "ready-1"]
    );
    assert_eq!(total, 4, "the total counts the whole filter, not the page");
}

#[tokio::test]
async fn wanted_keys_filtered_accepts_only_the_known_states() {
    let db = page_dataset().await;

    let mut keys = db
        .wanted_keys_filtered(Some(STATE_READY), None)
        .await
        .unwrap();
    keys.sort();
    assert_eq!(keys, ["ready-1", "ready-2"]);

    assert_eq!(
        db.wanted_keys_filtered(Some("bogus"), None)
            .await
            .unwrap()
            .len(),
        5,
        "an unknown state drops the condition instead of matching nothing"
    );

    let searched = db.wanted_keys_filtered(None, Some("al")).await.unwrap();
    assert_eq!(searched, ["ready-1"], "the search ignores case");

    assert_eq!(db.wanted_keys_filtered(None, None).await.unwrap().len(), 5);
    assert_eq!(
        db.wanted_keys_filtered(None, Some("  "))
            .await
            .unwrap()
            .len(),
        5
    );
}

#[tokio::test]
async fn counts_and_the_leaf_scan_skip_expanders() {
    let db = page_dataset().await;

    let mut counts = db.wanted_counts_by_state().await.unwrap();
    counts.sort();
    assert_eq!(
        counts,
        [
            (STATE_EXPANDER.to_owned(), 1),
            (STATE_READY.to_owned(), 2),
            (STATE_SCOUTING.to_owned(), 1),
            (STATE_UNAVAILABLE.to_owned(), 1),
        ]
    );

    let mut leaves = db.wanted_leaf_scan().await.unwrap();
    leaves.sort();
    assert_eq!(leaves.len(), 4);
    assert_eq!(
        leaves[0],
        (
            STATE_READY.to_owned(),
            "alpha".to_owned(),
            "tt:1".to_owned(),
            "[]".to_owned()
        )
    );
    assert!(!leaves.iter().any(|(_, title, _, _)| title == "delta"));
}

#[test]
fn a_bare_series_is_a_series_whose_content_id_names_no_season() {
    assert!(is_bare_series("series", "tv:42"));
    assert!(!is_bare_series("series", "tv:42:1"));
    assert!(!is_bare_series("movie", "tt:1"));
    assert!(!is_bare_series("season", "tv:42"));
    assert!(is_bare_series("series", "42"));
}
