#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use infinidysk_core::trace::Probe;
use infinidysk_nntp::{
    Client, Downloads, Endpoint, Error, Expect, Phase, Pool, PoolConfig, Progress, Provider,
    TlsMode, Usage, Workload,
};
use infinidysk_testkit::{Article, Corpus, Impairment, LoopbackServer, placed, post};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const ARTICLE_SIZE: usize = 16 * 1024;

#[tokio::test]
async fn an_omitted_repair_must_match_its_exact_posted_range_and_file_length() {
    use infinidysk_core::{BlobId, ByteRange, repair::Omitted};
    use infinidysk_nntp::Body;
    let key = Omitted {
        nzb: BlobId::new(),
        generation: 0,
        set: [1; 16],
        file: [2; 16],
        range: ByteRange {
            start: 100,
            end: 103,
        },
        file_length: 200,
    };
    for (offset, file_size, data) in [
        (101, 200, &b"abc"[..]),
        (100, 201, &b"abc"[..]),
        (100, 200, &b"ab"[..]),
    ] {
        let client = Client::new([]);
        client.set_repairs(Box::new(move |_| {
            Some(Box::pin(async move {
                Ok(Some(Body {
                    announced: data.len() as u64,
                    data: bytes::Bytes::from_static(data),
                    offset,
                    file_size,
                    part: Some(2),
                    total: Some(3),
                }))
            }))
        }));
        assert!(matches!(
            client.repaired_omitted(&key).await,
            Err(Error::Repair(_))
        ));
        assert!(client.repaired("", None).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn damaged_local_bytes_do_not_mask_a_definitive_health_miss() {
    let server = LoopbackServer::start([]).await.unwrap();
    let client = Client::new([provider(server.addr().port(), 0, None, &Downloads::new(1))]);
    client.set_repairs(Box::new(|_| {
        Some(Box::pin(async { Err(Error::DamagedRepair(0)) }))
    }));
    // Distinct IDs keep a cached miss from answering a later check.
    assert!(matches!(
        client
            .body("missing-body@test", Workload::Health, None)
            .await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        client
            .stat("missing-stat@test", Workload::Health, None)
            .await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        client
            .body("missing-stream@test", Workload::Stream, None)
            .await,
        Err(Error::DamagedRepair(0))
    ));
}

#[tokio::test]
async fn a_repair_storage_outage_asks_providers_and_is_never_a_miss() {
    let article = Corpus::generate(1025, 1, 1024).articles.remove(0);
    let id = article.message_id.clone();
    let server = LoopbackServer::start([article]).await.unwrap();
    let client = Client::new([provider(server.addr().port(), 0, None, &Downloads::new(1))]);
    client.set_repairs(Box::new(|_| {
        Some(Box::pin(async { Err(Error::RepairUnavailable) }))
    }));
    // A provider copy answers; a provider miss returns the outage, never NotFound.
    assert!(client.stat(&id, Workload::Health, None).await.is_ok());
    assert!(client.body(&id, Workload::Health, None).await.is_ok());
    for workload in [Workload::Health, Workload::Stream] {
        assert!(matches!(
            client.stat("outage-stat@test", workload, None).await,
            Err(Error::RepairUnavailable)
        ));
        assert!(matches!(
            client.body("outage-body@test", workload, None).await,
            Err(Error::RepairUnavailable)
        ));
    }
}

#[tokio::test]
async fn repaired_bodies_and_effective_stat_use_no_provider_or_download_permit() {
    let server = LoopbackServer::start([]).await.unwrap();
    let downloads = Downloads::new(1);
    let client = Client::new([provider(server.addr().port(), 0, None, &downloads)]);
    client.set_repairs(Box::new(|id| {
        matches!(id, infinidysk_nntp::RepairKey::Article("repair@loopback")).then(|| {
            Box::pin(async {
                Ok(Some(infinidysk_nntp::Body {
                    announced: 8,
                    data: bytes::Bytes::from_static(b"repaired"),
                    offset: 100,
                    file_size: 200,
                    part: Some(2),
                    total: Some(3),
                }))
            }) as infinidysk_nntp::ArticleFuture<'_, Option<infinidysk_nntp::Body>>
        })
    }));
    let available = downloads.available_permits();
    assert_eq!(
        client
            .body_with(
                "repair@loopback",
                Workload::Stream,
                None,
                None,
                Some(Expect::at(100))
            )
            .await
            .unwrap()
            .data
            .as_ref(),
        b"repaired"
    );
    assert_eq!(
        client
            .hedge("repair@loopback", None, Some(Expect::at(100)), None)
            .await
            .unwrap()
            .data
            .as_ref(),
        b"repaired"
    );
    client
        .stat("repair@loopback", Workload::Health, None)
        .await
        .unwrap();
    assert_eq!(server.body_commands(), 0);
    assert_eq!(downloads.available_permits(), available);
    assert!(matches!(
        client
            .provider_stat("repair@loopback", Workload::Health, None)
            .await,
        Err(Error::NotFound)
    ));
    assert!(
        client
            .body_with(
                "repair@loopback",
                Workload::Stream,
                None,
                None,
                Some(Expect::at(101))
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_cancelled_local_lookup_never_holds_up_provider_reads() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(1);
    let client = Arc::new(Client::new([provider(
        server.addr().port(),
        0,
        None,
        &downloads,
    )]));
    let started = Arc::new(tokio::sync::Notify::new());
    let notify = Arc::clone(&started);
    client.set_repairs(Box::new(move |id| {
        if !matches!(id, infinidysk_nntp::RepairKey::Article("waiting@loopback")) {
            return None;
        }
        let notify = Arc::clone(&notify);
        Some(Box::pin(async move {
            notify.notify_one();
            std::future::pending().await
        }))
    }));
    let waiting = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            client
                .body("waiting@loopback", Workload::Stream, None)
                .await
        })
    };
    started.notified().await;
    let body = tokio::time::timeout(
        Duration::from_secs(3),
        client.body(&corpus.articles[0].message_id, Workload::Stream, None),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(body.data.as_ref(), corpus.data);
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert_eq!(downloads.available_permits(), 1);
    assert_eq!(server.body_commands(), 1);
}

fn provider(
    port: u16,
    priority: u32,
    backbone: Option<&str>,
    downloads: &Arc<Downloads>,
) -> Provider {
    let endpoint = Endpoint::new(
        "127.0.0.1",
        port,
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    Provider {
        pool: Pool::new(endpoint, config, Arc::clone(downloads)).unwrap(),
        key: port.to_string(),
        name: port.to_string(),
        priority,
        backbone: backbone.map(str::to_owned),
    }
}

async fn body(client: &Client, id: &str) -> Result<infinidysk_nntp::Body, Error> {
    client.body(id, Workload::Stream, None).await
}

#[tokio::test]
async fn shutdown_while_waiting_for_a_greeting_never_publishes_a_worker() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let client = Client::new([provider(port, 0, None, &Downloads::new(2))]);
    let warm = client.prewarm(1);
    tokio::pin!(warm);
    let (mut socket, _) = tokio::select! {
        () = &mut warm => panic!("prewarm finished without a greeting"),
        accepted = listener.accept() => accepted.unwrap(),
    };
    let close = client.close(Duration::from_millis(100));
    tokio::pin!(close);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut close)
            .await
            .is_err(),
        "the pending handshake still holds a socket"
    );
    tokio::time::timeout(Duration::from_secs(1), close)
        .await
        .expect("shutdown must respect its deadline");
    socket.write_all(b"200 ready\r\n").await.unwrap();
    let ((), ()) = tokio::join!(warm, async {
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(1), socket.read_line(&mut line))
            .await
            .expect("the late connection must be closed")
            .unwrap();
        assert_eq!(line, "QUIT\r\n");
        socket
            .get_mut()
            .write_all(b"205 closing\r\n")
            .await
            .unwrap();
    });
    assert_eq!(client.connections(), (0, 0));
    tokio::time::timeout(Duration::from_millis(250), client.prewarm(1))
        .await
        .expect("a closed pool must not dial again");
    assert!(
        tokio::time::timeout(
            Duration::from_millis(250),
            client.stat("a@test", Workload::Stream, None)
        )
        .await
        .expect("a closed pool must reject new work")
        .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_unexpected_reply_keeps_its_text_without_control_characters() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        write.write_all(b"200 ready\r\n").await.unwrap();
        let mut lines = BufReader::new(read).lines();
        while lines.next_line().await.unwrap().is_some() {
            write
                .write_all(b"500 Too many \x1b[31mconnections\r\n")
                .await
                .unwrap();
        }
    });
    let client = Client::new([provider(port, 0, None, &Downloads::new(1))]);
    let Err(Error::Status { code, reply }) = body(&client, "a@test").await else {
        panic!("an unexpected reply fails with its status")
    };
    assert_eq!((code, &*reply), (500, "Too many [31mconnections"));
}

