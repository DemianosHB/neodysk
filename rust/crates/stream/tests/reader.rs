#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::io::SeekFrom;
use std::sync::Arc;
use std::time::Duration;

use infinidysk_core::trace::{Event, Step, Trace};
use infinidysk_core::wait::{Stage, Watch};
use infinidysk_nntp::{Client, Downloads, Endpoint, Expect, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_stream::{
    Budget, Cache, CacheConfig, ConnectionCap, DiskConfig, Fault, Filler, Gaps, Layout, Report,
    Segment, SegmentReader,
};
use infinidysk_testkit::{Corpus, Impairment, LoopbackServer};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const ARTICLE_SIZE: usize = 16 * 1024;
const MISSING: usize = 5;

/// Bulk work reads one segment at a time on one connection: an extraction must not open
/// the window a player uses (#473).
#[tokio::test]
async fn a_bulk_reader_keeps_one_segment_and_one_connection_in_flight() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 8).with_bulk();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, corpus.data);
    assert_eq!(
        server.peak_connections(),
        1,
        "a bulk read opens no parallel window"
    );
}

#[tokio::test]
async fn waiting_segment_admission_leaves_memory_for_other_readers() {
    let client = Arc::new(Client::new([]));
    let cache = Arc::new(Cache::new(true, 1024));
    cache.insert(
        "admission@test",
        &kept(0, bytes::Bytes::from_static(b"new")),
    );
    let budget = Budget::new(3);
    let layout = Arc::new(Layout::new(vec![Segment {
        message_id: "admission@test".into(),
        size: 3,
        expect: None,
        trusted: false,
    }]));
    let make_reader = || {
        SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 1)
            .with_cache(Arc::clone(&cache))
            .with_budget(budget.clone())
    };
    let entered = Arc::new(tokio::sync::Notify::new());
    let (release, waiting) = tokio::sync::watch::channel(false);
    let mut blocked = make_reader().with_access(Arc::new({
        let entered = Arc::clone(&entered);
        move |_| {
            let (entered, mut waiting) = (Arc::clone(&entered), waiting.clone());
            Box::pin(async move {
                entered.notify_one();
                while !*waiting.borrow_and_update() {
                    waiting.changed().await.map_err(std::io::Error::other)?;
                }
                Ok(())
            })
        }
    }));
    let blocked = tokio::spawn(async move {
        let mut bytes = Vec::new();
        blocked.read_to_end(&mut bytes).await.unwrap();
        bytes
    });
    tokio::time::timeout(Duration::from_secs(1), entered.notified())
        .await
        .unwrap();
    assert_eq!(budget.available(), 3, "a waiting reader holds no memory");
    {
        let mut free = make_reader();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), free.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, b"new");
    }
    release.send_replace(true);
    assert_eq!(blocked.await.unwrap(), b"new");
}

#[tokio::test]
async fn segment_admission_covers_cache_hits_and_known_hole_filler() {
    for known_hole in [false, true] {
        let client = Arc::new(Client::new([]));
        let cache = Arc::new(Cache::new(true, 1024));
        cache.insert(
            "admission@test",
            &kept(0, bytes::Bytes::from_static(b"old")),
        );
        let gaps = Arc::new(Gaps::default());
        if known_hole {
            gaps.refresh([0].into_iter().collect(), false);
        }
        let mut reader = SegmentReader::new(
            client,
            Arc::new(Layout::new(vec![Segment {
                message_id: "admission@test".into(),
                size: 3,
                expect: None,
                trusted: false,
            }])),
            1,
        )
        .with_cache(cache)
        .with_gaps(gaps)
        .with_access(Arc::new(|id| {
            Box::pin(async move {
                assert_eq!(id, "admission@test");
                Err(std::io::Error::other("publication blocks old bytes"))
            })
        }));
        let mut bytes = Vec::new();
        let error = reader.read_to_end(&mut bytes).await.unwrap_err();
        assert!(error.to_string().contains("publication blocks old bytes"));
        assert_eq!(bytes, [] as [u8; 0]);
    }
}

#[tokio::test]
async fn omitted_articles_keep_separate_source_keys_and_never_use_an_empty_id_cache_entry() {
    use infinidysk_core::{BlobId, ByteRange, repair::Omitted};
    use infinidysk_nntp::{Body, RepairKey};
    let first = Omitted {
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
    let second = Omitted {
        set: [3; 16],
        ..first
    };
    let missing = Omitted {
        nzb: BlobId::new(),
        ..first
    };
    let client = Arc::new(Client::new([]));
    client.set_repairs(Box::new(move |key| {
        let RepairKey::Omitted(key) = key else {
            return None;
        };
        let data = if *key == first {
            b"abc"
        } else if *key == second {
            b"def"
        } else {
            return None;
        };
        Some(Box::pin(async {
            Ok(Some(Body {
                announced: data.len() as u64,
                data: bytes::Bytes::from_static(data),
                offset: 100,
                file_size: 200,
                part: Some(2),
                total: Some(3),
            }))
        }))
    }));
    let layout = Arc::new(
        Layout::new(
            (0..3)
                .map(|_| Segment {
                    message_id: String::new(),
                    size: 3,
                    expect: Some(Expect::at(100)),
                    trusted: true,
                })
                .collect(),
        )
        .with_omitted([(0, first), (1, second), (2, missing)])
        .unwrap(),
    );
    let cache = Arc::new(Cache::new(true, 1_000_000));
    cache.insert("", &kept(0, bytes::Bytes::from_static(b"bad")));
    for known in [false, true] {
        let gaps = Arc::new(Gaps::default());
        if known {
            gaps.refresh([0, 1, 2].into_iter().collect(), false);
        }
        let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 3)
            .with_cache(Arc::clone(&cache))
            .with_gaps(gaps);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"abcdef\0\0\0");
    }
    let mut reader = SegmentReader::new(client, layout, 3)
        .with_cache(cache)
        .with_strict();
    let mut bytes = Vec::new();
    assert!(reader.read_to_end(&mut bytes).await.is_err());
    assert_eq!(bytes, b"abcdef");
}

#[tokio::test]
async fn a_repaired_article_is_never_padded_to_fit_stale_layout_sizes() {
    // A provider that lacks the article: an outage would be transient, not a bad repair.
    let server = LoopbackServer::start([]).await.unwrap();
    let (client, _) = setup(&Corpus::generate(1025, 1, ARTICLE_SIZE), &server);
    client.set_repairs(Box::new(|_| {
        Some(Box::pin(async {
            Ok(Some(infinidysk_nntp::Body {
                announced: 3,
                data: bytes::Bytes::from_static(b"abc"),
                offset: 0,
                file_size: 3,
                part: None,
                total: None,
            }))
        }))
    }));
    let layout = Arc::new(Layout::new(vec![Segment {
        message_id: "repair@loopback".into(),
        size: 4,
        expect: Some(Expect::at(0)),
        trusted: true,
    }]));
    for cached in [false, true] {
        let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 1);
        if cached {
            reader = reader.with_cache(Arc::new(Cache::new(true, 1_000_000)));
        }
        let error = reader.read_to_end(&mut Vec::new()).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }
}

#[tokio::test]
async fn repaired_articles_beat_cached_bytes_and_known_holes_in_order() {
    for (cached, known, strict, disk) in [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, false, false),
        (false, true, true, false),
        (true, false, false, true),
    ] {
        let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
        let served = corpus
            .articles
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (i != MISSING).then_some(a.clone()));
        let server = LoopbackServer::start(served).await.unwrap();
        let (client, layout) = setup(&corpus, &server);
        let id = corpus.articles[MISSING].message_id.clone();
        let body = infinidysk_nntp::Body {
            announced: ARTICLE_SIZE as u64,
            data: bytes::Bytes::copy_from_slice(
                &corpus.data[MISSING * ARTICLE_SIZE..(MISSING + 1) * ARTICLE_SIZE],
            ),
            offset: (MISSING * ARTICLE_SIZE) as u64,
            file_size: corpus.data.len() as u64,
            part: Some(6),
            total: Some(12),
        };
        let repaired_id = id.clone();
        client.set_repairs(Box::new(move |id| {
            if !matches!(id, infinidysk_nntp::RepairKey::Article(id) if id == repaired_id) {
                return None;
            }
            let body = body.clone();
            Some(Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(Some(body))
            }))
        }));
        let cache = Arc::new(Cache::new(!disk, 1_000_000));
        let dir = std::env::temp_dir().join(format!(
            "infinidysk-repair-cache-{}",
            infinidysk_core::ItemId::new()
        ));
        if disk {
            cache
                .configure(&CacheConfig {
                    memory_enabled: false,
                    memory_bytes: 1_000_000,
                    disk: Some(DiskConfig {
                        dir: dir.clone(),
                        max_bytes: 1_000_000,
                        max_age: Duration::from_secs(3600),
                        file_mode: None,
                        edge_bytes: 0,
                    }),
                })
                .await;
        }
        cache.insert(&id, &kept(0, bytes::Bytes::from(vec![9; ARTICLE_SIZE])));
        if disk {
            tokio::time::timeout(Duration::from_secs(5), async {
                while cache.stats().disk.is_none_or(|s| s.items != 1) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        let gaps = Arc::new(Gaps::default());
        if known {
            gaps.refresh([MISSING].into_iter().collect(), true);
        }
        let mut reader = SegmentReader::new(client, layout, 8)
            .with_gaps(gaps)
            .with_budget(Budget::new(4 * ARTICLE_SIZE));
        if cached {
            reader = reader.with_cache(Arc::clone(&cache));
        }
        if strict {
            reader = reader.with_strict();
        }
        let mut actual = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), reader.read_to_end(&mut actual))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(actual, corpus.data);
        assert_eq!(server.body_commands(), 11);
        if disk {
            drop(reader);
            tokio::time::timeout(Duration::from_secs(5), async {
                while cache.stats().disk.is_none_or(|s| s.items != 12) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            drop(cache);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[tokio::test]
async fn reads_and_seeks_across_segments_zero_filling_missing_ones() {
    let corpus = Corpus::generate(1025, 24, ARTICLE_SIZE);
    let mut served = corpus.articles.clone();
    served.remove(MISSING);
    let server = LoopbackServer::start(served).await.unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut expected = corpus.data.clone();
    expected[MISSING * ARTICLE_SIZE..(MISSING + 1) * ARTICLE_SIZE].fill(0);

    let mut reader = SegmentReader::new(client, layout, 8);
    let mut all = Vec::new();
    reader.read_to_end(&mut all).await.unwrap();
    assert!(all == expected, "sequential read");

    // Backwards out of the window, forwards inside it, far forwards, from the end.
    for (seek, len) in [
        (
            SeekFrom::Start(2 * ARTICLE_SIZE as u64 + 7),
            3 * ARTICLE_SIZE,
        ),
        (SeekFrom::Current(i64::try_from(ARTICLE_SIZE).unwrap()), 100),
        (SeekFrom::Start(20 * ARTICLE_SIZE as u64 - 1), 2),
        (SeekFrom::End(-100), 100),
    ] {
        let pos = usize::try_from(reader.seek(seek).await.unwrap()).unwrap();
        let mut buf = vec![0; len];
        reader.read_exact(&mut buf).await.unwrap();
        assert!(buf == expected[pos..pos + len], "read at {pos}");
    }
    assert_eq!(reader.read(&mut [0; 8]).await.unwrap(), 0, "end of file");

    let (client, layout) = setup(&corpus, &server);
    let mut strict = SegmentReader::new(client, layout, 8).with_strict();
    let mut head = vec![0; MISSING * ARTICLE_SIZE];
    strict.read_exact(&mut head).await.unwrap();
    assert_eq!(head, corpus.data[..head.len()]);
    assert!(
        strict.read(&mut [0; 8]).await.is_err(),
        "strict reads fail instead of zero-filling"
    );

    let (client, layout) = setup(&corpus, &server);
    let mut ts = SegmentReader::new(client, layout, 8).with_filler(Filler::Ts188);
    let mut all = Vec::new();
    ts.read_to_end(&mut all).await.unwrap();
    let gap = MISSING * ARTICLE_SIZE;
    assert_eq!(
        all[gap..gap + ARTICLE_SIZE],
        Filler::Ts188.fill(gap as u64, ARTICLE_SIZE),
        "null packets on the file's packet grid"
    );
    assert_eq!(all[..gap], corpus.data[..gap]);
}

#[tokio::test]
async fn a_mapped_filler_lands_null_packets_on_the_served_files_grid() {
    const SKIP: u64 = 100;
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let mut served = corpus.articles.clone();
    served.remove(MISSING);
    let server = LoopbackServer::start(served).await.unwrap();
    let (client, layout) = setup(&corpus, &server);
    // The layout offsets belong to another file; the served one starts 100 bytes in.
    let mut ts = SegmentReader::new(client, layout, 8)
        .with_filler_map(Filler::Ts188, Arc::new(move |at| at.saturating_sub(SKIP)));
    let mut all = Vec::new();
    ts.read_to_end(&mut all).await.unwrap();
    let gap = MISSING * ARTICLE_SIZE;
    let served_at = gap as u64 - SKIP;
    assert_eq!(
        all[gap..gap + ARTICLE_SIZE],
        Filler::Ts188.fill(served_at, ARTICLE_SIZE),
        "null packets on the mapped grid"
    );
    assert_ne!(
        all[gap..gap + ARTICLE_SIZE],
        Filler::Ts188.fill(gap as u64, ARTICLE_SIZE),
        "the layout's own grid would misalign the packets"
    );
}

#[tokio::test]
async fn known_holes_skip_providers_and_too_many_in_a_row_fail() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let gaps = Arc::new(Gaps::default());
    gaps.refresh([3, 4].into(), false);
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 8).with_gaps(Arc::clone(&gaps));
    let mut all = Vec::new();
    reader.read_to_end(&mut all).await.unwrap();
    assert_eq!(server.body_commands(), 10, "known holes are not requested");
    assert!(
        all[3 * ARTICLE_SIZE..5 * ARTICLE_SIZE]
            .iter()
            .all(|&b| b == 0)
    );

    gaps.refresh([3, 4, 5].into(), false);
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 8).with_gaps(gaps);
    assert!(reader.read_to_end(&mut Vec::new()).await.is_err());
}

#[tokio::test]
async fn reading_back_into_the_previous_segment_fetches_nothing_again() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 1);
    let mut buf = vec![0; 2 * ARTICLE_SIZE];
    reader.read_exact(&mut buf).await.unwrap();
    let fetched = server.body_commands();

    reader.seek(SeekFrom::Start(10)).await.unwrap();
    let mut back = vec![0; 100];
    reader.read_exact(&mut back).await.unwrap();
    assert_eq!(back, corpus.data[10..110]);
    assert_eq!(server.body_commands(), fetched);
}

