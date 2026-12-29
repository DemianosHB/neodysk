//! Read-ahead progress handed between consecutive HTTP ranges of one file and client.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use infinidysk_core::{BlobId, FileMeta, ItemId};
use infinidysk_db::Item;
use infinidysk_stream::Pace;
use sha2::{Digest as _, Sha256};

use crate::{Delivery, Origin};

/// A pace stops being useful shortly after its reader closes. The cap bounds idle clients.
const TTL: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 1024;

/// The shared registry and the identity of one player's opens.
#[derive(Clone)]
pub(crate) struct PaceOptions {
    paces: Paces,
    client: String,
}

impl PaceOptions {
    pub(crate) fn for_delivery(paces: &Paces, origin: &Origin) -> Option<Self> {
        matches!(origin.delivery, Delivery::WebDav | Delivery::Play).then(|| Self {
            paces: paces.clone(),
            client: origin.client.clone(),
        })
    }

    #[cfg(test)]
    fn new(paces: Paces, client: String) -> Self {
        Self { paces, client }
    }

    /// Resolves the pace for the item and metadata this build serves. Failover changes the
    /// item or content key, so a rebuilt reader never inherits another release's progress.
    pub(crate) fn for_file(
        &self,
        item: &Item,
        meta: &FileMeta,
        source: Option<(BlobId, i64)>,
        geometry_key: Option<&str>,
    ) -> Pace {
        self.paces
            .get(self.file_key(item, meta, source, geometry_key))
    }

