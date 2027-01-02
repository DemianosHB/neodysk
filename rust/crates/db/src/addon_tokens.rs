//! #794: per-person access tokens for the addon and the Newznab adapter (migration 0040). A
//! row never holds the token itself, only its SHA-256, so a leaked database does not leak
//! access. A token stands for one search profile, so revoking it ends one person's access
//! and leaves the profile and every other token alone.

use infinidysk_core::link::Limits;
use sqlx::FromRow;
use uuid::Uuid;

use crate::{Db, Error, Pool, on};

/// One access token as stored; the raw token is not recoverable.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct AddonToken {
    pub id: Uuid,
    /// Who the token is for ("Anna's TV"); shown in Sessions and the Watchdog log.
    pub label: String,
    /// The `token` of the search profile the token searches with.
    pub profile_token: String,
    /// Lowercase hex SHA-256 of the raw token.
    pub token_hash: String,
    /// Unix milliseconds.
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// Set once the token is revoked; it then answers like an unknown one.
    pub revoked_at: Option<i64>,
    /// Limits of the link (#1383); 0 means none.
    pub max_streams: i64,
    pub max_bytes_per_sec: i64,
    pub monthly_bytes: i64,
    /// Unix milliseconds the link ends.
    pub expires_at: Option<i64>,
}

impl AddonToken {
    /// Whether the token still opens the addon: not revoked.
    #[must_use]
    pub const fn usable(&self) -> bool {
        self.revoked_at.is_none()
    }

    /// The link's limits as the meter applies them.
    #[must_use]
    pub fn limits(&self) -> Limits {
        Limits {
            max_streams: u32::try_from(self.max_streams).unwrap_or(0),
            max_bytes_per_sec: u64::try_from(self.max_bytes_per_sec).unwrap_or(0),
            monthly_bytes: u64::try_from(self.monthly_bytes).unwrap_or(0),
            expires_at: self.expires_at,
        }
    }
}

impl Db {
    /// Stores a new access token by the hash of its raw value.
    pub async fn create_addon_token(
        &self,
        id: Uuid,
        label: &str,
        profile_token: &str,
        token_hash: &str,
        now_ms: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO addon_tokens (id, label, profile_token, token_hash, created_at) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(label)
            .bind(profile_token)
            .bind(token_hash)
            .bind(now_ms)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// Every access token, newest first, revoked ones included so the page can show them.
    pub async fn addon_tokens(&self) -> Result<Vec<AddonToken>, Error> {
        Ok(on!(self, pool => {
            sqlx::query_as::<_, AddonToken>(
                "SELECT id, label, profile_token, token_hash, created_at, last_used_at, \
                 revoked_at, max_streams, max_bytes_per_sec, monthly_bytes, expires_at \
                 FROM addon_tokens ORDER BY created_at DESC, id",
            )
            .fetch_all(pool)
            .await?
        }))
    }

    /// Changes a link's label and limits. `false` when there is no usable token.
    pub async fn update_addon_token(
        &self,
        id: Uuid,
        label: &str,
        limits: Limits,
    ) -> Result<bool, Error> {
        let bytes = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        Ok(on!(self, pool => {
            sqlx::query(
                "UPDATE addon_tokens SET label = $2, max_streams = $3, max_bytes_per_sec = $4, \
                 monthly_bytes = $5, expires_at = $6 WHERE id = $1 AND revoked_at IS NULL",
            )
            .bind(id)
            .bind(label)
            .bind(i64::from(limits.max_streams))
            .bind(bytes(limits.max_bytes_per_sec))
            .bind(bytes(limits.monthly_bytes))
            .bind(limits.expires_at)
            .execute(pool)
            .await?
            .rows_affected()
        }) == 1)
    }

    /// Adds `bytes` to what a link used in `month`.
    pub async fn add_addon_usage(&self, id: Uuid, month: i32, bytes: u64) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO addon_usage (token_id, month, bytes) VALUES ($1, $2, $3) \
                 ON CONFLICT (token_id, month) DO UPDATE SET bytes = addon_usage.bytes + excluded.bytes",
            )
            .bind(id)
            .bind(i64::from(month))
            .bind(i64::try_from(bytes).unwrap_or(i64::MAX))
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// What every link used in `month`.
    pub async fn addon_usage(&self, month: i32) -> Result<Vec<(Uuid, u64)>, Error> {
        let rows: Vec<(Uuid, i64)> = on!(self, pool => {
            sqlx::query_as("SELECT token_id, bytes FROM addon_usage WHERE month = $1")
                .bind(i64::from(month))
                .fetch_all(pool)
                .await?
        });
        Ok(rows
            .into_iter()
            .map(|(id, bytes)| (id, u64::try_from(bytes).unwrap_or(0)))
            .collect())
    }

