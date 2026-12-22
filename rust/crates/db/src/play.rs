//! v1-fork play-route queries, ported from `ProfilePlayController` and
//! `ProfileStreamStateService` (v1): completed-history lookups by release file name,
//! in-flight queue lookups, and the file items below a completed job's folder.

use std::collections::BTreeSet;

use crate::{Db, Error, HistoryEntry, HistoryRow, Item, ItemRow, Pool, on};
use infinidysk_core::{ItemId, ItemKind, JobId};

/// A queued job a play may wait for ([`Db::in_flight_queue`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InFlight {
    pub id: JobId,
    /// Its file name is one the click asked for; otherwise it only shares the content
    /// group, so it is another release of the same episode or film.
    pub same_release: bool,
}

/// A queue job's play linkage: its file name and content group (`{type}:{id}`, #61).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayLink {
    pub file_name: String,
    pub content_group_key: String,
}

/// `SELECT … FROM history …` column list shared with `HistoryRow`.
const HISTORY_COLUMNS: &str = "id, created_at, file_name, job_name, category, status, \
     total_bytes, download_seconds, fail_message, download_dir, nzb_blob, storage, indexer_name, external_id";

/// `SELECT … FROM items …` column list shared with `ItemRow`.
const ITEM_COLUMNS: &str = "id, parent_id, name, path, kind, size, meta_blob, nzb_blob, \
     created_at, release_date, health_state, encrypted, pinned";

fn is_excluded(exclude: &BTreeSet<String>, id: uuid::Uuid) -> bool {
    let s = id.as_simple().to_string();
    exclude.iter().any(|e| e.eq_ignore_ascii_case(&s))
}

