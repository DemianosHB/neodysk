//! The fork's `play_cache` table (migration 0055): what the play routes keep across
//! restarts. Values are opaque blobs that carry their own version; times are unix ms.

use crate::{Db, Error, Pool, on};

/// What a row holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The videos an archive inspection found in a release.
    Inspection,
    /// The posted geometry a provider quorum measured.
    Geometry,
}

impl Kind {
    const fn code(self) -> i16 {
        match self {
            Self::Inspection => 1,
            Self::Geometry => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Row {
    pub key: String,
    pub value: Vec<u8>,
    pub expires_at: i64,
}

impl Db {
    pub async fn play_cache_put(
        &self,
        kind: Kind,
        key: &str,
        value: &[u8],
        expires_at: i64,
    ) -> Result<(), Error> {
        let _writing = self.write_permit().await;
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO play_cache (kind, key, value, expires_at) VALUES ($1, $2, $3, $4) \
                 ON CONFLICT(kind, key) DO UPDATE SET value = $3, expires_at = $4",
            )
            .bind(kind.code())
            .bind(key)
            .bind(value)
            .bind(expires_at)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// The value of a row that has not expired at `now`.
    pub async fn play_cache_get(
        &self,
        kind: Kind,
        key: &str,
        now: i64,
    ) -> Result<Option<Vec<u8>>, Error> {
        Ok(on!(self, pool => sqlx::query_scalar(
                "SELECT value FROM play_cache WHERE kind = $1 AND key = $2 AND expires_at > $3",
            )
            .bind(kind.code())
            .bind(key)
            .bind(now)
            .fetch_optional(pool)
            .await?))
    }

    /// Every row of a kind that has not expired at `now`.
    pub async fn play_cache_all(&self, kind: Kind, now: i64) -> Result<Vec<Row>, Error> {
        Ok(on!(self, pool => sqlx::query_as(
                "SELECT key, value, expires_at FROM play_cache WHERE kind = $1 AND expires_at > $2",
            )
            .bind(kind.code())
            .bind(now)
            .fetch_all(pool)
            .await?))
    }

    /// Drops the rows expired at `now`, and of each kind all but the `keep` that live
    /// longest. Returns how many rows went.
    pub async fn play_cache_prune(&self, now: i64, keep: i64) -> Result<u64, Error> {
        let _writing = self.write_permit().await;
        Ok(on!(self, pool => {
            let mut gone = sqlx::query("DELETE FROM play_cache WHERE expires_at <= $1")
                .bind(now)
                .execute(pool)
                .await?
                .rows_affected();
            for kind in [Kind::Inspection, Kind::Geometry] {
                gone += sqlx::query(
                    "DELETE FROM play_cache WHERE kind = $1 AND key NOT IN \
                     (SELECT key FROM play_cache WHERE kind = $1 \
                      ORDER BY expires_at DESC, key LIMIT $2)",
                )
                .bind(kind.code())
                .bind(keep)
                .execute(pool)
                .await?
                .rows_affected();
            }
            gone
        }))
    }
}
