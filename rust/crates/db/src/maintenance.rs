//! Settings, accounts, retention and cleanup.

use super::{
    Change, DAY_MS, DELETE_UNUSED_BLOB, Db, EMPTY_DIR, Error, Item, ItemId, ItemKind, ItemRow,
    JobId, ListingChange, Ordering, Pool, RELEASE_NZB, Role, SUBTREE_BLOBS, USER, Uuid, now_ms,
};

/// `1` when file `$1` is under `/content`, created before `$2`, in no download history
/// lists.
const STILL_OUTSIDE_HISTORY: &str = "WITH RECURSIVE up (id, parent_id) AS ( \
        SELECT id, parent_id FROM items WHERE id = $1 \
        UNION ALL SELECT p.id, p.parent_id FROM items p JOIN up ON p.id = up.parent_id) \
    SELECT 1 FROM items WHERE id = $1 AND kind <> 1 AND path LIKE '/content/%' \
    AND created_at < $2 \
    AND NOT EXISTS (SELECT 1 FROM history h JOIN up ON h.download_dir = up.id)";

/// `1` when the cleanup first saw file `$1` unlinked at `$2` or earlier and saw it again
/// at `$3` or later.
const SEEN_UNLINKED: &str = "SELECT 1 FROM unlinked_files \
    WHERE item_id = $1 AND first_seen_at <= $2 AND last_seen_at >= $3";

/// Records file `$1` as seen unlinked at `$2`, if it still exists. A record last seen
/// before `$3` starts over at `$2`.
const NOTE_UNLINKED: &str = "INSERT INTO unlinked_files (item_id, first_seen_at, last_seen_at) \
    SELECT $1, $2, $2 WHERE EXISTS (SELECT 1 FROM items WHERE id = $1) \
    ON CONFLICT (item_id) DO UPDATE SET \
    first_seen_at = CASE WHEN unlinked_files.last_seen_at < $3 \
        THEN excluded.first_seen_at ELSE unlinked_files.first_seen_at END, \
    last_seen_at = excluded.last_seen_at";

/// Empty folders below `/content/<category>` created before `$1` in no download history
/// lists.
const EMPTY_DIRS_OUTSIDE_HISTORY: &str = concat!(
    "SELECT id FROM items d WHERE kind = 1 AND path LIKE '/content/%/%' AND created_at < $1 \
     AND NOT EXISTS (SELECT 1 FROM items c WHERE c.parent_id = d.id) AND id NOT IN ",
    in_history!(),
    " LIMIT 500"
);

/// Every item of the tree at `$1`, the root included, in id order, with whether an Arr
/// owns or links to it and whether a history row other than job `$2`'s names it as its folder.
const UNREAD_MEMBERS: &str = "WITH RECURSIVE sub (id) AS ( \
        SELECT id FROM items WHERE id = $1 \
        UNION ALL SELECT child.id FROM items child JOIN sub ON child.parent_id = sub.id) \
    SELECT i.id, i.path, i.kind, i.size, i.last_read_at, \
        (EXISTS (SELECT 1 FROM arr_owners a WHERE a.item_id = i.id) \
            OR EXISTS (SELECT 1 FROM arr_link_holds h WHERE h.item_id = i.id)) AS owned, \
        EXISTS (SELECT 1 FROM history other \
            WHERE other.download_dir = i.id AND other.id <> $2) AS other_history \
    FROM items i JOIN sub ON sub.id = i.id ORDER BY i.id";

/// A completed download the unread-download cleanup considers, with its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadDownload {
    pub job: JobId,
    /// When the job finished, Unix milliseconds.
    pub created_at: i64,
    pub job_name: String,
    pub category: String,
    /// The job's directory under `/content`.
    pub dir: ItemId,
    pub dir_path: String,
    /// The latest external read of anything below the download directory, Unix ms.
    pub last_read: Option<i64>,
    pub files: Vec<UnreadFile>,
}

/// One file of an [`UnreadDownload`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadFile {
    pub id: ItemId,
    pub path: String,
    pub size: Option<u64>,
}

#[derive(sqlx::FromRow)]
struct UnreadRow {
    id: Uuid,
    created_at: i64,
    job_name: String,
    category: String,
    download_dir: Uuid,
    dir_path: String,
    last_read: Option<i64>,
    file_id: Option<Uuid>,
    file_path: Option<String>,
    file_size: Option<i64>,
}