#[tokio::test]
async fn a_400_reply_is_retried_on_a_fresh_connection() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let article = corpus.articles[0].clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let accepted = Arc::clone(&accepts);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            // The first session ends: 400 to the next command, then close.
            let first = accepted.fetch_add(1, Ordering::SeqCst) == 0;
            let wire = article.wire.clone();
            let id = article.message_id.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                write.write_all(b"200 ready\r\n").await.unwrap();
                let mut lines = BufReader::new(read).lines();
                while lines.next_line().await.unwrap().is_some() {
                    if first {
                        write.write_all(b"400 session ends\r\n").await.unwrap();
                        return;
                    }
                    let head = format!("222 0 <{id}> body follows\r\n");
                    write.write_all(head.as_bytes()).await.unwrap();
                    write.write_all(&wire).await.unwrap();
                }
            });
        }
    });
    let client = Client::new([provider(port, 0, None, &Downloads::new(4))]);

    let got = body(&client, &corpus.articles[0].message_id).await.unwrap();
    assert_eq!(got.data, corpus.data);
    assert_eq!(accepts.load(Ordering::SeqCst), 2);
    // [retrieved, not found, cancelled, timeout, auth, network, protocol, ...]
    let attempts = client.stats()[0].workloads[0].attempts;
    assert_eq!(attempts[..7], [1, 0, 0, 0, 0, 0, 1]);
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: each client is used until replaced.
async fn client_fails_over_and_reports_misses_conclusively() {
    let corpus = Corpus::generate(1025, 8, ARTICLE_SIZE);
    let full = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let empty = LoopbackServer::start([]).await.unwrap();
    let dead = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let downloads = Downloads::new(16);

    let client = Client::new([
        provider(dead, 0, None, &downloads),
        provider(empty.addr().port(), 0, None, &downloads),
        provider(full.addr().port(), 1, None, &downloads),
    ]);
    for (index, article) in corpus.articles.iter().enumerate() {
        let body = body(&client, &article.message_id).await.unwrap();
        let start = index * ARTICLE_SIZE;
        assert_eq!(body.data, corpus.data[start..start + ARTICLE_SIZE]);
    }
    client
        .stat(&corpus.articles[0].message_id, Workload::Health, None)
        .await
        .unwrap();
    // The dead provider's circuit is open, so a miss everywhere else is inconclusive.
    assert!(matches!(
        body(&client, "missing@test").await,
        Err(Error::Unavailable)
    ));
    // Attempts by outcome: [retrieved, not found, cancelled, ...].
    let stats = client.stats();
    assert!(stats[0].connect_failures >= 1);
    assert!(!stats[0].connected);
    assert!(
        stats[0]
            .connect_error
            .as_deref()
            .is_some_and(|e| e.starts_with("Could not reach the server")),
        "{:?}",
        stats[0].connect_error
    );
    assert!(stats[1].connected && stats[1].connect_error.is_none());
    assert_eq!(stats[0].workloads[0].attempts.iter().sum::<u64>(), 0);
    assert_eq!(stats[1].workloads[0].attempts[..3], [0, 9, 0]);
    // The health check skipped the provider that just lacked the article.
    assert_eq!(stats[1].workloads[2].attempts[..3], [0, 0, 0]);
    assert_eq!(client.missing_hits(), 1);
    assert_eq!(stats[2].workloads[0].attempts[..3], [8, 1, 0]);
    assert_eq!(stats[2].workloads[0].bytes, corpus.data.len() as u64);
    assert_eq!(stats[2].workloads[2].attempts[..3], [1, 0, 0]);
    assert_eq!(stats[2].workloads[0].latency.iter().sum::<u64>(), 9);

    let client = Client::new([
        provider(empty.addr().port(), 0, None, &downloads),
        provider(full.addr().port(), 1, None, &downloads),
    ]);
    assert!(matches!(
        body(&client, "missing@test").await,
        Err(Error::NotFound)
    ));
    // A repeat miss is answered without asking anyone.
    let asked = || {
        client
            .stats()
            .iter()
            .map(|s| s.workloads[0].attempts.iter().sum::<u64>())
            .sum::<u64>()
    };
    let before = asked();
    assert!(matches!(
        body(&client, "missing@test").await,
        Err(Error::NotFound)
    ));
    assert_eq!(asked(), before);
    assert_eq!(client.missing_hits(), 2);
    // An article the NZB never listed is missing without asking anyone.
    assert!(matches!(body(&client, "").await, Err(Error::NotFound)));
    assert_eq!(asked(), before);

    // A miss on one backbone covers its other providers.
    let client = Client::new([
        provider(empty.addr().port(), 0, Some("shared"), &downloads),
        provider(full.addr().port(), 1, Some("shared"), &downloads),
    ]);
    assert!(matches!(
        body(&client, &corpus.articles[0].message_id).await,
        Err(Error::NotFound)
    ));

    // Without providers nothing is proven missing; a swap takes effect for new requests.
    client.replace([]);
    assert!(matches!(
        body(&client, &corpus.articles[0].message_id).await,
        Err(Error::Unavailable)
    ));
    client.replace([provider(full.addr().port(), 0, None, &downloads)]);
    body(&client, &corpus.articles[0].message_id).await.unwrap();
    // Counters follow the provider across the swap; a caller that leaves mid-request
    // still completes exactly once, as cancelled.
    // Polled once (sent), then dropped.
    tokio::select! {
        biased;
        _ = body(&client, &corpus.articles[1].message_id) => panic!("answered on first poll"),
        () = std::future::ready(()) => {}
    }
    let attempts = || client.stats()[0].workloads[0].attempts;
    for _ in 0..500 {
        if attempts()[2] > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(attempts()[..3], [1, 0, 1]);
    assert_eq!(client.provider_names().len(), 2);
    assert_eq!(downloads.available_permits(), 16);
}

#[tokio::test]
async fn only_failures_the_caller_sees_count_as_failed() {
    let corpus = Arc::new(Corpus::generate(1025, 8, ARTICLE_SIZE));
    let server = LoopbackServer::start_dropping(corpus.articles.clone(), 5)
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 1,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let client = Arc::new(Client::new([Provider {
        pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
        ..provider(server.addr().port(), 0, None, &downloads)
    }]));

    let mut tasks = tokio::task::JoinSet::new();
    for article in &corpus.articles {
        let (client, id) = (Arc::clone(&client), article.message_id.clone());
        tasks.spawn(async move { body(&client, &id).await.map(|_| ()) });
    }
    while let Some(task) = tasks.join_next().await {
        task.unwrap().unwrap();
    }
    // [retrieved, not found, cancelled, timeout, auth, network, ...]: the requests
    // pipelined behind the one that hit the drop were re-sent, not failed.
    let stats = &client.stats()[0].workloads[0];
    assert_eq!(stats.attempts[..6], [8, 0, 0, 0, 0, 1]);
    assert_eq!(stats.failed, 0, "the drop was retried; no caller saw it");

    // A provider that drops every request fails the caller once, after its retries.
    let broken = LoopbackServer::start_dropping(corpus.articles.clone(), 0)
        .await
        .unwrap();
    let client = Client::new([provider(broken.addr().port(), 0, None, &downloads)]);
    assert!(body(&client, &corpus.articles[0].message_id).await.is_err());
    let stats = &client.stats()[0].workloads[0];
    assert_eq!((stats.attempts[5], stats.failed), (3, 1));
}

/// The article with one digit of its `pcrc32` flipped, so it decodes with a CRC mismatch.
fn corrupted(article: &Article) -> Article {
    let mut article = article.clone();
    let at = article
        .wire
        .windows(7)
        .position(|w| w == b"pcrc32=")
        .unwrap()
        + 7;
    article.wire[at] = if article.wire[at] == b'0' { b'1' } else { b'0' };
    article
}

/// Repair and the one-time importers read an article by its posted file size: a copy without
/// one is corrupt to them, so the next provider is asked. Other readers take it.
#[tokio::test]
async fn readers_that_need_the_file_size_pass_over_a_copy_without_it() {
    let whole = infinidysk_testkit::post("s", "a.bin", &[7; 100], 100).remove(0);
    let id = whole.message_id.as_str();
    let header = |size: &str| {
        let mut article = whole.clone();
        let wire = &mut article.wire;
        let at = wire.windows(9).position(|w| w == b" size=100").unwrap();
        wire.splice(at..at + 9, size.bytes());
        article
    };
    let mut empty = whole.clone();
    empty.wire = b"=ybegin line=128 name=a.bin\r\n=yend size=0\r\n.\r\n".to_vec();
    let sized = LoopbackServer::start([whole.clone()]).await.unwrap();
    // `(first provider's copy, whether it posts a size)`.
    for (first, posts_size) in [
        (header(""), false),
        (empty, false),
        (header(" size=0"), true),
    ] {
        let first = LoopbackServer::start([first]).await.unwrap();
        let downloads = Downloads::new(4);
        let alone = Client::new([provider(first.addr().port(), 0, None, &downloads)]);
        let both = Client::new([
            provider(first.addr().port(), 0, None, &downloads),
            provider(sized.addr().port(), 1, None, &downloads),
        ]);
        assert_eq!(body(&both, id).await.unwrap().file_size, 0);
        for (client, rescued) in [(&alone, false), (&both, true)] {
            for result in [
                client.sized_body(id).await,
                client.migration_body(id).await,
                client.repair_body(id, None, None, None).await,
                client
                    .provider_body_placed_within(id, Workload::Health, None, None, None)
                    .await,
            ] {
                if posts_size {
                    assert_eq!(result.unwrap().file_size, 0);
                } else if rescued {
                    assert_eq!(result.unwrap().file_size, 100);
                } else {
                    std::assert_matches!(result, Err(Error::Yenc("missing =ybegin size")));
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Dropping,
    Refusing,
    Corrupt,
    Missing,
    Full,
}

async fn start(kind: Kind, corpus: &Corpus) -> LoopbackServer {
    let articles = corpus.articles.clone();
    match kind {
        Kind::Dropping => LoopbackServer::start_dropping(articles, 0).await,
        Kind::Refusing => LoopbackServer::start_limited(articles, 0).await,
        Kind::Corrupt => LoopbackServer::start([corrupted(&articles[0])]).await,
        Kind::Missing => LoopbackServer::start([]).await,
        Kind::Full => LoopbackServer::start(articles).await,
    }
    .unwrap()
}

#[tokio::test]
async fn a_corrupt_copy_is_damage_only_when_no_provider_failed() {
    use Kind::{Corrupt, Dropping, Full, Missing, Refusing};
    type Check = fn(&Result<Vec<u8>, Error>, &[u8]) -> bool;
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let id = &corpus.articles[0].message_id;
    let cases: [(&[Kind], Check); 7] = [
        (&[Corrupt], |r, _| {
            matches!(r, Err(Error::CrcMismatch { .. }))
        }),
        (&[Missing, Corrupt], |r, _| {
            matches!(r, Err(Error::CrcMismatch { .. }))
        }),
        (&[Dropping, Corrupt], |r, _| {
            matches!(r, Err(Error::Unavailable))
        }),
        (&[Refusing, Corrupt], |r, _| {
            matches!(r, Err(Error::Unavailable))
        }),
        (&[Corrupt, Dropping], |r, _| matches!(r, Err(Error::Closed))),
        // At its connection limit, the second provider may still hold an intact copy.
        (&[Corrupt, Refusing], |r, _| {
            matches!(r, Err(Error::Unavailable))
        }),
        (&[Dropping, Corrupt, Full], |r, data| {
            r.as_deref().ok() == Some(data)
        }),
    ];
    for (kinds, check) in cases {
        let downloads = Downloads::new(4);
        let mut servers = Vec::new();
        for &kind in kinds {
            servers.push(start(kind, &corpus).await);
        }
        let priorities = (0..).zip(&servers);
        let client = Client::new(
            priorities.map(|(priority, s)| provider(s.addr().port(), priority, None, &downloads)),
        );

        let result = body(&client, id).await.map(|b| b.data.to_vec());
        assert!(
            check(&result, &corpus.data),
            "{kinds:?}: {:?}",
            result.map(|d| d.len())
        );
        let corrupt = kinds.iter().position(|k| matches!(k, Corrupt)).unwrap();
        assert_eq!(servers[corrupt].body_commands(), 1, "{kinds:?}");
        let rescued = matches!(kinds.last(), Some(Full));
        assert_eq!(client.rescues().len(), usize::from(rescued), "{kinds:?}");
        assert_eq!(downloads.available_permits(), 4, "{kinds:?}");
    }
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn client_fails_over_from_a_wrong_part() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    // This provider answers the first article's id with the second part.
    let mut swapped = corpus.articles[1].clone();
    swapped
        .message_id
        .clone_from(&corpus.articles[0].message_id);
    let wrong = LoopbackServer::start([swapped]).await.unwrap();
    let full = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Client::new([
        provider(wrong.addr().port(), 0, None, &downloads),
        provider(full.addr().port(), 1, None, &downloads),
    ]);
    let id = &corpus.articles[0].message_id;

    let body = client
        .body_with(id, Workload::Stream, None, None, Some(Expect::at(0)))
        .await
        .unwrap();
    assert_eq!(body.data, corpus.data[..ARTICLE_SIZE]);
    // Without an expected offset the wrong part is taken as is.
    let body = client
        .body_with(id, Workload::Stream, None, None, None)
        .await
        .unwrap();
    assert_eq!(body.offset, ARTICLE_SIZE as u64);
}

/// Answers every BODY with `chunks`, written 100 ms apart so each arrives as its own read.
async fn raw_body_server(chunks: Vec<Vec<u8>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let chunks = Arc::new(chunks);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            stream.set_nodelay(true).unwrap();
            let chunks = Arc::clone(&chunks);
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                write.write_all(b"200 ready\r\n").await.unwrap();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !line.starts_with("BODY ") {
                        write.write_all(b"500 unsupported\r\n").await.unwrap();
                        continue;
                    }
                    for (index, chunk) in chunks.iter().enumerate() {
                        if index > 0 {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        write.write_all(chunk).await.unwrap();
                        write.flush().await.unwrap();
                    }
                }
            });
        }
    });
    port
}