#[tokio::test]
async fn a_short_step_back_keeps_articles_in_flight() {
    for cache_bytes in [
        None,
        Some((ARTICLE_SIZE / 2) as u64),
        Some(64 * ARTICLE_SIZE as u64),
    ] {
        let corpus = Corpus::generate(1025, 32, ARTICLE_SIZE);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let (client, layout) = setup(&corpus, &server);
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = SegmentReader::new(client, layout, 12)
            .with_prewarm(false)
            .with_whole_articles()
            .with_read_ahead_hedges(0)
            .with_trace(Arc::clone(&trace));
        if let Some(bytes) = cache_bytes {
            reader = reader.with_cache(Arc::new(Cache::new(true, bytes)));
        }
        let mut arrivals = Vec::new();
        let mut releases = Vec::new();
        for article in &corpus.articles[8..=10] {
            let (arrived, release) = server.hold_article(&article.message_id);
            arrivals.push(arrived);
            releases.push(release);
        }

        let mut initial = vec![0; 6 * ARTICLE_SIZE];
        reader.read_exact(&mut initial).await.unwrap();
        assert_eq!(initial, corpus.data[..initial.len()]);
        for arrived in arrivals {
            tokio::time::timeout(Duration::from_secs(5), arrived)
                .await
                .expect("several read-ahead articles are in flight")
                .unwrap();
        }

        let before = trace.records().0.len();
        reader
            .seek(SeekFrom::Start(3 * ARTICLE_SIZE as u64))
            .await
            .unwrap();
        let mut back = vec![0; 3 * ARTICLE_SIZE];
        reader.read_exact(&mut back).await.unwrap();
        assert_eq!(back, corpus.data[3 * ARTICLE_SIZE..6 * ARTICLE_SIZE]);

        let records = trace.records();
        assert!(
            !records.0[before..]
                .iter()
                .any(|record| matches!(record.event, Event::Window { .. })),
            "extending the window is not a restart, cache {cache_bytes:?}"
        );
        let queued: Vec<u32> = records.0[before..]
            .iter()
            .filter_map(|record| match record.event {
                Event::Segment {
                    segment,
                    step: Step::Queued,
                    hedge: false,
                } => Some(segment),
                _ => None,
            })
            .collect();
        assert_eq!(
            queued,
            [3, 4, 5],
            "the missed prefix is queued in reader order"
        );

        // Check preservation before the forward read can legitimately ask for another
        // segment. Only the held articles are guaranteed to have reached the server; later
        // read-ahead fetches may still be queued behind them. A slow prepended head may be
        // hedged; that is a duplicate of the re-read, not a cancellation of an article
        // that was already in flight.
        let counts = server.body_counts();
        for (index, article) in corpus.articles.iter().enumerate() {
            let count = counts.get(&article.message_id).copied().unwrap_or(0);
            if (8..=10).contains(&index) {
                assert_eq!(count, 1, "in-flight article {index} was downloaded again");
            } else if (3..6).contains(&index) && cache_bytes != Some(64 * ARTICLE_SIZE as u64) {
                // One initial fetch, one re-read, and at most one head hedge. A large cache
                // may instead serve the re-read from memory, so it needs no exact total.
                assert!(
                    count <= 3,
                    "re-read article {index} fetched {count} times, cache {cache_bytes:?}"
                );
            }
        }

        for release in releases {
            let _ = release.send(());
        }
        reader
            .seek(SeekFrom::Start(6 * ARTICLE_SIZE as u64))
            .await
            .unwrap();
        let mut forward = vec![0; 6 * ARTICLE_SIZE];
        reader.read_exact(&mut forward).await.unwrap();
        assert_eq!(forward, corpus.data[6 * ARTICLE_SIZE..12 * ARTICLE_SIZE]);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, corpus.data[12 * ARTICLE_SIZE..]);

        // The held articles stay in flight through the step back and the forward read: none
        // of them is queued again. A BODY-count comparison here would be racy, because a
        // held fetch released above can still be completing when the forward read reaches
        // it, and a legitimate retry or cache eviction is not a cancellation of the
        // in-flight article. Re-queueing the segment is the direct sign of a second request.
        let requeued: Vec<u32> = trace.records().0[before..]
            .iter()
            .filter_map(|record| match record.event {
                Event::Segment {
                    segment,
                    step: Step::Queued,
                    hedge: false,
                } if (8..=10).contains(&(segment as usize)) => Some(segment),
                _ => None,
            })
            .collect();
        assert!(
            requeued.is_empty(),
            "held articles were queued again: {requeued:?}"
        );
    }
}

