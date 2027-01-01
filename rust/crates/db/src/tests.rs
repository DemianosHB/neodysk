use std::time::Duration;

use super::*;
use crate::health::NEXT_HEALTH_WORK;

/// Reads in a transaction while another connection writes, then writes.
async fn read_then_write(pool: &sqlx::SqlitePool, begin: &'static str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with(begin).await?;
    sqlx::query("SELECT COUNT(*) FROM t")
        .execute(&mut *tx)
        .await?;
    let other = pool.clone();
    let mut writer = Some(tokio::spawn(async move {
        sqlx::query("INSERT INTO t VALUES (1)")
            .execute(&other)
            .await
    }));
    if begin == "BEGIN" {
        // A deferred read holds no write lock, so the other writer commits first.
        writer
            .take()
            .expect("spawned")
            .await
            .expect("writer task")?;
    } else {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let wrote = sqlx::query("INSERT INTO t VALUES (2)")
        .execute(&mut *tx)
        .await;
    if wrote.is_ok() {
        tx.commit().await?;
    }
    if let Some(writer) = writer {
        writer.await.expect("writer task")?;
    }
    wrote.map(drop)
}

/// The query plan of `sql` on a new SQLite database, one row per step.
async fn plan(sql: &str, binds: &[i64]) -> Vec<String> {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let Pool::Sqlite(pool) = &db.pool else {
        unreachable!("the test opens SQLite")
    };
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    let mut query = sqlx::query_as(sqlx::AssertSqlSafe(explain));
    for bind in binds {
        query = query.bind(*bind);
    }
    let plan: Vec<(i64, i64, i64, String)> = query.fetch_all(pool).await.expect("plan");
    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    plan.into_iter().map(|row| row.3).collect()
}

#[tokio::test]
async fn next_health_work_reads_one_index_entry_per_state_and_reason() {
    let steps = plan(
        NEXT_HEALTH_WORK,
        &[ItemKind::Directory as i64, 10, 1, 1, 10],
    )
    .await;
    let keys = "INDEX items_health_work (health_state=? AND recheck_requested=?)";
    assert!(
        steps
            .iter()
            .any(|step| step.starts_with("SEARCH w ") && step.ends_with(keys)),
        "{steps:?}"
    );
    assert!(
        steps
            .iter()
            .any(|step| step.starts_with("SEARCH items ") && step.ends_with("(id=?)")),
        "{steps:?}"
    );
    // Only the final sort across the 32 candidates may need a temporary tree.
    let sorts = steps.iter().filter(|step| step.contains("TEMP B-TREE"));
    assert!(sorts.count() <= 1, "{steps:?}");
}

#[tokio::test]
async fn the_health_summary_reads_its_index() {
    let plan = plan(HEALTH_SUMMARY, &[ItemKind::Directory as i64]).await;
    assert_eq!(plan, ["SCAN items USING INDEX items_health_summary"]);
}

/// The Health page refreshes this list on every health event, so it must not scan the
/// library.
#[tokio::test]
async fn the_files_in_one_state_are_read_through_the_summary_index() {
    let search = "SEARCH items USING INDEX items_health_summary (health_state=?)";
    let state = HealthState::ActionNeeded as i64;
    let directory = ItemKind::Directory as i64;
    assert_eq!(plan(STATE_COUNT, &[state, directory]).await, [search]);
    let ids = plan(STATE_IDS, &[state, directory]).await;
    assert_eq!(ids[0], search, "{ids:?}");
    let page = plan(STATE_PAGE, &[state, directory, 50, 0, 3]).await;
    assert!(page.iter().any(|step| step == search), "{page:?}");
    assert!(!page.iter().any(|step| step == "SCAN items"), "{page:?}");
}

#[tokio::test]
async fn the_files_awaiting_a_user_request_are_read_through_their_index() {
    let plan = plan(AWAITING_USER_ACTION, &[0, 3, 4, 5]).await;
    assert_eq!(
        plan,
        ["SEARCH items USING INDEX items_user_action (health_state=?)"]
    );
}

#[tokio::test]
async fn a_read_then_write_survives_a_concurrent_sqlite_writer() {
    let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let Pool::Sqlite(pool) = &db.pool else {
        unreachable!("the test opens SQLite")
    };
    sqlx::query("CREATE TABLE t (x INTEGER)")
        .execute(pool)
        .await
        .expect("create");

    let deferred = read_then_write(pool, "BEGIN")
        .await
        .expect_err("snapshot is stale");
    let code = deferred
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code);
    assert_eq!(code.as_deref(), Some("517"), "{deferred}");
    read_then_write(pool, db.begin_write())
        .await
        .expect("an immediate transaction waits for the other writer");

    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}
