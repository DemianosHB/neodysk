#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::Arc;
use std::time::Duration;

use infinidysk_nntp::{
    Account, Connections, Credentials, Downloads, Endpoint, Pool, PoolConfig, PoolConnectErrorKind,
    TlsMode, Usage,
};
use infinidysk_testkit::{Corpus, Impairment, LoopbackServer};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;

const ARTICLE_SIZE: usize = 16 * 1024;
const DOWNLOADS: usize = 64;

fn pool(server: &LoopbackServer, config: PoolConfig, downloads: &Arc<Downloads>) -> Arc<Pool> {
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    Arc::new(Pool::new(endpoint, config, Arc::clone(downloads)).unwrap())
}

fn authenticated_pool(
    server: &LoopbackServer,
    config: PoolConfig,
    downloads: &Arc<Downloads>,
) -> Arc<Pool> {
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        Some(Credentials {
            username: "reader".to_owned(),
            password: "secret".to_owned(),
        }),
        Duration::from_secs(5),
    )
    .unwrap();
    Arc::new(Pool::new(endpoint, config, Arc::clone(downloads)).unwrap())
}

async fn wait_open(server: &LoopbackServer, want: usize) {
    for _ in 0..100 {
        if server.open_connections() == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(server.open_connections(), want);
}

/// Fetches every article concurrently and checks each lands at its offset.
async fn fetch_all(pool: &Arc<Pool>, corpus: &Arc<Corpus>) {
    let mut tasks = JoinSet::new();
    for index in 0..corpus.articles.len() {
        let (pool, corpus) = (Arc::clone(pool), Arc::clone(corpus));
        tasks.spawn(async move {
            let body = pool.body(&corpus.articles[index].message_id).await.unwrap();
            let start = index * ARTICLE_SIZE;
            assert_eq!(body.offset, start as u64);
            assert_eq!(body.data, corpus.data[start..start + ARTICLE_SIZE]);
        });
    }
    while let Some(task) = tasks.join_next().await {
        task.unwrap();
    }
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the pool is used until the end.
async fn pool_stays_within_limits_and_survives_cancellation() {
    let corpus = Arc::new(Corpus::generate(1025, 48, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 3,
        pipeline_depth: 4,
        idle_timeout: Duration::from_millis(200),
        min_connections: 0,
    };
    let pool = pool(&server, config, &downloads);

    // Abandon requests at every stage; the connection must stay in sync.
    for wait in [0, 1, 2, 5] {
        let id = &corpus.articles[wait].message_id;
        let _ = tokio::time::timeout(Duration::from_micros(wait as u64 * 50), pool.body(id)).await;
    }
    fetch_all(&pool, &corpus).await;

    assert!(server.peak_connections() <= config.max_connections);
    assert_eq!(downloads.available_permits(), DOWNLOADS);
    tokio::time::sleep(config.idle_timeout * 3).await;
    assert_eq!(server.open_connections(), 0, "idle connections are closed");
    fetch_all(&pool, &corpus).await;
}

#[tokio::test]
async fn pool_retries_requests_lost_to_dropped_connections() {
    let corpus = Arc::new(Corpus::generate(1025, 24, ARTICLE_SIZE));
    let server = LoopbackServer::start_dropping(corpus.articles.clone(), 5)
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let pool = pool(&server, config, &downloads);

    fetch_all(&pool, &corpus).await;
    assert_eq!(downloads.available_permits(), DOWNLOADS);
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the pool is used until the end.
async fn pool_prewarms_up_to_its_limit_and_keeps_its_warm_floor() {
    let corpus = Arc::new(Corpus::generate(1025, 8, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 2,
        idle_timeout: Duration::from_millis(100),
        min_connections: 2,
    };
    let usage = Arc::new(Usage::default());
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap()
    .with_usage(Arc::clone(&usage));
    let pool = Arc::new(Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap());

    pool.prewarm(10).await;
    pool.prewarm(10).await;
    assert_eq!(server.open_connections(), 4);
    fetch_all(&pool, &corpus).await;
    assert_eq!(server.peak_connections(), 4);

    // Past several idle timeouts the floor stays open, silent, and still serves; the
    // connections above it said QUIT.
    tokio::time::sleep(config.idle_timeout * 5).await;
    assert_eq!(server.open_connections(), 2);
    assert_eq!(server.quit_commands(), 2);
    pool.stat(&corpus.articles[0].message_id).await.unwrap();
    assert!(matches!(
        pool.stat("missing@test").await,
        Err(infinidysk_nntp::Error::NotFound)
    ));

    // A used-up quota releases the floor.
    usage.set_cap(Some(1));
    tokio::time::sleep(config.idle_timeout * 3).await;
    assert_eq!(server.open_connections(), 0);
    assert_eq!(server.quit_commands(), 4);
}

#[tokio::test]
async fn a_warm_connection_the_provider_hangs_up_on_is_replaced_and_dropping_the_pool_quits() {
    let corpus = Arc::new(Corpus::generate(1025, 2, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(30),
        min_connections: 1,
    };
    let pool = pool(&server, config, &downloads);
    pool.prewarm(1).await;
    assert_eq!(server.open_connections(), 1);

    // Noticed right away, well before any idle timeout, so prewarm opens a new one.
    server.hang_up();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.open_connections(), 0);
    pool.prewarm(1).await;
    assert_eq!(server.open_connections(), 1);
    pool.stat(&corpus.articles[0].message_id).await.unwrap();
    assert_eq!(server.peak_connections(), 1);
    assert_eq!(server.quit_commands(), 0);

    drop(pool);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.quit_commands(), 1);
    assert_eq!(server.open_connections(), 0);
}

async fn scripted_pool(max: usize, idle_timeout: Duration) -> (Pool, TcpListener, Arc<Usage>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let usage = Arc::new(Usage::default());
    let endpoint = Endpoint::new(
        "127.0.0.1",
        listener.local_addr().unwrap().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(3),
    )
    .unwrap()
    .with_usage(Arc::clone(&usage));
    let config = PoolConfig {
        max_connections: max,
        min_connections: 0,
        pipeline_depth: 1,
        idle_timeout,
    };
    (
        Pool::new(endpoint, config, Downloads::new(2)).unwrap(),
        listener,
        usage,
    )
}

async fn greet(listener: &TcpListener) -> BufReader<TcpStream> {
    let (mut socket, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    socket.write_all(b"200 ready\r\n").await.unwrap();
    BufReader::new(socket)
}

async fn expect_command(socket: &mut BufReader<TcpStream>, expected: &str) {
    let mut line = String::new();
    timeout(Duration::from_secs(3), socket.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(line.trim_end(), expected);
}

async fn answer_stat(listener: &TcpListener) {
    let mut next = greet(listener).await;
    expect_command(&mut next, "STAT <a@test>").await;
    next.get_mut()
        .write_all(b"223 0 <a@test>\r\n")
        .await
        .unwrap();
}

#[tokio::test]
async fn retiring_socket_holds_its_only_slot_until_quit_finishes() {
    let (pool, listener, _) = scripted_pool(1, Duration::from_millis(20)).await;
    let ((), mut first) = tokio::join!(pool.prewarm(1), greet(&listener));
    expect_command(&mut first, "QUIT").await;
    let (stat, ()) = tokio::join!(pool.stat("a@test"), async {
        assert!(
            timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "a replacement connected before the provider answered QUIT"
        );
        first.get_mut().write_all(b"205 closing\r\n").await.unwrap();
        drop(first);
        answer_stat(&listener).await;
    });
    stat.unwrap();
}

#[tokio::test]
async fn partial_idle_notice_does_not_block_stat_on_a_spare_slot() {
    let (pool, listener, usage) = scripted_pool(2, Duration::from_secs(30)).await;
    let ((), mut first) = tokio::join!(pool.prewarm(1), greet(&listener));
    let before = usage.used();
    first.get_mut().write_all(b"400 idle").await.unwrap();
    timeout(Duration::from_secs(1), async {
        while usage.used() == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (stat, ()) = timeout(Duration::from_millis(250), async {
        tokio::join!(pool.stat("a@test"), answer_stat(&listener))
    })
    .await
    .expect("STAT must not wait for the rest of the 400 line");
    stat.unwrap();
}

#[tokio::test]
async fn pool_shares_live_connections_when_the_provider_refuses_more() {
    let corpus = Arc::new(Corpus::generate(1025, 48, ARTICLE_SIZE));
    let server = LoopbackServer::start_limited(corpus.articles.clone(), 2)
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 6,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let pool = pool(&server, config, &downloads);

    fetch_all(&pool, &corpus).await;
    assert_eq!(downloads.available_permits(), DOWNLOADS);
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the pool is used to the end.
async fn connects_that_never_reach_the_provider_do_not_shrink_the_pool() {
    let corpus = Arc::new(Corpus::generate(1025, 48, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(10),
        min_connections: 0,
    };
    let pool = pool(&server, config, &downloads);
    pool.prewarm(2).await;

    // New connects are refused at TCP; the two open connections carry every request.
    server.refuse().await;
    fetch_all(&pool, &corpus).await;
    assert_eq!(server.peak_connections(), 2);

    server.resume().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    fetch_all(&pool, &corpus).await;
    assert_eq!(
        server.peak_connections(),
        config.max_connections,
        "the pool opens its full limit once the backoff ends"
    );
}

#[tokio::test]
async fn connects_that_succeed_after_a_refusal_raise_the_limit_again() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    // Answers STAT, except that the first command on any connection drops it.
    async fn serve(stream: TcpStream, dropped: Arc<AtomicBool>) {
        let mut stream = BufReader::new(stream);
        stream.get_mut().write_all(b"200 ready\r\n").await.unwrap();
        let mut line = String::new();
        while stream.read_line(&mut line).await.unwrap_or(0) > 0 {
            if !dropped.swap(true, Ordering::SeqCst) {
                return;
            }
            stream
                .get_mut()
                .write_all(b"223 0 <a@test>\r\n")
                .await
                .unwrap();
            line.clear();
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let server = tokio::spawn({
        let (accepted, dropped) = (Arc::clone(&accepted), Arc::clone(&dropped));
        async move {
            let mut pending = Vec::new();
            for _ in 0..4 {
                pending.push(listener.accept().await.unwrap().0);
                accepted.fetch_add(1, Ordering::SeqCst);
            }
            // One is refused while the other three are still waiting for their greeting.
            let mut refused = pending.remove(0);
            refused
                .write_all(b"502 too many connections\r\n")
                .await
                .unwrap();
            let _ = refused.read(&mut [0]).await;
            for stream in pending {
                tokio::spawn(serve(stream, Arc::clone(&dropped)));
            }
            loop {
                let stream = listener.accept().await.unwrap().0;
                accepted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(stream, Arc::clone(&dropped)));
            }
        }
    });
    let endpoint = Endpoint::new(
        "127.0.0.1",
        port,
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(30),
        min_connections: 0,
    };
    let pool = Pool::new(endpoint, config, Downloads::new(DOWNLOADS)).unwrap();

    let wait = Duration::from_secs(3);
    tokio::time::timeout(wait, pool.prewarm(4)).await.unwrap();
    // One of the three connections drops; the request is retried on another.
    tokio::time::timeout(wait, pool.stat("a@test"))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(wait, pool.prewarm(3)).await.unwrap();
    server.abort();
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        5,
        "three connects succeeded, so the dropped one is replaced"
    );
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the pool is used to the end.
async fn cold_start_requests_wait_for_their_own_connection_rather_than_queue() {
    let corpus = Arc::new(Corpus::generate(1025, 2, ARTICLE_SIZE));
    let response = Duration::from_millis(300);
    let impairment = Impairment {
        handshake_delay: Duration::from_millis(50),
        response_delay: response,
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(corpus.articles.clone(), impairment)
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let pool = pool(&server, config, &downloads);

    // A stream's prewarm holds every slot while the first segments are requested.
    tokio::spawn({
        let pool = Arc::clone(&pool);
        async move { pool.prewarm(2).await }
    });
    tokio::time::sleep(Duration::from_millis(5)).await;
    let started = std::time::Instant::now();
    let (a, b) = tokio::join!(
        pool.body(&corpus.articles[0].message_id),
        pool.body(&corpus.articles[1].message_id),
    );
    a.unwrap();
    b.unwrap();
    assert!(
        started.elapsed() < response * 2,
        "one request queued behind the other: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_shared_global_cap_bounds_connections_across_pools() {
    let corpus = Arc::new(Corpus::generate(1025, 24, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let endpoint = || {
        Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap()
    };
    // Two providers, each allowed four connections on its own, share a global cap of three.
    let global = Connections::new(Some(3));
    let first = Arc::new(
        Pool::new(endpoint(), config, Arc::clone(&downloads))
            .unwrap()
            .with_connections(Arc::clone(&global)),
    );
    let second = Arc::new(
        Pool::new(endpoint(), config, Arc::clone(&downloads))
            .unwrap()
            .with_connections(Arc::clone(&global)),
    );

    let mut tasks = JoinSet::new();
    for pool in [&first, &second] {
        let (pool, corpus) = (Arc::clone(pool), Arc::clone(&corpus));
        tasks.spawn(async move { fetch_all(&pool, &corpus).await });
    }
    while let Some(task) = tasks.join_next().await {
        task.unwrap();
    }

    assert!(
        server.peak_connections() <= 3,
        "the global cap, not the per-pool limits, bounds the total: {}",
        server.peak_connections()
    );
    assert!(global.used() <= 3);
    assert_eq!(downloads.available_permits(), DOWNLOADS, "no permit leaked");

    // Lifting the cap live lets both pools use their own limits again.
    global.set_cap(None);
    let mut tasks = JoinSet::new();
    for pool in [&first, &second] {
        let (pool, corpus) = (Arc::clone(pool), Arc::clone(&corpus));
        tasks.spawn(async move { fetch_all(&pool, &corpus).await });
    }
    while let Some(task) = tasks.join_next().await {
        task.unwrap();
    }
    assert!(server.peak_connections() <= 8);
    first.abort();
    second.abort();
}

#[tokio::test]
async fn prewarm_report_exposes_partial_connection_limit_before_any_body() {
    let corpus = Arc::new(Corpus::generate(1025, 2, ARTICLE_SIZE));
    let server = LoopbackServer::start_limited(corpus.articles.clone(), 2)
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(30),
        min_connections: 4,
    };
    let pool = pool(&server, config, &downloads);

    let report = pool.prewarm_report(4).await;
    assert_eq!((report.requested, report.opened), (4, 2));
    assert_eq!(
        report.fatal_error.as_ref().map(|error| error.kind),
        Some(PoolConnectErrorKind::ConnectionLimit)
    );
    assert!(
        report
            .fatal_error
            .is_some_and(|error| error.message.contains("502"))
    );
    assert_eq!(server.body_commands(), 0);

    let shutdown = pool.shutdown(Duration::from_secs(1)).await;
    assert!(shutdown.clean, "{shutdown:?}");
    assert_eq!(
        (shutdown.closing, shutdown.closed, shutdown.remaining),
        (2, 2, 0)
    );
    assert_eq!(shutdown.quit.succeeded, 2);
    wait_open(&server, 0).await;
    assert_eq!(server.quit_commands(), 2);
}

#[tokio::test]
async fn prewarm_report_preserves_an_auth_rejection() {
    let corpus = Arc::new(Corpus::generate(1025, 1, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    server.refuse_logins(Some("481 Authentication failed"));
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(30),
        min_connections: 2,
    };
    let pool = authenticated_pool(&server, config, &downloads);

    let report = pool.prewarm_report(2).await;
    assert_eq!((report.requested, report.opened), (2, 0));
    assert_eq!(
        report.fatal_error.as_ref().map(|error| error.kind),
        Some(PoolConnectErrorKind::AuthRejected)
    );
    assert_eq!(server.body_commands(), 0);
    assert!(pool.shutdown(Duration::from_secs(1)).await.clean);
}

#[tokio::test]
async fn shutdown_drains_body_and_quits_before_the_next_authenticated_pool() {
    let corpus = Arc::new(Corpus::generate(1025, 2, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 1,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(30),
        min_connections: 1,
    };
    let pool = authenticated_pool(&server, config, &downloads);
    assert_eq!(pool.prewarm_report(1).await.opened, 1);
    let (arrived, release) = server.hold_article(&corpus.articles[0].message_id);
    let body = tokio::spawn({
        let pool = Arc::clone(&pool);
        let id = corpus.articles[0].message_id.clone();
        async move { pool.body(&id).await }
    });
    arrived.await.unwrap();

    let shutdown = tokio::spawn({
        let pool = Arc::clone(&pool);
        async move { pool.shutdown(Duration::from_secs(1)).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!shutdown.is_finished(), "the running BODY must drain first");
    release.send(()).unwrap();
    let report = shutdown.await.unwrap();
    assert!(report.clean, "{report:?}");
    assert_eq!((report.closing, report.closed, report.remaining), (1, 1, 0));
    assert_eq!(report.quit.succeeded, 1);
    body.await.unwrap().unwrap();
    wait_open(&server, 0).await;
    assert_eq!((server.logins(), server.quit_commands()), (1, 1));

    let next = authenticated_pool(&server, config, &downloads);
    assert_eq!(next.prewarm_report(1).await.opened, 1);
    assert_eq!((server.logins(), server.quit_commands()), (2, 1));
    assert!(next.shutdown(Duration::from_secs(1)).await.clean);
    wait_open(&server, 0).await;
}

#[tokio::test]
async fn shutdown_timeout_aborts_a_held_body_and_reports_the_skipped_quit() {
    let corpus = Arc::new(Corpus::generate(1025, 1, ARTICLE_SIZE));
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 1,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(30),
        min_connections: 1,
    };
    let pool = pool(&server, config, &downloads);
    assert_eq!(pool.prewarm_report(1).await.opened, 1);
    let (arrived, release) = server.hold_article(&corpus.articles[0].message_id);
    let body = tokio::spawn({
        let pool = Arc::clone(&pool);
        let id = corpus.articles[0].message_id.clone();
        async move { pool.body(&id).await }
    });
    arrived.await.unwrap();

    let report = pool.shutdown(Duration::from_millis(20)).await;
    assert!(!report.clean, "{report:?}");
    assert_eq!(report.remaining, 0);
    assert_eq!(report.quit.skipped, 1);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), body)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(server.quit_commands(), 0);
    release.send(()).unwrap();
    wait_open(&server, 0).await;
}

#[tokio::test]
async fn shutdown_cancels_an_external_connect_that_never_gets_a_greeting() {
    let corpus = Arc::new(Corpus::generate(1025, 1, ARTICLE_SIZE));
    let server =
        LoopbackServer::start_hanging(corpus.articles.clone(), 0, 0, Duration::from_secs(60))
            .await
            .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let config = PoolConfig {
        max_connections: 1,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(30),
        min_connections: 1,
    };
    let pool = pool(&server, config, &downloads);
    let dialing = tokio::spawn({
        let pool = Arc::clone(&pool);
        async move { pool.prewarm_report(1).await }
    });
    wait_open(&server, 1).await;

    let report = tokio::time::timeout(
        Duration::from_millis(500),
        pool.shutdown(Duration::from_millis(20)),
    )
    .await
    .unwrap();
    assert_eq!((report.closing, report.closed, report.remaining), (1, 1, 0));
    let prewarm = tokio::time::timeout(Duration::from_secs(1), dialing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((prewarm.requested, prewarm.opened), (1, 0));
    wait_open(&server, 0).await;
}

/// A pool of up to four connections on `account`.
fn account_pool(
    server: &LoopbackServer,
    account: &Arc<Account>,
    downloads: &Arc<Downloads>,
) -> Pool {
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(30),
        min_connections: 0,
    };
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    Pool::new(endpoint, config, Arc::clone(downloads))
        .unwrap()
        .with_account(Arc::clone(account))
}

#[tokio::test]
async fn pools_of_one_account_share_its_limit() {
    let corpus = Arc::new(Corpus::generate(1025, 40, ARTICLE_SIZE));
    // The provider refuses a fifth connection, so going over would show.
    let server = LoopbackServer::start_limited(corpus.articles.clone(), 4)
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let account = Account::new(4);
    let first = Arc::new(account_pool(&server, &account, &downloads));
    let second = Arc::new(account_pool(&server, &account, &downloads));
    first.prewarm(2).await;
    second.prewarm(4).await;
    assert_eq!(server.open_connections(), 4);

    tokio::join!(fetch_all(&first, &corpus), fetch_all(&second, &corpus));
    assert!(server.peak_connections() <= 4);
    assert!(first.connect_error().is_none() && second.connect_error().is_none());

    first.shutdown(Duration::from_secs(5)).await;
    second.shutdown(Duration::from_secs(5)).await;
    assert_eq!(account.used(), 0, "every slot came back");
}

#[tokio::test]
async fn an_idle_pool_makes_room_for_another_one_on_its_account() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start_limited(corpus.articles.clone(), 4)
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let account = Account::new(4);
    let idle = account_pool(&server, &account, &downloads);
    let wanted = account_pool(&server, &account, &downloads);
    idle.prewarm(4).await;
    assert_eq!(account.used(), 4);

    wanted.body(&corpus.articles[0].message_id).await.unwrap();
    // A login check outside the pools gets its slot the same way.
    let slot = tokio::time::timeout(Duration::from_secs(5), account.acquire())
        .await
        .expect("an idle connection closes for it");
    assert!(account.used() <= 4);
    drop(slot);
    idle.abort();
    wanted.abort();
}

#[tokio::test]
async fn a_busy_pool_gives_up_one_connection_for_another_one_on_its_account() {
    let corpus = Arc::new(Corpus::generate(1025, 60, ARTICLE_SIZE));
    let impairment = Impairment {
        handshake_delay: Duration::ZERO,
        response_delay: Duration::from_millis(20),
        bandwidth: None,
    };
    let server = LoopbackServer::start_limited_impaired(corpus.articles.clone(), 4, impairment)
        .await
        .unwrap();
    let downloads = Downloads::new(DOWNLOADS);
    let account = Account::new(4);
    let busy = Arc::new(account_pool(&server, &account, &downloads));
    let wanted = account_pool(&server, &account, &downloads);
    busy.prewarm(4).await;
    let load = tokio::spawn({
        let (busy, corpus) = (Arc::clone(&busy), Arc::clone(&corpus));
        async move { fetch_all(&busy, &corpus).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!load.is_finished());

    // Several requests at once ask for one connection, not for one each.
    let body = |index: usize| wanted.body(&corpus.articles[index].message_id);
    let (a, b, c, d) = tokio::join!(body(0), body(1), body(2), body(3));
    assert!(
        a.is_ok() && b.is_ok() && c.is_ok() && d.is_ok(),
        "the busy pool makes room"
    );
    assert_eq!(busy.lost_connections(), 0);
    load.await.expect("the busy pool still answers everything");
    assert!(server.peak_connections() <= 4);
    busy.abort();
    wanted.abort();
}

#[tokio::test]
async fn a_pool_shut_out_by_its_account_answers_at_once() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let account = Account::new(1);
    let _in_use = account.acquire().await;
    let pool = account_pool(&server, &account, &Downloads::new(DOWNLOADS));
    let body = pool.body(&corpus.articles[0].message_id);
    let result = tokio::time::timeout(Duration::from_secs(1), body).await;
    assert!(
        matches!(result, Ok(Err(infinidysk_nntp::Error::Unavailable))),
        "{result:?}"
    );
    assert_eq!(server.peak_connections(), 0);
}

#[tokio::test]
async fn a_lost_connection_keeps_its_slot_for_the_redial_hold() {
    const HOLD: Duration = Duration::from_millis(400);
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let pool =
        account_pool(&server, &Account::new(4), &Downloads::new(DOWNLOADS)).with_redial_hold(HOLD);
    pool.prewarm(4).await;
    assert_eq!(pool.lost_connections(), 0);
    let lost = std::time::Instant::now();
    server.hang_up();
    while pool.lost_connections() < 4 {
        assert!(lost.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    pool.prewarm(4).await;
    assert_eq!(server.open_connections(), 0, "no slot is free yet");

    // A request waits the hold out and then dials.
    pool.body(&corpus.articles[0].message_id).await.unwrap();
    assert!(lost.elapsed() >= HOLD);
    let report = pool.shutdown(Duration::from_secs(5)).await;
    assert!(report.clean);
    assert_eq!(pool.lost_connections(), 4, "a shutdown loses nothing");
}
