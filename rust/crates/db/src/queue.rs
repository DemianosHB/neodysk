//! The download queue: submitting, claiming, retrying and finishing jobs.

use super::{
    BlobId, Change, DELETE_UNUSED_BLOB, Db, DeleteTarget, Error, FirstCheck, Handoff, HealthState,
    HistoryEntry, Item, ItemId, JobId, ListingChange, Ordering, Pool, RELEASE_NZB, Repair, Uuid,
    fold, now_ms, owe_delete,
};

/// A download waiting to be imported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEntry {
    pub id: JobId,
    pub created_at: i64,
    /// The NZB's name as submitted.
    pub file_name: String,
    pub job_name: String,
    pub category: String,
    pub priority: i16,
    pub post_processing: i16,
    pub nzb_blob: BlobId,
    pub nzb_size: u64,
    pub total_bytes: u64,
    /// Held until resumed; separate from `retry_at`.
    pub paused: bool,
    /// Unix milliseconds before which the job is not retried.
    pub retry_at: Option<i64>,
    /// Attempts that ended in a transient error.
    pub attempts: u32,
    /// Attempts cancelled for making no progress.
    pub stuck_count: u32,
    /// Why the last attempt was retried.
    pub last_error: Option<String>,
    /// Hex SHA-256 of the NZB's message-ids; a submission matching it returns this job.
    pub content_hash: Option<String>,
    /// The indexer the NZB came from, when known (v1 `QueueItem.IndexerName`).
    pub indexer_name: Option<String>,
    /// The play content group (`{type}:{id}`) the NZB was committed for, when known;
    /// links a running stream to its entry's fallback candidates (#61).
    pub content_group_key: Option<String>,
}

#[derive(sqlx::FromRow)]
struct QueueRow {
    id: Uuid,
    created_at: i64,
    file_name: String,
    job_name: String,
    category: String,
    priority: i16,
    post_processing: i16,
    nzb_blob: Uuid,
    nzb_size: i64,
    total_bytes: i64,
    paused: bool,
    retry_at: Option<i64>,
    attempts: i32,
    stuck_count: i32,
    last_error: Option<String>,
    content_hash: Option<String>,
    indexer_name: Option<String>,
    content_group_key: Option<String>,
}

impl From<QueueRow> for QueueEntry {
    fn from(r: QueueRow) -> Self {
        Self {
            id: JobId(r.id),
            created_at: r.created_at,
            file_name: r.file_name,
            job_name: r.job_name,
            category: r.category,
            priority: r.priority,
            post_processing: r.post_processing,
            nzb_blob: BlobId(r.nzb_blob),
            nzb_size: r.nzb_size.cast_unsigned(),
            total_bytes: r.total_bytes.cast_unsigned(),
            paused: r.paused,
            retry_at: r.retry_at,
            attempts: r.attempts.try_into().unwrap_or(0),
            stuck_count: r.stuck_count.try_into().unwrap_or(0),
            last_error: r.last_error,
            content_hash: r.content_hash,
            indexer_name: r.indexer_name,
            content_group_key: r.content_group_key,
        }
    }
}

/// Stored as `SMALLINT`; values must never change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i16)]
pub enum JobStatus {
    Completed = 1,
    Failed = 2,
}

impl Db {
    /// Queues the job with its NZB blob. A stored blob with the job's `nzb_blob` id is
    /// reused (and kept from expiring), so pass an existing id only for identical content.
    pub async fn enqueue(&self, job: &QueueEntry, nzb: &[u8]) -> Result<(), Error> {
        self.enqueue_with_unread_consent(job, nzb, false).await
    }

