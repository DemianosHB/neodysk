#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::io::SeekFrom;
use std::sync::Arc;
use std::time::Duration;

use infinidysk_core::trace::{Event, Step, Trace};
use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_stream::{Layout, Pace, Segment, SegmentReader};
use infinidysk_testkit::{Corpus, LoopbackServer};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const ARTICLE: usize = 128 * 1024;
const MIB: usize = 1024 * 1024;
const SEGMENTS: usize = 600;

struct File {
    corpus: Corpus,
    client: Arc<Client>,
    layout: Arc<Layout>,
    _server: LoopbackServer,
}

impl File {
    async fn new() -> Self {
        let corpus = Corpus::generate(1025, SEGMENTS, ARTICLE);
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
                max_connections: 8,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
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
                    size: ARTICLE as u64,
                    expect: None,
                    trusted: true,
                })
                .collect(),
        ));
        Self {
            corpus,
            client,
            layout,
            _server: server,
        }
    }

    fn reader(&self, prefetch: usize, paced: bool, trace: &Arc<Trace>) -> SegmentReader {
        SegmentReader::new(Arc::clone(&self.client), Arc::clone(&self.layout), prefetch)
            .with_paced_read_ahead(paced)
            .with_prewarm(false)
            .with_whole_articles()
            .with_trace(Arc::clone(trace))
    }
}

fn queued(trace: &Trace) -> Vec<u32> {
    let mut segments: Vec<u32> = trace
        .records()
        .0
        .into_iter()
        .filter_map(|record| match record.event {
            Event::Segment {
                segment,
                step: Step::Queued,
                hedge: false,
            } => Some(segment),
            _ => None,
        })
        .collect();
    segments.sort_unstable();
    segments.dedup();
    segments
}

async fn read_at(reader: &mut SegmentReader, file: &File, at: usize, len: usize) -> Vec<u8> {
    reader.seek(SeekFrom::Start(at as u64)).await.unwrap();
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await.unwrap();
    assert_eq!(bytes, file.corpus.data[at..at + len]);
    bytes
}

#[tokio::test]
async fn paced_bounded_read_opens_at_the_floor_and_default_keeps_the_full_window() {
    let file = File::new().await;
    let end = (256 * ARTICLE) as u64;
    let mut opening = Vec::new();
    for paced in [false, true] {
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = file.reader(256, paced, &trace);
        reader.set_end(end);
        read_at(&mut reader, &file, 0, 1).await;
        opening.push(queued(&trace));
    }
    assert_eq!(opening[0], (0..256).collect::<Vec<_>>());
    // 8,000,000 bytes rounds up to 62 articles; completing the first article refills one.
    assert_eq!(opening[1], (0..63).collect::<Vec<_>>());
}

#[tokio::test]
async fn paced_window_grows_with_delivered_bytes_and_stops_at_prefetch() {
    let file = File::new().await;
    let trace = Arc::new(Trace::new(100_000));
    let mut reader = file.reader(128, true, &trace);
    reader.set_end((512 * ARTICLE) as u64);
    read_at(&mut reader, &file, 0, 4 * MIB).await;
    let grown = queued(&trace);
    let head = 4 * MIB / ARTICLE;
    // 2.5x the delivered bytes: past the opening floor, still below the ceiling of 128.
    let ramp = 10 * MIB / ARTICLE;
    assert_eq!(grown.last(), Some(&u32::try_from(head + ramp - 1).unwrap()));
    assert!(grown.len() > 63, "the window did not grow: {}", grown.len());

    read_at(&mut reader, &file, 4 * MIB, 32 * MIB).await;
    let full = queued(&trace);
    let position = 36 * MIB / ARTICLE;
    assert_eq!(
        full.last(),
        Some(&u32::try_from(position + 128 - 1).unwrap())
    );
    assert!(full.iter().all(|&segment| segment < 512));
}

#[tokio::test]
async fn a_range_shorter_than_the_floor_is_queued_whole_and_never_past_end() {
    let file = File::new().await;
    let trace = Arc::new(Trace::new(10_000));
    let mut reader = file.reader(256, true, &trace);
    reader.set_end((96 * ARTICLE) as u64);
    read_at(&mut reader, &file, 64 * ARTICLE, 1).await;
    assert_eq!(queued(&trace), (64..96).collect::<Vec<_>>());
}

#[tokio::test]
async fn only_a_consecutive_range_inherits_the_grown_window() {
    let file = File::new().await;
    let pace = Pace::default();
    let range = 256 * ARTICLE;
    let trace = Arc::new(Trace::new(100_000));
    let mut first = file.reader(256, true, &trace).with_pace(&pace);
    first.set_end(range as u64);
    read_at(&mut first, &file, 0, range).await;
    drop(first);

    let continued = Arc::new(Trace::new(100_000));
    let mut second = file.reader(256, true, &continued).with_pace(&pace);
    second.set_end((2 * range) as u64);
    read_at(&mut second, &file, range, 1).await;
    assert_eq!(queued(&continued), (256..512).collect::<Vec<_>>());
    drop(second);

    for (name, next, other_pace) in [("gap", range / 2, false), ("another client", range, true)] {
        let pace = if other_pace {
            Pace::default()
        } else {
            pace.clone()
        };
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = file.reader(256, true, &trace).with_pace(&pace);
        reader.set_end((next + range) as u64);
        read_at(&mut reader, &file, next, 1).await;
        let queued = queued(&trace);
        let first = u32::try_from(next / ARTICLE).unwrap();
        assert_eq!(queued.first(), Some(&first), "{name}");
        assert_eq!(queued.len(), 63, "{name} did not open at the floor");
    }
}

#[tokio::test]
async fn paced_and_default_readers_serve_identical_bytes() {
    let file = File::new().await;
    let at = 3 * MIB + 17;
    let len = MIB + 3;
    let mut served = Vec::new();
    for paced in [false, true] {
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = file.reader(128, paced, &trace);
        reader.set_end((16 * MIB) as u64);
        served.push(read_at(&mut reader, &file, at, len).await);
    }
    assert_eq!(served[0], served[1]);
}
