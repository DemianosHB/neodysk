//! Migration 0020 tables: `indexer_api_hits` and `nzb_resolution_groups` (#63), exercised
//! across a reconnect ("restart") on SQLite.

use infinidysk_core::ItemId;
use infinidysk_db::Db;
use infinidysk_db::hits::ApiHitRow;
use infinidysk_db::resolution::ResolutionGroupRow;

#[tokio::test]
async fn api_hits_and_resolution_groups_survive_a_reconnect() {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let url = format!("sqlite:{}", path.display());

    let db = Db::connect(&url).await.expect("connect");
    db.record_api_hit("idx", 0, 1_000).await.expect("record");
    db.record_api_hit("idx", 1, 2_000).await.expect("record");
    db.record_api_hit("old", 0, 500).await.expect("record");
    let group = ResolutionGroupRow {
        id: uuid::Uuid::new_v4(),
        r#type: "movie".into(),
        profile_token: "tok".into(),
        search_id: "tt1".into(),
        candidates_json: "[{}]".into(),
        tokens_json: "[\"ab\"]".into(),
        created_at: 3_000,
    };
    db.save_resolution_group(&group).await.expect("save");

    // Pruning is additive and bounded by the cutoff.
    assert_eq!(db.prune_api_hits_before(1_000).await.expect("prune"), 1);
    assert_eq!(
        db.prune_resolution_groups_before(3_000)
            .await
            .expect("prune"),
        0
    );
    drop(db);

    // Reconnect = restart: the remaining rows are still there.
    let db = Db::connect(&url).await.expect("reconnect");
    let hits = db.api_hits_since(1_000).await.expect("load hits");
    assert_eq!(
        hits,
        vec![
            ApiHitRow {
                indexer_name: "idx".into(),
                hit_type: 0,
                accessed_at: 1_000,
            },
            ApiHitRow {
                indexer_name: "idx".into(),
                hit_type: 1,
                accessed_at: 2_000,
            },
        ]
    );
    assert_eq!(db.api_hits_since(0).await.expect("load all").len(), 2);
    let groups = db.resolution_groups_since(0).await.expect("load groups");
    assert_eq!(groups, vec![group.clone()]);
    assert_eq!(
        db.prune_resolution_groups_before(3_001)
            .await
            .expect("prune"),
        1
    );
    let remaining = db.resolution_groups_since(0).await.expect("load groups");
    assert_eq!(remaining, Vec::<ResolutionGroupRow>::new());
}
