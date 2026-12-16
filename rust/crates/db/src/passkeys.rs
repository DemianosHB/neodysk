//! #823: passkeys (WebAuthn) of local accounts (migration 0042). The `credential` column is
//! the serialized authenticator credential; it carries a public key and a signature counter,
//! nothing that signs in by itself.

use sqlx::FromRow;

use crate::{Db, Error, Pool, on};

/// One registered passkey as stored.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct PasskeyRow {
    /// The credential id, base64url without padding.
    pub id: String,
    pub username: String,
    /// What the person called it ("Laptop", "Phone").
    pub label: String,
    /// The serialized credential.
    pub credential: String,
    /// Unix milliseconds.
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

impl Db {
    /// Stores a passkey. `false` when the credential id is registered already (to anyone).
    pub async fn add_passkey(&self, row: &PasskeyRow) -> Result<bool, Error> {
        let sql = "INSERT INTO passkeys (id, username, label, credential, created_at) \
                   VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(&row.id)
            .bind(&row.username)
            .bind(&row.label)
            .bind(&row.credential)
            .bind(row.created_at)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// An account's passkeys, oldest first.
    pub async fn passkeys(&self, username: &str) -> Result<Vec<PasskeyRow>, Error> {
        let sql = "SELECT id, username, label, credential, created_at, last_used_at \
                   FROM passkeys WHERE username = $1 ORDER BY created_at, id";
        Ok(on!(self, pool => sqlx::query_as(sql)
            .bind(username)
            .fetch_all(pool)
            .await?))
    }

    /// Saves the credential after a sign-in (its counter moved) and the time of use.
    pub async fn passkey_used(&self, id: &str, credential: &str, at: i64) -> Result<(), Error> {
        let sql = "UPDATE passkeys SET credential = $1, last_used_at = $2 WHERE id = $3";
        on!(self, pool => sqlx::query(sql)
            .bind(credential)
            .bind(at)
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// Removes one passkey of an account and bumps the account's session epoch, so its
    /// sessions end. `false` when it has no such passkey.
    pub async fn remove_passkey(&self, username: &str, id: &str) -> Result<bool, Error> {
        let done = on!(self, pool => sqlx::query("DELETE FROM passkeys WHERE id = $1 AND username = $2")
            .bind(id)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        if done == 1 {
            self.bump_session_epoch(username).await?;
        }
        Ok(done == 1)
    }

    /// Removes every passkey of an account (an admin reset) and bumps its session epoch.
    /// The number removed.
    pub async fn clear_passkeys(&self, username: &str) -> Result<u64, Error> {
        let done = on!(self, pool => sqlx::query("DELETE FROM passkeys WHERE username = $1")
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        if done > 0 {
            self.bump_session_epoch(username).await?;
        }
        Ok(done)
    }

    /// How many passkeys each account holds, for accounts that hold any.
    pub async fn passkey_counts(&self) -> Result<Vec<(String, i64)>, Error> {
        let sql = "SELECT username, COUNT(*) FROM passkeys GROUP BY username";
        Ok(on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?))
    }

    /// Ends the account's sessions: the epoch is part of their signature.
    pub async fn bump_session_epoch(&self, username: &str) -> Result<(), Error> {
        let sql = "UPDATE accounts SET totp_epoch = totp_epoch + 1 WHERE username = $1";
        on!(self, pool => sqlx::query(sql).bind(username).execute(pool).await?.rows_affected());
        Ok(())
    }
}
