use std::num::NonZeroU64;

use bytes::Bytes;
use infinidysk_nntp::{
    Body, Connection, Downloads, Endpoint, PoolConfig, QUIT_MAX_BYTES, ReplyMeter,
    SETUP_ATTEMPT_MAX_BYTES, Silence, TlsMode, Usage,
};
use infinidysk_testkit::{Article as Posted, Corpus as Generated, Impairment, LoopbackServer};

use super::*;
use crate::provider_test::policy::Account;
use crate::provider_test::workload::{Article, Corpus};
use crate::provider_test::{Kind, Route};

fn posted(count: usize) -> Vec<Posted> {
    Generated::generate(1025, count, 32 * 1024).articles
}

fn corpus(articles: &[Posted]) -> Arc<Corpus> {
    Arc::new(
        Corpus::from_segments(articles.iter().map(|article| Article {
            id: article.message_id.clone(),
            bytes: u32::try_from(article.wire.len()).expect("a small test article"),
        }))
        .expect("test articles have a typical size"),
    )
}

fn account(usage: Arc<Usage>) -> Account {
    let provider = config::Provider {
        id: Uuid::from_u128(1),
        username: "user".to_owned(),
        hostname: "news.example.com".to_owned(),
        ..config::Provider::default()
    };
    Account::of(std::slice::from_ref(&provider), provider.id, move |_| {
        Arc::clone(&usage)
    })
    .expect("the target is saved")
}

fn ledger(budget: u64) -> Arc<Ledger> {
    Ledger::new(
        account(Arc::new(Usage::default())),
        NonZeroU64::new(budget).expect("a positive test budget"),
    )
    .expect("the account has quota room")
}

fn cursor(corpus: Arc<Corpus>) -> Cursor {
    Arc::new(Workload::new(corpus, 7)).cursor()
}

fn pool(server: &LoopbackServer, ledger: &Arc<Ledger>, depth: usize) -> Pool {
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .expect("a loopback endpoint")
    .with_usage(Arc::clone(ledger.meter()));
    Pool::new(
        endpoint,
        PoolConfig {
            max_connections: 1,
            pipeline_depth: depth,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        },
        Downloads::new(depth),
    )
    .expect("a dedicated test pool")
}

async fn setup_bytes(server: &LoopbackServer) -> u64 {
    let usage = Arc::new(Usage::default());
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .expect("a loopback endpoint")
    .with_usage(Arc::clone(&usage));
    let connection = Connection::connect(&endpoint)
        .await
        .expect("the loopback handshake succeeds");
    let bytes = usage.used();
    drop(connection);
    bytes
}

async fn open(pool: &Pool, ledger: &Arc<Ledger>, setup: u64) {
    let report = pool.prewarm_report(1).await;
    assert_eq!(report.opened, 1);
    assert_eq!(ledger.meter().used(), setup);
}

async fn measure_window_for_test(
    pool: &Pool,
    ledger: &Arc<Ledger>,
    cursor: &Cursor,
    depth: usize,
    warmup: Duration,
    measured: Duration,
    hard: Duration,
) -> Measurement {
    let shutdown = CancellationToken::new();
    let cancel = CancellationToken::new();
    let playback = CancellationToken::new();
    measure_window(
        pool,
        &pool.diagnostic_connection_ids().into(),
        depth,
        ledger,
        cursor,
        &shutdown,
        &cancel,
        &playback,
        warmup,
        measured,
        tokio::time::Instant::now() + hard,
        &mut |_, _| {},
    )
    .await
    .expect("the measurement runner itself does not fail")
}

fn provider(server: &LoopbackServer, connections: u16, depth: u8) -> config::Provider {
    config::Provider {
        id: Uuid::from_u128(1),
        hostname: "127.0.0.1".to_owned(),
        port: server.addr().port(),
        tls: false,
        max_connections: connections,
        pipeline_depth: depth,
        enabled: false,
        ..config::Provider::default()
    }
}

