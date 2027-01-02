//! `WebDAV` and `/view` over a seeded tree and a loopback NNTP server.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use infinidysk_core::{
    BlobId, FileMeta, ItemId, ItemKind, JobId, NzbFile, Segment, Segments, blob,
};
use infinidysk_db::{Db, HistoryEntry, Item, JobStatus, ProbeAttempt, ProbeOutcome};
use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_queue::Queue;
use infinidysk_stream::Budget;
use infinidysk_testkit::{
    LoopbackServer, SAMPLE_SRT, post, sample_media_info, sample_mkv, sample_mkv_padded,
};
use infinidysk_vfs::{Delivery, Node, Origin, Removal, Vfs};
use infinidysk_webdav::{
    ALTMOUNT_RETIRED_BIT, Access, AltmountStrm, Auth, PlaybackBody, SUBTITLE_GRACE_SECS, Shutdown,
    WebDav, WriteRejected, link_view_key, router, router_with_shutdown, sign_view, strm_key,
};
use sha2::{Digest as _, Sha256};
use tower::ServiceExt;
use tracing::Level;
use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber as _;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

const ARTICLE: usize = 4096;
/// `user:pass`.
const BASIC: &str = "Basic dXNlcjpwYXNz";

async fn setup(
    data: &[u8],
) -> (
    LoopbackServer,
    Router,
    Item,
    [Arc<AtomicU64>; 2],
    Arc<Vfs>,
    Arc<WebDav>,
) {
    setup_timed(data, Duration::from_secs(5)).await
}

async fn setup_timed(
    data: &[u8],
    timeout: Duration,
) -> (
    LoopbackServer,
    Router,
    Item,
    [Arc<AtomicU64>; 2],
    Arc<Vfs>,
    Arc<WebDav>,
) {
    setup_published(data, timeout, None).await
}

async fn setup_published(
    data: &[u8],
    timeout: Duration,
    replacement: Option<&[u8]>,
) -> (
    LoopbackServer,
    Router,
    Item,
    [Arc<AtomicU64>; 2],
    Arc<Vfs>,
    Arc<WebDav>,
) {
    let articles = post("a", "a.mkv", data, ARTICLE);
    let replacements =
        replacement.map_or_else(Vec::new, |bytes| post("published", "a.mkv", bytes, ARTICLE));
    let server = LoopbackServer::start(articles.iter().cloned().chain(replacements))
        .await
        .unwrap();
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        timeout,
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let pool = Pool::new(endpoint, config, Downloads::new(32)).unwrap();
    let client = Arc::new(Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]));

    let dir = std::env::temp_dir().join(format!("infinidysk-webdav-{}", ItemId::new()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("db.sqlite");
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let job = Item::child(&tv, "my job", ItemKind::Directory).unwrap();
    let nested = Item::child(&job, "nested", ItemKind::Directory).unwrap();
    let inner = Item::child(&nested, "a & b", ItemKind::NzbFile).unwrap();
    let meta = FileMeta::Nzb(NzbFile {
        segments: Segments {
            items: articles
                .iter()
                .enumerate()
                .map(|(i, a)| Segment {
                    id: a.message_id.clone(),
                    size: u32::try_from(ARTICLE.min(data.len() - i * ARTICLE)).unwrap(),
                    fallbacks: Vec::new(),
                })
                .collect(),
            ..Segments::default()
        },
        proof: None,
    });
    let mut file = Item::child(&job, "a.mkv", ItemKind::NzbFile).unwrap();
    let blob_id = BlobId::new();
    file.size = Some(meta.size());
    file.meta_blob = Some(blob_id);
    let encoded = blob::encode_meta(&meta).unwrap();
    db.insert(std::slice::from_ref(&tv), &[]).await.unwrap();
    let history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "job.nzb".into(),
        job_name: "my job".into(),
        category: "tv".into(),
        status: JobStatus::Completed,
        total_bytes: 0,
        download_seconds: 0,
        fail_message: None,
        download_dir: Some(job.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(
        &history,
        &[job, file.clone(), nested, inner],
        &[(blob_id, &encoded)],
    )
    .await
    .unwrap();

    let vfs = Arc::new(
        Vfs::new(
            db.clone(),
            Arc::clone(&client),
            Budget::new(1 << 20),
            1 << 20,
            "/mnt",
        )
        .with_repair_publisher()
        .with_subtitle_cache(&dir),
    );
    let (legacy, previous) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let dav = Arc::new(WebDav {
        vfs: Arc::clone(&vfs),
        queue: Arc::new(Queue::new(db.clone(), client)),
        events: RwLock::new(None),
        idle_timeout_secs: Arc::new(AtomicU64::new(0)),
        subtitle_grace_secs: AtomicU64::new(SUBTITLE_GRACE_SECS),
        login_throttle: infinidysk_core::throttle::SharedThrottle::default(),
        ip_blocker: Arc::new(infinidysk_db::IpBlocker::new(db.clone())),
        access: RwLock::new(Access {
            auth: Auth::Basic(infinidysk_webdav::Basic {
                admin: infinidysk_webdav::Credential {
                    user: "user".into(),
                    password: "pass".into(),
                    hash_key: String::new(),
                },
                read_only: Some(infinidysk_webdav::Credential {
                    user: "reader".into(),
                    password: "read".into(),
                    hash_key: String::new(),
                }),
            }),
            download_key: Some("key".into()),
            link_key: Some("link".into()),
            strm_key: Some("strm".into()),
            previous_strm: vec![("old".into(), Arc::clone(&previous))],
            legacy_strm: Some(Arc::clone(&legacy)),
            altmount_strm: None,
            trusted_proxies: Vec::new(),
            ip_block: infinidysk_db::IpBlockPolicy::default(),
        }),
    });
    (
        server,
        router(Arc::clone(&dav)),
        file,
        [legacy, previous],
        vfs,
        dav,
    )
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Response {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap()
}

async fn body(response: Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

#[tokio::test]
async fn publication_waits_for_http_bytes_then_refreshes_the_remaining_response() {
    let data = vec![23; 4 * ARTICLE];
    let replacement = vec![47; data.len()];
    let (_server, app, file, _, vfs, _) =
        setup_published(&data, Duration::from_secs(5), Some(&replacement)).await;
    let fence = vfs.read_fence(file.id);
    let response = send(
        &app,
        "GET",
        "/content/tv/my%20job/a.mkv",
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut response = response.into_body();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), fence.write())
            .await
            .is_err()
    );
    let first = response
        .frame()
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    let received = first.len();
    assert!(
        received > 0 && received < data.len(),
        "first frame leaves unread bytes"
    );
    let held = first.slice(1..3);
    drop(first);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), fence.write())
            .await
            .is_err()
    );
    drop(held);
    let mut writers = [fence.write().await];
    let publication = infinidysk_vfs::WriteLease::arm(&mut writers);
    let metadata = file.meta_blob.unwrap();
    let mut updated = blob::decode_meta(&vfs.db().blob(metadata).await.unwrap().unwrap()).unwrap();
    let FileMeta::Nzb(updated_file) = &mut updated else {
        panic!("plain file")
    };
    for (segment, article) in updated_file.segments.items.iter_mut().zip(post(
        "published",
        "a.mkv",
        &replacement,
        ARTICLE,
    )) {
        segment.id = article.message_id;
    }
    vfs.db()
        .update_blob(metadata, &blob::encode_meta(&updated).unwrap())
        .await
        .unwrap();
    // This fixture has no native mount aliases.
    publication
        .retire()
        .unwrap()
        .acknowledge_after(async { Ok(()) })
        .await
        .unwrap();
    drop(writers);
    assert_eq!(
        response.collect().await.unwrap().to_bytes().as_ref(),
        &replacement[received..]
    );
    drop(fence.write().await);
}

