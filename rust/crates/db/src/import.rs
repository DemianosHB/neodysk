//! Writes of the one-time importers: items with the source install's paths, finished
//! jobs, and external job ids carried over from another install.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use infinidysk_core::{BlobId, ItemId, JobId, name::fold};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::{Db, Error, HealthStatus, Item, Pool, on};

fn sha256_hex(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// One row from `legacy_paths` joined with its target item's destination path and NZB blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyPathItem {
    pub virtual_path: String,
    pub item_id: ItemId,
    pub item_path: String,
    pub nzb_blob: Option<BlobId>,
}

impl Db {
    /// Writes `blobs`, items carried over from another install, and their `legacy_paths`
    /// rows (keeping existing paths on conflict) in one transaction.
    pub async fn import_items_with_legacy_paths(
        &self,
        items: &[(Item, HealthStatus)],
        blobs: &[(BlobId, &[u8])],
        legacy_paths: &[(String, ItemId)],
    ) -> Result<(), Error> {
        let legacy_sql = "INSERT INTO legacy_paths (path_hash, virtual_path, item_id) \
                          VALUES ($1, $2, $3) ON CONFLICT (path_hash) DO NOTHING";
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for (id, data) in blobs {
                sqlx::query("INSERT INTO blobs (id, data) VALUES ($1, $2)")
                    .bind(id.0)
                    .bind(*data)
                    .execute(&mut *tx)
                    .await?;
            }
            for (item, h) in items {
                sqlx::query("INSERT INTO items (id, parent_id, name, path, kind, size, meta_blob, \
         nzb_blob, created_at, release_date, health_state, last_health_check, \
         next_health_check, encrypted, pinned, name_folded, path_folded) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, \
         $16, $17)")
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
            for (path, item) in legacy_paths {
                let hash = sha256_hex(path);
                sqlx::query(legacy_sql)
                    .bind(&hash)
                    .bind(path)
                    .bind(item.0)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
        if !legacy_paths.is_empty() {
            self.legacy_paths_changed();
        }
        self.items_changed(items.iter().map(|(item, _)| item));
        Ok(())
    }

    /// Records `(virtual_path, item_id)` rows carried over from an imported app, in one
    /// transaction. Existing paths are kept so a resumed import is idempotent.
    pub async fn import_legacy_paths(&self, paths: &[(String, ItemId)]) -> Result<(), Error> {
        if paths.is_empty() {
            return Ok(());
        }
        let sql = "INSERT INTO legacy_paths (path_hash, virtual_path, item_id) \
                   VALUES ($1, $2, $3) ON CONFLICT (path_hash) DO NOTHING";
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for (path, item) in paths {
                let hash = sha256_hex(path);
                sqlx::query(sql)
                    .bind(&hash)
                    .bind(path)
                    .bind(item.0)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
        self.legacy_paths_changed();
        Ok(())
    }

    /// The item mapped to an imported app's `virtual_path` (no leading slash), if any.
    pub async fn legacy_path(&self, virtual_path: &str) -> Result<Option<ItemId>, Error> {
        let sql = "SELECT item_id FROM legacy_paths WHERE path_hash = $1 AND virtual_path = $2";
        let hash = sha256_hex(virtual_path);
        let id: Option<Uuid> = on!(self, pool => {
            sqlx::query_scalar(sql)
                .bind(&hash)
                .bind(virtual_path)
                .fetch_optional(pool)
                .await?
        });
        Ok(id.map(ItemId))
    }

    /// All recorded `(virtual_path, item_id)` rows, for the library sweep, Arr adoption,
    /// maintenance protection and rollback of swept pointers.
    // ponytail: (#353) every row is read into memory, one `String` per imported file, on each
    // sweep and maintenance pass; a library of hundreds of thousands of files costs tens of MB
    // for as long as a pass runs. Upgrade: look the paths of one walked directory up in
    // batches.
    pub async fn legacy_path_entries(&self) -> Result<Vec<(String, ItemId)>, Error> {
        let sql = "SELECT virtual_path, item_id FROM legacy_paths";
        let rows: Vec<(String, Uuid)> = on!(self, pool => {
            sqlx::query_as(sql).fetch_all(pool).await?
        });
        Ok(rows.into_iter().map(|(p, id)| (p, ItemId(id))).collect())
    }

    /// Attach signed stream identities only to committed files. Repeating this
    /// step on resume also covers batches committed before an interruption.
    pub async fn import_decypharr_streams(
        &self,
        rows: &[(String, String, String)],
    ) -> Result<u64, Error> {
        let sql = "UPDATE legacy_paths SET strm_identity = $1, strm_verifier = $2 WHERE path_hash = $3 AND virtual_path = $4";
        let mut count = 0;
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for (path, identity, verifier) in rows {
                count += sqlx::query(sql).bind(identity).bind(verifier).bind(sha256_hex(path)).bind(path)
                    .execute(&mut *tx).await?.rows_affected();
            }
            tx.commit().await?;
        });
        Ok(count)
    }

    /// (job/file identity, verifier, destination). Never store a replayable signature.
    pub async fn decypharr_streams(&self) -> Result<Vec<(String, String, ItemId)>, Error> {
        let sql = "SELECT strm_identity, strm_verifier, item_id FROM legacy_paths WHERE strm_identity IS NOT NULL AND strm_verifier IS NOT NULL";
        let rows: Vec<(String, String, Uuid)> = on!(self, pool => {
            sqlx::query_as(sql).fetch_all(pool).await?
        });
        Ok(rows
            .into_iter()
            .map(|(id, verifier, item)| (id, verifier, ItemId(item)))
            .collect())
    }

    /// Removes every `legacy_paths` row, once both altmount compatibility flags have
    /// retired. Returns how many rows were deleted; the epoch moves only when there were any.
    pub async fn clear_legacy_paths(&self) -> Result<u64, Error> {
        let sql = "DELETE FROM legacy_paths";
        let deleted = on!(self, pool => sqlx::query(sql).execute(pool).await?.rows_affected());
        if deleted > 0 {
            self.legacy_paths_changed();
        }
        Ok(deleted)
    }

    /// All recorded `virtual_path` values, for resuming an interrupted import and for
    /// building the synthetic folders of the lookup-only fallback.
    pub async fn legacy_paths(&self) -> Result<Vec<String>, Error> {
        let sql = "SELECT virtual_path FROM legacy_paths";
        on!(self, pool => {
            Ok(sqlx::query_scalar(sql).fetch_all(pool).await?)
        })
    }

    /// Whether any `legacy_paths` row is persisted.
    pub async fn has_legacy_paths(&self) -> Result<bool, Error> {
        let sql = "SELECT EXISTS (SELECT 1 FROM legacy_paths)";
        Ok(on!(self, pool => sqlx::query_scalar(sql).fetch_one(pool).await?))
    }

    /// All persisted `legacy_paths` rows joined with their target item's path and NZB blob,
    /// used on resume to detect destination collisions and recover history NZB references.
    pub async fn legacy_path_items(&self) -> Result<Vec<LegacyPathItem>, Error> {
        let sql = "SELECT l.virtual_path, i.id, i.path, i.nzb_blob \
                   FROM legacy_paths l JOIN items i ON i.id = l.item_id";
        let rows: Vec<(String, Uuid, String, Option<Uuid>)> = on!(self, pool => {
            sqlx::query_as(sql).fetch_all(pool).await?
        });
        Ok(rows
            .into_iter()
            .map(
                |(virtual_path, item_id, item_path, nzb_blob)| LegacyPathItem {
                    virtual_path,
                    item_id: ItemId(item_id),
                    item_path,
                    nzb_blob: nzb_blob.map(BlobId),
                },
            )
            .collect())
    }

    /// Records `(external_nzo_id, job_id)` rows for imported non-UUID SAB download IDs in one
    /// transaction. Existing external IDs are kept so resumed imports stay idempotent.
    pub async fn import_legacy_job_ids(&self, ids: &[(String, JobId)]) -> Result<(), Error> {
        if ids.is_empty() {
            return Ok(());
        }
        let sql = "INSERT INTO legacy_job_ids (external_id_hash, external_id, job_id) \
                   VALUES ($1, $2, $3) ON CONFLICT (external_id_hash) DO NOTHING";
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            for (external_id, job_id) in ids {
                let hash = sha256_hex(external_id);
                sqlx::query(sql)
                    .bind(&hash)
                    .bind(external_id)
                    .bind(job_id.0)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
        Ok(())
    }

    /// Resolves an imported non-UUID SAB `nzo_id` to its internal [`JobId`].
    pub async fn legacy_job_id_by_external(
        &self,
        external_id: &str,
    ) -> Result<Option<JobId>, Error> {
        let sql = "SELECT job_id FROM legacy_job_ids \
                   WHERE external_id_hash = $1 AND external_id = $2";
        let hash = sha256_hex(external_id);
        let id: Option<Uuid> = on!(self, pool => {
            sqlx::query_scalar(sql)
                .bind(&hash)
                .bind(external_id)
                .fetch_optional(pool)
                .await?
        });
        Ok(id.map(JobId))
    }

    /// Maps internal [`JobId`]s back to their imported external SAB `nzo_id`s, when present.
    pub async fn legacy_external_ids(
        &self,
        job_ids: &[JobId],
    ) -> Result<HashMap<JobId, String>, Error> {
        const BATCH: usize = 500;
        if job_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut out = HashMap::new();
        for chunk in job_ids.chunks(BATCH) {
            let mut sql = String::from(
                "SELECT job_id, MIN(external_id) FROM legacy_job_ids WHERE job_id IN (",
            );
            for i in 1..=chunk.len() {
                if i > 1 {
                    sql.push_str(", ");
                }
                let _ = write!(sql, "${i}");
            }
            sql.push_str(") GROUP BY job_id");
            let rows: Vec<(Uuid, String)> = on!(self, pool => {
                let mut query = sqlx::query_as(sqlx::AssertSqlSafe(sql)).persistent(false);
                for id in chunk {
                    query = query.bind(id.0);
                }
                query.fetch_all(pool).await?
            });
            out.extend(rows.into_iter().map(|(id, ext)| (JobId(id), ext)));
        }
        Ok(out)
    }

    /// Directories already claimed as `download_dir` by persisted history rows.
    pub async fn claimed_history_dirs(&self) -> Result<HashSet<ItemId>, Error> {
        let sql = "SELECT DISTINCT download_dir FROM history WHERE download_dir IS NOT NULL";
        let rows: Vec<Uuid> = on!(self, pool => sqlx::query_scalar(sql).fetch_all(pool).await?);
        Ok(rows.into_iter().map(ItemId).collect())
    }
}

#[cfg(test)]
mod tests {
    use infinidysk_core::{BlobId, ItemId, ItemKind, JobId};

    use crate::{Db, HealthStatus, Item, LegacyPathItem};

    #[tokio::test]
    async fn legacy_paths_record_resume_and_cascade_on_item_delete() {
        let db = Db::connect("sqlite::memory:").await.unwrap();
        assert!(!db.has_legacy_paths().await.unwrap());
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let nzb_id = BlobId::new();
        let mut file = Item::child(&content, "1.mkv", ItemKind::NzbFile).unwrap();
        file.nzb_blob = Some(nzb_id);
        let long_path = format!("{}/1.mkv", "a/".repeat(2048));

        let initial_epoch = db.legacy_epoch();
        db.import_items_with_legacy_paths(
            &[(file.clone(), HealthStatus::default())],
            &[(nzb_id, b"nzb")],
            &[
                ("tv/1/1.mkv".to_owned(), file.id),
                (long_path.clone(), file.id),
            ],
        )
        .await
        .unwrap();
        let after_import = db.legacy_epoch();
        assert!(after_import > initial_epoch);
        assert!(db.has_legacy_paths().await.unwrap());
        db.import_legacy_paths(&[("tv/1/1.mkv".to_owned(), ItemId::new())])
            .await
            .unwrap();
        assert!(db.legacy_epoch() > after_import);
        assert_eq!(db.legacy_path("tv/1/1.mkv").await.unwrap(), Some(file.id));
        assert_eq!(db.legacy_path(&long_path).await.unwrap(), Some(file.id));
        let entries = db.legacy_path_entries().await.unwrap();
        assert!(entries.contains(&("tv/1/1.mkv".to_owned(), file.id)));
        assert!(entries.contains(&(long_path.clone(), file.id)));
        let items = db.legacy_path_items().await.unwrap();
        assert!(items.contains(&LegacyPathItem {
            virtual_path: "tv/1/1.mkv".to_owned(),
            item_id: file.id,
            item_path: "/content/1.mkv".to_owned(),
            nzb_blob: Some(nzb_id),
        }));

        // A health change announces a listing change but leaves `legacy_paths` alone, so it
        // must not move the epoch: a busy install would otherwise rebuild the folder cache
        // all the time.
        let before_hide = db.legacy_epoch();
        db.set_health(
            file.id,
            &HealthStatus {
                state: crate::HealthState::Hidden,
                last_check: Some(1),
                ..HealthStatus::default()
            },
            crate::Recheck::None,
        )
        .await
        .unwrap();
        assert_eq!(db.legacy_epoch(), before_hide);

        let job = JobId::new();
        db.import_legacy_job_ids(&[("SABnzbd_nzo_custom-42".to_owned(), job)])
            .await
            .unwrap();
        assert_eq!(
            db.legacy_job_id_by_external("SABnzbd_nzo_custom-42")
                .await
                .unwrap(),
            Some(job)
        );
        assert_eq!(
            db.legacy_external_ids(&[job])
                .await
                .unwrap()
                .get(&job)
                .map(String::as_str),
            Some("SABnzbd_nzo_custom-42")
        );

        let before_delete = db.legacy_epoch();
        db.delete_item(file.id).await.unwrap();
        assert!(db.legacy_epoch() > before_delete);
        assert_eq!(db.legacy_path("tv/1/1.mkv").await.unwrap(), None);
        assert!(!db.has_legacy_paths().await.unwrap());

        // Clearing deletes the rows and moves the epoch only when there were any.
        let mut second = Item::child(&content, "2.mkv", ItemKind::NzbFile).unwrap();
        second.nzb_blob = Some(nzb_id);
        db.import_items_with_legacy_paths(
            &[(second.clone(), HealthStatus::default())],
            &[],
            &[("tv/2/2.mkv".to_owned(), second.id)],
        )
        .await
        .unwrap();
        let before_clear = db.legacy_epoch();
        assert_eq!(db.clear_legacy_paths().await.unwrap(), 1);
        assert!(db.legacy_epoch() > before_clear);
        assert!(!db.has_legacy_paths().await.unwrap());
        let after_clear = db.legacy_epoch();
        assert_eq!(db.clear_legacy_paths().await.unwrap(), 0);
        assert_eq!(db.legacy_epoch(), after_clear);
    }

    #[tokio::test]
    async fn update_config_entry_changes_only_an_existing_row_it_accepts() {
        // A file, not `:memory:`: the concurrent writers below need separate connections.
        let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        // An absent key is not inserted, and the closure is not asked.
        assert!(
            !db.update_config_entry("k", |_| panic!("asked about an absent key"))
                .await
                .unwrap()
        );
        assert!(db.config().await.unwrap().iter().all(|(key, _)| key != "k"));

        db.write_config(&[("k", "1")], &[]).await.unwrap();
        // Declining leaves the value alone.
        assert!(!db.update_config_entry("k", |_| None).await.unwrap());
        assert!(
            db.update_config_entry("k", |old| Some(format!("{old}2")))
                .await
                .unwrap()
        );
        let value = |db: &Db| {
            let db = db.clone();
            async move {
                db.config()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|(key, _)| key == "k")
                    .map(|(_, value)| value)
            }
        };
        assert_eq!(value(&db).await.as_deref(), Some("12"));

        // Concurrent updates each see the other's result: none is lost.
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let db = db.clone();
                tokio::spawn(async move {
                    db.update_config_entry("k", |old| Some(format!("{old}x")))
                        .await
                        .unwrap()
                })
            })
            .collect();
        for task in tasks {
            assert!(task.await.unwrap());
        }
        assert_eq!(value(&db).await.as_deref(), Some("12xxxxxxxx"));
        db.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
