//! Pinning a file to the disk cache over the admin API: the pin lands, the file's
//! articles are prefetched through the provider into the disk tier, and unpinning
//! releases them again.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use infinidysk::app::{Boot, serve};
use infinidysk_core::blob;
use infinidysk_core::{BlobId, FileMeta, ItemId, ItemKind, NzbFile, Segment, Segments};
use infinidysk_db::{Db, Item};
use infinidysk_testkit::{Article, LoopbackServer, post};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const ARTICLE: u32 = 16 << 10;

type Server = JoinHandle<anyhow::Result<infinidysk::app::Exit>>;

async fn try_admin(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
) -> std::io::Result<(String, Value)> {
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Api-Key: adminkey\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(request.as_bytes()).await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.lines().next().unwrap().to_owned();
    Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
}

async fn admin(addr: SocketAddr, method: &str, path: &str, body: &str) -> (String, Value) {
    try_admin(addr, method, path, body).await.unwrap()
}

/// Serves the app on `root/infinidysk.sqlite` with one provider at `port` and its disk
/// cache under `root/cache`.
async fn boot(root: &Path, port: u16) -> (SocketAddr, CancellationToken, Server) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let boot = Boot {
        listen: addr,
        database_url: format!("sqlite:{}", root.join("infinidysk.sqlite").display()),
        database_source: infinidysk::database::Source::Env,
        uid: 0,
        gid: 0,
        trace_minutes: 0,
        metrics_path: root.join("metrics.sqlite"),
        log_dir: root.join("logs"),
        home: root.join("config"),
        config_dir: root.join("config"),
        ffprobe: "ffprobe".to_owned(),
        api_docs: false,
        arr_timing: infinidysk::arr::Timing::default(),
    };
    let providers = json!([{
        "name": "Local",
        "hostname": "127.0.0.1",
        "port": port,
        "tls": false,
        "username": "u",
        "password": "p",
        "maxConnections": 2,
        "pipelineDepth": 1,
        "priority": 0,
        "enabled": true,
    }])
    .to_string();
    let vars = [
        (
            "INFINIDYSK__AUTH__API_KEY".to_owned(),
            "adminkey".to_owned(),
        ),
        (
            "INFINIDYSK__MOUNT__DIR".to_owned(),
            root.join("mnt").display().to_string(),
        ),
        ("INFINIDYSK__MOUNT__FUSE".to_owned(), "false".to_owned()),
        ("INFINIDYSK__PROVIDERS".to_owned(), providers),
        (
            "INFINIDYSK__PERFORMANCE__DISK_CACHE_ENABLED".to_owned(),
            "true".to_owned(),
        ),
        (
            "INFINIDYSK__PERFORMANCE__DISK_CACHE_DIR".to_owned(),
            root.join("cache").display().to_string(),
        ),
    ];
    let cancel = CancellationToken::new();
    #[expect(
        clippy::large_futures,
        reason = "serve is one large wiring future; Box::pin would require a 'static boot"
    )]
    let server_fut = {
        let cancel = cancel.clone();
        async move { serve(listener, &boot, vars, cancel).await }
    };
    let server = tokio::spawn(server_fut);
    (addr, cancel, server)
}

/// A library file whose articles are exactly `articles`.
async fn library_file(db: &Db, articles: &[Article]) -> Item {
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let mut item = Item::child(&content, "film.mkv", ItemKind::NzbFile).expect("valid");
    let meta_id = BlobId::new();
    item.meta_blob = Some(meta_id);
    item.size = Some(u64::from(ARTICLE) * u64::try_from(articles.len()).expect("fits"));
    let segments = Segments {
        items: articles
            .iter()
            .map(|a| Segment {
                id: a.message_id.clone(),
                size: ARTICLE,
                fallbacks: Vec::new(),
            })
            .collect(),
        sizes_trusted: true,
        missing: Vec::new(),
        corrupt: Vec::new(),
    };
    let bytes = blob::encode_meta(&FileMeta::Nzb(NzbFile {
        segments,
        proof: None,
    }))
    .expect("encoded");
    db.insert(&[item.clone()], &[(meta_id, &bytes)])
        .await
        .expect("insert");
    item
}