    /// Stores the submitter's cleanup consent in the queue transaction.
    pub async fn enqueue_with_unread_consent(
        &self,
        job: &QueueEntry,
        nzb: &[u8],
        consent: bool,
    ) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let reused = sqlx::query("UPDATE blobs SET unreferenced_at = NULL WHERE id = $1")
                .bind(job.nzb_blob.0)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            if reused == 0 {
                sqlx::query("INSERT INTO blobs (id, data, content_hash) VALUES ($1, $2, $3)")
                    .bind(job.nzb_blob.0)
                    .bind(nzb)
                    .bind(&job.content_hash)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query(
                "INSERT INTO queue (id, created_at, sort_order, file_name, job_name, category, \
                 priority, post_processing, nzb_blob, nzb_size, total_bytes, paused, retry_at, \
                 attempts, stuck_count, last_error, content_hash, indexer_name, content_group_key, \
                 unread_consent) \
                 VALUES ($1, $2, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)",
            )
            .bind(job.id.0)
            .bind(job.created_at)
            .bind(&job.file_name)
            .bind(&job.job_name)
            .bind(&job.category)
            .bind(job.priority)
            .bind(job.post_processing)
            .bind(job.nzb_blob.0)
            .bind(job.nzb_size.cast_signed())
            .bind(job.total_bytes.cast_signed())
            .bind(job.paused)
            .bind(job.retry_at)
            .bind(i32::try_from(job.attempts).unwrap_or(i32::MAX))
            .bind(i32::try_from(job.stuck_count).unwrap_or(i32::MAX))
            .bind(&job.last_error)
            .bind(&job.content_hash)
            .bind(&job.indexer_name)
            .bind(&job.content_group_key)
            .bind(consent)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        });
        self.listing_changed(|| ListingChange::Nzbs);
        self.notify(Change::Queue);
        Ok(())
    }

    /// Reuses a queued job only with the consent common to both submitters: a duplicate
    /// submission can withdraw consent, but cannot grant it to an existing job.
    pub async fn duplicate_submission(
        &self,
        hash: &str,
        consent: bool,
    ) -> Result<Option<JobId>, Error> {
        let Some(id) = self.job_with_content(hash).await? else {
            return Ok(None);
        };
        if !consent {
            // Withdraw the consent: a regular submission keeps the job protected. The
            // read above keeps the common no-duplicate case off SQLite's write lock, which
            // the queue driver needs between its own writes.
            on!(self, pool => {
                sqlx::query("UPDATE queue SET unread_consent = FALSE WHERE id = $1 AND unread_consent")
                    .bind(id.0)
                    .execute(pool)
                    .await?;
            });
        }
        Ok(Some(id))
    }

    /// The oldest queued job with this content hash.
    pub async fn job_with_content(&self, hash: &str) -> Result<Option<JobId>, Error> {
        let id: Option<Uuid> = on!(self, pool => sqlx::query_scalar(
            "SELECT id FROM queue WHERE content_hash = $1 ORDER BY sort_order, id LIMIT 1",
        )
        .bind(hash)
        .fetch_optional(pool)
        .await?);
        Ok(id.map(JobId))
    }

    /// Queued jobs without a content hash, with their NZB blob.
    pub async fn unhashed_jobs(&self) -> Result<Vec<(JobId, BlobId)>, Error> {
        let rows: Vec<(Uuid, Uuid)> = on!(self, pool => sqlx::query_as(
            "SELECT id, nzb_blob FROM queue WHERE content_hash IS NULL",
        )
        .fetch_all(pool)
        .await?);
        Ok(rows
            .into_iter()
            .map(|(id, blob)| (JobId(id), BlobId(blob)))
            .collect())
    }

    pub async fn set_content_hash(&self, id: JobId, hash: &str) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("UPDATE queue SET content_hash = $2 WHERE id = $1")
                .bind(id.0)
                .bind(hash)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// Up to `limit` jobs neither paused nor waiting to retry at `now` (Unix milliseconds),
    /// in processing order.
    pub async fn next_jobs(&self, now: i64, limit: usize) -> Result<Vec<QueueEntry>, Error> {
        let sql = select_queue!(
            "WHERE NOT paused AND (retry_at IS NULL OR retry_at <= $1) \
             AND NOT EXISTS (SELECT 1 FROM sab_forwards f WHERE f.job_id = queue.id) \
             ORDER BY priority DESC, sort_order, id LIMIT $2"
        );
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows: Vec<QueueRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(now)
            .bind(limit)
            .fetch_all(pool)
            .await?);
        Ok(rows.into_iter().map(QueueEntry::from).collect())
    }

    /// Queued jobs in processing order.
    pub async fn queue(&self) -> Result<Vec<QueueEntry>, Error> {
        let sql = select_queue!("ORDER BY priority DESC, sort_order");
        let rows: Vec<QueueRow> = on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?);
        Ok(rows.into_iter().map(QueueEntry::from).collect())
    }

    /// Whether `id` is still in the queue.
    pub async fn queued(&self, id: JobId) -> Result<bool, Error> {
        let found: Option<i32> = on!(self, pool => sqlx::query_scalar(
            "SELECT 1 FROM queue WHERE id = $1 LIMIT 1",
        )
        .bind(id.0)
        .fetch_optional(pool)
        .await?);
        Ok(found.is_some())
    }

    /// Drops a queued job and its NZB; `false` when it was not queued.
    pub async fn remove_job(&self, id: JobId) -> Result<bool, Error> {
        let removed = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            // The external SABnzbd's copy goes too. The row is written before the delete
            // cascades `sab_forwards` away, so the id is never lost.
            let forwarded: Option<Option<String>> =
                sqlx::query_scalar("SELECT external_id FROM sab_forwards WHERE job_id = $1")
                    .bind(id.0)
                    .fetch_optional(&mut *tx)
                    .await?;
            if let Some(Some(external_id)) = forwarded {
                owe_delete!(tx, external_id, DeleteTarget::Queue, true, now_ms());
            }
            let blob: Option<Uuid> = sqlx::query_scalar("DELETE FROM queue WHERE id = $1 RETURNING nzb_blob")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(blob) = blob {
                release_nzb!(self, tx, blob);
            }
            tx.commit().await?;
            blob.is_some()
        });
        if removed {
            self.listing_changed(|| ListingChange::Nzbs);
            self.notify(Change::Queue);
        }
        Ok(removed)
    }

    /// Counts a failed attempt and holds the job until `at` (Unix milliseconds).
    pub async fn retry_job(&self, id: JobId, at: i64, error: &str) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE queue SET retry_at = $2, last_error = $3, \
                 attempts = CASE WHEN attempts < 2147483647 THEN attempts + 1 ELSE attempts END \
                 WHERE id = $1",
            )
            .bind(id.0)
            .bind(at)
            .bind(error)
            .execute(pool)
            .await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// Counts a stalled attempt and moves the job behind every other job of its priority.
    pub async fn requeue_stuck(&self, id: JobId, error: &str) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE queue SET last_error = $2, retry_at = NULL, \
                 stuck_count = CASE WHEN stuck_count < 2147483647 THEN stuck_count + 1 ELSE stuck_count END, \
                 sort_order = (SELECT MAX(q.sort_order) + 1 FROM queue q) \
                 WHERE id = $1",
            )
            .bind(id.0)
            .bind(error)
            .execute(pool)
            .await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// Holds or releases queued jobs; returns how many exist.
    pub async fn pause_jobs(&self, ids: &[JobId], paused: bool) -> Result<u64, Error> {
        let changed = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let mut changed = 0;
            for id in ids {
                changed += sqlx::query("UPDATE queue SET paused = $2 WHERE id = $1")
                    .bind(id.0)
                    .bind(paused)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
            }
            tx.commit().await?;
            changed
        });
        self.notify(Change::Queue);
        Ok(changed)
    }

    /// Moves a queued job to history, inserting its output, the first health `checks` of
    /// its files and the files it was handed off with in the same transaction. `false`,
    /// writing nothing, when the job is no longer queued (it was removed meanwhile).
    pub async fn finish_job(
        &self,
        history: &HistoryEntry,
        items: &[Item],
        blobs: &[(BlobId, &[u8])],
        checks: &[(ItemId, FirstCheck)],
        handoffs: &[Handoff],
    ) -> Result<bool, Error> {
        let _announcing = self.announcing.read().await;
        let finished = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let queued: Option<(Uuid, Option<String>, bool)> = sqlx::query_as(
                "DELETE FROM queue WHERE id = $1 RETURNING nzb_blob, content_group_key, unread_consent"
            )
                .bind(history.id.0)
                .fetch_optional(&mut *tx)
                .await?;
            let was_queued = queued.is_some();
            if let Some((blob, cgk, consent)) = queued {
                insert_history!(tx, history, items, blobs);
                // The queued job's cleanup consent travels to its download folder.
                if consent
                    && let Some(dir) = history.download_dir
                    && items.iter().any(|item| item.id == dir)
                {
                    sqlx::query("UPDATE items SET unread_consent = TRUE WHERE id = $1")
                        .bind(dir.0)
                        .execute(&mut *tx)
                        .await?;
                }
                // The queue row is gone with the delete above; keep its play link on the
                // history row (#61 failover linkage).
                if let Some(cgk) = cgk {
                    sqlx::query("UPDATE history SET content_group_key = $2 WHERE id = $1")
                        .bind(history.id.0)
                        .bind(cgk)
                        .execute(&mut *tx)
                        .await?;
                }
                for (id, check) in checks {
                    let at = check.status.last_check.unwrap_or(history.created_at);
                    sqlx::query(
                        "UPDATE items SET health_state = $2, last_health_check = $3, \
                         next_health_check = $4 WHERE id = $1",
                    )
                    .bind(id.0)
                    .bind(check.status.state as i16)
                    .bind(at)
                    .bind(check.status.next_check)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "INSERT INTO health_checks (id, created_at, item_id, path, path_folded, \
                         result, repair, message) SELECT $1, $2, id, path, path_folded, $3, $4, \
                         $5 FROM items WHERE id = $6",
                    )
                    .bind(Uuid::now_v7())
                    .bind(at)
                    .bind(check.result as i16)
                    .bind(Repair::None as i16)
                    .bind(check.message.as_deref())
                    .bind(id.0)
                    .execute(&mut *tx)
                    .await?;
                    // A passing import check is conclusive: kept for the Arr's import
                    // webhook, which links this file to the one it replaced later.
                    if matches!(check.status.state, HealthState::Healthy | HealthState::Degraded) {
                        sqlx::query(
                            "INSERT INTO replacement_results (item_id, result, checked_at) \
                             VALUES ($1, $2, $3) ON CONFLICT (item_id) DO NOTHING",
                        )
                        .bind(id.0)
                        .bind(check.result as i16)
                        .bind(at)
                        .execute(&mut *tx)
                        .await?;
                    }
                    if check.defect.is_some() || check.analyze {
                        let defect = check.defect.as_ref();
                        sqlx::query(
                            "INSERT INTO media_probes (item_id, requested_at, defect_offset, \
                             defect_size, defect_seen_at, defect_source, structural_hold) \
                             VALUES ($1, $2, $3, $4, $5, $6, $7)",
                        )
                        .bind(id.0)
                        .bind(check.analyze.then_some(at))
                        .bind(defect.map(|d| d.offset.cast_signed()))
                        .bind(defect.map(|d| d.size.cast_signed()))
                        .bind(defect.map(|d| d.seen_at))
                        .bind(defect.map(|d| d.source))
                        .bind(i16::from(defect.is_some()))
                        .execute(&mut *tx)
                        .await?;
                    }
                }
                // A path left by an earlier job holds this job's file now.
                for f in handoffs {
                    insert_handoff!(tx, f, "DO UPDATE SET item_id = excluded.item_id, \
                        job_id = excluded.job_id, size = excluded.size");
                }
                // Usually history keeps it; a no-op then.
                release_nzb!(self, tx, blob);
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            was_queued
        });
        if finished {
            self.listing_changed(|| ListingChange::Nzbs);
            self.history_listed(history, items);
            self.notify(Change::Queue);
            self.notify(Change::History);
            if !checks.is_empty() {
                self.notify(Change::Health);
            }
        }
        Ok(finished)
    }

    /// The job, as `(id, name)`, that created the download directory at `dir_path`; it
    /// outlives the job's history row.
    pub async fn job_at(&self, dir_path: &str) -> Result<Option<(JobId, String)>, Error> {
        let sql = "SELECT job_id, job_name FROM items \
                   WHERE path = $1 AND job_id IS NOT NULL AND job_name IS NOT NULL";
        let row: Option<(Uuid, String)> =
            on!(self, pool => sqlx::query_as(sql).bind(dir_path).fetch_optional(pool).await?);
        Ok(row.map(|(id, name)| (JobId(id), name)))
    }

    /// Lowercased categories with finished jobs their Arrs have not been told about, with
    /// the generation to pass to [`Self::refreshed`].
    pub async fn pending_refreshes(&self) -> Result<Vec<(String, i64)>, Error> {
        let sql = "SELECT category, generation FROM arr_refresh ORDER BY category";
        Ok(on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?))
    }

    /// [`Self::pending_refreshes`], read when every job they cover has sent its listing
    /// changes to [`Self::subscribe_listings`].
    pub async fn announced_refreshes(&self) -> Result<Vec<(String, i64)>, Error> {
        let _settled = self.announcing.write().await;
        self.pending_refreshes().await
    }

    /// Marks `category` told, unless a job finished in it since `generation` was read.
    pub async fn refreshed(&self, category: &str, generation: i64) -> Result<(), Error> {
        let sql = "DELETE FROM arr_refresh WHERE category = $1 AND generation = $2";
        on!(self, pool => {
            sqlx::query(sql).bind(category).bind(generation).execute(pool).await?;
        });
        Ok(())
    }

    /// Reserves one search on Arr `instance` for every `kind` media id in `ids` at `now`:
    /// all of them, or none when any already had [`SEARCH_LIMIT`] searches within
    /// [`SEARCH_WINDOW_MS`]. A reservation is never given back.
    pub async fn reserve_searches(
        &self,
        instance: Uuid,
        kind: &str,
        ids: &[i64],
        now: i64,
    ) -> Result<bool, Error> {
        let ids: std::collections::BTreeSet<i64> = ids.iter().copied().collect();
        // BEGIN IMMEDIATE takes SQLite's write lock at begin, so the check-and-insert
        // serializes without a process-local mutex. On PostgreSQL a transaction-scoped
        // advisory lock per media does the same across processes; ids lock in sorted
        // order, so two reservations never deadlock.
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let reserved = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let reserved = reserve_in!(tx, postgres, instance, kind, &ids, now);
            tx.commit().await?;
            reserved
        });
        Ok(reserved)
    }

    /// The path of the download directory job `job` created, while it exists.
    pub async fn job_dir(&self, job: JobId) -> Result<Option<String>, Error> {
        let sql = "SELECT path FROM items WHERE job_id = $1";
        Ok(on!(self, pool => sqlx::query_scalar(sql).bind(job.0).fetch_optional(pool).await?))
    }
}
