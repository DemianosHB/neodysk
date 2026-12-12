//! What PAR2 discovery logs when damaged packet headers exhaust the scanner's rescan budget.
//!
//! Its own test binary: tracing caches which callsites are on per process, so the subscriber
//! is the process-wide default.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.
use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_queue::repair::{Limits, MAX_PADDING_BYTES, discover};
use infinidysk_testkit::{LoopbackServer, post};
use tokio_util::sync::CancellationToken;

const INDEX: &[u8] = include_bytes!("../../par2/tests/fixtures/set.par2");

/// Collects formatted log output.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn lines(&self) -> Vec<String> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn client(server: &LoopbackServer) -> Arc<Client> {
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(3),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(3),
        min_connections: 0,
    };
    Arc::new(Client::new([Provider {
        pool: Pool::new(endpoint, config, Downloads::new(32)).unwrap(),
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]))
}

/// 256 fake Main headers that each claim 64 KiB, then padding, then a valid index.
fn burst_then_index() -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..256 {
        let mut header = [0u8; 64];
        header[..8].copy_from_slice(b"PAR2\0PKT");
        header[8..16].copy_from_slice(&65_536u64.to_le_bytes());
        header[48..64].copy_from_slice(b"PAR 2.0\0Main\0\0\0\0");
        data.extend_from_slice(&header);
    }
    data.resize(84_000, 0);
    data.extend_from_slice(INDEX);
    data
}

#[tokio::test]
async fn discovery_behind_damaged_headers_finds_the_set_and_warns_once() {
    let logs = Captured::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let articles = post("burst", "burst.par2", &burst_then_index(), 16_384);
    let mut xml = String::from("<nzb><file subject=\"burst.par2\"><segments>");
    for (i, article) in articles.iter().enumerate() {
        write!(
            xml,
            "<segment bytes=\"1\" number=\"{}\">{}</segment>",
            i + 1,
            article.message_id
        )
        .unwrap();
    }
    xml.push_str("</segments></file></nzb>");
    let nzb = infinidysk_queue::nzb::parse(xml.as_bytes()).unwrap();
    let server = LoopbackServer::start(articles).await.unwrap();
    let limits = Limits {
        requests: 100,
        decoded_bytes: 512_000_000,
        memory_bytes: 64_000_000,
        comparisons: 1_000_000,
        retained_bytes: 1_000_000,
        padding_bytes: MAX_PADDING_BYTES,
    };

    let (reader, _, _) = discover(&client(&server), &nzb, limits, &CancellationToken::new())
        .await
        .unwrap();

    assert!(reader.rescan_limited());
    assert_eq!(
        reader.sets(),
        vec![infinidysk_par2::read(INDEX).set_id.unwrap()]
    );
    let lines = logs.lines();
    let warnings: Vec<_> = lines.iter().filter(|l| l.contains(" WARN ")).collect();
    assert_eq!(warnings.len(), 1, "{lines:#?}");
    assert!(warnings[0].contains("reason="), "{lines:#?}");
    assert!(warnings[0].contains("rescan budget"), "{lines:#?}");
}
