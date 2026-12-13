//! The decode buffer's heap use while an article grows to the decode limit. Alone in its
//! test binary: `decoding_article_bytes` is process-wide, so another test's buffers would
//! count against the bound.

#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use infinidysk_nntp::{
    Client, Downloads, Endpoint, MAX_DECODED_LEN, Pool, PoolConfig, Provider, TlsMode, Workload,
    decoding_article_bytes,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Extra capacity the reader keeps so `\r\n=yend` fits without growing the buffer.
const DECODE_SLACK: u64 = 64;

/// Answers every BODY with `reply`.
async fn raw_server(reply: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let reply = Arc::new(reply);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let reply = Arc::clone(&reply);
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                write.write_all(b"200 ready\r\n").await.unwrap();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.starts_with("BODY ") {
                        write.write_all(&reply).await.unwrap();
                    } else {
                        write.write_all(b"500 unsupported\r\n").await.unwrap();
                    }
                }
            });
        }
    });
    port
}

/// A body that announces far less than it holds, so the buffer has to grow: a decoded
/// article of exactly `MAX_DECODED_LEN` bytes, whose capacity never passes the limit
/// plus its slack (a doubling `reserve` would take it to about twice the limit).
#[tokio::test]
async fn a_body_at_the_decode_limit_never_holds_more_than_the_limit_plus_slack() {
    let data: Vec<u8> = (0..MAX_DECODED_LEN)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let reply = [
        &b"222 0 <a@test> body follows\r\n=ybegin line=128 size=1000 name=x\r\n"[..],
        &simd_yenc::encode(&data, 128),
        b"\r\n.\r\n",
    ]
    .concat();
    let port = raw_server(reply).await;
    let downloads = Downloads::new(16);
    let endpoint = Endpoint::new(
        "127.0.0.1",
        port,
        TlsMode::Plain,
        None,
        Duration::from_secs(30),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 1,
        pipeline_depth: 1,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let client = Client::new([Provider {
        pool: Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap(),
        key: port.to_string(),
        name: port.to_string(),
        priority: 0,
        backbone: None,
    }]);

    let peak = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let sampler = {
        let (peak, done) = (Arc::clone(&peak), Arc::clone(&done));
        tokio::spawn(async move {
            while !done.load(Ordering::Relaxed) {
                peak.fetch_max(decoding_article_bytes(), Ordering::Relaxed);
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
        })
    };
    let body = client
        .body_with("a@test", Workload::Stream, None, None, None)
        .await
        .unwrap();
    done.store(true, Ordering::Relaxed);
    sampler.await.unwrap();

    assert_eq!(body.data.len(), MAX_DECODED_LEN);
    let peak = peak.load(Ordering::Relaxed);
    assert!(
        peak <= MAX_DECODED_LEN as u64 + DECODE_SLACK,
        "peak decode buffer {peak} bytes"
    );
}
