//! Jobs forwarded to an external SABnzbd (#571): the `sab_forwards` rows that track them
//! and the `sab_forward_deletes` rows that remember deletes the external SABnzbd still
//! owes an answer to.

use sqlx::FromRow;
use uuid::Uuid;

use crate::{Change, Db, Error, JobId, Pool, on};

/// Where a forwarded job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i16)]
pub enum ForwardState {
    /// The NZB is not at the external SABnzbd yet.
    Sending = 0,
    /// The external SABnzbd has it; its progress is polled.
    Sent = 1,
    /// The external SABnzbd finished; the result is being recorded.
    Importing = 2,
}

impl ForwardState {
    fn from_i16(value: i16) -> Self {
        match value {
            1 => Self::Sent,
            2 => Self::Importing,
            _ => Self::Sending,
        }
    }
}

/// A finished forwarded job: its files are in the external SABnzbd's completed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedResult {
    pub category: String,
    pub job_name: String,
    /// The job's folder, as a local path.
    pub storage: String,
    /// Unix milliseconds.
    pub created_at: i64,
}

/// A queued job that was forwarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    pub job: JobId,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Why the streaming import failed.
    pub reason: String,
    pub state: ForwardState,
    /// The external SABnzbd's `nzo_id`, once it accepted the NZB.
    pub external_id: Option<String>,
    /// The last status the external SABnzbd reported.
    pub external_status: Option<String>,
    /// `0..=1000`, from the external SABnzbd's `mb` and `mbleft`.
    pub progress_permille: Option<i32>,
    pub attempts: u32,
    /// Unix milliseconds before which the forwarder does not try again.
    pub next_attempt_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(FromRow)]
struct ForwardRow {
    job_id: Uuid,
    created_at: i64,
    reason: String,
    state: i16,
    external_id: Option<String>,
    external_status: Option<String>,
    progress_permille: Option<i32>,
    attempts: i32,
    next_attempt_at: Option<i64>,
    last_error: Option<String>,
}

impl From<ForwardRow> for Forward {
    fn from(r: ForwardRow) -> Self {
        Self {
            job: JobId(r.job_id),
            created_at: r.created_at,
            reason: r.reason,
            state: ForwardState::from_i16(r.state),
            external_id: r.external_id,
            external_status: r.external_status,
            progress_permille: r.progress_permille,
            attempts: u32::try_from(r.attempts).unwrap_or(0),
            next_attempt_at: r.next_attempt_at,
            last_error: r.last_error,
        }
    }
}

macro_rules! select_forwards {
    ($tail:literal) => {
        concat!(
            "SELECT job_id, created_at, reason, state, external_id, external_status, \
             progress_permille, attempts, next_attempt_at, last_error FROM sab_forwards ",
            $tail
        )
    };
}

/// Which list of the external SABnzbd a delete is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i16)]
pub enum DeleteTarget {
    Queue = 0,
    History = 1,
}

/// A delete the external SABnzbd has not confirmed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardDelete {
    pub external_id: String,
    /// Unix milliseconds.
    pub created_at: i64,
    pub target: DeleteTarget,
    pub del_files: bool,
    pub attempts: u32,
    pub next_attempt_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(FromRow)]
struct DeleteRow {
    external_id: String,
    created_at: i64,
    target: i16,
    del_files: bool,
    attempts: i32,
    next_attempt_at: Option<i64>,
    last_error: Option<String>,
}

impl From<DeleteRow> for ForwardDelete {
    fn from(r: DeleteRow) -> Self {
        Self {
            external_id: r.external_id,
            created_at: r.created_at,
            target: if r.target == 1 {
                DeleteTarget::History
            } else {
                DeleteTarget::Queue
            },
            del_files: r.del_files,
            attempts: u32::try_from(r.attempts).unwrap_or(0),
            next_attempt_at: r.next_attempt_at,
            last_error: r.last_error,
        }
    }
}

macro_rules! select_deletes {
    ($tail:literal) => {
        concat!(
            "SELECT external_id, created_at, target, del_files, attempts, next_attempt_at, \
             last_error FROM sab_forward_deletes ",
            $tail
        )
    };
}

