//! #580: the releases an indexer feed has listed (migration 0039), so a release never lists
//! twice across polls and an item queued from the list stays out of it.

use std::collections::HashMap;

use sqlx::FromRow;

use crate::{Db, Error, Pool, on};

/// What the database knows about one feed item of a category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedItemState {
    /// Unix milliseconds of the first poll that listed the item.
    pub first_seen: i64,
    /// The item was queued from the feed list.
    pub enqueued: bool,
}

#[derive(FromRow)]
struct Row {
    guid: String,
    first_seen: i64,
    enqueued: bool,
}

impl Db {
    /// Every item of `category` the database has seen, by guid.
    pub async fn feed_item_states(
        &self,
        category: &str,
    ) -> Result<HashMap<String, FeedItemState>, Error> {
        let rows = on!(self, pool => {
            sqlx::query_as::<_, Row>(
                "SELECT guid, first_seen, enqueued FROM feed_items WHERE category = $1",
            )
            .bind(category)
            .fetch_all(pool)
            .await
        })?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.guid,
                    FeedItemState {
                        first_seen: r.first_seen,
                        enqueued: r.enqueued,
                    },
                )
            })
            .collect())
    }

    /// Records that a poll listed these `(guid, title)` items. An item seen before keeps its
    /// first-seen time.
    pub async fn record_feed_items(
        &self,
        category: &str,
        items: &[(&str, &str)],
        now_ms: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            // One transaction, so a poll of a large feed is one write, not one per item.
            let mut tx = pool.begin().await?;
            for (guid, title) in items {
                sqlx::query(
                    "INSERT INTO feed_items (category, guid, title, first_seen) \
                     VALUES ($1, $2, $3, $4) ON CONFLICT (category, guid) DO NOTHING",
                )
                .bind(category)
                .bind(guid)
                .bind(title)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok::<_, Error>(())
        })
    }

    /// Marks an item as queued from the feed list, with the content hash of its NZB.
    pub async fn mark_feed_item_enqueued(
        &self,
        category: &str,
        guid: &str,
        title: &str,
        article_hash: Option<&str>,
        now_ms: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO feed_items (category, guid, title, first_seen, enqueued, article_hash) \
                 VALUES ($1, $2, $3, $4, TRUE, $5) \
                 ON CONFLICT (category, guid) DO UPDATE \
                 SET enqueued = TRUE, article_hash = EXCLUDED.article_hash",
            )
            .bind(category)
            .bind(guid)
            .bind(title)
            .bind(now_ms)
            .bind(article_hash)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// Whether an NZB with this content hash was already queued from a feed.
    pub async fn feed_article_hash_enqueued(&self, article_hash: &str) -> Result<bool, Error> {
        let found: Option<i32> = on!(self, pool => {
            sqlx::query_scalar(
                "SELECT 1 FROM feed_items WHERE article_hash = $1 AND enqueued LIMIT 1",
            )
            .bind(article_hash)
            .fetch_optional(pool)
            .await
        })?;
        Ok(found.is_some())
    }

    /// Forgets listed items that were never queued and were first seen before `before_ms`.
    /// Items that were queued stay, so a re-posted release does not list again.
    pub async fn prune_feed_items(&self, before_ms: i64) -> Result<u64, Error> {
        Ok(on!(self, pool => {
            sqlx::query("DELETE FROM feed_items WHERE NOT enqueued AND first_seen < $1")
                .bind(before_ms)
                .execute(pool)
                .await?
                .rows_affected()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    async fn db() -> Db {
        Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!("infinidysk-feed-items-{}.sqlite", Uuid::new_v4()))
                .display()
        ))
        .await
        .expect("sqlite db")
    }

    #[tokio::test]
    async fn an_item_keeps_its_first_seen_and_is_scoped_to_its_category() {
        let db = db().await;
        db.record_feed_items("tv", &[("g1", "One")], 100)
            .await
            .unwrap();
        db.record_feed_items("tv", &[("g1", "One"), ("g2", "Two")], 200)
            .await
            .unwrap();
        db.record_feed_items("movies", &[("g1", "One")], 300)
            .await
            .unwrap();
        let tv = db.feed_item_states("tv").await.unwrap();
        assert_eq!(tv.len(), 2);
        assert_eq!(tv["g1"].first_seen, 100);
        assert!(!tv["g1"].enqueued);
        assert_eq!(
            db.feed_item_states("movies").await.unwrap()["g1"].first_seen,
            300
        );
        db.close().await;
    }

    #[tokio::test]
    async fn a_large_batch_is_recorded_in_one_call_and_repeats_change_nothing() {
        let db = db().await;
        let titles: Vec<(String, String)> = (0..500)
            .map(|i| (format!("g{i}"), format!("T{i}")))
            .collect();
        let items: Vec<(&str, &str)> = titles
            .iter()
            .map(|(g, t)| (g.as_str(), t.as_str()))
            .collect();
        db.record_feed_items("tv", &items, 10).await.unwrap();
        db.record_feed_items("tv", &items, 99).await.unwrap();
        let tv = db.feed_item_states("tv").await.unwrap();
        assert_eq!(tv.len(), 500);
        assert!(tv.values().all(|s| s.first_seen == 10));
        db.close().await;
    }

    #[tokio::test]
    async fn marking_an_item_enqueued_keeps_it_and_remembers_its_hash() {
        let db = db().await;
        db.record_feed_items("tv", &[("g1", "One")], 100)
            .await
            .unwrap();
        db.mark_feed_item_enqueued("tv", "g1", "One", Some("abc"), 150)
            .await
            .unwrap();
        db.mark_feed_item_enqueued("tv", "g9", "Nine", None, 160)
            .await
            .unwrap();
        let tv = db.feed_item_states("tv").await.unwrap();
        assert!(tv["g1"].enqueued && tv["g9"].enqueued);
        assert_eq!(tv["g1"].first_seen, 100);
        assert!(db.feed_article_hash_enqueued("abc").await.unwrap());
        assert!(!db.feed_article_hash_enqueued("other").await.unwrap());
        db.close().await;
    }

    #[tokio::test]
    async fn pruning_drops_old_unqueued_items_only() {
        let db = db().await;
        db.record_feed_items("tv", &[("old", "Old"), ("kept", "Kept")], 10)
            .await
            .unwrap();
        db.mark_feed_item_enqueued("tv", "kept", "Kept", None, 20)
            .await
            .unwrap();
        db.record_feed_items("tv", &[("new", "New")], 500)
            .await
            .unwrap();
        assert_eq!(db.prune_feed_items(100).await.unwrap(), 1);
        let tv = db.feed_item_states("tv").await.unwrap();
        assert!(tv.contains_key("kept") && tv.contains_key("new") && !tv.contains_key("old"));
        db.close().await;
    }
}