/// `data` yEnc-encoded and the terminator, with no `=yend`.
fn trailerless(head: &[u8], data: &[u8]) -> Vec<u8> {
    [head, &simd_yenc::encode(data, 128), b"\r\n.\r\n"].concat()
}

const REPLY: &[u8] = b"222 0 <a@test> body follows\r\n";

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn short_trailerless_body_fails_over() {
    let data = b"abcdefgh";
    let head = [REPLY, b"=ybegin line=128 size=8 name=x\r\n"].concat();
    let short = raw_body_server(vec![trailerless(&head, &data[..4])]).await;
    let full = LoopbackServer::start(post("t", "x", data, data.len()))
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Client::new([
        provider(short, 0, None, &downloads),
        provider(full.addr().port(), 1, None, &downloads),
    ]);
    let body = body(&client, "t-0@loopback").await.unwrap();
    assert_eq!(&*body.data, data);
    assert_eq!(downloads.available_permits(), 16);
}

#[tokio::test]
async fn a_complete_trailerless_part_with_a_split_header_is_kept() {
    let first = [REPLY, b"=ybegin part=1 line=128 size=100 name=x\r\n=yp"].concat();
    let rest = trailerless(b"art begin=1 end=4\r\n", b"abcd");
    let port = raw_body_server(vec![first, rest]).await;
    let downloads = Downloads::new(16);
    let client = Client::new([provider(port, 0, None, &downloads)]);
    let body = body(&client, "a@test").await.unwrap();
    assert_eq!(&*body.data, b"abcd");
    assert_eq!(downloads.available_permits(), 16);
}

/// A `=ypart` line for bytes 1..=4 that is `total` bytes long, `\r\n` included.
fn ypart_line(total: usize) -> Vec<u8> {
    let prefix = b"=ypart begin=1 end=4 name=";
    let mut line = prefix.to_vec();
    line.resize(total - 2, b'x');
    line.extend_from_slice(b"\r\n");
    assert_eq!(line.len(), total);
    line
}

/// Fetches the four-byte part behind a `=ypart` line of `total` bytes, whole or split
/// after its first `split` bytes, on a fresh connection.
async fn ypart_of(total: usize, split: Option<usize>) -> Result<infinidysk_nntp::Body, Error> {
    let head = [REPLY, b"=ybegin part=1 line=128 size=100 name=x\r\n"].concat();
    let line = ypart_line(total);
    let chunks = if let Some(at) = split {
        vec![
            [&head[..], &line[..at]].concat(),
            trailerless(&line[at..], b"abcd"),
        ]
    } else {
        vec![trailerless(&[&head[..], &line].concat(), b"abcd")]
    };
    let port = raw_body_server(chunks).await;
    let downloads = Downloads::new(16);
    let client = Client::new([provider(port, 0, None, &downloads)]);
    body(&client, "a@test").await
}

/// The longest accepted header line is the same wherever the reads split it: right after
/// `=y` (the decoder took those two bytes), inside `=ypart`, and after `=ypart ` (the
/// whole-line path). A split line is not given extra bytes.
#[tokio::test]
async fn a_part_header_has_one_length_limit_whole_or_split() {
    const LIMIT: usize = 64 * 1024;
    for split in [None, Some(2), Some(5), Some(7), Some(1000)] {
        let kept = ypart_of(LIMIT, split).await.unwrap();
        assert_eq!(&*kept.data, b"abcd", "split: {split:?}");
        let too_long = ypart_of(LIMIT + 1, split).await;
        assert!(
            matches!(too_long, Err(Error::Protocol)),
            "split: {split:?}, got {too_long:?}"
        );
    }
}