/// When the unlinked-file cleanup first and last saw a file unlinked, Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnlinkedRecord {
    pub id: ItemId,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
}

/// A published download that remove unread downloads may consider: a folder right
/// below `/content/<category>` stamped with its job, whose history, while it lasts, says
/// it completed into this folder. See [`Db::unread_roots`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadRoot {
    pub dir: ItemId,
    pub job: JobId,
    pub path: String,
    /// The category folder's name as it is below `/content`.
    pub folder_category: String,
    /// The job's SAB category, while its history row lasts.
    pub history_category: Option<String>,
    /// Whether the submitter opted the download into unread cleanup with the unread
    /// cleanup key, so shared Arr categories do not protect it.
    pub unread_consent: bool,
    /// When the download finished, Unix milliseconds: the later of the folder's creation
    /// and its history row, or the folder's creation once history is gone.
    pub completed_ms: i64,
}

/// One item of an [`UnreadRoot`]'s tree, the root included. See [`Db::unread_members`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadMember {
    pub id: ItemId,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    /// When a qualifying read through FUSE or `WebDAV` was last recorded, Unix milliseconds.
    pub read_ms: Option<i64>,
    /// An Arr imported it.
    pub owned: bool,
    /// Another job's history row names it as its download folder.
    pub other_history: bool,
}

type UnreadRootRow = (Uuid, Uuid, String, String, Option<String>, bool, i64);

type UnreadMemberRow = (Uuid, String, i16, Option<i64>, Option<i64>, bool, bool);

fn unread_root(row: UnreadRootRow) -> UnreadRoot {
    let (dir, job, path, folder_category, history_category, unread_consent, completed_ms) = row;
    UnreadRoot {
        dir: ItemId(dir),
        job: JobId(job),
        path,
        folder_category,
        history_category,
        unread_consent,
        completed_ms,
    }
}

fn unread_member(row: UnreadMemberRow) -> UnreadMember {
    let (id, path, kind, size, read_ms, owned, other_history) = row;
    UnreadMember {
        id: ItemId(id),
        path,
        is_dir: kind == ItemKind::Directory as i16,
        size_bytes: size.map_or(0, i64::cast_unsigned),
        read_ms,
        owned,
        other_history,
    }
}

