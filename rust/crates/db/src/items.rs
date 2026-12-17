//! Items (folders and files) and their blobs.

use super::{
    BlobId, Change, DELETE_UNUSED_BLOB, Db, EMPTY_DIR, Error, Guarded, HealthState, HealthStatus,
    ItemId, ItemKind, JobId, JobStatus, LOCK_SUBTREE, ListingChange, Ordering, Pool, RELEASE_NZB,
    SUBTREE_BLOBS, Uuid, fold, now_ms,
};
use crate::{HealthCheck, INSERT_HEALTH_CHECK};

/// `1` when a file is anywhere below item `$1`.
const HOLDS_FILES: &str = "WITH RECURSIVE sub (id) AS ( \
        SELECT id FROM items WHERE parent_id = $1 \
        UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
    SELECT 1 FROM items WHERE id IN (SELECT id FROM sub) AND kind <> 1 LIMIT 1";

/// A file or directory in the virtual tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: ItemId,
    /// `None` only for the root.
    pub parent: Option<ItemId>,
    pub name: String,
    pub path: String,
    pub kind: ItemKind,
    pub size: Option<u64>,
    pub meta_blob: Option<BlobId>,
    pub nzb_blob: Option<BlobId>,
    /// Unix milliseconds.
    pub created_at: i64,
    /// When the release was posted, Unix milliseconds.
    pub release_date: Option<i64>,
    pub health_state: HealthState,
    /// An encrypted archive member, read through AES.
    pub encrypted: bool,
    /// Pinned to the disk cache: a prefetch holds the file there and eviction skips it.
    pub pinned: bool,
}

