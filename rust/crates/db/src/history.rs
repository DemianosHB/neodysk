//! History of finished jobs and the indexer scores derived from it.

use crate::watchdog::WatchdogOutcome;

use super::{
    BlobId, Change, DELETE_UNUSED_BLOB, Db, DeleteTarget, Error, Item, ItemId, JobId, JobStatus,
    ListingChange, Ordering, Pool, RELEASE_NZB, Uuid, fold, like_escape, now_ms, owe_delete,
};

/// A finished download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: JobId,
    pub created_at: i64,
    pub file_name: String,
    pub job_name: String,
    pub category: String,
    pub status: JobStatus,
    pub total_bytes: u64,
    pub download_seconds: i32,
    pub fail_message: Option<String>,
    /// The job's directory under `/content`, while it exists.
    pub download_dir: Option<ItemId>,
    pub nzb_blob: Option<BlobId>,
    /// The SAB `storage` path fixed when the job was handed off; `None` derives it from
    /// the mount.
    pub storage: Option<String>,
    /// The indexer the NZB came from, when known (v1 `HistoryItem.IndexerName`).
    pub indexer_name: Option<String>,
    /// The `nzo_id` the external SABnzbd gave a forwarded job (#571); `None` for every
    /// other job.
    pub external_id: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct HistoryRow {
    pub(crate) id: Uuid,
    created_at: i64,
    file_name: String,
    job_name: String,
    category: String,
    status: i16,
    total_bytes: i64,
    download_seconds: i32,
    fail_message: Option<String>,
    download_dir: Option<Uuid>,
    nzb_blob: Option<Uuid>,
    storage: Option<String>,
    indexer_name: Option<String>,
    external_id: Option<String>,
}

impl TryFrom<HistoryRow> for HistoryEntry {
    type Error = Error;

    fn try_from(r: HistoryRow) -> Result<Self, Error> {
        Ok(Self {
            id: JobId(r.id),
            created_at: r.created_at,
            file_name: r.file_name,
            job_name: r.job_name,
            category: r.category,
            status: match r.status {
                1 => JobStatus::Completed,
                2 => JobStatus::Failed,
                _ => return Err(Error::Corrupt("unknown job status")),
            },
            total_bytes: r.total_bytes.cast_unsigned(),
            download_seconds: r.download_seconds,
            fail_message: r.fail_message,
            download_dir: r.download_dir.map(ItemId),
            nzb_blob: r.nzb_blob.map(BlobId),
            storage: r.storage,
            indexer_name: r.indexer_name,
            external_id: r.external_id,
        })
    }
}

#[derive(sqlx::FromRow)]
struct HistoryListRow {
    #[sqlx(flatten)]
    entry: HistoryRow,
    dir_path: Option<String>,
}

/// One indexer's download aggregates over history, for the overview scoreboard
/// (v1 `GetOverviewStatsResponse.IndexerRow` without the derived fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexerScore {
    pub name: String,
    pub completed: u64,
    pub failed: u64,
    pub bytes_completed: u64,
    /// Sum of `download_seconds` over completed jobs; divide by `completed` for the mean.
    pub completed_seconds: u64,
    /// Play clicks a release of this indexer was streamed for (`play.stream-mode = direct`).
    /// They are no download jobs, so none of the other fields includes them.
    pub direct_plays: u64,
}

/// Filters and page for [`Db::history_page`]; `None` matches anything.
#[derive(Clone, Copy, Debug, Default)]
pub struct HistoryQuery<'a> {
    /// Only these jobs.
    pub ids: Option<&'a [JobId]>,
    pub category: Option<&'a str>,
    /// Case-insensitive substring of the job or file name.
    pub search: Option<&'a str>,
    /// As reported: a completed job whose folder is gone counts as failed.
    pub status: Option<JobStatus>,
    /// Leaves out jobs stored as failed that were created before this (Unix ms).
    pub failed_since: Option<i64>,
    /// Only show finished jobs newer than this finish time (Unix ms).
    pub finished_after: Option<i64>,
    pub offset: usize,
    /// `None` means all.
    pub limit: Option<usize>,
}

