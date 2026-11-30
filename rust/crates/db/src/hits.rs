//! v1-fork #63: persisted per-indexer API/download hits (v1 `IndexerApiHits`, migration
//! 0020), so the hit counters survive a restart. Unix-millisecond stamps;
//! `hit_type` 0 = search, 1 = download.

use crate::{Db, Error, Pool, on};

/// One persisted hit row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiHitRow {
    pub indexer_name: String,
    pub hit_type: i16,
    /// Unix milliseconds.
    pub accessed_at: i64,
}

impl Db {
    /// v1 `IndexerApiHits` insert. Callers treat this as best-effort and log on error:
    /// the in-memory tracker keeps working when the write fails.
    pub async fn record_api_hit(
        &self,
        indexer_name: &str,
        hit_type: i16,
        accessed_at_ms: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO indexer_api_hits (indexer_name, hit_type, accessed_at) \
                 VALUES ($1, $2, $3)",
            )
            .bind(indexer_name)
            .bind(hit_type)
            .bind(accessed_at_ms)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// Every hit at or after `since_ms`, oldest first — the hydration read after a restart.
    pub async fn api_hits_since(&self, since_ms: i64) -> Result<Vec<ApiHitRow>, Error> {
        let rows = on!(self, pool => {
            sqlx::query_as::<_, (String, i16, i64)>(
                "SELECT indexer_name, hit_type, accessed_at FROM indexer_api_hits \
                 WHERE accessed_at >= $1 ORDER BY accessed_at",
            )
            .bind(since_ms)
            .fetch_all(pool)
            .await
        })?;
        Ok(rows
            .into_iter()
            .map(|(indexer_name, hit_type, accessed_at)| ApiHitRow {
                indexer_name,
                hit_type,
                accessed_at,
            })
            .collect())
    }

    /// Deletes hits older than `before_ms`; returns how many rows went.
    pub async fn prune_api_hits_before(&self, before_ms: i64) -> Result<u64, Error> {
        let n = on!(self, pool => {
            sqlx::query("DELETE FROM indexer_api_hits WHERE accessed_at < $1")
                .bind(before_ms)
                .execute(pool)
                .await?
                .rows_affected()
        });
        Ok(n)
    }
}