    fn file_key(
        &self,
        item: &Item,
        meta: &FileMeta,
        source: Option<(BlobId, i64)>,
        geometry_key: Option<&str>,
    ) -> Key {
        let item_key = || {
            FileKey::Item(
                item.id,
                item.meta_blob,
                item.nzb_blob,
                source.map(|source| source.1),
            )
        };
        let file = match geometry_key {
            Some(content) => {
                // An adhoc open gets a fresh item ID on every request. Its content key is
                // stable, but can cover several archive members, so include their canonical
                // metadata too. If that encoding fails, the fresh item ID still gives this
                // request an isolated pace at the floor rather than disabling the ramp.
                infinidysk_core::blob::encode_meta(meta).map_or_else(
                    |_| item_key(),
                    |encoded| {
                        let mut hash = Sha256::new();
                        hash.update(content.as_bytes());
                        hash.update([0]);
                        hash.update(encoded);
                        FileKey::Adhoc(hash.finalize().into())
                    },
                )
            }
            None => item_key(),
        };
        Key {
            file,
            client: self.client.clone(),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Paces(Arc<Mutex<HashMap<Key, Entry>>>);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    file: FileKey,
    client: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FileKey {
    Item(ItemId, Option<BlobId>, Option<BlobId>, Option<i64>),
    Adhoc([u8; 32]),
}

struct Entry {
    pace: Pace,
    touched: Instant,
}

impl Entry {
    /// The later of the last open and the last byte any reader of this pace took.
    fn last_used(&self) -> Instant {
        self.pace
            .last_active()
            .map_or(self.touched, |active| active.max(self.touched))
    }
}

impl Paces {
    fn get(&self, key: Key) -> Pace {
        self.get_at(key, Instant::now())
    }

    fn get_at(&self, key: Key, now: Instant) -> Pace {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, entry| now.saturating_duration_since(entry.last_used()) < TTL);
        while entries.len() >= MAX_ENTRIES && !entries.contains_key(&key) {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used())
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
        let entry = entries.entry(key).or_insert_with(|| Entry {
            pace: Pace::default(),
            touched: now,
        });
        entry.touched = now;
        let pace = entry.pace.clone();
        drop(entries);
        pace
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinidysk_core::{ByteRange, FilePart, MultipartFile, NzbFile, Segment, Segments};
    use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_stream::{Layout, Segment as Posted, SegmentReader};
    use infinidysk_testkit::{Corpus, LoopbackServer};
    use tokio::io::AsyncReadExt as _;

    fn meta(id: &str, start: u64) -> FileMeta {
        FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: vec![FilePart {
                segments: Segments {
                    items: vec![Segment {
                        id: id.to_owned(),
                        size: 100,
                        fallbacks: Vec::new(),
                    }],
                    ..Segments::default()
                },
                offset: 0,
                data: ByteRange {
                    start,
                    end: start + 50,
                },
                split_after: false,
                proof: None,
            }],
            crypt: None,
        })
    }

    fn item(id: u128) -> Item {
        Item {
            id: ItemId(uuid::Uuid::from_u128(id)),
            parent: None,
            name: String::new(),
            path: String::new(),
            kind: infinidysk_core::ItemKind::NzbFile,
            size: Some(0),
            meta_blob: Some(BlobId(uuid::Uuid::from_u128(id + 1_000_000))),
            nzb_blob: None,
            created_at: 0,
            release_date: None,
            health_state: infinidysk_db::HealthState::Unchecked,
            encrypted: false,
            pinned: false,
        }
    }

    fn origin(delivery: Delivery) -> Origin {
        Origin {
            delivery,
            client: "player".into(),
            player: None,
        }
    }

    #[test]
    fn only_player_deliveries_opt_in() {
        let paces = Paces::default();
        for delivery in Delivery::ALL {
            let enabled = PaceOptions::for_delivery(&paces, &origin(delivery)).is_some();
            assert_eq!(
                enabled,
                matches!(delivery, Delivery::WebDav | Delivery::Play)
            );
        }
    }

    #[test]
    fn adhoc_identity_is_stable_per_file_and_distinguishes_members_and_clients() {
        let options = PaceOptions::new(Paces::default(), "one".into());
        let file = item(1);
        let member = meta("a@test", 0);
        let key = options.file_key(&file, &member, None, Some("content"));
        assert_eq!(
            options.file_key(&item(2), &member, None, Some("content")),
            key,
            "a fresh adhoc item ID must not change the file identity"
        );
        assert_ne!(
            options.file_key(&file, &meta("a@test", 50), None, Some("content")),
            key,
            "members sharing archive segments need separate progress"
        );
        assert_ne!(options.file_key(&file, &member, None, Some("other")), key);
        let other = PaceOptions::new(Paces::default(), "two".into());
        assert_ne!(other.file_key(&file, &member, None, Some("content")), key);

        let plain = FileMeta::Nzb(NzbFile {
            segments: Segments::default(),
            proof: None,
        });
        assert_ne!(options.file_key(&file, &plain, None, Some("content")), key);
    }

    #[test]
    fn library_keys_are_isolated_by_file_client_and_revision() {
        let options = PaceOptions::new(Paces::default(), "one".into());
        let file = item(1);
        let file_meta = meta("a@test", 0);
        let key = options.file_key(&file, &file_meta, None, None);
        assert_eq!(options.file_key(&file, &file_meta, None, None), key);
        assert_ne!(options.file_key(&item(2), &file_meta, None, None), key);

        let other = PaceOptions::new(Paces::default(), "two".into());
        assert_ne!(other.file_key(&file, &file_meta, None, None), key);

        let mut revised = file.clone();
        revised.meta_blob = Some(BlobId(uuid::Uuid::from_u128(3)));
        assert_ne!(options.file_key(&revised, &file_meta, None, None), key);
        assert_ne!(
            options.file_key(
                &file,
                &file_meta,
                Some((revised.meta_blob.unwrap(), 4)),
                None,
            ),
            key
        );
    }

    /// A slow or paused range can outlive the TTL: the expiry follows its progress, not
    /// the time its reader was built, so the next consecutive range still finds its pace.
    #[tokio::test]
    async fn a_pace_expires_after_its_last_progress_not_after_its_open() {
        let corpus = Corpus::generate(1025, 4, 1024);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 2,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(2),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let layout = Layout::new(
            corpus
                .articles
                .iter()
                .map(|article| Posted {
                    message_id: article.message_id.clone(),
                    size: 1024,
                    expect: None,
                    trusted: true,
                })
                .collect(),
        );

        let paces = Paces::default();
        let options = PaceOptions::new(paces.clone(), "one".into());
        let file_meta = meta("a@test", 0);
        let key = options.file_key(&item(1), &file_meta, None, None);
        let opened = Instant::now();
        let pace = paces.get_at(key.clone(), opened);
        let mut reader = SegmentReader::new(client, Arc::new(layout), 2)
            .with_paced_read_ahead(true)
            .with_pace(&pace);
        reader.set_end(2048);
        reader.read_exact(&mut [0; 1]).await.unwrap();

        // Another open, one TTL after this range was opened but not after its last byte.
        let other = options.file_key(&item(2), &file_meta, None, None);
        paces.get_at(other, opened + TTL);
        assert!(paces.0.lock().unwrap().contains_key(&key));
    }

    #[test]
    fn pace_entries_expire_and_the_map_stays_bounded() {
        let paces = Paces::default();
        let options = PaceOptions::new(paces.clone(), "one".into());
        let file = item(1);
        let file_meta = meta("a@test", 0);
        let key = options.file_key(&file, &file_meta, None, None);
        let now = Instant::now();
        paces.get_at(key.clone(), now);
        assert_eq!(
            paces.0.lock().unwrap().get(&key).map(|entry| entry.touched),
            Some(now)
        );
        let later = now + TTL;
        paces.get_at(key.clone(), later);
        {
            let entries = paces.0.lock().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries.get(&key).map(|entry| entry.touched), Some(later));
        }

        let paces = Paces::default();
        let options = PaceOptions::new(paces.clone(), "one".into());
        for id in 0..=MAX_ENTRIES {
            let key = options.file_key(&item(id as u128 + 10), &file_meta, None, None);
            paces.get_at(key, now + Duration::from_millis(id as u64));
        }
        assert_eq!(paces.0.lock().unwrap().len(), MAX_ENTRIES);
    }
}