/// With a connection cap, the read-ahead still waiting for a connection must not stay ahead
/// of the head the reader steps back to: the next free connection is the head's.
#[tokio::test]
async fn a_short_step_back_takes_the_next_free_connection() {
    for budgeted in [false, true] {
        let corpus = Corpus::generate(1025, 24, ARTICLE_SIZE);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let (client, layout) = setup(&corpus, &server);
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = SegmentReader::new(client, layout, 12)
            .with_prewarm(false)
            .with_whole_articles()
            .with_read_ahead_hedges(0)
            .with_connection_cap(ConnectionCap::new(2))
            .with_trace(Arc::clone(&trace));
        if budgeted {
            reader = reader.with_budget(Budget::new(64 * ARTICLE_SIZE));
        }
        // Everything past the first six articles hangs: 6 and 7 hold both connections and
        // the rest of the window waits for one.
        let mut held: Vec<_> = corpus.articles[6..]
            .iter()
            .map(|article| server.hold_article(&article.message_id))
            .collect();
        reader
            .read_exact(&mut vec![0; 6 * ARTICLE_SIZE])
            .await
            .unwrap();
        for (arrived, _) in &mut held[..2] {
            tokio::time::timeout(Duration::from_secs(5), arrived)
                .await
                .expect("both connections are busy")
                .unwrap();
        }

        let before = trace.records().0.len();
        reader
            .seek(SeekFrom::Start(3 * ARTICLE_SIZE as u64))
            .await
            .unwrap();
        let reading = tokio::spawn(async move {
            let mut back = vec![0; ARTICLE_SIZE];
            reader.read_exact(&mut back).await.unwrap();
            back
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !trace.records().0[before..].iter().any(|record| {
                matches!(
                    record.event,
                    Event::Segment {
                        segment: 3,
                        step: Step::Queued,
                        ..
                    }
                )
            }) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the step back queues its new head");

        // One connection frees up. Every other queued article hangs, so the read only
        // finishes if that connection goes to the new head.
        let (_, release) = held.remove(0);
        release.send(()).unwrap();
        let back = tokio::time::timeout(Duration::from_secs(5), reading)
            .await
            .expect("the new head gets the next free connection")
            .unwrap();
        assert_eq!(back, corpus.data[3 * ARTICLE_SIZE..4 * ARTICLE_SIZE]);
        let counts = server.body_counts();
        assert_eq!(
            counts.get(&corpus.articles[7].message_id),
            Some(&1),
            "the article still in flight is not requested again, budgeted={budgeted}"
        );
    }
}

#[tokio::test]
async fn a_step_back_beyond_the_byte_limit_restarts_at_the_opening_floor() {
    const SIZE: usize = 1024 * 1024;
    let corpus = Corpus::generate(1025, 40, SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 32)
        .with_prewarm(false)
        .with_whole_articles()
        .with_read_ahead_hedges(0)
        .with_trace(Arc::clone(&trace));
    reader.read_exact(&mut vec![0; 20 * SIZE]).await.unwrap();
    let before = trace.records().0.len();

    reader.seek(SeekFrom::Start(3 * SIZE as u64)).await.unwrap();
    reader.read_exact(&mut [0; 1]).await.unwrap();
    let records = trace.records();
    assert_eq!(
        records.0[before..]
            .iter()
            .filter(|record| matches!(record.event, Event::Window { .. }))
            .count(),
        1,
        "seventeen MiB back is a real seek"
    );
    assert_eq!(
        records.0[before..]
            .iter()
            .filter_map(|record| match record.event {
                Event::Segment {
                    segment,
                    step: Step::Queued,
                    hedge: false,
                } => Some(segment),
                _ => None,
            })
            .max(),
        Some(11),
        "the restart uses the eight-segment initial cap on the sixteen MiB floor"
    );
}

#[tokio::test]
async fn strict_and_bulk_step_backs_still_restart() {
    for strict in [false, true] {
        let corpus = Corpus::generate(1025, 16, ARTICLE_SIZE);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let (client, layout) = setup(&corpus, &server);
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = SegmentReader::new(client, layout, 8)
            .with_whole_articles()
            .with_read_ahead_hedges(0)
            .with_trace(Arc::clone(&trace));
        if strict {
            reader = reader.with_strict();
        } else {
            reader = reader.with_bulk();
        }
        reader
            .read_exact(&mut vec![0; 5 * ARTICLE_SIZE])
            .await
            .unwrap();
        reader
            .seek(SeekFrom::Start(ARTICLE_SIZE as u64))
            .await
            .unwrap();
        let mut back = vec![0; 2 * ARTICLE_SIZE];
        reader.read_exact(&mut back).await.unwrap();
        assert_eq!(back, corpus.data[ARTICLE_SIZE..3 * ARTICLE_SIZE]);
        assert_eq!(
            trace
                .records()
                .0
                .iter()
                .filter(|record| matches!(record.event, Event::Window { .. }))
                .count(),
            2,
            "strict={strict}"
        );
    }
}

#[tokio::test]
async fn a_short_step_back_with_a_full_budget_finishes() {
    let corpus = Corpus::generate(1025, 16, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let budget = Budget::new(ARTICLE_SIZE);
    let mut reader = SegmentReader::new(client, layout, 8)
        .with_budget(budget.clone())
        .with_whole_articles()
        .with_read_ahead_hedges(0);
    // Move beyond the current/previous-segment cache: seeking to zero must prepend a new
    // head, not serve segment zero from bytes this reader already holds. Read-ahead takes
    // the whole one-segment budget and queues behind the existing window.
    reader
        .read_exact(&mut vec![0; 3 * ARTICLE_SIZE])
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while budget.available() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("read-ahead fills the budget");

    reader.seek(SeekFrom::Start(0)).await.unwrap();
    let mut back = vec![0; ARTICLE_SIZE];
    tokio::time::timeout(Duration::from_secs(5), reader.read_exact(&mut back))
        .await
        .expect("the prepended head bypasses the full budget")
        .unwrap();
    assert_eq!(back, corpus.data[..ARTICLE_SIZE]);
    drop(reader);
    tokio::time::timeout(Duration::from_secs(5), async {
        while budget.available() != budget.capacity() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the reader returns its budget");
}

#[tokio::test]
async fn mixed_forward_and_short_backward_reads_match_the_corpus() {
    let corpus = Corpus::generate(1025, 24, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 10)
        .with_whole_articles()
        .with_read_ahead_hedges(0);
    for (start, segments) in [
        (0, 5),
        (2, 3),
        (5, 4),
        (8, 2),
        (6, 3),
        (9, 4),
        (20, 4),
        (17, 3),
        (20, 4),
    ] {
        reader
            .seek(SeekFrom::Start((start * ARTICLE_SIZE) as u64))
            .await
            .unwrap();
        let mut bytes = vec![0; segments * ARTICLE_SIZE];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(
            bytes,
            corpus.data[start * ARTICLE_SIZE..(start + segments) * ARTICLE_SIZE],
            "start={start}, segments={segments}"
        );
    }
}

#[tokio::test]
async fn dropping_right_after_a_short_step_back_releases_permits_and_budget() {
    let corpus = Corpus::generate(1025, 16, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let budget = Budget::new(4 * ARTICLE_SIZE);
    let cap = ConnectionCap::new(2).unwrap();
    let watch = Arc::new(Watch::default());
    let total_permits = client.total_permits().unwrap();
    let mut reader = SegmentReader::new(Arc::clone(&client), layout, 8)
        .with_budget(budget.clone())
        .with_connection_cap(Some(cap.clone()))
        .with_watch(Arc::clone(&watch))
        .with_whole_articles()
        .with_read_ahead_hedges(0);
    reader
        .read_exact(&mut vec![0; 3 * ARTICLE_SIZE])
        .await
        .unwrap();
    let (arrived, release) = server.hold_article(&corpus.articles[0].message_id);
    reader.seek(SeekFrom::Start(0)).await.unwrap();
    let (start, started) = tokio::sync::oneshot::channel();
    let reading = tokio::spawn(async move {
        let mut byte = [0; 1];
        start.send(()).unwrap();
        reader.read_exact(&mut byte).await.unwrap();
        reader
    });
    started.await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), arrived)
        .await
        .expect("the prepended head reaches the provider")
        .unwrap();
    reading.abort();
    let _ = reading.await;
    let _ = release.send(());
    tokio::time::timeout(Duration::from_secs(5), async {
        while budget.available() != budget.capacity()
            || cap.available() != cap.limit()
            || client.free_permits() != Some(total_permits)
            || watch.budget() != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("dropping the reader cancels every extended fetch once");
}

#[tokio::test]
async fn bounded_reads_fetch_beyond_the_hint_only_on_demand() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    for (end, start) in [
        (0, 0),
        (ARTICLE_SIZE, ARTICLE_SIZE - 1),
        (3 * ARTICLE_SIZE + 7, 3 * ARTICLE_SIZE + 2),
    ] {
        let (client, layout) = setup(&corpus, &server);
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = SegmentReader::new(client, layout, 8)
            .with_trace(Arc::clone(&trace))
            .with_strict();
        reader.set_end(end as u64);
        reader.seek(SeekFrom::Start(start as u64)).await.unwrap();
        let mut byte = [0; 1];
        reader.read_exact(&mut byte).await.unwrap();
        assert_eq!(byte[0], corpus.data[start]);
        let index = u32::try_from(start / ARTICLE_SIZE).unwrap();
        assert_eq!(
            last_queued(&trace),
            index,
            "no speculative fetch past the hint"
        );

        let next = (start / ARTICLE_SIZE + 1) * ARTICLE_SIZE;
        reader.seek(SeekFrom::Start(next as u64)).await.unwrap();
        reader.read_exact(&mut byte).await.unwrap();
        assert_eq!(byte[0], corpus.data[next]);
        assert_eq!(
            last_queued(&trace),
            index + 1,
            "an explicit read still works"
        );
    }
}

#[tokio::test]
async fn the_opening_floor_opens_the_full_window_for_small_segments() {
    let corpus = Corpus::generate(1025, 64, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 32);
    reader.read_exact(&mut [0; 1]).await.unwrap();

    // The 8 MB opening floor covers 489 segments of 16 KiB, far past the prefetch of 32:
    // the read segment plus a full window, without further reads.
    for _ in 0..200 {
        if server.body_commands() >= 33 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(server.body_commands(), 33);
}

#[tokio::test]
async fn the_window_ramps_open_with_delivered_bytes() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 96, SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let trace = Arc::new(Trace::new(10_000));
    // Whole articles keep the serve order deterministic: the head advances only once its
    // body has fully arrived.
    let mut reader = SegmentReader::new(client, layout, 48)
        .with_whole_articles()
        .with_trace(Arc::clone(&trace));
    reader.read_exact(&mut [0; 10]).await.unwrap();
    // The opening wave is the 8 MB floor: 31 segments of 256 KiB, not the full 48.
    assert_eq!(
        last_queued(&trace),
        31,
        "opening wave stays at the 8 MB floor"
    );

    // A forward skip inside the window does not inflate delivered bytes.
    reader.seek(SeekFrom::Start(SIZE as u64)).await.unwrap();
    reader.read_exact(&mut [0; 10]).await.unwrap();
    assert_eq!(
        last_queued(&trace),
        32,
        "a forward skip stays at the opening floor"
    );

    // Streaming on ramps the window with delivered bytes (2.5x): past ~5 MB delivered the
    // full 48-segment prefetch is open.
    let mut streamed = vec![0; 21 * SIZE];
    reader.read_exact(&mut streamed).await.unwrap();
    assert!(
        last_queued(&trace) >= 22 + 47,
        "streaming past the ramp threshold opens the full window: {}",
        last_queued(&trace)
    );
}

#[tokio::test]
async fn large_articles_ramp_the_window_up_instead_of_queueing_it_at_once() {
    const SIZE: usize = 1024 * 1024;
    let corpus = Corpus::generate(1025, 40, SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 32).with_trace(Arc::clone(&trace));
    reader.read_exact(&mut [0; 1]).await.unwrap();
    // At most one segment read: 8 or 16 queued, not the full 32.
    let queued = last_queued(&trace);
    assert!(queued <= 16, "queued up to segment {queued}");
}

fn last_queued(trace: &Trace) -> u32 {
    trace
        .records()
        .0
        .iter()
        .filter_map(|r| match r.event {
            Event::Segment {
                segment,
                step: Step::Queued,
                hedge: false,
            } => Some(segment),
            _ => None,
        })
        .max()
        .unwrap()
}

/// The progressive ramp curve across segment sizes, with seek resets and bounded reads:
/// an 8 MB opening floor for small segments, the 16 MiB floor for large ones, 2.5x
/// delivered bytes on top, full prefetch at 24 MB delivered, and a reset only on an
/// out-of-window seek.
#[tokio::test]
async fn progressive_ramp_curve_across_segment_sizes_and_seek_resets() {
    for (seg_size, count, prefetch, expected_initial, expected_at_8mb) in [
        // 384 KB (7z): 8.0 MB -> 21 segs; 8 MB * 2.5 = 20 MB -> 53 segs; 60 MB -> 156 segs.
        (384_000_usize, 260_usize, 156_usize, 21_u32, 53_u32),
        // 750 KB (rar4/rar5/remux): 8.0 MB -> 11 segs; 20 MB -> 27 segs; 60 MB -> 80 segs.
        (750_000, 160, 80, 11, 27),
        // 4 MB (direct-large): 16 MiB floor -> 4 segs; 20 MB -> 5 segs; 60 MB -> 15 segs.
        (4_000_000, 32, 15, 4, 5),
    ] {
        let corpus = Corpus::generate(1025, count, seg_size);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let (client, layout) = setup(&corpus, &server);
        let trace = Arc::new(Trace::new(100_000));
        // Whole articles keep the serve order deterministic; prewarm is off so only the
        // ramp schedules fetches.
        let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), prefetch)
            .with_prewarm(false)
            .with_whole_articles()
            .with_trace(Arc::clone(&trace));

        // 1 byte read: the opening wave is the byte floor, not the full prefetch.
        reader.read_exact(&mut [0; 1]).await.unwrap();
        assert_eq!(
            last_queued(&trace),
            expected_initial,
            "seg_size={seg_size} opening wave"
        );

        // 8 MB delivered ramps smoothly to 2.5x, well below the prefetch.
        let mut buf = vec![0; 8_000_000 - 1];
        reader.read_exact(&mut buf).await.unwrap();
        let head_at_8mb = u32::try_from(8_000_000_usize.div_ceil(seg_size)).unwrap();
        assert_eq!(
            last_queued(&trace),
            head_at_8mb + expected_at_8mb - 1,
            "seg_size={seg_size} at 8 MB delivered"
        );

        // A small in-window seek (like a volume header skip) preserves the ramped window.
        reader.seek(SeekFrom::Current(128)).await.unwrap();
        reader.read_exact(&mut [0; 64]).await.unwrap();
        assert!(
            last_queued(&trace) >= head_at_8mb + expected_at_8mb - 1,
            "seg_size={seg_size} in-window seek must not collapse the ramped window"
        );

        // 24 MB delivered opens the full steady-state prefetch.
        let mut more = vec![0; 16_000_000];
        reader.read_exact(&mut more).await.unwrap();
        let head_at_24mb =
            u32::try_from((8_000_000_usize + 192 + 16_000_000).div_ceil(seg_size)).unwrap();
        assert_eq!(
            last_queued(&trace),
            head_at_24mb + u32::try_from(prefetch).unwrap() - 1,
            "seg_size={seg_size} reaches full prefetch at 24 MB"
        );

        // An out-of-window backward seek resets delivered-byte progress to the floor.
        let count_before_reset = trace.records().0.len();
        reader.seek(SeekFrom::Start(0)).await.unwrap();
        reader.read_exact(&mut [0; 1]).await.unwrap();
        let max_after_reset = trace.records().0[count_before_reset..]
            .iter()
            .filter_map(|r| match r.event {
                Event::Segment {
                    segment,
                    step: Step::Queued,
                    hedge: false,
                } => Some(segment),
                _ => None,
            })
            .max()
            .unwrap();
        assert_eq!(
            max_after_reset, expected_initial,
            "seg_size={seg_size} out-of-window seek must reset the ramp to the opening wave"
        );

        // A bounded range opens the full prefetch immediately, bypassing the ramp.
        let bounded_trace = Arc::new(Trace::new(100_000));
        let mut bounded = SegmentReader::new(client, layout, prefetch)
            .with_prewarm(false)
            .with_whole_articles()
            .with_trace(Arc::clone(&bounded_trace));
        bounded.set_end((prefetch as u64 + 1) * seg_size as u64);
        bounded.read_exact(&mut [0; 1]).await.unwrap();
        assert_eq!(
            last_queued(&bounded_trace),
            u32::try_from(prefetch).unwrap(),
            "seg_size={seg_size} bounded range must open full prefetch immediately"
        );
    }
}

/// A warm memory-cache prefix defers speculative prefetch: an open-ended probe below 2 MB
/// delivered stays at one segment in flight with zero provider traffic, while the access
/// gate still runs on every segment; reading past 2 MB wakes the ramp wave.
#[tokio::test]
async fn warm_cached_probe_fires_zero_prefetch_and_preserves_access() {
    const SEG_SIZE: usize = 750_000;
    let corpus = Corpus::generate(1025, 32, SEG_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let cache = Arc::new(Cache::new(true, 64_000_000));
    // Populate segments 0..8 as a warm cache prefix (like after a prior cold open).
    for (i, article) in corpus.articles.iter().take(8).enumerate() {
        let start = i * SEG_SIZE;
        let data = bytes::Bytes::copy_from_slice(&corpus.data[start..start + SEG_SIZE]);
        cache.insert(&article.message_id, &kept(0, data));
    }
    let trace = Arc::new(Trace::new(10_000));
    let access_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut reader = SegmentReader::new(client, layout, 80)
        .with_cache(Arc::clone(&cache))
        .with_trace(Arc::clone(&trace))
        .with_access(Arc::new({
            let access_calls = Arc::clone(&access_calls);
            move |_| {
                access_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Box::pin(async { Ok(()) })
            }
        }));

    // A 1 MB warm probe spans segments 0 and 1: zero provider traffic and no speculative
    // read-ahead (only each head as the reader reaches it), while the access gate still
    // runs on every fetched segment.
    let mut probe = vec![0; 1_000_000];
    reader.read_exact(&mut probe).await.unwrap();
    assert_eq!(probe, corpus.data[..probe.len()]);
    let queued_after_probe: Vec<u32> = trace
        .records()
        .0
        .iter()
        .filter_map(|r| match r.event {
            Event::Segment {
                segment,
                step: Step::Queued,
                hedge: false,
            } => Some(segment),
            _ => None,
        })
        .collect();
    assert_eq!(
        queued_after_probe,
        vec![0, 1, 2],
        "only each head is queued while the warm prefix serves the read"
    );
    assert_eq!(
        server.body_commands(),
        0,
        "a warm probe sends no provider traffic"
    );
    assert!(
        access_calls.load(std::sync::atomic::Ordering::Relaxed) >= 4,
        "the access gate still runs (task + fetch) on every cached segment the reader reached"
    );

    // Reading past 2 MB delivered wakes the ramp wave while segments 3..8 are still
    // cached ahead, warming network segments before the cached prefix runs dry.
    let mut more = vec![0; 1_200_000];
    reader.read_exact(&mut more).await.unwrap();
    assert_eq!(more, corpus.data[1_000_000..2_200_000]);
    assert!(
        last_queued(&trace) >= 13,
        "crossing the lazy threshold must wake prefetch ahead of the cached prefix: {}",
        last_queued(&trace)
    );
}

#[tokio::test]
async fn a_step_back_in_a_lazy_window_keeps_one_fetch_in_flight() {
    const SEG_SIZE: usize = 750_000;
    let corpus = Corpus::generate(1025, 16, SEG_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let cache = Arc::new(Cache::new(true, 64_000_000));
    for (index, article) in corpus.articles.iter().take(4).enumerate() {
        let start = index * SEG_SIZE;
        let data = bytes::Bytes::copy_from_slice(&corpus.data[start..start + SEG_SIZE]);
        cache.insert(&article.message_id, &kept(0, data));
    }
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 8)
        .with_cache(cache)
        .with_trace(Arc::clone(&trace))
        .with_read_ahead_hedges(0);
    // Stay below the 2 MB lazy threshold, but beyond current/previous so segment 0 is not
    // served from the reader itself and the step back reaches the window alignment.
    reader
        .read_exact(&mut vec![0; 2 * SEG_SIZE + SEG_SIZE / 2])
        .await
        .unwrap();
    reader.seek(SeekFrom::Start(0)).await.unwrap();
    let before = trace.records().0.len();
    let mut back = vec![0; SEG_SIZE / 2];
    reader.read_exact(&mut back).await.unwrap();
    assert_eq!(back, corpus.data[..SEG_SIZE / 2]);
    let records = trace.records();
    assert!(
        records.0[before..]
            .iter()
            .any(|record| matches!(record.event, Event::Window { segment: 0 })),
        "a lazy step back restarts instead of prepending a fetch wave"
    );
    let queued: Vec<u32> = records.0[before..]
        .iter()
        .filter_map(|record| match record.event {
            Event::Segment {
                segment,
                step: Step::Queued,
                hedge: false,
            } => Some(segment),
            _ => None,
        })
        .collect();
    // The restart queues its new head (0); serving it schedules the one lazy read-ahead (1).
    // A prepend wave would queue the whole missed prefix 0..old_head instead.
    assert_eq!(
        queued,
        [0, 1],
        "a lazy restart queues only its head and one read-ahead"
    );
    assert_eq!(server.body_commands(), 0);
}

/// On a high-RTT loopback link, open-ended read-ahead in its initial ramp holds one body
/// per socket (on pools over 8 connections), then unramps to the full pipeline depth once
/// 12 MB are delivered.
#[tokio::test]
async fn high_rtt_loopback_ramping_caps_wire_depth_then_unlocks_full_pipeline() {
    const SEG_SIZE: usize = 750_000;
    let corpus = Corpus::generate(1025, 96, SEG_SIZE);
    // 60 ms per-reply delay simulates a high-RTT provider link while transfers stay fast.
    let impairment = Impairment {
        response_delay: Duration::from_millis(60),
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(corpus.articles.clone(), impairment)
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
            max_connections: 20,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(80),
    )
    .unwrap();
    let client = Arc::new(Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]));
    let layout = Arc::new(Layout::new(
        corpus
            .articles
            .iter()
            .map(|article| Segment {
                message_id: article.message_id.clone(),
                size: SEG_SIZE as u64,
                expect: None,
                trusted: false,
            })
            .collect(),
    ));
    let mut reader = SegmentReader::new(Arc::clone(&client), layout, 80).with_prewarm(false);

    // During an 8 MB open-ended read (< 12 MB), ramping read-ahead holds 4 admission slots
    // each on a 20-connection pool (one body per socket), so peak wire busy stays <= 20
    // even as the window grows to 27 segments.
    let mut buf = vec![0; 256 * 1024];
    let mut delivered = 0_usize;
    let mut peak_busy_ramping = 0_usize;
    while delivered < 8_000_000 {
        let want = buf.len().min(8_000_000 - delivered);
        let n = reader.read(&mut buf[..want]).await.unwrap();
        assert!(n > 0);
        assert_eq!(&buf[..n], &corpus.data[delivered..delivered + n]);
        delivered += n;
        peak_busy_ramping = peak_busy_ramping.max(client.stats()[0].busy);
    }
    assert!(
        peak_busy_ramping <= 20,
        "ramping open-ended read must cap wire concurrency to <= 1/conn (20), got {peak_busy_ramping}"
    );

    // Past 12 MB delivered, the cap lifts and the full pipeline depth unlocks, so more
    // than 20 bodies pipeline concurrently across the 20 high-RTT connections.
    let mut peak_busy_steady = 0_usize;
    while delivered < 26_000_000 {
        let want = buf.len().min(26_000_000 - delivered);
        let n = reader.read(&mut buf[..want]).await.unwrap();
        assert!(n > 0);
        assert_eq!(&buf[..n], &corpus.data[delivered..delivered + n]);
        delivered += n;
        peak_busy_steady = peak_busy_steady.max(client.stats()[0].busy);
    }
    assert!(
        peak_busy_steady > 20,
        "steady-state read past 12 MB must unlock pipelining (>20 busy), got {peak_busy_steady}"
    );
}

/// The lazy deferral is memory-only: a warm disk tier does not hold the ramp back, so an
/// open-ended read over disk-cached segments still opens the progressive wave.
#[tokio::test]
async fn disk_cache_hits_keep_the_ramp() {
    const SEG_SIZE: usize = 750_000;
    let corpus = Corpus::generate(1025, 32, SEG_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let dir = std::env::temp_dir().join(format!("infinidysk-ramp-disk-{}", std::process::id()));
    let cache = Arc::new(Cache::new(false, 1));
    cache
        .configure(&CacheConfig {
            memory_enabled: false,
            memory_bytes: 1,
            disk: Some(DiskConfig {
                dir: dir.clone(),
                max_bytes: 1 << 30,
                max_age: Duration::from_secs(3600),
                file_mode: None,
                edge_bytes: 0,
            }),
        })
        .await;
    // Warm the disk tier for segments 0..8 through the normal keep path; memory stays off.
    for article in corpus.articles.iter().take(8) {
        cache
            .prefetch(&client, &article.message_id, None)
            .await
            .unwrap();
    }
    // Wait until the disk writes land: a repeated prefetch needs no provider request.
    let first = &corpus.articles[0].message_id;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let misses = cache.stats().misses;
            cache.prefetch(&client, first, None).await.unwrap();
            if cache.stats().misses == misses {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the disk tier warms");

    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 80)
        .with_cache(cache)
        .with_prewarm(false)
        .with_trace(Arc::clone(&trace));
    reader.read_exact(&mut [0; 1]).await.unwrap();
    assert!(
        last_queued(&trace) > 2,
        "a warm disk tier must not defer the ramp: {}",
        last_queued(&trace)
    );
    drop(reader);
    // Read-ahead bodies can still be on their way to disk, and a file written between
    // the listing and the removal of its folder fails the removal. The writer stops
    // once the reader has gone with the cache, so retry until the removal holds.
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Err(error) = std::fs::remove_dir_all(&dir) {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::DirectoryNotEmpty,
                "{error}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the disk writer settles");
}

#[tokio::test]
async fn readers_sharing_a_budget_smaller_than_a_segment_still_finish() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let budget = Budget::new(ARTICLE_SIZE / 2);

    let read = |offset: u64| {
        let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8)
            .with_budget(budget.clone());
        async move {
            reader.seek(SeekFrom::Start(offset)).await.unwrap();
            let mut all = Vec::new();
            reader.read_to_end(&mut all).await.unwrap();
            all
        }
    };
    let half = corpus.data.len() / 2;
    let (a, b) = tokio::join!(read(0), read(half as u64));
    assert!(a == corpus.data, "first reader");
    assert!(b == corpus.data[half..], "second reader");
    assert_eq!(budget.available(), ARTICLE_SIZE / 2, "budget returned");
}

#[tokio::test]
async fn an_idle_reader_holding_the_budget_does_not_freeze_another() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let budget = Budget::new(4 * ARTICLE_SIZE);
    let reader = || {
        SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8).with_budget(budget.clone())
    };
    // Its window takes the whole budget and queues more; it never reads again.
    let mut idle = reader();
    idle.read_exact(&mut [0; 1]).await.unwrap();

    let mut all = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), reader().read_to_end(&mut all))
        .await
        .expect("the second reader finishes")
        .unwrap();
    assert!(all == corpus.data, "second reader");
}