impl Db {
    /// Records finished jobs carried over from another install, in one transaction.
    /// Unlike [`Db::add_history`], no Arr hears about them: they finished long ago.
    pub async fn import_history(&self, entries: &[HistoryEntry]) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for h in entries {
                insert_history_row!(tx, h);
            }
            tx.commit().await?;
        });
        if !entries.is_empty() {
            self.listing_changed(|| ListingChange::Completed);
        }
        self.notify(Change::History);
        Ok(())
    }

    /// Records a finished job that was never queued here (imported or seeded), with its
    /// output.
    pub async fn add_history(
        &self,
        history: &HistoryEntry,
        items: &[Item],
        blobs: &[(BlobId, &[u8])],
    ) -> Result<(), Error> {
        let _announcing = self.announcing.read().await;
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            insert_history!(tx, history, items, blobs);
            tx.commit().await?;
        });
        self.history_listed(history, items);
        self.notify(Change::History);
        Ok(())
    }

    /// Announces the output of a job that went to history; a download directory that
    /// already existed now shows in `/completed-symlinks`.
    pub(crate) fn history_listed(&self, history: &HistoryEntry, items: &[Item]) {
        if items.is_empty() {
            if history.download_dir.is_some() {
                self.listing_changed(|| ListingChange::Completed);
            }
        } else {
            self.items_changed(items);
        }
    }

    pub async fn history_entry(&self, id: JobId) -> Result<Option<HistoryEntry>, Error> {
        let row: Option<HistoryRow> = on!(self, pool => sqlx::query_as(
            "SELECT id, created_at, file_name, job_name, category, status, total_bytes, \
             download_seconds, fail_message, download_dir, nzb_blob, storage, indexer_name, \
             external_id FROM history WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(pool)
        .await?);
        row.map(HistoryEntry::try_from).transpose()
    }

    /// Per-indexer download aggregates for jobs finished since `since_ms` (Unix ms), most
    /// active first — v1 `GetOverviewStatsController.BuildIndexersAsync` over 30 days.
    /// A direct play leaves no history row, so those are counted from the watchdog trail;
    /// clearing that log clears them.
    pub async fn indexer_scores(&self, since_ms: i64) -> Result<Vec<IndexerScore>, Error> {
        #[derive(sqlx::FromRow)]
        struct Row {
            name: String,
            completed: i64,
            failed: i64,
            bytes_completed: i64,
            completed_seconds: i64,
            direct_plays: i64,
        }
        // One click can leave several streamed attempts of an indexer (a stall failover).
        let rows: Vec<Row> = on!(self, pool => sqlx::query_as(
            "SELECT name, CAST(SUM(completed) AS BIGINT) AS completed, \
             CAST(SUM(failed) AS BIGINT) AS failed, \
             CAST(SUM(bytes_completed) AS BIGINT) AS bytes_completed, \
             CAST(SUM(completed_seconds) AS BIGINT) AS completed_seconds, \
             CAST(SUM(direct_plays) AS BIGINT) AS direct_plays FROM ( \
             SELECT indexer_name AS name, \
             CAST(SUM(CASE WHEN status = $2 THEN 1 ELSE 0 END) AS BIGINT) AS completed, \
             CAST(SUM(CASE WHEN status = $3 THEN 1 ELSE 0 END) AS BIGINT) AS failed, \
             CAST(SUM(CASE WHEN status = $2 THEN total_bytes ELSE 0 END) AS BIGINT) AS bytes_completed, \
             CAST(SUM(CASE WHEN status = $2 THEN download_seconds ELSE 0 END) AS BIGINT) AS completed_seconds, \
             CAST(0 AS BIGINT) AS direct_plays \
             FROM history WHERE indexer_name IS NOT NULL AND created_at >= $1 \
             GROUP BY indexer_name \
             UNION ALL \
             SELECT indexer_name, 0, 0, 0, 0, COUNT(DISTINCT click_id) \
             FROM watchdog_entries \
             WHERE result = $4 AND indexer_name <> '' AND attempted_at >= $1 \
             GROUP BY indexer_name \
             ) AS activity GROUP BY name",
        )
        .bind(since_ms)
        .bind(JobStatus::Completed as i16)
        .bind(JobStatus::Failed as i16)
        .bind(WatchdogOutcome::Streamed.as_i16())
        .fetch_all(pool)
        .await?);
        let mut out: Vec<IndexerScore> = rows
            .into_iter()
            .map(|r| IndexerScore {
                name: r.name,
                completed: r.completed.cast_unsigned(),
                failed: r.failed.cast_unsigned(),
                bytes_completed: r.bytes_completed.cast_unsigned(),
                completed_seconds: r.completed_seconds.cast_unsigned(),
                direct_plays: r.direct_plays.cast_unsigned(),
            })
            .collect();
        let activity = |s: &IndexerScore| s.completed + s.failed + s.direct_plays;
        out.sort_by(|a, b| (activity(b), &a.name).cmp(&(activity(a), &b.name)));
        Ok(out)
    }

    /// Every finished job, newest first, with the path of its download directory while it
    /// exists.
    pub async fn history(&self) -> Result<Vec<(HistoryEntry, Option<String>)>, Error> {
        Ok(self.history_page(&HistoryQuery::default()).await?.0)
    }

    /// One page of finished jobs matching `q`, newest first, with the path of each
    /// download directory while it exists, and how many match in total.
    pub async fn history_page(
        &self,
        q: &HistoryQuery<'_>,
    ) -> Result<(Vec<(HistoryEntry, Option<String>)>, u64), Error> {
        macro_rules! select {
            ($extra:expr) => {
                format!(
                    "SELECT h.id, h.created_at, h.file_name, h.job_name, h.category, h.status, \
                     h.total_bytes, h.download_seconds, h.fail_message, h.download_dir, \
                     h.nzb_blob, h.storage, h.indexer_name, h.external_id, i.path AS dir_path {}",
                    history_filter!($extra)
                )
            };
        }
        let search = q.search.map(|s| format!("%{}%", like_escape(&fold(s))));
        let status = q.status.map(|s| s as i16);
        let limit = q.limit.unwrap_or(usize::MAX);
        let (rows, total) = if let Some(ids) = q.ids {
            // One batched lookup for all ids; clients ask for the few jobs they track.
            use std::fmt::Write as _;
            let mut list = String::new();
            for (i, _) in ids.iter().enumerate() {
                if i > 0 {
                    list.push_str(", ");
                }
                let _ = write!(list, "${}", i + 6);
            }
            let extra = if ids.is_empty() {
                " AND 1 = 0".to_owned()
            } else {
                format!(" AND h.id IN ({list})")
            };
            let mut rows: Vec<HistoryListRow> = on!(self, pool => {
                let mut query = sqlx::query_as(sqlx::AssertSqlSafe(select!(extra)))
                .bind(q.category)
                .bind(search.as_deref())
                .bind(status)
                .bind(q.failed_since)
                .bind(q.finished_after);
                for id in ids {
                    query = query.bind(id.0);
                }
                query.fetch_all(pool).await?
            });
            rows.sort_by(|a, b| {
                (b.entry.created_at, a.entry.id).cmp(&(a.entry.created_at, b.entry.id))
            });
            let total = rows.len() as u64;
            let rows = rows.into_iter().skip(q.offset).take(limit).collect();
            (rows, total)
        } else {
            let page = select!(" ORDER BY h.created_at DESC, h.id LIMIT $6 OFFSET $7");
            let count = format!("SELECT COUNT(*) {}", history_filter!(""));
            let (rows, total): (Vec<HistoryListRow>, i64) = on!(self, pool => {
                let rows = sqlx::query_as(sqlx::AssertSqlSafe(page))
                    .bind(q.category)
                    .bind(search.as_deref())
                    .bind(status)
                    .bind(q.failed_since)
                    .bind(q.finished_after)
                    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                    .bind(i64::try_from(q.offset).unwrap_or(i64::MAX))
                    .fetch_all(pool)
                    .await?;
                let total = sqlx::query_scalar(sqlx::AssertSqlSafe(count))
                    .bind(q.category)
                    .bind(search.as_deref())
                    .bind(status)
                    .bind(q.failed_since)
                    .bind(q.finished_after)
                    .fetch_one(pool)
                    .await?;
                (rows, total)
            });
            (rows, total.cast_unsigned())
        };
        let rows = rows
            .into_iter()
            .map(|r| Ok((HistoryEntry::try_from(r.entry)?, r.dir_path)))
            .collect::<Result<_, Error>>()?;
        Ok((rows, total))
    }

    /// Ids of every finished job, or only of those that failed.
    pub async fn history_ids(&self, failed_only: bool) -> Result<Vec<JobId>, Error> {
        let ids: Vec<Uuid> = on!(self, pool => sqlx::query_scalar(
            "SELECT id FROM history WHERE status = 2 OR NOT $1",
        )
        .bind(failed_only)
        .fetch_all(pool)
        .await?);
        Ok(ids.into_iter().map(JobId).collect())
    }

    /// Forgets finished jobs; their downloads stay. A forwarded job (#571) is also deleted
    /// at the external SABnzbd, without its files. Returns how many were removed.
    pub async fn delete_history(&self, ids: &[JobId]) -> Result<u64, Error> {
        self.delete_history_with(ids, Some(false)).await
    }

    /// [`Db::delete_history`] for a caller that decides whether the external SABnzbd also
    /// deletes the files of forwarded jobs (`Some(del_files)`), or that must not touch the
    /// external SABnzbd at all (`None`), like the retention cleanup.
    pub async fn delete_history_with(
        &self,
        ids: &[JobId],
        external: Option<bool>,
    ) -> Result<u64, Error> {
        let removed = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let mut removed = 0;
            for id in ids {
                let row: Option<(Option<Uuid>, Option<String>)> = sqlx::query_as(
                    "DELETE FROM history WHERE id = $1 RETURNING nzb_blob, external_id",
                )
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some((blob, external_id)) = row {
                    removed += 1;
                    if let Some(blob) = blob {
                        release_nzb!(self, tx, blob);
                    }
                    if let (Some(external_id), Some(del_files)) = (external_id, external) {
                        owe_delete!(tx, external_id, DeleteTarget::History, del_files, now_ms());
                    }
                }
            }
            tx.commit().await?;
            removed
        });
        if removed > 0 {
            self.listing_changed(|| ListingChange::Completed);
            self.notify(Change::History);
        }
        Ok(removed)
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
}
