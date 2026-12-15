//! Settings, accounts, retention and cleanup.

use super::{
    ADMIN, BlobId, DAY_MS, DELETE_EXPIRED_NZBS, Db, Error, JobId, Ordering, Pool, Role, USER, Uuid,
    now_ms,
};

impl Db {
    /// How long an NZB nothing references anymore is kept (default 30 days). `0` deletes
    /// it with its last reference.
    pub fn set_nzb_retention_days(&self, days: u32) {
        self.nzb_retention_ms
            .store(i64::from(days) * DAY_MS, Ordering::Relaxed);
    }

    /// How long a finished history entry is kept (default 30 days); `None` keeps history
    /// forever. The daily cleanup prunes finished jobs older than this.
    pub fn set_history_retention_days(&self, days: Option<u32>) {
        let ms = days.map_or(i64::MAX, |days| i64::from(days) * DAY_MS);
        self.history_retention_ms.store(ms, Ordering::Relaxed);
    }

    /// How long a finished history entry is kept, `None` when history is kept forever.
    /// See [`Db::set_history_retention_days`].
    #[must_use]
    pub fn history_retention_ms(&self) -> Option<i64> {
        match self.history_retention_ms.load(Ordering::Relaxed) {
            i64::MAX => None,
            ms => Some(ms),
        }
    }

    /// Deletes NZBs unreferenced longer than the retention window, in bounded batches.
    /// Returns how many went.
    pub async fn delete_expired_nzbs(&self) -> Result<u64, Error> {
        const BATCH: u16 = 500;
        let cutoff = now_ms() - self.nzb_retention_ms.load(Ordering::Relaxed);
        let mut deleted = 0;
        loop {
            let n = on!(self, pool => sqlx::query(DELETE_EXPIRED_NZBS)
                .bind(cutoff)
                .bind(i64::from(BATCH))
                .execute(pool)
                .await?
                .rows_affected());
            deleted += n;
            if n < u64::from(BATCH) {
                return Ok(deleted);
            }
        }
    }

    /// Forgets finished jobs older than `before` (Unix milliseconds) like
    /// [`Db::delete_history`], in bounded batches; their downloads stay and the external
    /// SABnzbd is left alone. Returns how many.
    pub async fn prune_history(&self, before: i64) -> Result<u64, Error> {
        const BATCH: u16 = 500;
        let mut pruned = 0;
        loop {
            let ids: Vec<Uuid> = on!(self, pool => sqlx::query_scalar(
                "SELECT id FROM history WHERE created_at < $1 ORDER BY created_at LIMIT $2",
            )
            .bind(before)
            .bind(i64::from(BATCH))
            .fetch_all(pool)
            .await?);
            let ids: Vec<JobId> = ids.into_iter().map(JobId).collect();
            pruned += self.delete_history_with(&ids, None).await?;
            if ids.len() < usize::from(BATCH) {
                return Ok(pruned);
            }
        }
    }

    /// Stored NZBs with this content hash, to reuse for an identical submission.
    pub async fn nzbs_with_content(&self, hash: &str) -> Result<Vec<BlobId>, Error> {
        let ids: Vec<Uuid> = on!(self, pool => sqlx::query_scalar(
            "SELECT id FROM blobs WHERE content_hash = $1",
        )
        .bind(hash)
        .fetch_all(pool)
        .await?);
        Ok(ids.into_iter().map(BlobId).collect())
    }

    /// Every stored config entry as `(key, value)`.
    pub async fn config(&self) -> Result<Vec<(String, String)>, Error> {
        Ok(
            on!(self, pool => sqlx::query_as("SELECT key, value FROM config ORDER BY key")
            .fetch_all(pool)
            .await?),
        )
    }

    /// Upserts `set` and deletes `remove` in one transaction.
    pub async fn write_config(&self, set: &[(&str, &str)], remove: &[&str]) -> Result<(), Error> {
        self.config_write(set, remove, false).await
    }

    /// [`write_config`](Self::write_config), durable once it returns. Other SQLite
    /// commits use `synchronous=NORMAL`, which a power loss can roll back; this one
    /// syncs the WAL. PostgreSQL commits it with `synchronous_commit` on.
    pub async fn write_config_durable(
        &self,
        set: &[(&str, &str)],
        remove: &[&str],
    ) -> Result<(), Error> {
        self.config_write(set, remove, true).await
    }

