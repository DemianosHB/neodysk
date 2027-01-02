//! Keeps the start and end of library files on disk (#1379): what a player, a scan or a
//! thumbnail reads first. The stream cache holds these articles in a class of its own, which
//! eviction keeps longer than other articles, within `performance.edge_cache_gb`. New
//! imports are filled here, behind playback; nothing is pinned and nothing is backfilled.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use infinidysk_core::FileMeta;
use infinidysk_core::ItemId;
use infinidysk_core::gate::BenchmarkGate;
use infinidysk_core::{blob, media};
use infinidysk_db::{Db, ListingChange};
use infinidysk_nntp::{Client, Expect};
use infinidysk_stream::Cache;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Bytes kept at each end of a file.
const EDGE: u64 = 8 * 1024 * 1024;
/// Smaller files are read whole soon enough.
const SMALLEST: u64 = 32 * 1024 * 1024;
const CONCURRENCY: usize = 2;
/// How long playback must be quiet before the fill goes on.
const QUIET: Duration = Duration::from_secs(5);
const WAIT: Duration = Duration::from_secs(1);
/// How often deleted files leave the class.
const RECONCILE_EVERY: Duration = Duration::from_secs(60);

/// The articles that cover the first and last [`EDGE`] bytes of the file's own bytes, with
/// where each is expected. Empty for anything but a large enough video or audio file, and
/// for a compressed member, whose offsets say nothing about its articles.
pub fn edge_articles(name: &str, meta: &FileMeta) -> Vec<(String, Option<Expect>)> {
    let playable = matches!(
        media::kind(name),
        Some(media::Kind::Video | media::Kind::Audio)
    );
    if !playable || matches!(meta, FileMeta::Archive(_)) {
        return Vec::new();
    }
    let runs = meta.runs();
    let size: u64 = runs.iter().map(|r| r.data.end - r.data.start).sum();
    if size < SMALLEST {
        return Vec::new();
    }
    let windows: [Range<u64>; 2] = [0..EDGE, size - EDGE..size];
    let mut out = Vec::new();
    let mut before = 0;
    for run in runs {
        let end = before + (run.data.end - run.data.start);
        // The parts of this run's volume bytes inside a window.
        let wanted: Vec<Range<u64>> = windows
            .iter()
            .filter(|w| w.start < end && w.end > before)
            .map(|w| {
                run.data.start + (w.start.max(before) - before)
                    ..run.data.start + (w.end.min(end) - before)
            })
            .collect();
        before = end;
        if wanted.is_empty() {
            continue;
        }
        let expects = Expect::for_run(run.segments, run.offset, run.data.clone());
        let mut at = run.offset;
        for (segment, expect) in run.segments.items.iter().zip(expects) {
            let next = at + u64::from(segment.size);
            if !segment.id.is_empty() && wanted.iter().any(|w| w.start < next && w.end > at) {
                out.push((segment.id.clone(), expect));
            }
            at = next;
        }
    }
    out
}

pub struct Filler {
    pub db: Db,
    pub cache: Arc<Cache>,
    pub client: Arc<Client>,
    pub gate: BenchmarkGate,
    /// Whether a stream is open, paused players included.
    pub playing: Box<dyn Fn() -> bool + Send + Sync>,
    pub cancel: CancellationToken,
}

impl Filler {
    /// Fills the imported files one after the other, and drops deleted ones from the class.
    pub async fn run(
        self,
        mut imports: mpsc::UnboundedReceiver<Vec<ItemId>>,
        mut listings: broadcast::Receiver<ListingChange>,
    ) {
        // Apart from each other: a fill may wait as long as something plays.
        let fill = async {
            while let Some(files) = imports.recv().await {
                for file in files {
                    self.fill(file).await;
                }
            }
        };
        let reconcile = async {
            let mut every = tokio::time::interval(RECONCILE_EVERY);
            // The class a restart read back may hold files deleted since.
            let mut changed = true;
            loop {
                tokio::select! {
                    change = listings.recv() => {
                        if matches!(change, Err(broadcast::error::RecvError::Closed)) {
                            return;
                        }
                        changed = true;
                    }
                    _ = every.tick() => {
                        if std::mem::take(&mut changed) {
                            // Unfinished: the next tick tries again.
                            changed = !self.reconcile().await;
                        }
                    }
                }
            }
        };
        tokio::select! {
            () = self.cancel.cancelled() => {}
            // Without listing changes there is nothing left to do; imports end with them.
            () = async { tokio::join!(fill, reconcile); } => {}
        }
    }

    /// Drops the files that no longer exist; `false` when the database could not be asked
    /// about one of them.
    pub async fn reconcile(&self) -> bool {
        let mut gone = HashSet::new();
        let mut failed = None;
        // After a restart the class is only known once the stored list is read.
        self.cache.load_edge().await;
        for owner in self.cache.edge_owners() {
            let id = ItemId(Uuid::from_u128(owner));
            match self.db.item(id).await {
                Ok(None) => {
                    gone.insert(owner);
                }
                Ok(Some(_)) => {}
                Err(error) => failed = Some(error),
            }
        }
        if !gone.is_empty() {
            self.cache.remove_edge_owners(&gone);
        }
        if let Some(error) = &failed {
            tracing::warn!(reason = %error, "the edge cache could not check for deleted files");
        }
        failed.is_none()
    }

