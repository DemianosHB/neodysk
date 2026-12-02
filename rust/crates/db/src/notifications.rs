//! Last delivery attempt per notification webhook, so the UI can show why a
//! webhook is silent. One row per webhook id, overwritten on every attempt.

use sqlx::FromRow;

use crate::{Db, Error, Pool, on};

/// The last delivery attempt of one webhook.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct NotificationDelivery {
    pub webhook_id: String,
    /// SQLite stores 0/1, PostgreSQL a boolean; both decode into `bool`.
    pub ok: bool,
    /// Unix milliseconds.
    pub at_ms: i64,
    pub error: Option<String>,
}

impl Db {
    /// Records the outcome of one delivery attempt, replacing the previous row.
    pub async fn record_notification_delivery(
        &self,
        webhook_id: &str,
        ok: bool,
        at_ms: i64,
        error: Option<&str>,
    ) -> Result<(), Error> {
        let sql = "INSERT INTO notification_deliveries (webhook_id, ok, at_ms, error) \
                   VALUES ($1, $2, $3, $4) \
                   ON CONFLICT (webhook_id) DO UPDATE SET ok = $2, at_ms = $3, error = $4";
        on!(self, pool => sqlx::query(sql)
            .bind(webhook_id)
            .bind(ok)
            .bind(at_ms)
            .bind(error)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// Every stored delivery status, oldest first by webhook id.
    pub async fn notification_deliveries(&self) -> Result<Vec<NotificationDelivery>, Error> {
        let sql = "SELECT webhook_id, ok, at_ms, error FROM notification_deliveries \
                   ORDER BY webhook_id";
        Ok(
            on!(self, pool => sqlx::query_as::<_, NotificationDelivery>(sql)
            .fetch_all(pool)
            .await?),
        )
    }
}
