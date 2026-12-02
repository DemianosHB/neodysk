use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use infinidysk_core::{BlobId, FileMeta, ItemKind, NzbFile, Segment, Segments, blob};
use infinidysk_db::{Db, HealthFilter, HealthResult, HealthState, HealthStatus, Item, Recheck};
use infinidysk_health::{Health, ScanOutcome, ScanProgress, Settings};
use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_testkit::{Article, LoopbackServer, post};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const ARTICLE: usize = 7000;

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn content(seed: usize) -> Vec<u8> {
    (0..3 * ARTICLE + 123)
        .map(|i| ((i * 31 + seed * 17 + i / 251) % 256).to_le_bytes()[0])
        .collect()
}

/// One stored file whose metadata references `articles`.
fn file(parent: &Item, name: &str, data: &[u8], articles: &[Article]) -> (Item, BlobId, Vec<u8>) {
    let mut item = Item::child(parent, name, ItemKind::NzbFile).expect("valid test path");
    let meta_id = BlobId::new();
    item.meta_blob = Some(meta_id);
    item.size = Some(data.len() as u64);
    let meta = FileMeta::Nzb(NzbFile {
        segments: Segments {
            items: articles
                .iter()
                .zip(data.chunks(ARTICLE))
                .map(|(article, bytes)| Segment {
                    id: article.message_id.clone(),
                    size: u32::try_from(bytes.len()).expect("small test article"),
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: true,
            missing: Vec::new(),
            corrupt: Vec::new(),
        },
        proof: None,
    });
    let encoded = blob::encode_meta(&meta).expect("metadata encodes");
    (item, meta_id, encoded)
}

/// A database with one stored file per `(name, data, articles)` triple, and a health
/// handle on a loopback pool.
async fn library(
    server: &LoopbackServer,
    files: &[(&str, Vec<u8>, Vec<Article>)],
) -> (Scratch, Db, Vec<Item>, Arc<Health>) {
    let dir = std::env::temp_dir().join(format!(
        "infinidysk-scan-{}",
        infinidysk_core::ItemId::new()
    ));
    std::fs::create_dir(&dir).expect("isolated database directory is created");
    let scratch = Scratch(dir);
    let db = Db::connect(&format!(
        "sqlite:{}",
        scratch.0.join("scan.sqlite").display()
    ))
    .await
    .expect("test database opens");
    let parent = db
        .item_by_path("/")
        .await
        .expect("root lookup succeeds")
        .expect("root exists");
    let mut items = Vec::new();
    let mut blobs = Vec::new();
    for (name, data, articles) in files {
        let (item, meta_id, encoded) = file(&parent, name, data, articles);
        blobs.push((meta_id, encoded));
        items.push(item);
    }
    let blobs: Vec<(BlobId, &[u8])> = blobs
        .iter()
        .map(|(id, bytes)| (*id, bytes.as_slice()))
        .collect();
    db.insert(&items, &blobs).await.expect("files are stored");
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .expect("valid loopback endpoint");
    let pool = Pool::new(
        endpoint,
        PoolConfig {
            max_connections: 4,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(32),
    )
    .expect("valid test pool");
    let client = Arc::new(Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]));
    let health = Health::new(
        db.clone(),
        client,
        watch::channel(Vec::new()).1,
        watch::channel(Settings::default()).1,
    )
    .expect("health starts");
    (scratch, db, items, Arc::new(health))
}

async fn checks(db: &Db) -> Vec<HealthResult> {
    db.health_checks(
        HealthFilter {
            search: None,
            result: None,
        },
        100,
    )
    .await
    .expect("health history reads")
    .into_iter()
    .map(|(check, _)| check.result)
    .collect()
}

#[tokio::test]
async fn scan_marks_every_file_available_and_records_healthy_results() {
    let a = content(1);
    let b = content(2);
    let articles = || {
        vec![
            post("scan", "f.bin", &a, ARTICLE),
            post("scan2", "g.bin", &b, ARTICLE),
        ]
    };
    let (a_articles, b_articles) = (articles()[0].clone(), articles()[1].clone());
    let server = LoopbackServer::start(a_articles.iter().chain(&b_articles).cloned())
        .await
        .unwrap();
    let (_scratch, db, items, health) = library(
        &server,
        &[
            ("a.bin", a.clone(), a_articles),
            ("b.bin", b.clone(), b_articles),
        ],
    )
    .await;

    let progress = ScanProgress::default();
    let outcome = health
        .scan_library(&CancellationToken::new(), &progress)
        .await
        .unwrap();

    let summary = match outcome {
        ScanOutcome::Finished(summary) => summary,
        other @ ScanOutcome::Cancelled(_) => panic!("expected a finished scan, got {other:?}"),
    };
    assert_eq!(summary.available, 2);
    assert_eq!(summary.damaged, 0);
    assert_eq!(progress.items_total(), 2);
    assert_eq!(progress.items_done(), 2);
    assert!(progress.articles_checked() > 0);
    assert_eq!(
        checks(&db).await,
        vec![HealthResult::Healthy, HealthResult::Healthy]
    );
    for item in &items {
        let (_, status) = db.health(item.id).await.unwrap().unwrap();
        assert_eq!(status.state, HealthState::Healthy);
        assert!(status.next_check.is_some());
    }
}

#[tokio::test]
async fn scan_marks_missing_articles_suspect_and_records_them() {
    let a = content(1);
    let a_articles = post("scan", "a.bin", &a, ARTICLE);
    // The provider has none of the file's articles.
    let server = LoopbackServer::start([]).await.unwrap();
    let (_scratch, db, items, health) = library(&server, &[("a.bin", a, a_articles)]).await;

    let progress = ScanProgress::default();
    let outcome = health
        .scan_library(&CancellationToken::new(), &progress)
        .await
        .unwrap();

    let summary = match outcome {
        ScanOutcome::Finished(summary) => summary,
        other @ ScanOutcome::Cancelled(_) => panic!("expected a finished scan, got {other:?}"),
    };
    assert_eq!(summary.damaged, 1);
    assert_eq!(checks(&db).await, vec![HealthResult::Missing]);
    let (_, status) = db.health(items[0].id).await.unwrap().unwrap();
    assert_eq!(status.state, HealthState::Suspect);
    assert_eq!(
        status.next_check,
        status.last_check.map(|last| last + 15 * 60 * 1000)
    );
}

#[tokio::test]
async fn a_cancelled_scan_stops_inside_a_file_check() {
    let a = content(1);
    let b = content(2);
    let a_articles = post("scan", "a.bin", &a, ARTICLE);
    let b_articles = post("scan2", "b.bin", &b, ARTICLE);
    let held = a_articles[0].message_id.clone();
    let server = LoopbackServer::start(a_articles.iter().chain(&b_articles).cloned())
        .await
        .unwrap();
    let (arrived, release) = server.hold_article(&held);
    let (_scratch, db, _items, health) = library(
        &server,
        &[("a.bin", a, a_articles), ("b.bin", b, b_articles)],
    )
    .await;

    let cancel = CancellationToken::new();
    let progress = Arc::new(ScanProgress::default());
    let running = tokio::spawn({
        let health = Arc::clone(&health);
        let progress = Arc::clone(&progress);
        let cancel = cancel.clone();
        async move { health.scan_library(&cancel, &progress).await }
    });
    tokio::time::timeout(Duration::from_secs(3), arrived)
        .await
        .unwrap()
        .unwrap();
    cancel.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(3), running)
        .await
        .expect("the scan stops when cancelled")
        .unwrap()
        .unwrap();
    let _ = release.send(());

    match outcome {
        ScanOutcome::Cancelled(summary) => assert_eq!(summary.available, 0),
        other @ ScanOutcome::Finished(_) => panic!("expected a cancelled scan, got {other:?}"),
    }
    assert_eq!(progress.items_done(), 0);
    assert!(
        checks(&db).await.is_empty(),
        "no result is recorded for the interrupted file"
    );
}