    fn enabled(&self) -> bool {
        self.cache.stats().disk.is_some_and(|d| d.edge_limit > 0)
    }

    /// Puts the file's edges in the class and reads the ones not on disk yet.
    pub async fn fill(&self, file: ItemId) {
        if !self.enabled() {
            return;
        }
        let articles = match self.articles_of(file).await {
            Ok(articles) => articles,
            Err(reason) => {
                tracing::warn!(item = %file.0, reason, "the edge cache skipped a file");
                return;
            }
        };
        // Read back first, so the stored list cannot restore what this replaces.
        self.cache.load_edge().await;
        // Also for none: a replaced file leaves the class with what it had.
        self.cache
            .add_edge(file.0.as_u128(), articles.iter().map(|(id, _)| id.as_str()));
        futures_util::stream::iter(articles)
            .for_each_concurrent(CONCURRENCY, |(id, expect)| async move {
                // Turned off while waiting: the queued reads are dropped.
                if !self.wait_for_quiet().await || !self.enabled() {
                    return;
                }
                let fetched = tokio::select! {
                    () = self.cancel.cancelled() => return,
                    fetched = self.cache.prefetch(&self.client, &id, expect) => fetched,
                };
                if let Err(error) = fetched {
                    tracing::warn!(
                        item = %file.0,
                        article = %id,
                        reason = %error,
                        "the edge cache could not read an article"
                    );
                }
            })
            .await;
    }

    /// Waits until no stream is open or reading and no benchmark runs; `false` when
    /// shutting down.
    async fn wait_for_quiet(&self) -> bool {
        while self.gate.is_paused() || (self.playing)() || !self.cache.stream_quiet_for(QUIET) {
            tokio::select! {
                () = self.cancel.cancelled() => return false,
                () = tokio::time::sleep(WAIT) => {}
            }
        }
        true
    }

    async fn articles_of(&self, file: ItemId) -> Result<Vec<(String, Option<Expect>)>, String> {
        let Some(item) = self.db.item(file).await.map_err(|e| e.to_string())? else {
            return Ok(Vec::new());
        };
        let Some(meta) = item.meta_blob else {
            return Ok(Vec::new());
        };
        // A database that cannot be asked says nothing about the file; metadata that is
        // gone or damaged does, and the file leaves the class.
        let bytes = self.db.blob(meta).await.map_err(|e| e.to_string())?;
        let meta = bytes.as_deref().map(blob::decode_meta);
        let Some(Ok(meta)) = meta else {
            tracing::warn!(
                item = %file.0,
                reason = "metadata is missing or damaged",
                "the edge cache dropped a file"
            );
            return Ok(Vec::new());
        };
        Ok(edge_articles(&item.name, &meta))
    }
}