fn job(provider: &config::Provider) -> Arc<Mutex<Job>> {
    Arc::new(Mutex::new(Job {
        id: Uuid::now_v7(),
        kind: Kind::Speed,
        state: RunState::Running,
        route: Some(Route::Direct),
        budget_bytes: None,
        limit_mb_per_s: None,
        ignore_download_limit: false,
        providers: vec![crate::provider_test::run_for(provider)],
    }))
}

fn minimum_body(corpus: &Corpus) -> u64 {
    corpus
        .articles()
        .iter()
        .map(|article| Command::Body(article).reservation())
        .min()
        .expect("a nonempty test corpus")
}

async fn run_full(
    job: &Arc<Mutex<Job>>,
    provider: &config::Provider,
    ledger: &Arc<Ledger>,
    cursor: &Cursor,
    min_body: u64,
    cancel: &CancellationToken,
) -> Result<Verified, Problem> {
    let shutdown = CancellationToken::new();
    let playback = CancellationToken::new();
    // A dedicated pool stands in for the lent production pool. The test owns it and
    // closes it once the measurement ended, which the production caller never does.
    // Like a production endpoint it carries no job meter, so the tickets' reports are
    // the received count.
    let (wanted, depth, _) = policy::plan_shape(provider, Reserve::None);
    let endpoint = crate::app::endpoint(provider).expect("a loopback provider endpoint");
    let pool = Pool::new(
        endpoint,
        PoolConfig {
            max_connections: wanted,
            pipeline_depth: depth,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        },
        Downloads::new(wanted.saturating_mul(depth)),
    )
    .expect("a dedicated test pool");
    let result = measure(
        job,
        provider,
        Route::Direct,
        None,
        false,
        Reserve::None,
        ledger,
        cursor,
        min_body,
        7,
        &pool,
        &shutdown,
        cancel,
        &playback,
        Duration::from_millis(30),
        Duration::from_millis(80),
        Duration::from_secs(2),
    )
    .await;
    pool.shutdown(Duration::from_secs(10)).await;
    result
}

