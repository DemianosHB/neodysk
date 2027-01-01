//! Mid-stream release failover (#61) on the loopback NNTP server: a running stream whose
//! release fails at every provider is switched to the next candidate of the same play
//! content group, and the open handle keeps serving a continuous file.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::fmt::Write as _;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use infinidysk::auth::Auth;
use infinidysk::config::ConfigStore;
use infinidysk::forkctx::AppForkContext;
use infinidysk::preflight::{
    CandidateNegativeCache, FastVerifier, Orchestrator, PreflightCache, SessionRegistry,
};
use infinidysk::search;
use infinidysk_core::{
    BlobId, FileMeta, ItemId, ItemKind, JobId, NzbFile, Segment, Segments, blob,
};
use infinidysk_db::{Db, HistoryEntry, Item, JobStatus, QueueEntry};
use infinidysk_forkapi::failover;
use infinidysk_forkapi::play::{self, Play};
use infinidysk_forkapi::search::Search;
use infinidysk_forkapi::warden;
use infinidysk_nntp::{Articles, Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_profiles::cache::Candidate;
use infinidysk_queue::Queue;
use infinidysk_queue::import::{self, Output, Verifier};
use infinidysk_queue::nzb;
use infinidysk_stream::{Budget, Fault, HealedGeometry};
use infinidysk_testkit::{Article, LoopbackServer, mkv_with_cues, post};
use infinidysk_vfs::{Delivery, Origin, Vfs};
use jiff::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tower::ServiceExt;

const ARTICLE: usize = 16 << 10;

fn nzb_xml(articles: &[Article], len: usize, name: &str) -> Vec<u8> {
    nzb_xml_with(articles, len, name, |payload| payload + payload / 50 + 1)
}

/// An NZB whose `bytes` attributes are the exact decoded sizes: a direct swap sizes the
/// release from the NZB alone, so its length equals the stream's only then.
fn nzb_xml_exact(articles: &[Article], len: usize, name: &str) -> Vec<u8> {
    nzb_xml_with(articles, len, name, |payload| payload)
}

fn nzb_xml_with(
    articles: &[Article],
    len: usize,
    name: &str,
    encoded: impl Fn(usize) -> usize,
) -> Vec<u8> {
    let mut xml = format!(
        "<?xml version=\"1.0\"?><nzb><file poster=\"p\" date=\"0\" subject=\"{name}\">\
         <groups><group>a.b</group></groups><segments>",
    );
    for (i, a) in articles.iter().enumerate() {
        let payload = ARTICLE.min(len - i * ARTICLE);
        let bytes = encoded(payload);
        write!(
            xml,
            "<segment bytes=\"{bytes}\" number=\"{}\">{}</segment>",
            i + 1,
            a.message_id
        )
        .unwrap();
    }
    xml.push_str("</segments></file></nzb>");
    xml.into_bytes()
}

fn segments(articles: &[Article], len: usize) -> Segments {
    Segments {
        items: articles
            .iter()
            .enumerate()
            .map(|(i, a)| Segment {
                id: a.message_id.clone(),
                size: u32::try_from(ARTICLE.min(len - i * ARTICLE)).unwrap(),
                fallbacks: Vec::new(),
            })
            .collect(),
        sizes_trusted: true,
        ..Segments::default()
    }
}

fn client(server: &LoopbackServer) -> Arc<Client> {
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
            max_connections: 4,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(32),
    )
    .unwrap();
    Arc::new(Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]))
}

/// Serves each path with its NZB body.
async fn nzb_server(bodies: &[(&str, Vec<u8>)]) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies: Vec<(String, Vec<u8>)> = bodies
        .iter()
        .map(|(p, b)| (p.to_string(), b.clone()))
        .collect();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let bodies = bodies.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let target = String::from_utf8_lossy(&buf)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                let body = bodies
                    .iter()
                    .find(|(p, _)| {
                        p.strip_suffix('*')
                            .map_or(*p == target, |start| target.starts_with(start))
                    })
                    .map_or_default(|(_, b)| b.clone());
                let status = if body.is_empty() { 404 } else { 200 };
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\ncontent-type: application/x-nzb\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    addr
}

type Checked<'a> = Pin<
    Box<dyn Future<Output = Result<Option<infinidysk_db::FirstCheck>, import::Error>> + Send + 'a>,
>;

struct NoVerify;

impl Verifier for NoVerify {
    fn verify<'a>(
        &'a self,
        _articles: &'a dyn Articles,
        _output: &'a Output,
        _posted: Option<i64>,
    ) -> Checked<'a> {
        Box::pin(async move { Ok(None) })
    }
}

fn candidate(title: &str, nzb_url: &str, size: i64) -> Candidate {
    Candidate {
        indexer_name: "a".into(),
        indexer_user_agent: "ua".into(),
        nzb_url: nzb_url.into(),
        title: title.into(),
        size,
        posted: None,
        usenet_date: None,
        poster: None,
        grabs: None,
        password: None,
        proxy_url: None,
        source_indexer_name: None,
        language: None,
        subs: None,
        info_hash: None,
        verified_available: false,
        details_url: None,
        copy_of: None,
        copy_of: None,
    }
}

async fn build(
    db: Db,
    client: Arc<Client>,
    indexer_url: String,
) -> (
    Arc<Play>,
    Arc<Vfs>,
    Arc<failover::Failover>,
    Arc<Queue>,
    Arc<Orchestrator>,
) {
    build_with(db, client, indexer_url, "").await
}

/// [`build`] with more settings on the one indexer, as JSON fields led by a comma.
async fn build_with(
    db: Db,
    client: Arc<Client>,
    indexer_url: String,
    indexer: &str,
) -> (
    Arc<Play>,
    Arc<Vfs>,
    Arc<failover::Failover>,
    Arc<Queue>,
    Arc<Orchestrator>,
) {
    build_env(db, client, indexer_url, indexer, &[]).await
}

