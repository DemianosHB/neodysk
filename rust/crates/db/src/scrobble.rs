//! #1381: the account a playback of one access token is reported to (migration 0057). A row
//! holds the service's OAuth pair, so it is as sensitive as the database itself. Revoking
//! or deleting the access token removes it.

use sqlx::FromRow;
use uuid::Uuid;

use crate::{Db, Error, Pool, on};

/// One connected scrobble account, keyed by access token and service.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct ScrobbleAccount {
    pub token_id: Uuid,
    /// `trakt`.
    pub service: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix milliseconds the access token ends.
    pub expires_at: i64,
    /// Playback is reported only while this is on.
    pub enabled: bool,
    /// The service refused the login; the account has to be connected again.
    pub disconnected: bool,
    /// Unix milliseconds this login was made; a refresh keeps it.
    pub connected_at: i64,
    /// Unix milliseconds.
    pub updated_at: i64,
}

const COLUMNS: &str = "token_id, service, access_token, refresh_token, expires_at, enabled, \
                       disconnected, connected_at, updated_at";

impl Db {
    /// Stores or replaces the account of `token_id` for its service.
    pub async fn save_scrobble_account(&self, account: &ScrobbleAccount) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO scrobble_accounts (token_id, service, access_token, refresh_token, \
                 expires_at, enabled, disconnected, updated_at, connected_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
                 ON CONFLICT (token_id, service) DO UPDATE SET access_token = $3, \
                 refresh_token = $4, expires_at = $5, enabled = $6, disconnected = $7, \
                 updated_at = $8, connected_at = $9",
            )
            .bind(account.token_id)
            .bind(&account.service)
            .bind(&account.access_token)
            .bind(&account.refresh_token)
            .bind(account.expires_at)
            .bind(account.enabled)
            .bind(account.disconnected)
            .bind(account.updated_at)
            .bind(account.connected_at)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    pub async fn scrobble_account(
        &self,
        token_id: Uuid,
        service: &str,
    ) -> Result<Option<ScrobbleAccount>, Error> {
        let sql =
            format!("SELECT {COLUMNS} FROM scrobble_accounts WHERE token_id = $1 AND service = $2");
        Ok(on!(self, pool => {
            sqlx::query_as::<_, ScrobbleAccount>(sqlx::AssertSqlSafe(sql))
                .bind(token_id)
                .bind(service)
                .fetch_optional(pool)
                .await?
        }))
    }

    /// Every connected account.
    pub async fn scrobble_accounts(&self) -> Result<Vec<ScrobbleAccount>, Error> {
        let sql = format!("SELECT {COLUMNS} FROM scrobble_accounts ORDER BY token_id, service");
        Ok(on!(self, pool => {
            sqlx::query_as::<_, ScrobbleAccount>(sqlx::AssertSqlSafe(sql))
                .fetch_all(pool)
                .await?
        }))
    }

    /// Stores refreshed tokens on the login they were refreshed from. Writes nothing when
    /// that login is gone or was replaced, and leaves the person's switch alone. `false`
    /// when nothing was written.
    pub async fn refresh_scrobble_tokens(&self, account: &ScrobbleAccount) -> Result<bool, Error> {
        Ok(on!(self, pool => {
            sqlx::query(
                "UPDATE scrobble_accounts SET access_token = $1, refresh_token = $2, \
                 expires_at = $3, updated_at = $4 \
                 WHERE token_id = $5 AND service = $6 AND connected_at = $7",
            )
            .bind(&account.access_token)
            .bind(&account.refresh_token)
            .bind(account.expires_at)
            .bind(account.updated_at)
            .bind(account.token_id)
            .bind(&account.service)
            .bind(account.connected_at)
            .execute(pool)
            .await?
            .rows_affected()
        }) == 1)
    }

    /// Marks the login as refused by its service, unless it was replaced since.
    pub async fn refuse_scrobble_account(
        &self,
        account: &ScrobbleAccount,
        now_ms: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE scrobble_accounts SET disconnected = $1, updated_at = $2 \
                 WHERE token_id = $3 AND service = $4 AND connected_at = $5",
            )
            .bind(true)
            .bind(now_ms)
            .bind(account.token_id)
            .bind(&account.service)
            .bind(account.connected_at)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// Switches reporting on or off. `false` when there is no account.
    pub async fn set_scrobble_enabled(
        &self,
        token_id: Uuid,
        service: &str,
        enabled: bool,
        now_ms: i64,
    ) -> Result<bool, Error> {
        Ok(on!(self, pool => {
            sqlx::query(
                "UPDATE scrobble_accounts SET enabled = $1, updated_at = $2 \
                 WHERE token_id = $3 AND service = $4",
            )
            .bind(enabled)
            .bind(now_ms)
            .bind(token_id)
            .bind(service)
            .execute(pool)
            .await?
            .rows_affected()
        }) == 1)
    }

