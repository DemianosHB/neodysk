//! Pinning files to the disk cache ("keep on disk"): `items.pinned` in the db is the
//! state, the stream cache exempts the pinned files' articles from eviction, and a
//! background prefetch reads the whole file through the normal pipeline into the disk
//! tier, where playback then serves it from disk.

use std::sync::Arc;

use futures_util::StreamExt as _;
use infinidysk_core::blob;
use infinidysk_db::{Db, Item};
use infinidysk_nntp::Expect;
use infinidysk_stream::Cache;

use crate::admin::Admin;

/// How many articles a pin prefetch keeps in flight.
const PIN_CONCURRENCY: usize = 4;

/// The file's articles as (message-id, expectation) pairs, in file order, skipping the
/// empty ids of segments the NZB never listed.
async fn articles_of(db: &Db, item: &Item) -> Result<Vec<(String, Option<Expect>)>, String> {
    let meta_id = item
        .meta_blob
        .ok_or_else(|| "no metadata blob".to_owned())?;
    let bytes = db
        .blob(meta_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "metadata blob is missing".to_owned())?;
    let meta = blob::decode_meta(&bytes).map_err(|error| error.to_string())?;
    Ok(meta
        .runs()
        .iter()
        .flat_map(|run| {
            let expects = Expect::for_run(run.segments, run.offset, run.data.clone());
            run.segments
                .items
                .iter()
                .zip(expects)
                .filter(|(segment, _)| !segment.id.is_empty())
                .map(|(segment, expect)| (segment.id.clone(), expect))
                .collect::<Vec<_>>()
        })
        .collect())
}

/// Maps every pinned file's articles onto the disk cache's pinned set, which eviction
/// skips and which the cache directory persists across restarts. Call after a pin, unpin
/// or delete changed `items.pinned`, and at startup.
pub async fn apply_pinned(db: &Db, cache: &Cache) {
    let pinned = match db.pinned_files().await {
        Ok(pinned) => pinned,
        Err(error) => {
            tracing::warn!(reason = %error, "could not load the pinned files");
            return;
        }
    };
    let mut message_ids = Vec::new();
    for item in &pinned {
        match articles_of(db, item).await {
            Ok(articles) => message_ids.extend(articles.into_iter().map(|(id, _)| id)),
            Err(reason) => tracing::warn!(
                path = %item.path,
                reason,
                "pinned file's metadata is unreadable"
            ),
        }
    }
    cache.set_pinned_articles(message_ids.iter().map(String::as_str));
}

/// Prefetches the whole file into the disk cache, segment by segment through the shared
/// cache's checked path, as a background workload so the bandwidth limit throttles it
/// before active reads. Segment failures are logged; the pin keeps whatever landed.
pub fn spawn_prefetch(admin: Arc<Admin>, item: Item) {
    spawn_prefetch_all(admin, vec![item]);
}

/// Prefetches the files one after the other in one background task, so a bulk pin of a
/// whole folder never reads more than one file at a time.
pub fn spawn_prefetch_all(admin: Arc<Admin>, items: Vec<Item>) {
    tokio::spawn(async move {
        for item in items {
            if admin.cancel.is_cancelled() {
                return;
            }
            prefetch(&admin, &item).await;
        }
    });
}