/// [`build_with`] with more environment settings.
async fn build_env(
    db: Db,
    client: Arc<Client>,
    indexer_url: String,
    indexer: &str,
    extra: &[(&str, &str)],
) -> (
    Arc<Play>,
    Arc<Vfs>,
    Arc<failover::Failover>,
    Arc<Queue>,
    Arc<Orchestrator>,
) {
    let mut env: Vec<(String, String)> = [
        (
            "INFINIDYSK__AUTH__API_KEY".to_owned(),
            "adminkey".to_owned(),
        ),
        (
            "INFINIDYSK__AUTH__SESSION_KEY".to_owned(),
            "signing".to_owned(),
        ),
        ("INFINIDYSK__SAB__API_KEY".to_owned(), "sabkey".to_owned()),
        // The play route fetches the NZBs from the loopback indexer.
        (
            "INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE".to_owned(),
            "true".to_owned(),
        ),
        (
            "INFINIDYSK__SEARCH__RESOLVERS_ENABLED".to_owned(),
            "false".to_owned(),
        ),
        (
            "INFINIDYSK__INDEXERS__INDEXERS".to_owned(),
            format!(
                r#"[{{"name":"a","url":"{indexer_url}","apiKey":"k","enabled":true{indexer}}}]"#
            ),
        ),
        (
            "INFINIDYSK__PROFILES__PROFILES".to_owned(),
            r#"[{"token":"tok","name":"My Profile"}]"#.to_owned(),
        ),
        // Keep the queue commit's own stall abort out of the way: the delayed loopback
        // articles below would trip the default 2 s/5 s window and abort the commit.
        (
            "INFINIDYSK__GRAB__STALL_FAILOVER_WINDOW_SECONDS".to_owned(),
            "60".to_owned(),
        ),
        (
            "INFINIDYSK__GRAB__STALL_FAILOVER_CEILING_SECONDS".to_owned(),
            "120".to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    env.push((
        "INFINIDYSK__IMPORTS__STRM_KEY".to_owned(),
        ["strm", "secret"].concat(),
    ));
    env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let auth = Arc::new(Auth::load(db.clone(), Arc::clone(&config)).await.unwrap());
    let settings = config.read().await.settings().clone();
    let service = Arc::new(search::service_from_settings(&settings));
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone()).unwrap(),
    );
    let fork_ctx_impl = Arc::new(AppForkContext::new(
        Arc::clone(&config),
        Arc::clone(&auth),
        Arc::clone(&service),
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        notifier,
    ));
    let fork_ctx = fork_ctx_impl.clone() as Arc<dyn infinidysk_forkapi::ForkContext>;
    let search_state: Arc<Search> =
        infinidysk_forkapi::search::build_with_service(Arc::clone(&fork_ctx), Arc::clone(&service));
    let warden = warden::build(db.clone(), Arc::clone(&fork_ctx));
    fork_ctx_impl.set_warden(Arc::clone(&warden));
    let preflight = Orchestrator::new(infinidysk::preflight::Parts {
        config: Arc::clone(&config),
        cache: Arc::new(PreflightCache::new()),
        sessions: Arc::new(SessionRegistry::new()),
        verifier: Arc::new(FastVerifier::new(Arc::clone(&client))),
        coalescer: Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        warden,
        negative: Arc::new(CandidateNegativeCache::new()),
        search: service,
    });
    fork_ctx_impl.set_preflight(Arc::clone(&preflight));
    let queue = Arc::new(Queue::new(db.clone(), Arc::clone(&client)));
    queue.set_verifier(Arc::new(NoVerify));
    let (fault_tx, mut fault_rx) = tokio::sync::mpsc::unbounded_channel::<(ItemId, usize, Fault)>();
    let vfs = Arc::new(
        Vfs::new(
            db.clone(),
            Arc::clone(&client),
            Budget::new(4 << 20),
            1 << 20,
            "/mnt/dysk/",
        )
        .with_repair_publisher()
        .with_report(Arc::new(move |id, _version, index, fault| {
            let _ = fault_tx.send((id, index, fault));
        })),
    );
    let play = play::build(
        Arc::clone(&fork_ctx),
        search_state,
        Arc::clone(&queue),
        db.clone(),
        Arc::clone(&vfs),
        None,
        Arc::new(play::PlayCounters::default()),
    );
    let failover = failover::build(Arc::clone(&play), Arc::clone(&vfs), db.clone());
    play.set_failover(Arc::clone(&failover));
    tokio::spawn({
        let failover = Arc::clone(&failover);
        async move {
            while let Some((id, index, fault)) = fault_rx.recv().await {
                match fault {
                    Fault::Missing => failover.observe(id, &[index], &[]),
                    Fault::Corrupt => failover.observe(id, &[], &[index]),
                }
            }
        }
    });
    // Drive the queue like the app does.
    tokio::spawn({
        let queue = Arc::clone(&queue);
        async move {
            loop {
                if !queue.process_next().await {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
    });
    (play, vfs, failover, queue, preflight)
}

/// Release A has its first article only; the rest 430 at every provider. Release B is
/// complete. Streaming A fails over to B mid-stream and the handle stays continuous.
#[tokio::test]
async fn a_stream_failing_at_all_providers_swaps_to_the_next_candidate_mid_stream() {
    let mut data_a: Vec<u8> = (0..5 * ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    // No zero bytes, so a zero-fill of A is distinguishable from B's payload.
    let mut data_b: Vec<u8> = (0..5 * ARTICLE)
        .map(|i| u8::try_from(i % 250 + 1).unwrap())
        .collect();
    // Valid mkv container signature, so the queue's readiness check accepts the file.
    data_a[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    data_b[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    let server = LoopbackServer::start([arts_a[0].clone()].into_iter().chain(arts_b.clone()))
        .await
        .unwrap();
    let nzb_a = nzb_xml(&arts_a, data_a.len(), "a.mkv");
    let nzb_b = nzb_xml(&arts_b, data_b.len(), "b.mkv");
    let indexer = nzb_server(&[("/a.nzb", nzb_a.clone()), ("/b.nzb", nzb_b.clone())]).await;

    let path = std::env::temp_dir().join(format!("infinidysk-failover-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;

    // Seed release A as if play had committed it: queue row with content group, completed
    // history, and the file item linked to the job. The seeded job stays paused so the
    // background queue driver never claims it; finish_job only writes the items while
    // the queue row still exists.
    let file_a = infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p");
    let file_b = infinidysk_forkapi::search::to_nzb_file_name("Release B 2026 1080p");
    let job_a = QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: file_a.clone(),
        job_name: "job".into(),
        category: "movie".into(),
        priority: 0,
        post_processing: 0,
        nzb_blob: BlobId::new(),
        nzb_size: nzb_a.len() as u64,
        total_bytes: data_a.len() as u64,
        paused: true,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: Some("a".into()),
        content_group_key: None,
    };
    db.enqueue(&job_a, &nzb_a).await.unwrap();
    db.set_queue_content_group(job_a.id, Some("movie:tt0000001"))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let cat = Item::child(&content, "movie", ItemKind::Directory).unwrap();
    let dir = Item::child(&cat, "job", ItemKind::Directory).unwrap();
    let meta_blob = BlobId::new();
    let mut file_item = Item::child(&dir, "a.mkv", ItemKind::NzbFile).unwrap();
    file_item.nzb_blob = Some(job_a.nzb_blob);
    file_item.meta_blob = Some(meta_blob);
    file_item.size = Some(data_a.len() as u64);
    let meta_a = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_a, data_a.len()),
        proof: None,
    });
    let encoded = blob::encode_meta(&meta_a).unwrap();
    let history = HistoryEntry {
        id: job_a.id,
        created_at: 2,
        file_name: file_a.clone(),
        job_name: "job".into(),
        category: "movie".into(),
        status: JobStatus::Completed,
        total_bytes: data_a.len() as u64,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: Some(job_a.nzb_blob),
        storage: None,
        indexer_name: Some("a".into()),
        external_id: None,
    };
    assert!(
        db.finish_job(
            &history,
            &[cat.clone(), dir.clone(), file_item.clone()],
            &[(meta_blob, encoded.as_slice())],
            &[],
            &[],
        )
        .await
        .unwrap()
    );

    // The play entry with both candidates, keyed by content group.
    let cand_a = candidate(
        "Release A 2026 1080p",
        &format!("http://{indexer}/a.nzb"),
        i64::try_from(data_a.len()).unwrap(),
    );
    let cand_b = candidate(
        "Release B 2026 1080p",
        &format!("http://{indexer}/b.nzb"),
        i64::try_from(data_b.len()).unwrap(),
    );
    play.search.service.cache().add_group(
        vec![cand_a, cand_b],
        "movie",
        "tok",
        "tt0000001",
        Timestamp::now(),
    );

    // Open the stream of A and read its one good article.
    let node = vfs
        .lookup("/content/movie/job/a.mkv")
        .await
        .unwrap()
        .unwrap();
    let mut handle = vfs
        .open(
            &node,
            Origin {
                delivery: Delivery::WebDav,
                client: "test".into(),
                player: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
    let mut head = vec![0; ARTICLE];
    handle.read_exact(&mut head).await.unwrap();
    assert_eq!(head, data_a[..ARTICLE]);

    // Playback hits the missing articles; the coordinator should swap to B mid-stream.
    failover.observe(file_item.id, &[1, 2, 3, 4], &[]);

    // Wait until the swap is actually delivered to the open handle (B committed by then),
    // then read on: the handle swaps to B at its cursor and serves B's payload from there.
    let swapped = vfs.failover_inbox(file_item.id);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let b_job = loop {
        if swapped.has_changed().unwrap_or(false) {
            let found = db
                .history()
                .await
                .unwrap()
                .into_iter()
                .find(|(h, _)| h.file_name == file_b && h.status == JobStatus::Completed);
            assert!(found.is_some(), "the swap target was not committed in time");
            break found.unwrap().0.id;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the fallback release was not committed in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    // The swap is delivered on the next read of the open handle.
    let mut all = head.clone();
    handle.read_to_end(&mut all).await.unwrap();
    assert_eq!(
        all.len(),
        data_a.len(),
        "the file size is unchanged by the swap"
    );
    assert_eq!(
        &all[ARTICLE..],
        &data_b[ARTICLE..],
        "from the cursor on, the handle serves release B mid-stream"
    );

    // B was committed for the same content group, and A is marked broken for the next click.
    assert_eq!(
        db.queue_play_link(b_job)
            .await
            .unwrap()
            .map(|l| l.content_group_key)
            .as_deref(),
        Some("movie:tt0000001")
    );
    let ttl = Duration::from_hours(24);
    assert!(preflight.negative.is_file_name_broken(&file_a, ttl));
}

/// Direct play (`play.stream-mode = direct`): the streamed candidate is an adhoc file, not a
/// tree item. Its play link is tracked in memory, so a release failing at every provider
/// still swaps the open handle to the next candidate mid-stream (#61).
#[tokio::test]
async fn a_direct_stream_failing_at_all_providers_swaps_to_the_next_candidate_mid_stream() {
    let mut data_a: Vec<u8> = (0..5 * ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let mut data_b: Vec<u8> = (0..5 * ARTICLE)
        .map(|i| u8::try_from(i % 250 + 1).unwrap())
        .collect();
    data_a[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    data_b[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    let server = LoopbackServer::start([arts_a[0].clone()].into_iter().chain(arts_b.clone()))
        .await
        .unwrap();
    let nzb_a = nzb_xml_exact(&arts_a, data_a.len(), "a.mkv");
    let nzb_b = nzb_xml_exact(&arts_b, data_b.len(), "b.mkv");
    let indexer = nzb_server(&[("/a.nzb", nzb_a), ("/b.nzb", nzb_b)]).await;

    let path = std::env::temp_dir().join(format!(
        "infinidysk-failover-direct-{}.sqlite",
        ItemId::new()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;

    let file_a = infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p");
    let file_b = infinidysk_forkapi::search::to_nzb_file_name("Release B 2026 1080p");
    let cand_a = candidate(
        "Release A 2026 1080p",
        &format!("http://{indexer}/a.nzb"),
        i64::try_from(data_a.len()).unwrap(),
    );
    let cand_b = candidate(
        "Release B 2026 1080p",
        &format!("http://{indexer}/b.nzb"),
        i64::try_from(data_b.len()).unwrap(),
    );
    let tokens = play.search.service.cache().add_group(
        vec![cand_a, cand_b],
        "movie",
        "tok",
        "tt0000001",
        Timestamp::now(),
    );

    // Open A as a direct stream: an adhoc file outside the tree, exactly like `stream_direct`.
    let meta_a = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_a, data_a.len()),
        proof: None,
    });
    let mut handle = vfs
        .open_adhoc(
            &Arc::new(meta_a.clone()),
            "a.mkv",
            Origin {
                delivery: Delivery::WebDav,
                client: "test".into(),
                player: None,
            },
            None,
            None,
        )
        .unwrap();
    let item = handle.session().unwrap().item;
    failover.track(
        item,
        failover::DirectLink {
            content_group_key: "movie:tt0000001".to_owned(),
            file_name: file_a.clone(),
            nzb_url: format!("http://{indexer}/a.nzb"),
            click_id: "click".to_owned(),
            content_type: "movie".to_owned(),
            requested_title: "<release-name>".to_owned(),
            profile_token: "tok".to_owned(),
            nzb_token: tokens[0].clone(),
            direct: true,
        },
    );

    let mut head = vec![0; ARTICLE];
    handle.read_exact(&mut head).await.unwrap();
    assert_eq!(head, data_a[..ARTICLE]);

    failover.observe(item, &[1, 2, 3, 4], &[]);

    let swapped = vfs.failover_inbox(item);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if swapped.has_changed().unwrap_or(false) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the fallback release was not committed in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut all = head.clone();
    handle.read_to_end(&mut all).await.unwrap();
    assert_eq!(
        all.len(),
        data_a.len(),
        "the file size is unchanged by the swap"
    );
    assert_eq!(
        &all[ARTICLE..],
        &data_b[ARTICLE..],
        "from the cursor on, the adhoc handle serves release B mid-stream"
    );
    assert!(
        preflight
            .negative
            .is_file_name_broken(&file_a, Duration::from_hours(24))
    );
    // The swap queued nothing: B was resolved in memory, so neither the history nor the
    // queue knows it (#660).
    assert_eq!(db.history().await.unwrap().len(), 0);
    assert_eq!(db.queue().await.unwrap().len(), 0);
    let _ = file_b;
}

/// A direct stream swaps along the entry of the token it was opened on: the group holds
/// three releases with their own `start_index` per token, and a second profile has a group
/// of the same content id with other releases. The swap from A on the third token goes to
/// that token's remaining candidate (C), not to a candidate another token or the other
/// profile's group would pick (#944).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_swap_follows_the_entry_of_its_own_token_and_profile() {
    let mk = |seed: usize| {
        let mut data: Vec<u8> = (0..5 * ARTICLE)
            .map(|i| u8::try_from((i % 251) + seed).unwrap())
            .collect();
        data[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
        data
    };
    let [data_a, data_b, data_c, data_x] = [1, 2, 3, 4].map(mk);
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    let arts_c = post("c", "rel-c", &data_c, ARTICLE);
    let arts_x = post("x", "rel-x", &data_x, ARTICLE);
    // The provider misses A's articles after the first, so A stalls; B, C and X are intact.
    let server = LoopbackServer::start(
        [arts_a[0].clone()]
            .into_iter()
            .chain(arts_b.iter().cloned())
            .chain(arts_c.iter().cloned())
            .chain(arts_x.iter().cloned()),
    )
    .await
    .unwrap();
    let indexer = nzb_server(&[
        ("/a.nzb", nzb_xml_exact(&arts_a, data_a.len(), "a.mkv")),
        ("/b.nzb", nzb_xml_exact(&arts_b, data_b.len(), "b.mkv")),
        ("/c.nzb", nzb_xml_exact(&arts_c, data_c.len(), "c.mkv")),
        ("/x.nzb", nzb_xml_exact(&arts_x, data_x.len(), "x.mkv")),
    ])
    .await;
    let path = std::env::temp_dir().join(format!(
        "infinidysk-failover-token-{}.sqlite",
        ItemId::new()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, _preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;
    let cand = |title: &str, file: &str, data: &[u8]| {
        candidate(
            title,
            &format!("http://{indexer}/{file}.nzb"),
            i64::try_from(data.len()).unwrap(),
        )
    };
    let file_a = infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p");
    let cache = play.search.service.cache();
    // The other profile's group of the same content id, added first and again afterwards.
    cache.add_group(
        vec![
            cand("Release A 2026 1080p", "a", &data_a),
            cand("Release X 2026 1080p", "x", &data_x),
        ],
        "movie",
        "other",
        "tt0000001",
        Timestamp::now(),
    );
    let tokens = cache.add_group(
        vec![
            cand("Release A 2026 1080p", "a", &data_a),
            cand("Release B 2026 1080p", "b", &data_b),
            cand("Release C 2026 1080p", "c", &data_c),
        ],
        "movie",
        "tok",
        "tt0000001",
        Timestamp::now(),
    );
    cache.add_group(
        vec![
            cand("Release X 2026 1080p", "x", &data_x),
            cand("Release A 2026 1080p", "a", &data_a),
        ],
        "movie",
        "other",
        "tt0000001",
        Timestamp::now(),
    );

    let mut handle = vfs
        .open_adhoc(
            &Arc::new(FileMeta::Nzb(NzbFile {
                segments: segments(&arts_a, data_a.len()),
                proof: None,
            })),
            "a.mkv",
            Origin {
                delivery: Delivery::WebDav,
                client: "test".into(),
                player: None,
            },
            None,
            None,
        )
        .unwrap();
    let item = handle.session().unwrap().item;
    failover.track(
        item,
        failover::DirectLink {
            content_group_key: "movie:tt0000001".to_owned(),
            file_name: file_a,
            nzb_url: format!("http://{indexer}/a.nzb"),
            click_id: "click".to_owned(),
            content_type: "movie".to_owned(),
            requested_title: "<release-name>".to_owned(),
            profile_token: "tok".to_owned(),
            // The click was on the third candidate: its entry starts the fallback at C.
            nzb_token: tokens[2].clone(),
            direct: true,
        },
    );
    let mut head = vec![0; ARTICLE];
    handle.read_exact(&mut head).await.unwrap();
    failover.observe(item, &[1, 2, 3, 4], &[]);
    let swapped = vfs.failover_inbox(item);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !swapped.has_changed().unwrap_or(false) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the fallback release was not committed in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut all = head.clone();
    handle.read_to_end(&mut all).await.unwrap();
    assert_eq!(
        &all[ARTICLE..],
        &data_c[ARTICLE..],
        "the swap serves the remaining candidate of the clicked token's entry"
    );
}

/// A swap to a release of another length ends the read. The response announced a
/// `Content-Length` and an `ETag` for the release it opened, so serving bytes of another
/// length under that claim would truncate the body or run past it. The read fails instead,
/// and the client's next request gets the new entity with the new `ETag` (#526).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_to_a_release_of_another_length_ends_the_read() {
    let mut data_a: Vec<u8> = (0..5 * ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let mut data_b: Vec<u8> = (0..6 * ARTICLE)
        .map(|i| u8::try_from(i % 249 + 1).unwrap())
        .collect();
    data_a[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    data_b[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    let server = LoopbackServer::start([arts_a[0].clone()].into_iter().chain(arts_b.clone()))
        .await
        .unwrap();
    let nzb_a = nzb_xml(&arts_a, data_a.len(), "a.mkv");
    let nzb_b = nzb_xml(&arts_b, data_b.len(), "b.mkv");
    let indexer = nzb_server(&[("/a.nzb", nzb_a), ("/b.nzb", nzb_b)]).await;

    let path = std::env::temp_dir().join(format!(
        "infinidysk-failover-length-{}.sqlite",
        ItemId::new()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, _preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;
    let file_a = infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p");
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "Release A 2026 1080p",
                &format!("http://{indexer}/a.nzb"),
                i64::try_from(data_a.len()).unwrap(),
            ),
            candidate(
                "Release B 2026 1080p",
                &format!("http://{indexer}/b.nzb"),
                i64::try_from(data_b.len()).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt0000003",
        Timestamp::now(),
    );

    let meta_a = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_a, data_a.len()),
        proof: None,
    });
    let mut handle = vfs
        .open_adhoc(
            &Arc::new(meta_a.clone()),
            "a.mkv",
            Origin {
                delivery: Delivery::Play,
                client: "test".into(),
                player: None,
            },
            None,
            None,
        )
        .unwrap();
    let item = handle.session().unwrap().item;
    failover.track(
        item,
        failover::DirectLink {
            content_group_key: "movie:tt0000003".to_owned(),
            file_name: file_a,
            nzb_url: format!("http://{indexer}/a.nzb"),
            click_id: "click".to_owned(),
            content_type: "movie".to_owned(),
            requested_title: "<release-name>".to_owned(),
            profile_token: "tok".to_owned(),
            nzb_token: tokens[0].clone(),
            direct: true,
        },
    );

    let mut head = vec![0; ARTICLE];
    handle.read_exact(&mut head).await.unwrap();
    assert_eq!(head, data_a[..ARTICLE]);

    failover.observe(item, &[1, 2, 3, 4], &[]);

    let swapped = vfs.failover_inbox(item);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if swapped.has_changed().unwrap_or(false) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the fallback release was not committed in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut rest = Vec::new();
    let read = handle.read_to_end(&mut rest).await;
    assert!(
        read.is_err(),
        "a release of another length must not continue this response ({} bytes read)",
        rest.len()
    );
}

/// Opens release A (claimed `len_a`, measured `eff_a`) as a direct stream, stalls it and
/// swaps to release B (claimed `len_b`, measured `eff_b`). Returns what the read of the
/// rest of A's response gave after the swap, the bytes read in all, and B's data.
async fn measured_swap(
    len_a: usize,
    len_b: usize,
    eff_a: usize,
    eff_b: usize,
) -> (std::io::Result<usize>, Vec<u8>, Vec<u8>) {
    let mk = |len: usize, seed: usize| {
        let mut data: Vec<u8> = (0..len)
            .map(|i| u8::try_from((i % 251) + seed).unwrap())
            .collect();
        data[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
        data
    };
    let (data_a, data_b) = (mk(len_a, 1), mk(len_b, 2));
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    let server = LoopbackServer::start([arts_a[0].clone()].into_iter().chain(arts_b.clone()))
        .await
        .unwrap();
    let nzb_a = nzb_xml_exact(&arts_a, len_a, "a.mkv");
    let nzb_b = nzb_xml_exact(&arts_b, len_b, "b.mkv");
    let key =
        |xml: &[u8]| nzb::parse(&nzb::decompress(xml).unwrap()).unwrap().files[0].content_hash();
    let (key_a, key_b) = (key(&nzb_a), key(&nzb_b));
    let indexer = nzb_server(&[("/a.nzb", nzb_a), ("/b.nzb", nzb_b)]).await;
    let path = std::env::temp_dir().join(format!(
        "infinidysk-failover-measured-{}.sqlite",
        ItemId::new()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, _preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;
    // Posted geometry measured for both releases: what a provider quorum showed.
    for (key, segments, eff) in [(&key_a, arts_a.len(), eff_a), (&key_b, arts_b.len(), eff_b)] {
        vfs.geometry().store(
            key,
            HealedGeometry {
                part_len: ARTICLE as u64,
                file_size: eff as u64,
                segments,
            },
        );
    }
    let file_a = infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p");
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "Release A 2026 1080p",
                &format!("http://{indexer}/a.nzb"),
                i64::try_from(len_a).unwrap(),
            ),
            candidate(
                "Release B 2026 1080p",
                &format!("http://{indexer}/b.nzb"),
                i64::try_from(len_b).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt0000946",
        Timestamp::now(),
    );
    let mut handle = vfs
        .open_adhoc(
            &Arc::new(FileMeta::Nzb(NzbFile {
                segments: segments(&arts_a, len_a),
                proof: None,
            })),
            "a.mkv",
            Origin {
                delivery: Delivery::Play,
                client: "test".into(),
                player: None,
            },
            Some(&key_a),
            None,
        )
        .unwrap();
    let item = handle.session().unwrap().item;
    failover.track(
        item,
        failover::DirectLink {
            content_group_key: "movie:tt0000946".to_owned(),
            file_name: file_a,
            nzb_url: format!("http://{indexer}/a.nzb"),
            click_id: "click".to_owned(),
            content_type: "movie".to_owned(),
            requested_title: "<release-name>".to_owned(),
            profile_token: "tok".to_owned(),
            nzb_token: tokens[0].clone(),
            direct: true,
        },
    );
    let mut head = vec![0; ARTICLE];
    handle.read_exact(&mut head).await.unwrap();
    failover.observe(item, &[1, 2, 3, 4], &[]);
    let swapped = vfs.failover_inbox(item);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !swapped.has_changed().unwrap_or(false) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the fallback release was not committed in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut all = head;
    let read = handle.read_to_end(&mut all).await;
    (read, all, data_b)
}

/// Two releases with the same claimed length but another measured one: the swap compares
/// the lengths the readers serve, so the response ends instead of splicing B's bytes under
/// A's entity (#946).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_compares_measured_lengths_not_claimed_ones() {
    let n = 5 * ARTICLE;
    let (read, bytes, _) = measured_swap(n, n, n, n - 100).await;
    assert!(
        read.is_err(),
        "same claim, another measured length: the read must end ({} bytes read)",
        bytes.len()
    );
}

/// Two releases with another claimed length but the same measured one are the same file:
/// the swap keeps the response and continues from the cursor in B's bytes (#946).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_between_one_measured_length_continues_whatever_the_claims() {
    let (len_a, len_b) = (5 * ARTICLE, 4 * ARTICLE + 1000);
    let (read, all, data_b) = measured_swap(len_a, len_b, len_b, len_b).await;
    read.expect("the swap keeps the response");
    assert_eq!(all.len(), len_b, "the measured length ends the read");
    assert!(
        all[ARTICLE..] == data_b[ARTICLE..],
        "from the cursor on, release B's bytes"
    );
}

/// A second stall fails over again: after a mid-stream swap to the second candidate, the
/// next stall on the same stream swaps to the third candidate, and a further stall finds
/// the `tried` chain exhausted (#382).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_stall_swaps_again_to_the_third_candidate() {
    let mk = |seed: usize| {
        let mut data: Vec<u8> = (0..6 * ARTICLE)
            .map(|i| u8::try_from((i % 251) + seed).unwrap())
            .collect();
        // Valid mkv container signature, so the queue's readiness check accepts the file.
        data[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
        data
    };
    let data_a = mk(1);
    let data_b = mk(2);
    let data_c = mk(3);
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    let arts_c = post("c", "rel-c", &data_c, ARTICLE);
    let server = LoopbackServer::start(
        arts_a
            .iter()
            .cloned()
            .chain(arts_b.iter().cloned())
            .chain(arts_c.iter().cloned()),
    )
    .await
    .unwrap();
    let nzb_a = nzb_xml_exact(&arts_a, data_a.len(), "a.mkv");
    let nzb_b = nzb_xml_exact(&arts_b, data_b.len(), "b.mkv");
    let nzb_c = nzb_xml_exact(&arts_c, data_c.len(), "c.mkv");
    let indexer = nzb_server(&[("/a.nzb", nzb_a), ("/b.nzb", nzb_b), ("/c.nzb", nzb_c)]).await;

    let path = std::env::temp_dir().join(format!(
        "infinidysk-failover-chain-{}.sqlite",
        ItemId::new()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, _preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;

    let file_a = infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p");
    let cand_a = candidate(
        "Release A 2026 1080p",
        &format!("http://{indexer}/a.nzb"),
        i64::try_from(data_a.len()).unwrap(),
    );
    let cand_b = candidate(
        "Release B 2026 1080p",
        &format!("http://{indexer}/b.nzb"),
        i64::try_from(data_b.len()).unwrap(),
    );
    let cand_c = candidate(
        "Release C 2026 1080p",
        &format!("http://{indexer}/c.nzb"),
        i64::try_from(data_c.len()).unwrap(),
    );
    let tokens = play.search.service.cache().add_group(
        vec![cand_a, cand_b, cand_c],
        "movie",
        "tok",
        "tt0000001",
        Timestamp::now(),
    );

    // Open A as a direct stream, exactly like `stream_direct` does.
    let meta_a = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_a, data_a.len()),
        proof: None,
    });
    let handle = vfs
        .open_adhoc(
            &Arc::new(meta_a.clone()),
            "a.mkv",
            Origin {
                delivery: Delivery::WebDav,
                client: "test".into(),
                player: None,
            },
            None,
            None,
        )
        .unwrap();
    let session = handle.session().unwrap().clone();
    let item = session.item;
    failover.track(
        item,
        failover::DirectLink {
            content_group_key: "movie:tt0000001".to_owned(),
            file_name: file_a.clone(),
            nzb_url: format!("http://{indexer}/a.nzb"),
            click_id: "click".to_owned(),
            content_type: "movie".to_owned(),
            requested_title: "<release-name>".to_owned(),
            profile_token: "tok".to_owned(),
            nzb_token: tokens[0].clone(),
            direct: true,
        },
    );
    let mut swapped = vfs.failover_inbox(item);

    // First stall swaps to candidate 2 (B).
    failover.stall(item);
    let first = next_swap(&mut swapped, Duration::from_secs(15))
        .await
        .expect("the first stall did not swap");
    // Second stall on the same stream swaps again to candidate 3 (C) (#382).
    failover.stall(item);
    let second = next_swap(&mut swapped, Duration::from_secs(15))
        .await
        .expect("the second stall did not swap again");
    assert_ne!(first, second, "the chain must advance to a new release");
    // The `tried` chain is exhausted: a further stall finds no candidate and swaps nothing.
    failover.stall(item);
    let extra = tokio::time::timeout(Duration::from_secs(2), swapped.changed()).await;
    assert!(
        extra.is_err(),
        "a third swap must not happen: tried is exhausted"
    );

    // Neither swap queued or imported anything: a direct stream swaps to an adhoc release
    // held in memory, so the hops show up nowhere in the library (#660).
    assert_eq!(
        db.history().await.unwrap().len(),
        0,
        "a direct swap must not create a history row"
    );
    assert_eq!(
        db.queue().await.unwrap().len(),
        0,
        "a direct swap must not create a queue row"
    );
    // Each swap served the click that opened the stream from another release; the
    // watchdog trail records both hops under that click (#388).
    let streamed = infinidysk_db::watchdog::WatchdogOutcome::Streamed.as_i16();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let rows = db.watchdog_list(50).await.unwrap();
            let hops = rows
                .iter()
                .filter(|row| row.result == streamed && row.click_id == "click")
                .count();
            if hops >= 2 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both swaps left a watchdog row for the click");
}

/// The per-session stall watch lives as long as the session, not as long as the play
/// budget: a stream that plays for a minute is still watched after its 2 s resolution
/// budget ran out (#526), and the watch ends once the session closes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stall_watch_outlives_the_play_budget_and_ends_with_the_session() {
    let data_a: Vec<u8> = (0..2 * ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let arts_a = post("w", "rel-w", &data_a, ARTICLE);
    let server = LoopbackServer::start(arts_a.clone()).await.unwrap();
    let nzb_a = nzb_xml(&arts_a, data_a.len(), "a.mkv");
    let indexer = nzb_server(&[("/a.nzb", nzb_a)]).await;

    let path = std::env::temp_dir().join(format!(
        "infinidysk-failover-watch-{}.sqlite",
        ItemId::new()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, _preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "Release W 2026 1080p",
            &format!("http://{indexer}/a.nzb"),
            i64::try_from(data_a.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt0000002",
        Timestamp::now(),
    );

    let meta_a = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_a, data_a.len()),
        proof: None,
    });
    let handle = vfs
        .open_adhoc(
            &Arc::new(meta_a.clone()),
            "a.mkv",
            Origin {
                delivery: Delivery::Play,
                client: "test".into(),
                player: None,
            },
            None,
            None,
        )
        .unwrap();
    let session = handle.session().unwrap().clone();
    let item = session.item;
    failover.track(
        item,
        failover::DirectLink {
            content_group_key: "movie:tt0000002".to_owned(),
            file_name: infinidysk_forkapi::search::to_nzb_file_name("Release W 2026 1080p"),
            nzb_url: format!("http://{indexer}/a.nzb"),
            click_id: "click".to_owned(),
            content_type: "movie".to_owned(),
            requested_title: "<release-name>".to_owned(),
            profile_token: "tok".to_owned(),
            nzb_token: tokens[0].clone(),
            direct: true,
        },
    );
    // One task per session does the stall watch and the head-only abandonment marking
    // (#727); it sleeps on the session's events, so nothing here is a timer.
    let watch = failover.watch(
        Arc::clone(&session),
        item,
        Some(Duration::from_secs(60)),
        Some((format!("http://{indexer}/a.nzb"), 1_000)),
    );
    // Nothing reads the handle and nothing reaps it. The watch keeps sleeping far past the
    // 2 s play budget it used to end at.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !watch.is_finished(),
        "the watch ended with the play budget instead of with the session"
    );

    // Closing the session is the event the watch ends on, well inside the old 250 ms poll
    // plus slack.
    drop(handle);
    tokio::time::timeout(Duration::from_secs(1), watch)
        .await
        .expect("the watch did not end with its session")
        .unwrap();
}

/// Waits for the next swap delivered on `swapped` and returns its target item.
async fn next_swap(
    swapped: &mut tokio::sync::watch::Receiver<Option<ItemId>>,
    within: Duration,
) -> Option<ItemId> {
    tokio::time::timeout(within, async {
        loop {
            if swapped.changed().await.is_err() {
                return None;
            }
            if let Some(target) = *swapped.borrow_and_update() {
                return Some(target);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// What a direct play of release A left behind after a stall swapped its stream to B, a
/// different encode (#742).
struct Swapped {
    /// The providers stay up as long as the test runs.
    _server: LoopbackServer,
    app: Router,
    uri: String,
    etag_a: String,
    etag_b: String,
    /// Where A's reader stood when the swap happened.
    position: usize,
    data_b: Vec<u8>,
    /// B's cluster that starts at or before the time of `position` in A.
    resume_at: usize,
}

struct Reply {
    code: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

async fn get(app: &Router, uri: &str, headers: &[(&str, &str)]) -> Reply {
    let mut req = Request::builder().method("GET").uri(uri);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (code, headers) = (res.status(), res.headers().clone());
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        code,
        headers,
        body,
    }
}

fn etag(reply: &Reply) -> String {
    reply
        .headers
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

/// Plays A through the play route (which pins the token to it), reads into its second
/// cluster on a handle of the same stream, and lets a stall swap that stream to B: another
/// length, other cluster boundaries. Returns once the token streams B.
async fn swapped_stream(name: &str) -> Swapped {
    swapped_stream_with(name, false, false).await
}

/// As [`swapped_stream`]. With `same_claim`, B is a shorter encode of the same article
/// count whose NZB claims A's length: only the measured geometry tells the two lengths
/// apart (#946). With `padded_b`, B's NZB claims the encoded article sizes, not the decoded
/// ones, and a provider quorum measured the real geometry: the layout its NZB claims is
/// not the layout the bytes have (#947).
#[allow(clippy::too_many_lines)] // One scenario: the two encodes, the stream, the stall.
async fn swapped_stream_with(name: &str, same_claim: bool, padded_b: bool) -> Swapped {
    // A: four clusters of 20 000 bytes at 0, 4, 8 and 12 s. B: six of 30 000 at 0, 3, 6, 9,
    // 12 and 15 s; or, with `same_claim`, four of 19 000 at 0, 3, 6 and 9 s.
    let (data_a, _) = mkv_with_cues(&[
        (0, 20_000),
        (4_000, 20_000),
        (8_000, 20_000),
        (12_000, 20_000),
    ]);
    let (data_b, points_b) = if same_claim {
        mkv_with_cues(&[
            (0, 19_000),
            (3_000, 19_000),
            (6_000, 19_000),
            (9_000, 19_000),
        ])
    } else {
        mkv_with_cues(&[
            (0, 30_000),
            (3_000, 30_000),
            (6_000, 30_000),
            (9_000, 30_000),
            (12_000, 30_000),
            (15_000, 30_000),
        ])
    };
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    let server = LoopbackServer::start(arts_a.iter().chain(&arts_b).cloned())
        .await
        .unwrap();
    let claim_b = if same_claim {
        assert_eq!(arts_a.len(), arts_b.len(), "one article count");
        assert!(data_b.len() < data_a.len());
        data_a.len()
    } else {
        data_b.len()
    };
    let nzb_a = nzb_xml_exact(&arts_a, data_a.len(), "a.mkv");
    let nzb_b = if padded_b {
        nzb_xml(&arts_b, claim_b, "b.mkv")
    } else {
        nzb_xml_exact(&arts_b, claim_b, "b.mkv")
    };
    let key =
        |xml: &[u8]| nzb::parse(&nzb::decompress(xml).unwrap()).unwrap().files[0].content_hash();
    let (key_a, key_b) = (key(&nzb_a), key(&nzb_b));
    let indexer = nzb_server(&[("/a.nzb", nzb_a), ("/b.nzb", nzb_b)]).await;
    let path = std::env::temp_dir().join(format!(
        "infinidysk-failover-{name}-{}.sqlite",
        ItemId::new()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let (play, vfs, failover, _queue, _preflight) =
        build(db.clone(), client(&server), format!("http://{indexer}")).await;
    if same_claim || padded_b {
        // The providers' quorum measured the files: what the NZBs claim is not the length
        // the bytes have.
        for (key, segments, size) in [
            (&key_a, arts_a.len(), data_a.len()),
            (&key_b, arts_b.len(), data_b.len()),
        ]
        .into_iter()
        .filter(|(key, ..)| same_claim || *key == &key_b)
        {
            vfs.geometry().store(
                key,
                HealedGeometry {
                    part_len: ARTICLE as u64,
                    file_size: size as u64,
                    segments,
                },
            );
        }
    }
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "Release A 2026 1080p",
                &format!("http://{indexer}/a.nzb"),
                i64::try_from(data_a.len()).unwrap(),
            ),
            candidate(
                "Release B 2026 1080p",
                &format!("http://{indexer}/b.nzb"),
                i64::try_from(claim_b).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt0000742",
        Timestamp::now(),
    );
    let app = play::router(Arc::clone(&play));
    let uri = format!("/api/search/tok/play/{}.mkv", tokens[0]);

    // The first request pins the token to A.
    let first = get(&app, &uri, &[("range", "bytes=0-0")]).await;
    assert_eq!(first.code, StatusCode::PARTIAL_CONTENT);
    let etag_a = etag(&first);

    // A second stream of A, read into its second cluster, is the one the stall swaps.
    let meta_a = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_a, data_a.len()),
        proof: None,
    });
    let mut handle = vfs
        .open_adhoc(
            &Arc::new(meta_a),
            "a.mkv",
            Origin {
                delivery: Delivery::Play,
                client: "test".into(),
                player: None,
            },
            same_claim.then_some(key_a.as_str()),
            None,
        )
        .unwrap();
    let item = handle.session().unwrap().item;
    failover.track(
        item,
        failover::DirectLink {
            content_group_key: "movie:tt0000742".to_owned(),
            file_name: infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p"),
            nzb_url: format!("http://{indexer}/a.nzb"),
            click_id: "click".to_owned(),
            content_type: "movie".to_owned(),
            requested_title: "<release-name>".to_owned(),
            profile_token: "tok".to_owned(),
            nzb_token: tokens[0].clone(),
            direct: true,
        },
    );
    let position = 2 * ARTICLE;
    let mut read = vec![0; position];
    handle.read_exact(&mut read).await.unwrap();
    assert_eq!(read, data_a[..position]);

    let mut swapped = vfs.failover_inbox(item);
    failover.observe(item, &[1, 2, 3, 4], &[]);
    assert!(
        next_swap(&mut swapped, Duration::from_secs(15))
            .await
            .is_some(),
        "the fallback release was not committed in time"
    );
    // B has another length: this response ends.
    let mut rest = Vec::new();
    assert!(handle.read_to_end(&mut rest).await.is_err());

    // The swap moves the pin onto B once its seek indexes are built.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let etag_b = loop {
        let probe = get(&app, &uri, &[("range", "bytes=0-0")]).await;
        if etag(&probe) != etag_a {
            break etag(&probe);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the token was not moved to B"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    // The position is in A's second cluster (4 to 8 s), about 6.5 s: B's cluster at 6 s.
    let resume_at = usize::try_from(points_b[2].1).unwrap();
    Swapped {
        _server: server,
        app,
        uri,
        etag_a,
        etag_b,
        position,
        data_b,
        resume_at,
    }
}

/// A player that reconnects after the swap ended its response, with the `ETag` of the
/// release it read, continues at the same scene of B instead of the head (#742).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_after_a_swap_to_another_encode_continues_at_the_same_time() {
    let s = swapped_stream("resume-etag").await;
    let range = format!("bytes={}-", s.position);
    let reply = get(
        &s.app,
        &s.uri,
        &[("range", &range), ("if-range", &s.etag_a)],
    )
    .await;
    assert_eq!(
        reply.code,
        StatusCode::PARTIAL_CONTENT,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!(etag(&reply), s.etag_b);
    let total = s.data_b.len();
    assert_eq!(
        reply.headers.get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes {}-{}/{total}", s.resume_at, total - 1)
    );
    assert_eq!(reply.body, s.data_b[s.resume_at..]);

    // Without a range the client asked for the whole entity: B from its head, as before.
    let whole = get(&s.app, &s.uri, &[("if-range", &s.etag_a)]).await;
    assert_eq!(whole.code, StatusCode::OK);
    assert_eq!(whole.body, s.data_b);
}

/// Two encodes whose NZBs claim one length but whose files have two: the swap ends the
/// response, and the reconnect still continues at the same time, because the resume
/// decision compares the measured lengths, not the claimed ones (#946).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_after_a_swap_between_equal_claims_still_maps_the_position() {
    let s = swapped_stream_with("resume-claim", true, false).await;
    let range = format!("bytes={}-", s.position);
    let reply = get(
        &s.app,
        &s.uri,
        &[("range", &range), ("if-range", &s.etag_a)],
    )
    .await;
    assert_eq!(
        reply.code,
        StatusCode::PARTIAL_CONTENT,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!(etag(&reply), s.etag_b);
    let total = s.data_b.len();
    assert_eq!(
        reply.headers.get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes {}-{}/{total}", s.resume_at, total - 1)
    );
    assert!(reply.body == s.data_b[s.resume_at..]);
}

/// The seek index of the new release is read the way the playback reads it: a release
/// whose NZB claims encoded article sizes, with the real geometry in the geometry cache,
/// still gets its index, so the reconnect continues at the same time (#947).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_resume_index_is_built_on_the_healed_geometry() {
    let s = swapped_stream_with("resume-healed", false, true).await;
    let range = format!("bytes={}-", s.position);
    let reply = get(
        &s.app,
        &s.uri,
        &[("range", &range), ("if-range", &s.etag_a)],
    )
    .await;
    assert_eq!(
        reply.code,
        StatusCode::PARTIAL_CONTENT,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!(etag(&reply), s.etag_b);
    assert!(
        reply.body == s.data_b[s.resume_at..],
        "the mapped offset is the one the player is served"
    );
}

/// A reconnect without validator at the byte the ended response stopped is taken for its
/// continuation once; the next request is a seek into B (#742).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_without_validator_at_the_stop_continues_once() {
    let s = swapped_stream("resume-plain").await;
    let range = format!("bytes={}-", s.position);
    let reply = get(&s.app, &s.uri, &[("range", &range)]).await;
    assert_eq!(reply.code, StatusCode::PARTIAL_CONTENT);
    assert_eq!(reply.body, s.data_b[s.resume_at..]);
    let again = get(&s.app, &s.uri, &[("range", &range)]).await;
    assert_eq!(again.body, s.data_b[s.position..]);
}

// --- Stall failover: marks, recovery and retries ---

fn marked_data(seed: usize, articles: usize) -> Vec<u8> {
    let mut data: Vec<u8> = (0..articles * ARTICLE)
        .map(|i| u8::try_from(i % 241 + seed).unwrap())
        .collect();
    data[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    data
}

/// Serves each NZB after its own delay and records what was asked for.
async fn delayed_nzb_server(
    bodies: Vec<(String, Vec<u8>, Duration)>,
) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    let bodies = Arc::new(bodies);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (bodies, seen) = (Arc::clone(&bodies), Arc::clone(&seen));
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let target = String::from_utf8_lossy(&request)
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                seen.lock().unwrap().push(target.clone());
                let (status, body) = match bodies.iter().find(|(p, ..)| *p == target) {
                    Some((_, body, delay)) => {
                        tokio::time::sleep(*delay).await;
                        ("200 OK", body.clone())
                    }
                    None => ("404 Not Found", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\ncontent-type: application/x-nzb\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    (addr, log)
}

/// A release A that streams, and optionally a backup titled `title_b`.
struct Pair {
    play: Arc<Play>,
    vfs: Arc<Vfs>,
    failover: Arc<failover::Failover>,
    tokens: Vec<String>,
    addr: SocketAddr,
    asked: Arc<Mutex<Vec<String>>>,
    articles: Vec<Article>,
    data: Vec<u8>,
    _server: LoopbackServer,
}

impl Pair {
    /// `b` is the backup's title, its article count and, when its NZB exists, how long the
    /// indexer takes to deliver it.
    async fn new(
        b: Option<(&str, usize, Option<Duration>)>,
        prepare: impl Fn(&LoopbackServer, &[Article]),
    ) -> Self {
        Self::build(b, prepare, "", None).await
    }

    /// [`Pair::new`] with more `indexer` settings and, when `broken` is set, a release
    /// ranked before the backup whose NZB takes that long to arrive and is unreadable.
    async fn build(
        b: Option<(&str, usize, Option<Duration>)>,
        prepare: impl Fn(&LoopbackServer, &[Article]),
        indexer: &str,
        broken: Option<Duration>,
    ) -> Self {
        let data = marked_data(1, 40);
        let data_b = marked_data(5, b.map_or(1, |(_, n, _)| n));
        let articles = post("a", "rel-a", &data, ARTICLE);
        let articles_b = post("b", "rel-b", &data_b, ARTICLE);
        let server = LoopbackServer::start(articles.iter().chain(&articles_b).cloned())
            .await
            .unwrap();
        prepare(&server, &articles);
        let mut routes = vec![(
            "/a.nzb".to_owned(),
            nzb_xml_exact(&articles, data.len(), "a.mkv"),
            Duration::ZERO,
        )];
        if let Some((_, _, Some(delay))) = b {
            let nzb = nzb_xml_exact(&articles_b, data_b.len(), "b.mkv");
            routes.push(("/b.nzb".to_owned(), nzb, delay));
        }
        if let Some(delay) = broken {
            routes.push(("/broken.nzb".to_owned(), b"no NZB".to_vec(), delay));
        }
        let (addr, asked) = delayed_nzb_server(routes).await;
        let path = std::env::temp_dir().join(format!(
            "infinidysk-failover-stall-{}.sqlite",
            ItemId::new()
        ));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        let (play, vfs, failover, _queue, _preflight) =
            build_with(db, client(&server), format!("http://{addr}"), indexer).await;
        let mut releases = vec![candidate(
            "Release A 2026 1080p",
            &format!("http://{addr}/a.nzb"),
            i64::try_from(data.len()).unwrap(),
        )];
        if broken.is_some() {
            releases.push(candidate(
                "Release X 2026 1080p",
                &format!("http://{addr}/broken.nzb"),
                i64::try_from(data.len()).unwrap(),
            ));
        }
        if let Some((title, ..)) = b {
            releases.push(candidate(
                title,
                &format!("http://{addr}/b.nzb"),
                i64::try_from(data_b.len()).unwrap(),
            ));
        }
        let tokens = play.search.service.cache().add_group(
            releases,
            "movie",
            "tok",
            "tt0000001",
            Timestamp::now(),
        );
        Self {
            play,
            vfs,
            failover,
            tokens,
            addr,
            asked,
            articles,
            data,
            _server: server,
        }
    }

    /// Opens A as a direct stream, the way `stream_direct` does.
    fn open(&self) -> (infinidysk_vfs::Handle, ItemId) {
        let meta = FileMeta::Nzb(NzbFile {
            segments: segments(&self.articles, self.data.len()),
            proof: None,
        });
        let origin = Origin {
            delivery: Delivery::Play,
            client: "test".into(),
            player: None,
        };
        let handle = self
            .vfs
            .open_adhoc(&Arc::new(meta), "a.mkv", origin, None, None)
            .unwrap();
        let item = handle.session().unwrap().item;
        self.failover.track(
            item,
            failover::DirectLink {
                content_group_key: "movie:tt0000001".into(),
                file_name: infinidysk_forkapi::search::to_nzb_file_name("Release A 2026 1080p"),
                nzb_url: format!("http://{}/a.nzb", self.addr),
                click_id: "click".into(),
                content_type: "movie".into(),
                requested_title: "<release-name>".into(),
                profile_token: "tok".into(),
                nzb_token: self.tokens[0].clone(),
                direct: true,
            },
        );
        (handle, item)
    }

    fn backup_fetches(&self) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|target| *target == "/b.nzb")
            .count()
    }
}

/// The same release title on another indexer is another posting of the same size: it can
/// take the stalled stream over, so a stall does not rule it out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stall_swaps_to_a_same_named_posting() {
    let pair = Pair::new(
        Some(("Release A 2026 1080p", 40, Some(Duration::ZERO))),
        |_, _| {},
    )
    .await;
    let (_handle, item) = pair.open();
    let mut inbox = pair.vfs.failover_inbox(item);
    pair.failover.stall(item);
    assert!(
        next_swap(&mut inbox, Duration::from_secs(10))
            .await
            .is_some()
    );
}

/// Stall marks are advisory and off by default, so one stall does not bar the only release
/// of a title from the next click.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_stall_does_not_bar_the_release_from_the_next_click() {
    let pair = Pair::new(None, |_, _| {}).await;
    let app = play::router(Arc::clone(&pair.play));
    {
        let (_handle, item) = pair.open();
        pair.failover.stall(item);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let fresh = pair.play.search.service.cache().add_group(
        vec![candidate(
            "Release A 2026 1080p",
            &format!("http://{}/a.nzb", pair.addr),
            i64::try_from(pair.data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt0000001",
        Timestamp::now(),
    );
    let reply = get(&app, &format!("/api/search/tok/play/{}.mkv", fresh[0]), &[]).await;
    assert_eq!(reply.code, StatusCode::OK);
}

/// The stream hangs, the backup takes a while to resolve and the stream plays on before it
/// is ready: the swap is dropped, and the response is not cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_recovered_from_a_stall_keeps_its_release() {
    let pair = Pair::new(
        Some(("Release B 2026 1080p", 30, Some(Duration::from_secs(6)))),
        |server, articles| {
            server.stall_article(&articles[4].message_id, 1000, Duration::from_secs(4));
        },
    )
    .await;
    let (mut handle, item) = pair.open();
    let session = handle.session().unwrap().clone();
    pair.failover
        .watch(session, item, Some(Duration::from_secs(2)), None);
    let mut article = vec![0; ARTICLE];
    for (n, want) in pair.data.chunks(ARTICLE).enumerate() {
        handle
            .read_exact(&mut article)
            .await
            .unwrap_or_else(|error| panic!("cut at article {n}: {error}"));
        assert_eq!(article, want);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(pair.backup_fetches() > 0, "the stall started a failover");
}

/// A failover that found nothing does not give up on the stream for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failover_that_found_no_release_is_tried_again_later() {
    // The backup is listed, but its NZB cannot be fetched.
    let pair = Pair::new(Some(("Release B 2026 1080p", 40, None)), |_, _| {}).await;
    pair.failover.set_retry_backoff(Duration::from_millis(100));
    let (_handle, item) = pair.open();
    for _ in 0..3 {
        pair.failover.stall(item);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(pair.backup_fetches() > 1, "{}", pair.backup_fetches());
}

/// A release Warden lists as dead is not worth a swap, as a click would not try it either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failover_skips_a_release_warden_lists_as_dead() {
    let mut pair = Pair::new(
        Some(("Release B 2026 1080p", 40, Some(Duration::ZERO))),
        |_, _| {},
    )
    .await;
    let size = i64::try_from(pair.data.len()).unwrap();
    let release = |name: &str, title: &str| {
        candidate(title, &format!("http://{}/{name}.nzb", pair.addr), size)
    };
    let mut dead = release("b", "Release B 2026 1080p");
    dead.poster = Some("poster@example".to_owned());
    dead.usenet_date = Some("2026-01-02T03:04:05Z".parse().unwrap());
    let fingerprint = infinidysk_profiles::preferred::warden_fingerprint(
        dead.size,
        dead.poster.as_deref(),
        dead.usenet_date,
    );
    infinidysk_forkapi::ForkContext::warden(pair.play.ctx.as_ref())
        .unwrap()
        .mark_dead(fingerprint.as_deref())
        .await;
    pair.tokens = pair.play.search.service.cache().add_group(
        vec![release("a", "Release A 2026 1080p"), dead],
        "movie",
        "tok",
        "tt0000001",
        Timestamp::now(),
    );
    let (_handle, item) = pair.open();
    let mut inbox = pair.vfs.failover_inbox(item);
    pair.failover.stall(item);
    assert!(
        next_swap(&mut inbox, Duration::from_secs(3))
            .await
            .is_none()
    );
    assert_eq!(pair.backup_fetches(), 0);
}

/// Starts a direct play of release A and keeps its response open, as a player does.
async fn playing(pair: &Pair, method: &str, range: Option<&str>) -> axum::response::Response {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/search/tok/play/{}.mkv", pair.tokens[0]));
    if let Some(range) = range {
        request = request.header("range", range);
    }
    let response = play::router(Arc::clone(&pair.play))
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    response
}

/// While a release plays, the next one is resolved in the background, so a later stall
/// swaps to it without asking the indexer again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_backup_of_a_running_stream_is_prepared() {
    let pair = Pair::new(
        Some(("Release B 2026 1080p", 40, Some(Duration::ZERO))),
        |_, _| {},
    )
    .await;
    pair.play
        .set_fallback_preparation(Duration::from_millis(100), 0);
    let _response = playing(&pair, "GET", None).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(pair.backup_fetches(), 1);
    let item = pair.vfs.sessions().list()[0].item;
    let mut inbox = pair.vfs.failover_inbox(item);
    pair.failover.stall(item);
    assert!(
        next_swap(&mut inbox, Duration::from_secs(3))
            .await
            .is_some()
    );
    assert_eq!(pair.backup_fetches(), 1);
}

/// Only a release that is being played is worth a backup: not a `HEAD`, not a player's
/// short read in the middle of the file and not a short release.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_probe_or_a_short_release_prepares_no_backup() {
    for (method, range, min_bytes) in [
        ("HEAD", None, 0),
        ("GET", Some("bytes=1000-2000"), 0),
        ("GET", None, u64::MAX),
    ] {
        let pair = Pair::new(
            Some(("Release B 2026 1080p", 40, Some(Duration::ZERO))),
            |_, _| {},
        )
        .await;
        pair.play
            .set_fallback_preparation(Duration::from_millis(100), min_bytes);
        let _response = playing(&pair, method, range).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(pair.backup_fetches(), 0, "{method} {range:?} {min_bytes}");
    }
}

/// Preparing a backup counts against the indexer's download limit like any fetch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_backup_is_prepared_past_the_download_limit() {
    let pair = Pair::build(
        Some(("Release B 2026 1080p", 40, Some(Duration::ZERO))),
        |_, _| {},
        r#","downloadLimit":1"#,
        None,
    )
    .await;
    pair.play
        .set_fallback_preparation(Duration::from_millis(100), 0);
    let _response = playing(&pair, "GET", None).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(pair.backup_fetches(), 0);
}

/// A swap checks the next two releases at once, so a slow one that turns out unusable
/// does not delay the one after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_does_not_wait_for_one_release_after_the_other() {
    let slow = Duration::from_secs(2);
    let pair = Pair::build(
        Some(("Release B 2026 1080p", 40, Some(slow))),
        |_, _| {},
        "",
        Some(slow),
    )
    .await;
    let (_handle, item) = pair.open();
    let mut inbox = pair.vfs.failover_inbox(item);
    let stalled = std::time::Instant::now();
    pair.failover.stall(item);
    assert!(
        next_swap(&mut inbox, Duration::from_secs(8))
            .await
            .is_some()
    );
    assert!(
        stalled.elapsed() < Duration::from_millis(3500),
        "{:?}",
        stalled.elapsed()
    );
}

/// #1257: a file an Arr imported has no play link. With library failover on, another
/// release of the same size is searched and takes over in the open handle; a release of
/// another size is left alone.
#[tokio::test]
async fn a_library_file_swaps_to_a_searched_release_of_the_same_size() {
    // Per hour, the other release's length, whether it starts like the file, and the outcome.
    for (per_hour, other_len, same_start, swaps) in [
        ("5", 5, true, true),
        ("5", 6, true, false),
        ("0", 5, true, false),
        ("5", 5, false, false),
    ] {
        let data = |seed: usize, articles: usize| {
            let mut data: Vec<u8> = (0..articles * ARTICLE)
                .map(|i| u8::try_from((i + seed) % 250 + 1).unwrap())
                .collect();
            data[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
            data
        };
        let (data_a, mut data_b) = (data(0, 5), data(7, other_len));
        if same_start {
            data_b[..ARTICLE].copy_from_slice(&data_a[..ARTICLE]);
        }
        let arts_a = post("a", "rel-a", &data_a, ARTICLE);
        let arts_b = post("b", "rel-b", &data_b, ARTICLE);
        let server = LoopbackServer::start([arts_a[0].clone()].into_iter().chain(arts_b.clone()))
            .await
            .unwrap();
        let nzb_b = nzb_xml_exact(&arts_b, data_b.len(), "b.mkv");
        // The address the releases are listed with is known once the server listens.
        let hoster = nzb_server(&[("/b.nzb", nzb_b)]).await;
        let rss = format!(
            r#"<?xml version="1.0"?><rss version="2.0"><channel><item><title>Title.2024.1080p.WEB-b</title><link>http://{hoster}/b.nzb</link><enclosure url="http://{hoster}/b.nzb" length="{}"/></item></channel></rss>"#,
            data_b.len()
        );
        let indexer = nzb_server(&[("/*", rss.into_bytes())]).await;
        let path = std::env::temp_dir().join(format!(
            "infinidysk-failover-library-{}.sqlite",
            ItemId::new()
        ));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        let (_play, vfs, failover, _queue, _preflight) = build_env(
            db.clone(),
            client(&server),
            format!("http://{indexer}"),
            "",
            &[("INFINIDYSK__PLAY__LIBRARY_FAILOVER_PER_HOUR", per_hour)],
        )
        .await;

        // An Arr import: a completed job without a content group.
        let name = "Title.2024.1080p.WEB-a";
        let nzb_a = nzb_xml_exact(&arts_a, data_a.len(), "a.mkv");
        let job = QueueEntry {
            id: JobId::new(),
            created_at: 1,
            file_name: format!("{name}.nzb"),
            job_name: name.into(),
            category: "movie".into(),
            priority: 0,
            post_processing: 0,
            nzb_blob: BlobId::new(),
            nzb_size: nzb_a.len() as u64,
            total_bytes: data_a.len() as u64,
            paused: true,
            retry_at: None,
            attempts: 0,
            stuck_count: 0,
            last_error: None,
            content_hash: None,
            indexer_name: None,
            content_group_key: None,
        };
        db.enqueue(&job, &nzb_a).await.unwrap();
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let cat = Item::child(&content, "movie", ItemKind::Directory).unwrap();
        let dir = Item::child(&cat, name, ItemKind::Directory).unwrap();
        let meta_blob = BlobId::new();
        let mut file = Item::child(&dir, "a.mkv", ItemKind::NzbFile).unwrap();
        file.nzb_blob = Some(job.nzb_blob);
        file.meta_blob = Some(meta_blob);
        file.size = Some(data_a.len() as u64);
        let meta = FileMeta::Nzb(NzbFile {
            segments: segments(&arts_a, data_a.len()),
            proof: None,
        });
        let encoded = blob::encode_meta(&meta).unwrap();
        let history = HistoryEntry {
            id: job.id,
            created_at: 2,
            file_name: job.file_name.clone(),
            job_name: name.into(),
            category: "movie".into(),
            status: JobStatus::Completed,
            total_bytes: data_a.len() as u64,
            download_seconds: 1,
            fail_message: None,
            download_dir: Some(dir.id),
            nzb_blob: Some(job.nzb_blob),
            storage: None,
            indexer_name: None,
            external_id: None,
        };
        assert!(
            db.finish_job(
                &history,
                &[cat.clone(), dir.clone(), file.clone()],
                &[(meta_blob, encoded.as_slice())],
                &[],
                &[],
            )
            .await
            .unwrap()
        );

        let node = vfs
            .lookup(&format!("/content/movie/{name}/a.mkv"))
            .await
            .unwrap()
            .unwrap();
        let origin = Origin {
            delivery: Delivery::WebDav,
            client: "test".into(),
            player: None,
        };
        let mut handle = vfs.open(&node, origin).await.unwrap().unwrap();
        let mut head = vec![0; ARTICLE];
        handle.read_exact(&mut head).await.unwrap();
        failover.observe(file.id, &[1, 2, 3, 4], &[]);

        let swapped = vfs.failover_inbox(file.id);
        let wait = Duration::from_secs(if swaps { 15 } else { 3 });
        let deadline = tokio::time::Instant::now() + wait;
        while !swapped.has_changed().unwrap_or(false) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let case = format!("per hour {per_hour}, other {other_len}, same start {same_start}");
        assert_eq!(swapped.has_changed().unwrap_or(false), swaps, "{case}");
        if swaps {
            let mut all = head.clone();
            handle.read_to_end(&mut all).await.unwrap();
            assert_eq!(&all[ARTICLE..], &data_b[ARTICLE..], "{case}");
        }
        // Nothing was queued for it.
        assert!(db.queue().await.unwrap().is_empty(), "{case}");
        assert_eq!(db.history().await.unwrap().len(), 1, "{case}");
    }
}