/// Asks with `wrong`, then `right`, on one connection: a misplaced article fails before
/// any byte reaches progress, and the connection still reads the next reply.
async fn check_identity(chunks: Vec<Vec<u8>>, data: &[u8], right: Expect, wrong: Expect) {
    let port = raw_body_server(chunks).await;
    let client = Client::new([provider(port, 0, None, &Downloads::new(16))]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let progress = Progress {
        tx,
        wanted: Arc::new(AtomicBool::new(true)),
        demand: infinidysk_nntp::Demand::read_ahead(),
        watch: None,
    };
    let fetch = |expect| {
        client.body_with(
            "a@test",
            Workload::Stream,
            None,
            Some(&progress),
            Some(expect),
        )
    };

    assert!(
        matches!(fetch(wrong).await, Err(Error::Placement(_))),
        "{wrong:?} is another article"
    );
    assert!(rx.try_recv().is_err(), "nothing of another part is sent");
    let ids = |client: &Client| -> Vec<u32> {
        client.stats()[0].connections.iter().map(|c| c.id).collect()
    };
    let before = ids(&client);
    assert_eq!(before.len(), 1);

    let body = fetch(right).await.unwrap();
    assert_eq!((&*body.data, body.offset), (data, right.offset));
    assert_eq!(
        ids(&client),
        before,
        "the same connection read the next reply"
    );
}

#[tokio::test]
async fn fragmented_part_headers_preserve_identity_checks() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let data = &corpus.data[ARTICLE_SIZE..];
    let (begin, size) = (ARTICLE_SIZE as u64, corpus.data.len());
    let head = [
        REPLY,
        format!("=ybegin part=2 total=2 line=128 size={size} name=x\r\n").as_bytes(),
    ]
    .concat();
    let part = format!("=ypart begin={} end={size}\r\n", begin + 1);
    let tail = [
        &simd_yenc::encode(data, 128)[..],
        format!(
            "\r\n=yend size={} part=2 pcrc32={:08x}\r\n.\r\n",
            data.len(),
            simd_yenc::crc32(0, data)
        )
        .as_bytes(),
    ]
    .concat();

    let contiguous = vec![[&head[..], part.as_bytes(), &tail].concat()];
    check_identity(contiguous.clone(), data, Expect::at(begin), Expect::at(0)).await;
    // The right offset with another announced length is another article too.
    let len = u32::try_from(data.len()).unwrap();
    let exact = Expect::exact(begin, len);
    check_identity(contiguous, data, exact, Expect::exact(begin, len + 1)).await;
    // The `=ypart` line split after `=yp`, so the first read cannot see it.
    let split = vec![
        [&head[..], b"=yp"].concat(),
        [&part.as_bytes()[3..], &tail].concat(),
    ];
    check_identity(split.clone(), data, Expect::at(begin), Expect::at(0)).await;
    check_identity(split, data, exact, Expect::exact(begin, len - 1)).await;

    // Swapped `=ypart` (`begin > end`): withholds progress until end-of-body confirms
    // `decoded == begin - end + 1`, fails with Placement on wrong Expect without sending
    // progress, and keeps the connection reusable for the next reply.
    let swapped_part = format!("=ypart begin={size} end={}\r\n", begin + 1);
    let swapped_split = vec![
        [&head[..], swapped_part.as_bytes(), &tail[..32]].concat(),
        tail[32..].to_vec(),
    ];
    check_identity(swapped_split, data, exact, Expect::at(0)).await;

    // No `=ypart`: the offset is 0, checked at the first decoded byte.
    let data = b"abcdefgh";
    let crc = simd_yenc::crc32(0, data);
    let whole = vec![
        [
            REPLY,
            b"=ybegin line=128 size=8 name=x\r\n",
            &simd_yenc::encode(data, 128),
            b"\r\n=ye",
        ]
        .concat(),
        format!("nd size=8 crc32={crc:08x}\r\n.\r\n").into_bytes(),
    ];
    check_identity(whole.clone(), data, Expect::at(0), Expect::at(5)).await;
    check_identity(whole, data, Expect::exact(0, 8), Expect::exact(0, 9)).await;

    // An empty article never decodes a byte, but its offset is still checked.
    let empty = [
        REPLY,
        b"=ybegin line=128 size=0 name=x\r\n=yend size=0\r\n.\r\n",
    ]
    .concat();
    check_identity(vec![empty], b"", Expect::at(0), Expect::at(5)).await;
}