    /// Revokes a token for good. `false` when there is none or it was revoked already.
    pub async fn revoke_addon_token(&self, id: Uuid, now_ms: i64) -> Result<bool, Error> {
        self.delete_scrobble_accounts_of(id).await?;
        Ok(on!(self, pool => {
            sqlx::query(
                "UPDATE addon_tokens SET revoked_at = $2 WHERE id = $1 AND revoked_at IS NULL",
            )
            .bind(id)
            .bind(now_ms)
            .execute(pool)
            .await?
            .rows_affected()
        }) == 1)
    }

    /// Removes a token's row, revoked or not. `false` when there is none.
    pub async fn delete_addon_token(&self, id: Uuid) -> Result<bool, Error> {
        self.delete_scrobble_accounts_of(id).await?;
        on!(self, pool => {
            sqlx::query("DELETE FROM addon_usage WHERE token_id = $1")
                .bind(id)
                .execute(pool)
                .await?;
            Ok::<_, Error>(())
        })?;
        Ok(on!(self, pool => {
            sqlx::query("DELETE FROM addon_tokens WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await?
                .rows_affected()
        }) == 1)
    }

    async fn delete_scrobble_accounts_of(&self, id: Uuid) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("DELETE FROM scrobble_accounts WHERE token_id = $1")
                .bind(id)
                .execute(pool)
                .await?;
            Ok::<_, Error>(())
        })
    }

    /// Records that a token opened the addon.
    pub async fn touch_addon_token(&self, id: Uuid, now_ms: i64) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("UPDATE addon_tokens SET last_used_at = $2 WHERE id = $1")
                .bind(id)
                .bind(now_ms)
                .execute(pool)
                .await?;
            Ok::<_, Error>(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash_nntp_token;

    async fn db() -> Db {
        Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!("infinidysk-addon-tokens-{}.sqlite", Uuid::new_v4()))
                .display()
        ))
        .await
        .expect("sqlite db")
    }

    #[tokio::test]
    async fn a_token_is_stored_by_hash_listed_newest_first_and_revoked_once() {
        let db = db().await;
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        db.create_addon_token(first, "Anna", "prof", &hash_nntp_token("a"), 1)
            .await
            .unwrap();
        db.create_addon_token(second, "Ben", "prof", &hash_nntp_token("b"), 2)
            .await
            .unwrap();
        let listed = db.addon_tokens().await.unwrap();
        assert_eq!(
            listed.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(),
            ["Ben", "Anna"]
        );
        assert!(listed.iter().all(AddonToken::usable));
        assert_eq!(listed[1].token_hash, hash_nntp_token("a"));
        // The hash is unique: the same raw token cannot be stored twice.
        assert!(
            db.create_addon_token(Uuid::new_v4(), "Dup", "prof", &hash_nntp_token("a"), 3)
                .await
                .is_err()
        );

        assert!(db.revoke_addon_token(first, 9).await.unwrap());
        assert!(
            !db.revoke_addon_token(first, 10).await.unwrap(),
            "only once"
        );
        assert!(!db.revoke_addon_token(Uuid::new_v4(), 10).await.unwrap());
        let listed = db.addon_tokens().await.unwrap();
        let anna = listed.iter().find(|t| t.id == first).unwrap();
        assert_eq!((anna.revoked_at, anna.usable()), (Some(9), false));
        assert!(listed.iter().find(|t| t.id == second).unwrap().usable());

        db.touch_addon_token(second, 77).await.unwrap();
        let ben = db.addon_tokens().await.unwrap();
        assert_eq!(
            ben.iter().find(|t| t.id == second).unwrap().last_used_at,
            Some(77)
        );
        assert!(db.delete_addon_token(first).await.unwrap());
        assert!(!db.delete_addon_token(first).await.unwrap());
        assert_eq!(db.addon_tokens().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn limits_are_stored_and_usage_adds_up_per_month() {
        let db = db().await;
        let id = Uuid::new_v4();
        db.create_addon_token(id, "Anna", "prof", &hash_nntp_token("a"), 1)
            .await
            .unwrap();
        assert_eq!(
            db.addon_tokens().await.unwrap()[0].limits(),
            Limits::default()
        );
        let limits = Limits {
            max_streams: 1,
            max_bytes_per_sec: 2_000_000,
            monthly_bytes: 3_000_000_000,
            expires_at: Some(9),
        };
        assert!(
            db.update_addon_token(id, "Anna's TV", limits)
                .await
                .unwrap()
        );
        let row = &db.addon_tokens().await.unwrap()[0];
        assert_eq!((row.label.as_str(), row.limits()), ("Anna's TV", limits));

        db.add_addon_usage(id, 202_701, 5).await.unwrap();
        db.add_addon_usage(id, 202_701, 6).await.unwrap();
        db.add_addon_usage(id, 202_702, 1).await.unwrap();
        assert_eq!(db.addon_usage(202_701).await.unwrap(), [(id, 11)]);
        assert!(db.delete_addon_token(id).await.unwrap());
        assert_eq!(db.addon_usage(202_701).await.unwrap(), []);
        assert!(!db.update_addon_token(id, "x", limits).await.unwrap());
    }
}