async fn prefetch(admin: &Admin, item: &Item) {
    {
        let db = admin.vfs.db().clone();
        let articles = match articles_of(&db, item).await {
            Ok(articles) => articles,
            Err(reason) => {
                tracing::warn!(
                    path = %item.path,
                    reason,
                    "pin prefetch skipped: the file's metadata is unreadable"
                );
                return;
            }
        };
        let cache = Arc::clone(admin.live.cache());
        let client = Arc::clone(&admin.client);
        let cancel = admin.cancel.clone();
        let results = futures_util::stream::iter(articles)
            .map(|(id, expect)| {
                let (cache, client, cancel) =
                    (Arc::clone(&cache), Arc::clone(&client), cancel.clone());
                async move {
                    tokio::select! {
                        () = cancel.cancelled() => None,
                        res = cache.prefetch(&client, &id, expect) => Some((id, res)),
                    }
                }
            })
            .buffer_unordered(PIN_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        let mut fetched = 0_u64;
        let mut failed = 0_u64;
        for result in results {
            match result {
                Some((_, Ok(_))) => fetched += 1,
                Some((id, Err(error))) => {
                    failed += 1;
                    tracing::warn!(
                        path = %item.path,
                        article = %id,
                        reason = %error,
                        "pin prefetch of a segment failed"
                    );
                }
                None => {}
            }
        }
        if failed == 0 {
            tracing::info!(
                path = %item.path,
                segments = fetched,
                "pinned file prefetched into the disk cache"
            );
        } else {
            tracing::warn!(
                path = %item.path,
                fetched,
                failed,
                "pin prefetch finished with segment failures"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use infinidysk_core::blob;
    use infinidysk_core::{BlobId, FileMeta, ItemId, ItemKind, NzbFile, Segment, Segments};
    use infinidysk_db::{Db, Item};
    use infinidysk_stream::{Cache, CacheConfig, DiskConfig};

    use super::{apply_pinned, articles_of};

    const SEGMENT: u32 = 2_048;

    fn meta(ids: &[&str]) -> Vec<u8> {
        let segments = Segments {
            items: ids
                .iter()
                .map(|id| Segment {
                    id: (*id).to_owned(),
                    size: SEGMENT,
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: true,
            missing: Vec::new(),
            corrupt: Vec::new(),
        };
        blob::encode_meta(&FileMeta::Nzb(NzbFile {
            segments,
            proof: None,
        }))
        .expect("encoded")
    }

    /// A file under `/content` whose metadata blob is `bytes`; `None` leaves no metadata.
    async fn file(db: &Db, name: &str, bytes: Option<&[u8]>, pinned: bool) -> Item {
        let content = db
            .item_by_path("/content")
            .await
            .expect("query")
            .expect("seeded");
        let mut item = Item::child(&content, name, ItemKind::NzbFile).expect("valid");
        item.pinned = pinned;
        item.size = Some(u64::from(SEGMENT));
        let blobs = match bytes {
            Some(bytes) => {
                let meta_id = BlobId::new();
                item.meta_blob = Some(meta_id);
                vec![(meta_id, bytes)]
            }
            None => Vec::new(),
        };
        db.insert(&[item.clone()], &blobs).await.expect("insert");
        item
    }

    async fn cache() -> (Cache, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("infinidysk-pin-{}", ItemId::new()));
        std::fs::create_dir_all(&dir).expect("dir");
        let cache = Cache::new(true, 1 << 20);
        cache
            .configure(&CacheConfig {
                memory_enabled: true,
                memory_bytes: 1 << 20,
                disk: Some(DiskConfig {
                    dir: dir.clone(),
                    max_bytes: 1 << 30,
                    max_age: Duration::from_secs(3600),
                    file_mode: None,
                    edge_bytes: 0,
                }),
            })
            .await;
        (cache, dir)
    }

    #[tokio::test]
    async fn every_segment_becomes_one_article_in_file_order_without_the_empty_ids() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let bytes = meta(&["a@x", "", "c@x"]);
        let item = file(&db, "a.mkv", Some(&bytes), false).await;

        let articles = articles_of(&db, &item).await.expect("articles");
        assert_eq!(
            articles
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["a@x", "c@x"]
        );
        assert_eq!(
            articles
                .iter()
                .map(|(_, expect)| expect.expect("exact").offset)
                .collect::<Vec<_>>(),
            [0, 2 * u64::from(SEGMENT)],
            "the article the NZB never listed still shifts the offsets after it"
        );
    }

    #[tokio::test]
    async fn a_file_without_metadata_has_no_articles() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let item = file(&db, "a.mkv", None, false).await;

        assert_eq!(
            articles_of(&db, &item).await.expect_err("no metadata"),
            "no metadata blob"
        );
    }

    #[tokio::test]
    async fn a_metadata_blob_the_database_does_not_hold_is_refused() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let mut item = file(&db, "a.mkv", None, false).await;
        item.meta_blob = Some(BlobId::new());

        assert_eq!(
            articles_of(&db, &item).await.expect_err("no blob"),
            "metadata blob is missing"
        );
    }

    #[tokio::test]
    async fn a_metadata_blob_that_does_not_decode_is_refused() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let item = file(&db, "a.mkv", Some(b"not a metadata blob"), false).await;

        let reason = articles_of(&db, &item).await.expect_err("bad blob");
        assert!(reason.contains("blob"), "{reason}");
    }

    #[tokio::test]
    async fn applying_the_pinned_set_maps_every_readable_file_onto_the_disk_tier() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let (cache, dir) = cache().await;
        let first = meta(&["a@x", "b@x"]);
        file(&db, "a.mkv", Some(&first), true).await;
        file(&db, "broken.mkv", Some(b"not a metadata blob"), true).await;
        let unpinned = meta(&["c@x"]);
        file(&db, "unpinned.mkv", Some(&unpinned), false).await;

        apply_pinned(&db, &cache).await;

        assert_eq!(
            cache.stats().disk.expect("disk tier").pinned_items,
            2,
            "the readable pinned file's articles, and nothing from the broken one"
        );
        let mut persisted = 0;
        for _ in 0..100 {
            if let Ok(index) = std::fs::read_to_string(dir.join("pinned.idx")) {
                persisted = index.lines().count();
                if persisted > 0 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            persisted, 2,
            "the pinned set is persisted for the next start"
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[tokio::test]
    async fn an_empty_pinned_set_clears_the_disk_tier() {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let (cache, dir) = cache().await;
        let unpinned = meta(&["a@x"]);
        file(&db, "a.mkv", Some(&unpinned), false).await;

        apply_pinned(&db, &cache).await;

        assert_eq!(cache.stats().disk.expect("disk tier").pinned_items, 0);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