impl Db {
    /// v1 `TryResolveExistingAsync` / `FindCompletedReleaseAsync`: completed history rows
    /// whose file name is one of `file_names` (exact match, like EF's `Contains`), newest
    /// first, excluding broken history ids. `category` optionally narrows to one category.
    pub async fn completed_history_by_file_names(
        &self,
        file_names: &[String],
        category: Option<&str>,
        exclude: &[String],
    ) -> Result<Vec<HistoryEntry>, Error> {
        let excluded: BTreeSet<String> = exclude.iter().cloned().collect();
        let sql = format!(
            "SELECT {HISTORY_COLUMNS} FROM history \
             WHERE status = 1 AND file_name = $1 AND ($2 IS NULL OR category = $2)"
        );
        let rows = on!(self, pool => {
            let mut rows = Vec::new();
            for name in file_names {
                let found: Vec<HistoryRow> = sqlx::query_as::<_, HistoryRow>(sqlx::AssertSqlSafe(sql.clone()))
                    .bind(name)
                    .bind(category)
                    .fetch_all(pool)
                    .await?;
                rows.extend(found);
            }
            rows
        });
        let mut entries: Vec<HistoryEntry> = rows
            .into_iter()
            .filter(|r| !is_excluded(&excluded, r.id))
            .map(HistoryEntry::try_from)
            .collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| std::cmp::Reverse(e.created_at));
        Ok(entries)
    }

    /// v1 `TryResolveExistingAsync` by content group: completed history rows committed for
    /// one of `content_group_keys` (`{type}:{id}`), newest first, excluding broken history
    /// ids. A release re-imported under another name still resolves, which a file-name
    /// match cannot see (#388).
    pub async fn completed_history_by_content_group(
        &self,
        content_group_keys: &[String],
        category: Option<&str>,
        exclude: &[String],
    ) -> Result<Vec<HistoryEntry>, Error> {
        let excluded: BTreeSet<String> = exclude.iter().cloned().collect();
        let sql = format!(
            "SELECT {HISTORY_COLUMNS} FROM history \
             WHERE status = 1 AND content_group_key = $1 AND ($2 IS NULL OR category = $2)"
        );
        let rows = on!(self, pool => {
            let mut rows = Vec::new();
            for key in content_group_keys {
                let found: Vec<HistoryRow> = sqlx::query_as::<_, HistoryRow>(sqlx::AssertSqlSafe(sql.clone()))
                    .bind(key)
                    .bind(category)
                    .fetch_all(pool)
                    .await?;
                rows.extend(found);
            }
            rows
        });
        let mut entries: Vec<HistoryEntry> = rows
            .into_iter()
            .filter(|r| !is_excluded(&excluded, r.id))
            .map(HistoryEntry::try_from)
            .collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| std::cmp::Reverse(e.created_at));
        Ok(entries)
    }

    /// v1 `CommitAsync` existing-queue lookup: the newest queued (not yet finished) job with
    /// this file name and category.
    pub async fn queue_item_by_file_name(
        &self,
        file_name: &str,
        category: &str,
    ) -> Result<Option<JobId>, Error> {
        let id = on!(self, pool => sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT id FROM queue WHERE file_name = $1 AND category = $2 \
             ORDER BY created_at DESC LIMIT 1"
        )
        .bind(file_name)
        .bind(category)
        .fetch_optional(pool)
        .await?);
        Ok(id.map(JobId))
    }

    /// v1 `FindInFlightQueueItemAsync`: the newest queued job whose file name is one of
    /// `file_names` or whose play content group is one of `content_group_keys` — a job
    /// queued from a differently named release of the same content still matches (#388).
    /// [`InFlight::same_release`] tells the two apart: a click on another release of the
    /// content must not wait long for it (#965).
    pub async fn in_flight_queue(
        &self,
        file_names: &[String],
        content_group_keys: &[String],
    ) -> Result<Option<InFlight>, Error> {
        const BY_NAME: &str = "SELECT id, created_at FROM queue WHERE file_name = $1 ORDER BY created_at DESC LIMIT 1";
        const BY_GROUP: &str = "SELECT id, created_at FROM queue WHERE content_group_key = $1 \
             ORDER BY created_at DESC LIMIT 1";
        let best = on!(self, pool => {
            let mut best: Option<(i64, uuid::Uuid, bool)> = None;
            for (sql, values, by_name) in [
                (BY_NAME, file_names, true),
                (BY_GROUP, content_group_keys, false),
            ] {
                for value in values {
                    let row: Option<(uuid::Uuid, i64)> = sqlx::query_as(sql)
                        .bind(value)
                        .fetch_optional(pool)
                        .await?;
                    if let Some((id, created_at)) = row
                        && best.as_ref().is_none_or(|(c, ..)| created_at > *c)
                    {
                        best = Some((created_at, id, by_name));
                    }
                }
            }
            best
        });
        Ok(best.map(|(_, id, same_release)| InFlight {
            id: JobId(id),
            same_release,
        }))
    }

    /// v1 `ProfileStreamStateService.GetReadyNzbFileNamesAsync`: the `file_names` (matched
    /// case-insensitively, like v1's `ToLower`) that have a completed, non-broken history
    /// entry with at least one video file below the job folder.
    pub async fn ready_nzb_file_names(
        &self,
        file_names: &[String],
        exclude: &[String],
        is_video: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>, Error> {
        let excluded: BTreeSet<String> = exclude.iter().cloned().collect();
        let sql = "SELECT h.id, h.file_name, i.name FROM history h \
             JOIN items d ON d.id = h.download_dir \
             JOIN items i ON substr(i.path, 1, length(d.path) + 1) = d.path || '/' \
             WHERE h.status = 1 AND LOWER(h.file_name) = LOWER($1) AND i.kind <> $2";
        let ready = on!(self, pool => {
            let mut ready = Vec::new();
            for name in file_names {
                let rows: Vec<(uuid::Uuid, String, String)> = sqlx::query_as::<_, (uuid::Uuid, String, String)>(sqlx::AssertSqlSafe(sql))
                    .bind(name)
                    .bind(ItemKind::Directory as i16)
                    .fetch_all(pool)
                    .await?;
                if rows
                    .iter()
                    .any(|(id, _, item_name)| !is_excluded(&excluded, *id) && is_video(item_name))
                {
                    ready.push(name.clone());
                }
            }
            ready
        });
        Ok(ready)
    }

    /// The queue job an item belongs to, walking up to the download directory that
    /// carries the job stamp (#61 failover linkage).
    pub async fn item_job(&self, mut id: ItemId) -> Result<Option<JobId>, Error> {
        loop {
            let row = on!(self, pool => sqlx::query_as::<_, (Option<uuid::Uuid>, Option<uuid::Uuid>)>(
                "SELECT parent_id, job_id FROM items WHERE id = $1"
            )
            .bind(id.0)
            .fetch_optional(pool)
            .await?);
            let Some((parent, job)) = row else {
                return Ok(None);
            };
            if let Some(job) = job {
                return Ok(Some(JobId(job)));
            }
            match parent {
                Some(parent) => id = ItemId(parent),
                None => return Ok(None),
            }
        }
    }

    /// The play content group a queue job was committed for, when it has one (#61).
    pub async fn queue_content_group(&self, job: JobId) -> Result<Option<String>, Error> {
        let cgk = on!(self, pool => sqlx::query_scalar::<_, Option<String>>(
            "SELECT content_group_key FROM queue WHERE id = $1"
        )
        .bind(job.0)
        .fetch_optional(pool)
        .await?);
        Ok(cgk.flatten())
    }

    /// The file name and play content group of a job, for the failover linkage (#61).
    /// The queue row is gone once the job finished, so the completed history row keeps it.
    pub async fn queue_play_link(&self, job: JobId) -> Result<Option<PlayLink>, Error> {
        let link = on!(self, pool => {
            let queued = sqlx::query_as::<_, (String, Option<String>)>(
                "SELECT file_name, content_group_key FROM queue WHERE id = $1"
            )
            .bind(job.0)
            .fetch_optional(pool)
            .await?;
            match queued {
                Some(row) => Some(row),
                None => sqlx::query_as::<_, (String, Option<String>)>(
                    "SELECT file_name, content_group_key FROM history WHERE id = $1"
                )
                .bind(job.0)
                .fetch_optional(pool)
                .await?,
            }
        });
        Ok(link.and_then(|(file_name, cgk)| {
            cgk.map(|content_group_key| PlayLink {
                file_name,
                content_group_key,
            })
        }))
    }

    /// Records the play content group of a job that already exists (#61). The worker may
    /// finish it at any time, so the history row is written too: queue first, so a job
    /// that finishes in between carries the group over itself.
    pub async fn set_queue_content_group(
        &self,
        job: JobId,
        content_group_key: Option<&str>,
    ) -> Result<(), Error> {
        on!(self, pool => for update in [
            "UPDATE queue SET content_group_key = $2 WHERE id = $1",
            "UPDATE history SET content_group_key = $2 WHERE id = $1",
        ] {
            sqlx::query(update)
                .bind(job.0)
                .bind(content_group_key)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// v1 `FindBestVideoAsync`'s items query: all file items below a completed job's
    /// folder (the history entry's `download_dir`), any depth.
    pub async fn history_file_items(&self, id: JobId) -> Result<Vec<Item>, Error> {
        let sql_items = format!(
            "SELECT {ITEM_COLUMNS} FROM items i \
             WHERE i.kind <> $1 AND substr(i.path, 1, length($2) + 1) = $2 || '/' \
             ORDER BY i.path"
        );
        let rows = on!(self, pool => {
            let dir_path: Option<String> = sqlx::query_scalar(
                "SELECT d.path FROM history h JOIN items d ON d.id = h.download_dir WHERE h.id = $1",
            )
            .bind(id.0)
            .fetch_optional(pool)
            .await?;
            match dir_path {
                None => Vec::new(),
                Some(dir_path) => {
                    sqlx::query_as::<_, ItemRow>(sqlx::AssertSqlSafe(sql_items))
                        .bind(ItemKind::Directory as i16)
                        .bind(&dir_path)
                        .fetch_all(pool)
                        .await?
                }
            }
        });
        rows.into_iter().map(Item::try_from).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_ids_match_case_insensitively() {
        let id = uuid::Uuid::new_v4();
        let excluded = BTreeSet::from([id.as_simple().to_string().to_uppercase()]);
        assert!(is_excluded(&excluded, id));
        assert!(!is_excluded(&BTreeSet::from(["nope".to_owned()]), id));
    }
}