/// Remembers a delete owed to the external SABnzbd in `tx`. A second delete for the same id
/// keeps the stronger `del_files`.
macro_rules! owe_delete {
    ($tx:expr, $external_id:expr, $target:expr, $del_files:expr, $now:expr) => {
        sqlx::query(
            "INSERT INTO sab_forward_deletes (external_id, created_at, target, del_files) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (external_id) DO UPDATE SET \
             target = excluded.target, del_files = (sab_forward_deletes.del_files OR excluded.del_files)",
        )
        .bind($external_id)
        .bind($now)
        .bind($target as i16)
        .bind($del_files)
        .execute(&mut *$tx)
        .await?
    };
}
pub(crate) use owe_delete;

impl Db {
    /// Marks the queued job `job` as forwarded: the importer leaves it alone from now on.
    /// `false` when the job is gone or already forwarded.
    pub async fn start_forward(&self, job: JobId, reason: &str, now: i64) -> Result<bool, Error> {
        let started = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let inserted = sqlx::query(
                "INSERT INTO sab_forwards (job_id, created_at, reason, state) \
                 SELECT id, $2, $3, 0 FROM queue WHERE id = $1 \
                 ON CONFLICT (job_id) DO NOTHING",
            )
            .bind(job.0)
            .bind(now)
            .bind(reason)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                > 0;
            if inserted {
                sqlx::query("UPDATE queue SET retry_at = NULL, waiting_par2_job = NULL, last_error = NULL WHERE id = $1")
                    .bind(job.0)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            inserted
        });
        if started {
            self.notify(Change::Queue);
        }
        Ok(started)
    }

    /// Every forwarded job still in the queue, oldest first.
    pub async fn forwards(&self) -> Result<Vec<Forward>, Error> {
        let rows: Vec<ForwardRow> = on!(self, pool => sqlx::query_as(select_forwards!("ORDER BY created_at, job_id"))
        .fetch_all(pool)
        .await?);
        Ok(rows.into_iter().map(Forward::from).collect())
    }

    /// The forward of `job`, while it is in the queue.
    pub async fn forward(&self, job: JobId) -> Result<Option<Forward>, Error> {
        let row: Option<ForwardRow> = on!(self, pool => sqlx::query_as(select_forwards!("WHERE job_id = $1"))
        .bind(job.0)
        .fetch_optional(pool)
        .await?);
        Ok(row.map(Forward::from))
    }

    /// Forwards the forwarder may work on at `now` (Unix milliseconds), oldest first.
    pub async fn due_forwards(&self, now: i64) -> Result<Vec<Forward>, Error> {
        let rows: Vec<ForwardRow> = on!(self, pool => sqlx::query_as(select_forwards!(
            "WHERE next_attempt_at IS NULL OR next_attempt_at <= $1 ORDER BY created_at, job_id"
        ))
        .bind(now)
        .fetch_all(pool)
        .await?);
        Ok(rows.into_iter().map(Forward::from).collect())
    }

    /// Stores the `nzo_id` the external SABnzbd gave `job`. When the job was deleted
    /// meanwhile, the id is queued for deletion instead, with its files, and `false`
    /// comes back.
    pub async fn forward_sent(
        &self,
        job: JobId,
        external_id: &str,
        now: i64,
    ) -> Result<bool, Error> {
        let stored = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let stored = sqlx::query(
                "UPDATE sab_forwards SET state = 1, external_id = $2, external_status = NULL, \
                 progress_permille = NULL, attempts = 0, next_attempt_at = NULL, last_error = NULL \
                 WHERE job_id = $1 AND state = 0",
            )
            .bind(job.0)
            .bind(external_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                > 0;
            if !stored {
                let known: Option<i32> =
                    sqlx::query_scalar("SELECT 1 FROM sab_forwards WHERE job_id = $1")
                        .bind(job.0)
                        .fetch_optional(&mut *tx)
                        .await?;
                if known.is_none() {
                    owe_delete!(tx, external_id, DeleteTarget::Queue, true, now);
                }
            }
            tx.commit().await?;
            stored
        });
        self.notify(Change::Queue);
        Ok(stored)
    }

    /// Records the status and progress the external SABnzbd reported for `job`.
    pub async fn forward_progress(
        &self,
        job: JobId,
        status: &str,
        progress_permille: Option<i32>,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE sab_forwards SET external_status = $2, progress_permille = $3, \
                 attempts = 0, next_attempt_at = NULL, last_error = NULL WHERE job_id = $1",
            )
            .bind(job.0)
            .bind(status)
            .bind(progress_permille)
            .execute(pool)
            .await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// Marks `job` as finished at the external SABnzbd and waiting to be recorded.
    pub async fn forward_importing(&self, job: JobId) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE sab_forwards SET state = 2, progress_permille = 1000, \
                 external_status = 'Completed' WHERE job_id = $1",
            )
            .bind(job.0)
            .execute(pool)
            .await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// Counts a failed attempt and holds `job` until `next_at` (Unix milliseconds). The row
    /// stays, whatever the attempt count.
    pub async fn forward_backoff(
        &self,
        job: JobId,
        error: &str,
        next_at: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE sab_forwards SET next_attempt_at = $2, last_error = $3, \
                 attempts = CASE WHEN attempts < 2147483647 THEN attempts + 1 ELSE attempts END \
                 WHERE job_id = $1",
            )
            .bind(job.0)
            .bind(next_at)
            .bind(error)
            .execute(pool)
            .await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// Deletes still owed to the external SABnzbd, oldest first.
    pub async fn forward_deletes(&self) -> Result<Vec<ForwardDelete>, Error> {
        let rows: Vec<DeleteRow> = on!(self, pool => sqlx::query_as(select_deletes!("ORDER BY created_at, external_id"))
        .fetch_all(pool)
        .await?);
        Ok(rows.into_iter().map(ForwardDelete::from).collect())
    }

    /// Owed deletes the forwarder may send at `now` (Unix milliseconds).
    pub async fn due_forward_deletes(&self, now: i64) -> Result<Vec<ForwardDelete>, Error> {
        let rows: Vec<DeleteRow> = on!(self, pool => sqlx::query_as(select_deletes!(
            "WHERE next_attempt_at IS NULL OR next_attempt_at <= $1 ORDER BY created_at, external_id"
        ))
        .bind(now)
        .fetch_all(pool)
        .await?);
        Ok(rows.into_iter().map(ForwardDelete::from).collect())
    }

    /// Queues a delete of `external_id` at the external SABnzbd. Idempotent.
    pub async fn owe_forward_delete(
        &self,
        external_id: &str,
        target: DeleteTarget,
        del_files: bool,
        now: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            owe_delete!(tx, external_id, target, del_files, now);
            tx.commit().await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// The external SABnzbd confirmed the delete, or no longer knows the id.
    pub async fn forward_delete_done(&self, external_id: &str) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("DELETE FROM sab_forward_deletes WHERE external_id = $1")
                .bind(external_id)
                .execute(pool)
                .await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// Counts a failed delete and holds it until `next_at` (Unix milliseconds).
    pub async fn forward_delete_backoff(
        &self,
        external_id: &str,
        error: &str,
        next_at: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE sab_forward_deletes SET next_attempt_at = $2, last_error = $3, \
                 attempts = CASE WHEN attempts < 2147483647 THEN attempts + 1 ELSE attempts END \
                 WHERE external_id = $1",
            )
            .bind(external_id)
            .bind(next_at)
            .bind(error)
            .execute(pool)
            .await?;
        });
        self.notify(Change::Queue);
        Ok(())
    }

    /// How many deletes the external SABnzbd has not confirmed yet.
    pub async fn forward_deletes_pending(&self) -> Result<u64, Error> {
        let n: i64 = on!(self, pool => sqlx::query_scalar(
            "SELECT COUNT(*) FROM sab_forward_deletes",
        )
        .fetch_one(pool)
        .await?);
        Ok(n.cast_unsigned())
    }
    /// The finished forwarded jobs whose files sit in the external completed folder
    /// (`storage` is the mapped local path), newest first, for the `/forwarded` tree.
    pub async fn forwarded_results(&self) -> Result<Vec<ForwardedResult>, Error> {
        let rows: Vec<(String, String, String, i64)> = on!(self, pool => sqlx::query_as(
            "SELECT category, job_name, storage, created_at FROM history \
             WHERE external_id IS NOT NULL AND storage IS NOT NULL AND status = $1 \
             ORDER BY created_at DESC, id",
        )
        .bind(crate::JobStatus::Completed as i16)
        .fetch_all(pool)
        .await?);
        Ok(rows
            .into_iter()
            .map(
                |(category, job_name, storage, created_at)| ForwardedResult {
                    category,
                    job_name,
                    storage,
                    created_at,
                },
            )
            .collect())
    }
}