#[tokio::test]
async fn serves_the_tree_over_webdav() {
    let data: Vec<u8> = (0..3 * ARTICLE + 123)
        .map(|i| u8::try_from(i * 7 % 251).unwrap())
        .collect();
    let (_server, app, file, [legacy, previous], _, _) = setup(&data).await;
    let auth = [("authorization", BASIC)];

    let r = send(&app, "PROPFIND", "/", &[], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = send(
        &app,
        "PROPFIND",
        "/",
        &[("authorization", "Basic dXNlcjp4")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "wrong password");

    let r = send(&app, "OPTIONS", "/", &auth, Vec::new()).await;
    assert!(r.headers()["allow"].to_str().unwrap().contains("PROPFIND"));

    let r = send(
        &app,
        "PROPFIND",
        "/",
        &[auth[0], ("depth", "1")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(body(r).await).unwrap();
    for href in [
        "<D:href>/</D:href>",
        "<D:href>/content</D:href>",
        "<D:href>/.ids</D:href>",
    ] {
        assert!(xml.contains(href), "{href} in {xml}");
    }
    let r = send(
        &app,
        "PROPFIND",
        "/",
        &[auth[0], ("depth", "infinity")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    let deep = [auth[0], ("depth", "infinity")];
    let job = "/content/tv/my%20job";
    let listing = send(&app, "PROPFIND", job, &deep, Vec::new()).await;
    assert_eq!(listing.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(body(listing).await).unwrap();
    assert!(
        xml.contains("<D:href>/content/tv/my%20job/nested/a%20%26%20b</D:href>"),
        "{xml}"
    );
    for denied in ["/content/tv", "/content/tv/my%20job/nested", "/.ids"] {
        assert_eq!(
            send(&app, "PROPFIND", denied, &deep, Vec::new())
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let r = send(
        &app,
        "PROPFIND",
        job,
        &[auth[0], ("depth", "Infinity")],
        Vec::new(),
    )
    .await;
    assert_eq!(
        r.status(),
        StatusCode::MULTI_STATUS,
        "depth tokens ignore case"
    );
    let r = send(&app, "PROPFIND", "/content/tv/gone", &deep, Vec::new()).await;
    assert_eq!(
        r.status(),
        StatusCode::NOT_FOUND,
        "a missing download folder"
    );

    let r = send(
        &app,
        "PROPFIND",
        "/completed-symlinks/tv/my%20job",
        &[auth[0], ("depth", "1")],
        Vec::new(),
    )
    .await;
    let xml = String::from_utf8(body(r).await).unwrap();
    assert!(
        xml.contains("<D:href>/completed-symlinks/tv/my%20job/a.mkv.rclonelink</D:href>"),
        "{xml}"
    );
    let id = file.id.to_string();
    let target = format!(
        "/mnt/.ids/{}/{}/{}/{}/{}/{id}",
        &id[..1],
        &id[1..2],
        &id[2..3],
        &id[3..4],
        &id[4..5]
    );
    assert!(xml.contains(&format!(
        "<D:getcontentlength>{}</D:getcontentlength>",
        target.len()
    )));
    let r = send(
        &app,
        "GET",
        "/completed-symlinks/tv/my%20job/a.mkv.rclonelink",
        &auth,
        Vec::new(),
    )
    .await;
    assert_eq!(body(r).await, target.as_bytes());

    let path = "/content/tv/my%20job/a.mkv";
    let r = send(&app, "GET", path, &auth, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "video/x-matroska");
    assert!(body(r).await == data, "whole file");
    let r = send(
        &app,
        "GET",
        path,
        &[auth[0], ("range", "bytes=4090-4109")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        r.headers()[header::CONTENT_RANGE].to_str().unwrap(),
        format!("bytes 4090-4109/{}", data.len())
    );
    assert_eq!(body(r).await, data[4090..4110]);
    let r = send(
        &app,
        "GET",
        path,
        &[auth[0], ("range", "bytes=-5")],
        Vec::new(),
    )
    .await;
    assert_eq!(body(r).await, data[data.len() - 5..]);
    let past = format!("bytes={}-", data.len());
    let r = send(&app, "GET", path, &[auth[0], ("range", &past)], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let r = send(&app, "HEAD", path, &auth, Vec::new()).await;
    assert_eq!(
        r.headers()[header::CONTENT_LENGTH].to_str().unwrap(),
        data.len().to_string()
    );

    let r = send(
        &app,
        "GET",
        "/view/content/tv/my%20job/a.mkv?downloadKey=key",
        &[("range", "bytes=0-9")],
        Vec::new(),
    )
    .await;
    assert_eq!(body(r).await, data[..10]);
    let r = send(
        &app,
        "GET",
        "/view/content/tv/my%20job/a.mkv?downloadKey=nope",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let token = sign_view("link", "/content/tv/my job/a.mkv", u64::MAX);
    let expired = sign_view("link", "/content/tv/my job/a.mkv", 1);
    let other = sign_view("link", "/content/tv/my job/b.mkv", u64::MAX);
    for (token, want) in [
        (&token, StatusCode::PARTIAL_CONTENT),
        (&expired, StatusCode::UNAUTHORIZED),
        (&other, StatusCode::UNAUTHORIZED),
    ] {
        let uri = format!("/view/content/tv/my%20job/a.mkv?token={token}&player=p-1");
        let r = send(&app, "GET", &uri, &[("range", "bytes=0-9")], Vec::new()).await;
        assert_eq!(r.status(), want, "{token}");
    }

    // STRM URLs as C# wrote them, per item under `/.ids`.
    let id = file.id.to_string();
    let shards: Vec<String> = id.chars().take(5).map(String::from).collect();
    let ids = format!(".ids/{}/{id}", shards.join("/"));
    let earlier = Sha256::digest(format!("{ids}_strm"))
        .iter()
        .fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        });
    for (key, want) in [
        (strm_key("strm", &ids), StatusCode::PARTIAL_CONTENT),
        (earlier, StatusCode::PARTIAL_CONTENT),
        (strm_key("old", &ids), StatusCode::PARTIAL_CONTENT),
        (strm_key("other", &ids), StatusCode::UNAUTHORIZED),
    ] {
        let uri = format!("/view/{ids}?downloadKey={key}&extension=mkv");
        let r = send(&app, "GET", &uri, &[("range", "bytes=0-9")], Vec::new()).await;
        assert_eq!(r.status(), want, "{key}");
    }
    assert_eq!(
        legacy.load(Ordering::Relaxed),
        1,
        "the earlier form is counted"
    );
    assert_eq!(
        previous.load(Ordering::Relaxed),
        1,
        "a replaced key is counted"
    );
    let r = send(
        &app,
        "GET",
        &format!(
            "/view/content/tv/my%20job/a.mkv?downloadKey={}",
            strm_key("strm", &ids)
        ),
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(
        r.status(),
        StatusCode::UNAUTHORIZED,
        "a STRM key opens its item only"
    );

    let nzb =
        b"<nzb><file poster=\"p\" date=\"0\" subject=\"x.mkv\"><groups><group>a.b</group></groups>\
        <segments><segment bytes=\"10\" number=\"1\">x@y</segment></segments></file></nzb>";
    let r = send(&app, "PUT", "/nzbs/movies/x.nzb", &auth, nzb.to_vec()).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = send(&app, "GET", "/nzbs/movies/x.nzb", &auth, Vec::new()).await;
    assert_eq!(body(r).await, nzb);
    let r = send(
        &app,
        "PUT",
        "/nzbs/movies/bad.nzb",
        &auth,
        b"not xml".to_vec(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = send(&app, "DELETE", "/nzbs/movies/x.nzb", &auth, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = send(&app, "DELETE", "/nzbs/movies/x.nzb", &auth, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    let r = send(&app, "DELETE", path, &auth, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN, "content is read-only");
    let r = send(&app, "PUT", path, &auth, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn deleted_completed_links_go_while_content_stays() {
    let data = vec![7; ARTICLE + 5];
    let (_server, app, _file, _, _, _) = setup(&data).await;
    let auth = [("authorization", BASIC)];
    let status = |method: &'static str, uri: &'static str| {
        let app = &app;
        async move { send(app, method, uri, &auth, Vec::new()).await.status() }
    };
    let listing = |uri: &'static str| {
        let app = &app;
        async move {
            let r = send(app, "PROPFIND", uri, &[auth[0], ("depth", "1")], Vec::new()).await;
            assert_eq!(r.status(), StatusCode::MULTI_STATUS, "{uri}");
            String::from_utf8(body(r).await).unwrap()
        }
    };
    let job = "/completed-symlinks/tv/my%20job";
    let link = "/completed-symlinks/tv/my%20job/a.mkv.rclonelink";

    for uri in ["/completed-symlinks", "/completed-symlinks/tv"] {
        assert_eq!(status("DELETE", uri).await, StatusCode::FORBIDDEN, "{uri}");
    }
    for uri in [
        "/completed-symlinks/tv/my%20job/a.mkv",
        "/completed-symlinks/tv/missing",
    ] {
        assert_eq!(status("DELETE", uri).await, StatusCode::NOT_FOUND, "{uri}");
    }

    assert_eq!(status("DELETE", link).await, StatusCode::NO_CONTENT);
    assert_eq!(status("GET", link).await, StatusCode::NOT_FOUND);
    assert_eq!(status("DELETE", link).await, StatusCode::NOT_FOUND);
    assert!(!listing(job).await.contains("a.mkv"));

    assert_eq!(status("DELETE", job).await, StatusCode::NO_CONTENT);
    assert_eq!(status("PROPFIND", job).await, StatusCode::NOT_FOUND);
    assert!(!listing("/completed-symlinks/tv").await.contains("my%20job"));

    // Without the `client-delete` remover, content stays read-only.
    for uri in ["/content/tv/my%20job/a.mkv", "/content/tv/my%20job"] {
        assert_eq!(status("DELETE", uri).await, StatusCode::FORBIDDEN, "{uri}");
    }
    let r = send(&app, "GET", "/content/tv/my%20job/a.mkv", &auth, Vec::new()).await;
    assert!(body(r).await == data, "content stays readable");
}

/// With client deletes on, a download someone is reading answers `423` until they stop.
#[tokio::test]
async fn a_download_being_read_is_locked_against_deletes() {
    let data = vec![7; ARTICLE + 5];
    let (_server, app, file, _, vfs, _) = setup(&data).await;
    vfs.set_remover(Box::new(|_, _, _, _| {
        Box::pin(async { Ok(Removal::Removed) })
    }));
    let auth = [("authorization", BASIC)];
    let origin = Origin {
        delivery: Delivery::WebDav,
        client: "test".into(),
        player: None,
    };
    let reader = vfs.open(&Node::Item(file), origin).await.unwrap().unwrap();
    let r = send(&app, "DELETE", "/content/tv/my%20job", &auth, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::LOCKED);
    drop(reader);
    let r = send(&app, "DELETE", "/content/tv/my%20job", &auth, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn unreachable_providers_answer_retryable_503_before_the_body() {
    let data = vec![7; 2 * ARTICLE];
    let (server, app, _, _, _, _) = setup(&data).await;
    drop(server);
    let path = "/content/tv/my%20job/a.mkv";
    for range in [None, Some("bytes=4090-")] {
        let mut headers = vec![("authorization", BASIC)];
        headers.extend(range.map(|r| ("range", r)));
        let r = send(&app, "GET", path, &headers, Vec::new()).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "{range:?}");
        assert_eq!(r.headers()[header::RETRY_AFTER], "5");
    }
}

#[tokio::test]
async fn webdav_stream_preserves_first_bytes_and_ranges() {
    // Larger than several response chunks, ending mid-article.
    let data: Vec<u8> = (0..150 * ARTICLE + 123)
        .map(|i| u8::try_from(i * 13 % 251).unwrap())
        .collect();
    let (_server, app, _, _, _, _) = setup(&data).await;
    let path = "/content/tv/my%20job/a.mkv";
    let r = send(&app, "GET", path, &[("authorization", BASIC)], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(body(r).await == data, "whole file");
    for (range, from) in [("bytes=1001-", 1001), ("bytes=300000-", 300_000)] {
        let headers = [("authorization", BASIC), ("range", range)];
        let r = send(&app, "GET", path, &headers, Vec::new()).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        assert!(body(r).await == data[from..], "{range}");
    }
}

/// Reasons of `webdav read failed mid-stream` warnings.
#[derive(Clone, Default)]
struct MidStream(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> Layer<S> for MidStream {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        #[derive(Default)]
        struct Fields {
            message: String,
            reason: Option<String>,
        }
        impl Visit for Fields {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                match field.name() {
                    "message" => self.message = format!("{value:?}"),
                    "reason" => self.reason = Some(format!("{value:?}")),
                    _ => {}
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if *event.metadata().level() == Level::WARN
            && fields.message == "webdav read failed mid-stream"
            && let Some(reason) = fields.reason
        {
            self.0.lock().unwrap().push(reason);
        }
    }
}

#[tokio::test]
async fn a_read_failure_mid_body_logs_one_warning() {
    let data: Vec<u8> = (0..3 * ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    // The timeout also bounds the requests that must succeed, so it leaves a loaded runner
    // room; only the stalled article below is meant to exceed it.
    let (server, app, _, _, _, _) = setup_timed(&data, Duration::from_secs(2)).await;
    let last = post("a", "a.mkv", &data, ARTICLE).pop().unwrap().message_id;
    server.stall_article(&last, usize::MAX, Duration::from_secs(30));
    let path = "/content/tv/my%20job/a.mkv";
    let r = send(&app, "GET", path, &[("authorization", BASIC)], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);

    let warnings = MidStream::default();
    let subscriber = tracing_subscriber::registry().with(warnings.clone());
    let result = r.into_body().collect().with_subscriber(subscriber).await;
    assert!(result.is_err(), "the body is cut short");
    assert!(
        server.stalled(&last) > 0,
        "the failure came from the stalled article"
    );
    assert_eq!(
        warnings.0.lock().unwrap().len(),
        1,
        "one warning with a reason"
    );
}

/// Waits until no read session is open, false on timeout.
async fn until_reads_closed(vfs: &Vfs) -> bool {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !vfs.sessions().open().is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok()
}

#[tokio::test]
async fn an_idle_client_is_cut_off_and_its_read_session_closes() {
    // Larger than the buffered chunks, so the producer blocks on sending to a client
    // that stopped consuming the body but kept the response open.
    let data: Vec<u8> = (0..600 * ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let (_server, app, _file, _, vfs, dav) = setup(&data).await;
    dav.set_idle_timeout(1);
    let path = "/content/tv/my%20job/a.mkv";
    let r = send(&app, "GET", path, &[("authorization", BASIC)], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(vfs.sessions().open().len(), 1);
    let body = r.into_body();
    assert!(
        until_reads_closed(&vfs).await,
        "the read session closed after the idle timeout"
    );
    // Polling again after the gap cuts the stream off instead of resuming it.
    let rest = body.collect().await;
    let cut = match rest {
        Ok(bytes) => bytes.to_bytes().len() < data.len(),
        Err(_) => true,
    };
    assert!(cut, "the response was cut short");
}

#[tokio::test]
async fn a_stalled_client_keeps_its_read_open_while_the_timeout_is_disabled() {
    let data: Vec<u8> = (0..600 * ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let (_server, app, _file, _, vfs, dav) = setup(&data).await;
    dav.set_idle_timeout(0);
    let path = "/content/tv/my%20job/a.mkv";
    let r = send(&app, "GET", path, &[("authorization", BASIC)], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);
    let body = r.into_body();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        vfs.sessions().open().len(),
        1,
        "still open while the timeout is disabled"
    );
    drop(body);
    assert!(
        until_reads_closed(&vfs).await,
        "dropping the response ends the read"
    );
}

#[tokio::test]
async fn read_only_credential_reads_but_never_mutates() {
    let data: Vec<u8> = (0..ARTICLE)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let (_server, app, _file, _counters, _vfs, dav) = setup(&data).await;
    let reported = Arc::new(Mutex::new(Vec::new()));
    dav.set_events(Arc::new({
        let reported = Arc::clone(&reported);
        move |event: WriteRejected| {
            reported.lock().unwrap().push((event.path, event.client));
        }
    }));
    // base64 of reader:read, the read-only credential from the test setup.
    let reader = [
        ("authorization", "Basic cmVhZGVyOnJlYWQ="),
        ("user-agent", "PlexMediaServer/1.40"),
    ];
    let admin = [("authorization", BASIC)];

    // Read methods work with the read-only credential.
    let r = send(&app, "OPTIONS", "/", &reader, Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = send(
        &app,
        "PROPFIND",
        "/",
        &[reader[0], ("depth", "1")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    let r = send(&app, "GET", "/content", &reader, Vec::new()).await;
    assert_ne!(r.status(), StatusCode::UNAUTHORIZED);

    // Mutating methods are refused for it, allowed for the admin credential, and each
    // refusal says why and is reported once per attempt (the receiver throttles).
    let nzb: Vec<u8> = br#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="p" name="x.nzb" subject="s"><groups><group>g</group></groups><segments><segment bytes="1" number="1">a@b</segment></segments></file></nzb>"#.to_vec();
    let attempts = [
        ("PUT", "/nzbs/movies/x.nzb"),
        ("DELETE", "/nzbs/movies/x.nzb"),
        ("MKCOL", "/content/new"),
        ("PROPPATCH", "/content"),
        ("PUT", "/nzbs/movies/x.nzb"),
    ];
    for (method, uri) in attempts {
        let r = send(&app, method, uri, &reader, nzb.clone()).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{method} {uri}");
        let text = String::from_utf8(body(r).await).expect("text body");
        assert!(text.contains("read-only"), "{method} {uri}: {text}");
    }
    assert_eq!(
        *reported.lock().unwrap(),
        [
            ("/nzbs/movies/x.nzb", "PlexMediaServer/1.40"),
            ("/nzbs/movies/x.nzb", "PlexMediaServer/1.40"),
            ("/content/new", "PlexMediaServer/1.40"),
            ("/content", "PlexMediaServer/1.40"),
            ("/nzbs/movies/x.nzb", "PlexMediaServer/1.40"),
        ]
        .map(|(path, client)| (path.to_owned(), client.to_owned())),
        "every refused write names its path and client"
    );
    let r = send(&app, "PUT", "/nzbs/movies/x.nzb", &admin, nzb.clone()).await;
    assert_ne!(
        r.status(),
        StatusCode::FORBIDDEN,
        "admin credential still queues"
    );

    // Unknown credentials stay unauthorized.
    let r = send(
        &app,
        "PROPFIND",
        "/",
        &[("authorization", "Basic cmVhZGVyOndyb25n")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // `/view` keeps working with the download key alone, no Basic credential involved.
    let r = send(
        &app,
        "GET",
        "/view/content/tv/my%20job/a.mkv?downloadKey=key",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn deep_propfind_outlives_the_history_row() {
    let data = vec![7u8; 100];
    let (_server, app, _, _, vfs, _dav) = setup(&data).await;
    let ids = vfs.db().history_ids(false).await.unwrap();
    assert_eq!(vfs.db().delete_history(&ids).await.unwrap(), 1);
    let r = send(
        &app,
        "PROPFIND",
        "/content/tv/my%20job",
        &[("authorization", BASIC), ("depth", "infinity")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(body(r).await).unwrap();
    assert!(
        xml.contains("<D:href>/content/tv/my%20job/nested/a%20%26%20b</D:href>"),
        "{xml}"
    );
}

#[tokio::test]
async fn embedded_subtitles_are_listed_and_streamed_as_virtual_files() {
    let data = sample_mkv();
    let (_server, app, file, _, vfs, _) = setup(&data).await;
    let db = vfs.db();
    db.request_media_probe(file.id, 1).await.unwrap();
    db.finish_media_probe(
        file.id,
        1,
        &ProbeAttempt {
            at: 2,
            outcome: ProbeOutcome::Discovered,
            reason: None,
            info: Some(&sample_media_info()),
        },
    )
    .await
    .unwrap();
    let auth = [("authorization", BASIC)];

    // PROPFIND on the job folder lists the virtual subtitle files next to the video.
    let job = "/content/tv/my%20job";
    let r = send(
        &app,
        "PROPFIND",
        job,
        &[auth[0], ("depth", "1")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(body(r).await).unwrap();
    assert!(
        xml.contains("/content/tv/my%20job/a.de.srt</D:href>"),
        "{xml}"
    );
    assert!(
        xml.contains("/content/tv/my%20job/a.en.ass</D:href>"),
        "{xml}"
    );

    // GET over WebDAV streams the extracted SRT without the video bytes.
    let r = send(
        &app,
        "GET",
        "/content/tv/my%20job/a.de.srt",
        &auth,
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()["content-type"].to_str().unwrap(),
        "application/x-subrip"
    );
    assert_eq!(body(r).await, SAMPLE_SRT.as_bytes());

    // The same through a signed /view URL, the form the addon's subtitles resource uses.
    let r = send(
        &app,
        "GET",
        "/view/content/tv/my%20job/a.de.srt?downloadKey=key",
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body(r).await, SAMPLE_SRT.as_bytes());

    // Unknown virtual names and disabled subtitles resolve to nothing.
    let r = send(
        &app,
        "GET",
        "/content/tv/my%20job/a.fr.srt",
        &auth,
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    vfs.set_subtitles(false);
    let r = send(
        &app,
        "GET",
        "/content/tv/my%20job/a.de.srt",
        &auth,
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = send(
        &app,
        "PROPFIND",
        job,
        &[auth[0], ("depth", "1")],
        Vec::new(),
    )
    .await;
    let xml = String::from_utf8(body(r).await).unwrap();
    assert!(!xml.contains("a.de.srt"), "{xml}");
}

/// The virtual subtitle file of `setup`'s video, URL-encoded for a request.
const SUBTITLE: &str = "/content/tv/my%20job/a.de.srt";
/// The same path decoded, for the vfs lookup.
const SUBTITLE_PATH: &str = "/content/tv/my job/a.de.srt";

/// Records the media analysis that lists `id`'s subtitle streams.
async fn analyze(db: &Db, id: ItemId) {
    db.request_media_probe(id, 1).await.unwrap();
    db.finish_media_probe(
        id,
        1,
        &ProbeAttempt {
            at: 2,
            outcome: ProbeOutcome::Discovered,
            reason: None,
            info: Some(&sample_media_info()),
        },
    )
    .await
    .unwrap();
}

/// Waits until a virtual subtitle file reports a size, i.e. its extraction finished and
/// was stored.
async fn until_size(vfs: &Vfs) -> u64 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(Some(node)) = vfs.lookup(SUBTITLE_PATH).await
                && let Some(size) = node.size_opt()
            {
                return size;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the extraction finishes and stores its track")
}

/// A subtitle whose first cue lies late in the parent streams that cue once the demuxer
/// reaches it, and the track it stored is served from the cache afterwards with a known
/// length, ranges and `HEAD` (#473).
#[tokio::test]
async fn a_virtual_subtitle_streams_its_first_cue_then_serves_the_cache() {
    // The first subtitle block sits six articles into the parent, so delaying that article
    // keeps the whole cue back while the extraction runs.
    let padding = 6 * ARTICLE;
    let data = sample_mkv_padded(padding);
    let (server, app, file, _, vfs, _dav) = setup(&data).await;
    analyze(vfs.db(), file.id).await;
    server.stall_article(
        &format!("a-{}@loopback", padding / ARTICLE),
        8,
        Duration::from_millis(500),
    );

    // The first read waits for the cue and then streams the whole track.
    let r = send(
        &app,
        "GET",
        SUBTITLE,
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()["content-type"].to_str().unwrap(),
        "application/x-subrip"
    );
    assert!(
        r.headers().get(header::CONTENT_LENGTH).is_none(),
        "a track that is still being extracted is served chunked"
    );
    assert_eq!(body(r).await, SAMPLE_SRT.as_bytes());

    // The extraction stored the track, so its size is known from now on.
    assert_eq!(until_size(&vfs).await, SAMPLE_SRT.len() as u64);
    let length = SAMPLE_SRT.len().to_string();
    let r = send(
        &app,
        "GET",
        SUBTITLE,
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-length"].to_str().unwrap(), length);
    assert_eq!(body(r).await, SAMPLE_SRT.as_bytes());

    // A cached track supports ranges and HEAD, like any other file with a length.
    let r = send(
        &app,
        "GET",
        SUBTITLE,
        &[("authorization", BASIC), ("range", "bytes=0-3")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body(r).await, &SAMPLE_SRT.as_bytes()[..4]);
    let r = send(
        &app,
        "HEAD",
        SUBTITLE,
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-length"].to_str().unwrap(), length);

    // One extraction served all of it.
    assert_eq!(vfs.subtitle_extractions(), 1);
}

/// A cue that misses the grace window answers `503` with `Retry-After` instead of holding
/// the connection in silence, and the extraction it started finishes on its own, so the
/// retry is a cache hit (#473).
#[tokio::test]
async fn a_virtual_subtitle_that_misses_the_grace_window_answers_retry_after() {
    let padding = 6 * ARTICLE;
    let data = sample_mkv_padded(padding);
    let (server, app, file, _, vfs, dav) = setup(&data).await;
    dav.set_subtitle_grace(1);
    analyze(vfs.db(), file.id).await;
    server.stall_article(
        &format!("a-{}@loopback", padding / ARTICLE),
        8,
        Duration::from_secs(3),
    );

    let r = tokio::time::timeout(
        Duration::from_secs(2),
        send(
            &app,
            "GET",
            SUBTITLE,
            &[("authorization", BASIC)],
            Vec::new(),
        ),
    )
    .await
    .expect("the response arrives within the grace window");
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.headers()["retry-after"].to_str().unwrap(), "5");

    // The extraction kept running after the response ended: the retry is instant.
    assert_eq!(until_size(&vfs).await, SAMPLE_SRT.len() as u64);
    let r = send(
        &app,
        "GET",
        SUBTITLE,
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()["content-length"].to_str().unwrap(),
        SAMPLE_SRT.len().to_string()
    );
    assert_eq!(body(r).await, SAMPLE_SRT.as_bytes());
    assert_eq!(vfs.subtitle_extractions(), 1);
}

/// Two readers of a track that is still being extracted share one extraction (#473).
#[tokio::test]
async fn concurrent_subtitle_reads_share_one_extraction() {
    let padding = 6 * ARTICLE;
    let data = sample_mkv_padded(padding);
    let (server, app, file, _, vfs, _dav) = setup(&data).await;
    analyze(vfs.db(), file.id).await;
    server.stall_article(
        &format!("a-{}@loopback", padding / ARTICLE),
        8,
        Duration::from_millis(500),
    );

    let (first, second) = tokio::join!(
        async {
            let r = send(
                &app,
                "GET",
                SUBTITLE,
                &[("authorization", BASIC)],
                Vec::new(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::OK);
            body(r).await
        },
        async {
            let r = send(
                &app,
                "GET",
                SUBTITLE,
                &[("authorization", BASIC)],
                Vec::new(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::OK);
            body(r).await
        }
    );
    assert_eq!(first, SAMPLE_SRT.as_bytes());
    assert_eq!(second, SAMPLE_SRT.as_bytes());
    assert_eq!(vfs.subtitle_extractions(), 1);
}

fn sha256_hex(text: &str) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(text.as_bytes()) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[tokio::test]
async fn decypharr_streams_bind_signatures_to_one_item_and_url_base() {
    let data: Vec<u8> = (0..10_000)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let (_server, app, file, _, vfs, dav) = setup(&data).await;
    let db = vfs.db().clone();
    let id = "00112233-4455-6677-8899-aabbccddeeff/0123456789abcdef";
    let sig = "be08f3245ba31044e61bc1e843493f18d4eb64301a3c281493b06192f97dfa33";
    let hash = infinidysk_webdav::altmount_download_key_verifier(sig);
    let path = "__all__/1/1.mkv".to_owned();
    db.import_legacy_paths(&[(path.clone(), file.id)])
        .await
        .unwrap();
    db.import_decypharr_streams(&[(path, id.into(), hash.clone())])
        .await
        .unwrap();
    let streams = infinidysk_webdav::DecypharrStreams::load(&db, "/media/view", Some("/view"))
        .await
        .unwrap();
    let uses = Arc::new(AtomicU64::new(0));

    let url = format!("/view/stream/{id}/1%20%23.mkv?s={sig}");
    let denied = send(&app, "GET", &url, &[], Vec::new()).await;
    assert!(!denied.status().is_success());
    dav.access.write().unwrap().altmount_strm = Some(AltmountStrm {
        decypharr: Some(Arc::new(streams)),
        key_hashes: Vec::new(),
        uses: Arc::clone(&uses),
    });
    for bad in [
        url.replace(sig, &hash),
        url.replace("/view/", "/wrong/"),
        url.replace(id, "1/2"),
        format!("{url}&s={sig}"),
    ] {
        let r = send(&app, "GET", &bad, &[], Vec::new()).await;
        assert!(!r.status().is_success());
    }
    assert_eq!(uses.load(Ordering::Relaxed), 0);
    let r = send(&app, "GET", &url, &[("range", "bytes=100-199")], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body(r).await, data[100..200]);
    let r = send(
        &app,
        "HEAD",
        &url.replace("/view/", "/media/view/")
            .replace("1%20%23", "2"),
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body(r).await.len(), 0);
    assert_eq!(uses.load(Ordering::Relaxed), 2);
    uses.store(infinidysk_webdav::ALTMOUNT_RETIRED_BIT, Ordering::Release);
    assert_eq!(
        send(&app, "GET", &url, &[], Vec::new()).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn altmount_stream_and_legacy_paths_enforce_flags_keys_and_counters() {
    let data: Vec<u8> = (0..10_000)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let (_server, app, file, _, vfs, dav) = setup(&data).await;
    let legacy_path = "tv/Show [H.265+AAC]/1 & 2.mkv";
    vfs.db()
        .import_legacy_paths(&[(legacy_path.to_owned(), file.id)])
        .await
        .unwrap();
    let legacy_uri = "/tv/Show%20%5BH.265%2BAAC%5D/1%20%26%202.mkv";

    // altmount's STRM URL carries `download_key = sha256(api_key)`; the install stores
    // `sha256(download_key)`, so the stored row cannot be replayed as a key.
    let download_key = sha256_hex("altmount-admin-key");
    let key_verifier = sha256_hex(&download_key);
    let strm_uses = Arc::new(AtomicU64::new(0));
    let path_uses = Arc::new(AtomicU64::new(0));

    // Both flags off: the route and legacy paths answer 404.
    let r = send(&app, "GET", "/api/files/stream", &[], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = send(
        &app,
        "HEAD",
        &format!("/api/files/stream?path=/tv/1.mkv&download_key={download_key}"),
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = send(
        &app,
        "GET",
        legacy_uri,
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // Only `altmount_strm` on: the route works without the `legacy_paths` lookup flag.
    dav.access.write().unwrap().altmount_strm = Some(AltmountStrm {
        decypharr: None,
        key_hashes: vec![key_verifier.clone()],
        uses: Arc::clone(&strm_uses),
    });
    for (uri, want) in [
        (
            "/api/files/stream?path=/tv/1.mkv".to_owned(),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "/api/files/stream?path=/tv/1.mkv&download_key=deadbeef".to_owned(),
            StatusCode::UNAUTHORIZED,
        ),
        // The stored verifier is not a key.
        (
            format!("/api/files/stream?path=/tv/1.mkv&download_key={key_verifier}"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            format!("/api/files/stream?download_key={download_key}"),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/api/files/stream?path=/../etc/passwd&download_key={download_key}"),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let r = send(&app, "GET", &uri, &[], Vec::new()).await;
        assert_eq!(r.status(), want, "{uri}");
    }
    assert_eq!(strm_uses.load(Ordering::Relaxed), 0);

    // altmount escapes only spaces, so `+`, `&` and brackets stay literal in the path.
    let strm_uri = format!(
        "/api/files/stream?path=/tv/Show%20[H.265+AAC]/1%20&%202.mkv&download_key={download_key}"
    );
    let r = send(&app, "GET", &strm_uri, &[], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "video/x-matroska");
    assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(body(r).await, data);
    assert_eq!(strm_uses.load(Ordering::Relaxed), 1);

    let r = send(
        &app,
        "GET",
        &strm_uri,
        &[("range", "bytes=100-199")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body(r).await, data[100..200]);
    let r = send(&app, "HEAD", &strm_uri, &[], Vec::new()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_LENGTH], data.len().to_string());
    assert_eq!(body(r).await, b"");
    assert_eq!(strm_uses.load(Ordering::Relaxed), 3);

    // The lookup flag is separate: WebDAV GET resolves the path and counts its own uses,
    // listings never show it and DELETE is refused.
    vfs.set_legacy_paths(Some(Arc::clone(&path_uses)));
    let r = send(
        &app,
        "GET",
        legacy_uri,
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body(r).await, data);
    assert_eq!(path_uses.load(Ordering::Relaxed), 1);
    assert_eq!(strm_uses.load(Ordering::Relaxed), 3);

    let r = send(
        &app,
        "PROPFIND",
        "/",
        &[("authorization", BASIC), ("depth", "1")],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(body(r).await).unwrap();
    assert!(!xml.contains("<D:href>/tv</D:href>"), "{xml}");

    let r = send(
        &app,
        "DELETE",
        legacy_uri,
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

/// Once a retirement set the retired bit, a use is refused and not counted, whichever route
/// it came by, so no hit can slip past the retirement check.
async fn get(app: &Router, uri: &str) -> Response {
    send(app, "GET", uri, &[("authorization", BASIC)], Vec::new()).await
}

#[tokio::test]
async fn a_retiring_altmount_route_refuses_and_never_counts_a_use() {
    let data: Vec<u8> = (0..1_000).map(|i| u8::try_from(i % 251).unwrap()).collect();
    let (_server, app, file, _, vfs, dav) = setup(&data).await;
    vfs.db()
        .import_legacy_paths(&[("tv/1.mkv".to_owned(), file.id)])
        .await
        .unwrap();
    let download_key = sha256_hex("altmount-admin-key");
    let strm_uses = Arc::new(AtomicU64::new(0));
    let path_uses = Arc::new(AtomicU64::new(0));
    dav.access.write().unwrap().altmount_strm = Some(AltmountStrm {
        decypharr: None,
        key_hashes: vec![sha256_hex(&download_key)],
        uses: Arc::clone(&strm_uses),
    });
    vfs.set_legacy_paths(Some(Arc::clone(&path_uses)));
    let strm_uri = format!("/api/files/stream?path=/tv/1.mkv&download_key={download_key}");
    assert_eq!(get(&app, &strm_uri).await.status(), StatusCode::OK);
    assert_eq!(get(&app, "/tv/1.mkv").await.status(), StatusCode::OK);
    assert_eq!(strm_uses.load(Ordering::Relaxed), 1);
    assert_eq!(path_uses.load(Ordering::Relaxed), 1);

    strm_uses.fetch_or(ALTMOUNT_RETIRED_BIT, Ordering::AcqRel);
    path_uses.fetch_or(ALTMOUNT_RETIRED_BIT, Ordering::AcqRel);
    assert_eq!(get(&app, &strm_uri).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(get(&app, "/tv/1.mkv").await.status(), StatusCode::NOT_FOUND);
    assert_eq!(strm_uses.load(Ordering::Relaxed), ALTMOUNT_RETIRED_BIT | 1);
    assert_eq!(path_uses.load(Ordering::Relaxed), ALTMOUNT_RETIRED_BIT | 1);
}

#[tokio::test]
async fn altmount_stream_resolves_literal_plus_ampersand_and_embedded_key_collisions() {
    let bytes_plus = b"literal-plus-file".to_vec();
    let bytes_space = b"space-named-file!".to_vec();
    let bytes_amp = b"literal-ampersand".to_vec();
    let bytes_prefix = b"shorter-prefix-id".to_vec();
    let bytes_keyname = b"embedded-dk-bytes".to_vec();
    let all_articles = [
        post("plus", "a+b.mkv", &bytes_plus, ARTICLE),
        post("space", "a b.mkv", &bytes_space, ARTICLE),
        post("amp", "a&b.mkv", &bytes_amp, ARTICLE),
        post("pref", "a", &bytes_prefix, ARTICLE),
        post("keyname", "a&download_key=x.mkv", &bytes_keyname, ARTICLE),
    ];
    let server = LoopbackServer::start(all_articles.iter().flatten().cloned())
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
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(4),
    )
    .unwrap();
    let client = Arc::new(Client::new([Provider {
        pool,
        key: "p".into(),
        name: "p".into(),
        priority: 0,
        backbone: None,
    }]));

    let db = Db::connect("sqlite::memory:").await.unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let mut items = vec![(tv.clone(), infinidysk_db::HealthStatus::default())];
    let mut blobs = Vec::new();
    let mut legacy = Vec::new();
    for (vpath, name, bytes, articles) in [
        ("tv/a+b.mkv", "a+b.mkv", &bytes_plus, &all_articles[0]),
        ("tv/a b.mkv", "a b.mkv", &bytes_space, &all_articles[1]),
        ("tv/a&b.mkv", "a&b.mkv", &bytes_amp, &all_articles[2]),
        ("tv/a", "a", &bytes_prefix, &all_articles[3]),
        (
            "tv/a&download_key=x.mkv",
            "a&download_key=x.mkv",
            &bytes_keyname,
            &all_articles[4],
        ),
    ] {
        let meta = FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: articles
                    .iter()
                    .map(|a| Segment {
                        id: a.message_id.clone(),
                        size: u32::try_from(bytes.len()).unwrap(),
                        fallbacks: Vec::new(),
                    })
                    .collect(),
                sizes_trusted: true,
                ..Segments::default()
            },
            proof: None,
        });
        let blob_id = BlobId::new();
        blobs.push((blob_id, blob::encode_meta(&meta).unwrap()));
        let mut item = Item::child(&tv, name, ItemKind::NzbFile).unwrap();
        item.size = Some(bytes.len() as u64);
        item.meta_blob = Some(blob_id);
        legacy.push((vpath.to_owned(), item.id));
        items.push((item, infinidysk_db::HealthStatus::default()));
    }
    let blob_refs: Vec<(BlobId, &[u8])> = blobs.iter().map(|(id, b)| (*id, b.as_slice())).collect();
    db.import_items_with_legacy_paths(&items, &blob_refs, &legacy)
        .await
        .unwrap();

    let download_key = sha256_hex("altmount-collision-key");
    let vfs = Arc::new(Vfs::new(
        db.clone(),
        Arc::clone(&client),
        Budget::new(1 << 20),
        1 << 20,
        "/mnt",
    ));
    let dav = Arc::new(WebDav {
        vfs,
        queue: Arc::new(Queue::new(db.clone(), client)),
        events: RwLock::new(None),
        idle_timeout_secs: Arc::new(AtomicU64::new(0)),
        subtitle_grace_secs: AtomicU64::new(SUBTITLE_GRACE_SECS),
        login_throttle: infinidysk_core::throttle::SharedThrottle::default(),
        ip_blocker: Arc::new(infinidysk_db::IpBlocker::new(db.clone())),
        access: RwLock::new(Access {
            auth: Auth::Disabled,
            download_key: None,
            link_key: None,
            strm_key: None,
            previous_strm: Vec::new(),
            legacy_strm: None,
            altmount_strm: Some(AltmountStrm {
                decypharr: None,
                key_hashes: vec![sha256_hex(&download_key)],
                uses: Arc::new(AtomicU64::new(0)),
            }),
            trusted_proxies: Vec::new(),
            ip_block: infinidysk_db::IpBlockPolicy::default(),
        }),
    });
    let app = router(dav);

    for (what, uri, want) in [
        // A literal `+` beats the form-decoded space while both names exist.
        (
            "plus",
            format!("/api/files/stream?path=/tv/a+b.mkv&download_key={download_key}"),
            &bytes_plus,
        ),
        // The whole `a&b.mkv` beats the shorter `&`-split prefix `a`.
        (
            "ampersand",
            format!("/api/files/stream?path=/tv/a&b.mkv&download_key={download_key}"),
            &bytes_amp,
        ),
        // An extra parameter after a name that holds `&`: the cut at the second `&` wins
        // over the shorter `a`.
        (
            "ampersand with an extra parameter",
            format!("/api/files/stream?path=/tv/a&b.mkv&foo=bar&download_key={download_key}"),
            &bytes_amp,
        ),
        // A `&download_key=` inside the name does not shadow the terminal key.
        (
            "embedded key",
            format!("/api/files/stream?path=/tv/a&download_key=x.mkv&download_key={download_key}"),
            &bytes_keyname,
        ),
        // Reversed order: the key first.
        (
            "key first",
            format!("/api/files/stream?download_key={download_key}&path=/tv/a&b.mkv"),
            &bytes_amp,
        ),
        // A space escaped the way altmount writes it.
        (
            "space",
            format!("/api/files/stream?path=/tv/a%20b.mkv&download_key={download_key}"),
            &bytes_space,
        ),
    ] {
        let r = send(&app, "GET", &uri, &[], Vec::new()).await;
        assert_eq!(r.status(), StatusCode::OK, "{what}");
        assert_eq!(&body(r).await, want, "{what}");
    }
}

/// A request that arrives from `peer`, optionally through a proxy header.
async fn send_from(app: &Router, peer: &str, headers: &[(&str, &str)]) -> Response {
    let mut request = Request::builder().method("PROPFIND").uri("/");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request.body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(
            peer.parse().unwrap(),
            4000,
        )));
    app.clone().oneshot(request).await.unwrap()
}

const WRONG: &str = "Basic dXNlcjp4";

#[tokio::test]
async fn repeated_wrong_passwords_lock_the_client_out() {
    let (_server, app, _, _, _, dav) = setup(b"data").await;
    let a = "203.0.113.7";

    // Without credentials is the normal challenge: it never counts as a guess.
    for _ in 0..10 {
        assert_eq!(
            send_from(&app, a, &[]).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for _ in 0..5 {
        let r = send_from(&app, a, &[("authorization", WRONG)]).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    // Locked: 429 with Retry-After, even for the right password.
    for auth in [WRONG, BASIC] {
        let r = send_from(&app, a, &[("authorization", auth)]).await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry: u64 = r.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((1..=60).contains(&retry), "{retry}");
    }
    // Another address is not affected, and still signs in.
    let r = send_from(&app, "203.0.113.8", &[("authorization", BASIC)]).await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    // The throttle is WebDAV's own: it holds no state the admin login shares.
    assert!(
        dav.login_throttle
            .check(|| a.parse().unwrap(), std::time::Instant::now())
            .is_some()
    );
}

#[tokio::test]
async fn a_correct_password_never_trips_the_lockout() {
    let (_server, app, _, _, _, _) = setup(b"data").await;
    for _ in 0..50 {
        let r = send_from(&app, "203.0.113.9", &[("authorization", BASIC)]).await;
        assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    }
}

#[tokio::test]
async fn behind_a_trusted_proxy_the_forwarded_client_is_throttled() {
    let (_server, app, _, _, _, dav) = setup(b"data").await;
    dav.access.write().unwrap().trusted_proxies =
        vec![infinidysk_webdav::parse_proxy("10.0.0.0/8").unwrap()];
    let proxy = "10.0.0.2";
    let guess = |client: &'static str| async move {
        vec![("authorization", WRONG), ("x-forwarded-for", client)]
    };
    for _ in 0..5 {
        let headers = guess("198.51.100.1").await;
        send_from(&app, proxy, &headers).await;
    }
    // The forwarded client is locked out, the proxy itself and other clients are not.
    let locked = send_from(
        &app,
        proxy,
        &[
            ("authorization", BASIC),
            ("x-forwarded-for", "198.51.100.1"),
        ],
    )
    .await;
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
    let other = send_from(
        &app,
        proxy,
        &[
            ("authorization", BASIC),
            ("x-forwarded-for", "198.51.100.2"),
        ],
    )
    .await;
    assert_eq!(other.status(), StatusCode::MULTI_STATUS);
    let direct = send_from(&app, proxy, &[("authorization", BASIC)]).await;
    assert_ne!(direct.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn failures_block_the_forwarded_client_until_it_is_unblocked() {
    let (_server, app, _, _, _, dav) = setup(b"data").await;
    {
        let mut access = dav.access.write().unwrap();
        access.trusted_proxies = vec![infinidysk_webdav::parse_proxy("10.0.0.0/8").unwrap()];
        access.ip_block.threshold = 3;
    }
    let proxy = "10.0.0.2";
    let bad = [
        ("authorization", WRONG),
        ("x-forwarded-for", "198.51.100.1"),
    ];
    for _ in 0..3 {
        let r = send_from(&app, proxy, &bad).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    // The block is the second line: a day-long Retry-After, not the throttle's 60 seconds,
    // and the right password does not get through.
    let good = [
        ("authorization", BASIC),
        ("x-forwarded-for", "198.51.100.1"),
    ];
    let blocked = send_from(&app, proxy, &good).await;
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = blocked.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(retry > 3600, "{retry}");
    // It is stored, and shows the real client, not the proxy.
    let rows = dav.ip_blocker.list().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].address, "198.51.100.1");
    // Other clients and the proxy itself are unaffected.
    let other = [
        ("authorization", BASIC),
        ("x-forwarded-for", "198.51.100.2"),
    ];
    assert_eq!(
        send_from(&app, proxy, &other).await.status(),
        StatusCode::MULTI_STATUS
    );
    assert!(dav.ip_blocker.unblock("198.51.100.1").await.unwrap());
    assert_eq!(
        send_from(&app, proxy, &good).await.status(),
        StatusCode::MULTI_STATUS
    );
}

#[tokio::test]
async fn a_disabled_block_list_never_blocks() {
    let (_server, app, _, _, _, dav) = setup(b"data").await;
    {
        let mut access = dav.access.write().unwrap();
        access.ip_block.enabled = false;
        access.ip_block.threshold = 1;
    }
    // Four wrong passwords stay under the throttle's five; none of them blocks.
    for _ in 0..4 {
        send_from(&app, "203.0.113.30", &[("authorization", WRONG)]).await;
    }
    assert_eq!(dav.ip_blocker.list().await.unwrap(), []);
    let r = send_from(&app, "203.0.113.30", &[("authorization", BASIC)]).await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
}

/// The fixture of [`setup`], served through a router that ends playback on `Shutdown`.
async fn setup_with_shutdown(data: &[u8]) -> (LoopbackServer, Router, Item, Arc<Vfs>, Shutdown) {
    let (server, _app, file, _, vfs, dav) = setup(data).await;
    let shutdown = Shutdown::new();
    let app = router_with_shutdown(dav, shutdown.clone());
    (server, app, file, vfs, shutdown)
}

#[tokio::test]
async fn shutdown_cancels_active_stream_and_refuses_late_opens() {
    // Larger than one 256 KiB WebDAV chunk so the body streams across multiple frames.
    let data = vec![0x5a_u8; 600 * 1024];
    let (_server, app, _file, vfs, shutdown) = setup_with_shutdown(&data).await;

    let response = send(
        &app,
        "GET",
        "/content/tv/my%20job/a.mkv",
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.extensions().get::<PlaybackBody>().is_some(),
        "a tracked read is marked as a playback body"
    );
    assert_eq!(vfs.sessions().open().len(), 1);
    let mut body = response.into_body();
    let first = body
        .frame()
        .await
        .expect("first frame")
        .expect("first frame ok")
        .into_data()
        .expect("data frame");
    assert!(!first.is_empty());
    assert_eq!(vfs.sessions().open().len(), 1);

    // A queued NZB is a memory body, not a tracked read: it is not marked as playback and
    // shutdown does not end a download already in flight.
    let nzb =
        b"<nzb><file poster=\"p\" date=\"0\" subject=\"x.mkv\"><groups><group>a.b</group></groups>\
        <segments><segment bytes=\"10\" number=\"1\">x@y</segment></segments></file></nzb>";
    let auth = [("authorization", BASIC)];
    let put = send(&app, "PUT", "/nzbs/tv/x.nzb", &auth, nzb.to_vec()).await;
    assert_eq!(put.status(), StatusCode::CREATED);
    let queued = send(&app, "GET", "/nzbs/tv/x.nzb", &auth, Vec::new()).await;
    assert_eq!(queued.status(), StatusCode::OK);
    assert!(queued.extensions().get::<PlaybackBody>().is_none());

    shutdown.trigger();
    let next = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("stream ends promptly on shutdown");
    assert!(
        matches!(next, Some(Err(_))),
        "truncated stream must end with an error, got {next:?}"
    );
    // Inner reader, session guard and budget release immediately even before `body` drops.
    assert!(vfs.sessions().open().is_empty());
    let ended = vfs.sessions().take_ended();
    assert_eq!(ended.len(), 1);
    assert!(ended[0].served() >= first.len() as u64);
    let budget = vfs.budget();
    tokio::time::timeout(Duration::from_secs(5), async {
        while budget.available() != budget.capacity() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("read-ahead budget released after shutdown");
    drop(body);

    // Late requests after shutdown get a retryable 503 and open no session.
    let late = send(
        &app,
        "GET",
        "/content/tv/my%20job/a.mkv",
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(late.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        late.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("5")
    );
    assert!(
        late.extensions().get::<PlaybackBody>().is_none(),
        "a shutdown 503 is not a playback body, so its socket keeps the normal drain"
    );
    assert!(vfs.sessions().open().is_empty());
    assert!(vfs.sessions().take_ended().is_empty());

    // The queued NZB download started before shutdown still completes.
    assert_eq!(crate::body(queued).await, nzb);
}

#[tokio::test]
async fn shutdown_interrupts_blocked_read_fence_before_and_during_stream() {
    let data = vec![0x3c_u8; 600 * 1024];

    // 1. Blocked before headers while awaiting `vfs.open` / `fence.read()`.
    let (_server, app, file, vfs, shutdown) = setup_with_shutdown(&data).await;
    let write = vfs.read_fence(file.id).write().await;
    // Its own task, so only the shutdown notification (not a poll from here) can wake it.
    let req = tokio::spawn({
        let app = app.clone();
        async move {
            send(
                &app,
                "GET",
                "/content/tv/my%20job/a.mkv",
                &[("authorization", BASIC)],
                Vec::new(),
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!req.is_finished(), "request is blocked on the read fence");
    shutdown.trigger();
    let response = tokio::time::timeout(Duration::from_secs(5), req)
        .await
        .expect("blocked open returns promptly on shutdown")
        .expect("request task");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("5")
    );
    assert!(vfs.sessions().open().is_empty());
    drop(write);

    // 2. Blocked mid-stream on the second chunk while awaiting `fence.read()`.
    let (_server2, app2, file2, vfs2, shutdown2) = setup_with_shutdown(&data).await;
    let response = send(
        &app2,
        "GET",
        "/content/tv/my%20job/a.mkv",
        &[("authorization", BASIC)],
        Vec::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let first = body
        .frame()
        .await
        .expect("first frame")
        .expect("first frame ok");
    // Drop the first chunk so its `ReadLease` releases before acquiring the write fence.
    drop(first);
    let write2 = tokio::time::timeout(Duration::from_secs(5), vfs2.read_fence(file2.id).write())
        .await
        .expect("write fence acquired once first chunk dropped");
    // Its own task, so only the shutdown notification (not a poll from here) can wake it.
    let next_frame = tokio::spawn(async move { body.frame().await.map(|frame| frame.is_err()) });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !next_frame.is_finished(),
        "second chunk is blocked on the read fence"
    );
    shutdown2.trigger();
    let next = tokio::time::timeout(Duration::from_secs(5), next_frame)
        .await
        .expect("blocked mid-stream chunk wakes on shutdown")
        .expect("frame task");
    assert_eq!(next, Some(true), "the blocked chunk ends with an error");
    assert!(vfs2.sessions().open().is_empty());
    drop(write2);
}

/// #1383: a `/view` URL made for an access link works only with that link, counts against
/// it and ends with it.
#[tokio::test]
async fn a_view_url_of_an_access_link_is_held_to_its_limits() {
    use infinidysk_core::link::{Limits, LinkMeter, Refused};
    let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    let (_server, app, file, _, vfs, _) = setup(&data).await;
    let meter = Arc::new(LinkMeter::new(|| 202_701));
    vfs.set_link_meter(Arc::clone(&meter));
    let refusals = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&refusals);
    meter.on_refused(move |_, reason, name| seen.lock().unwrap().push((reason, name)));
    let link = uuid::Uuid::new_v4();
    let one = Limits {
        max_streams: 1,
        ..Limits::default()
    };
    meter.set_limits(link, one);
    let id = file.id.to_string();
    let shards: Vec<String> = id.chars().take(5).map(String::from).collect();
    let ids = format!(".ids/{}/{id}", shards.join("/"));
    let uri = |stream: &str| {
        let key = link_view_key("strm", &ids, link, stream);
        format!("/view/{ids}?downloadKey={key}&link={link}&stream={stream}")
    };
    let range = [("range", "bytes=0-9")];
    let get = async |uri: String| {
        let r = send(&app, "GET", &uri, &range, Vec::new()).await;
        let status = r.status();
        let body = r.into_body().collect().await.unwrap().to_bytes();
        (status, body.to_vec())
    };

    let (status, body) = get(uri("one")).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, data[..10]);
    assert_eq!(meter.used(link), 10);
    assert_eq!(get(uri("two")).await.0, StatusCode::TOO_MANY_REQUESTS);
    // A subtitle is not a stream.
    assert_eq!(
        get(uri(infinidysk_core::link::UNCOUNTED)).await.0,
        StatusCode::PARTIAL_CONTENT
    );
    // The key opens nothing without the link it was made for, and the link's URL cannot
    // be turned into another stream.
    let key = link_view_key("strm", &ids, link, "one");
    for bare in [
        format!("/view/{ids}?downloadKey={key}"),
        format!("/view/{ids}?downloadKey={key}&link={link}&stream=two"),
    ] {
        assert_eq!(
            get(bare.clone()).await.0,
            StatusCode::UNAUTHORIZED,
            "{bare}"
        );
    }
    meter.remove(link);
    assert_eq!(get(uri("one")).await.0, StatusCode::NOT_FOUND);
    // Each refusal of a play is reported, for the Watchdog log.
    let reasons: Vec<Refused> = refusals.lock().unwrap().iter().map(|r| r.0).collect();
    assert_eq!(reasons, [Refused::Streams, Refused::Gone]);
}