impl Item {
    /// A new child of `parent`; `name` must be one non-empty path component.
    pub fn child(parent: &Self, name: &str, kind: ItemKind) -> Result<Self, Error> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
            return Err(Error::InvalidName(name.to_owned()));
        }
        let sep = if parent.path.ends_with('/') { "" } else { "/" };
        Ok(Self {
            id: ItemId::new(),
            parent: Some(parent.id),
            name: name.to_owned(),
            path: format!("{}{sep}{name}", parent.path),
            kind,
            size: None,
            meta_blob: None,
            nzb_blob: None,
            created_at: now_ms(),
            release_date: None,
            health_state: HealthState::Unchecked,
            encrypted: false,
            pinned: false,
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct ItemRow {
    id: Uuid,
    parent_id: Option<Uuid>,
    name: String,
    path: String,
    kind: i16,
    size: Option<i64>,
    meta_blob: Option<Uuid>,
    nzb_blob: Option<Uuid>,
    created_at: i64,
    release_date: Option<i64>,
    health_state: i16,
    encrypted: i16,
    pinned: i16,
}

impl TryFrom<ItemRow> for Item {
    type Error = Error;

    fn try_from(r: ItemRow) -> Result<Self, Error> {
        Ok(Self {
            id: ItemId(r.id),
            parent: r.parent_id.map(ItemId),
            name: r.name,
            path: r.path,
            kind: ItemKind::try_from(r.kind).map_err(|_| Error::Corrupt("unknown item kind"))?,
            size: r
                .size
                .map(|s| u64::try_from(s).map_err(|_| Error::Corrupt("negative item size")))
                .transpose()?,
            meta_blob: r.meta_blob.map(BlobId),
            nzb_blob: r.nzb_blob.map(BlobId),
            created_at: r.created_at,
            release_date: r.release_date,
            health_state: HealthState::try_from(r.health_state)?,
            encrypted: r.encrypted != 0,
            pinned: r.pinned != 0,
        })
    }
}

impl Db {
    pub async fn item(&self, id: ItemId) -> Result<Option<Item>, Error> {
        let sql = select_items!("WHERE id = $1");
        let row: Option<ItemRow> =
            on!(self, pool => sqlx::query_as(sql).bind(id.0).fetch_optional(pool).await?);
        row.map(Item::try_from).transpose()
    }

    /// Pins or unpins a file for the disk cache. Returns `false` when no such file
    /// exists; directories cannot be pinned.
    pub async fn set_pinned(&self, id: ItemId, pinned: bool) -> Result<bool, Error> {
        let updated = on!(self, pool => sqlx::query(
            "UPDATE items SET pinned = $2 WHERE id = $1 AND kind <> $3"
        )
        .bind(id.0)
        .bind(i16::from(pinned))
        .bind(ItemKind::Directory as i16)
        .execute(pool)
        .await?
        .rows_affected());
        Ok(updated == 1)
    }

    /// Files pinned to the disk cache, with their metadata blob so callers can map them
    /// to cache entries.
    pub async fn pinned_files(&self) -> Result<Vec<Item>, Error> {
        let sql =
            select_items!("WHERE pinned <> 0 AND kind <> $1 AND meta_blob IS NOT NULL ORDER BY id");
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(ItemKind::Directory as i16)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    pub async fn item_by_path(&self, path: &str) -> Result<Option<Item>, Error> {
        let sql = select_items!("WHERE path = $1");
        let row: Option<ItemRow> =
            on!(self, pool => sqlx::query_as(sql).bind(path).fetch_optional(pool).await?);
        row.map(Item::try_from).transpose()
    }

    /// Children of `parent`, ordered by name.
    pub async fn children(&self, parent: ItemId) -> Result<Vec<Item>, Error> {
        let sql = select_items!("WHERE parent_id = $1 ORDER BY name");
        let rows: Vec<ItemRow> =
            on!(self, pool => sqlx::query_as(sql).bind(parent.0).fetch_all(pool).await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// Whether `parent` has a child named `name`, compared case-insensitively with
    /// [`fold`] as Windows clients do.
    pub async fn has_child_named(&self, parent: ItemId, name: &str) -> Result<bool, Error> {
        let sql = "SELECT EXISTS (SELECT 1 FROM items WHERE parent_id = $1 AND name_folded = $2)";
        Ok(on!(self, pool => sqlx::query_scalar(sql)
            .bind(parent.0)
            .bind(fold(name))
            .fetch_one(pool)
            .await?))
    }

    /// The folded names of `parent`'s children that match one of `candidates`
    /// case-insensitively: the taken candidates, looked up through
    /// `items_parent_folded` instead of reading every sibling.
    pub async fn taken_child_names(
        &self,
        parent: ItemId,
        candidates: &[String],
    ) -> Result<Vec<String>, Error> {
        use std::fmt::Write as _;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let folded: Vec<String> = candidates.iter().map(|c| fold(c)).collect();
        let mut sql =
            "SELECT i.name FROM items i WHERE i.parent_id = $1 AND i.name_folded IN (".to_owned();
        for n in 0..folded.len() {
            if n > 0 {
                sql.push_str(", ");
            }
            let _ = write!(sql, "${}", n + 2);
        }
        sql.push(')');
        let rows: Vec<String> = on!(self, pool => {
            let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(parent.0);
            for candidate in &folded {
                query = query.bind(candidate);
            }
            query.fetch_all(pool).await?
        });
        Ok(rows)
    }

    /// Files (not directories) with ids in `start..end`, ordered by id.
    pub async fn files_in_id_range(
        &self,
        start: ItemId,
        end: Option<ItemId>,
    ) -> Result<Vec<Item>, Error> {
        let sql =
            select_items!("WHERE id >= $1 AND ($2 IS NULL OR id < $2) AND kind <> $3 ORDER BY id");
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(start.0)
            .bind(end.map(|e| e.0))
            .bind(ItemKind::Directory as i16)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// Up to `limit` files with stored metadata whose id sorts after `start`, by id —
    /// the paging of a library-wide availability scan.
    pub async fn scannable_files(&self, start: ItemId, limit: i64) -> Result<Vec<Item>, Error> {
        let sql = select_items!(
            "WHERE id > $1 AND kind <> $2 AND meta_blob IS NOT NULL ORDER BY id LIMIT $3"
        );
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(start.0)
            .bind(ItemKind::Directory as i16)
            .bind(limit)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// How many files with stored metadata the library has, as a scan's progress total.
    pub async fn scannable_count(&self) -> Result<u64, Error> {
        let count: i64 = on!(self, pool => sqlx::query_scalar(
            "SELECT COUNT(*) FROM items WHERE kind <> $1 AND meta_blob IS NOT NULL"
        )
        .bind(ItemKind::Directory as i16)
        .fetch_one(pool)
        .await?);
        Ok(count.cast_unsigned())
    }

    /// Children of `parent` that are the directory of a completed download, by name.
    pub async fn completed_dirs(&self, parent: ItemId) -> Result<Vec<Item>, Error> {
        let sql = select_items!(
            "WHERE parent_id = $1 AND id IN (SELECT download_dir FROM history WHERE status = $2) ORDER BY name"
        );
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(parent.0)
            .bind(JobStatus::Completed as i16)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// Whether `id` is the directory of a completed download.
    pub async fn is_completed_dir(&self, id: ItemId) -> Result<bool, Error> {
        let found: Option<i32> = on!(self, pool => sqlx::query_scalar(
            "SELECT 1 FROM history WHERE download_dir = $1 AND status = $2 LIMIT 1",
        )
        .bind(id.0)
        .bind(JobStatus::Completed as i16)
        .fetch_optional(pool)
        .await?);
        Ok(found.is_some())
    }

    /// Inserts `blobs` then `items` (parents before children) in one transaction.
    pub async fn insert(&self, items: &[Item], blobs: &[(BlobId, &[u8])]) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            insert_rows!(tx, items, blobs);
            tx.commit().await?;
        });
        self.items_changed(items);
        Ok(())
    }

    pub async fn item_ids(&self) -> Result<Vec<ItemId>, Error> {
        let ids: Vec<Uuid> =
            on!(self, pool => sqlx::query_scalar("SELECT id FROM items").fetch_all(pool).await?);
        Ok(ids.into_iter().map(ItemId).collect())
    }

    pub async fn blob_ids(&self) -> Result<Vec<BlobId>, Error> {
        let ids: Vec<Uuid> =
            on!(self, pool => sqlx::query_scalar("SELECT id FROM blobs").fetch_all(pool).await?);
        Ok(ids.into_iter().map(BlobId).collect())
    }

    /// Writes `blobs`, then items carried over from another install with their health
    /// bookkeeping (parents before children), in one transaction.
    pub async fn import_items(
        &self,
        items: &[(Item, HealthStatus)],
        blobs: &[(BlobId, &[u8])],
    ) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            insert_rows!(tx, &[] as &[Item], blobs);
            for (item, h) in items {
                sqlx::query(
                    "INSERT INTO items (id, parent_id, name, path, kind, size, meta_blob, \
                     nzb_blob, created_at, release_date, health_state, last_health_check, \
                     next_health_check, encrypted, pinned, name_folded, path_folded) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, \
                     $16, $17)",
                )
                .bind(item.id.0)
                .bind(item.parent.map(|p| p.0))
                .bind(&item.name)
                .bind(&item.path)
                .bind(item.kind as i16)
                .bind(item.size.map(u64::cast_signed))
                .bind(item.meta_blob.map(|b| b.0))
                .bind(item.nzb_blob.map(|b| b.0))
                .bind(item.created_at)
                .bind(item.release_date)
                .bind(h.state as i16)
                .bind(h.last_check)
                .bind(h.next_check)
                .bind(i16::from(item.encrypted))
                .bind(i16::from(item.pinned))
                .bind(fold(&item.name))
                .bind(fold(&item.path))
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        });
        self.items_changed(items.iter().map(|(item, _)| item));
        Ok(())
    }

    /// Deletes `id`, its subtree, the job folders this leaves empty, and the blobs nothing
    /// references anymore.
    pub async fn delete_item(&self, id: ItemId) -> Result<(), Error> {
        let removed = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let removed = delete_subtree!(self, tx, id.0);
            tx.commit().await?;
            removed
        });
        if removed > 0 {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
        }
        // A job whose download directory is gone reports as failed.
        self.notify(Change::History);
        Ok(())
    }

    /// Deletes file `id` like [`Db::delete_item`] while it is in health state `state`,
    /// checked in the same transaction, so a file that left the state stays. A folder is
    /// never deleted here: it reads as [`Guarded::NotFound`].
    pub async fn delete_item_in_state(
        &self,
        id: ItemId,
        state: HealthState,
    ) -> Result<Guarded, Error> {
        self.delete_in_state(id, state, None, || None).await
    }

    /// Automatic deletion after an unowned verdict. A new repair request, a patch reset
    /// or a reader that arrives during the owner lookup keeps the file; the check row
    /// is written in the same transaction as the delete.
    pub async fn delete_after_check(
        &self,
        check: &HealthCheck,
        request: i64,
        defer: impl Fn() -> Option<i64>,
    ) -> Result<bool, Error> {
        Ok(self
            .delete_in_state(
                check.item_id,
                HealthState::Repairing,
                Some((request, check)),
                defer,
            )
            .await?
            == Guarded::Applied)
    }

    async fn delete_in_state(
        &self,
        id: ItemId,
        state: HealthState,
        request: Option<(i64, &HealthCheck)>,
        defer: impl Fn() -> Option<i64>,
    ) -> Result<Guarded, Error> {
        // The files `files_in_state!` lists; a folder has no metadata blob.
        const LOCK: &str = "SELECT health_state, repair_request FROM items \
                            WHERE id = $1 AND kind <> $2 AND meta_blob IS NOT NULL FOR UPDATE";
        const STATE: &str = "SELECT health_state, repair_request FROM items \
                             WHERE id = $1 AND kind <> $2 AND meta_blob IS NOT NULL";
        let read = if matches!(self.pool, Pool::Postgres(_)) {
            LOCK
        } else {
            STATE
        };
        let done = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let stored: Option<(i16, i64)> = sqlx::query_as(read)
                .bind(id.0)
                .bind(ItemKind::Directory as i16)
                .fetch_optional(&mut *tx)
                .await?;
            match stored {
                None => {
                    tx.rollback().await?;
                    Guarded::NotFound
                }
                Some((stored, revision))
                    if stored != state as i16 || request.is_some_and(|(r, _)| r != revision) =>
                {
                    tx.rollback().await?;
                    Guarded::LeftState
                }
                Some((_, revision)) => {
                    let mut hold = defer();
                    if hold.is_none() {
                        if let Some((_, check)) = request {
                            bind_health_check!(sqlx::query(INSERT_HEALTH_CHECK), check)
                                .execute(&mut *tx)
                                .await?;
                        }
                        delete_subtree!(self, tx, id.0);
                        hold = defer();
                    }
                    if let Some(until) = hold {
                        tx.rollback().await?;
                        self.postpone_health(id, until, revision).await?;
                        return Ok(Guarded::LeftState);
                    }
                    tx.commit().await?;
                    Guarded::Applied
                }
            }
        });
        if done == Guarded::Applied {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            // A job whose download directory is gone reports as failed, and the file left
            // the list of its health state.
            self.notify(Change::History);
            self.notify(Change::Health);
        }
        Ok(done)
    }

    pub async fn blob(&self, id: BlobId) -> Result<Option<Vec<u8>>, Error> {
        Ok(
            on!(self, pool => sqlx::query_scalar("SELECT data FROM blobs WHERE id = $1")
            .bind(id.0)
            .fetch_optional(pool)
            .await?),
        )
    }

    /// A blob's bytes with the generation every write of them advances.
    pub async fn blob_with_generation(&self, id: BlobId) -> Result<Option<(i64, Vec<u8>)>, Error> {
        Ok(
            on!(self, pool => sqlx::query_as("SELECT generation, data FROM blobs WHERE id = $1")
            .bind(id.0)
            .fetch_optional(pool)
            .await?),
        )
    }

    /// The metadata blob `item` links to now, with its generation.
    pub async fn item_meta_generation(&self, item: ItemId) -> Result<Option<(BlobId, i64)>, Error> {
        let row: Option<(Uuid, i64)> = on!(self, pool => sqlx::query_as(
            "SELECT b.id, b.generation FROM items i JOIN blobs b ON b.id = i.meta_blob WHERE i.id = $1")
            .bind(item.0)
            .fetch_optional(pool)
            .await?);
        Ok(row.map(|(id, generation)| (BlobId(id), generation)))
    }

    /// Replaces a blob's bytes, e.g. after health checks record missing segments.
    pub async fn update_blob(&self, id: BlobId, data: &[u8]) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("UPDATE blobs SET data = $2, generation = generation + 1 WHERE id = $1")
                .bind(id.0)
                .bind(data)
                .execute(pool)
                .await?;
        });
        self.blob_epoch.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Replaces a blob's bytes only while it is still at `generation`, so a write
    /// computed from older bytes never replaces a newer one. `false` when it changed.
    pub async fn update_blob_if(
        &self,
        id: BlobId,
        generation: i64,
        data: &[u8],
    ) -> Result<bool, Error> {
        let updated = on!(self, pool => sqlx::query(
            "UPDATE blobs SET data = $2, generation = generation + 1 WHERE id = $1 AND generation = $3")
            .bind(id.0)
            .bind(data)
            .bind(generation)
            .execute(pool)
            .await?
            .rows_affected());
        if updated == 0 {
            return Ok(false);
        }
        self.blob_epoch.fetch_add(1, Ordering::Release);
        Ok(true)
    }

    /// Deletes folder `id` like [`Db::delete_item`] if no file is below it, checked in the
    /// same transaction. Returns whether it went.
    pub async fn delete_without_files(&self, id: ItemId) -> Result<bool, Error> {
        let deleted = on!(self, pool => {
            let holds: Option<i32> = sqlx::query_scalar(HOLDS_FILES)
                .bind(id.0)
                .fetch_optional(pool)
                .await?;
            if holds.is_some() {
                return Ok(false);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let holds: Option<i32> = sqlx::query_scalar(HOLDS_FILES)
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
            let removed = if holds.is_none() {
                let removed = delete_subtree!(self, tx, id.0);
                tx.commit().await?;
                removed
            } else {
                0
            };
            if removed > 0 {
                self.legacy_paths_changed();
                self.listing_changed(|| ListingChange::Tree);
            }
            holds.is_none()
        });
        if deleted {
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    /// Deletes `id` like [`Db::delete_item`] if its subtree still holds exactly `files`
    /// files, checked in the same transaction. Returns whether it went.
    pub async fn delete_item_holding(&self, id: ItemId, files: u64) -> Result<bool, Error> {
        // A child insert's foreign-key check share-locks its parent row, so locking every
        // folder in the subtree holds new files out; SQLite has one writer. READ COMMITTED
        // lets the count below see files committed while the lock waited.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const COUNT: &str = "WITH RECURSIVE sub (id) AS ( \
                SELECT id FROM items WHERE id = $1 \
                UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
            SELECT CAST(COUNT(*) AS BIGINT) FROM items \
            WHERE id IN (SELECT id FROM sub) AND kind <> $2";
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                sqlx::query(LOCK_SUBTREE).bind(id.0).execute(&mut *tx).await?;
            }
            let held: i64 = sqlx::query_scalar(COUNT)
                .bind(id.0)
                .bind(ItemKind::Directory as i16)
                .fetch_one(&mut *tx)
                .await?;
            let matches = held.cast_unsigned() == files;
            if matches {
                delete_subtree!(self, tx, id.0);
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            matches
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(deleted)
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

    /// The path of the download directory job `job` created, while it exists.
    pub async fn job_dir(&self, job: JobId) -> Result<Option<String>, Error> {
        let sql = "SELECT path FROM items WHERE job_id = $1";
        Ok(on!(self, pool => sqlx::query_scalar(sql).bind(job.0).fetch_optional(pool).await?))
    }
}
