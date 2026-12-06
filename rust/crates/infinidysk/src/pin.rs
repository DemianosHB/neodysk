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
    tokio::spawn(async move {
        let db = admin.vfs.db().clone();
        let articles = match articles_of(&db, &item).await {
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
    });
}