#[tokio::test]
async fn playback_does_not_join_analysis_waiting_for_a_maintenance_lease() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let cache = Arc::new(Cache::new(true, ARTICLE_SIZE as u64 * 64));
    let lease = client.exclusive("", Duration::from_secs(5)).await.unwrap();
    let mut analysis = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 1)
        .with_cache(Arc::clone(&cache))
        .with_strict();
    let analyzing = tokio::spawn(async move {
        let mut bytes = Vec::new();
        analysis.read_to_end(&mut bytes).await.unwrap();
        bytes
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while cache.stats().misses == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(server.body_commands(), 0, "analysis waits behind the lease");

    let trace = Arc::new(Trace::new(1000));
    let mut playback = SegmentReader::new(client, layout, 1)
        .with_cache(cache)
        .with_trace(Arc::clone(&trace));
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), playback.read_to_end(&mut bytes))
        .await
        .expect("playback must bypass the blocked analysis fetch")
        .unwrap();
    assert_eq!(bytes, corpus.data);
    drop(lease);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), analyzing)
            .await
            .unwrap()
            .unwrap(),
        corpus.data
    );
    assert!(
        trace.records().0.iter().all(|record| !matches!(
            record.event,
            Event::Segment {
                step: Step::Joined { .. },
                ..
            }
        )),
        "playback starts its own priority fetch"
    );
}

#[tokio::test]
async fn readers_share_fetches_and_reread_from_the_cache() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let cache = Arc::new(Cache::new(true, 64 * ARTICLE_SIZE as u64));

    let read = || {
        let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8)
            .with_cache(Arc::clone(&cache));
        async move {
            let mut all = Vec::new();
            reader.read_to_end(&mut all).await.unwrap();
            all
        }
    };
    let (a, b) = tokio::join!(read(), read());
    assert!(a == corpus.data && b == corpus.data, "concurrent readers");
    assert_eq!(server.body_commands(), 12, "one request per segment");
    assert!(read().await == corpus.data, "cached reread");
    assert_eq!(server.body_commands(), 12, "reread from memory");
    let stats = cache.stats();
    assert_eq!((stats.misses, stats.memory_hits + stats.joined), (12, 24));
}

#[tokio::test]
async fn a_prefetch_that_failed_while_the_reader_paused_is_fetched_again() {
    let corpus = Corpus::generate(1025, 8, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    // Shorter than the hedge delay, so the head is fetched again on demand, not hedged.
    let (client, layout) = setup_timed(&corpus, &[&server], Duration::from_millis(200));
    let cache = Arc::new(Cache::new(true, 64 * ARTICLE_SIZE as u64));
    let id = &corpus.articles[2].message_id;

    // The read-ahead stall fails while the reader pauses; the demand fetch works.
    server.stall_article(id, 1, Duration::from_secs(2));
    let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8)
        .with_cache(Arc::clone(&cache));
    let mut all = vec![0; ARTICLE_SIZE];
    reader.read_exact(&mut all).await.unwrap();
    paused_until_failed(&server, id).await;
    reader.read_to_end(&mut all).await.unwrap();
    assert!(all == corpus.data, "the paused read continues intact");
    assert_eq!(server.stalled(id), 1);

    // A demand fetch that fails too is the read's error, not a third request.
    server.stall_article(id, usize::MAX, Duration::from_secs(2));
    let cache = Arc::new(Cache::new(true, 64 * ARTICLE_SIZE as u64));
    let mut reader = SegmentReader::new(client, layout, 8).with_cache(cache);
    let mut head = vec![0; ARTICLE_SIZE];
    reader.read_exact(&mut head).await.unwrap();
    paused_until_failed(&server, id).await;
    assert!(reader.read_to_end(&mut Vec::new()).await.is_err());
    assert_eq!(server.stalled(id), 2);
}