#[tokio::test]
async fn a_scan_waits_for_playback_and_then_finishes() {
    let a = content(1);
    let a_articles = post("scan", "a.bin", &a, ARTICLE);
    let server = LoopbackServer::start(a_articles.clone()).await.unwrap();
    let (_scratch, _db, _items, health) = library(&server, &[("a.bin", a, a_articles)]).await;
    let playing = Arc::new(AtomicBool::new(true));
    let gate = Arc::clone(&playing);
    let health = Arc::new(
        Arc::try_unwrap(health)
            .ok()
            .unwrap()
            .with_gates(|| false, move || gate.load(Ordering::Relaxed)),
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        playing.store(false, Ordering::Relaxed);
    });

    let progress = ScanProgress::default();
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        health.scan_library(&CancellationToken::new(), &progress),
    )
    .await
    .expect("the scan resumes once playback ends")
    .unwrap();

    match outcome {
        ScanOutcome::Finished(summary) => assert_eq!(summary.available, 1),
        other @ ScanOutcome::Cancelled(_) => panic!("expected a finished scan, got {other:?}"),
    }
    assert_eq!(progress.items_done(), 1);
}

#[tokio::test]
async fn a_scan_records_results_without_touching_a_file_a_repair_owns() {
    let a = content(1);
    let a_articles = post("scan", "a.bin", &a, ARTICLE);
    let server = LoopbackServer::start(a_articles.clone()).await.unwrap();
    let (_scratch, db, items, health) = library(&server, &[("a.bin", a, a_articles)]).await;
    db.set_health(
        items[0].id,
        &HealthStatus {
            state: HealthState::Repairing,
            ..HealthStatus::default()
        },
        Recheck::None,
    )
    .await
    .unwrap();

    let progress = ScanProgress::default();
    let outcome = health
        .scan_library(&CancellationToken::new(), &progress)
        .await
        .unwrap();

    assert!(matches!(outcome, ScanOutcome::Finished(_)));
    assert_eq!(checks(&db).await, vec![HealthResult::Healthy]);
    let (_, status) = db.health(items[0].id).await.unwrap().unwrap();
    assert_eq!(
        status.state,
        HealthState::Repairing,
        "a file being replaced keeps its state"
    );
}