/// Opens the install's database once the app's boot migrations have released it.
async fn connect(root: &Path) -> Db {
    let url = format!("sqlite:{}", root.join("infinidysk.sqlite").display());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match Db::connect(&url).await {
            Ok(db) => return db,
            Err(error) => {
                assert!(Instant::now() < deadline, "connect: {error}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// Waits until the app accepts connections, naming the boot error when it never does.
async fn ready(addr: SocketAddr, server: &mut Server) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while try_admin(addr, "GET", "/api/v1/health", "").await.is_err() {
        if server.is_finished() {
            let outcome = server.await;
            panic!("the app did not start: {outcome:?}");
        }
        assert!(
            Instant::now() < deadline,
            "the app never answered on {addr}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Sizes of the article payloads the disk tier holds, one file per stored segment.
fn stored_articles(dir: &Path) -> Vec<u64> {
    let mut sizes = Vec::new();
    let Ok(shards) = fs::read_dir(dir) else {
        return sizes;
    };
    for shard in shards.flatten().filter(|e| e.path().is_dir()) {
        let Ok(entries) = fs::read_dir(shard.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(metadata) = entry.metadata()
                && metadata.is_file()
            {
                sizes.push(metadata.len());
            }
        }
    }
    sizes
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn a_pinned_file_is_prefetched_into_the_disk_cache_and_released_on_unpin() {
    let articles = post(
        "pin",
        "film.mkv",
        &vec![7_u8; 3 * ARTICLE as usize],
        ARTICLE as usize,
    );
    let provider = LoopbackServer::start(articles.clone())
        .await
        .expect("server");
    let root = std::env::temp_dir().join(format!("infinidysk-pin-app-{}", ItemId::new()));
    fs::create_dir_all(root.join("mnt")).expect("mount dir");
    let (addr, cancel, mut server) = boot(&root, provider.addr().port()).await;
    ready(addr, &mut server).await;
    let db = connect(&root).await;
    let content = db
        .item_by_path("/content")
        .await
        .expect("query")
        .expect("seeded");
    let item = library_file(&db, &articles).await;
    let id = item.id.0;

    let (code, error) = admin(
        addr,
        "POST",
        &format!("/api/v1/files/{}/pin", content.id.0),
        "",
    )
    .await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request", "{error}");
    let (code, _) = admin(
        addr,
        "DELETE",
        &format!("/api/v1/files/{}/pin", content.id.0),
        "",
    )
    .await;
    assert_eq!(code, "HTTP/1.1 404 Not Found");

    let (code, body) = admin(addr, "POST", &format!("/api/v1/files/{id}/pin"), "").await;
    assert_eq!(code, "HTTP/1.1 202 Accepted", "{body}");

    let (code, error) = admin(addr, "POST", &format!("/api/v1/files/{id}/pin"), "").await;
    assert_eq!(code, "HTTP/1.1 409 Conflict", "{error}");

    until("the prefetch to reach the provider", || {
        provider.body_commands() >= articles.len()
    })
    .await;

    let (_, view) = admin(addr, "GET", &format!("/api/v1/files/{id}"), "").await;
    assert_eq!(view["entry"]["pinned"], true, "{view}");

    let cache = root.join("cache");
    until("the pinned set on disk", || {
        fs::read_to_string(cache.join("pinned.idx")).is_ok_and(|text| text.lines().count() == 3)
    })
    .await;

    until("the prefetched articles on disk", || {
        stored_articles(&cache).len() == 3
    })
    .await;
    for size in stored_articles(&cache) {
        assert!(
            size >= u64::from(ARTICLE),
            "a stored article holds its payload, not just an index entry: {size} bytes"
        );
    }

    let (code, _) = admin(addr, "DELETE", &format!("/api/v1/files/{id}/pin"), "").await;
    assert_eq!(code, "HTTP/1.1 204 No Content");
    let (code, _) = admin(addr, "DELETE", &format!("/api/v1/files/{id}/pin"), "").await;
    assert_eq!(code, "HTTP/1.1 404 Not Found", "nothing left to unpin");

    let (_, view) = admin(addr, "GET", &format!("/api/v1/files/{id}"), "").await;
    assert_eq!(view["entry"]["pinned"], false, "{view}");
    until("the pinned set to empty", || {
        fs::read_to_string(cache.join("pinned.idx")).is_ok_and(|text| text.is_empty())
    })
    .await;

    cancel.cancel();
    server.await.expect("served").expect("clean exit");
    let _ = fs::remove_dir_all(root);
}