#[tokio::test]
async fn whole_articles_keeps_partial_off_after_failed_prefetch() {
    let corpus = Corpus::generate(1025, 4, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    // Shorter than the hedge delay, so the head is fetched again on demand, not hedged.
    let (client, layout) = setup_timed(&corpus, &[&server], Duration::from_millis(200));
    let cache = Arc::new(Cache::new(true, 64 * ARTICLE_SIZE as u64));
    let id = &corpus.articles[2].message_id;

    server.stall_article(id, 1, Duration::from_secs(2));
    let mut reader = SegmentReader::new(client, layout, 8)
        .with_cache(cache)
        .with_whole_articles();
    let mut all = vec![0; 2 * ARTICLE_SIZE];
    reader.read_exact(&mut all).await.unwrap();
    paused_until_failed(&server, id).await;

    // Hold the demand retry's `=yend` trailer after all data lines are sent: if
    // `refetch_head` re-armed partial streaming, the small read below would return early.
    let (arrived, release) = server.hold_trailer(id);
    let mut chunk = vec![0; 1024];
    {
        let mut read = std::pin::pin!(reader.read(&mut chunk));
        tokio::select! {
            result = &mut read => panic!("read returned before trailer was released: {result:?}"),
            arrived = tokio::time::timeout(Duration::from_secs(5), arrived) => {
                arrived.expect("refetch_head sent data lines").unwrap();
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut read)
                .await
                .is_err(),
            "whole_articles must wait for the trailer after refetch_head"
        );
        let _ = release.send(());
        let n = tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("read finishes once trailer is released")
            .unwrap();
        assert!(n > 0);
        all.extend_from_slice(&chunk[..n]);
    }
    reader.read_to_end(&mut all).await.unwrap();
    assert_eq!(all, corpus.data);
    assert_eq!(server.stalled(id), 1);
}

/// Waits until `id`'s stalled request has timed out.
async fn paused_until_failed(server: &LoopbackServer, id: &str) {
    while server.stalled(id) == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
}

#[tokio::test]
async fn the_disk_cache_survives_a_restart() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let dir = std::env::temp_dir().join(format!("infinidysk-disk-cache-{}", std::process::id()));
    let config = CacheConfig {
        memory_enabled: false,
        memory_bytes: 1 << 20,
        disk: Some(DiskConfig {
            dir: dir.clone(),
            max_bytes: 1 << 30,
            max_age: Duration::from_secs(3600),
            file_mode: None,
            edge_bytes: 0,
        }),
    };
    let read = |cache: &Arc<Cache>| {
        let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8)
            .with_cache(Arc::clone(cache));
        async move {
            let mut all = Vec::new();
            reader.read_to_end(&mut all).await.unwrap();
            all
        }
    };

    let cache = Arc::new(Cache::new(false, 1 << 20));
    cache.configure(&config).await;
    assert!(read(&cache).await == corpus.data, "first read");
    for _ in 0..500 {
        if cache.stats().disk.is_some_and(|d| d.items == 12) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(cache);

    let cache = Arc::new(Cache::new(false, 1 << 20));
    cache.configure(&config).await;
    for _ in 0..500 {
        if cache.stats().disk.is_some_and(|d| d.items == 12) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(read(&cache).await == corpus.data, "read from disk");
    assert_eq!(server.body_commands(), 12, "nothing fetched twice");
    assert_eq!(cache.stats().disk_hits, 12);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_stalled_segment_is_hedged_instead_of_blocking_the_reader() {
    const STALL: Duration = Duration::from_secs(4);
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start_stalling(corpus.articles.clone(), 3, STALL)
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);

    let started = std::time::Instant::now();
    let trace = Arc::new(Trace::new(10_000));
    let mut all = Vec::new();
    SegmentReader::new(client, layout, 8)
        .with_trace(Arc::clone(&trace))
        .read_to_end(&mut all)
        .await
        .unwrap();
    assert!(all == corpus.data, "sequential read");
    assert!(
        started.elapsed() < STALL / 2,
        "took {:?}",
        started.elapsed()
    );
    // The trace blames the wait on the provider and shows the hedge that ended it.
    let summary = trace.summary();
    assert_eq!(summary.served, 12);
    assert!(summary.first_byte_ns.is_some());
    assert!(summary.hedges >= 1, "{summary:?}");
    let provider = summary.causes.latency + summary.causes.transfer + summary.causes.decode;
    assert!(provider >= summary.longest_stall_ns / 2, "{summary:?}");
}

#[tokio::test]
async fn a_hedge_asks_a_provider_other_than_the_stalled_one() {
    const STALL: Duration = Duration::from_secs(10);
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    // The provider the walk asks first leaves the body unanswered.
    let stalled = LoopbackServer::start_stalling(corpus.articles.clone(), 0, STALL)
        .await
        .unwrap();
    let backup = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (_, layout) = setup(&corpus, &stalled);
    // One priority level: the race stays on it and asks the other provider.
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let downloads = Downloads::new(32);
    let providers = [&stalled, &backup]
        .into_iter()
        .enumerate()
        .map(|(index, server)| {
            let endpoint = Endpoint::new(
                "127.0.0.1",
                server.addr().port(),
                TlsMode::Plain,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            Provider {
                pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
                key: format!("p{index}"),
                name: String::new(),
                priority: 0,
                backbone: None,
            }
        });
    let client = Arc::new(Client::new(providers));

    let trace = Arc::new(Trace::new(10_000));
    let mut reader =
        SegmentReader::new(Arc::clone(&client), layout, 2).with_trace(Arc::clone(&trace));
    let mut all = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_to_end(&mut all))
        .await
        .expect("the race ends the stall")
        .unwrap();
    assert_eq!(all, corpus.data);
    assert_eq!(
        stalled.body_commands(),
        1,
        "the stalled provider is not asked a second time"
    );
    assert_eq!(
        backup.body_commands(),
        1,
        "another provider answers the race"
    );
    let summary = trace.summary();
    assert_eq!(
        (summary.hedges, summary.hedges_won, summary.hedges_lost),
        (1, 1, 0),
        "{summary:?}"
    );
    assert!(summary.hedge_ns > 0, "a won race reports how long it took");
    // The win is booked against the provider the fetch stalled on, not the helper (#738).
    let stats = client.stats();
    assert_eq!(
        (stats[0].hedge_rescued, stats[1].hedge_rescued),
        (1, 0),
        "{stats:?}"
    );
}

#[tokio::test]
async fn response_waits_use_spare_capacity_without_moving_the_stall() {
    const SIZE: usize = 1_000_000;
    const PREFETCH: usize = 8;
    const READ_BYTES: usize = PREFETCH * SIZE;
    const STALL: Duration = Duration::from_secs(4);
    let corpus = Corpus::generate(1025, 16, SIZE);
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };

    // (shared permits, alternative's priority, slow bodies instead of slow status lines)
    for (permits, priority, transfer) in
        [(32, 0, false), (8, 0, false), (32, 1, false), (32, 0, true)]
    {
        let slow = LoopbackServer::start_impaired(
            corpus.articles.clone(),
            Impairment {
                handshake_delay: Duration::from_millis(50),
                response_delay: if transfer { Duration::ZERO } else { STALL },
                bandwidth: transfer.then_some(500_000),
            },
        )
        .await
        .unwrap();
        let fast = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let (_, layout) = setup(&corpus, &slow);
        let downloads = Downloads::new(permits);
        let mut providers = Vec::new();
        for (index, server) in [&slow, &fast].into_iter().enumerate() {
            let endpoint = Endpoint::new(
                "127.0.0.1",
                server.addr().port(),
                TlsMode::Plain,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let pool = Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap();
            if index == 1 {
                pool.prewarm(config.max_connections).await;
            }
            providers.push(Provider {
                pool,
                key: format!("p{index}"),
                name: String::new(),
                priority: if index == 0 { 0 } else { priority },
                backbone: None,
            });
        }
        let client = Arc::new(Client::new(providers));
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = SegmentReader::new(client, layout, PREFETCH)
            .with_cache(Arc::new(Cache::new(true, 16_000_000)))
            .with_budget(Budget::new(64_000_000))
            .with_trace(Arc::clone(&trace));
        reader.set_end(READ_BYTES as u64);
        let mut received = vec![0; READ_BYTES];

        let first = tokio::time::timeout(
            Duration::from_millis(250),
            reader.read_exact(&mut received[..1]),
        )
        .await;
        let consumed = if transfer {
            first
                .expect("the status line and first body bytes arrive promptly")
                .unwrap();
            1
        } else {
            assert!(first.is_err(), "original status lines are still blocked");
            assert_eq!(
                fast.body_commands(),
                0,
                "the cold first pool took the whole window"
            );
            assert_eq!(downloads.available_permits(), permits - PREFETCH);
            0
        };

        let result = tokio::time::timeout(
            Duration::from_millis(1500),
            reader.read_exact(&mut received[consumed..]),
        )
        .await;
        if permits > PREFETCH && priority == 0 && !transfer {
            result
                .expect("every head is rescued before the originals reply")
                .unwrap();
            assert!(received == corpus.data[..READ_BYTES], "exact bytes");
            assert!(trace.summary().hedges > 0);
            assert!(fast.body_commands() > 0);
        } else {
            assert!(result.is_err(), "no eligible pre-response hedge");
            assert_eq!(trace.summary().hedges, 0);
            assert_eq!(fast.body_commands(), 0);
        }
    }
}

#[tokio::test]
async fn the_segment_being_waited_on_is_served_before_it_fully_arrives() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 2, SIZE);
    // A second per article.
    let impairment = Impairment {
        bandwidth: Some(SIZE as u64),
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(corpus.articles.clone(), impairment)
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 1).with_trace(Arc::clone(&trace));
    reader
        .seek(SeekFrom::Start(SIZE as u64 + 10))
        .await
        .unwrap();

    let started = std::time::Instant::now();
    let mut buf = vec![0; 1000];
    reader.read_exact(&mut buf).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(buf, corpus.data[SIZE + 10..SIZE + 1010]);
    // The wait ended with the streamed prefix, not the whole body.
    let summary = trace.summary();
    assert_eq!(summary.served, 0);
    assert!(summary.first_byte_ns.is_some(), "{summary:?}");
    assert!(summary.longest_stall_ns < 500_000_000, "{summary:?}");
}

#[tokio::test]
async fn a_prefetched_segment_streams_in_before_it_becomes_the_head() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 3, SIZE);
    // A second per article.
    let impairment = Impairment {
        bandwidth: Some(SIZE as u64),
        ..Impairment::default()
    };
    let server = LoopbackServer::start_impaired(corpus.articles.clone(), impairment)
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 3);
    reader.set_end(corpus.data.len() as u64 - 1);
    reader.read_exact(&mut [0; 10]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    reader
        .seek(SeekFrom::Start(SIZE as u64 + 10))
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let mut buf = vec![0; 1000];
    reader.read_exact(&mut buf).await.unwrap();
    let waited = started.elapsed();
    drop(reader);
    assert_eq!(buf, corpus.data[SIZE + 10..SIZE + 1010]);
    // Waiting for the whole article would take about 700 ms more.
    assert!(waited < Duration::from_millis(200), "{waited:?}");
}

#[tokio::test]
async fn a_final_article_gets_one_retry_after_a_transfer_timeout() {
    let corpus = Corpus::generate(1025, 2, ARTICLE_SIZE);
    let id = &corpus.articles[0].message_id;
    for (offset, fail_again) in [(0, false), (0, true), (ARTICLE_SIZE - 1, false)] {
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        // Keep the connection open past its timeout, below the transfer hedge delay.
        let (arrived, _hold) = server.drop_midway(id);
        let (client, layout) = setup_timed(&corpus, &[&server], Duration::from_millis(400));
        let trace = Arc::new(Trace::new(256));
        let mut reader = SegmentReader::new(client, layout, 2).with_trace(Arc::clone(&trace));
        reader.set_end(ARTICLE_SIZE as u64);
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut data = vec![0; ARTICLE_SIZE];
            // A seek past the held prefix cannot serve anything before the retry.
            reader.seek(SeekFrom::Start(offset as u64)).await.unwrap();
            reader.read_exact(&mut data[offset..=offset]).await.unwrap();
            arrived.await.unwrap();
            let _second = fail_again.then(|| server.drop_midway(id));
            let result = reader.read_exact(&mut data[offset + 1..]).await;
            if fail_again {
                let error = result.unwrap_err();
                assert!(matches!(
                    error
                        .get_ref()
                        .and_then(|e| e.downcast_ref::<Arc<infinidysk_nntp::Error>>())
                        .map(AsRef::as_ref),
                    Some(infinidysk_nntp::Error::Timeout)
                ));
            } else {
                result.unwrap();
                assert_eq!(data[offset..], corpus.data[offset..ARTICLE_SIZE]);
            }
        })
        .await
        .unwrap();
        assert_eq!(trace.summary().hedges, 0);
        assert_eq!(server.body_counts()[id], 2);
    }
}

