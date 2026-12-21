//! Handoffs to the Arrs and the conversions of finished downloads.

use super::{Db, Error, ItemId, JobId, Pool, Uuid};

/// A file written outside the tree for an Arr to import (a STRM or a copied subtitle).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub path: String,
    /// The item it points at or copies.
    pub item: ItemId,
    /// The job it was handed off with; absent when no job is known, as for a C#
    /// handoff whose history was not imported.
    pub job: Option<JobId>,
    /// Set for copies, which hold the item's bytes.
    pub size: Option<u64>,
}

#[derive(sqlx::FromRow)]
struct HandoffRow {
    path: String,
    item_id: Uuid,
    job_id: Option<Uuid>,
    size: Option<i64>,
}

impl From<HandoffRow> for Handoff {
    fn from(r: HandoffRow) -> Self {
        Self {
            path: r.path,
            item: ItemId(r.item_id),
            job: r.job_id.map(JobId),
            size: r.size.map(i64::cast_unsigned),
        }
    }
}

impl Db {
    /// Stamps download directories carried over without a job, as `(path, job)`, with
    /// that job and their own name, in one transaction. Directories that already have a
    /// job, and jobs another directory has, are left alone. Returns how many changed.
    pub async fn stamp_jobs(&self, dirs: &[(String, JobId)]) -> Result<u64, Error> {
        let sql = "UPDATE items SET job_id = $2, job_name = name WHERE path = $1 \
                   AND job_id IS NULL AND NOT EXISTS (SELECT 1 FROM items WHERE job_id = $2)";
        let mut stamped = 0;
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for (path, job) in dirs {
                let done = sqlx::query(sql).bind(path).bind(job.0).execute(&mut *tx).await?;
                stamped += done.rows_affected();
            }
            tx.commit().await?;
        });
        Ok(stamped)
    }

    /// Records files written outside the tree for an Arr to import; an existing path is
    /// left alone.
    pub async fn record_handoffs(&self, files: &[Handoff]) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for f in files {
                insert_handoff!(tx, f, "DO NOTHING");
            }
            tx.commit().await?;
        });
        Ok(())
    }

    /// Sets the job of recorded handoffs that have none, where the recorded path and item
    /// both match and the job's history row exists. A handoff without a job is skipped.
    /// Returns how many rows changed.
    pub async fn fill_handoff_jobs(&self, files: &[Handoff]) -> Result<u64, Error> {
        let sql = "UPDATE handoff_files SET job_id = $3 \
                   WHERE path = $1 AND item_id = $2 AND job_id IS NULL \
                   AND EXISTS (SELECT 1 FROM history WHERE id = $3)";
        let mut filled = 0;
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for f in files {
                let Some(job) = f.job else { continue };
                let done = sqlx::query(sql)
                    .bind(&f.path)
                    .bind(f.item.0)
                    .bind(job.0)
                    .execute(&mut *tx)
                    .await?;
                filled += done.rows_affected();
            }
            tx.commit().await?;
        });
        Ok(filled)
    }

    /// The item a handoff file at `path` points at.
    pub async fn handoff_item(&self, path: &str) -> Result<Option<ItemId>, Error> {
        let id: Option<Uuid> = on!(self, pool => sqlx::query_scalar(
            "SELECT item_id FROM handoff_files WHERE path = $1",
        )
        .bind(path)
        .fetch_optional(pool)
        .await?);
        Ok(id.map(ItemId))
    }

    /// Handoff files whose item, or whose job's history row, is gone.
    pub async fn stale_handoffs(&self) -> Result<Vec<Handoff>, Error> {
        let rows: Vec<HandoffRow> = on!(self, pool => sqlx::query_as(
            "SELECT path, item_id, job_id, size FROM handoff_files f \
             WHERE NOT EXISTS (SELECT 1 FROM items WHERE id = f.item_id) \
             OR (job_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM history WHERE id = f.job_id))",
        )
        .fetch_all(pool)
        .await?);
        Ok(rows.into_iter().map(Handoff::from).collect())
    }

    pub async fn forget_handoffs(&self, paths: &[String]) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for path in paths {
                sqlx::query("DELETE FROM handoff_files WHERE path = $1")
                    .bind(path)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
        Ok(())
    }

    /// The handoff files recorded for `item`, in path order.
    pub async fn handoffs_of_item(&self, item: ItemId) -> Result<Vec<Handoff>, Error> {
        let rows: Vec<HandoffRow> = on!(self, pool => sqlx::query_as(
            "SELECT path, item_id, job_id, size FROM handoff_files WHERE item_id = $1 \
             ORDER BY path",
        )
        .bind(item.0)
        .fetch_all(pool)
        .await?);
        Ok(rows.into_iter().map(Handoff::from).collect())
    }

    /// Records files we rewrote in place; a path already recorded takes the new size, so
    /// [`Db::stale_handoffs`] keeps recognizing it.
    pub async fn record_handoffs_rewritten(&self, files: &[Handoff]) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for f in files {
                insert_handoff!(tx, f, "DO UPDATE SET size = excluded.size");
            }
            tx.commit().await?;
        });
        Ok(())
    }
}