async fn wait_closed(server: &LoopbackServer) {
    for _ in 0..100 {
        if server.open_connections() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(server.open_connections(), 0);
}

#[test]
fn pipeline_floor_uses_the_actual_cohort_and_reports_the_shortfall() {
    let ledger = ledger(10_000_000);
    let _setup = ledger
        .admit_now(Command::Setup(8))
        .expect("the setup reserve fits");
    let article = Article {
        id: "a@example.com".to_owned(),
        bytes: 100_000,
    };
    let min_body = Command::Body(&article).reservation();
    check_pipeline_budget(1, 1, &ledger, min_body).expect("one opened connection fits");
    let problem = check_pipeline_budget(8, 16, &ledger, min_body)
        .expect_err("eight deep pipelines do not fit");
    assert_eq!(problem.reason, Reason::Budget);
    assert!(problem.detail.contains("8 connections"));
    assert!(problem.detail.contains("depth 16"));
    assert!(problem.detail.contains("reserved in flight"));
    assert!(problem.detail.contains("budget"));
}

#[tokio::test]
async fn active_reply_progress_admits_the_second_body_exactly_once() {
    let articles = posted(8);
    let server = LoopbackServer::start(articles.clone())
        .await
        .expect("the loopback server starts");
    let corpus = corpus(&articles);
    let probe = cursor(Arc::clone(&corpus));
    let first = probe.next_body();
    let second = probe.next_body();
    let first_id = first.article.id.clone();
    let second_id = second.article.id.clone();
    let setup = setup_bytes(&server).await;
    let budget = setup
        + Command::Body(first.article).reservation()
        + Command::Body(second.article).reservation();
    let ledger = ledger(budget);
    let pool = pool(&server, &ledger, 1);
    open(&pool, &ledger, setup).await;
    let cursor = cursor(corpus);
    let (first_arrived, first_release) = server.hold_trailer(&first_id);
    let (second_arrived, second_release) = server.hold_trailer(&second_id);
    tokio::spawn(async move {
        let _ = first_arrived.await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = first_release.send(());
    });
    tokio::spawn(async move {
        let _ = second_arrived.await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _ = second_release.send(());
    });

    let measurement = measure_window_for_test(
        &pool,
        &ledger,
        &cursor,
        1,
        Duration::from_millis(50),
        Duration::from_millis(250),
        Duration::from_secs(2),
    )
    .await;
    assert!(measurement.halt.is_none(), "{:?}", measurement.halt);
    let report = measurement.report.expect("a complete measured window");
    assert!(report.rejection.is_none(), "{:?}", report.rejection);
    assert!(report.completions > 0);
    assert!(server.body_commands() >= 2);
    let spend = ledger.spend();
    assert_eq!(spend.open, 0);
    assert_eq!(spend.reconciled.abandoned, 0);
    assert_eq!(spend.reconciled.overruns, 0);
    pool.abort();
}

#[tokio::test]
async fn budget_exhaustion_before_measurement_never_starts_a_zero_length_window() {
    let articles = posted(8);
    let server = LoopbackServer::start(articles.clone())
        .await
        .expect("the loopback server starts");
    let corpus = corpus(&articles);
    let probe = cursor(Arc::clone(&corpus));
    let first = probe.next_body();
    let first_id = first.article.id.clone();
    let setup = setup_bytes(&server).await;
    let budget = setup + Command::Body(first.article).reservation();
    let ledger = ledger(budget);
    let pool = pool(&server, &ledger, 2);
    open(&pool, &ledger, setup).await;
    let cursor = cursor(corpus);
    let (arrived, release) = server.hold_trailer(&first_id);
    tokio::spawn(async move {
        let _ = arrived.await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _ = release.send(());
    });

    let measurement = measure_window_for_test(
        &pool,
        &ledger,
        &cursor,
        2,
        Duration::from_millis(50),
        Duration::from_millis(250),
        Duration::from_millis(200),
    )
    .await;
    let problem = measurement.halt.expect("the budget stops the run");
    assert_eq!(
        problem.reason,
        Reason::Budget,
        "{problem:?}; window={}; spend={:?}; bodies={}",
        measurement.report.is_some(),
        ledger.spend(),
        server.body_commands(),
    );
    assert!(measurement.report.is_none(), "no window may start");
    assert_eq!(server.body_commands(), 1);
    pool.abort();
}

#[tokio::test]
async fn playback_preempts_the_window_and_the_cut_reconciles_every_ticket() {
    let articles = posted(8);
    let server = LoopbackServer::start(articles.clone())
        .await
        .expect("the loopback server starts");
    let corpus = corpus(&articles);
    let probe = cursor(Arc::clone(&corpus));
    let first = probe.next_body();
    let first_id = first.article.id.clone();
    let setup = setup_bytes(&server).await;
    let budget = setup + 4 * Command::Body(first.article).reservation();
    let ledger = ledger(budget);
    let pool = pool(&server, &ledger, 1);
    open(&pool, &ledger, setup).await;
    let cursor = cursor(corpus);
    // The body is held mid-reply and never released: only the preempt cut ends it.
    let (arrived, _release) = server.hold_trailer(&first_id);
    let shutdown = CancellationToken::new();
    let cancel = CancellationToken::new();
    let playback = CancellationToken::new();
    let preempt = playback.clone();
    tokio::spawn(async move {
        let _ = arrived.await;
        preempt.cancel();
    });
    let started = Instant::now();
    let measurement = measure_window(
        &pool,
        &pool.diagnostic_connection_ids().into(),
        1,
        &ledger,
        &cursor,
        &shutdown,
        &cancel,
        &playback,
        Duration::from_millis(50),
        Duration::from_millis(250),
        tokio::time::Instant::now() + Duration::from_secs(30),
        &mut |_, _| {},
    )
    .await
    .expect("the measurement runner itself does not fail");
    let elapsed = started.elapsed();
    let problem = measurement.halt.expect("playback stops the window");
    assert_eq!(problem.reason, Reason::Playback, "{problem:?}");
    assert!(
        elapsed < infinidysk_nntp::HANDOVER_DRAIN + Duration::from_secs(2),
        "the preempted drain took {elapsed:?}"
    );
    let spend = ledger.spend();
    assert_eq!(spend.open, 0);
    assert_eq!(spend.reconciled.abandoned, 0);
    pool.abort();
}

#[test]
fn empty_window_silence_is_omitted_but_a_real_stall_is_reported() {
    let start = Instant::now();
    let mut empty = Window::start_with(start, 0, 1, Duration::ZERO);
    empty.hear(vec![Silence {
        longest: Duration::from_secs(2),
        stalls: 1,
    }]);
    empty.tick(start, 0);
    let report = empty.finish();
    let mut sample = Sample::default();
    finish_sample(&mut sample, Some(&report), 0);
    assert_eq!(sample.longest_silence_ms, None);

    let mut stalled = Window::start_with(start, 0, 1, Duration::from_secs(2));
    stalled.hear(vec![Silence {
        longest: Duration::from_secs(2),
        stalls: 1,
    }]);
    stalled.tick(start + Duration::from_secs(2), 0);
    let report = stalled.finish();
    finish_sample(&mut sample, Some(&report), 0);
    assert_eq!(sample.longest_silence_ms, Some(2_000));
}

#[tokio::test]
async fn full_runner_refuses_an_impossible_pipeline_before_stat_or_body() {
    let articles = posted(8);
    let server = LoopbackServer::start(articles.clone())
        .await
        .expect("the loopback server starts");
    let provider = provider(&server, 8, 16);
    let corpus = corpus(&articles);
    let min_body = minimum_body(&corpus);
    let budget = 9 * SETUP_ATTEMPT_MAX_BYTES + 8 * QUIT_MAX_BYTES;
    let ledger = ledger(budget);
    let cursor = cursor(corpus);
    let job = job(&provider);
    let cancel = CancellationToken::new();

    let problem = run_full(&job, &provider, &ledger, &cursor, min_body, &cancel)
        .await
        .expect_err("the full pipeline cannot fit the budget");
    assert_eq!(problem.reason, Reason::Budget, "{problem:?}");
    assert!(problem.detail.contains("8 connections"));
    assert!(problem.detail.contains("depth 16"));
    assert_eq!(server.stat_commands(), 0);
    assert_eq!(server.body_commands(), 0);
    wait_closed(&server).await;
}

#[tokio::test]
async fn full_runner_uses_the_reduced_cohort_that_actually_opened() {
    let articles = posted(8);
    let server = LoopbackServer::start_limited_impaired(
        articles.clone(),
        1,
        Impairment {
            bandwidth: Some(1_000_000),
            ..Impairment::default()
        },
    )
    .await
    .expect("the limited loopback server starts");
    let provider = provider(&server, 8, 16);
    let corpus = corpus(&articles);
    let min_body = minimum_body(&corpus);
    let budget = 9 * SETUP_ATTEMPT_MAX_BYTES + 8 * QUIT_MAX_BYTES;
    let ledger = ledger(budget);
    let cursor = cursor(corpus);
    let job = job(&provider);
    let cancel = CancellationToken::new();

    let verified = run_full(&job, &provider, &ledger, &cursor, min_body, &cancel)
        .await
        .expect("the one opened connection fits and measures");
    assert!(
        !verified.store,
        "a clamped depth is not saved as the saved depth"
    );
    assert!(server.stat_commands() > 0);
    assert!(server.body_commands() > 0);
    let (tested_connections, warnings) = {
        let job = lock(&job);
        (
            job.providers[0].tested_connections,
            job.providers[0].warnings.clone(),
        )
    };
    assert_eq!(tested_connections, Some(1));
    assert!(warnings.contains(&Warning::SingleConnection));
    assert!(warnings.contains(&Warning::ReducedCapacity));
    wait_closed(&server).await;
}

#[tokio::test]
async fn full_runner_marks_a_speed_storable_only_after_verified_cleanup() {
    let articles = posted(8);
    let server = LoopbackServer::start_impaired(
        articles.clone(),
        Impairment {
            bandwidth: Some(2_000_000),
            ..Impairment::default()
        },
    )
    .await
    .expect("the loopback server starts");
    let provider = provider(&server, 1, 1);
    let corpus = corpus(&articles);
    let min_body = minimum_body(&corpus);
    let budget = 2 * SETUP_ATTEMPT_MAX_BYTES + QUIT_MAX_BYTES + 5_000_000;
    let ledger = ledger(budget);
    let cursor = cursor(corpus);
    let job = job(&provider);
    let cancel = CancellationToken::new();

    let verified = run_full(&job, &provider, &ledger, &cursor, min_body, &cancel)
        .await
        .expect("a complete window and a drained ledger verify the speed");
    assert!(verified.store);
    assert!(verified.speed.mb_per_s > 0.0);
    assert_eq!(verified.speed.corpus_seed.as_deref(), Some("7"));
    let spend = ledger.spend();
    assert_eq!(spend.open, 0);
    assert_eq!(spend.reconciled.abandoned, 0);
    assert!(spend.received > 0);
    let (sample, received_bytes) = {
        let job = lock(&job);
        (
            job.providers[0].sample.clone(),
            job.providers[0].received_bytes,
        )
    };
    assert!(sample.as_ref().and_then(|sample| sample.mb_per_s).is_some());
    assert!(received_bytes > 0);
    wait_closed(&server).await;
}

#[test]
fn completion_time_keeps_a_late_reply_out_of_the_measured_window() {
    let articles = posted(1);
    let ledger = ledger(10_000_000);
    let endpoint = Endpoint::new("127.0.0.1", 9, TlsMode::Plain, None, Duration::from_secs(1))
        .expect("a local endpoint");
    let pool = Pool::new(
        endpoint,
        PoolConfig {
            max_connections: 1,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        },
        Downloads::new(1),
    )
    .expect("a dedicated test pool");
    let corpus = corpus(&articles);
    let cursor = cursor(corpus);
    let preempt = CancellationToken::new();
    let connection = 77;
    let mut flight = Flight::new(
        &pool,
        &Arc::from([connection]),
        1,
        &ledger,
        &cursor,
        &preempt,
        Duration::ZERO,
        Duration::ZERO,
    );
    let draw = cursor.next_body();
    let ticket = ledger
        .admit(Command::Body(draw.article))
        .expect("the body fits");
    flight.active.insert(
        1,
        Active {
            ticket,
            meter: Arc::new(ReplyMeter::default()),
            repeat: false,
        },
    );
    let start = Instant::now();
    let mut window = Window::start_with(start, 0, 1, Duration::from_secs(2));
    let reply = DiagnosticReply {
        result: Ok(Some(Body {
            data: Bytes::from_static(b"abc"),
            offset: 0,
            file_size: 3,
            part: None,
            total: None,
            announced: 3,
        })),
        at: start + Duration::from_secs(5),
        wire_bytes: 1,
        sent: true,
        connection,
        status_wait: Some(Duration::ZERO),
        body_time: Some(Duration::ZERO),
    };

    flight
        .complete(1, reply, Some(&mut window))
        .expect("the completion reconciles once");
    window.tick(start + Duration::from_secs(2), 1);
    window.hear(vec![Silence::default()]);
    let report = window.finish();
    assert_eq!(report.completions, 0);
    pool.abort();
}

/// Runs a full test like production does: on a pool that may open every configured
/// connection, of which `open_before` are open already, with a playback reserve.
async fn run_on_production_pool(
    configured: u16,
    open_before: usize,
) -> (Result<Verified, Problem>, usize, serde_json::Value) {
    let articles = Generated::generate(1025, 64, 200_000).articles;
    // Paced, so every tested connection stays busy and the pool wants to spread.
    let server = LoopbackServer::start_impaired(
        articles.clone(),
        Impairment {
            bandwidth: Some(5_000_000),
            ..Impairment::default()
        },
    )
    .await
    .expect("the loopback server starts");
    let corpus = corpus(&articles);
    let min_body = minimum_body(&corpus);
    let provider = provider(&server, configured, 4);
    let job = job(&provider);
    let ledger = ledger(2_000_000_000);
    let cursor = cursor(corpus);
    let configured = usize::from(configured);
    let pool = Pool::new(
        crate::app::endpoint(&provider).expect("a loopback provider endpoint"),
        PoolConfig {
            max_connections: configured,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(60),
            min_connections: 0,
        },
        Downloads::new(configured * 4),
    )
    .expect("a production-sized pool");
    pool.prewarm(open_before).await;
    let result = measure(
        &job,
        &provider,
        Route::Direct,
        None,
        false,
        Reserve::Primary,
        &ledger,
        &cursor,
        min_body,
        7,
        &pool,
        &CancellationToken::new(),
        &CancellationToken::new(),
        &CancellationToken::new(),
        Duration::from_millis(300),
        Duration::from_secs(1),
        Duration::from_secs(10),
    )
    .await;
    pool.shutdown(Duration::from_secs(10)).await;
    let run = serde_json::to_value(&lock(&job).providers[0]).expect("a run serializes");
    (result, server.peak_connections(), run)
}

#[tokio::test]
async fn a_test_never_opens_the_connections_reserved_for_playback() {
    // Three and eight leave the pool room to dial past the tested connections.
    for (configured, tested) in [(3, 2), (7, 6), (8, 6), (20, 18)] {
        let (result, peak, run) = run_on_production_pool(configured, 0).await;
        let verified = result.unwrap_or_else(|problem| panic!("{configured}: {problem:?}"));
        assert_eq!(peak, tested, "{configured} configured");
        assert_eq!(verified.speed.tested_connections, Some(tested));
        assert_eq!(run["sustained_connections"], tested);
    }
}

#[tokio::test]
async fn a_test_uses_only_its_share_of_connections_that_were_already_open() {
    let (result, peak, run) = run_on_production_pool(8, 8).await;
    let verified = result.expect("open production connections do not fail the test");
    assert_eq!(peak, 8);
    assert_eq!(verified.speed.tested_connections, Some(6));
    assert_eq!(verified.speed.sustained_connections, Some(6));
    let warnings = run["warnings"].as_array().expect("a list of warnings");
    assert!(!warnings.contains(&"reduced_capacity".into()), "{run}");
}

#[tokio::test]
async fn losing_every_tested_connection_ends_the_window_at_once() {
    let articles = posted(8);
    let server = LoopbackServer::start(articles.clone())
        .await
        .expect("the loopback server starts");
    let ledger = ledger(100_000_000);
    let pool = pool(&server, &ledger, 1);
    open(&pool, &ledger, setup_bytes(&server).await).await;
    let cursor = cursor(corpus(&articles));
    let cancel = CancellationToken::new();
    let started = Instant::now();
    // The tested connection is gone, though the pool could still open another one.
    let measurement = measure_window(
        &pool,
        &Arc::from([u32::MAX]),
        1,
        &ledger,
        &cursor,
        &cancel,
        &cancel,
        &cancel,
        Duration::from_millis(50),
        Duration::from_millis(250),
        tokio::time::Instant::now() + Duration::from_secs(5),
        &mut |_, _| {},
    )
    .await
    .expect("the measurement runner itself does not fail");
    let problem = measurement.halt.expect("a lost connection stops the test");
    assert_eq!(problem.reason, Reason::ConnectionLost, "{problem:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(server.body_commands(), 0);
    assert_eq!(ledger.spend().open, 0);
    pool.abort();
}