impl Db {
    /// Files under `/content` created before `before` that no download in history holds,
    /// in path order: what the unlinked-file cleanup may remove.
    pub async fn files_outside_history(&self, before: i64) -> Result<Vec<Item>, Error> {
        const SQL: &str = concat!(
            select_items!(
                "WHERE kind <> 1 AND path LIKE '/content/%' AND created_at < $1 AND id NOT IN "
            ),
            in_history!(),
            " ORDER BY path"
        );
        let rows: Vec<ItemRow> =
            on!(self, pool => sqlx::query_as(SQL).bind(before).fetch_all(pool).await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// Stamps an external (`WebDAV` or FUSE) read on `item`, at most once a day per item:
    /// the durable last-read the unread-download cleanup counts. Internal reads (health
    /// checks, imports, analysis) never call this.
    pub async fn mark_read(&self, item: ItemId) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE items SET last_read_at = $2 \
                 WHERE id = $1 AND (last_read_at IS NULL OR last_read_at <= $2 - $3)",
            )
            .bind(item.0)
            .bind(now_ms())
            .bind(DAY_MS)
            .execute(pool)
            .await?;
            Ok(())
        })
    }

    /// Completed downloads created before `cutoff` that nothing has read since — the
    /// later of their finish and their latest external read is older than `cutoff` —
    /// oldest first, each with its download directory and files: what the unread-download
    /// cleanup considers. Which categories an Arr owns is the caller's call.
    pub async fn unread_downloads(&self, cutoff: i64) -> Result<Vec<UnreadDownload>, Error> {
        const SQL: &str = concat!(
            "WITH RECURSIVE sub (id, root) AS (",
            "SELECT h.download_dir, h.download_dir FROM history h",
            " WHERE h.status = 1 AND h.download_dir IS NOT NULL AND h.created_at < $1",
            " UNION ALL",
            " SELECT i.id, sub.root FROM items i JOIN sub ON i.parent_id = sub.id",
            "), read_at AS (",
            " SELECT sub.root AS dir, MAX(i.last_read_at) AS last_read",
            " FROM sub JOIN items i ON i.id = sub.id GROUP BY sub.root",
            ") ",
            "SELECT h.id, h.created_at, h.job_name, h.category, h.download_dir,",
            " d.path AS dir_path, r.last_read,",
            " f.id AS file_id, f.path AS file_path, f.size AS file_size",
            " FROM history h",
            " JOIN items d ON d.id = h.download_dir",
            " LEFT JOIN read_at r ON r.dir = h.download_dir",
            " LEFT JOIN sub ON sub.root = h.download_dir",
            " LEFT JOIN items f ON f.id = sub.id AND f.kind <> 1",
            " WHERE h.status = 1 AND h.created_at < $1 AND (r.last_read IS NULL OR r.last_read < $1)",
            " ORDER BY h.created_at, h.id, f.path"
        );
        let rows: Vec<UnreadRow> =
            on!(self, pool => sqlx::query_as(SQL).bind(cutoff).fetch_all(pool).await?);
        let mut downloads: Vec<UnreadDownload> = Vec::new();
        for row in rows {
            let job = JobId(row.id);
            // Rows of one job are contiguous: the order puts h.id before f.path.
            let slot = match downloads.last_mut() {
                Some(last) if last.job == job => last,
                _ => {
                    downloads.push(UnreadDownload {
                        job,
                        created_at: row.created_at,
                        job_name: row.job_name,
                        category: row.category,
                        dir: ItemId(row.download_dir),
                        dir_path: row.dir_path,
                        last_read: row.last_read,
                        files: Vec::new(),
                    });
                    downloads.last_mut().expect("just pushed")
                }
            };
            if let (Some(id), Some(path)) = (row.file_id, row.file_path) {
                slot.files.push(UnreadFile {
                    id: ItemId(id),
                    path,
                    size: row.file_size.map(i64::cast_unsigned),
                });
            }
        }
        Ok(downloads)
    }

    /// When the unlinked-file cleanup first and last saw each file unlinked.
    pub async fn unlinked_records(&self) -> Result<Vec<UnlinkedRecord>, Error> {
        const SQL: &str = "SELECT item_id, first_seen_at, last_seen_at FROM unlinked_files";
        let rows: Vec<(Uuid, i64, i64)> =
            on!(self, pool => sqlx::query_as(SQL).fetch_all(pool).await?);
        Ok(rows
            .into_iter()
            .map(|(id, first_seen_at, last_seen_at)| UnlinkedRecord {
                id: ItemId(id),
                first_seen_at,
                last_seen_at,
            })
            .collect())
    }

    /// Records that a cleanup run at `at` saw `seen` unlinked, and forgets the record of
    /// every file not in `unlinked` (linked again, or back in history). A record last
    /// seen before `stale_before` starts over at `at`; one of a file in `unlinked` but not
    /// in `seen` is forgotten, so that file starts over when a run next sees it. One
    /// transaction.
    pub async fn note_unlinked(
        &self,
        unlinked: &[ItemId],
        seen: &[ItemId],
        at: i64,
        stale_before: i64,
    ) -> Result<(), Error> {
        let unlinked: std::collections::HashSet<Uuid> = unlinked.iter().map(|id| id.0).collect();
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let recorded: Vec<Uuid> = sqlx::query_scalar("SELECT item_id FROM unlinked_files")
                .fetch_all(&mut *tx)
                .await?;
            for id in recorded.into_iter().filter(|id| !unlinked.contains(id)) {
                sqlx::query("DELETE FROM unlinked_files WHERE item_id = $1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            let seen_ids: std::collections::HashSet<Uuid> = seen.iter().map(|id| id.0).collect();
            for id in unlinked.iter().filter(|id| !seen_ids.contains(id)) {
                sqlx::query("DELETE FROM unlinked_files WHERE item_id = $1 AND last_seen_at < $2")
                    .bind(id)
                    .bind(stale_before)
                    .execute(&mut *tx)
                    .await?;
            }
            for id in seen {
                sqlx::query(NOTE_UNLINKED)
                    .bind(id.0)
                    .bind(at)
                    .bind(stale_before)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
        Ok(())
    }

    /// Deletes file `id` like [`Db::delete_item`] if it still is one of
    /// [`Db::files_outside_history`] for `before`, and the cleanup run at `before` saw it
    /// unlinked after first seeing it at `seen_by` or earlier, checked in the same
    /// transaction. Returns whether it went.
    pub async fn delete_unlinked(
        &self,
        id: ItemId,
        before: i64,
        seen_by: i64,
    ) -> Result<bool, Error> {
        // History keeps a file through its download folder, any folder above it. A history
        // insert's foreign-key check share-locks that folder's row; SQLite has one writer.
        // The lock skips busy rows instead of waiting: other deletes lock a file before its
        // folder (removing the job folder it empties) or a folder before its files (the
        // cascade), so waiting in either order can deadlock. A file whose file or folder row
        // is busy stays, and its sighting stays for the next run.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const LOCK: &str = "WITH RECURSIVE up (id, parent_id) AS ( \
                SELECT id, parent_id FROM items WHERE id = $1 \
                UNION ALL SELECT p.id, p.parent_id FROM items p JOIN up ON p.id = up.parent_id), \
            locked AS (SELECT id FROM items WHERE id IN (SELECT id FROM up) \
                FOR UPDATE SKIP LOCKED) \
            SELECT (SELECT count(*) FROM locked) = (SELECT count(*) FROM up)";
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let still: Option<i32> = sqlx::query_scalar(STILL_OUTSIDE_HISTORY)
                .bind(id.0)
                .bind(before)
                .fetch_optional(pool)
                .await?;
            if still.is_none() {
                return Ok(false);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                let all: bool = sqlx::query_scalar(LOCK).bind(id.0).fetch_one(&mut *tx).await?;
                if !all {
                    // Roll back now: a dropped transaction only rolls back when its
                    // connection is next used, and until then its row locks make the
                    // next call's `SKIP LOCKED` see busy rows that nobody holds.
                    tx.rollback().await?;
                    return Ok(false);
                }
            }
            let still: Option<i32> = sqlx::query_scalar(STILL_OUTSIDE_HISTORY)
                .bind(id.0)
                .bind(before)
                .fetch_optional(&mut *tx)
                .await?;
            let seen: Option<i32> = sqlx::query_scalar(SEEN_UNLINKED)
                .bind(id.0)
                .bind(seen_by)
                .bind(before)
                .fetch_optional(&mut *tx)
                .await?;
            let removed = if still.is_some() && seen.is_some() {
                let removed = delete_subtree!(self, tx, id.0);
                tx.commit().await?;
                removed
            } else {
                tx.rollback().await?;
                0
            };
            removed > 0
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    /// Deletes the history row of job `job` together with its download directory `dir` and
    /// the subtree below it — content and history go as one, so a later play imports the
    /// job again as new — if the job is still there and no Arr owns or links to anything
    /// below `dir`, both checked in the same transaction. Returns whether it went.
    pub async fn delete_unread(&self, job: JobId, dir: ItemId) -> Result<bool, Error> {
        // Like delete_unowned: an owner insert's foreign-key check share-locks the item
        // row; SQLite has one writer, and READ COMMITTED lets the recheck below see an
        // owner committed while the lock waited.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const LOCK: &str = "SELECT 1 FROM items WHERE id = $1 FOR UPDATE";
        const STILL_UNREAD: &str = concat!(
            "WITH RECURSIVE sub (id) AS (",
            "SELECT id FROM items WHERE id = $2",
            " UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id",
            ") ",
            "SELECT 1 FROM history h WHERE h.id = $1 AND h.download_dir = $2",
            " AND NOT EXISTS (SELECT 1 FROM arr_owners WHERE item_id IN (SELECT id FROM sub))",
            " AND NOT EXISTS (SELECT 1 FROM arr_link_holds WHERE item_id IN (SELECT id FROM sub))"
        );
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let still: Option<i32> = sqlx::query_scalar(STILL_UNREAD)
                .bind(job.0)
                .bind(dir.0)
                .fetch_optional(pool)
                .await?;
            if still.is_none() {
                return Ok(false);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                sqlx::query(LOCK).bind(dir.0).execute(&mut *tx).await?;
            }
            let still: Option<i32> = sqlx::query_scalar(STILL_UNREAD)
                .bind(job.0)
                .bind(dir.0)
                .fetch_optional(&mut *tx)
                .await?;
            if still.is_some() {
                let blob: Option<Option<Uuid>> =
                    sqlx::query_scalar("DELETE FROM history WHERE id = $1 RETURNING nzb_blob")
                        .bind(job.0)
                        .fetch_optional(&mut *tx)
                        .await?;
                if let Some(Some(blob)) = blob {
                    release_nzb!(self, tx, blob);
                }
                delete_subtree!(self, tx, dir.0);
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            still.is_some()
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.listing_changed(|| ListingChange::Completed);
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    /// Deletes one batch of the empty folders below `/content/<category>` created before
    /// `before` that no download in history holds, and the folders that leaves empty up to
    /// their job folder. Returns how many folders went; 0 once none is left.
    pub async fn delete_empty_dirs(&self, before: i64) -> Result<u64, Error> {
        let removed = on!(self, pool => {
            let any: Vec<Uuid> = sqlx::query_scalar(EMPTY_DIRS_OUTSIDE_HISTORY)
                .bind(before)
                .fetch_all(pool)
                .await?;
            if any.is_empty() {
                return Ok(0);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let dirs: Vec<Uuid> = sqlx::query_scalar(EMPTY_DIRS_OUTSIDE_HISTORY)
                .bind(before)
                .fetch_all(&mut *tx)
                .await?;
            let mut removed = 0;
            for &dir in &dirs {
                removed += delete_subtree!(self, tx, dir);
            }
            tx.commit().await?;
            removed
        });
        if removed > 0 {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(removed)
    }

    /// Records a qualifying external read of file `id` at `at_ms`, at most once a day:
    /// a stamp less than a day older than `at_ms`, or newer, stays. Returns the stamp the
    /// file has now, or `None` when it is gone or a folder.
    pub async fn note_external_read(&self, id: ItemId, at_ms: i64) -> Result<Option<i64>, Error> {
        // Only a row that changes is updated, so an unchanged one fires no transfer trigger.
        const NOTE: &str = "UPDATE items SET last_read_at = $2 \
            WHERE id = $1 AND kind <> 1 AND (last_read_at IS NULL OR last_read_at <= $3) \
            RETURNING last_read_at";
        const CURRENT: &str = "SELECT last_read_at FROM items WHERE id = $1 AND kind <> 1";
        on!(self, pool => {
            let noted: Option<Option<i64>> = sqlx::query_scalar(NOTE)
                .bind(id.0)
                .bind(at_ms)
                .bind(at_ms.saturating_sub(DAY_MS))
                .fetch_optional(pool)
                .await?;
            if let Some(stamp) = noted {
                return Ok(stamp);
            }
            // The outer option is whether the file exists; the inner one is SQL NULL.
            let current: Option<Option<i64>> = sqlx::query_scalar(CURRENT)
                .bind(id.0)
                .fetch_optional(pool)
                .await?;
            Ok(current.flatten())
        })
    }

    /// Published downloads that finished at `cutoff` or earlier, oldest first; see
    /// [`UnreadRoot`]. Their files, owners and reads are checked one download at a time
    /// with [`Db::unread_members`].
    pub async fn unread_roots(&self, cutoff: i64) -> Result<Vec<UnreadRoot>, Error> {
        const SQL: &str = unread_roots!("");
        let rows: Vec<UnreadRootRow> = on!(self, pool => sqlx::query_as(SQL)
            .bind(ItemId::CONTENT.0)
            .bind(cutoff)
            .fetch_all(pool)
            .await?);
        Ok(rows.into_iter().map(unread_root).collect())
    }

    /// Every item of `root`'s tree, the folder included, in id order.
    pub async fn unread_members(&self, root: &UnreadRoot) -> Result<Vec<UnreadMember>, Error> {
        let rows: Vec<UnreadMemberRow> = on!(self, pool => sqlx::query_as(UNREAD_MEMBERS)
            .bind(root.dir.0)
            .bind(root.job.0)
            .fetch_all(pool)
            .await?);
        Ok(rows.into_iter().map(unread_member).collect())
    }

    /// Deletes download `root` with its completed history row and every item below it, if,
    /// checked in the same transaction, it is still `root` for `cutoff`, its tree is
    /// exactly `expected` (ids and paths), no member has an owner or another job's history,
    /// and no file was read after `cutoff` less a day. Returns whether it went.
    pub async fn delete_unread_download(
        &self,
        root: &UnreadRoot,
        expected: &[UnreadMember],
        cutoff: i64,
    ) -> Result<bool, Error> {
        // As in `delete_unlinked`: locking every row of the tree holds out new children,
        // owners and history rows that would reference it, and busy rows skip the download
        // instead of waiting. SQLite has one writer.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const LOCK: &str = "WITH RECURSIVE sub (id) AS ( \
                SELECT id FROM items WHERE id = $1 \
                UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id), \
            locked AS (SELECT id FROM items WHERE id IN (SELECT id FROM sub) \
                FOR UPDATE SKIP LOCKED) \
            SELECT (SELECT count(*) FROM locked) = (SELECT count(*) FROM sub)";
        const ROOT: &str = unread_roots!("AND d.id = $3");
        const DELETE_HISTORY: &str = "DELETE FROM history \
            WHERE id = $1 AND download_dir = $2 AND status = 1 RETURNING nzb_blob";
        let read_by = cutoff.saturating_sub(DAY_MS);
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                let all: bool = sqlx::query_scalar(LOCK)
                    .bind(root.dir.0)
                    .fetch_one(&mut *tx)
                    .await?;
                if !all {
                    // Roll back now: a dropped transaction only rolls back when its
                    // connection is next used, and until then its row locks make the
                    // next call's `SKIP LOCKED` see busy rows that nobody holds.
                    tx.rollback().await?;
                    return Ok(false);
                }
            }
            let now: Option<UnreadRootRow> = sqlx::query_as(ROOT)
                .bind(ItemId::CONTENT.0)
                .bind(cutoff)
                .bind(root.dir.0)
                .fetch_optional(&mut *tx)
                .await?;
            if now.map(unread_root).as_ref() != Some(root) {
                tx.rollback().await?;
                return Ok(false);
            }
            let members: Vec<UnreadMemberRow> = sqlx::query_as(UNREAD_MEMBERS)
                .bind(root.dir.0)
                .bind(root.job.0)
                .fetch_all(&mut *tx)
                .await?;
            let members: Vec<UnreadMember> = members.into_iter().map(unread_member).collect();
            let same = members.len() == expected.len()
                && members
                    .iter()
                    .zip(expected)
                    .all(|(m, e)| m.id == e.id && m.path == e.path);
            let free = members.iter().all(|m| {
                !m.owned && !m.other_history && m.read_ms.is_none_or(|ms| ms <= read_by)
            });
            if !same || !free || members.iter().all(|m| m.is_dir) {
                tx.rollback().await?;
                return Ok(false);
            }
            // Pruned history leaves no row, which is normal.
            let blob: Option<Option<Uuid>> = sqlx::query_scalar(DELETE_HISTORY)
                .bind(root.job.0)
                .bind(root.dir.0)
                .fetch_optional(&mut *tx)
                .await?;
            if delete_subtree!(self, tx, root.dir.0) == 0 {
                tx.rollback().await?;
                return Ok(false);
            }
            if let Some(Some(blob)) = blob {
                release_nzb!(self, tx, blob);
            }
            tx.commit().await?;
            true
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(deleted)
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

    pub(crate) async fn config_write(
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
        if done == 1 {
            // Its passkeys go with it, so a new account of the same name starts clean.
            on!(self, pool => sqlx::query("DELETE FROM passkeys WHERE username = $1")
                .bind(username)
                .execute(pool)
                .await?
                .rows_affected());
        }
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

    /// Starts two-factor enrollment for an account: stores a fresh `secret` that does
    /// nothing until [`Db::totp_enable`]. `false` when the account is missing or already
    /// has two-factor on.
    pub async fn totp_start(&self, username: &str, secret: &str) -> Result<bool, Error> {
        let sql = "UPDATE accounts SET totp_secret = $1, totp_last_step = 0, totp_recovery = '' \
                   WHERE username = $2 AND totp_enabled = FALSE";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(secret)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// The secret of an enrollment that is not confirmed yet.
    pub async fn totp_pending(&self, username: &str) -> Result<Option<String>, Error> {
        let sql = "SELECT totp_secret FROM accounts \
                   WHERE username = $1 AND totp_enabled = FALSE AND totp_secret IS NOT NULL";
        let row: Option<(String,)> = on!(self, pool => sqlx::query_as(sql)
            .bind(username)
            .fetch_optional(pool)
            .await?);
        Ok(row.map(|(secret,)| secret))
    }

    /// Turns two-factor on for the enrollment holding `secret`, with the hashed recovery
    /// codes and the step of the code that confirmed it. `false` when the enrollment is gone.
    pub async fn totp_enable(
        &self,
        username: &str,
        secret: &str,
        recovery: &[String],
        step: i64,
    ) -> Result<bool, Error> {
        let sql = "UPDATE accounts SET totp_enabled = TRUE, totp_recovery = $1, totp_last_step = $2, \
                   totp_epoch = totp_epoch + 1 \
                   WHERE username = $3 AND totp_secret = $4 AND totp_enabled = FALSE";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(recovery.join(","))
            .bind(step)
            .bind(username)
            .bind(secret)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// `(username, secret if on, epoch)` of every account that has or had two-factor. The
    /// epoch changes whenever it is turned on or removed, so it keeps old sessions dead.
    pub async fn totp_accounts(&self) -> Result<Vec<(String, Option<String>, i64)>, Error> {
        let sql = "SELECT username, CASE WHEN totp_enabled THEN totp_secret END, totp_epoch \
                   FROM accounts WHERE totp_epoch > 0";
        Ok(on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?))
    }

    /// `(username, secret)` of every account with two-factor on.
    pub async fn totp_secrets(&self) -> Result<Vec<(String, String)>, Error> {
        let sql = "SELECT username, totp_secret FROM accounts \
                   WHERE totp_enabled = TRUE AND totp_secret IS NOT NULL";
        Ok(on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?))
    }

    /// The hashed recovery codes an account has left; empty when it has none or no two-factor.
    pub async fn totp_recovery(&self, username: &str) -> Result<Vec<String>, Error> {
        let sql = "SELECT totp_recovery FROM accounts WHERE username = $1 AND totp_enabled = TRUE";
        let row: Option<(String,)> = on!(self, pool => sqlx::query_as(sql)
            .bind(username)
            .fetch_optional(pool)
            .await?);
        Ok(row.map_or_else(Vec::new, |(codes,)| {
            codes
                .split(',')
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
                .collect()
        }))
    }

    /// Accepts a code for `step` unless that step, or a later one, was used already.
    /// The check and the write are one statement, so two requests with the same code
    /// cannot both win.
    pub async fn totp_use_step(&self, username: &str, step: i64) -> Result<bool, Error> {
        let sql = "UPDATE accounts SET totp_last_step = $1 \
                   WHERE username = $2 AND totp_enabled = TRUE AND totp_last_step < $1";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(step)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// The step of the last accepted code.
    pub async fn totp_last_step(&self, username: &str) -> Result<i64, Error> {
        let sql = "SELECT totp_last_step FROM accounts WHERE username = $1";
        let row: Option<(i64,)> = on!(self, pool => sqlx::query_as(sql)
            .bind(username)
            .fetch_optional(pool)
            .await?);
        Ok(row.map_or(0, |(step,)| step))
    }

    /// Replaces the recovery codes `old` with `new` only if they are still `old`, so a
    /// recovery code works once even when two requests race.
    pub async fn totp_spend_recovery(
        &self,
        username: &str,
        old: &[String],
        new: &[String],
    ) -> Result<bool, Error> {
        let sql = "UPDATE accounts SET totp_recovery = $1 \
                   WHERE username = $2 AND totp_enabled = TRUE AND totp_recovery = $3";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(new.join(","))
            .bind(username)
            .bind(old.join(","))
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// Removes two-factor, or an unconfirmed enrollment, from an account. `false` when
    /// the account has neither.
    pub async fn totp_clear(&self, username: &str) -> Result<bool, Error> {
        let sql = "UPDATE accounts SET totp_secret = NULL, totp_enabled = FALSE, \
                   totp_last_step = 0, totp_recovery = '', totp_epoch = totp_epoch + 1 \
                   WHERE username = $1 AND totp_secret IS NOT NULL";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }
}