/// The first article of a two-part post, `768` bytes at offset 0.
const FIRST: usize = 768;

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn a_copy_posted_elsewhere_fails_over_to_the_one_that_fits() {
    let data: Vec<u8> = (0..FIRST * 2)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let right = placed("x@test", 1, 2, data.len(), 0, &data[..FIRST]);
    // Another post's article under the same id: another offset with the same length,
    // and the right offset and part with another length, count and file size.
    let others = [
        placed("x@test", 2, 2, data.len(), FIRST, &data[FIRST..]),
        placed("x@test", 1, 3, 2000, 0, &data[..700]),
    ];
    for other in others {
        let wrong = LoopbackServer::start([other]).await.unwrap();
        let full = LoopbackServer::start([right.clone()]).await.unwrap();
        let downloads = Downloads::new(16);
        let client = Client::new([
            provider(wrong.addr().port(), 0, None, &downloads),
            provider(full.addr().port(), 1, None, &downloads),
        ]);
        let expect = Some(Expect::exact(0, u32::try_from(FIRST).unwrap()));
        let body = client
            .body_with("x@test", Workload::Stream, None, None, expect)
            .await
            .unwrap();
        assert_eq!(&*body.data, &data[..FIRST]);
        let rescues = client.rescues();
        assert_eq!(rescues.len(), 1, "the second provider rescued it");
    }
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn no_fitting_copy_reports_where_providers_posted_it() {
    let data = vec![7u8; 700];
    let other = placed("x@test", 1, 3, 2000, 0, &data);
    let a = LoopbackServer::start([other.clone()]).await.unwrap();
    let b = LoopbackServer::start([other]).await.unwrap();
    let missing = LoopbackServer::start(Vec::<Article>::new()).await.unwrap();
    let downloads = Downloads::new(16);
    let client = Client::new([
        provider(a.addr().port(), 0, Some("one"), &downloads),
        provider(b.addr().port(), 1, Some("two"), &downloads),
        provider(missing.addr().port(), 2, Some("three"), &downloads),
    ]);
    let expect = Some(Expect::exact(0, 768));
    let error = client
        .body_with("x@test", Workload::Stream, None, None, expect)
        .await
        .unwrap_err();
    let Error::Placement(placement) = error else {
        panic!("a misplaced copy outranks a miss: {error:?}");
    };
    assert_eq!(
        (placement.offset, placement.len, placement.file_size),
        (0, 700, 2000)
    );
    assert_eq!((placement.part, placement.total), (Some(1), Some(3)));
    assert_eq!((placement.providers, placement.agree), (2, true));
    // Without an expectation the copy is taken as is.
    let body = client
        .body_with("x@test", Workload::Stream, None, None, Some(Expect::at(0)))
        .await
        .unwrap();
    assert_eq!(body.data.len(), 700);
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn a_misplaced_copy_is_reported_with_the_provider_that_sent_it() {
    let a = LoopbackServer::start([placed("x@test", 1, 3, 2000, 0, &[1; 700])])
        .await
        .unwrap();
    let b = LoopbackServer::start([placed("x@test", 2, 2, 1536, 768, &[2; 768])])
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Client::new([
        provider(a.addr().port(), 0, Some("one"), &downloads),
        provider(b.addr().port(), 1, Some("two"), &downloads),
    ]);
    let first = client.stats()[0].id;
    let Err(Error::Placement(placement)) = client
        .body_with(
            "x@test",
            Workload::Stream,
            None,
            None,
            Some(Expect::exact(0, 768)),
        )
        .await
    else {
        panic!("no copy fits");
    };
    assert_eq!((placement.providers, placement.agree), (2, false));
    assert_eq!(
        (placement.provider, placement.offset, placement.len),
        (first, 0, 700),
        "the fields and the provider come from the same copy"
    );
    let failed: Vec<_> = client
        .stats()
        .iter()
        .map(|p| p.workloads[0].failed)
        .collect();
    assert_eq!(
        failed,
        [1, 0],
        "the failure counts against the sampled provider"
    );
}

#[tokio::test]
async fn a_decoded_length_is_checked_only_against_a_layout() {
    // Announces 8 bytes and decodes 9 with a valid CRC: SABnzbd keeps such an article.
    let data = b"abcdefghi";
    let crc = simd_yenc::crc32(0, data);
    let article = [
        REPLY,
        b"=ybegin part=1 total=2 line=128 size=16 name=x\r\n=ypart begin=1 end=8\r\n",
        &simd_yenc::encode(data, 128),
        format!("\r\n=yend size=9 part=1 pcrc32={crc:08x}\r\n.\r\n").as_bytes(),
    ]
    .concat();
    let port = raw_body_server(vec![article]).await;
    let client = Client::new([provider(port, 0, None, &Downloads::new(16))]);
    let fetch = |expect| client.body_with("a@test", Workload::Stream, None, None, expect);

    let body = fetch(None).await.unwrap();
    assert_eq!((&*body.data, body.announced), (&data[..], 8));
    assert_eq!(&*fetch(Some(Expect::at(0))).await.unwrap().data, data);
    assert_eq!(
        &*fetch(Some(Expect::at_least(0, 8))).await.unwrap().data,
        data
    );
    assert_eq!(&*fetch(Some(Expect::exact(0, 9))).await.unwrap().data, data);
    let Err(Error::Placement(placement)) = fetch(Some(Expect::exact(0, 8))).await else {
        panic!("9 decoded bytes are not the 8 the layout holds");
    };
    assert_eq!((placement.len, placement.decoded), (8, Some(9)));
}

#[tokio::test]
async fn a_complete_trailerless_article_is_kept() {
    let head = [REPLY, b"=ybegin line=128 size=8 name=x\r\n"].concat();
    let port = raw_body_server(vec![trailerless(&head, b"abcdefgh")]).await;
    let downloads = Downloads::new(16);
    let client = Client::new([provider(port, 0, None, &downloads)]);
    let body = body(&client, "a@test").await.unwrap();
    assert_eq!(&*body.data, b"abcdefgh");
    assert_eq!(downloads.available_permits(), 16);
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // Early drops would not change the test.
async fn progress_copies_nothing_until_wanted_then_sends_from_the_start() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 1, SIZE);
    // A second per article, written a quarter second apart.
    let impairment = Impairment {
        bandwidth: Some(SIZE as u64),
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(corpus.articles.clone(), impairment)
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Client::new([provider(server.addr().port(), 0, None, &downloads)]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let progress = Progress {
        tx,
        wanted: Arc::new(AtomicBool::new(false)),
        demand: infinidysk_nntp::Demand::read_ahead(),
        watch: None,
    };
    let id = &corpus.articles[0].message_id;

    let fetch = client.body_with(id, Workload::Stream, None, Some(&progress), None);
    let arm = async {
        // Part of the body is in by now.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let quiet = rx.is_empty();
        progress.wanted.store(true, Ordering::Relaxed);
        quiet
    };
    let (body, quiet) = tokio::join!(fetch, arm);
    let body = body.unwrap();
    assert!(quiet, "nothing is sent before it is wanted");
    let mut streamed = Vec::new();
    while let Ok((at, chunk)) = rx.try_recv() {
        assert_eq!(at, streamed.len(), "each chunk starts where the last ended");
        streamed.extend_from_slice(&chunk);
    }
    assert!(streamed == body.data, "the chunks add up to the whole body");
}

#[tokio::test]
async fn lease_holds_background_work_and_playback_preempts_it() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let port = server.addr().port();
    let downloads = Downloads::new(16);
    let client = Arc::new(Client::new([provider(port, 0, None, &downloads)]));
    let id = corpus.articles[0].message_id.clone();

    let lease = client
        .exclusive(&port.to_string(), Duration::from_secs(1))
        .await
        .unwrap();
    let queued = tokio::spawn({
        let (client, id) = (Arc::clone(&client), id.clone());
        async move { client.stat(&id, Workload::Queue, None).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!queued.is_finished());
    assert!(!lease.token().is_cancelled());

    body(&client, &id).await.unwrap();
    assert!(lease.token().is_cancelled());
    drop(lease);
    queued.await.unwrap().unwrap();
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // The client must outlive the drained reply.
async fn bodies_drained_after_the_caller_left_reach_the_sink() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let impairment = Impairment {
        response_delay: Duration::from_millis(100),
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(corpus.articles.clone(), impairment)
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Client::new([provider(server.addr().port(), 0, None, &downloads)]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    client.set_sink(Box::new({
        let seen = Arc::clone(&seen);
        move |id, _, body, drained| {
            seen.lock()
                .unwrap()
                .push((id.to_owned(), body.data.len(), drained));
        }
    }));
    let id = &corpus.articles[0].message_id;

    let left = tokio::time::timeout(Duration::from_millis(50), body(&client, id)).await;
    assert!(
        left.is_err(),
        "the caller leaves while the reply is pending"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*seen.lock().unwrap(), [(id.clone(), ARTICLE_SIZE, true)]);
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn a_stalled_stream_read_fails_over_without_retrying() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let stalled =
        LoopbackServer::start_stalling(corpus.articles.clone(), 0, Duration::from_secs(60))
            .await
            .unwrap();
    let backup = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let timeout = Duration::from_millis(300);
    let port = stalled.addr().port();
    let endpoint = Endpoint::new("127.0.0.1", port, TlsMode::Plain, None, timeout).unwrap();
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let client = Client::new([
        Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            ..provider(port, 0, None, &downloads)
        },
        provider(backup.addr().port(), 1, None, &downloads),
    ]);

    let started = std::time::Instant::now();
    body(&client, &corpus.articles[0].message_id).await.unwrap();
    assert!(started.elapsed() < timeout * 2, "{:?}", started.elapsed());
    assert_eq!((stalled.body_commands(), backup.body_commands()), (1, 1));
}

#[tokio::test]
async fn total_permits_is_unknown_while_a_replaced_budget_still_holds_slots() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let id = corpus.articles[0].message_id.clone();
    let (arrived, release) = server.hold_article(&id);
    let port = server.addr().port();
    let client = Arc::new(Client::new([provider(port, 0, None, &Downloads::new(4))]));
    assert_eq!(client.total_permits(), Some(4));
    let fetch = tokio::spawn({
        let client = Arc::clone(&client);
        async move { body(&client, &id).await.map(drop) }
    });
    arrived.await.unwrap();

    client.replace([provider(port, 0, None, &Downloads::new(2))]);
    assert_eq!(
        client.total_permits(),
        None,
        "a slot of the old budget counts against neither total"
    );
    release.send(()).unwrap();
    fetch.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.total_permits() != Some(2) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the new budget counts once the old one drains");
}

/// A provider whose new handshakes hang once one connection is open, that connection
/// busy with a BODY held for 600 ms, and a healthy backup one level down.
async fn hung_connects(
    corpus: &Corpus,
) -> (
    LoopbackServer,
    LoopbackServer,
    Arc<Client>,
    tokio::task::JoinHandle<Result<(), Error>>,
) {
    let flaky =
        LoopbackServer::start_hanging(corpus.articles.clone(), 1, 1, Duration::from_millis(600))
            .await
            .unwrap();
    let backup = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let port = flaky.addr().port();
    let timeout = Duration::from_secs(1);
    let endpoint = Endpoint::new("127.0.0.1", port, TlsMode::Plain, None, timeout).unwrap();
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let client = Arc::new(Client::new([
        Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            ..provider(port, 0, None, &downloads)
        },
        provider(backup.addr().port(), 1, None, &downloads),
    ]));
    body(&client, &corpus.articles[0].message_id).await.unwrap();
    let busy = tokio::spawn({
        let (client, id) = (Arc::clone(&client), corpus.articles[1].message_id.clone());
        async move { body(&client, &id).await.map(|_| ()) }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    (flaky, backup, client, busy)
}

#[tokio::test]
async fn a_hung_new_connection_does_not_stall_playback() {
    let corpus = Corpus::generate(1025, 3, ARTICLE_SIZE);
    let (_flaky, backup, client, busy) = hung_connects(&corpus).await;

    let started = std::time::Instant::now();
    body(&client, &corpus.articles[2].message_id).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    busy.await.unwrap().unwrap();
    assert_eq!(
        backup.body_commands(),
        0,
        "pipelined on the live connection"
    );
}

#[tokio::test]
async fn a_request_waiting_on_a_hung_connect_fails_over() {
    let corpus = Corpus::generate(1025, 3, ARTICLE_SIZE);
    let (flaky, backup, client, busy) = hung_connects(&corpus).await;

    client
        .body(&corpus.articles[2].message_id, Workload::Queue, None)
        .await
        .unwrap();
    busy.await.unwrap().unwrap();
    assert_eq!((flaky.body_commands(), backup.body_commands()), (2, 1));
}

#[tokio::test]
async fn a_hedge_waits_for_an_idle_connection_instead_of_pipelining() {
    // At 2 MB/s per connection: a 2 MB article holds one connection ~1 s, 400 KB the
    // other ~0.2 s.
    let article = |size, id: &str| {
        let mut article = Corpus::generate(1025, 1, size).articles.remove(0);
        article.message_id = id.to_owned();
        article
    };
    let small = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let impairment = Impairment {
        bandwidth: Some(2_000_000),
        ..Impairment::default()
    };
    let articles = [
        article(2_000_000, "slow@loopback"),
        article(400_000, "short@loopback"),
        small.articles[0].clone(),
    ];
    let server = LoopbackServer::start_impaired(articles, impairment)
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Arc::new(Client::new([provider(
        server.addr().port(),
        0,
        None,
        &downloads,
    )]));
    let mut busy = tokio::task::JoinSet::new();
    for id in ["slow@loopback", "short@loopback"] {
        let client = Arc::clone(&client);
        busy.spawn(async move { body(&client, id).await.map(drop) });
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let started = std::time::Instant::now();
    client
        .hedge(&small.articles[0].message_id, None, None, None)
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(600),
        "queued behind the slow article: {:?}",
        started.elapsed()
    );
    while let Some(task) = busy.join_next().await {
        task.unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_hedge_asks_another_provider_than_the_one_it_races() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let first = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let second = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(8);
    let client = Client::new([
        provider(first.addr().port(), 0, None, &downloads),
        provider(second.addr().port(), 0, None, &downloads),
    ]);

    // A provider's id is its place in the client, the stalled one here is the first.
    client
        .provider_hedge(&corpus.articles[0].message_id, None, None, Some(0))
        .await
        .unwrap();
    assert_eq!(
        (first.body_commands(), second.body_commands()),
        (0, 1),
        "the stalled provider is not asked again"
    );

    // Without the hint the race starts where the walk starts, as before.
    client
        .provider_hedge(&corpus.articles[1].message_id, None, None, None)
        .await
        .unwrap();
    assert_eq!((first.body_commands(), second.body_commands()), (1, 1));
}

#[tokio::test]
async fn a_hedge_prefers_another_backbone_over_a_sibling_on_the_same_one() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let first = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let sibling = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let other = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(8);
    let client = Client::new([
        provider(first.addr().port(), 0, Some("one"), &downloads),
        provider(sibling.addr().port(), 0, Some("one"), &downloads),
        provider(other.addr().port(), 0, Some("two"), &downloads),
    ]);

    client
        .provider_hedge(&corpus.articles[0].message_id, None, None, Some(0))
        .await
        .unwrap();
    assert_eq!(
        (
            first.body_commands(),
            sibling.body_commands(),
            other.body_commands()
        ),
        (0, 0, 1),
        "a backbone stores the same articles, so the race asks another one"
    );
}

#[tokio::test]
async fn a_hedge_does_not_reach_into_a_fallback_level() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let first = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let fallback = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(8);
    let port = first.addr().port();
    // The first level's only connection is taken; the free provider is a fallback level.
    let client = Arc::new(Client::new([
        Provider {
            pool: single_connection(port, 1, &downloads),
            ..provider(port, 0, None, &downloads)
        },
        provider(fallback.addr().port(), 1, None, &downloads),
    ]));
    let id = corpus.articles[0].message_id.clone();
    let (arrived, release) = first.hold_article(&id);
    let fetch = tokio::spawn({
        let (client, id) = (Arc::clone(&client), id.clone());
        async move { body(&client, &id).await.map(drop) }
    });
    arrived.await.unwrap();
    let size = u32::try_from(ARTICLE_SIZE).unwrap();

    assert!(!client.can_hedge(size, None), "no room on the first level");
    assert!(
        !client.can_hedge(size, Some(0)),
        "a race stays on its level: a fallback provider is asked only after a miss"
    );
    release.send(()).unwrap();
    fetch.await.unwrap().unwrap();
    assert_eq!(fallback.body_commands(), 0);
}

/// Two backbones. The first (id 0) has a spare connection but lacks article 0; the second
/// (id 1) has a single connection that is busy with a held fetch of article 0.
async fn one_ready_one_busy() -> (
    Arc<Client>,
    Corpus,
    LoopbackServer,
    LoopbackServer,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let corpus = Corpus::generate(1025, 3, ARTICLE_SIZE);
    let ready = LoopbackServer::start(corpus.articles[1..].to_vec())
        .await
        .unwrap();
    let busy = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(8);
    let port = busy.addr().port();
    let client = Arc::new(Client::new([
        provider(ready.addr().port(), 0, Some("one"), &downloads),
        Provider {
            pool: single_connection(port, 1, &downloads),
            ..provider(port, 0, Some("two"), &downloads)
        },
    ]));
    let id = corpus.articles[0].message_id.clone();
    let (arrived, release) = busy.hold_article(&id);
    let fetch = tokio::spawn({
        let client = Arc::clone(&client);
        async move {
            body(&client, &id).await.map(drop).unwrap();
        }
    });
    arrived.await.unwrap();
    (client, corpus, ready, busy, release, fetch)
}

#[tokio::test]
async fn a_hedge_asks_a_provider_that_can_start_before_one_that_would_make_it_wait() {
    let (client, corpus, ready, busy, release, fetch) = one_ready_one_busy().await;
    let size = u32::try_from(ARTICLE_SIZE).unwrap();
    let before = (ready.body_commands(), busy.body_commands());

    // The stalled fetch is on the first provider. Another backbone is preferred, but the
    // only one's connection is busy: the race goes to the stalled provider's spare socket
    // instead of waiting for it.
    assert!(client.can_hedge(size, Some(0)));
    tokio::time::timeout(
        Duration::from_secs(5),
        client.provider_hedge(&corpus.articles[1].message_id, None, None, Some(0)),
    )
    .await
    .expect("the hedge does not queue behind the busy provider")
    .unwrap();
    assert_eq!(
        (
            ready.body_commands() - before.0,
            busy.body_commands() - before.1
        ),
        (1, 0)
    );

    release.send(()).unwrap();
    fetch.await.unwrap();
}

#[tokio::test]
async fn an_idle_other_backbone_still_comes_first() {
    // Both providers can start at once: the diversion rank decides, as before.
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let first = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let other = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(8);
    let client = Client::new([
        provider(first.addr().port(), 0, Some("one"), &downloads),
        provider(other.addr().port(), 0, Some("two"), &downloads),
    ]);
    client
        .provider_hedge(&corpus.articles[0].message_id, None, None, Some(0))
        .await
        .unwrap();
    assert_eq!((first.body_commands(), other.body_commands()), (0, 1));
}

#[tokio::test]
async fn a_hedge_does_not_count_a_provider_known_to_lack_the_article() {
    let (client, corpus, ready, _busy, release, fetch) = one_ready_one_busy().await;
    let size = u32::try_from(ARTICLE_SIZE).unwrap();
    let lacking = corpus.articles[0].message_id.as_str();
    assert!(
        client.can_hedge(size, None),
        "the first provider has a spare connection"
    );
    // The held fetch's walk met the first provider's miss and remembered it, so a hedge
    // for article 0 would skip that provider; only the busy one is left.
    assert!(!client.can_hedge_for(Some(lacking), size, None));
    // Another article is not affected.
    assert!(client.can_hedge_for(Some(&corpus.articles[1].message_id), size, None));
    assert_eq!(ready.body_commands(), 1, "the miss was a real BODY command");

    release.send(()).unwrap();
    fetch.await.unwrap();
}

fn single_connection(port: u16, depth: usize, downloads: &Arc<Downloads>) -> Pool {
    let endpoint = Endpoint::new(
        "127.0.0.1",
        port,
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 1,
        pipeline_depth: depth,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    Pool::new(endpoint, config, Arc::clone(downloads)).unwrap()
}

#[tokio::test]
async fn a_large_article_takes_a_whole_depth_of_permits() {
    let large = Corpus::generate(1025, 1, 2_097_152);
    let impairment = Impairment {
        bandwidth: Some(2_000_000),
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(large.articles.clone(), impairment)
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let held = Arc::new(AtomicUsize::new(0));
    let plain = provider(server.addr().port(), 0, None, &downloads);
    let client = Arc::new(Client::new([Provider {
        pool: single_connection(server.addr().port(), 8, &downloads).with_weight_large(true),
        ..plain
    }]));
    let probe = Probe {
        trace: None,
        wait: None,
        watch: None,
        segment: 0,
        hedge: false,
        size: 2_097_152,
        held: Some(Arc::clone(&held)),
    };
    let fetch = tokio::spawn({
        let (client, id) = (Arc::clone(&client), large.articles[0].message_id.clone());
        async move {
            client
                .body(&id, Workload::Stream, Some(&probe))
                .await
                .map(drop)
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        downloads.available_permits(),
        8,
        "not ceil(size / 1 MB) = 3"
    );
    assert_eq!(
        held.load(Ordering::Relaxed),
        8,
        "the probe counts the slots it holds"
    );
    fetch.await.unwrap().unwrap();
    assert_eq!(downloads.available_permits(), 16);
    assert_eq!(held.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn playback_finds_a_connection_imports_leave_free() {
    let large = Corpus::generate(1025, 1, 4_000_000);
    let small = Corpus::generate(1025, 1, ARTICLE_SIZE);
    for (max_connections, workload) in [(4, Workload::Queue), (10, Workload::Health)] {
        let ids: Vec<_> = (0..max_connections + 2)
            .map(|index| format!("background-{index}@loopback"))
            .collect();
        let mut articles = vec![small.articles[0].clone()];
        for id in &ids {
            let mut article = large.articles[0].clone();
            article.message_id.clone_from(id);
            articles.push(article);
        }
        let impairment = Impairment {
            bandwidth: Some(2_000_000),
            ..Impairment::default()
        };
        let server = LoopbackServer::start_impaired(articles, impairment)
            .await
            .unwrap();
        let port = server.addr().port();
        let downloads = Downloads::new(max_connections * 2);
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let client = Arc::new(Client::new([Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            ..provider(port, 0, None, &downloads)
        }]));
        let mut busy = tokio::task::JoinSet::new();
        for id in &ids {
            let (client, id) = (Arc::clone(&client), id.clone());
            busy.spawn(async move { client.body(&id, workload, None).await.map(drop) });
        }
        tokio::time::timeout(Duration::from_millis(600), async {
            while client.stats()[0].busy != ids.len() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            downloads.available_permits(),
            max_connections * 2 - ids.len()
        );
        let background_connections = client.stats()[0].connections.len();

        let started = std::time::Instant::now();
        let received = body(&client, &small.articles[0].message_id).await.unwrap();
        let elapsed = started.elapsed();
        eprintln!("{max_connections} connections: playback response took {elapsed:?}");
        assert!(
            elapsed < Duration::from_millis(600),
            "playback queued behind background BODYs: {elapsed:?}"
        );
        assert_eq!(received.data, small.data);
        assert_eq!(background_connections, max_connections - 1);
        tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(task) = busy.join_next().await {
                task.unwrap().unwrap();
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn pipelined_requests_count_once_per_connection() {
    let corpus = Corpus::generate(1025, 4, 2_000_000);
    let impairment = Impairment {
        bandwidth: Some(2_000_000),
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(corpus.articles.clone(), impairment)
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Arc::new(Client::new([provider(
        server.addr().port(),
        0,
        None,
        &downloads,
    )]));
    let mut busy = tokio::task::JoinSet::new();
    for article in &corpus.articles {
        let (client, id) = (Arc::clone(&client), article.message_id.clone());
        busy.spawn(async move { client.body(&id, Workload::Queue, None).await.map(drop) });
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    let stats = &client.stats()[0];
    assert_eq!((stats.busy, stats.active), (4, 2));
    for connection in &stats.connections {
        assert_eq!(
            (connection.phase, connection.requests),
            (Phase::Transfer, 2),
            "{connection:?}"
        );
        assert!(connection.since_byte.unwrap() < Duration::from_millis(200));
    }
    assert_eq!(stats.connections.len(), 2);
    while let Some(task) = busy.join_next().await {
        task.unwrap().unwrap();
    }
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn used_up_quota_falls_back_and_is_never_forced() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let port = server.addr().port();
    let downloads = Downloads::new(16);
    let usage = Arc::new(Usage::default());
    usage.set_cap(Some(1));
    let metered = || {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap()
        .with_usage(Arc::clone(&usage));
        let config = PoolConfig {
            max_connections: 1,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            key: "metered".to_owned(),
            ..provider(port, 0, None, &downloads)
        }
    };
    let client = Client::new([metered(), provider(port, 1, None, &downloads)]);

    body(&client, &corpus.articles[0].message_id).await.unwrap();
    assert!(
        usage.used() > ARTICLE_SIZE as u64,
        "socket bytes are counted"
    );
    assert!(usage.exhausted());
    body(&client, &corpus.articles[1].message_id).await.unwrap();
    let stats = client.stats();
    assert_eq!(stats[0].workloads[0].attempts[0], 1);
    assert_eq!(
        stats[1].workloads[0].attempts[0], 1,
        "the fallback served it"
    );

    client.replace([metered()]);
    assert!(matches!(
        body(&client, &corpus.articles[0].message_id).await,
        Err(Error::QuotaExhausted)
    ));
}

#[tokio::test]
#[allow(clippy::significant_drop_tightening)] // False positive: the client is used to the end.
async fn exhausted_provider_does_not_mask_not_found_or_corrupt_answers() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let missing_id = &corpus.articles[0].message_id;
    let other_id = &corpus.articles[1].message_id;

    let mut corrupt_article = corpus.articles[0].clone();
    let at = corrupt_article
        .wire
        .windows(7)
        .position(|w| w == b"pcrc32=")
        .unwrap()
        + 7;
    corrupt_article.wire[at] = if corrupt_article.wire[at] == b'0' {
        b'1'
    } else {
        b'0'
    };

    let full = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let empty = LoopbackServer::start([]).await.unwrap();
    let corrupt = LoopbackServer::start([corrupt_article]).await.unwrap();
    let refusing = LoopbackServer::start([]).await.unwrap();
    refusing.refuse_logins(Some("481 Authentication failed"));

    let downloads = Downloads::new(16);
    let exhausted_usage = Arc::new(Usage::default());
    exhausted_usage.set_cap(Some(1));
    exhausted_usage.set_used(1);

    let metered = |server: &LoopbackServer, key: &str, priority: u32, usage: &Arc<Usage>| {
        let port = server.addr().port();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap()
        .with_usage(Arc::clone(usage));
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            key: key.to_owned(),
            ..provider(port, priority, None, &downloads)
        }
    };

    // 1. Exhausted provider + healthy 430 gives NotFound for BODY, STAT, and remembered misses.
    let client = Client::new([
        metered(&full, "quota", 0, &exhausted_usage),
        provider(empty.addr().port(), 1, None, &downloads),
    ]);
    assert!(matches!(
        body(&client, missing_id).await,
        Err(Error::NotFound)
    ));
    assert_eq!(full.body_commands(), 0);
    assert_eq!(empty.body_commands(), 1);
    assert!(matches!(
        client.stat(missing_id, Workload::Health, None).await,
        Err(Error::NotFound)
    ));
    // Second BODY hits the remembered-miss cache without asking the healthy server again.
    assert!(matches!(
        body(&client, missing_id).await,
        Err(Error::NotFound)
    ));
    assert_eq!(empty.body_commands(), 1);

    // Migration cannot commit a permanent skip based on that cached miss.
    assert!(matches!(
        client.migration_body(missing_id).await,
        Err(Error::QuotaExhausted)
    ));
    // Neither can a repair, while other provider-only reads keep the plain answer.
    std::assert_matches!(
        client.repair_body(missing_id, None, None, None).await,
        Err(Error::PartialQuota(answer)) if matches!(*answer, Error::NotFound)
    );
    std::assert_matches!(
        client
            .provider_body_within(missing_id, Workload::Health, None, None)
            .await,
        Err(Error::NotFound)
    );
    assert_eq!(empty.body_commands(), 1);
    assert_eq!(full.body_commands(), 0);

    // A later sibling's 430 covers the exhausted provider's backbone too.
    let mut exhausted = metered(&full, "quota", 0, &exhausted_usage);
    exhausted.backbone = Some("shared".into());
    let client = Client::new([
        exhausted,
        provider(empty.addr().port(), 1, Some("shared"), &downloads),
    ]);
    assert!(matches!(
        client.migration_body(missing_id).await,
        Err(Error::NotFound)
    ));
    assert_eq!(empty.body_commands(), 2);
    assert_eq!(full.body_commands(), 0);

    // 2. Exhausted provider + healthy corrupt copy returns the corrupt error, not Unavailable.
    let client = Client::new([
        metered(&full, "quota", 0, &exhausted_usage),
        provider(corrupt.addr().port(), 1, None, &downloads),
    ]);
    assert!(matches!(
        body(&client, missing_id).await,
        Err(Error::CrcMismatch { .. })
    ));
    assert_eq!(full.body_commands(), 0);
    assert_eq!(corrupt.body_commands(), 1);
    assert!(matches!(
        client.migration_body(missing_id).await,
        Err(Error::QuotaExhausted)
    ));
    std::assert_matches!(
        client.repair_body(missing_id, None, None, None).await,
        Err(Error::PartialQuota(answer)) if matches!(*answer, Error::CrcMismatch { .. })
    );
    assert_eq!(corrupt.body_commands(), 3);
    assert_eq!(full.body_commands(), 0);

    // 3. Multiple exhausted providers with no healthy provider return QuotaExhausted.
    let client = Client::new([
        metered(&full, "quota-a", 0, &exhausted_usage),
        metered(&empty, "quota-b", 1, &exhausted_usage),
    ]);
    assert!(matches!(
        body(&client, missing_id).await,
        Err(Error::QuotaExhausted)
    ));

    // 4. Lone exhausted provider with a remembered miss still returns NotFound for that id,
    //    and QuotaExhausted for an unremembered id.
    let single_usage = Arc::new(Usage::default());
    single_usage.set_cap(Some(100));
    let client = Client::new([metered(&empty, "lone", 0, &single_usage)]);
    assert!(matches!(
        body(&client, missing_id).await,
        Err(Error::NotFound)
    ));
    single_usage.set_used(100);
    assert!(matches!(
        body(&client, missing_id).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        body(&client, other_id).await,
        Err(Error::QuotaExhausted)
    ));

    // 5. Exhausted provider + healthy 430 + login-paused provider still returns Unavailable.
    let credentials = infinidysk_nntp::Credentials {
        username: "user".into(),
        password: "secret".into(),
    };
    let endpoint = Endpoint::new(
        "127.0.0.1",
        refusing.addr().port(),
        TlsMode::Plain,
        Some(credentials),
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let mut paused = metered(&refusing, "paused", 1, &exhausted_usage);
    paused.pool = Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap();
    let client = Client::new([
        metered(&full, "quota", 0, &exhausted_usage),
        provider(empty.addr().port(), 1, None, &downloads),
        paused,
    ]);
    assert!(matches!(
        body(&client, missing_id).await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
async fn warm_keeps_the_floor_only_where_eligible_and_never_during_a_lease() {
    let servers = [
        LoopbackServer::start([]).await.unwrap(),
        LoopbackServer::start([]).await.unwrap(),
        LoopbackServer::start([]).await.unwrap(),
    ];
    let downloads = Downloads::new(16);
    let used_up = Arc::new(Usage::default());
    used_up.set_cap(Some(1));
    used_up.set_used(1);
    let floored = |server: &LoopbackServer, priority, floor, usage: Option<&Arc<Usage>>| {
        let port = server.addr().port();
        let mut endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        if let Some(usage) = usage {
            endpoint = endpoint.with_usage(Arc::clone(usage));
        }
        let config = PoolConfig {
            max_connections: 4,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: floor,
        };
        Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            ..provider(port, priority, None, &downloads)
        }
    };
    let client = Client::new([
        floored(&servers[0], 0, 2, None),
        floored(&servers[1], 0, 2, Some(&used_up)),
        floored(&servers[2], 1, 0, None),
    ]);
    let open = || servers.each_ref().map(LoopbackServer::open_connections);
    let settle = |want: [usize; 3]| async move {
        for _ in 0..100 {
            if open() == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(open(), want);
    };

    client.warm().await;
    settle([2, 0, 0]).await;

    let primary = servers[0].addr().port().to_string();
    let lease = client
        .exclusive(&primary, Duration::from_secs(1))
        .await
        .unwrap();
    settle([0, 0, 0]).await;
    client.warm().await;
    settle([0, 0, 0]).await;

    drop(lease);
    client.warm().await;
    settle([2, 0, 0]).await;
}

#[tokio::test]
async fn exclusive_all_drains_every_pool_and_restores_all_warm_floors() {
    let servers = [
        LoopbackServer::start([]).await.unwrap(),
        LoopbackServer::start([]).await.unwrap(),
    ];
    let downloads = Downloads::new(16);
    let floored = |server: &LoopbackServer, floor| {
        let port = server.addr().port();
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
            idle_timeout: Duration::from_secs(5),
            min_connections: floor,
        };
        Provider {
            pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
            ..provider(port, 0, None, &downloads)
        }
    };
    let client = Client::new([floored(&servers[0], 2), floored(&servers[1], 1)]);
    let open = || servers.each_ref().map(LoopbackServer::open_connections);
    let settle = |want: [usize; 2]| async move {
        for _ in 0..100 {
            if open() == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(open(), want);
    };

    client.warm().await;
    settle([2, 1]).await;
    let lease = client.exclusive_all(Duration::from_secs(1)).await.unwrap();
    settle([0, 0]).await;
    assert_eq!(
        servers.each_ref().map(LoopbackServer::quit_commands),
        [2, 1]
    );
    client.warm().await;
    settle([0, 0]).await;

    drop(lease);
    client.warm().await;
    settle([2, 1]).await;
}

#[tokio::test]
async fn exclusive_all_timeout_leaves_no_lease_and_opens_no_more_connections() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let downloads = Downloads::new(16);
    let client = Arc::new(Client::new([provider(
        server.addr().port(),
        0,
        None,
        &downloads,
    )]));
    let (arrived, release) = server.hold_article(&corpus.articles[0].message_id);
    let running = tokio::spawn({
        let client = Arc::clone(&client);
        let id = corpus.articles[0].message_id.clone();
        async move { client.body(&id, Workload::Queue, None).await }
    });
    arrived.await.unwrap();

    let lease = client.exclusive_all(Duration::from_millis(50)).await;
    assert!(lease.is_none(), "a busy pool must not yield a lease");
    drop(lease);
    assert_eq!(server.open_connections(), 1);
    assert_eq!(server.peak_connections(), 1);
    assert_eq!(server.body_commands(), 1);

    release.send(()).unwrap();
    running.await.unwrap().unwrap();
    let lease = client.exclusive_all(Duration::from_secs(1)).await.unwrap();
    for _ in 0..100 {
        if server.open_connections() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(server.open_connections(), 0);
    assert_eq!(server.peak_connections(), 1);
    drop(lease);
}

#[tokio::test]
async fn background_connects_that_fail_are_counted_without_a_trip() {
    let dead = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let downloads = Downloads::new(16);
    let endpoint = Endpoint::new(
        "127.0.0.1",
        dead,
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 2,
        pipeline_depth: 2,
        idle_timeout: Duration::from_secs(5),
        min_connections: 2,
    };
    let client = Client::new([Provider {
        pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
        ..provider(dead, 0, None, &downloads)
    }]);

    client.warm().await;
    let stats = &client.stats()[0];
    assert_eq!((stats.connect_failures, stats.trips), (2, 0));
    assert!(stats.open_for.is_none());
}

#[tokio::test]
async fn requests_during_the_connect_backoff_count_one_connect_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&accepts);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = stream.write_all(b"502 service unavailable\r\n").await;
        }
    });
    let client = Client::new([provider(port, 0, None, &Downloads::new(16))]);

    for _ in 0..21 {
        assert!(body(&client, "a@test").await.is_err());
    }
    let stats = &client.stats()[0];
    assert_eq!(accepts.load(Ordering::SeqCst), 1);
    assert_eq!(stats.connect_failures, 1);
    assert_eq!(
        stats.workloads[0].failed, 21,
        "every caller still saw its failure"
    );
}

fn limited_provider(
    port: u16,
    max_connections: usize,
    min_connections: usize,
    downloads: &Arc<Downloads>,
) -> Provider {
    let endpoint = Endpoint::new(
        "127.0.0.1",
        port,
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(5),
        min_connections,
    };
    Provider {
        pool: Pool::new(endpoint, config, Arc::clone(downloads)).unwrap(),
        key: port.to_string(),
        name: port.to_string(),
        priority: 0,
        backbone: None,
    }
}

/// Failed requests the provider's counters hold for every workload.
fn failed(client: &Client) -> u64 {
    client
        .stats()
        .iter()
        .flat_map(|p| p.workloads.iter())
        .map(|w| w.failed)
        .sum()
}

#[tokio::test]
async fn saving_settings_keeps_the_provider_within_its_connection_limit() {
    let corpus = Corpus::generate(1025, 3, ARTICLE_SIZE);
    // A third socket would be turned away, as a provider does with a 502.
    let server = LoopbackServer::start_limited(corpus.articles.clone(), 2)
        .await
        .unwrap();
    let port = server.addr().port();
    let downloads = Downloads::new(8);
    let client = Arc::new(Client::new([limited_provider(port, 2, 0, &downloads)]));
    let ids: Vec<String> = corpus
        .articles
        .iter()
        .map(|a| a.message_id.clone())
        .collect();
    let (arrived_a, release_a) = server.hold_article(&ids[0]);
    let (arrived_b, release_b) = server.hold_article(&ids[1]);
    let fetch = |id: String| {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.body(&id, Workload::Stream, None).await })
    };
    let first = fetch(ids[0].clone());
    let second = fetch(ids[1].clone());
    arrived_a.await.unwrap();
    arrived_b.await.unwrap();
    assert_eq!(server.open_connections(), 2);

    // The save replaces the pool while both sockets are busy.
    client.replace([limited_provider(port, 2, 0, &downloads)]);
    let third = fetch(ids[2].clone());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !third.is_finished(),
        "the new pool waits for the sockets of the old one"
    );
    assert_eq!(server.peak_connections(), 2);

    // The old sockets finish their requests, say QUIT, and make room.
    release_a.send(()).unwrap();
    release_b.send(()).unwrap();
    assert!(first.await.unwrap().is_ok());
    assert!(second.await.unwrap().is_ok());
    let third = tokio::time::timeout(Duration::from_secs(5), third)
        .await
        .expect("the new pool opens once the old sockets closed")
        .unwrap();
    assert!(third.is_ok());
    assert_eq!(server.peak_connections(), 2, "never more than the limit");
    assert_eq!(failed(&client), 0);
    assert!(
        server.quit_commands() >= 2,
        "the old sockets said QUIT instead of lingering"
    );
}

#[tokio::test]
async fn a_request_that_reaches_a_replaced_pool_follows_the_settings_to_the_new_one() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let id = corpus.articles[0].message_id.clone();
    // The first provider lacks the article and answers late; the second has it.
    let first = LoopbackServer::start([]).await.unwrap();
    let second = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (first_port, second_port) = (first.addr().port(), second.addr().port());
    let downloads = Downloads::new(4);
    let providers = || {
        [
            provider(first_port, 0, None, &downloads),
            provider(second_port, 1, None, &downloads),
        ]
    };
    let client = Arc::new(Client::new(providers()));
    let (arrived, release) = first.hold_article(&id);
    let request = {
        let (client, id) = (Arc::clone(&client), id.clone());
        tokio::spawn(async move { client.body(&id, Workload::Stream, None).await })
    };
    arrived.await.unwrap();

    // The save lands while the request waits on the first provider. Its walk then
    // reaches the second provider's replaced pool, which turns it away.
    client.replace(providers());
    release.send(()).unwrap();

    let body = tokio::time::timeout(Duration::from_secs(5), request)
        .await
        .expect("the request ends")
        .unwrap()
        .expect("the current second provider answers");
    assert_eq!(body.data.as_ref(), corpus.data.as_slice());
    assert_eq!(failed(&client), 0, "a replaced pool is no provider failure");
}

#[tokio::test]
async fn warming_after_a_save_waits_for_the_old_sockets_and_fills_the_floor() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start_limited(corpus.articles.clone(), 2)
        .await
        .unwrap();
    let port = server.addr().port();
    let downloads = Downloads::new(4);
    let client = Client::new([limited_provider(port, 2, 2, &downloads)]);
    client.warm().await;
    assert_eq!(server.open_connections(), 2);

    client.replace([limited_provider(port, 2, 2, &downloads)]);
    tokio::time::timeout(Duration::from_secs(10), client.warm_after_retire())
        .await
        .expect("warming ends");
    assert_eq!(server.peak_connections(), 2, "old and new never overlap");
    assert_eq!(server.open_connections(), 2, "the new pool has its floor");
}

#[tokio::test]
async fn a_repair_storage_outage_falls_back_to_providers_and_is_never_a_miss() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let client = Client::new([provider(server.addr().port(), 0, None, &Downloads::new(1))]);
    client.set_repairs(Box::new(|_| {
        Some(Box::pin(async { Err(Error::RepairUnavailable) }))
    }));
    let present = &corpus.articles[0].message_id;
    for workload in [Workload::Health, Workload::Stream, Workload::Queue] {
        // A provider's copy still serves a named article.
        let body = client.body(present, workload, None).await.unwrap();
        assert_eq!(body.data.as_ref(), &corpus.data[..]);
        client.stat(present, workload, None).await.unwrap();
        // A provider miss never stands in for the repair: Health stays inconclusive.
        assert!(matches!(
            client
                .body(
                    &format!("missing-body-{}@test", workload.label()),
                    workload,
                    None
                )
                .await,
            Err(Error::RepairUnavailable)
        ));
        assert!(matches!(
            client
                .stat(
                    &format!("missing-stat-{}@test", workload.label()),
                    workload,
                    None
                )
                .await,
            Err(Error::RepairUnavailable)
        ));
    }
    assert!(matches!(
        client.hedge("missing-hedge@test", None, None, None).await,
        Err(Error::RepairUnavailable)
    ));
    // The outage never reaches the provider's breaker or failure counters.
    let stats = &client.stats()[0];
    assert_eq!((stats.trips, stats.connect_failures), (0, 0));
    assert!(stats.workloads.iter().all(|w| w.failed == 0));
}
