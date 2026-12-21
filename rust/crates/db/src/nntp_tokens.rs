//! #570: scoped, revocable tokens for the NNTP listener (migration 0038). A row never holds
//! the token itself, only its SHA-256, so a leaked database does not leak access.

use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{Db, Error, Pool, on};

/// One token as stored; the raw token is not recoverable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NntpToken {
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    /// Most downstream connections the token may hold at once; 0 is no limit of its own.
    pub max_connections: u32,
    /// Unix milliseconds.
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub last_used_at: Option<i64>,
}

impl NntpToken {
    /// Whether the token may sign in: switched on and not revoked.
    #[must_use]
    pub const fn usable(&self) -> bool {
        self.enabled && self.revoked_at.is_none()
    }
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    name: String,
    enabled: bool,
    max_connections: i32,
    created_at: i64,
    revoked_at: Option<i64>,
    last_used_at: Option<i64>,
}

impl From<Row> for NntpToken {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            name: r.name,
            enabled: r.enabled,
            max_connections: u32::try_from(r.max_connections).unwrap_or(0),
            created_at: r.created_at,
            revoked_at: r.revoked_at,
            last_used_at: r.last_used_at,
        }
    }
}

macro_rules! select_tokens {
    ($tail:literal) => {
        concat!(
            "SELECT id, name, enabled, max_connections, created_at, revoked_at, last_used_at \
             FROM nntp_tokens ",
            $tail
        )
    };
}