    /// `false` when there was no account.
    pub async fn delete_scrobble_account(
        &self,
        token_id: Uuid,
        service: &str,
    ) -> Result<bool, Error> {
        Ok(on!(self, pool => {
            sqlx::query("DELETE FROM scrobble_accounts WHERE token_id = $1 AND service = $2")
                .bind(token_id)
                .bind(service)
                .execute(pool)
                .await?
                .rows_affected()
        }) == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Db, hash_nntp_token};
    use uuid::Uuid;

    async fn db() -> Db {
        Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!("infinidysk-scrobble-{}.sqlite", Uuid::new_v4()))
                .display()
        ))
        .await
        .expect("sqlite db")
    }

    async fn token(db: &Db, raw: &str) -> Uuid {
        let id = Uuid::new_v4();
        db.create_addon_token(id, "someone", "prof", &hash_nntp_token(raw), 1)
            .await
            .unwrap();
        id
    }

    fn account(token_id: Uuid) -> ScrobbleAccount {
        ScrobbleAccount {
            token_id,
            service: "trakt".to_owned(),
            access_token: "a".to_owned(),
            refresh_token: "r".to_owned(),
            expires_at: 100,
            enabled: true,
            disconnected: false,
            connected_at: 4,
            updated_at: 5,
        }
    }

    #[tokio::test]
    async fn one_account_per_token_and_service_is_stored_and_replaced() {
        let db = db().await;
        let id = token(&db, "a").await;
        assert!(db.scrobble_account(id, "trakt").await.unwrap().is_none());
        db.save_scrobble_account(&account(id)).await.unwrap();
        let mut next = account(id);
        next.access_token = "a2".to_owned();
        next.disconnected = true;
        db.save_scrobble_account(&next).await.unwrap();
        assert_eq!(db.scrobble_account(id, "trakt").await.unwrap(), Some(next));
        assert_eq!(db.scrobble_accounts().await.unwrap().len(), 1);
        assert!(db.delete_scrobble_account(id, "trakt").await.unwrap());
        assert!(!db.delete_scrobble_account(id, "trakt").await.unwrap());
    }

    #[tokio::test]
    async fn a_late_write_neither_brings_back_a_login_nor_switches_it_on() {
        let db = db().await;
        let id = token(&db, "a").await;
        let stale = account(id);
        db.save_scrobble_account(&stale).await.unwrap();
        assert!(
            db.set_scrobble_enabled(id, "trakt", false, 7)
                .await
                .unwrap()
        );
        let mut refreshed = stale.clone();
        refreshed.access_token = "a2".to_owned();
        assert!(db.refresh_scrobble_tokens(&refreshed).await.unwrap());
        db.refuse_scrobble_account(&stale, 8).await.unwrap();
        let now = db.scrobble_account(id, "trakt").await.unwrap().unwrap();
        assert_eq!(
            (now.access_token.as_str(), now.enabled, now.disconnected),
            ("a2", false, true)
        );
        db.delete_scrobble_account(id, "trakt").await.unwrap();
        assert!(!db.refresh_scrobble_tokens(&refreshed).await.unwrap());
        db.refuse_scrobble_account(&stale, 9).await.unwrap();
        assert!(db.scrobble_account(id, "trakt").await.unwrap().is_none());
        assert!(
            !db.set_scrobble_enabled(id, "trakt", true, 10)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn revoking_or_deleting_a_token_removes_its_account_and_no_other() {
        let db = db().await;
        let (revoked, deleted, kept) = (
            token(&db, "a").await,
            token(&db, "b").await,
            token(&db, "c").await,
        );
        for id in [revoked, deleted, kept] {
            db.save_scrobble_account(&account(id)).await.unwrap();
        }
        db.revoke_addon_token(revoked, 9).await.unwrap();
        db.delete_addon_token(deleted).await.unwrap();
        let left: Vec<Uuid> = db
            .scrobble_accounts()
            .await
            .unwrap()
            .into_iter()
            .map(|a| a.token_id)
            .collect();
        assert_eq!(left, [kept]);
    }
}
