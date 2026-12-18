//! #800: watchlist sync state (migration 0043): what each source's list showed and what
//! became of it, and the OAuth pair a connected source holds.

use sqlx::FromRow;

use crate::{Db, Error, Pool, on};

/// One list item and what became of it.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct WatchlistItemRow {
    pub source_id: String,
    /// The first id the list gave: `imdb:tt…`, `tmdb:movie:…`, `tvdb:…`.
    pub item_key: String,
    pub title: String,
    /// `movie` or `show`.
    pub media_type: String,
    /// `pending`, `ready`, `queued`, `not_found`, `gave_up` or `error`.
    pub state: String,
    pub detail: String,
    pub attempts: i32,
    pub first_seen: i64,
    pub last_seen: i64,
    pub last_attempt: i64,
    /// The Overseerr/Jellyseerr media id of a request item; 0 for any other item.
    pub media_id: i64,
    /// The status last reported to Overseerr/Jellyseerr for it: empty, or `processing`.
    pub reported: String,
}

/// The tokens a connected source holds.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct WatchlistAuthRow {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}

impl Db {
    /// Notes that the list shows the item now: a new row is `pending`, a known one keeps its
    /// state and only moves its last-seen time (and title).
    pub async fn watchlist_seen(
        &self,
        source_id: &str,
        item_key: &str,
        title: &str,
        media_type: &str,
        at: i64,
    ) -> Result<(), Error> {
        let sql = "INSERT INTO watchlist_items \
                   (source_id, item_key, title, media_type, state, first_seen, last_seen) \
                   VALUES ($1, $2, $3, $4, 'pending', $5, $5) \
                   ON CONFLICT (source_id, item_key) DO UPDATE SET last_seen = $5, title = $3";
        on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(item_key)
            .bind(title)
            .bind(media_type)
            .bind(at)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// Remembers the Overseerr/Jellyseerr media id the request item belongs to.
    pub async fn watchlist_media(
        &self,
        source_id: &str,
        item_key: &str,
        media_id: i64,
    ) -> Result<(), Error> {
        let sql = "UPDATE watchlist_items SET media_id = $3 WHERE source_id = $1 AND item_key = $2";
        on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(item_key)
            .bind(media_id)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// Remembers the status reported to Overseerr/Jellyseerr for the item.
    pub async fn watchlist_reported(
        &self,
        source_id: &str,
        item_key: &str,
        status: &str,
    ) -> Result<(), Error> {
        let sql = "UPDATE watchlist_items SET reported = $3 WHERE source_id = $1 AND item_key = $2";
        on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(item_key)
            .bind(status)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// Records the outcome of one attempt.
    pub async fn watchlist_outcome(
        &self,
        source_id: &str,
        item_key: &str,
        state: &str,
        detail: &str,
        attempts: i32,
        at: i64,
    ) -> Result<(), Error> {
        let sql = "UPDATE watchlist_items SET state = $3, detail = $4, attempts = $5, \
                   last_attempt = $6 WHERE source_id = $1 AND item_key = $2";
        on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(item_key)
            .bind(state)
            .bind(detail)
            .bind(attempts)
            .bind(at)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// The newest `limit` rows of one source.
    pub async fn watchlist_items(
        &self,
        source_id: &str,
        limit: i64,
    ) -> Result<Vec<WatchlistItemRow>, Error> {
        let sql = "SELECT source_id, item_key, title, media_type, state, detail, attempts, \
                   first_seen, last_seen, last_attempt, media_id, reported FROM watchlist_items \
                   WHERE source_id = $1 ORDER BY first_seen DESC, item_key LIMIT $2";
        Ok(on!(self, pool => sqlx::query_as(sql)
            .bind(source_id)
            .bind(limit)
            .fetch_all(pool)
            .await?))
    }

    /// How many items of one source are in each state.
    pub async fn watchlist_counts(&self, source_id: &str) -> Result<Vec<(String, i64)>, Error> {
        let sql = "SELECT state, COUNT(*) FROM watchlist_items WHERE source_id = $1 GROUP BY state";
        Ok(on!(self, pool => sqlx::query_as(sql)
            .bind(source_id)
            .fetch_all(pool)
            .await?))
    }

    /// Puts a `gave_up`, `error`, `not_found` or `declined` item back to `pending`, so the
    /// next run tries it again.
    pub async fn watchlist_retry(&self, source_id: &str, item_key: &str) -> Result<bool, Error> {
        let sql = "UPDATE watchlist_items SET state = 'pending', attempts = 0, detail = '', reported = '' \
                   WHERE source_id = $1 AND item_key = $2 AND state IN ('gave_up', 'error', 'not_found', 'declined')";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(item_key)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// Forgets items the list stopped showing before `before_ms`.
    pub async fn watchlist_prune(&self, source_id: &str, before_ms: i64) -> Result<u64, Error> {
        let sql = "DELETE FROM watchlist_items WHERE source_id = $1 AND last_seen < $2";
        Ok(on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(before_ms)
            .execute(pool)
            .await?
            .rows_affected()))
    }

    /// Forgets a removed source: its items, its tokens and its first-run mark.
    pub async fn watchlist_forget(&self, source_id: &str) -> Result<(), Error> {
        for sql in [
            "DELETE FROM watchlist_items WHERE source_id = $1",
            "DELETE FROM watchlist_sources WHERE source_id = $1",
        ] {
            on!(self, pool => sqlx::query(sql)
                .bind(source_id)
                .execute(pool)
                .await?
                .rows_affected());
        }
        Ok(())
    }

    /// Source ids that hold items or state, for finding the ones that left the settings.
    pub async fn watchlist_source_ids(&self) -> Result<Vec<String>, Error> {
        let sql =
            "SELECT source_id FROM watchlist_items UNION SELECT source_id FROM watchlist_sources";
        let rows: Vec<(String,)> = on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?);
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Whether the source finished a run before.
    pub async fn watchlist_synced(&self, source_id: &str) -> Result<bool, Error> {
        let sql = "SELECT synced_at FROM watchlist_sources WHERE source_id = $1";
        let at: Option<(i64,)> = on!(self, pool => sqlx::query_as(sql)
            .bind(source_id)
            .fetch_optional(pool)
            .await?);
        Ok(at.is_some_and(|(at,)| at > 0))
    }

    /// Marks the first complete run.
    pub async fn set_watchlist_synced(&self, source_id: &str, at: i64) -> Result<(), Error> {
        let sql = "INSERT INTO watchlist_sources (source_id, synced_at) VALUES ($1, $2) \
                   ON CONFLICT (source_id) DO UPDATE SET synced_at = $2 \
                   WHERE watchlist_sources.synced_at = 0";
        on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(at)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// The tokens of a connected source.
    pub async fn watchlist_auth(&self, source_id: &str) -> Result<Option<WatchlistAuthRow>, Error> {
        let sql = "SELECT access_token, refresh_token, expires_at FROM watchlist_sources \
                   WHERE source_id = $1 AND access_token <> ''";
        Ok(on!(self, pool => sqlx::query_as(sql)
            .bind(source_id)
            .fetch_optional(pool)
            .await?))
    }

    /// Stores (or replaces) the tokens of a source.
    pub async fn set_watchlist_auth(
        &self,
        source_id: &str,
        auth: &WatchlistAuthRow,
        at: i64,
    ) -> Result<(), Error> {
        let sql = "INSERT INTO watchlist_sources (source_id, access_token, refresh_token, expires_at, updated_at) \
                   VALUES ($1, $2, $3, $4, $5) ON CONFLICT (source_id) DO UPDATE SET \
                   access_token = $2, refresh_token = $3, expires_at = $4, updated_at = $5";
        on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .bind(&auth.access_token)
            .bind(&auth.refresh_token)
            .bind(auth.expires_at)
            .bind(at)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// Disconnects a source: its tokens go, its items and first-run mark stay.
    pub async fn clear_watchlist_auth(&self, source_id: &str) -> Result<(), Error> {
        let sql = "UPDATE watchlist_sources SET access_token = '', refresh_token = '', \
                   expires_at = 0 WHERE source_id = $1";
        on!(self, pool => sqlx::query(sql)
            .bind(source_id)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }
}