/// The lowercase hex SHA-256 a raw token is stored and looked up by. A token is 256 random
/// bits, so a plain hash is enough: there is nothing to guess and nothing to stretch.
#[must_use]
pub fn hash_nntp_token(raw: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(raw.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

impl Db {
    /// Stores a new token by the hash of its raw value. `max_connections` 0 is no limit.
    pub async fn create_nntp_token(
        &self,
        id: Uuid,
        name: &str,
        token_hash: &str,
        max_connections: u32,
        now_ms: i64,
    ) -> Result<(), Error> {
        let max = i32::try_from(max_connections).unwrap_or(i32::MAX);
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO nntp_tokens \
                 (id, name, token_hash, enabled, max_connections, created_at) \
                 VALUES ($1, $2, $3, TRUE, $4, $5)",
            )
            .bind(id)
            .bind(name)
            .bind(token_hash)
            .bind(max)
            .bind(now_ms)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// Every token, newest first, revoked ones included so the page can show them.
    pub async fn nntp_tokens(&self) -> Result<Vec<NntpToken>, Error> {
        let rows = on!(self, pool => {
            sqlx::query_as::<_, Row>(select_tokens!("ORDER BY created_at DESC, id"))
                .fetch_all(pool)
                .await
        })?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// The token a raw value hashes to, usable or not; the caller checks
    /// [`NntpToken::usable`]. Read per sign-in, so a revocation applies at once.
    pub async fn nntp_token_by_hash(&self, token_hash: &str) -> Result<Option<NntpToken>, Error> {
        let row = on!(self, pool => {
            sqlx::query_as::<_, Row>(select_tokens!("WHERE token_hash = $1"))
                .bind(token_hash)
                .fetch_optional(pool)
                .await
        })?;
        Ok(row.map(Into::into))
    }

    /// One token by id, usable or not; the caller checks [`NntpToken::usable`]. Open sessions
    /// re-read this every few seconds, so it is a primary-key lookup.
    pub async fn nntp_token(&self, id: Uuid) -> Result<Option<NntpToken>, Error> {
        let row = on!(self, pool => {
            sqlx::query_as::<_, Row>(select_tokens!("WHERE id = $1"))
                .bind(id)
                .fetch_optional(pool)
                .await
        })?;
        Ok(row.map(Into::into))
    }

    /// Renames a token and sets its switch and connection limit. `false` when it is gone or
    /// revoked: a revoked token is not brought back.
    pub async fn update_nntp_token(
        &self,
        id: Uuid,
        name: &str,
        enabled: bool,
        max_connections: u32,
    ) -> Result<bool, Error> {
        let max = i32::try_from(max_connections).unwrap_or(i32::MAX);
        let done = on!(self, pool => {
            sqlx::query(
                "UPDATE nntp_tokens SET name = $2, enabled = $3, max_connections = $4 \
                 WHERE id = $1 AND revoked_at IS NULL",
            )
            .bind(id)
            .bind(name)
            .bind(enabled)
            .bind(max)
            .execute(pool)
            .await?
            .rows_affected()
        });
        Ok(done == 1)
    }

    /// Revokes a token for good. `false` when it is gone or already revoked.
    pub async fn revoke_nntp_token(&self, id: Uuid, now_ms: i64) -> Result<bool, Error> {
        let done = on!(self, pool => {
            sqlx::query(
                "UPDATE nntp_tokens SET enabled = FALSE, revoked_at = $2 \
                 WHERE id = $1 AND revoked_at IS NULL",
            )
            .bind(id)
            .bind(now_ms)
            .execute(pool)
            .await?
            .rows_affected()
        });
        Ok(done == 1)
    }

    /// Removes a token's row. `false` when it is gone.
    pub async fn delete_nntp_token(&self, id: Uuid) -> Result<bool, Error> {
        let done = on!(self, pool => {
            sqlx::query("DELETE FROM nntp_tokens WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await?
                .rows_affected()
        });
        Ok(done == 1)
    }

    /// Records that a token signed in.
    pub async fn touch_nntp_token(&self, id: Uuid, now_ms: i64) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("UPDATE nntp_tokens SET last_used_at = $2 WHERE id = $1")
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

    async fn db() -> Db {
        Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!("infinidysk-nntp-tokens-{}.sqlite", Uuid::new_v4()))
                .display()
        ))
        .await
        .expect("sqlite db")
    }

    #[test]
    fn the_hash_is_lowercase_hex_sha256() {
        assert_eq!(
            hash_nntp_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn a_token_is_found_by_its_hash_and_never_stores_the_raw_value() {
        let db = db().await;
        let (id, raw) = (Uuid::new_v4(), "raw-token-value");
        db.create_nntp_token(id, "sab", &hash_nntp_token(raw), 4, 10)
            .await
            .unwrap();
        let found = db
            .nntp_token_by_hash(&hash_nntp_token(raw))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((found.id, found.name.as_str()), (id, "sab"));
        assert_eq!((found.max_connections, found.usable()), (4, true));
        assert!(db.nntp_token_by_hash(raw).await.unwrap().is_none());
        assert!(
            db.nntp_token_by_hash(&hash_nntp_token("other"))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn revoking_applies_to_the_next_lookup_and_cannot_be_undone() {
        let db = db().await;
        let id = Uuid::new_v4();
        let hash = hash_nntp_token("t");
        db.create_nntp_token(id, "a", &hash, 0, 1).await.unwrap();
        assert!(db.revoke_nntp_token(id, 5).await.unwrap());
        let row = db.nntp_token_by_hash(&hash).await.unwrap().unwrap();
        assert_eq!((row.usable(), row.revoked_at), (false, Some(5)));
        // Revoking twice, or re-enabling a revoked token, changes nothing.
        assert!(!db.revoke_nntp_token(id, 9).await.unwrap());
        assert!(!db.update_nntp_token(id, "a", true, 0).await.unwrap());
        let row = db.nntp_token_by_hash(&hash).await.unwrap().unwrap();
        assert_eq!((row.usable(), row.revoked_at), (false, Some(5)));
    }

    #[tokio::test]
    async fn a_token_can_be_renamed_switched_off_listed_and_deleted() {
        let db = db().await;
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        db.create_nntp_token(first, "first", &hash_nntp_token("1"), 0, 1)
            .await
            .unwrap();
        db.create_nntp_token(second, "second", &hash_nntp_token("2"), 2, 2)
            .await
            .unwrap();
        assert!(
            db.update_nntp_token(first, "renamed", false, 7)
                .await
                .unwrap()
        );
        db.touch_nntp_token(first, 99).await.unwrap();
        let rows = db.nntp_tokens().await.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            [second, first],
            "newest first"
        );
        let first_row = &rows[1];
        assert_eq!(first_row.name, "renamed");
        assert_eq!(
            (
                first_row.enabled,
                first_row.max_connections,
                first_row.usable()
            ),
            (false, 7, false)
        );
        assert_eq!(first_row.last_used_at, Some(99));
        assert!(db.delete_nntp_token(first).await.unwrap());
        assert!(!db.delete_nntp_token(first).await.unwrap());
        assert_eq!(db.nntp_tokens().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn two_tokens_cannot_share_a_hash() {
        let db = db().await;
        let hash = hash_nntp_token("same");
        db.create_nntp_token(Uuid::new_v4(), "a", &hash, 0, 1)
            .await
            .unwrap();
        assert!(
            db.create_nntp_token(Uuid::new_v4(), "b", &hash, 0, 2)
                .await
                .is_err()
        );
    }
}