#[tokio::test]
async fn a_body_stalled_midway_is_hedged() {
    const STALL: Duration = Duration::from_secs(4);
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start_stalling_midway(corpus.articles.clone(), 3, STALL)
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);

    let started = std::time::Instant::now();
    let mut all = Vec::new();
    SegmentReader::new(client, layout, 8)
        .read_to_end(&mut all)
        .await
        .unwrap();
    assert!(all == corpus.data, "sequential read");
    assert!(
        started.elapsed() < STALL / 2,
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_stalled_read_ahead_segment_is_raced_while_the_reader_is_still_on_an_earlier_one() {
    const STALL: Duration = Duration::from_secs(4);
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    // The first segment's trailer is held, so the reader stays on it while the window's
    // second segment waits for a reply that does not come. Only a race started ahead of
    // the reader keeps that reply from becoming the reader's own wait.
    let (arrived, release) = server.hold_trailer(&corpus.articles[0].message_id);
    let stalled = corpus.articles[1].message_id.clone();
    server.stall_article(&stalled, 1, STALL);
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 2).with_trace(Arc::clone(&trace));
    let reading = tokio::spawn(async move {
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        all
    });

    arrived.await.unwrap();
    assert!(
        raced(&trace, 1, Duration::from_secs(2)).await,
        "the stalled read-ahead segment is raced and served before the reader reaches it"
    );
    release.send(()).unwrap();
    let all = tokio::time::timeout(Duration::from_secs(5), reading)
        .await
        .expect("a stalled reply behind the head never holds the reader")
        .unwrap();
    assert!(all == corpus.data, "sequential read");
    assert_eq!(server.stalled(&stalled), 1, "the race was served");
    let (records, _) = trace.records();
    assert!(
        !records
            .iter()
            .any(|record| matches!(record.event, Event::Stall { segment: 1, .. })),
        "the reader was never left waiting for the raced segment"
    );
}

/// A read-ahead body that goes silent halfway on one connection, while the reader is held
/// on an earlier segment and later segments finish on the provider's other connections.
#[tokio::test]
async fn a_read_ahead_body_that_goes_silent_is_raced_once_its_provider_is_shown_alive() {
    const HEAD_STALL: Duration = Duration::from_secs(6);
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup_timed(&corpus, &[&server], Duration::from_secs(20));
    // Every reply for segment 0 is late, its hedges too, so the reader stays on it.
    server.stall_article(&corpus.articles[0].message_id, usize::MAX, HEAD_STALL);
    // Half of segment 1 arrives, then nothing; the release drops the connection.
    let (silent, release_silent) = server.drop_midway(&corpus.articles[1].message_id);
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 4).with_trace(Arc::clone(&trace));
    let reading = tokio::spawn(async move {
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        all
    });

    silent.await.unwrap();
    // Segments 2 and 3 finish on other connections of the same provider, so the silence
    // is the connection's, and the duplicate takes segment 1 before the reader gets there.
    assert!(
        raced(&trace, 1, Duration::from_secs(4)).await,
        "the silent read-ahead body is raced while the reader is on an earlier segment"
    );
    let all = tokio::time::timeout(Duration::from_secs(15), reading)
        .await
        .expect("a silent read-ahead body never holds the reader")
        .unwrap();
    assert!(all == corpus.data, "sequential read");
    let (records, _) = trace.records();
    assert!(
        !records
            .iter()
            .any(|record| matches!(record.event, Event::Stall { segment: 1, .. })),
        "the reader was never left waiting for the raced segment"
    );
    drop(release_silent);
}

#[tokio::test]
async fn a_silent_read_ahead_body_is_not_raced_without_proof_that_its_provider_is_alive() {
    const HEAD_STALL: Duration = Duration::from_secs(6);
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup_timed(&corpus, &[&server], Duration::from_secs(20));
    server.stall_article(&corpus.articles[0].message_id, usize::MAX, HEAD_STALL);
    let (silent, release_silent) = server.drop_midway(&corpus.articles[1].message_id);
    let trace = Arc::new(Trace::new(10_000));
    // A window of two has no later segment that could show the provider answering.
    let mut reader = SegmentReader::new(client, layout, 2).with_trace(Arc::clone(&trace));
    let reading = tokio::spawn(async move {
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        all
    });

    silent.await.unwrap();
    assert!(
        !raced(&trace, 1, Duration::from_millis(3500)).await,
        "no later segment finished on another connection, so the provider may only be slow"
    );
    release_silent.send(()).unwrap();
    let all = tokio::time::timeout(Duration::from_secs(20), reading)
        .await
        .expect("the read finishes once the connection drops")
        .unwrap();
    assert!(all == corpus.data, "sequential read");
}

#[tokio::test]
async fn read_ahead_races_can_be_turned_off() {
    const STALL: Duration = Duration::from_secs(4);
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let (arrived, release) = server.hold_trailer(&corpus.articles[0].message_id);
    let stalled = corpus.articles[1].message_id.clone();
    server.stall_article(&stalled, 1, STALL);
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = SegmentReader::new(client, layout, 2)
        .with_read_ahead_hedges(0)
        .with_trace(Arc::clone(&trace));
    let reading = tokio::spawn(async move {
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        all
    });

    arrived.await.unwrap();
    // Off: the window's second segment is not raced while the reader is on the first.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let (records, _) = trace.records();
    assert!(
        !records
            .iter()
            .any(|record| matches!(record.event, Event::Hedge { .. })),
        "nothing is raced ahead of the reader"
    );
    release.send(()).unwrap();
    let all = tokio::time::timeout(Duration::from_secs(5), reading)
        .await
        .expect("the stalled successor is raced once the reader waits on it")
        .unwrap();
    assert!(all == corpus.data, "sequential read");
    assert_eq!(server.stalled(&stalled), 1, "the head's own race served it");
}

/// Whether `segment` is raced and served by that race within `within`; the reader runs on
/// while this polls.
async fn raced(trace: &Trace, segment: u32, within: Duration) -> bool {
    let deadline = std::time::Instant::now() + within;
    while std::time::Instant::now() < deadline {
        let (records, _) = trace.records();
        if records
            .iter()
            .any(|record| matches!(record.event, Event::HedgeWon { segment: at, ns } if at == segment && ns > 0))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[tokio::test]
async fn a_streamed_segment_that_fails_its_crc_is_still_reported() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 2, SIZE);
    let mut bad = corpus.articles.clone();
    // Flip an encoded data byte on the third line: it decodes, but the CRC fails.
    let wire = &mut bad[0].wire;
    let line = wire
        .iter()
        .enumerate()
        .filter(|&(_, &b)| b == b'\n')
        .nth(2)
        .unwrap()
        .0;
    let at = line
        + 1
        + wire[line + 1..]
            .iter()
            .position(|&b| b.is_ascii_lowercase() && b != b'z')
            .unwrap();
    wire[at] += 1;
    // A second per article: the reader streams segment 0 whole from the first provider
    // and moves on while the second one, holding the same corrupt copy, is retried.
    let impairment = Impairment {
        bandwidth: Some(SIZE as u64),
        ..Impairment::default()
    };
    let a = LoopbackServer::start_impaired(bad.clone(), impairment)
        .await
        .unwrap();
    let b = LoopbackServer::start_impaired(bad, impairment)
        .await
        .unwrap();
    let (client, layout) = setup_on(&corpus, &[&a, &b]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let report: Report = Arc::new(move |index, fault| {
        let _ = tx.send((index, fault));
    });
    let mut reader = SegmentReader::new(client, layout, 1).with_report(report);
    reader.read_to_end(&mut Vec::new()).await.unwrap();
    drop(reader);
    let reported = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await;
    assert_eq!(reported.unwrap(), Some((0, Fault::Corrupt)));
}

fn setup(corpus: &Corpus, server: &LoopbackServer) -> (Arc<Client>, Arc<Layout>) {
    setup_on(corpus, &[server])
}

#[tokio::test]
async fn the_watch_shows_what_a_blocked_read_waits_on() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    // Never greets, so every fetch waits for a connection.
    let server = LoopbackServer::start_hanging(corpus.articles.clone(), 0, 0, Duration::ZERO)
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let budget = Budget::new(64 * ARTICLE_SIZE);
    let watch = Arc::new(Watch::default());
    let mut reader = SegmentReader::new(client, layout, 8)
        .with_budget(budget.clone())
        .with_watch(Arc::clone(&watch));

    let read = tokio::time::timeout(Duration::from_secs(1), reader.read(&mut [0; 1])).await;
    assert!(read.is_err(), "the read blocks");
    let (segment, wait) = watch.head().unwrap();
    assert_eq!(segment, 0);
    let wait = wait.unwrap();
    assert_eq!((wait.stage, wait.provider), (Stage::Connection, Some(0)));
    assert!(wait.elapsed >= Duration::from_millis(500), "{wait:?}");
    assert!(watch.budget() > 0, "read-ahead holds budget");

    drop(reader);
    for _ in 0..200 {
        if watch.budget() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(watch.budget(), 0);
    assert_eq!(budget.available(), 64 * ARTICLE_SIZE);
}

#[tokio::test]
async fn a_reader_joining_a_fetch_shows_the_fetch_it_waits_on() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start_hanging(corpus.articles.clone(), 0, 0, Duration::ZERO)
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let cache = Arc::new(Cache::new(true, 64 * ARTICLE_SIZE as u64));
    let reader = |watch: &Arc<Watch>| {
        SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8)
            .with_cache(Arc::clone(&cache))
            .with_watch(Arc::clone(watch))
    };
    let (first, second) = (Arc::new(Watch::default()), Arc::new(Watch::default()));
    let (mut a, mut b) = (reader(&first), reader(&second));

    let wait = Duration::from_millis(300);
    assert!(
        tokio::time::timeout(wait, a.read(&mut [0; 1]))
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(wait, b.read(&mut [0; 1]))
            .await
            .is_err()
    );
    let (_, Some(led)) = first.head().unwrap() else {
        panic!("the first reader has a fetch")
    };
    let (segment, Some(joined)) = second.head().unwrap() else {
        panic!("the second reader has a fetch")
    };
    assert_eq!(segment, 0);
    assert!(!led.joined && joined.joined);
    assert_eq!(joined.flight, led.flight);
    assert_eq!(
        (joined.stage, joined.provider),
        (Stage::Connection, Some(0))
    );
    assert!(
        joined.elapsed >= wait,
        "the leader's time in stage: {joined:?}"
    );
}

#[tokio::test]
async fn the_watch_counts_the_articles_each_provider_delivered() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let mut partial = corpus.articles.clone();
    partial.remove(MISSING);
    let primary = LoopbackServer::start(partial).await.unwrap();
    let backup = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup_on(&corpus, &[&primary, &backup]);
    let watch = Arc::new(Watch::default());
    let mut reader = SegmentReader::new(client, layout, 8).with_watch(Arc::clone(&watch));
    reader.read_to_end(&mut Vec::new()).await.unwrap();

    let size = ARTICLE_SIZE as u64;
    let mut supplied: Vec<_> = watch
        .supplied()
        .iter()
        .map(|s| (s.provider, s.articles, s.bytes))
        .collect();
    supplied.sort_unstable();
    assert_eq!(supplied, [(0, 11, 11 * size), (1, 1, size)]);
}

/// [`setup`] with `servers` as providers, tried in order.
fn setup_on(corpus: &Corpus, servers: &[&LoopbackServer]) -> (Arc<Client>, Arc<Layout>) {
    setup_timed(corpus, servers, Duration::from_secs(5))
}

fn setup_timed(
    corpus: &Corpus,
    servers: &[&LoopbackServer],
    timeout: Duration,
) -> (Arc<Client>, Arc<Layout>) {
    let article_size = corpus.data.len() / corpus.articles.len();
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let layout = Layout::new(
        corpus
            .articles
            .iter()
            .map(|a| Segment {
                message_id: a.message_id.clone(),
                size: article_size as u64,
                expect: None,
                trusted: false,
            })
            .collect(),
    );
    let client = Client::new(servers.iter().zip(0..).map(|(server, priority)| {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            timeout,
        )
        .unwrap();
        Provider {
            pool: Pool::new(endpoint, config, Downloads::new(32)).unwrap(),
            key: format!("p{priority}"),
            name: String::new(),
            priority,
            backbone: None,
        }
    }));
    (Arc::new(client), Arc::new(layout))
}