#[cfg(test)]
mod tests {
    use infinidysk_core::{
        BlobId, ByteRange, FilePart, ItemKind, MultipartFile, NzbFile, Segment, Segments,
    };
    use infinidysk_db::Item;
    use infinidysk_nntp::{Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_stream::{CacheConfig, DiskConfig};
    use infinidysk_testkit::{Corpus, LoopbackServer};

    use super::*;

    const ARTICLE: usize = 1024 * 1024;
    const ARTICLES: usize = 40;

    fn segments(ids: impl IntoIterator<Item = String>) -> Segments {
        Segments {
            items: ids
                .into_iter()
                .map(|id| Segment {
                    id,
                    size: u32::try_from(ARTICLE).expect("small"),
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: true,
            missing: Vec::new(),
            corrupt: Vec::new(),
        }
    }

    fn plain(articles: usize) -> FileMeta {
        FileMeta::Nzb(NzbFile {
            segments: segments((0..articles).map(|i| format!("bench-{i:04}@loopback"))),
            proof: None,
        })
    }

    fn ids(name: &str, meta: &FileMeta) -> Vec<String> {
        edge_articles(name, meta)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    #[test]
    fn the_edges_of_a_plain_file_are_its_first_and_last_articles() {
        let found = ids("a.mkv", &plain(ARTICLES));
        let wanted: Vec<String> = (0..8)
            .chain(32..40)
            .map(|i| format!("bench-{i:04}@loopback"))
            .collect();
        assert_eq!(found, wanted);
        // Too small, or nothing a player reads.
        assert_eq!(ids("a.mkv", &plain(31)), [] as [String; 0]);
        assert_eq!(ids("a.nfo", &plain(ARTICLES)), [] as [String; 0]);
    }

    #[test]
    fn a_stored_member_takes_its_edges_from_its_own_bytes_not_the_volumes() {
        // Two volumes of 20 articles; the member starts 3 articles into the first and ends
        // 2 before the end of the second.
        let article = ARTICLE as u64;
        let part = |volume: usize, data: Range<u64>| FilePart {
            segments: segments((0..20).map(|i| format!("v{volume}-{i}"))),
            offset: 0,
            data: ByteRange {
                start: data.start,
                end: data.end,
            },
            proof: None,
            split_after: false,
        };
        let meta = FileMeta::Multipart(MultipartFile {
            parts: vec![part(0, 3 * article..20 * article), part(1, 0..18 * article)],
            crypt: None,
            unverified: None,
        });
        let wanted: Vec<String> = (3..11)
            .map(|i| format!("v0-{i}"))
            .chain((10..18).map(|i| format!("v1-{i}")))
            .collect();
        assert_eq!(ids("a.mkv", &meta), wanted);
    }

    fn client(server: &LoopbackServer) -> Arc<Client> {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .expect("endpoint");
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 2,
                pipeline_depth: 2,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(8),
        )
        .expect("pool");
        Arc::new(Client::new([Provider {
            pool,
            key: "p0".to_owned(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]))
    }

    /// A database holding one 40 MiB video, and a filler whose edge budget is `budget`.
    async fn filler(server: &LoopbackServer, budget: u64) -> (Filler, ItemId, std::path::PathBuf) {
        let db = Db::connect("sqlite::memory:").await.expect("db");
        let content = db
            .item_by_path("/content")
            .await
            .expect("query")
            .expect("seeded");
        let mut item = Item::child(&content, "a.mkv", ItemKind::NzbFile).expect("valid");
        let blob_id = BlobId::new();
        item.meta_blob = Some(blob_id);
        let bytes = blob::encode_meta(&plain(ARTICLES)).expect("encoded");
        db.insert(&[item.clone()], &[(blob_id, &bytes[..])])
            .await
            .expect("insert");
        let dir = std::env::temp_dir().join(format!("infinidysk-edge-{}", ItemId::new()));
        let cache = Arc::new(Cache::new(false, 0));
        cache
            .configure(&CacheConfig {
                memory_enabled: false,
                memory_bytes: 0,
                disk: Some(DiskConfig {
                    dir: dir.clone(),
                    max_bytes: 1 << 30,
                    max_age: Duration::from_secs(3600),
                    file_mode: None,
                    edge_bytes: budget,
                }),
            })
            .await;
        let filler = Filler {
            db,
            cache,
            client: client(server),
            gate: BenchmarkGate::new(),
            playing: Box::new(|| false),
            cancel: CancellationToken::new(),
        };
        (filler, item.id, dir)
    }

    #[tokio::test]
    async fn filling_waits_for_the_gate_and_off_means_no_reads() {
        let corpus = Corpus::generate(7, ARTICLES, ARTICLE);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .expect("server");

        let (off, file, dir) = filler(&server, 0).await;
        off.fill(file).await;
        assert_eq!(server.body_commands(), 0, "off reads nothing");
        assert!(off.cache.edge_owners().is_empty());
        std::fs::remove_dir_all(dir).ok();

        let (mut on, file, dir) = filler(&server, 1 << 30).await;
        on.playing = Box::new(|| true);
        let waiting = tokio::time::timeout(Duration::from_millis(300), on.fill(file)).await;
        assert!(waiting.is_err(), "an open stream holds the fill");
        assert_eq!(server.body_commands(), 0);
        on.playing = Box::new(|| false);
        let gate = on.gate.enter();
        let waiting = tokio::time::timeout(Duration::from_millis(300), on.fill(file)).await;
        assert!(waiting.is_err(), "a benchmark holds the fill");
        assert_eq!(server.body_commands(), 0);
        drop(gate);
        on.cache.note_playback();
        let waiting = tokio::time::timeout(Duration::from_millis(300), on.fill(file)).await;
        assert!(waiting.is_err(), "a running stream holds the fill");
        assert_eq!(server.body_commands(), 0);

        on.fill(file).await;
        assert_eq!(server.body_commands(), 16);
        assert_eq!(on.cache.edge_owners().len(), 1);
        for _ in 0..500 {
            if on.cache.stats().disk.expect("disk").edge_items == 16 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(on.cache.stats().disk.expect("disk").edge_items, 16);

        // Turned off while the fill waits: nothing more is read.
        let (mut held, held_file, off_dir) = filler(&server, 1 << 30).await;
        let playing = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let seen = Arc::clone(&playing);
        held.playing = Box::new(move || seen.load(std::sync::atomic::Ordering::SeqCst));
        let turn_off = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            held.cache
                .configure(&CacheConfig {
                    memory_enabled: false,
                    memory_bytes: 0,
                    disk: Some(DiskConfig {
                        dir: off_dir.clone(),
                        max_bytes: 1 << 30,
                        max_age: Duration::from_secs(3600),
                        file_mode: None,
                        edge_bytes: 0,
                    }),
                })
                .await;
            playing.store(false, std::sync::atomic::Ordering::SeqCst);
        };
        tokio::join!(held.fill(held_file), turn_off);
        assert_eq!(server.body_commands(), 16, "the queued reads are dropped");
        std::fs::remove_dir_all(off_dir).ok();

        // A deleted file leaves the class.
        on.db.delete_item(file).await.expect("delete");
        on.reconcile().await;
        assert!(on.cache.edge_owners().is_empty());
        std::fs::remove_dir_all(dir).ok();
    }
}