    /// Reads and updates `key` in `config` inside one write transaction, so two writers
    /// never overwrite each other's change. Returns `false`, without inserting, when `key`
    /// is absent or `update` declines to change it.
    pub async fn update_config_entry(
        &self,
        key: &str,
        update: impl FnOnce(&str) -> Option<String>,
    ) -> Result<bool, Error> {
        let read = match self.pool {
            Pool::Postgres(_) => "SELECT value FROM config WHERE key = $1 FOR UPDATE",
            Pool::Sqlite(_) => "SELECT value FROM config WHERE key = $1",
        };
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let current: Option<String> = sqlx::query_scalar(read)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
            let Some(next) = current.as_deref().and_then(update) else {
                tx.rollback().await?;
                return Ok(false);
            };
            sqlx::query("UPDATE config SET value = $2 WHERE key = $1")
                .bind(key)
                .bind(&next)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(true)
        })
    }

    async fn config_write(
        &self,
        set: &[(&str, &str)],
        remove: &[&str],
        durable: bool,
    ) -> Result<(), Error> {
        let postgres = matches!(self.pool, Pool::Postgres(_));
        on!(self, pool => {
            // Never return a connection with a changed durability setting to the pool,
            // including when this future is cancelled before COMMIT.
            let mut conn = pool.acquire().await?;
            if durable && !postgres {
                conn.close_on_drop();
                sqlx::query("PRAGMA synchronous = FULL").execute(&mut *conn).await?;
            }
            let mut tx = sqlx::Connection::begin(&mut *conn).await?;
            if durable && postgres {
                sqlx::query("SET LOCAL synchronous_commit = on").execute(&mut *tx).await?;
            }
            for (key, value) in set {
                sqlx::query(
                    "INSERT INTO config (key, value) VALUES ($1, $2) \
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                )
                .bind(*key)
                .bind(*value)
                .execute(&mut *tx)
                .await?;
            }
            for key in remove {
                sqlx::query("DELETE FROM config WHERE key = $1").bind(*key).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
        Ok(())
    }

    /// The admin login as `(username, password_hash)`.
    pub async fn admin(&self) -> Result<Option<(String, String)>, Error> {
        let sql = "SELECT username, password_hash FROM accounts WHERE kind = $1";
        Ok(on!(self, pool => sqlx::query_as(sql).bind(ADMIN).fetch_optional(pool).await?))
    }

    /// Creates the admin login unless one exists; `false` if one did.
    pub async fn create_admin(&self, username: &str, password_hash: &str) -> Result<bool, Error> {
        let sql = "INSERT INTO accounts (kind, username, password_hash) VALUES ($1, $2, $3) \
                   ON CONFLICT DO NOTHING";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(ADMIN)
            .bind(username)
            .bind(password_hash)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    pub async fn set_admin(&self, username: &str, password_hash: &str) -> Result<(), Error> {
        let sql = "UPDATE accounts SET username = $2, password_hash = $3 WHERE kind = $1";
        on!(self, pool => sqlx::query(sql)
            .bind(ADMIN)
            .bind(username)
            .bind(password_hash)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// All accounts as `(username, password_hash, role)`, admin first.
    pub async fn accounts(&self) -> Result<Vec<(String, String, Role)>, Error> {
        let sql = "SELECT username, password_hash, role FROM accounts ORDER BY kind, username";
        let rows: Vec<(String, String, i16)> =
            on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?);
        rows.into_iter()
            .map(|(username, hash, role)| Role::try_from(role).map(|role| (username, hash, role)))
            .collect()
    }

    /// Creates an additional sign-in account (kind = 1) unless the username is taken;
    /// `false` if it was. The single admin (kind = 0) is never touched here.
    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: Role,
    ) -> Result<bool, Error> {
        let sql = "INSERT INTO accounts (kind, username, password_hash, role) \
                   VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(USER)
            .bind(username)
            .bind(password_hash)
            .bind(role as i16)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// Deletes an additional account (kind = 1) by username; `false` when there is none,
    /// so the admin login can never be removed this way.
    pub async fn delete_user(&self, username: &str) -> Result<bool, Error> {
        let sql = "DELETE FROM accounts WHERE kind = $1 AND username = $2";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(USER)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// Sets the password of an additional account (kind = 1); `false` when there is none.
    pub async fn set_user_password(
        &self,
        username: &str,
        password_hash: &str,
    ) -> Result<bool, Error> {
        let sql = "UPDATE accounts SET password_hash = $2 WHERE kind = $1 AND username = $3";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(USER)
            .bind(password_hash)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }
}