#[tokio::test]
async fn a_provider_copy_after_a_damaged_repair_skips_a_bad_cache_and_clears_the_hole() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.iter().cloned())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let damaged = corpus.articles[MISSING].message_id.clone();
    let cache = Arc::new(Cache::new(true, 1_000_000));
    cache.insert(&damaged, &kept(0, bytes::Bytes::from(vec![9; 2])));
    // The lookup installs once, so shared state turns the local repair off later.
    let local = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let lookup = Arc::clone(&local);
    client.set_repairs(Box::new(move |id| {
        if !lookup.load(std::sync::atomic::Ordering::SeqCst)
            || !matches!(id, infinidysk_nntp::RepairKey::Article(id) if id == damaged)
        {
            return None;
        }
        Some(Box::pin(async {
            Err(infinidysk_nntp::Error::Repair(
                "stored article is missing or corrupt",
            ))
        }))
    }));
    let gaps = Arc::new(Gaps::default());
    gaps.refresh([MISSING].into_iter().collect(), true);

    let mut reader = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 3)
        .with_cache(cache)
        .with_gaps(Arc::clone(&gaps));
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, corpus.data, "a wrong-size cache entry is not served");

    local.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut reader = SegmentReader::new(client, layout, 3).with_gaps(gaps);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(
        bytes, corpus.data,
        "a hole a provider served is asked again"
    );
}

#[tokio::test]
async fn a_damaged_local_repair_falls_back_to_providers_and_reports_only_when_they_miss() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    for provider_has_it in [true, false] {
        let served = corpus
            .articles
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (provider_has_it || i != MISSING).then_some(a.clone()));
        let server = LoopbackServer::start(served).await.unwrap();
        let (client, layout) = setup(&corpus, &server);
        let damaged = corpus.articles[MISSING].message_id.clone();
        client.set_repairs(Box::new(move |id| {
            if !matches!(id, infinidysk_nntp::RepairKey::Article(id) if id == damaged) {
                return None;
            }
            Some(Box::pin(async {
                Err(infinidysk_nntp::Error::Repair(
                    "stored article is missing or corrupt",
                ))
            }))
        }));
        let mut reader = SegmentReader::new(client, layout, 3);
        let mut bytes = Vec::new();
        let result = reader.read_to_end(&mut bytes).await;
        if provider_has_it {
            result.unwrap();
            assert_eq!(bytes, corpus.data, "the provider's copy serves the article");
        } else {
            let error = result.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("stored article is missing or corrupt"),
                "the local error is reported when no provider has the article: {error}"
            );
        }
    }
}

/// A body to keep in a cache, posted at `offset` and announcing its own length.
fn kept(offset: u64, data: bytes::Bytes) -> infinidysk_nntp::Body {
    infinidysk_nntp::Body {
        announced: data.len() as u64,
        data,
        offset,
        file_size: 0,
        part: None,
        total: None,
    }
}

/// `wire` with its `pcrc32=` value replaced by `crc`.
fn with_crc(wire: &[u8], crc: &str) -> Vec<u8> {
    let key = b"pcrc32=";
    let at = wire.windows(key.len()).rposition(|w| w == key).unwrap() + key.len();
    [&wire[..at], crc.as_bytes(), &wire[at + 8..]].concat()
}

#[tokio::test]
async fn a_retry_never_mixes_its_bytes_with_a_failed_copy_already_read() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 1, SIZE);
    let crc = |wire: &[u8]| {
        let key = b"pcrc32=";
        let at = wire.windows(key.len()).rposition(|w| w == key).unwrap() + key.len();
        String::from_utf8(wire[at..at + 8].to_vec()).unwrap()
    };
    let good = crc(&corpus.articles[0].wire);
    // Another post's bytes posted the same way, failing the right article's CRC; and the
    // right bytes with a CRC that fails.
    let other = Corpus::generate(7, 1, SIZE).articles[0].wire.clone();
    let wrong = with_crc(&other, &good);
    let damaged = with_crc(&corpus.articles[0].wire, "0badc0de");
    for (copy, differs) in [(wrong, true), (damaged, false)] {
        let mut first = corpus.articles.clone();
        first[0].wire = copy;
        // A second per article, so the reader takes streamed bytes before the CRC fails.
        let slow = Impairment {
            bandwidth: Some(SIZE as u64),
            ..Impairment::default()
        };
        let a = LoopbackServer::start_impaired(first, slow).await.unwrap();
        let b = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let (client, layout) = setup_on(&corpus, &[&a, &b]);
        let mut reader = SegmentReader::new(client, layout, 1);
        let mut head = vec![0; 1024];
        let n = reader.read(&mut head).await.unwrap();
        assert!(n > 0, "streamed bytes are read before the article ends");
        let mut rest = Vec::new();
        if differs {
            // The bytes already read are the failed copy's; the read says so before any
            // byte of the second copy follows them.
            let error = reader.read_to_end(&mut rest).await.unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            let taken = n + rest.len();
            assert!(
                taken < SIZE,
                "the end of the segment waited for the whole copy"
            );
            let mut tail = Vec::new();
            reader.read_to_end(&mut tail).await.unwrap();
            assert_eq!(
                tail,
                corpus.data[taken..],
                "the next read serves the whole copy"
            );
        } else {
            reader.read_to_end(&mut rest).await.unwrap();
            assert_eq!([&head[..n], &rest[..]].concat(), corpus.data);
        }
    }
}

#[tokio::test]
async fn whole_articles_waits_for_verified_copy_on_slow_crc_failure() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 1, SIZE);
    let key = b"pcrc32=";
    let wire = &corpus.articles[0].wire;
    let at = wire.windows(key.len()).rposition(|w| w == key).unwrap() + key.len();
    let good = String::from_utf8(wire[at..at + 8].to_vec()).unwrap();
    let other = Corpus::generate(7, 1, SIZE).articles[0].wire.clone();
    let mut first = corpus.articles.clone();
    first[0].wire = with_crc(&other, &good);
    let slow = Impairment {
        bandwidth: Some(SIZE as u64),
        ..Impairment::default()
    };
    let a = LoopbackServer::start_impaired(first, slow).await.unwrap();
    let b = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup_on(&corpus, &[&a, &b]);
    let mut reader = SegmentReader::new(client, layout, 1).with_whole_articles();
    let mut head = vec![0; 1024];
    reader.read_exact(&mut head).await.unwrap();
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).await.unwrap();
    assert_eq!([&head[..], &rest[..]].concat(), corpus.data);
}

#[tokio::test]
async fn a_retry_after_a_seek_compares_only_the_bytes_read() {
    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 1, SIZE);
    let key = b"pcrc32=";
    let wire = &corpus.articles[0].wire;
    let at = wire.windows(key.len()).rposition(|w| w == key).unwrap() + key.len();
    let good = String::from_utf8(wire[at..at + 8].to_vec()).unwrap();
    // A copy that differs only before the seek point, failing the right CRC.
    let mut differs = corpus.data.clone();
    for byte in &mut differs[..500] {
        *byte ^= 0xFF;
    }
    let mut copy = infinidysk_testkit::post("x", "loopback.bin", &differs, SIZE).remove(0);
    copy.message_id.clone_from(&corpus.articles[0].message_id);
    copy.wire = with_crc(&copy.wire, &good);
    let slow = Impairment {
        bandwidth: Some(SIZE as u64),
        ..Impairment::default()
    };
    let a = LoopbackServer::start_impaired([copy], slow).await.unwrap();
    let b = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup_on(&corpus, &[&a, &b]);
    let mut reader = SegmentReader::new(client, layout, 1);
    reader.seek(SeekFrom::Start(1000)).await.unwrap();
    let mut head = vec![0; 100];
    let n = reader.read(&mut head).await.unwrap();
    assert!(n > 0);
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).await.unwrap();
    assert_eq!([&head[..n], &rest[..]].concat(), corpus.data[1000..]);
}

#[tokio::test]
async fn a_gating_head_read_overtakes_the_read_ahead_bulk_of_a_parallel_reader() {
    let corpus = Corpus::generate(1025, 32, ARTICLE_SIZE);
    let article_size = corpus.data.len() / corpus.articles.len();
    // One delayed status line per article, so a single shared download permit is
    // held for the whole delay by whichever fetch won it.
    let delay = Duration::from_millis(150);
    let server = LoopbackServer::start_impaired(
        corpus.articles.clone(),
        Impairment {
            response_delay: delay,
            ..Impairment::default()
        },
    )
    .await
    .unwrap();
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let layout = Arc::new(Layout::new(
        corpus
            .articles
            .iter()
            .map(|a| Segment {
                message_id: a.message_id.clone(),
                size: article_size as u64,
                expect: None,
                trusted: false,
            })
            .collect(),
    ));
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let downloads = Downloads::new(1);
    let client = Arc::new(Client::new(vec![Provider {
        pool: Pool::new(endpoint, config, downloads).unwrap(),
        key: "p0".to_string(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]));
    // A prefetching player fills the one permit with its read-ahead bulk...
    let mut a = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8);
    assert_eq!(a.read(&mut [0]).await.unwrap(), 1);
    // ...while a second one seeks far and asks for a single byte.
    let mut b = SegmentReader::new(Arc::clone(&client), Arc::clone(&layout), 8);
    b.seek(SeekFrom::Start(20 * article_size as u64))
        .await
        .unwrap();
    // Without the gating overtake the byte waits for A's whole window first,
    // which needs eight more delayed replies than the two the overtake costs.
    let started = std::time::Instant::now();
    let byte = tokio::time::timeout(5 * delay, b.read(&mut [0])).await;
    let elapsed = started.elapsed();
    assert_eq!(
        byte.expect("the gated head read answers within a few delays")
            .unwrap(),
        1
    );
    assert!(
        elapsed < 4 * delay,
        "the gated head did not overtake the bulk: {elapsed:?}"
    );
    // Only A's head, at most one bulk fetch and B's head have been issued.
    assert!(
        server.body_commands() < 6,
        "the bulk drained before the gated head: {}",
        server.body_commands()
    );
    let mut rest = Vec::new();
    a.read_to_end(&mut rest).await.unwrap();
    assert_eq!(rest, corpus.data[1..]);
}

/// The layout of `corpus.articles[range]`, for sessions that read different files.
fn slice_layout(corpus: &Corpus, range: std::ops::Range<usize>) -> Arc<Layout> {
    Arc::new(Layout::new(
        corpus.articles[range]
            .iter()
            .map(|a| Segment {
                message_id: a.message_id.clone(),
                size: ARTICLE_SIZE as u64,
                expect: None,
                trusted: false,
            })
            .collect(),
    ))
}

/// A cap of zero is no cap at all (#569).
#[test]
fn a_cap_of_zero_is_unlimited_and_builds_nothing() {
    assert!(ConnectionCap::new(0).is_none());
    let cap = ConnectionCap::new(3).unwrap();
    assert_eq!((cap.limit(), cap.available()), (3, 3));
}

/// Cap 1 still streams the whole file in order, with read-ahead queued behind its one
/// connection: no deadlock, and the server never sees a second connection (#569).
#[tokio::test]
async fn a_cap_of_one_streams_the_file_on_one_connection() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut reader = SegmentReader::new(client, layout, 8)
        .with_budget(Budget::new(64 * ARTICLE_SIZE))
        .with_connection_cap(ConnectionCap::new(1));
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), reader.read_to_end(&mut bytes))
        .await
        .expect("read-ahead inside the cap does not deadlock")
        .unwrap();
    assert_eq!(bytes, corpus.data);
    assert_eq!(server.peak_connections(), 1);
}

/// Seeking inside a capped session aborts its read-ahead and releases the permits it
/// held, so the new position is not starved by the old window (#569).
#[tokio::test]
async fn a_seek_in_a_capped_session_frees_its_permits() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, layout) = setup(&corpus, &server);
    let mut reader =
        SegmentReader::new(client, layout, 8).with_connection_cap(ConnectionCap::new(1));
    let mut first = [0; 16];
    reader.read_exact(&mut first).await.unwrap();
    reader
        .seek(SeekFrom::Start((9 * ARTICLE_SIZE) as u64))
        .await
        .unwrap();
    let mut after = vec![0; ARTICLE_SIZE];
    tokio::time::timeout(Duration::from_secs(10), reader.read_exact(&mut after))
        .await
        .expect("the seek target is not starved")
        .unwrap();
    assert_eq!(after, corpus.data[9 * ARTICLE_SIZE..10 * ARTICLE_SIZE]);
}

