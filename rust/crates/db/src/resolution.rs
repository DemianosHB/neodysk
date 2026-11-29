//! v1-fork #63: persisted play-token / NZB resolution groups (v1 `NzbResolutionGroups`,
//! migration 0020), so play URLs survive a restart. `created_at` is Unix milliseconds;
//! `candidates_json`/`tokens_json` are opaque JSON text — the profiles crate owns their
//! (de)serialization.

use uuid::Uuid;

use crate::{Db, Error, Pool, on};

/// One persisted resolution group row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolutionGroupRow {
    pub id: Uuid,
    pub r#type: String,
    pub profile_token: String,
    pub search_id: String,
    pub candidates_json: String,
    pub tokens_json: String,
    /// Unix milliseconds.
    pub created_at: i64,
}

impl Db {
    /// v1 `NzbResolutionCache.AddGroupAsync` persist half. Best-effort: callers log on
    /// error, the in-memory entry still works.
    pub async fn save_resolution_group(&self, row: &ResolutionGroupRow) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO nzb_resolution_groups \
                 (id, type, profile_token, search_id, candidates_json, tokens_json, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(row.id)
            .bind(&row.r#type)
            .bind(&row.profile_token)
            .bind(&row.search_id)
            .bind(&row.candidates_json)
            .bind(&row.tokens_json)
            .bind(row.created_at)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// Groups created at or after `since_ms`, oldest first — the hydration read (v1
    /// `HydrateAsync`).
    pub async fn resolution_groups_since(
        &self,
        since_ms: i64,
    ) -> Result<Vec<ResolutionGroupRow>, Error> {
        let rows = on!(self, pool => {
            sqlx::query_as::<_, (Uuid, String, String, String, String, String, i64)>(
                "SELECT id, type, profile_token, search_id, candidates_json, tokens_json, created_at \
                 FROM nzb_resolution_groups WHERE created_at >= $1 ORDER BY created_at",
            )
            .bind(since_ms)
            .fetch_all(pool)
            .await
        })?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    r#type,
                    profile_token,
                    search_id,
                    candidates_json,
                    tokens_json,
                    created_at,
                )| {
                    ResolutionGroupRow {
                        id,
                        r#type,
                        profile_token,
                        search_id,
                        candidates_json,
                        tokens_json,
                        created_at,
                    }
                },
            )
            .collect())
    }

    /// Deletes groups created before `before_ms` (v1 `PurgeExpiredAsync`); returns how many
    /// rows went.
    pub async fn prune_resolution_groups_before(&self, before_ms: i64) -> Result<u64, Error> {
        let n = on!(self, pool => {
            sqlx::query("DELETE FROM nzb_resolution_groups WHERE created_at < $1")
                .bind(before_ms)
                .execute(pool)
                .await?
                .rows_affected()
        });
        Ok(n)
    }
}