/// With cap N a session never has more than N fetches on the wire, and another session
/// still gets the pool meanwhile (#569).
#[tokio::test]
async fn a_capped_session_leaves_the_pool_to_other_sessions() {
    const CAP: u32 = 2;
    let corpus = Corpus::generate(1025, 16, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, _) = setup(&corpus, &server);
    // Session A reads articles 0..8, every one held at the server; session B reads 8..16.
    let held: Vec<_> = (0..8)
        .map(|i| server.hold_article(&corpus.articles[i].message_id))
        .collect();
    let mut a = SegmentReader::new(Arc::clone(&client), slice_layout(&corpus, 0..8), 8)
        .with_connection_cap(ConnectionCap::new(CAP));
    let a_read = tokio::spawn(async move {
        let mut bytes = Vec::new();
        a.read_to_end(&mut bytes).await.unwrap();
        bytes
    });
    let mut b = SegmentReader::new(Arc::clone(&client), slice_layout(&corpus, 8..16), 8);
    let mut b_bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), b.read_to_end(&mut b_bytes))
        .await
        .expect("session B is not starved by the capped session A")
        .unwrap();
    assert_eq!(b_bytes, corpus.data[8 * ARTICLE_SIZE..]);

    let (mut arrivals, mut releases): (Vec<_>, Vec<_>) = held.into_iter().unzip();
    let arrived = |arrivals: &mut Vec<tokio::sync::oneshot::Receiver<()>>| {
        arrivals
            .iter_mut()
            .filter_map(|rx| rx.try_recv().ok())
            .count()
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        arrived(&mut arrivals),
        CAP as usize,
        "A has exactly its cap in flight"
    );
    // Releasing them lets the rest through, still within the cap.
    for release in releases.drain(..) {
        let _ = release.send(());
    }
    let a_bytes = tokio::time::timeout(Duration::from_secs(10), a_read)
        .await
        .expect("A finishes once its articles are released")
        .unwrap();
    assert_eq!(a_bytes, corpus.data[..8 * ARTICLE_SIZE]);
}

/// Two sessions under the same cap both finish, neither starves the other, and the pool
/// stays within its own bound (#569).
#[tokio::test]
async fn two_capped_sessions_share_the_pool_fairly() {
    let corpus = Corpus::generate(1025, 24, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, _) = setup(&corpus, &server);
    let read = |range: std::ops::Range<usize>| {
        let mut reader = SegmentReader::new(Arc::clone(&client), slice_layout(&corpus, range), 8)
            .with_budget(Budget::new(64 * ARTICLE_SIZE))
            .with_connection_cap(ConnectionCap::new(2));
        tokio::spawn(async move {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).await.unwrap();
            bytes
        })
    };
    let (a, b) = (read(0..12), read(12..24));
    let (a, b) = tokio::time::timeout(Duration::from_secs(15), async { (a.await, b.await) })
        .await
        .expect("both sessions finish");
    assert_eq!(a.unwrap(), corpus.data[..12 * ARTICLE_SIZE]);
    assert_eq!(b.unwrap(), corpus.data[12 * ARTICLE_SIZE..]);
    assert!(server.peak_connections() <= 4, "the pool bound still holds");
}

#[tokio::test]
async fn strict_tail_reads_only_a_verified_prefix_at_the_requested_offset() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, _) = setup(&corpus, &server);
    for cache in [None, Some(Arc::new(Cache::new(true, 1 << 20)))] {
        for (size, expect, valid) in [
            (7, Expect::at_least(0, 7), true),
            (7, Expect::at_least(1, 7), false),
            (7, Expect::exact(0, 7), false),
            (7, Expect::at(0), false),
            (16_385, Expect::at_least(0, 16_385), false),
        ] {
            let layout = Arc::new(Layout::new(vec![Segment {
                message_id: corpus.articles[0].message_id.clone(),
                size,
                expect: Some(expect),
                trusted: false,
            }]));
            let mut reader = SegmentReader::new(Arc::clone(&client), layout, 1).with_strict();
            if let Some(cache) = &cache {
                reader = reader.with_cache(Arc::clone(cache));
            }
            let mut got = Vec::new();
            let result = reader.read_to_end(&mut got).await;
            if valid {
                assert_eq!(result.unwrap(), 7);
                assert_eq!(&got, &corpus.data[..7]);
            } else {
                assert!(result.is_err(), "{expect:?}");
                assert_eq!(got, [] as [u8; 0]);
            }
        }
    }
}

#[tokio::test]
async fn strict_reads_reject_same_length_misplaced_articles_without_retry() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let id = &corpus.articles[0].message_id;
    let layout = Arc::new(Layout::new(vec![Segment {
        message_id: id.clone(),
        size: ARTICLE_SIZE as u64,
        expect: Some(Expect::exact(1, u32::try_from(ARTICLE_SIZE).unwrap())),
        trusted: false,
    }]));
    for repaired in [false, true] {
        let (client, _) = setup(&corpus, &server);
        if repaired {
            client.set_repairs(Box::new(|_| {
                Some(Box::pin(async {
                    let mut body = kept(0, bytes::Bytes::from(vec![1; ARTICLE_SIZE]));
                    body.file_size = ARTICLE_SIZE as u64;
                    Ok(Some(body))
                }))
            }));
        }
        let before = server.body_commands();
        let mut reader = SegmentReader::new(client, Arc::clone(&layout), 1).with_strict();
        let mut got = Vec::new();
        let result = reader.read_to_end(&mut got).await;
        assert_eq!(server.body_commands() - before, 1);
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Other);
        assert_eq!(got, [] as [u8; 0]);
    }
}

#[tokio::test]
async fn strict_repair_refetch_keeps_the_offset_after_a_short_cache_hit() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let (client, _) = setup(&corpus, &server);
    client.set_repairs(Box::new(|_| {
        Some(Box::pin(async {
            Err(infinidysk_nntp::Error::Repair("unreadable repair"))
        }))
    }));
    let id = &corpus.articles[0].message_id;
    let cache = Arc::new(Cache::new(true, 1 << 20));
    cache.insert(id, &kept(1, bytes::Bytes::from_static(b"short")));
    let layout = Arc::new(Layout::new(vec![Segment {
        message_id: id.clone(),
        size: ARTICLE_SIZE as u64,
        expect: Some(Expect::at(1)),
        trusted: false,
    }]));
    let mut reader = SegmentReader::new(client, layout, 1)
        .with_cache(cache)
        .with_strict();
    let mut got = Vec::new();
    let error = reader.read_to_end(&mut got).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "local repair unavailable: unreadable repair"
    );
    assert_eq!(server.body_commands(), 1);
    assert_eq!(got, [] as [u8; 0]);
}

#[tokio::test]
async fn strict_reads_use_a_verified_prefix_of_a_local_repair() {
    let corpus = Corpus::generate(1025, 1, ARTICLE_SIZE);
    let server = LoopbackServer::start([]).await.unwrap();
    let (client, _) = setup(&corpus, &server);
    client.set_repairs(Box::new(|_| {
        Some(Box::pin(async {
            let mut body = kept(100, bytes::Bytes::from_static(b"abcdef"));
            body.file_size = 106;
            Ok(Some(body))
        }))
    }));
    let layout = Arc::new(Layout::new(vec![Segment {
        message_id: corpus.articles[0].message_id.clone(),
        size: 3,
        expect: Some(Expect::at_least(100, 3)),
        trusted: false,
    }]));
    let mut reader = SegmentReader::new(client, layout, 1).with_strict();
    let mut got = Vec::new();
    reader.read_to_end(&mut got).await.unwrap();
    assert_eq!(got, b"abc");
    assert_eq!(server.body_commands(), 0);
}

#[tokio::test]
async fn stalled_same_priority_provider_demotes_for_playback_while_keeping_retention_fallback() {
    let corpus = Corpus::generate(1025, 10, ARTICLE_SIZE);
    let stalled = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    // Hold segments 0..9 on p0 so pre-reply hedges cancel and drain-cut p0; keep segment 9
    // fast and exclusive to p0 while same-priority p1 returns 430 for segment 9.
    let mut holds = Vec::new();
    for article in &corpus.articles[..9] {
        let (_arrived, release) = stalled.hold_article(&article.message_id);
        holds.push(release);
    }
    let peer = LoopbackServer::start(corpus.articles[..9].to_vec())
        .await
        .unwrap();

    let make_provider = |srv: &LoopbackServer, key: &str| {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            srv.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(30),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(30),
            min_connections: 0,
        };
        Provider {
            pool: Pool::new(endpoint, config, Downloads::new(4)).unwrap(),
            key: key.into(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }
    };
    let client = Arc::new(Client::new([
        make_provider(&stalled, "p0"),
        make_provider(&peer, "p1"),
    ]));
    let layout = Arc::new(Layout::new(
        corpus
            .articles
            .iter()
            .map(|a| Segment {
                message_id: a.message_id.clone(),
                size: ARTICLE_SIZE as u64,
                expect: None,
                trusted: false,
            })
            .collect(),
    ));

    let mut reader = SegmentReader::new(Arc::clone(&client), layout, 1).with_prewarm(false);
    let mut buf = vec![0_u8; ARTICLE_SIZE];
    let mut got = Vec::with_capacity(corpus.data.len());
    let wait_p0_idle = || async {
        tokio::time::timeout(Duration::from_secs(4), async {
            while client.stats()[0].busy != 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("p0 finished draining its cancelled pre-reply request");
    };
    let mut demoted = false;
    let mut p0_after_demote = 0;
    let mut prev_p0_bodies = 0;
    for seg in 0..corpus.articles.len() {
        tokio::time::timeout(Duration::from_secs(5), reader.read_exact(&mut buf))
            .await
            .unwrap_or_else(|_| panic!("segment {seg} timed out"))
            .unwrap();
        got.extend_from_slice(&buf);
        if !demoted {
            let bodies = stalled.body_commands();
            if bodies > prev_p0_bodies {
                // Wait for each pre-reply drain cutoff (2 s) to settle before the next
                // segment so three distinct coalesced stalls demote p0 deterministically.
                wait_p0_idle().await;
                prev_p0_bodies = stalled.body_commands();
                if prev_p0_bodies >= 3 {
                    demoted = true;
                    p0_after_demote = prev_p0_bodies;
                } else {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }
        } else if seg < 9 {
            assert_eq!(
                stalled.body_commands(),
                p0_after_demote,
                "demoted p0 must not receive new primary playback segment {seg}"
            );
        }
    }

    assert!(demoted, "p0 should have reached 3 pre-reply drain cutoffs");
    assert_eq!(got, corpus.data);
    assert_eq!(
        client.stats()[0].trips,
        0,
        "pre-reply drain cutoffs must not trip the shared circuit breaker"
    );
    assert!(client.stats()[0].open_for.is_none());
    assert_eq!(
        stalled.body_commands(),
        p0_after_demote + 1,
        "demoted p0 must serve exactly the retention-gap fallback segment after p1 returns 430"
    );
    drop(holds);
}

#[tokio::test]
async fn a_repair_storage_outage_serves_providers_and_never_fills_or_reports_a_hole() {
    let corpus = Corpus::generate(1025, 12, ARTICLE_SIZE);
    for provider_has_it in [true, false] {
        let served = corpus
            .articles
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (provider_has_it || i != MISSING).then_some(a.clone()));
        let server = LoopbackServer::start(served).await.unwrap();
        let (client, layout) = setup(&corpus, &server);
        let repaired = corpus.articles[MISSING].message_id.clone();
        client.set_repairs(Box::new(move |id| {
            if !matches!(id, infinidysk_nntp::RepairKey::Article(id) if id == repaired) {
                return None;
            }
            Some(Box::pin(async {
                Err(infinidysk_nntp::Error::RepairUnavailable)
            }))
        }));
        // A known hole would normally play as filler without asking anyone.
        let gaps = Arc::new(Gaps::default());
        gaps.refresh([MISSING].into_iter().collect(), true);
        let reported = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&reported);
        let mut reader = SegmentReader::new(client, layout, 3)
            .with_gaps(gaps)
            .with_report(Arc::new(move |index, _| seen.lock().unwrap().push(index)));
        let mut bytes = Vec::new();
        let result = reader.read_to_end(&mut bytes).await;
        if provider_has_it {
            result.unwrap();
            assert_eq!(bytes, corpus.data, "the provider's copy serves the article");
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.to_string(), "repair storage is unavailable");
            assert_eq!(bytes, &corpus.data[..MISSING * ARTICLE_SIZE], "no filler");
        }
        assert!(reported.lock().unwrap().is_empty(), "no hole is reported");
    }
}
