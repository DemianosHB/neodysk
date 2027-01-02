//! The server answers the SAB API, the admin API and `WebDAV` on one port, applies settings
//! live and shuts down on cancel.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Request, State};
use infinidysk::app::{Boot, Exit, serve, serve_with_primary};
use infinidysk_core::{ItemId, ItemKind, JobId};
use infinidysk_db::{Db, HistoryEntry, Item, JobStatus, now_ms};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const NZB: &str = r#"<?xml version="1.0"?><nzb><file poster="p" date="0" subject="a.mkv"><groups><group>a.b</group></groups><segments><segment bytes="100" number="1">a@b</segment></segments></file></nzb>"#;

/// Sends one raw HTTP/1.1 request; returns the status line and body.
async fn send(addr: SocketAddr, request: &str) -> (String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap().to_owned(), body.to_owned())
}

async fn status(addr: SocketAddr, request: &str) -> String {
    send(addr, request).await.0
}

fn admin_request(method: &str, path: &str, body: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Api-Key: adminkey\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

type Server = tokio::task::JoinHandle<anyhow::Result<Exit>>;

/// Starts a fresh install with the `WebDAV` password `pw`, admin key `adminkey` and SAB
/// key `sabkey`; also returns its database URL.
async fn start() -> (SocketAddr, CancellationToken, Server, String) {
    start_from(None).await
}

/// Like [`start`], beside a C# `/config` whose `db.sqlite` holds `csharp_db`.
async fn start_from(csharp_db: Option<&[u8]>) -> (SocketAddr, CancellationToken, Server, String) {
    start_with(csharp_db, []).await
}

/// Like [`start_from`], with more environment variables.
async fn start_with(
    csharp_db: Option<&[u8]>,
    extra: impl IntoIterator<Item = (&str, String)>,
) -> (SocketAddr, CancellationToken, Server, String) {
    launch(csharp_db, extra, false).await
}

/// Like [`start`], with the Arr tasks waking every few hundred milliseconds instead of
/// every 5 and 10 seconds, for tests that wait on them.
async fn start_quick() -> (SocketAddr, CancellationToken, Server, String) {
    start_quick_with([]).await
}

/// Like [`start_quick`], with more environment variables.
async fn start_quick_with(
    extra: impl IntoIterator<Item = (&str, String)>,
) -> (SocketAddr, CancellationToken, Server, String) {
    let path = std::env::temp_dir().join(format!("infinidysk-app-{}.sqlite", ItemId::new()));
    let quick = infinidysk::arr::Timing {
        coalesce: Duration::from_millis(100),
        poll: Duration::from_millis(500),
    };
    launch_timed(path, None, extra, false, quick).await
}

/// Like [`start_with`], with the API browser switched on or off.
async fn launch(
    csharp_db: Option<&[u8]>,
    extra: impl IntoIterator<Item = (&str, String)>,
    api_docs: bool,
) -> (SocketAddr, CancellationToken, Server, String) {
    let path = std::env::temp_dir().join(format!("infinidysk-app-{}.sqlite", ItemId::new()));
    launch_at(path, csharp_db, extra, api_docs).await
}

/// Like [`launch`], on the database file `path` (which may already hold data).
async fn launch_at(
    path: std::path::PathBuf,
    csharp_db: Option<&[u8]>,
    extra: impl IntoIterator<Item = (&str, String)>,
    api_docs: bool,
) -> (SocketAddr, CancellationToken, Server, String) {
    launch_timed(
        path,
        csharp_db,
        extra,
        api_docs,
        infinidysk::arr::Timing::default(),
    )
    .await
}

/// Like [`launch_at`], with the Arr tasks waking on `arr_timing`.
async fn launch_timed(
    path: std::path::PathBuf,
    csharp_db: Option<&[u8]>,
    extra: impl IntoIterator<Item = (&str, String)>,
    api_docs: bool,
    arr_timing: infinidysk::arr::Timing,
) -> (SocketAddr, CancellationToken, Server, String) {
    if let Some(data) = csharp_db {
        std::fs::create_dir_all(path.with_extension("config")).unwrap();
        std::fs::write(path.with_extension("config").join("db.sqlite"), data).unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let boot = Boot {
        listen: addr,
        database_url: format!("sqlite:{}", path.display()),
        database_source: infinidysk::database::Source::Env,
        uid: 0,
        gid: 0,
        trace_minutes: 0,
        metrics_path: path.with_extension("metrics.sqlite"),
        log_dir: path.with_extension("logs"),
        home: path.with_extension("config"),
        config_dir: path.with_extension("config"),
        ffprobe: "ffprobe".to_owned(),
        api_docs,
        arr_timing,
    };
    // No providers: a fresh install starts and is configured from the UI.
    let vars = [
        ("INFINIDYSK__WEBDAV__PASSWORD".to_owned(), "pw".to_owned()),
        (
            "INFINIDYSK__AUTH__API_KEY".to_owned(),
            "adminkey".to_owned(),
        ),
        ("INFINIDYSK__SAB__API_KEY".to_owned(), "sabkey".to_owned()),
    ]
    .into_iter()
    .chain(extra.into_iter().map(|(k, v)| (k.to_owned(), v)))
    .collect::<Vec<_>>();
    let cancel = CancellationToken::new();
    let database_url = boot.database_url.clone();
    let server_fut = {
        let cancel = cancel.clone();
        async move { serve(listener, &boot, vars, cancel).await }
    };
    let server = tokio::spawn(server_fut);
    (addr, cancel, server, database_url)
}

/// Phase 4 of #1042: the app boots, serves and shuts down cleanly on the co-located
/// wiring — a single-threaded primary runtime carrying shard 0 of the NNTP I/O runtime,
/// with the park/unpark hooks wired the way `main` wires them.
#[test]
fn serves_on_the_colocated_primary_runtime() {
    let hooks = infinidysk_nntp::PrimaryHooks::new(infinidysk_nntp::IoRuntimeConfig::default());
    let park = hooks.clone();
    let unpark = hooks.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_park(move || park.on_park())
        .on_thread_unpark(move || unpark.on_unpark())
        .build()
        .unwrap();
    runtime.block_on(async {
        let path =
            std::env::temp_dir().join(format!("infinidysk-app-primary-{}.sqlite", ItemId::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let boot = Boot {
            listen: addr,
            database_url: format!("sqlite:{}", path.display()),
            database_source: infinidysk::database::Source::Env,
            uid: 0,
            gid: 0,
            trace_minutes: 0,
            metrics_path: path.with_extension("metrics.sqlite"),
            log_dir: path.with_extension("logs"),
            home: path.with_extension("config"),
            config_dir: path.with_extension("config"),
            ffprobe: "ffprobe".to_owned(),
            api_docs: false,
            arr_timing: infinidysk::arr::Timing::default(),
        };
        // No providers: a fresh install starts and is configured from the UI.
        let vars = [
            ("INFINIDYSK__WEBDAV__PASSWORD".to_owned(), "pw".to_owned()),
            (
                "INFINIDYSK__AUTH__API_KEY".to_owned(),
                "adminkey".to_owned(),
            ),
            ("INFINIDYSK__SAB__API_KEY".to_owned(), "sabkey".to_owned()),
        ];
        let cancel = CancellationToken::new();
        let server = {
            let cancel = cancel.clone();
            tokio::spawn(async move {
                Box::pin(serve_with_primary(
                    listener,
                    &boot,
                    vars,
                    cancel,
                    Some(hooks),
                ))
                .await
            })
        };
        let (head, _) = send(addr, &admin_request("GET", "/api/v1/status", "")).await;
        assert!(head.contains("200"), "{head}");
        cancel.cancel();
        assert_eq!(server.await.unwrap().unwrap(), Exit::Stopped);
    });
}

/// The response head, lowercased, and the body as bytes.
async fn exchange(addr: SocketAddr, request: &str) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(response[..end].to_vec()).unwrap();
    (head.to_ascii_lowercase(), response[end + 4..].to_vec())
}

#[tokio::test]
async fn serves_the_api_browser_only_when_switched_on() {
    let get = |path: &str, key: &str| {
        format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{key}\r\n")
    };
    let admin = "X-Api-Key: adminkey\r\n";
    for api_docs in [false, true] {
        let (addr, cancel, server, _) = launch(None, [], api_docs).await;
        let (_, body) = send(addr, &admin_request("GET", "/api/v1/status", "")).await;
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["api_docs"],
            api_docs
        );
        if api_docs {
            // A browser without a session goes to the sign-in form; scripts get a 401.
            let (head, _) = exchange(addr, &get("/api/v1/docs", "")).await;
            assert!(head.starts_with("http/1.1 303 see other"), "{head}");
            assert!(head.contains("\r\nlocation: /\r\n"), "{head}");
            let anonymous = get("/api/v1/docs/scalar.js", "");
            assert_eq!(status(addr, &anonymous).await, "HTTP/1.1 401 Unauthorized");

            let (head, page) = exchange(addr, &get("/api/v1/docs", admin)).await;
            assert!(head.starts_with("http/1.1 200 ok"), "{head}");
            assert!(
                head.contains("content-security-policy: default-src 'self'"),
                "{head}"
            );
            let page = String::from_utf8(page).unwrap();
            assert!(page.contains("/api/v1/docs/scalar.js?v="), "{page}");
            assert!(page.contains("/api/v1/docs/boot.js"), "{page}");
            let (head, script) = exchange(addr, &get("/api/v1/docs/scalar.js", admin)).await;
            assert!(head.contains("content-encoding: gzip"), "{head}");
            assert!(head.contains("cache-control: private,"), "{head}");
            assert_eq!(script[..2], [0x1f, 0x8b]);
            // A client that names codings without gzip gets the bundle inflated.
            let no_gzip = format!(
                "GET /api/v1/docs/scalar.js HTTP/1.1\r\nHost: x\r\nConnection: close\r\nAccept-Encoding: identity\r\n{admin}\r\n"
            );
            let (head, script) = exchange(addr, &no_gzip).await;
            assert!(head.starts_with("http/1.1 200 ok"), "{head}");
            assert!(!head.contains("content-encoding: gzip"), "{head}");
            assert_ne!(script[..2], [0x1f, 0x8b]);
            let (head, _) = exchange(addr, &get("/api/v1/docs/boot.js", admin)).await;
            assert!(head.starts_with("http/1.1 200 ok"), "{head}");
            let (_, sab) = send(addr, &get("/api/v1/docs/sab.json", admin)).await;
            let sab: Value = serde_json::from_str(&sab).unwrap();
            assert_eq!(sab["info"]["title"], "SABnzbd API");

            // No path under /api/v1/docs reaches WebDAV and its password prompt.
            let (head, _) = exchange(addr, &get("/api/v1/docs/", "")).await;
            assert!(head.starts_with("http/1.1 308"), "{head}");
            assert!(head.contains("\r\nlocation: /api/v1/docs\r\n"), "{head}");
            let missing = get("/api/v1/docs/missing.js", "");
            assert_eq!(status(addr, &missing).await, "HTTP/1.1 401 Unauthorized");
            let missing = get("/api/v1/docs/missing.js", admin);
            assert_eq!(status(addr, &missing).await, "HTTP/1.1 404 Not Found");
        } else {
            for path in [
                "/api/v1/docs",
                "/api/v1/docs/",
                "/api/v1/docs/scalar.js",
                "/api/v1/docs/boot.js",
                "/api/v1/docs/sab.json",
            ] {
                assert_eq!(
                    status(addr, &get(path, admin)).await,
                    "HTTP/1.1 404 Not Found"
                );
            }
        }
        cancel.cancel();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn unknown_admin_api_paths_answer_json_404_instead_of_a_webdav_challenge() {
    use reqwest::{Method, StatusCode, header};

    let (addr, cancel, server, _) = start().await;
    let base = format!("http://{addr}");
    #[allow(clippy::disallowed_methods)] // The test talks to a loopback server directly (#630).
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let propfind = Method::from_bytes(b"PROPFIND").unwrap();
    // admin:pw
    let webdav_basic = "Basic YWRtaW46cHc=";

    // Authenticated callers get JSON 404 (no Basic challenge) for every unmatched `/api/v1` path.
    for (method, path) in [
        (Method::GET, "/api/v1/does-not-exist"),
        (Method::POST, "/api/v1/does-not-exist"),
        (propfind.clone(), "/api/v1/does-not-exist"),
        (Method::GET, "/api/v1"),
        (Method::GET, "/api/v1/"),
        (Method::GET, "/api/v1/files/123/does-not-exist"),
    ] {
        let res = http
            .request(method.clone(), format!("{base}{path}"))
            .header("X-Api-Key", "adminkey")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{method} {path}");
        assert!(
            !res.headers().contains_key(header::WWW_AUTHENTICATE),
            "{method} {path}: {:?}",
            res.headers()
        );
        assert!(
            res.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("application/json")),
            "{method} {path}: {:?}",
            res.headers()
        );
        let body: Value = res.json().await.unwrap();
        assert_eq!(body, json!({ "error": "not found" }), "{method} {path}");
    }

    let head = http
        .head(format!("{base}/api/v1/does-not-exist"))
        .header("X-Api-Key", "adminkey")
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::NOT_FOUND);
    assert!(!head.headers().contains_key(header::WWW_AUTHENTICATE));
    assert!(head.bytes().await.unwrap().is_empty());

    // Send valid WebDAV Basic credentials alongside the admin key so the old WebDAV fallback
    // would have answered `200 OK` with `DAV: 1` instead of stopping at its Basic challenge.
    let options = http
        .request(Method::OPTIONS, format!("{base}/api/v1/does-not-exist"))
        .header("X-Api-Key", "adminkey")
        .header(header::AUTHORIZATION, webdav_basic)
        .send()
        .await
        .unwrap();
    assert_eq!(options.status(), StatusCode::NOT_FOUND);
    assert!(!options.headers().contains_key(header::WWW_AUTHENTICATE));
    assert!(!options.headers().contains_key("dav"));
    assert_eq!(
        options.json::<Value>().await.unwrap(),
        json!({ "error": "not found" })
    );

    // Bearer tokens and session cookies behave like X-Api-Key.
    let bearer = http
        .get(format!("{base}/api/v1/does-not-exist"))
        .header(header::AUTHORIZATION, "Bearer adminkey")
        .send()
        .await
        .unwrap();
    assert_eq!(bearer.status(), StatusCode::NOT_FOUND);
    assert!(!bearer.headers().contains_key(header::WWW_AUTHENTICATE));
    assert_eq!(
        bearer.json::<Value>().await.unwrap(),
        json!({ "error": "not found" })
    );

    let setup = http
        .post(format!("{base}/api/v1/auth/setup"))
        .json(&json!({"username": "admin", "password": "password1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), StatusCode::NO_CONTENT);
    let session = setup
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .expect("setup sets a session cookie")
        .to_owned();
    let cookie = http
        .get(format!("{base}/api/v1/does-not-exist"))
        .header(header::COOKIE, session)
        .send()
        .await
        .unwrap();
    assert_eq!(cookie.status(), StatusCode::NOT_FOUND);
    assert!(!cookie.headers().contains_key(header::WWW_AUTHENTICATE));
    assert_eq!(
        cookie.json::<Value>().await.unwrap(),
        json!({ "error": "not found" })
    );

    // Without admin credentials (including with WebDAV Basic credentials), answer JSON 401.
    for auth_header in [None, Some(webdav_basic)] {
        for (method, path) in [
            (Method::GET, "/api/v1/does-not-exist"),
            (Method::POST, "/api/v1/does-not-exist"),
            (Method::GET, "/api/v1"),
            (Method::GET, "/api/v1/"),
        ] {
            let mut req = http.request(method.clone(), format!("{base}{path}"));
            if let Some(value) = auth_header {
                req = req.header(header::AUTHORIZATION, value);
            }
            let res = req.send().await.unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method} {path}");
            assert!(
                !res.headers().contains_key(header::WWW_AUTHENTICATE),
                "{method} {path}: {:?}",
                res.headers()
            );
            assert!(
                res.headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("application/json")),
                "{method} {path}: {:?}",
                res.headers()
            );
            let body: Value = res.json().await.unwrap();
            assert_eq!(body, json!({ "error": "not signed in" }), "{method} {path}");
        }
    }

    // Existing admin routes, public auth routes, and WebDAV outside `/api/v1` keep working.
    let wrong_method = http
        .delete(format!("{base}/api/v1/status"))
        .header("X-Api-Key", "adminkey")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_method.status(), StatusCode::METHOD_NOT_ALLOWED);
    let allow = wrong_method
        .headers()
        .get(header::ALLOW)
        .and_then(|v| v.to_str().ok())
        .expect("405 carries an Allow header")
        .to_ascii_lowercase();
    assert!(allow.contains("get") && allow.contains("head"), "{allow}");

    let public_auth = http
        .get(format!("{base}/api/v1/auth"))
        .send()
        .await
        .unwrap();
    assert_eq!(public_auth.status(), StatusCode::OK);

    let dav_root = http
        .request(propfind, format!("{base}/"))
        .header("Depth", "0")
        .send()
        .await
        .unwrap();
    assert_eq!(dav_root.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        dav_root
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some("Basic realm=\"infinidysk\"")
    );

    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("server stopped in time")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_refused_postgres_login_stops_startup_without_the_password() {
    // Short, and in none of the fixed texts.
    const SHORT: &str = "qz7";
    let postgres = infinidysk_testkit::FakePostgres::start(infinidysk_testkit::Login::Reject {
        code: "28P01".to_owned(),
        message: format!("password {SHORT} is wrong"),
    })
    .await
    .unwrap();
    let path = std::env::temp_dir().join(format!("infinidysk-app-{}", ItemId::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let boot = Boot {
        listen: listener.local_addr().unwrap(),
        // Pinned against `PGSSLMODE` and `PGHOSTADDR`.
        database_url: format!(
            "postgres://user:{SHORT}@{}/db?sslmode=disable&hostaddr=127.0.0.1",
            postgres.addr()
        ),
        database_source: infinidysk::database::Source::Env,
        uid: 0,
        gid: 0,
        trace_minutes: 0,
        metrics_path: path.join("metrics.sqlite"),
        log_dir: path.join("logs"),
        home: path.clone(),
        config_dir: path.join("csharp"),
        ffprobe: "ffprobe".to_owned(),
        api_docs: false,
        arr_timing: infinidysk::arr::Timing::default(),
    };
    let result = Box::pin(serve(listener, &boot, Vec::new(), CancellationToken::new())).await;
    let _ = std::fs::remove_dir_all(&path);
    let error = result.expect_err("the login is refused");
    // `main` prints the Debug form.
    let shown = format!("{error:#} | {error:?}");
    assert!(shown.contains("opening the database"), "{shown}");
    assert!(
        shown.contains("rejected the user name or password"),
        "{shown}"
    );
    assert!(!shown.contains(SHORT), "{shown}");
}

#[tokio::test]
async fn a_failed_csharp_import_serves_only_the_ui_and_why() {
    let (addr, cancel, server, _) = start_from(Some(b"not a database")).await;
    let request = |method: &str, path: &str| {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        )
    };
    let failed = wait_for_failed_import(addr).await;
    assert_eq!(failed["state"], "failed");
    assert!(failed["error"].is_string());
    // Arrs and media servers wait instead of acting on an empty install.
    for (method, path) in [
        ("GET", "/api?mode=queue"),
        ("PROPFIND", "/"),
        ("GET", "/api/v1/auth"),
    ] {
        assert_eq!(
            status(addr, &request(method, path)).await,
            "HTTP/1.1 503 Service Unavailable",
            "{method} {path}"
        );
    }
    let (code, body) = send(addr, &request("GET", "/overview")).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert!(body.starts_with("<!doctype html>"));
    let (code, body) = send(addr, &request("GET", "/healthz")).await;
    assert_eq!(code, "HTTP/1.1 503 Service Unavailable");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"status": "unhealthy", "checks": {"import": "fail"}})
    );
    assert!(infinidysk::healthcheck::probe(addr).await.is_err());

    // A retry runs the import again; it fails the same way here.
    let retry = request("POST", "/api/v1/upgrade/retry");
    assert_eq!(status(addr, &retry).await, "HTTP/1.1 202 Accepted");
    assert_eq!(wait_for_failed_import(addr).await["state"], "failed");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

async fn wait_for_failed_import(addr: SocketAddr) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (code, body) = send(
                addr,
                "GET /api/v1/upgrade/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(code, "HTTP/1.1 200 OK");
            let status: Value = serde_json::from_str(&body).unwrap();
            if status["state"] == "failed" {
                return status;
            }
            assert_eq!(status["state"], "importing");
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_restart_request_stops_the_server_for_a_restart() {
    let (addr, _cancel, server, _) = start().await;
    let (code, _) = send(addr, &admin_request("POST", "/api/v1/restart", "")).await;
    assert_eq!(code, "HTTP/1.1 202 Accepted");
    assert_eq!(server.await.unwrap().unwrap(), Exit::Restart);
}

/// After an import from 1.x, the System page lists 1.x data still on disk; signed in only.
#[tokio::test]
async fn lists_1x_data_left_after_the_import() {
    let (addr, cancel, server, database_url) = start().await;
    let get = admin_request("GET", "/api/v1/upgrade/leftovers", "");
    let (code, body) = send(addr, &get).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["imported"], false);
    assert_eq!(view["present"], false);

    let config = std::path::PathBuf::from(database_url.trim_start_matches("sqlite:"))
        .with_extension("config");
    std::fs::create_dir_all(config.join("blobs")).unwrap();
    std::fs::write(config.join("db.sqlite"), vec![1u8; 8192]).unwrap();
    // Not imported from 1.x: a db.sqlite there means nothing.
    let (_, body) = send(addr, &get).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["present"],
        false
    );

    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    db.write_config(
        &[("upgrade.state", "\"done\""), ("upgrade.report", "\"r\"")],
        &[],
    )
    .await
    .unwrap();
    let (_, body) = send(addr, &get).await;
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["imported"], true);
    assert_eq!(view["present"], true);
    assert!(view["in_use"].is_string());
    assert!(view["scan"].is_null());

    db.write_config(&[("upgrade.handoff_jobs", "true")], &[])
        .await
        .unwrap();
    let (_, body) = send(addr, &get).await;
    let view: Value = serde_json::from_str(&body).unwrap();
    assert!(view["in_use"].is_null());
    db.close().await;
    let scan = admin_request("POST", "/api/v1/upgrade/leftovers/scan", "");
    let (code, body) = send(addr, &scan).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["scan"]["gone"], false);
    assert!(view["scan"]["bytes"].as_u64().unwrap() > 0);

    // Dismissing the notice leaves the import report's own notice alone.
    let dismiss = admin_request("POST", "/api/v1/upgrade/leftovers/dismiss", "");
    assert_eq!(status(addr, &dismiss).await, "HTTP/1.1 204 No Content");
    let (_, body) = send(addr, &get).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["dismissed"],
        true
    );
    let report = admin_request("GET", "/api/v1/upgrade/report", "");
    let (_, body) = send(addr, &report).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["seen"], false);

    // A library folder inside `blobs` makes it 2.x data.
    let library = config.join("blobs/library");
    std::fs::create_dir_all(&library).unwrap();
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["imports"]["library_dirs"] = json!([{ "path": library, "arr_path": "" }]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");
    let (_, body) = send(addr, &get).await;
    let view: Value = serde_json::from_str(&body).unwrap();
    let blobs = view["scan"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["path"].as_str().unwrap().ends_with("/blobs"))
        .unwrap();
    assert_eq!(blobs["status"], "not_assessed");
    assert_eq!(blobs["reason"], "live_data");

    for (method, path) in [
        ("GET", "/api/v1/upgrade/leftovers"),
        ("POST", "/api/v1/upgrade/leftovers/scan"),
        ("POST", "/api/v1/upgrade/leftovers/dismiss"),
    ] {
        let anonymous = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
        assert_eq!(
            status(addr, &anonymous).await,
            "HTTP/1.1 401 Unauthorized",
            "{method} {path}"
        );
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// The boot file, the default disk cache and the shown SQLite file use `Boot::home`.
#[tokio::test]
async fn keeps_the_boot_file_and_disk_cache_in_the_config_folder() {
    use infinidysk::database::{BootFile, Migration, MigrationState, Source};
    let home = std::env::temp_dir().join(format!("infinidysk-home-{}", ItemId::new()));
    std::fs::create_dir_all(&home).unwrap();
    let sqlite = home.join("infinidysk.sqlite");
    // A move to PostgreSQL left from before a restart; its target never answers.
    BootFile {
        url: None,
        migration: Some(Migration {
            target: "postgres://u:p@127.0.0.1:1/x".to_owned(),
            state: MigrationState::Copying,
            schema_version: 0,
        }),
    }
    .save(&home, (0, 0))
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let boot = Boot {
        listen: addr,
        database_url: format!("sqlite:{}", sqlite.display()),
        database_source: Source::Default,
        uid: 0,
        gid: 0,
        trace_minutes: 0,
        metrics_path: home.join("metrics.sqlite"),
        log_dir: home.join("logs"),
        home: home.clone(),
        config_dir: home.clone(),
        ffprobe: "ffprobe".to_owned(),
        api_docs: false,
        arr_timing: infinidysk::arr::Timing::default(),
    };
    let vars = [
        ("INFINIDYSK__WEBDAV__PASSWORD".to_owned(), "pw".to_owned()),
        (
            "INFINIDYSK__AUTH__API_KEY".to_owned(),
            "adminkey".to_owned(),
        ),
        ("INFINIDYSK__SAB__API_KEY".to_owned(), "sabkey".to_owned()),
        (
            "INFINIDYSK__PERFORMANCE__DISK_CACHE_ENABLED".to_owned(),
            "true".to_owned(),
        ),
    ];
    let cancel = CancellationToken::new();
    let server_fut = {
        let cancel = cancel.clone();
        async move { serve(listener, &boot, vars, cancel).await }
    };
    let server = tokio::spawn(server_fut);

    let (code, body) = send(addr, &admin_request("GET", "/api/v1/database", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let database: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(database["migration"]["state"], "copying");

    let (_, body) = send(addr, &admin_request("GET", "/api/v1/status", "")).await;
    let status_body: Value = serde_json::from_str(&body).unwrap();
    // The running cache reports its folder resolved (`/var` is `/private/var` on macOS).
    assert_eq!(
        status_body["disk_cache"]["dir"],
        std::fs::canonicalize(home.join("cache"))
            .unwrap()
            .display()
            .to_string()
    );
    assert_eq!(database["sqlite_path"], sqlite.display().to_string());

    let (_, body) = send(addr, &admin_request("GET", "/api/v1/performance", "")).await;
    let performance: Value = serde_json::from_str(&body).unwrap();
    let cache = home.join("cache").display().to_string();
    assert_eq!(performance["effective"]["disk_cache_dir"], cache);
    for preset in performance["presets"].as_array().unwrap() {
        assert_eq!(preset["tuning"]["disk_cache_dir"], cache);
    }

    // A mount over the config folder would hide its files, even with the disk cache elsewhere.
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["mount"]["dir"] = home.display().to_string().into();
    settings["performance"]["disk_cache_dir"] = std::env::temp_dir()
        .join("infinidysk-elsewhere")
        .display()
        .to_string()
        .into();
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["path"],
        "mount.dir"
    );

    let cancel_move = admin_request("DELETE", "/api/v1/database/migration", "");
    assert_eq!(status(addr, &cancel_move).await, "HTTP/1.1 200 OK");
    assert!(BootFile::load(&home).unwrap().migration.is_none());

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// The real binary with only `PATH`, `HOME` and `TMPDIR` from this process, so a developer's
/// `INFINIDYSK_*` or 1.x variables never reach it.
fn binary() -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_infinidysk"));
    command
        .env_clear()
        .env("RUST_LOG", "info")
        .kill_on_drop(true);
    // LLVM_PROFILE_FILE only says where a coverage run collects the child's profile.
    for key in ["PATH", "HOME", "TMPDIR", "LLVM_PROFILE_FILE"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

#[tokio::test]
async fn reset_password_refuses_unsafe_starts_without_printing_secrets() {
    use infinidysk::instance::{Attempt, InstanceLock};

    let dir = ShutdownTempDir::new("reset");
    let run = async |args: &[&str], url: Option<&str>| {
        let mut cmd = binary();
        cmd.arg("reset-password")
            .args(args)
            .env("INFINIDYSK_CONFIG_DIR", &dir.0)
            .env("RUST_BACKTRACE", "1")
            .stdin(Stdio::null());
        if let Some(url) = url {
            cmd.env("INFINIDYSK_DATABASE_URL", url);
        }
        tokio::time::timeout(Duration::from_secs(10), cmd.output())
            .await
            .expect("command must not wait or serve")
            .expect("run binary")
    };
    let failed = |out: std::process::Output, reason: &str| {
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout, b"");
        let line = String::from_utf8(out.stderr).expect("UTF-8 warning");
        assert_eq!(line.lines().count(), 1);
        assert!(line.contains("WARN") && line.contains("reason=") && line.contains(reason));
        assert!(!line.contains("backtrace") && !line.contains("placeholder-"));
    };
    let usage = run(&["placeholder-argument"], None).await;
    assert_eq!(usage.status.code(), Some(2));
    assert_eq!(usage.stdout, b"");
    assert_eq!(usage.stderr, b"usage: infinidysk reset-password\n");

    let bad_url = "postgres://user:placeholder-db-password@localhost/db?unknown=placeholder-value";
    failed(run(&[], Some(bad_url)).await, "database URL");
    let Attempt::Acquired(lock) = InstanceLock::try_acquire(&dir.0).expect("lock") else {
        panic!("test folder must be free");
    };
    failed(run(&[], None).await, "stop infinidysk");
    drop(lock);
    failed(run(&[], None).await, "interactive terminal");

    let intent = dir.0.join("infinidysk.sqlite.restore.json");
    std::fs::write(&intent, b"placeholder-intent").expect("stage intent");
    failed(run(&[], None).await, "pending restore");
    let postgres = "postgres://user:placeholder-db-password@localhost/db";
    failed(run(&[], Some(postgres)).await, "pending restore");
    assert_eq!(
        std::fs::read(intent).expect("untouched intent"),
        b"placeholder-intent"
    );
    for name in ["infinidysk.sqlite", "metrics.sqlite", "logs"] {
        assert!(!dir.0.join(name).try_exists().expect("stat"));
    }
}

/// Runs `reset-password` on a terminal of its own (`script`), answering each prompt once
/// it shows, since the command drops input typed before.
async fn reset_on_a_terminal(dir: &std::path::Path, entries: [&str; 2]) -> (bool, String) {
    let shell = binary();
    let mut command = tokio::process::Command::new("script");
    command.env_clear().kill_on_drop(true);
    for (key, value) in shell.as_std().get_envs() {
        if let Some(value) = value {
            command.env(key, value);
        }
    }
    let program = env!("CARGO_BIN_EXE_infinidysk");
    let mut child = command
        .args(["-qec", &format!("'{program}' reset-password"), "/dev/null"])
        .env("INFINIDYSK_CONFIG_DIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start script");
    let mut input = child.stdin.take().expect("stdin");
    let mut output = child.stdout.take().expect("stdout");
    let mut seen = Vec::new();
    let exchange = async {
        let prompts = ["New admin password: ", "Repeat new admin password: "];
        for (prompt, entry) in prompts.into_iter().zip(entries) {
            while !String::from_utf8_lossy(&seen).contains(prompt) {
                let mut chunk = [0; 1024];
                let count = output.read(&mut chunk).await.expect("read terminal");
                assert_ne!(count, 0, "{}", String::from_utf8_lossy(&seen));
                seen.extend_from_slice(&chunk[..count]);
            }
            input
                .write_all(format!("{entry}\n").as_bytes())
                .await
                .expect("type");
        }
        output.read_to_end(&mut seen).await.expect("read rest");
        child.wait().await.expect("exit").success()
    };
    let ok = tokio::time::timeout(Duration::from_secs(60), exchange)
        .await
        .expect("reset-password finishes");
    (ok, String::from_utf8_lossy(&seen).into_owned())
}

#[tokio::test]
async fn reset_password_on_a_terminal_replaces_the_hash_without_echoing() {
    let dir = ShutdownTempDir::new("reset-tty");
    let url = format!("sqlite:{}", dir.0.join("infinidysk.sqlite").display());
    let db = Db::connect(&url).await.expect("create database");
    assert!(db.create_admin("admin", "old-hash").await.expect("admin"));
    db.close().await;

    let (ok, shown) = reset_on_a_terminal(&dir.0, ["first-entry-1", "other-entry-2"]).await;
    assert!(!ok, "{shown}");
    assert!(!shown.contains("-entry-"), "{shown}");

    let (ok, shown) = reset_on_a_terminal(&dir.0, ["new-entry-123", "new-entry-123"]).await;
    assert!(ok, "{shown}");
    assert!(!shown.contains("-entry-"), "{shown}");

    let db = Db::connect(&url).await.expect("reopen");
    let (_, stored) = db.admin().await.expect("read").expect("admin");
    assert_ne!(stored, "old-hash");
    db.close().await;
}

/// A config folder or saved settings that cannot be used stop startup with one warning,
/// even with backtraces on.
#[tokio::test]
async fn an_unusable_config_dir_stops_startup_with_one_warning() {
    let root = std::env::temp_dir().join(format!("infinidysk-config-dir-{}", ItemId::new()));
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let file = root.join("file");
    std::fs::write(&file, b"").unwrap();
    let home_text = home.display().to_string();
    let cases = [
        (file.display().to_string(), None, "creating"),
        ("relative".to_owned(), None, "absolute path"),
        // A mount over the config folder would hide its files.
        (
            home_text.clone(),
            Some(home_text.clone()),
            "must not contain the config folder",
        ),
    ];
    for (dir, mount, reason) in cases {
        let mut command = binary();
        command
            .env("INFINIDYSK_CONFIG_DIR", &dir)
            .env("INFINIDYSK_LISTEN", "127.0.0.1:0")
            .env("RUST_BACKTRACE", "1")
            .env("NO_COLOR", "1");
        if let Some(mount) = &mount {
            command.env("INFINIDYSK__MOUNT__DIR", mount);
        }
        let output = tokio::time::timeout(Duration::from_secs(60), command.output())
            .await
            .expect("startup did not stop")
            .unwrap();
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.code(), Some(1), "{dir}: {printed}");
        let warnings: Vec<&str> = printed.lines().filter(|l| l.contains(" WARN ")).collect();
        assert_eq!(warnings.len(), 1, "{dir}: {printed}");
        assert!(
            warnings[0].contains("reason=") && warnings[0].contains(reason),
            "{dir}: {printed}"
        );
        assert!(
            !printed.contains("Error:") && !printed.contains("backtrace"),
            "{dir}: {printed}"
        );
    }
    std::fs::remove_dir_all(&root).unwrap();
}

/// `INFINIDYSK_CONFIG_DIR` decides where the real binary makes its database and logs, and
/// where it looks for a 1.x install to import.
#[tokio::test]
async fn the_binary_keeps_its_files_in_the_config_dir() {
    let root = std::env::temp_dir().join(format!("infinidysk-config-dir-{}", ItemId::new()));
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // A 1.x install the importer finds and cannot read.
    std::fs::write(home.join("db.sqlite"), b"not a database").unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut child = binary()
        .env("INFINIDYSK_CONFIG_DIR", &home)
        .env("INFINIDYSK_LISTEN", addr.to_string())
        .env("INFINIDYSK__MOUNT__DIR", root.join("mnt"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let failed = tokio::time::timeout(Duration::from_secs(60), async {
        while TcpStream::connect(addr).await.is_err() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        wait_for_failed_import(addr).await
    })
    .await
    .expect("the server did not answer");
    assert_eq!(failed["state"], "failed");
    assert!(home.join("infinidysk.sqlite").is_file());
    assert!(home.join("logs").is_dir());
    child.kill().await.unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn healthz_answers_without_sign_in_and_the_probe_reads_it() {
    let (addr, cancel, server, _) = start().await;
    let get = "GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    let (code, body) = send(addr, get).await;
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["checks"]["database"], "pass");
    // The switch status answers without sign-in; starting a switch does not.
    let cutover = "GET /api/v1/database/cutover HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    let (cutover_code, cutover_body) = send(addr, cutover).await;
    assert_eq!(cutover_code, "HTTP/1.1 200 OK");
    let cutover_status: Value = serde_json::from_str(&cutover_body).unwrap();
    assert_eq!(cutover_status["state"], "none");
    let start = "POST /api/v1/database/cutover HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
    assert_eq!(send(addr, start).await.0, "HTTP/1.1 401 Unauthorized");
    assert_eq!(report["checks"]["queue"], "pass");
    assert_eq!(code == "HTTP/1.1 200 OK", report["status"] == "healthy");
    let probed = infinidysk::healthcheck::probe(addr).await;
    assert_eq!(probed.is_ok(), report["status"] == "healthy", "{probed:?}");
    // Without FUSE the mount does not count.
    #[cfg(not(target_os = "linux"))]
    {
        assert_eq!(report["checks"]["mount"], "off");
        assert_eq!(code, "HTTP/1.1 200 OK");
        assert_eq!(probed.unwrap(), body);
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
    assert!(infinidysk::healthcheck::probe(addr).await.is_err());
}

/// An install with the built-in mount switched off is the WebDAV-only mode hosts without
/// `/dev/fuse` run (#833): it starts, reports healthy with the mount off, and serves the
/// library over `WebDAV` on the same port.
#[tokio::test]
async fn a_mount_less_install_reports_healthy_and_serves_webdav() {
    let (addr, cancel, server, _) =
        start_with(None, [("INFINIDYSK__MOUNT__FUSE", "false".to_owned())]).await;

    // Healthy, with the mount reported as not applying to this install instead of failing.
    let (code, body) = send(
        addr,
        "GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["checks"]["mount"], "off", "{body}");
    assert_eq!(report["checks"]["database"], "pass", "{body}");
    assert_eq!(report["status"], "healthy", "{body}");
    assert!(infinidysk::healthcheck::probe(addr).await.is_ok());

    // The status endpoint says the mount is off, and why it is off is the setting.
    let (code, body) = send(addr, &admin_request("GET", "/api/v1/status", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let reported: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(reported["mount"]["enabled"], false, "{body}");
    assert_eq!(reported["mount"]["mounted"], false, "{body}");
    assert_eq!(
        reported["mount"]["reason"], "turned off in Settings → Mount",
        "{body}"
    );

    // The library still answers over WebDAV, on the same port as the API.
    let propfind = "PROPFIND / HTTP/1.1\r\nHost: x\r\nDepth: 1\r\nConnection: close\r\n\
                    Authorization: Basic YWRtaW46cHc=\r\n\r\n";
    let (code, body) = send(addr, propfind).await;
    assert_eq!(code, "HTTP/1.1 207 Multi-Status", "{body}");
    assert!(body.contains("<D:href>/content</D:href>"), "{body}");
    // And the Arr side of the install is unaffected.
    let sab = "GET /api?mode=version&output=json HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, sab).await, "HTTP/1.1 200 OK");

    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_url_base_serves_every_route_below_it_and_nothing_beside_it() {
    let (addr, cancel, server, _) = start_with(
        None,
        [("INFINIDYSK__NETWORK__URL_BASE", "/neodysk/".to_owned())],
    )
    .await;
    let get = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");

    // The SAB API keeps its path and query below the base; at the root it is gone.
    let sab = "/api?mode=version&output=json";
    assert_eq!(
        status(addr, &get(&format!("/neodysk{sab}"))).await,
        "HTTP/1.1 200 OK"
    );
    assert_eq!(status(addr, &get(sab)).await, "HTTP/1.1 404 Not Found");
    assert_eq!(
        status(addr, &get("/neodyskx/api?mode=version")).await,
        "HTTP/1.1 404 Not Found"
    );

    // The UI answers below the base, client routes included; the root and the bare base
    // send a browser there.
    for page in ["/neodysk/", "/neodysk/queue"] {
        let (code, body) = send(addr, &get(page)).await;
        assert_eq!(code, "HTTP/1.1 200 OK", "{page}");
        assert!(body.starts_with("<!doctype html>"), "{body}");
    }
    let (head, _) = exchange(addr, &get("/")).await;
    assert!(head.starts_with("http/1.1 307"), "{head}");
    assert!(head.contains("location: /neodysk/"), "{head}");
    let (head, _) = exchange(addr, &get("/neodysk?x=1")).await;
    assert!(head.starts_with("http/1.1 308"), "{head}");
    assert!(head.contains("location: /neodysk/?x=1"), "{head}");

    // The container health check stays on the root path.
    // (200 or 503 depending on how healthy the fresh instance is; never the 404 of a stray path.)
    let (head, body) = exchange(addr, &get("/healthz")).await;
    assert!(
        head.starts_with("http/1.1 200") || head.starts_with("http/1.1 503"),
        "{head}"
    );
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("\"checks\""), "{body}");

    // WebDAV answers below the base and names its entries below it, so a client that
    // resolves hrefs against the host finds them.
    let propfind = "PROPFIND /neodysk/ HTTP/1.1\r\nHost: x\r\nDepth: 1\r\nConnection: close\r\n\
                    Authorization: Basic YWRtaW46cHc=\r\n\r\n";
    let (code, body) = send(addr, propfind).await;
    assert_eq!(code, "HTTP/1.1 207 Multi-Status");
    assert!(body.contains("<D:href>/neodysk/</D:href>"), "{body}");
    assert!(body.contains("<D:href>/neodysk/content</D:href>"), "{body}");
    assert!(!body.contains("<D:href>/content"), "{body}");

    // The admin API answers below the base and reports it.
    let (code, body) = send(addr, &admin_request("GET", "/neodysk/api/v1/settings", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["settings"]["network"]["url_base"], "/neodysk/");
    // A link made below the base names the base.
    let (code, body) = send(
        addr,
        &admin_request(
            "POST",
            "/neodysk/api/v1/links",
            r#"{"path":"/content/a.mkv"}"#,
        ),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let link: Value = serde_json::from_str(&body).unwrap();
    assert!(
        link["url"]
            .as_str()
            .unwrap()
            .starts_with("/neodysk/view/content/a.mkv?token=")
    );

    // A base that breaks the rules is refused with the field it is about.
    let mut settings = view["settings"].clone();
    settings["network"]["url_base"] = "neodysk".into();
    let put = admin_request("PUT", "/neodysk/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_ne!(code, "HTTP/1.1 200 OK", "{body}");
    assert!(body.contains("network.url_base"), "{body}");

    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn session_diagnostics_endpoints_answer_behind_the_admin_key() {
    let (addr, cancel, server, _) = start().await;

    // The sessions list is empty on a fresh install and answers with the admin key.
    let (code, body) = send(addr, &admin_request("GET", "/api/v1/sessions", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{code} {body}");
    let sessions: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(sessions.as_array().map(Vec::len), Some(0), "{body}");

    // An unknown session id is a 404.
    let (code, _) = send(addr, &admin_request("GET", "/api/v1/sessions/424242", "")).await;
    assert_eq!(code, "HTTP/1.1 404 Not Found");

    // Without the admin key the list is unauthorized.
    let no_key = "GET /api/v1/sessions HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, no_key).await, "HTTP/1.1 401 Unauthorized");

    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn serves_every_api_on_one_port_and_applies_settings_live() {
    let (addr, cancel, server, database_url) = start().await;

    let get = "GET /api?mode=version&output=json HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, get).await, "HTTP/1.1 200 OK");
    let propfind = "PROPFIND / HTTP/1.1\r\nHost: x\r\nDepth: 0\r\nConnection: close\r\n";
    assert_eq!(
        status(addr, &format!("{propfind}\r\n")).await,
        "HTTP/1.1 401 Unauthorized"
    );
    // admin:pw
    let admin_pw = format!("{propfind}Authorization: Basic YWRtaW46cHc=\r\n\r\n");
    assert_eq!(status(addr, &admin_pw).await, "HTTP/1.1 207 Multi-Status");

    // Browsers get the UI from any path the APIs and WebDAV do not own, client routes included.
    for page in ["/", "/queue"] {
        let get = format!("GET {page} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let (code, body) = send(addr, &get).await;
        assert_eq!(code, "HTTP/1.1 200 OK");
        assert!(body.starts_with("<!doctype html>"), "{body}");
    }
    let missing = "GET /assets/x.js HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, missing).await, "HTTP/1.1 404 Not Found");
    let dav = "GET /content HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, dav).await, "HTTP/1.1 401 Unauthorized");

    let spec = "GET /api/v1/openapi.json HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    let (code, body) = send(addr, spec).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let spec: Value = serde_json::from_str(&body).unwrap();
    assert!(spec["paths"]["/api/v1/settings"]["put"].is_object());
    let anonymous = "GET /api/v1/settings HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, anonymous).await, "HTTP/1.1 401 Unauthorized");

    // Renaming the WebDAV user applies at once; the masked password round-trips unchanged.
    let (code, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let mut view = serde_json::from_str::<Value>(&body).unwrap();
    assert!(
        !view["experiments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "idle-memory-trim"),
        "the retired idle-trim experiment is gone"
    );
    let mut settings = view["settings"].take();
    assert_eq!(settings["webdav"]["password"], "********");
    settings["webdav"]["user"] = "dav".into();
    settings["network"]["trusted_proxies"] = serde_json::json!(["172.18.0.0/16"]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["settings"]["network"]["trusted_proxies"],
        serde_json::json!(["172.18.0.0/16"])
    );
    assert_eq!(status(addr, &admin_pw).await, "HTTP/1.1 401 Unauthorized");
    // dav:pw
    let dav_pw = format!("{propfind}Authorization: Basic ZGF2OnB3\r\n\r\n");
    assert_eq!(status(addr, &dav_pw).await, "HTTP/1.1 207 Multi-Status");

    // A refused setting names its path, so the UI can show the error on its field.
    let mut relative = settings.clone();
    relative["mount"]["dir"] = "mnt".into();
    let put = admin_request("PUT", "/api/v1/settings", &relative.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["path"],
        "mount.dir"
    );

    // A remote rclone mount is told of changes only after a restart turned it on.
    let rc_calls = Arc::new(AtomicUsize::new(0));
    let rc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rc = rc_listener.local_addr().unwrap();
    tokio::spawn({
        let rc_calls = Arc::clone(&rc_calls);
        let recorder = axum::Router::new().fallback(move || {
            rc_calls.fetch_add(1, Ordering::SeqCst);
            async { Json(json!({ "forgotten": [] })) }
        });
        async move { axum::serve(rc_listener, recorder).await }
    });
    let restart_required = |settings: &Value| {
        let settings = settings.clone();
        async move {
            let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
            assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");
            let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
            serde_json::from_str::<Value>(&body).unwrap()["restart_required"].clone()
        }
    };
    let mut remote = settings.clone();
    let mut trim = settings.clone();
    trim["health"]["par2_repair"] = true.into();
    assert_eq!(restart_required(&trim).await, true);
    assert_eq!(restart_required(&settings).await, false);
    remote["rclone_rc"] = json!({ "enabled": false, "url": format!("http://{rc}/") });
    assert_eq!(restart_required(&remote).await, false, "off stays off");
    remote["rclone_rc"]["enabled"] = true.into();
    assert_eq!(restart_required(&remote).await, true);
    assert_eq!(restart_required(&settings).await, false);

    // Keys can be revealed; passwords cannot.
    let (code, body) = send(
        addr,
        &admin_request("GET", "/api/v1/settings/keys/sab.api_key", ""),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["value"],
        "sabkey"
    );
    let password = admin_request("GET", "/api/v1/settings/keys/webdav.password", "");
    assert_eq!(status(addr, &password).await, "HTTP/1.1 404 Not Found");

    // Tracing turns on for a while and off again; nonsense is refused.
    let (code, body) = send(
        addr,
        &admin_request("PUT", "/api/v1/tracing", r#"{"minutes":15}"#),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert!(serde_json::from_str::<Value>(&body).unwrap()["until"].is_i64());
    let too_long = admin_request("PUT", "/api/v1/tracing", r#"{"minutes":100000}"#);
    assert_eq!(status(addr, &too_long).await, "HTTP/1.1 400 Bad Request");
    let off = admin_request("PUT", "/api/v1/tracing", r#"{"minutes":0}"#);
    assert_eq!(status(addr, &off).await, "HTTP/1.1 200 OK");
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/tracing", "")).await;
    assert!(serde_json::from_str::<Value>(&body).unwrap()["until"].is_null());
    let missing = admin_request("GET", "/api/v1/traces/1", "");
    assert_eq!(status(addr, &missing).await, "HTTP/1.1 404 Not Found");

    // Adding an NZB announces a queue change on the event stream.
    let mut events = TcpStream::connect(addr).await.unwrap();
    let subscribe = admin_request("GET", "/api/v1/events", "");
    events.write_all(subscribe.as_bytes()).await.unwrap();
    let mut seen = Vec::new();
    let mut buf = [0; 4096];
    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = events.read(&mut buf).await.unwrap();
        assert_ne!(n, 0, "stream ended early");
        seen.extend_from_slice(&buf[..n]);
    }
    let head = String::from_utf8_lossy(&seen);
    assert!(head.contains("text/event-stream"));
    assert!(
        head.lines()
            .any(|l| l.eq_ignore_ascii_case("x-accel-buffering: no"))
    );
    let multipart = format!(
        "--b\r\nContent-Disposition: form-data; name=\"nzbfile\"; filename=\"job.nzb\"\r\n\r\n{NZB}\r\n--b--\r\n"
    );
    let add = format!(
        "POST /api?mode=addfile&apikey=sabkey HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
         Content-Type: multipart/form-data; boundary=b\r\nContent-Length: {}\r\n\r\n{multipart}",
        multipart.len()
    );
    assert_eq!(status(addr, &add).await, "HTTP/1.1 200 OK");
    while !String::from_utf8_lossy(&seen).contains("event: queue") {
        let n = events.read(&mut buf).await.unwrap();
        assert_ne!(n, 0, "stream ended early");
        seen.extend_from_slice(&buf[..n]);
    }

    // The UI uploads into a configured category; unknown ones are refused.
    for (category, expected) in [
        ("tv", "HTTP/1.1 201 Created"),
        ("nope", "HTTP/1.1 400 Bad Request"),
    ] {
        let form = format!(
            "--b\r\nContent-Disposition: form-data; name=\"category\"\r\n\r\n{category}\r\n\
             --b\r\nContent-Disposition: form-data; name=\"nzb\"; filename=\"up.nzb\"\r\n\r\n{NZB}\r\n--b--\r\n"
        );
        let upload = format!(
            "POST /api/v1/queue HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Api-Key: adminkey\r\n\
             Content-Type: multipart/form-data; boundary=b\r\nContent-Length: {}\r\n\r\n{form}",
            form.len()
        );
        assert_eq!(status(addr, &upload).await, expected, "{category}");
    }
    // The upload answers with the jobs it queued: one NZB queues one.
    let form = format!(
        "--b\r\nContent-Disposition: form-data; name=\"category\"\r\n\r\ntv\r\n\
         --b\r\nContent-Disposition: form-data; name=\"nzb\"; filename=\"up.nzb\"\r\n\r\n{NZB}\r\n--b--\r\n"
    );
    let upload = format!(
        "POST /api/v1/queue HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Api-Key: adminkey\r\n\
         Content-Type: multipart/form-data; boundary=b\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    );
    let (_, body) = send(addr, &upload).await;
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["ids"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(
        answer["rejected"].as_array().map(Vec::len),
        Some(0),
        "{body}"
    );

    // The explorer lists the whole tree and keeps /content itself.
    let (code, body) = send(addr, &admin_request("GET", "/api/v1/files?path=/", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["total"], 5);
    let flat = admin_request(
        "GET",
        "/api/v1/files?health=unchecked&sort=size&order=desc",
        "",
    );
    assert_eq!(status(addr, &flat).await, "HTTP/1.1 200 OK");
    let missing = admin_request("GET", "/api/v1/files?path=/content/nope", "");
    assert_eq!(status(addr, &missing).await, "HTTP/1.1 404 Not Found");

    // It keeps /content, offered categories, and other category folders until no files
    // are left in them.
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = db.item_by_path("/content/tv").await.unwrap().unwrap();
    let emptied = Item::child(&content, "gone", ItemKind::Directory).unwrap();
    let job = Item::child(&emptied, "job", ItemKind::Directory).unwrap();
    let full = Item::child(&content, "kept", ItemKind::Directory).unwrap();
    let file = Item::child(&full, "e.mkv", ItemKind::NzbFile).unwrap();
    let release = Item::child(&full, "release", ItemKind::Directory).unwrap();
    let inner = Item::child(&release, "e.mkv", ItemKind::NzbFile).unwrap();
    db.insert(
        &[
            emptied.clone(),
            job,
            full.clone(),
            file.clone(),
            release.clone(),
            inner.clone(),
        ],
        &[],
    )
    .await
    .unwrap();
    db.close().await;
    // A file below a category's folder offers that folder; one directly in a category, or a
    // folder, offers none.
    for (id, folder) in [
        (inner.id, json!(release.id.0)),
        (file.id, Value::Null),
        (release.id, Value::Null),
    ] {
        let removal = admin_request("GET", &format!("/api/v1/files/{id}/removal"), "");
        let (_, body) = send(addr, &removal).await;
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["folder"],
            folder,
            "{id}"
        );
    }
    let refused = "HTTP/1.1 400 Bad Request";
    for (id, kept, removed) in [
        (content.id, json!("root"), refused),
        (tv.id, json!("configured"), refused),
        (full.id, json!("not_empty"), refused),
        (emptied.id, Value::Null, "HTTP/1.1 204 No Content"),
    ] {
        let removal = admin_request("GET", &format!("/api/v1/files/{id}/removal"), "");
        let (_, body) = send(addr, &removal).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["kept"], kept);
        let remove = admin_request("DELETE", &format!("/api/v1/files/{id}"), "");
        assert_eq!(status(addr, &remove).await, removed, "{id}");
    }
    // A removal that names the confirmed file count goes only while the folder still holds
    // that many files.
    for (files, removed) in [(2, "HTTP/1.1 409 Conflict"), (1, "HTTP/1.1 204 No Content")] {
        let remove = admin_request(
            "DELETE",
            &format!("/api/v1/files/{}?files={files}", release.id),
            "",
        );
        assert_eq!(status(addr, &remove).await, removed, "{files}");
    }

    // A signed link opens its one path without the download key.
    let link = admin_request("POST", "/api/v1/links", r#"{"path":"/README"}"#);
    let (_, body) = send(addr, &link).await;
    let url = serde_json::from_str::<Value>(&body).unwrap()["url"]
        .as_str()
        .unwrap()
        .to_owned();
    let view = |url: &str| format!("GET {url} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert_eq!(status(addr, &view(&url)).await, "HTTP/1.1 200 OK");
    let other = url.replace("/view/README", "/view/content");
    assert_eq!(
        status(addr, &view(&other)).await,
        "HTTP/1.1 401 Unauthorized"
    );

    // Shutdown ends the open stream instead of waiting out the drain timeout.
    let started = std::time::Instant::now();
    cancel.cancel();
    server.await.unwrap().unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(
        rc_calls.load(Ordering::SeqCst),
        0,
        "an off install never calls RC"
    );
}

#[tokio::test]
async fn patch_settings_applies_changes_and_refuses_a_stale_revision() {
    let (addr, cancel, server, _) = start().await;

    let get_view = async || {
        let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let view = get_view().await;
    let revision = view["revision"].as_str().unwrap().to_owned();
    assert_ne!(revision, "");

    // A patch applies only the given sections and returns the new revision.
    let patch = admin_request(
        "PATCH",
        "/api/v1/settings",
        &json!({ "revision": revision, "changes": { "network": { "trusted_proxies": ["10.0.0.0/8"] } } })
            .to_string(),
    );
    let (code, body) = send(addr, &patch).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let patched = serde_json::from_str::<Value>(&body).unwrap();
    let new_revision = patched["revision"].as_str().unwrap().to_owned();
    assert_ne!(revision, new_revision);
    assert_eq!(
        patched["settings"]["network"]["trusted_proxies"],
        json!(["10.0.0.0/8"])
    );
    // Untouched sections survive the patch.
    let after = get_view().await;
    assert_eq!(after["revision"], new_revision);
    assert_eq!(
        after["settings"]["webdav"]["user"],
        view["settings"]["webdav"]["user"]
    );

    // A stale revision is refused with 409 and changes nothing.
    let stale = admin_request(
        "PATCH",
        "/api/v1/settings",
        &json!({ "revision": revision, "changes": { "network": { "trusted_proxies": [] } } })
            .to_string(),
    );
    let (code, _) = send(addr, &stale).await;
    assert_eq!(code, "HTTP/1.1 409 Conflict");
    let after = get_view().await;
    assert_eq!(after["revision"], new_revision);
    assert_eq!(
        after["settings"]["network"]["trusted_proxies"],
        json!(["10.0.0.0/8"])
    );

    // A stale revision is refused before its STRM folder is probed, so the probe cannot
    // create that folder with modes nobody saves.
    let root = std::env::temp_dir().join(format!("infinidysk-app-strm-{}", ItemId::new()));
    let unused = root.join("unused");
    let stale = admin_request(
        "PATCH",
        "/api/v1/settings",
        &json!({
            "revision": revision,
            "changes": { "imports": { "strategy": "strm", "strm_dir": unused.display().to_string() } },
        })
        .to_string(),
    );
    let (code, _) = send(addr, &stale).await;
    assert_eq!(code, "HTTP/1.1 409 Conflict");
    assert!(!unused.exists(), "a refused patch probes nothing");

    // The spec lists the patch operation.
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/openapi.json", "")).await;
    let spec: Value = serde_json::from_str(&body).unwrap();
    assert!(spec["paths"]["/api/v1/settings"]["patch"].is_object());

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A client from before the history setting sends a document without it, which must not
/// turn "keep forever" back into the default period.
#[tokio::test]
async fn a_put_without_the_history_period_keeps_the_saved_one() {
    let (addr, cancel, server, _) = start().await;
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].clone();

    settings["queue"]["history_retention_days"] = Value::Null;
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");

    settings["queue"]
        .as_object_mut()
        .unwrap()
        .remove("history_retention_days");
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        saved["settings"]["queue"]["history_retention_days"],
        Value::Null
    );

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A client that does not know the delete switch must not turn it off.
#[tokio::test]
async fn a_put_without_the_delete_switch_keeps_the_saved_one() {
    let (addr, cancel, server, _) = start().await;
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].clone();

    settings["webdav"]["client_delete"] = json!(true);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");

    settings["webdav"]
        .as_object_mut()
        .unwrap()
        .remove("client_delete");
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["settings"]["webdav"]["client_delete"], json!(true));

    settings["webdav"]["client_delete"] = json!("yes");
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request", "{body}");

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A mode the save cannot parse stops it before its probe, so the folder the probe makes
/// keeps the mode that is actually saved instead of the default one.
#[tokio::test]
async fn a_refused_save_probes_nothing_and_the_corrected_one_makes_the_folder_its_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let (addr, cancel, server, _) = start().await;
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let view: Value = serde_json::from_str(&body).unwrap();
    let mut settings = view["settings"].clone();

    let root = std::env::temp_dir().join(format!("infinidysk-app-modes-{}", ItemId::new()));
    let strm = root.join("handoff");
    settings["network"]["public_url"] = json!("http://localhost:8080");
    settings["imports"]["strategy"] = json!("strm");
    settings["imports"]["strm_dir"] = json!(strm.display().to_string());
    settings["imports"]["umask"] = json!("abc");

    // The unparsable umask fails the save before its probe makes the folder.
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request", "{body}");
    assert!(body.contains("imports.umask"), "{body}");
    assert!(!strm.exists(), "a refused save makes no folder");

    // Corrected, the save probes a folder that does not exist yet and makes it with the
    // modes the umask asks for.
    settings["imports"]["umask"] = json!("002");
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let mode = std::fs::metadata(&strm).unwrap().permissions().mode() & 0o7777;
    assert_eq!(
        mode, 0o775,
        "the probe makes the folder with the saved mode"
    );

    let _ = std::fs::remove_dir_all(&root);
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// The recommendations endpoint reports the seeded config, and applying one is a
/// deliberate revision-checked `PATCH`; a stale revision is refused and nothing flips
/// by itself.
#[tokio::test]
async fn settings_recommendations_are_reported_and_applied_only_by_a_deliberate_patch() {
    let (addr, cancel, server, _) = start().await;

    let get_view = async || {
        let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let get_recs = async || {
        let (code, body) = send(
            addr,
            &admin_request("GET", "/api/v1/settings/recommendations", ""),
        )
        .await;
        assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let rule_ids = |recs: &Value| -> Vec<String> {
        recs.as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect()
    };

    // A fresh install reports the recommended-but-off toggle and the missing first-run
    // pieces, each with a stable key; nothing auto-flips.
    let recs = get_recs().await;
    let ids = rule_ids(&recs);
    for id in [
        "arr.remove_unimportable.off",
        "setup.provider_configured",
        "setup.indexer_configured",
        "setup.profile_chosen",
    ] {
        assert!(ids.contains(&id.to_owned()), "{id} in {ids:?}");
    }
    let keys: std::collections::HashSet<_> = recs
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(keys.len(), ids.len());

    // Seed a provider far above the default connection count.
    let mut view = get_view().await;
    let mut settings = view["settings"].take();
    settings["providers"] = json!([{
        "id": ItemId::new().to_string(),
        "name": "fast",
        "hostname": "news.example.com",
        "port": 563,
        "tls": true,
        "username": "u",
        "password": "p",
        "max_connections": 100,
        "pipeline_depth": 4,
        "priority": 0,
        "enabled": true,
    }]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");

    // The analyzer now reports the provider and the missing global cap, with the exact
    // changes to apply; secrets stay masked inside them.
    let recs = get_recs().await;
    let ids = rule_ids(&recs);
    assert!(
        ids.contains(&"provider.max_connections.high".to_owned()),
        "{ids:?}"
    );
    // The cap waits until the provider itself is fixed.
    assert!(
        !ids.contains(&"network.max_connections.unset".to_owned()),
        "{ids:?}"
    );
    let rec = recs
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "provider.max_connections.high")
        .unwrap()
        .clone();
    assert_eq!(rec["severity"], "warning");
    assert_eq!(rec["params"]["connections"], json!(100));
    assert_eq!(rec["changes"]["providers"][0]["max_connections"], json!(10));
    assert_eq!(
        rec["changes"]["providers"][0]["password"],
        json!("********")
    );

    // Applying is a deliberate PATCH at the current revision.
    view = get_view().await;
    let revision = view["revision"].as_str().unwrap().to_owned();
    let patch = admin_request(
        "PATCH",
        "/api/v1/settings",
        &json!({ "revision": revision, "changes": rec["changes"] }).to_string(),
    );
    let (code, body) = send(addr, &patch).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let patched: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        patched["settings"]["providers"][0]["max_connections"],
        json!(10)
    );
    assert_ne!(patched["revision"].as_str().unwrap(), revision);

    // The applied rule is gone from the report.
    let recs = get_recs().await;
    assert!(!rule_ids(&recs).contains(&"provider.max_connections.high".to_owned()));

    // A stale revision is refused with 409 and changes nothing.
    let stale = admin_request(
        "PATCH",
        "/api/v1/settings",
        &json!({ "revision": revision, "changes": rec["changes"] }).to_string(),
    );
    let (code, _) = send(addr, &stale).await;
    assert_eq!(code, "HTTP/1.1 409 Conflict");
    assert_eq!(get_view().await["revision"], patched["revision"]);

    // Ignoring a finding is stored; it stays listed, flagged, until it is brought back.
    let ignored_flag = |recs: &Value| -> bool {
        recs.as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "setup.profile_chosen")
            .unwrap()["ignored"]
            .as_bool()
            .unwrap()
    };
    assert!(!ignored_flag(&get_recs().await));
    let key = "setup.profile_chosen";
    let (code, body) = send(
        addr,
        &admin_request(
            "POST",
            "/api/v1/settings/recommendations/ignore",
            &json!({ "key": key, "days": 7 }).to_string(),
        ),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 204 No Content", "{body}");
    assert!(ignored_flag(&get_recs().await));
    let (code, _) = send(
        addr,
        &admin_request(
            "POST",
            "/api/v1/settings/recommendations/unignore",
            &json!({ "key": key }).to_string(),
        ),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 204 No Content");
    assert!(!ignored_flag(&get_recs().await));

    // The severity filter keeps one kind; an unknown value is refused.
    let (code, body) = send(
        addr,
        &admin_request("GET", "/api/v1/settings/recommendations?severity=info", ""),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let infos: Value = serde_json::from_str(&body).unwrap();
    assert_ne!(infos.as_array().unwrap().len(), 0);
    assert!(
        infos
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["severity"] == "info")
    );
    let (code, _) = send(
        addr,
        &admin_request("GET", "/api/v1/settings/recommendations?severity=nope", ""),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request");

    // The spec lists the endpoints.
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/openapi.json", "")).await;
    let spec: Value = serde_json::from_str(&body).unwrap();
    assert!(spec["paths"]["/api/v1/settings/recommendations"]["get"].is_object());
    assert!(spec["paths"]["/api/v1/settings/recommendations/ignore"]["post"].is_object());

    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn support_pack_holds_diagnostics_without_secrets() {
    use std::io::Read as _;

    let (addr, cancel, server, _) = start().await;
    let body = r#"{"note":"sabkey leaked, adminkey too","include_traces":true}"#;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = admin_request("POST", "/api/v1/support-pack", body);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&response[..split]);
    assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
    assert!(head.contains("application/zip"));

    // The pack is streamed, so the body arrives chunked.
    let body = &response[split + 4..];
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_vec()
    };
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&body)).unwrap();
    let mut all = String::new();
    for i in 0..zip.len() {
        zip.by_index(i).unwrap().read_to_string(&mut all).unwrap();
    }
    assert!(!all.contains("sabkey") && !all.contains("adminkey"));
    let mut note = String::new();
    zip.by_name("NOTE.txt")
        .unwrap()
        .read_to_string(&mut note)
        .unwrap();
    assert_eq!(note, "[REDACTED] leaked, [REDACTED] too\n");
    for name in [
        "README.txt",
        "manifest.json",
        "settings.json",
        "system.json",
        "status/queue.json",
        "logs/recent.jsonl",
        "traces/index.json",
        "traces/fuse-ops.json",
        "status/resources.json",
        "status/runtime.json",
        "status/memory.json",
    ] {
        assert!(zip.by_name(name).is_ok(), "{name}");
    }
    let json = |zip: &mut zip::ZipArchive<_>, name: &str| -> Value {
        let mut text = String::new();
        zip.by_name(name)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        serde_json::from_str(&text).unwrap()
    };
    let manifest = json(&mut zip, "manifest.json");
    assert_eq!(manifest["pack_version"], 4);
    assert!(manifest["generated_unix_ms"].as_u64().unwrap() > 0);
    let resources = json(&mut zip, "status/resources.json");
    assert_eq!(resources["sample_every_ms"], 2000);
    assert!(resources["samples"].is_array());
    let runtime = json(&mut zip, "status/runtime.json");
    assert_eq!(runtime["sample_every_ms"], 2000);
    assert!(runtime["samples"].is_array());
    let memory = json(&mut zip, "status/memory.json");
    assert!(memory["notes"].as_str().unwrap().contains("mallinfo2"));
    assert!(memory["subsystems"]["article_budget_capacity_bytes"].is_u64());
    assert!(memory["idle_trims"]["total_runs"].is_u64());
    let ops = json(&mut zip, "traces/fuse-ops.json");
    assert_eq!(ops["min_took_us"], 1000);
    assert!(ops["ops"].is_array());

    let long = format!(r#"{{"note":"{}"}}"#, "a".repeat(10_001));
    let request = admin_request("POST", "/api/v1/support-pack", &long);
    assert_eq!(status(addr, &request).await, "HTTP/1.1 400 Bad Request");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// Decodes a chunked transfer-encoded body.
fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let end = raw.windows(2).position(|w| w == b"\r\n").unwrap();
        let size = usize::from_str_radix(std::str::from_utf8(&raw[..end]).unwrap(), 16).unwrap();
        raw = &raw[end + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
    out
}

/// Refresh commands the fake Sonarr received.
static REFRESHES: AtomicUsize = AtomicUsize::new(0);
/// Webhooks the fake Arrs were asked to save: (path, body).
static HOOKS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
/// The fake Sonarr's queue records, and the removals it was asked for (path and query).
static QUEUE: Mutex<Vec<Value>> = Mutex::new(Vec::new());
static REMOVED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The distinct values of a webhook's `on*` event flags.
fn events(hook: &Value) -> std::collections::BTreeSet<bool> {
    let flags = hook.as_object().unwrap().iter();
    flags
        .filter(|(k, _)| k.starts_with("on"))
        .map(|(_, v)| v.as_bool().unwrap())
        .collect()
}

/// Answers like a Sonarr under `/sonarr` holding two masked SAB clients, and a Chaptarr
/// under `/chaptarr` holding two unmasked ones; `app` is our server.
async fn fake_arr(State(app): State<SocketAddr>, req: Request) -> Json<Value> {
    let sab = |id: i64, field: &str, category: &str, key: &str| {
        json!({
            "id": id, "name": format!("sab {id}"), "enable": true, "implementation": "Sabnzbd",
            "fields": [
                { "name": "host", "value": "127.0.0.1" },
                { "name": "port", "value": app.port() },
                { "name": "useSsl", "value": false },
                { "name": "urlBase", "value": "/sab" },
                { "name": "apiKey", "value": key },
                { "name": field, "value": category },
            ],
        })
    };
    let path = req.uri().path().to_owned();
    Json(match path.as_str() {
        // Sonarr v4: only the v3 API.
        "/sonarr/api" => json!({ "current": "v3", "deprecated": [] }),
        "/sonarr/api/v3/system/status" => json!({ "appName": "Sonarr", "version": "4.0.0" }),
        "/sonarr/api/v3/downloadclient" => json!([
            sab(1, "tvCategory", "TV", "********"),
            sab(2, "tvCategory", "anime", "********"),
            { "id": 3, "name": "torrents", "enable": true, "implementation": "QBittorrent", "fields": [] },
        ]),
        "/sonarr/api/v3/downloadclient/1" => sab(1, "tvCategory", "TV", "********"),
        "/sonarr/api/v3/downloadclient/2" => sab(2, "tvCategory", "anime", "********"),
        "/sonarr/api/v3/downloadclient/test" => {
            let body = axum::body::to_bytes(req.into_body(), usize::MAX)
                .await
                .unwrap();
            let client: Value = serde_json::from_slice(&body).unwrap();
            let fields = client["fields"].as_array().unwrap();
            let base = fields.iter().find(|f| f["name"] == "urlBase").unwrap()["value"]
                .as_str()
                .unwrap()
                .to_owned();
            // Client 1 holds our key; client 2 is another SABnzbd that answers here.
            let key = if client["id"] == 1 { "sabkey" } else { "wrong" };
            reqwest::get(format!(
                "http://{app}{base}/api?mode=get_config&apikey={key}"
            ))
            .await
            .unwrap();
            json!({})
        }
        "/chaptarr/api/v1/system/status" => json!({ "appName": "Chaptarr", "version": "0.9.0" }),
        "/sonarr/api/v3/notification" | "/chaptarr/api/v1/notification"
            if req.method() == axum::http::Method::GET =>
        {
            json!([])
        }
        "/sonarr/api/v3/notification" | "/chaptarr/api/v1/notification" => {
            assert_eq!(req.method(), axum::http::Method::POST);
            assert_eq!(req.uri().query(), Some("forceSave=true"));
            let body = axum::body::to_bytes(req.into_body(), usize::MAX)
                .await
                .unwrap();
            let hook: Value = serde_json::from_slice(&body).unwrap();
            // Any event left on enables it, and the Arr tests an enabled create.
            assert_eq!(events(&hook), [false].into());
            json!({ "id": 9 })
        }
        "/sonarr/api/v3/notification/9" | "/chaptarr/api/v1/notification/9" => {
            assert_eq!(req.method(), axum::http::Method::PUT);
            assert_eq!(req.uri().query(), Some("forceSave=true"));
            let body = axum::body::to_bytes(req.into_body(), usize::MAX)
                .await
                .unwrap();
            let hook: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(hook["id"], 9);
            assert_eq!(events(&hook), [true].into());
            HOOKS.lock().unwrap().push((path.clone(), hook));
            json!({})
        }
        "/sonarr/api/v3/command" => {
            let body = axum::body::to_bytes(req.into_body(), usize::MAX)
                .await
                .unwrap();
            let command: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(command["name"], "RefreshMonitoredDownloads");
            REFRESHES.fetch_add(1, Ordering::SeqCst);
            json!({})
        }
        "/chaptarr/api/v1/downloadclient" => {
            let mut books = sab(1, "ebookCategory", "books", "sabkey");
            books["fields"]
                .as_array_mut()
                .unwrap()
                .push(json!({ "name": "audiobookCategory", "value": "audiobooks" }));
            json!([books, sab(2, "audiobookCategory", "other", "otherkey")])
        }
        "/sonarr/api/v3/queue" => {
            let query = req.uri().query().unwrap_or_default();
            let param = |key: &str| -> usize {
                let found = query.split('&').find_map(|p| p.strip_prefix(key));
                found.unwrap().parse().unwrap()
            };
            let (page, size) = (param("page="), param("pageSize="));
            let (total, records): (usize, Vec<Value>) = {
                let queue = QUEUE.lock().unwrap();
                let page = queue.iter().skip((page - 1) * size).take(size);
                (queue.len(), page.cloned().collect())
            };
            json!({ "totalRecords": total, "records": records })
        }
        "/chaptarr/api/v1/queue" => json!({ "records": [] }),
        removed if removed.starts_with("/sonarr/api/v3/queue/") => {
            assert_eq!(req.method(), axum::http::Method::DELETE);
            let query = req.uri().query().unwrap_or_default();
            REMOVED.lock().unwrap().push(format!("{removed}?{query}"));
            let id: i64 = removed.rsplit('/').next().unwrap().parse().unwrap();
            QUEUE.lock().unwrap().retain(|r| r["id"] != id);
            json!({})
        }
        other => panic!("unexpected call to {other}"),
    })
}

#[tokio::test]
async fn tests_an_arr_connection_before_and_after_saving() {
    let (addr, cancel, server, _) = start().await;
    let arr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let arr = arr_listener.local_addr().unwrap();
    let fake = axum::Router::new().fallback(fake_arr).with_state(addr);
    tokio::spawn(async move { axum::serve(arr_listener, fake).await });
    let test = |body: Value| admin_request("POST", "/api/v1/arr/test", &body.to_string());
    let id = "0192f0a0-0000-7000-8000-000000000001";
    let url = format!("http://{arr}/sonarr");

    let (code, body) = send(
        addr,
        &test(json!({ "name": "", "profile": "sonarr", "url": url, "api_key": "k" })),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["version"],
        "4.0.0"
    );
    let (_, body) = send(
        addr,
        &test(json!({ "name": "x", "profile": "radarr", "url": url, "api_key": "k" })),
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"],
        "it answers as Sonarr, not Radarr"
    );
    let masked =
        json!({ "id": id, "name": "x", "profile": "sonarr", "url": url, "api_key": "********" });
    assert_eq!(
        status(addr, &test(masked.clone())).await,
        "HTTP/1.1 400 Bad Request"
    );

    // Disabled, so discovery leaves it alone.
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["arr_instances"] = json!([
        { "id": id, "name": "x", "profile": "sonarr", "url": url, "api_key": "k", "enabled": false },
    ]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");
    let (_, body) = send(addr, &test(masked)).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["version"],
        "4.0.0"
    );

    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn discovers_which_arr_download_clients_are_this_installation() {
    let (addr, cancel, server, database_url) = start_quick().await;
    let arr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let arr = arr_listener.local_addr().unwrap();
    let fake = axum::Router::new().fallback(fake_arr).with_state(addr);
    tokio::spawn(async move { axum::serve(arr_listener, fake).await });

    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["arr_instances"] = json!([
        { "name": "series", "profile": "sonarr", "url": format!("http://{arr}/sonarr"), "api_key": "k" },
        { "name": "books", "profile": "chaptarr", "url": format!("http://{arr}/chaptarr"), "api_key": "k" },
        { "name": "mislabeled", "profile": "whisparr", "url": format!("http://{arr}/sonarr"), "api_key": "k" },
        { "name": "off", "profile": "radarr", "url": format!("http://{arr}/off"), "api_key": "k", "enabled": false },
    ]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");

    let request = admin_request("GET", "/api/v1/arr/status", "");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let found = loop {
        let (code, body) = send(addr, &request).await;
        assert_eq!(code, "HTTP/1.1 200 OK");
        let found: Value = serde_json::from_str(&body).unwrap();
        let instances = found["instances"].as_array().unwrap();
        if instances.len() == 3
            && instances.iter().all(|i| i["checked_at_ms"].is_i64())
            && instances
                .iter()
                .filter(|i| i["webhook_url"].is_string())
                .count()
                == 2
        {
            break found;
        }
        assert!(std::time::Instant::now() < deadline, "{found}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let clients = |name: &str| -> Vec<(String, String)> {
        let instance = found["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["name"] == name)
            .unwrap();
        instance["clients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                let categories: Vec<&str> = c["categories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c.as_str().unwrap())
                    .collect();
                (
                    categories.join(","),
                    c["binding"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let pairs = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        list.iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    };
    assert_eq!(
        clients("series"),
        pairs(&[("TV", "verified"), ("anime", "unverified")])
    );
    assert_eq!(
        clients("books"),
        pairs(&[("audiobooks,books", "verified"), ("other", "other")])
    );
    assert_eq!(clients("mislabeled"), pairs(&[]));
    let mislabeled = found["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "mislabeled")
        .unwrap();
    assert_eq!(mislabeled["error"], "it answers as Sonarr, not Whisparr");
    let categories: Vec<(String, Value)> = found["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["category"].as_str().unwrap().to_owned(),
                c["media"].clone(),
            )
        })
        .collect();
    assert_eq!(
        categories,
        [
            ("audiobooks".to_owned(), json!(["audio"])),
            ("books".to_owned(), json!(["book"])),
            ("tv".to_owned(), json!(["video"])),
        ]
    );
    assert!(!found.to_string().contains("sabkey"));

    // A job finishing in an owned category (here an invalid NZB, failed at once) tells
    // the owning Arr after the coalescing window.
    let multipart = "--b\r\nContent-Disposition: form-data; name=\"nzbfile\"; filename=\"bad.nzb\"\r\n\r\nnot xml\r\n--b--\r\n";
    let add = format!(
        "POST /api?mode=addfile&cat=tv&apikey=sabkey HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
         Content-Type: multipart/form-data; boundary=b\r\nContent-Length: {}\r\n\r\n{multipart}",
        multipart.len()
    );
    send(addr, &add).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while REFRESHES.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "no refresh sent");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    webhooks(addr, &found, &database_url).await;
    queue_management(addr, &database_url).await;

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// What the rclone RC server and the Arr of
/// [`rclone_forget_finishes_before_the_owning_arr_is_told`] saw.
#[derive(Default)]
struct RcOrder {
    forgets: AtomicUsize,
    /// Answer 401 from now on.
    fail: AtomicBool,
    /// Holds the next forget below `content/` until `release`.
    gate: AtomicBool,
    arrived: tokio::sync::Notify,
    release: tokio::sync::Notify,
    released: AtomicBool,
    /// For each Arr refresh: whether the held forget had been answered.
    told: Mutex<Vec<bool>>,
}

async fn rc_forget(
    State(order): State<Arc<RcOrder>>,
    Json(body): Json<serde_json::Map<String, Value>>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    order.forgets.fetch_add(1, Ordering::SeqCst);
    if order.fail.load(Ordering::SeqCst) {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    let dirs: Vec<Value> = body
        .iter()
        .filter(|(k, _)| k.starts_with("dir"))
        .map(|(_, v)| v.clone())
        .collect();
    let below_content = dirs
        .iter()
        .any(|d| d.as_str().is_some_and(|d| d.starts_with("content/")));
    if below_content && order.gate.swap(false, Ordering::SeqCst) {
        order.arrived.notify_one();
        order.release.notified().await;
        order.released.store(true, Ordering::SeqCst);
    }
    Json(json!({ "forgotten": dirs })).into_response()
}

/// A Sonarr whose one SAB client holds our key and owns `tv`.
async fn rc_arr(
    State((app, order)): State<(SocketAddr, Arc<RcOrder>)>,
    req: Request,
) -> Json<Value> {
    Json(match req.uri().path() {
        "/s/api" => json!({ "current": "v3", "deprecated": [] }),
        "/s/api/v3/system/status" => json!({ "appName": "Sonarr", "version": "4.0.0" }),
        "/s/api/v3/downloadclient" => json!([{
            "id": 1, "name": "sab", "enable": true, "implementation": "Sabnzbd",
            "fields": [
                { "name": "host", "value": "127.0.0.1" },
                { "name": "port", "value": app.port() },
                { "name": "useSsl", "value": false },
                { "name": "urlBase", "value": "/sab" },
                { "name": "apiKey", "value": "sabkey" },
                { "name": "tvCategory", "value": "tv" },
            ],
        }]),
        "/s/api/v3/notification" if req.method() == axum::http::Method::GET => json!([]),
        "/s/api/v3/notification" => json!({ "id": 9 }),
        "/s/api/v3/queue" => json!({ "records": [] }),
        "/s/api/v3/command" => {
            let released = order.released.load(Ordering::SeqCst);
            order.told.lock().unwrap().push(released);
            json!({})
        }
        _ => json!({}),
    })
}

/// A one-file NZB of a small MKV, with the articles that hold it.
fn clip_nzb(prefix: &str) -> (Vec<infinidysk_testkit::Article>, String) {
    use std::fmt::Write as _;

    let mut clip = vec![7u8; 4000];
    clip[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    let articles = infinidysk_testkit::post(prefix, "Clip.mkv", &clip, 1000);
    let mut segments = String::new();
    for (number, article) in articles.iter().enumerate() {
        let (number, id) = (number + 1, &article.message_id);
        write!(
            segments,
            "<segment bytes=\"1021\" number=\"{number}\">{id}</segment>"
        )
        .unwrap();
    }
    let nzb = format!(
        "<?xml version=\"1.0\"?><nzb><file poster=\"p\" date=\"0\" subject=\"Clip.mkv\">\
         <groups><group>a.b</group></groups><segments>{segments}</segments></file></nzb>"
    );
    (articles, nzb)
}

#[tokio::test]
async fn rclone_forget_finishes_before_the_owning_arr_is_told() {
    let (mut articles, first) = clip_nzb("first");
    let (more, second) = clip_nzb("second");
    articles.extend(more);
    let provider = infinidysk_testkit::LoopbackServer::start(articles)
        .await
        .unwrap();
    let order = Arc::new(RcOrder::default());
    let rc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rc = rc_listener.local_addr().unwrap();
    let recorder = axum::Router::new()
        .route("/rc/vfs/forget", axum::routing::post(rc_forget))
        .with_state(Arc::clone(&order));
    tokio::spawn(async move { axum::serve(rc_listener, recorder).await });
    let (addr, cancel, server, _) = start_quick_with([
        ("INFINIDYSK__RCLONE_RC__ENABLED", "true".to_owned()),
        ("INFINIDYSK__RCLONE_RC__URL", format!("http://{rc}/rc")),
    ])
    .await;
    let arr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let arr = arr_listener.local_addr().unwrap();
    let fake = axum::Router::new()
        .fallback(rc_arr)
        .with_state((addr, Arc::clone(&order)));
    tokio::spawn(async move { axum::serve(arr_listener, fake).await });

    let wait = |what: &'static str, done: Box<dyn Fn() -> bool + Send>| async move {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    // Startup forgets every root once, whatever changed while we were down.
    wait("startup forget", {
        let order = Arc::clone(&order);
        Box::new(move || order.forgets.load(Ordering::SeqCst) > 0)
    })
    .await;

    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["arr_instances"] = json!([
        { "name": "series", "profile": "sonarr", "url": format!("http://{arr}/s"), "api_key": "k" },
    ]);
    settings["providers"] = json!([{
        "hostname": "127.0.0.1", "port": provider.addr().port(), "tls": false,
    }]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");
    let request = admin_request("GET", "/api/v1/arr/status", "");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (_, body) = send(addr, &request).await;
        let found: Value = serde_json::from_str(&body).unwrap();
        if found["categories"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["category"] == "tv"))
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{found}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let add = |name: &str, nzb: &str| {
        let multipart = format!(
            "--b\r\nContent-Disposition: form-data; name=\"nzbfile\"; filename=\"{name}.nzb\"\r\n\r\n{nzb}\r\n--b--\r\n"
        );
        format!(
            "POST /api?mode=addfile&cat=tv&apikey=sabkey HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
             Content-Type: multipart/form-data; boundary=b\r\nContent-Length: {}\r\n\r\n{multipart}",
            multipart.len()
        )
    };

    // The forget for a finished job's files is answered before its Arr hears of it.
    order.gate.store(true, Ordering::SeqCst);
    send(addr, &add("first", &first)).await;
    tokio::time::timeout(Duration::from_secs(20), order.arrived.notified())
        .await
        .expect("the Arr-bound forget arrives");
    assert!(order.told.lock().unwrap().is_empty(), "Arr told too early");
    order.release.notify_one();
    wait("first refresh", {
        let order = Arc::clone(&order);
        Box::new(move || !order.told.lock().unwrap().is_empty())
    })
    .await;
    assert_eq!(*order.told.lock().unwrap(), [true]);

    // A job that made no files changes no listing, so nothing is forgotten for it.
    let before = order.forgets.load(Ordering::SeqCst);
    send(addr, &add("bad", "not xml")).await;
    wait("refused refresh", {
        let order = Arc::clone(&order);
        Box::new(move || order.told.lock().unwrap().len() == 2)
    })
    .await;
    assert_eq!(order.forgets.load(Ordering::SeqCst), before);

    // A failed forget never holds the Arr back.
    order.fail.store(true, Ordering::SeqCst);
    send(addr, &add("second", &second)).await;
    wait("second refresh", {
        let order = Arc::clone(&order);
        Box::new(move || order.told.lock().unwrap().len() == 3)
    })
    .await;
    assert!(order.forgets.load(Ordering::SeqCst) > before);

    // The next Arr refresh first retries the missed forget, also with no listing change.
    order.fail.store(false, Ordering::SeqCst);
    let before = order.forgets.load(Ordering::SeqCst);
    send(addr, &add("bad again", "still not xml")).await;
    wait("recovering refresh", {
        let order = Arc::clone(&order);
        Box::new(move || order.told.lock().unwrap().len() == 4)
    })
    .await;
    assert!(order.forgets.load(Ordering::SeqCst) > before);

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// Downloads stuck in an Arr queue for a known reason are removed; others are shown.
async fn queue_management(addr: SocketAddr, database_url: &str) {
    let db = infinidysk_db::Db::connect(database_url).await.unwrap();
    let (sample, unknown, single, pack) = (JobId::new(), JobId::new(), JobId::new(), JobId::new());
    for job in [sample, unknown, single, pack] {
        let history = HistoryEntry {
            id: job,
            created_at: 1,
            file_name: "job.nzb".to_owned(),
            job_name: "job".to_owned(),
            category: "tv".to_owned(),
            status: JobStatus::Completed,
            total_bytes: 1,
            download_seconds: 1,
            fail_message: None,
            download_dir: None,
            nzb_blob: None,
            storage: None,
            indexer_name: None,
            external_id: None,
        };
        db.add_history(&history, &[], &[]).await.unwrap();
    }
    db.close().await;
    let record = |id: i64, job: JobId, client: &str, message: &str| {
        json!({
            "id": id, "title": "release", "downloadId": job.to_string(), "downloadClient": client,
            "status": "completed", "trackedDownloadState": "importBlocked", "episodeId": id,
            "statusMessages": [{ "title": "e.mkv", "messages": [message] }],
        })
    };
    *QUEUE.lock().unwrap() = vec![
        record(7, sample, "sab 1", "Sample"),
        record(8, unknown, "sab 1", "Unknown Series"),
        // A second episode of the same pack repeats the message; it is shown once.
        record(10, unknown, "sab 1", "Unknown Series"),
        // Not our verified client, so left alone.
        record(9, sample, "sab 2", "Sample"),
    ];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    while REMOVED.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < deadline, "nothing removed");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        *REMOVED.lock().unwrap(),
        ["/sonarr/api/v3/queue/7?removeFromClient=true&blocklist=true&skipRedownload=false"]
    );
    let issues = series_queue_issues(addr, deadline, |issues| *issues != json!([])).await;
    assert_eq!(
        issues,
        json!([{ "kind": "download", "title": "release", "messages": ["Unknown Series"] }])
    );

    // A queue longer than one poll reads shows as read in part until a poll reads all of
    // it. Meanwhile a download whose entries are all in view is still settled, and one
    // split at the end of the read is shown if it needs the user but otherwise waits.
    let other = |id: i64| {
        json!({
            "id": id, "title": "other", "downloadId": format!("other {id}"),
            "downloadClient": "sab 2", "status": "downloading",
            "trackedDownloadState": "downloading", "statusMessages": [],
        })
    };
    *QUEUE.lock().unwrap() = std::iter::once(record(20, single, "sab 1", "Sample"))
        .chain((100..10_098).map(other))
        .chain((30..33).map(|id| record(id, pack, "sab 1", "Sample")))
        .collect();
    let removed = |id: i64| {
        format!(
            "/sonarr/api/v3/queue/{id}?removeFromClient=true&blocklist=true&skipRedownload=false"
        )
    };
    // Each step waits for up to two polls of 50 pages each, 0.5 s apart (the 45 s keeps
    // the slack of a loaded CI machine).
    let step = || std::time::Instant::now() + std::time::Duration::from_secs(45);
    // The first poll removes the single download and reads one entry of the pack; the next
    // reads two entries of the pack and reports the 10,001 left.
    let partial = |total: usize| json!({ "kind": "partial_queue", "read": 10_000, "total": total });
    series_queue_issues(addr, step(), |issues| *issues == json!([partial(10_001)])).await;
    assert_eq!(*REMOVED.lock().unwrap(), [removed(7), removed(20)]);

    // A download split at the end that needs the user is shown.
    QUEUE.lock().unwrap().splice(
        9_998..9_998,
        (40..42).map(|id| record(id, unknown, "sab 1", "Unknown Series")),
    );
    let user = json!({ "kind": "download", "title": "release", "messages": ["Unknown Series"] });
    series_queue_issues(addr, step(), |issues| {
        *issues == json!([user, partial(10_003)])
    })
    .await;
    assert_eq!(*REMOVED.lock().unwrap(), [removed(7), removed(20)]);

    QUEUE.lock().unwrap().retain(|r| r["title"] != "other");
    let deadline = step();
    while !REMOVED.lock().unwrap().contains(&removed(30)) {
        assert!(
            std::time::Instant::now() < deadline,
            "the whole pack was not settled"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    series_queue_issues(addr, deadline, |issues| *issues == json!([user])).await;

    // A download the Arr will never import by itself is left alone while
    // `arr.remove_unimportable` is off, and shown to the user instead.
    let never = JobId::new();
    let db = infinidysk_db::Db::connect(database_url).await.unwrap();
    db.add_history(
        &HistoryEntry {
            id: never,
            created_at: 1,
            file_name: "job.nzb".to_owned(),
            job_name: "job".to_owned(),
            category: "tv".to_owned(),
            status: JobStatus::Completed,
            total_bytes: 1,
            download_seconds: 1,
            fail_message: None,
            download_dir: None,
            nzb_blob: None,
            storage: None,
            indexer_name: None,
            external_id: None,
        },
        &[],
        &[],
    )
    .await
    .unwrap();
    db.close().await;
    let never_message = "Found matching series via grab history, but release was matched to \
                        series by ID. Automatic import is not possible.";
    *QUEUE.lock().unwrap() = vec![record(50, never, "sab 1", never_message)];
    let shown = json!({ "kind": "download", "title": "release", "messages": [never_message] });
    series_queue_issues(addr, step(), |issues| *issues == json!([shown])).await;
    assert!(!REMOVED.lock().unwrap().contains(&removed(50)));

    // The manual action clears it whether the setting is on or not, and removes only: no
    // blocklist and no search.
    let (code, body) = send(
        addr,
        &admin_request(
            "POST",
            "/api/v1/arr/queue/remove-unimportable",
            &json!({ "instance": series_instance(addr).await }).to_string(),
        ),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["removed"], 1);
    assert_eq!(
        *REMOVED.lock().unwrap(),
        [removed(7), removed(20), removed(30), take_only(50)]
    );

    // With `arr.remove_unimportable` on, the next poll removes such a download itself.
    {
        let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
        let found: Value = serde_json::from_str(&body).unwrap();
        let change = json!({
            "revision": found["revision"],
            "changes": { "arr": { "remove_unimportable": true } },
        });
        let patch = admin_request("PATCH", "/api/v1/settings", &change.to_string());
        assert_eq!(status(addr, &patch).await, "HTTP/1.1 200 OK");
    }
    let automatic = JobId::new();
    let db = infinidysk_db::Db::connect(database_url).await.unwrap();
    db.add_history(
        &HistoryEntry {
            id: automatic,
            created_at: 1,
            file_name: "job.nzb".to_owned(),
            job_name: "job".to_owned(),
            category: "tv".to_owned(),
            status: JobStatus::Completed,
            total_bytes: 1,
            download_seconds: 1,
            fail_message: None,
            download_dir: None,
            nzb_blob: None,
            storage: None,
            indexer_name: None,
            external_id: None,
        },
        &[],
        &[],
    )
    .await
    .unwrap();
    db.close().await;
    *QUEUE.lock().unwrap() = vec![record(51, automatic, "sab 1", never_message)];
    let deadline = step();
    while !REMOVED.lock().unwrap().contains(&take_only(51)) {
        assert!(
            std::time::Instant::now() < deadline,
            "the unimportable download was not removed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    series_queue_issues(addr, deadline, |issues| *issues == json!([])).await;
}

/// The removals of the fake Sonarr that take the download from the client only, leaving
/// the release unblocklisted and unsearched.
fn take_only(id: i64) -> String {
    format!("/sonarr/api/v3/queue/{id}?removeFromClient=true&blocklist=false&skipRedownload=true")
}

/// The id of the Arr named `series`, as its status reports it.
async fn series_instance(addr: SocketAddr) -> String {
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/arr/status", "")).await;
    let found: Value = serde_json::from_str(&body).unwrap();
    found["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "series")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The `queue_issues` of the Arr named `series` once `done` accepts them.
async fn series_queue_issues(
    addr: SocketAddr,
    deadline: std::time::Instant,
    done: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let (_, body) = send(addr, &admin_request("GET", "/api/v1/arr/status", "")).await;
        let found: Value = serde_json::from_str(&body).unwrap();
        let series = found["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["name"] == "series")
            .unwrap()
            .clone();
        if done(&series["queue_issues"]) {
            break series["queue_issues"].clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "queue issues stayed {}",
            series["queue_issues"]
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Our webhook is on each Arr using us, and its deliveries track which items it owns.
async fn webhooks(addr: SocketAddr, found: &Value, database_url: &str) {
    let series = found["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "series")
        .unwrap();
    let id = series["id"].as_str().unwrap();
    assert_eq!(
        series["webhook_url"],
        format!(
            "http://127.0.0.1:{}/sab/api/v1/arr/{id}/webhook",
            addr.port()
        )
    );
    let hooks = HOOKS.lock().unwrap().clone();
    let paths: Vec<&str> = hooks.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths.len(), 2, "{paths:?}");
    let (_, hook) = hooks
        .iter()
        .find(|(p, _)| p.starts_with("/sonarr"))
        .unwrap();
    assert!(hook["name"].as_str().unwrap().starts_with("infinidysk-"));
    assert_eq!(
        hook["fields"][3],
        json!({ "name": "password", "value": "sabkey" })
    );

    // A finished job holding one file, written beside the running server.
    let db = infinidysk_db::Db::connect(database_url).await.unwrap();
    let tv = db.item_by_path("/content/tv").await.unwrap().unwrap();
    let dir = Item::child(&tv, "job", ItemKind::Directory).unwrap();
    let file = Item::child(&dir, "e.mkv", ItemKind::NzbFile).unwrap();
    let job = JobId::new();
    let history = HistoryEntry {
        id: job,
        created_at: 1,
        file_name: "job.nzb".to_owned(),
        job_name: "job".to_owned(),
        category: "tv".to_owned(),
        status: JobStatus::Completed,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(&history, &[dir, file.clone()], &[])
        .await
        .unwrap();

    let deliver_to = |base: &str, auth: &str, body: Value| {
        let body = body.to_string();
        format!(
            "POST {base}/api/v1/arr/{id}/webhook HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
             Authorization: Basic {auth}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let deliver = |auth: &str, body: Value| deliver_to("", auth, body);
    // infinidysk:sabkey, infinidysk:wrong
    let (ok, wrong) = ("aW5maW5pZHlzazpzYWJrZXk=", "aW5maW5pZHlzazp3cm9uZw==");
    let test = json!({ "eventType": "Test" });
    // An Arr whose client has the URL base `/sabnzbd` sends below it.
    for base in ["", "/sabnzbd"] {
        assert_eq!(
            status(addr, &deliver_to(base, wrong, test.clone())).await,
            "HTTP/1.1 401 Unauthorized"
        );
        assert_eq!(
            status(addr, &deliver_to(base, ok, test.clone())).await,
            "HTTP/1.1 200 OK"
        );
    }
    let imported = json!({
        "eventType": "Download", "downloadId": job.to_string(),
        "episodeFile": { "id": 9, "path": "/lib/S/e.mkv", "sourcePath": "/mnt/tv/job/e.mkv" },
    });
    assert_eq!(
        status(addr, &deliver(ok, imported)).await,
        "HTTP/1.1 200 OK"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while db.owner_instances(file.id).await.unwrap().is_empty() {
        assert!(std::time::Instant::now() < deadline, "owner not recorded");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Reassigning an episode in place (manualOverride) keeps the item and clears the old
    // file id; a rename under the new id moves the path. A manual delete under that id takes
    // the item once a lookup gave its owner the id: a path alone can be another file's.
    let overridden = json!({
        "eventType": "EpisodeFileDelete", "deleteReason": "manualOverride",
        "episodeFile": { "id": 9, "path": "/lib/S/e.mkv" },
    });
    assert_eq!(
        status(addr, &deliver(ok, overridden)).await,
        "HTTP/1.1 200 OK"
    );
    let series_id = uuid::Uuid::parse_str(id).unwrap();
    while db.owner_file(series_id, file.id).await.unwrap().is_some() {
        assert!(std::time::Instant::now() < deadline, "file id not cleared");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        db.item(file.id).await.unwrap().is_some(),
        "manualOverride must keep the item"
    );
    let renamed = json!({
        "eventType": "Rename",
        "renamedEpisodeFiles": [{
            "id": 12, "path": "/lib/S/e1-e2.mkv", "previousPath": "/lib/S/e.mkv",
        }],
    });
    assert_eq!(status(addr, &deliver(ok, renamed)).await, "HTTP/1.1 200 OK");
    while db.owners(series_id).await.unwrap()[0].path != "/lib/S/e1-e2.mkv" {
        assert!(std::time::Instant::now() < deadline, "rename did not move");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        db.owner_file(series_id, file.id).await.unwrap(),
        None,
        "a rename gives a cleared owner no id without checking the import history"
    );
    let owner = db.owners(series_id).await.unwrap().remove(0);
    assert!(db.refile_owner(series_id, &owner, 12).await.unwrap());
    let deleted = json!({
        "eventType": "EpisodeFileDelete", "deleteReason": "manual",
        "episodeFile": { "id": 12, "path": "/lib/S/e1-e2.mkv" },
    });
    assert_eq!(status(addr, &deliver(ok, deleted)).await, "HTTP/1.1 200 OK");
    while db.item(file.id).await.unwrap().is_some() {
        assert!(std::time::Instant::now() < deadline, "item not deleted");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // A STRM handed off for a video maps back to it by stem.
    let dir = Item::child(&tv, "job2", ItemKind::Directory).unwrap();
    let file = Item::child(&dir, "f.mkv", ItemKind::NzbFile).unwrap();
    let job = JobId::new();
    let history = HistoryEntry {
        id: job,
        job_name: "job2".to_owned(),
        download_dir: Some(dir.id),
        storage: Some("/strm/tv/job2".to_owned()),
        ..history
    };
    db.add_history(&history, &[dir, file.clone()], &[])
        .await
        .unwrap();
    let imported = json!({
        "eventType": "Download", "downloadId": job.to_string(),
        "episodeFile": { "id": 10, "path": "/lib/S/f.strm", "sourcePath": "/data/tv/job2/f.strm" },
    });
    assert_eq!(
        status(addr, &deliver(ok, imported)).await,
        "HTTP/1.1 200 OK"
    );
    while db.owner_instances(file.id).await.unwrap().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "STRM owner not recorded"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    db.close().await;
}

/// A multipart `POST /api/v1/nzb/inspect` of `fields` (name, file name, value).
fn inspect_request(key: &str, fields: &[(&str, Option<&str>, &str)]) -> String {
    use std::fmt::Write as _;

    let mut form = String::new();
    for (name, file, value) in fields {
        let file = file.map_or_else(String::new, |f| format!("; filename=\"{f}\""));
        write!(
            form,
            "--b\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n{value}\r\n"
        )
        .unwrap();
    }
    form.push_str("--b--\r\n");
    format!(
        "POST /api/v1/nzb/inspect HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{key}\
         Content-Type: multipart/form-data; boundary=b\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    )
}

const ADMIN_KEY: &str = "X-Api-Key: adminkey\r\n";

#[tokio::test]
async fn nzb_inspection_needs_the_admin_key_and_a_valid_nzb() {
    let (addr, cancel, server, _) = start().await;
    let nzb = [("nzb", Some("job.nzb"), NZB)];
    assert_eq!(
        status(addr, &inspect_request("", &nzb)).await,
        "HTTP/1.1 401 Unauthorized"
    );
    for request in [
        admin_request("POST", "/api/v1/nzb/inspect", "{}"),
        inspect_request(ADMIN_KEY, &[("name", None, "job.nzb")]),
        inspect_request(ADMIN_KEY, &[("nzb", Some("job.nzb"), "<nzb/>")]),
    ] {
        assert_eq!(status(addr, &request).await, "HTTP/1.1 400 Bad Request");
    }

    let spec = "GET /api/v1/openapi.json HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    let (_, body) = send(addr, spec).await;
    let spec: Value = serde_json::from_str(&body).unwrap();
    let operation = &spec["paths"]["/api/v1/nzb/inspect"]["post"];
    assert_eq!(
        operation["requestBody"]["content"]["multipart/form-data"]["schema"]["$ref"],
        "#/components/schemas/InspectUpload"
    );
    assert_eq!(
        spec["components"]["schemas"]["InspectUpload"]["required"],
        json!(["nzb"])
    );
    assert_eq!(
        operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/NzbInspection"
    );
    assert!(operation["responses"]["409"].is_object());
    for name in [
        "InspectedFile",
        "InspectedArchive",
        "InspectDiagnostics",
        "InspectStages",
    ] {
        let schema = &spec["components"]["schemas"][name];
        let required = schema["required"].as_array().unwrap();
        for field in schema["properties"].as_object().unwrap().keys() {
            assert!(
                required.iter().any(|value| value == field),
                "{name}.{field} must be required even when nullable"
            );
        }
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_nzb_inspection_reports_files_stores_nothing_and_runs_one_at_a_time() {
    use std::fmt::Write as _;

    use infinidysk_testkit::{LoopbackServer, post};

    let mut clip = vec![7u8; 4000];
    clip[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    let articles = post("c", "Clip.mkv", &clip, 1000);
    let first_id = articles[0].message_id.clone();
    let mut segments = String::new();
    for (number, article) in articles.iter().enumerate() {
        let (number, id) = (number + 1, &article.message_id);
        write!(
            segments,
            "<segment bytes=\"1021\" number=\"{number}\">{id}</segment>"
        )
        .unwrap();
    }
    let nzb = format!(
        "<?xml version=\"1.0\"?><nzb><file poster=\"p\" date=\"0\" subject=\"Clip.mkv\">\
         <groups><group>a.b</group></groups><segments>{segments}</segments></file></nzb>"
    );
    let provider = LoopbackServer::start(articles).await.unwrap();
    let (addr, cancel, server, _) = start().await;
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["providers"] = json!([{
        "hostname": "127.0.0.1", "port": provider.addr().port(), "tls": false,
    }]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");

    let request = inspect_request(ADMIN_KEY, &[("nzb", Some("job.nzb"), &nzb)]);
    let (code, body) = send(addr, &request).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["manifest_complete"], true);
    assert_eq!(
        report["files"],
        json!([{
            "raw_path": "Clip.mkv", "planned_name": "job.mkv", "size_bytes": 4000,
            "media_extension": "mkv", "name_source": "subject",
            "archive_set_id": null, "nesting_depth": 0,
        }])
    );
    assert_eq!(report["archives"], json!([]));
    let diagnostics = &report["diagnostics"];
    assert_eq!(diagnostics["failure"], Value::Null);
    assert_eq!(diagnostics["warnings"], json!([]));
    assert_eq!(diagnostics["missing_first_segments"], json!([]));
    assert_eq!(diagnostics["article_requests"], 2);
    assert_eq!(diagnostics["inner_nzbs"], 0);
    assert!(diagnostics["stages"]["archives_ms"].is_u64());

    // The slot is free again, and `name` gives the release name.
    let named = inspect_request(
        ADMIN_KEY,
        &[
            ("name", None, "Readable Release.nzb"),
            ("nzb", Some("job.nzb"), &nzb),
        ],
    );
    let (code, body) = send(addr, &named).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["files"][0]["planned_name"],
        "Readable Release.mkv"
    );

    let (arrived, release) = provider.hold_article(&first_id);
    let first = tokio::spawn({
        let request = request.clone();
        async move { send(addr, &request).await }
    });
    tokio::time::timeout(Duration::from_secs(10), arrived)
        .await
        .expect("the first inspection reached the provider")
        .unwrap();
    let (code, body) = tokio::time::timeout(Duration::from_secs(10), send(addr, &request))
        .await
        .expect("the second request is refused while the provider is held");
    assert_eq!(code, "HTTP/1.1 409 Conflict");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"],
        "an inspection is already running"
    );

    release.send(()).unwrap();
    let (code, body) = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    assert_eq!(status(addr, &named).await, "HTTP/1.1 200 OK");

    let (arrived, release) = provider.hold_article(&first_id);
    let first = tokio::spawn(async move { send(addr, &request).await });
    tokio::time::timeout(Duration::from_secs(10), arrived)
        .await
        .expect("the next inspection reached the provider")
        .unwrap();

    // The provider stays held while the disconnected request must free its slot.
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    let invalid = inspect_request(ADMIN_KEY, &[("nzb", Some("job.nzb"), "<nzb/>")]);
    tokio::time::timeout(Duration::from_secs(10), async {
        while status(addr, &invalid).await == "HTTP/1.1 409 Conflict" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the slot came free");
    assert_eq!(status(addr, &invalid).await, "HTTP/1.1 400 Bad Request");
    release.send(()).unwrap();

    for path in ["/api/v1/queue", "/api/v1/history"] {
        let (_, body) = send(addr, &admin_request("GET", path, "")).await;
        assert_eq!(body, "[]", "{path}");
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_admin_api_shows_forwarded_jobs_and_the_deletes_sabnzbd_still_owes() {
    let (addr, cancel, server, database_url) = start().await;
    // The server migrates the database in the background: wait until it answers.
    send(addr, &admin_request("GET", "/api/v1/queue", "")).await;
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let job = infinidysk_db::QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "job.nzb".to_owned(),
        job_name: "job".to_owned(),
        category: "tv".to_owned(),
        priority: 0,
        post_processing: 3,
        nzb_blob: infinidysk_core::BlobId::new(),
        nzb_size: 3,
        total_bytes: 1000,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&job, b"nzb").await.unwrap();
    assert!(db.start_forward(job.id, "solid archive", 7).await.unwrap());
    assert!(db.forward_sent(job.id, "nzo_ext", 8).await.unwrap());
    db.forward_progress(job.id, "Downloading", Some(400))
        .await
        .unwrap();
    db.owe_forward_delete("nzo_old", infinidysk_db::DeleteTarget::History, false, 9)
        .await
        .unwrap();

    let (code, body) = send(addr, &admin_request("GET", "/api/v1/queue", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let queue: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(queue[0]["status"], "forwarded");
    assert_eq!(queue[0]["forward"]["phase"], "sent");
    assert_eq!(queue[0]["forward"]["reason"], "solid archive");
    assert_eq!(queue[0]["forward"]["external_status"], "Downloading");
    assert_eq!(queue[0]["forward"]["progress_permille"], 400);

    let (code, body) = send(
        addr,
        &admin_request("GET", "/api/v1/queue/forward-deletes", ""),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let owed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(owed[0]["external_id"], "nzo_old");
    assert_eq!(owed[0]["target"], "history");
    assert_eq!(owed[0]["del_files"], false);

    // History marks what the external SABnzbd downloaded, with its folder.
    let entry = HistoryEntry {
        id: job.id,
        created_at: 10,
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        category: job.category.clone(),
        status: JobStatus::Completed,
        total_bytes: 1000,
        download_seconds: 1,
        fail_message: None,
        download_dir: None,
        nzb_blob: Some(job.nzb_blob),
        storage: Some("/mnt/sab/job".to_owned()),
        indexer_name: None,
        external_id: Some("nzo_ext".to_owned()),
    };
    assert!(db.finish_job(&entry, &[], &[], &[], &[]).await.unwrap());
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/history", "")).await;
    let history: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(history[0]["forwarded"], true);
    assert_eq!(history[0]["storage"], "/mnt/sab/job");

    // Forgetting the entry in the admin API owes a delete without files.
    let (code, _) = send(
        addr,
        &admin_request("DELETE", &format!("/api/v1/history/{}", job.id), ""),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 204 No Content");
    let owed = db.forward_deletes().await.unwrap();
    let ext = owed.iter().find(|d| d.external_id == "nzo_ext").unwrap();
    assert!(!ext.del_files);

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A multipart `POST /api/v1/nzb/preview` of `fields` (name, file name, value), with `query`
/// (such as `?probe=1`) appended to the path.
fn preview_request(key: &str, query: &str, fields: &[(&str, Option<&str>, &str)]) -> String {
    use std::fmt::Write as _;

    let mut form = String::new();
    for (name, file, value) in fields {
        let file = file.map_or_else(String::new, |f| format!("; filename=\"{f}\""));
        write!(
            form,
            "--b\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n{value}\r\n"
        )
        .unwrap();
    }
    form.push_str("--b--\r\n");
    format!(
        "POST /api/v1/nzb/preview{query} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
         {key}Content-Type: multipart/form-data; boundary=b\r\n\
         Content-Length: {}\r\n\r\n{form}",
        form.len()
    )
}

/// The NZB of one release whose single file `name` is posted as `articles`.
fn nzb_release(name: &str, articles: &[infinidysk_testkit::Article]) -> String {
    use std::fmt::Write as _;

    let mut segments = String::new();
    for (number, article) in articles.iter().enumerate() {
        write!(
            segments,
            "<segment bytes=\"1021\" number=\"{}\">{}</segment>",
            number + 1,
            article.message_id
        )
        .unwrap();
    }
    format!(
        "<?xml version=\"1.0\"?><nzb><file poster=\"p\" date=\"0\" subject=\"{name}\">\
         <groups><group>a.b</group></groups><segments>{segments}</segments></file></nzb>"
    )
}

/// Sets `providers` to a loopback server through the admin API.
async fn use_provider(addr: SocketAddr, provider: &infinidysk_testkit::LoopbackServer) {
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["providers"] = json!([{
        "hostname": "127.0.0.1", "port": provider.addr().port(), "tls": false,
    }]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");
}

/// A temporary directory removed on drop, also when an assertion fails first.
struct TempHome(std::path::PathBuf);

impl TempHome {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("infinidysk-{tag}-{}", ItemId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Flagged altmount read compatibility works end to end through the full HTTP router:
/// off answers 404; on serves `/api/files/stream`, the old `WebDAV` paths and the preserved
/// `/.ids` links, survives a live settings save and flushes the usage counters at shutdown.
#[tokio::test]
async fn altmount_flagged_read_paths_and_strm_play_and_persist_usage_at_shutdown() {
    use std::fmt::Write as _;

    use base64::Engine as _;
    use infinidysk::upgrade::{
        ALTMOUNT_PATHS_KEY, ALTMOUNT_STRM_KEY, ALTMOUNT_STRM_VERSION, AltmountPaths, AltmountStrm,
    };
    use infinidysk_core::{BlobId, FileMeta, NzbFile, Segment, Segments, blob};
    use infinidysk_db::HealthStatus;
    use infinidysk_testkit::{Corpus, LoopbackServer, post};
    use sha2::{Digest as _, Sha256};

    const ARTICLE: usize = 4096;
    let sha256_hex = |s: &str| {
        let mut h = String::with_capacity(64);
        for b in Sha256::digest(s.as_bytes()) {
            let _ = write!(h, "{b:02x}");
        }
        h
    };

    let data = Corpus::generate(1025, 2, ARTICLE).data;
    let articles = post("am", "1.mkv", &data, ARTICLE);
    let nntp = LoopbackServer::start(articles.clone()).await.unwrap();

    // A fresh install has no altmount state: the STRM route is off.
    let fresh_home = TempHome::new("am-fresh");
    let (addr, cancel, server, _) =
        launch_at(fresh_home.0.join("app.sqlite"), None, [], false).await;
    let (code, _) = send(
        addr,
        "GET /api/files/stream?path=/tv/1/1.mkv&download_key=abc HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(code, "HTTP/1.1 404 Not Found");
    cancel.cancel();
    server.await.unwrap().unwrap();

    // A migrated install: one file, its old path, and both compatibility rows.
    let migrated_home = TempHome::new("am-migrated");
    let db_path = migrated_home.0.join("app.sqlite");
    let db = Db::connect(&format!("sqlite:{}", db_path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let rel = Item::child(&tv, "1", ItemKind::Directory).unwrap();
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
            sizes_trusted: true,
            ..Segments::default()
        },
        proof: None,
    });
    let blob_id = BlobId::new();
    let meta_bytes = blob::encode_meta(&meta).unwrap();
    let mut media = Item::child(&rel, "1.mkv", ItemKind::NzbFile).unwrap();
    let preserved: ItemId = "0190a6f2-0c3e-7d4b-8a1f-abcdef012345".parse().unwrap();
    media.id = preserved;
    media.size = Some(meta.size());
    media.meta_blob = Some(blob_id);

    let download_key = sha256_hex("altmount-secret");
    let paths_flag = serde_json::to_string(&AltmountPaths {
        mount_dir: "/mnt/altmount".to_owned(),
        uses: 0,
        last_used_ms: None,
    })
    .unwrap();
    let strm_flag = serde_json::to_string(&AltmountStrm {
        version: ALTMOUNT_STRM_VERSION,
        origin: "http://altmount:8080".to_owned(),
        decypharr_export: None,
        key_hashes: vec![sha256_hex(&download_key)],
        uses: 0,
        last_used_ms: None,
    })
    .unwrap();
    db.import_items_with_legacy_paths(
        &[
            (tv, HealthStatus::default()),
            (rel, HealthStatus::default()),
            (media, HealthStatus::default()),
        ],
        &[(blob_id, meta_bytes.as_slice())],
        &[("tv/1/1.mkv".to_owned(), preserved)],
    )
    .await
    .unwrap();
    db.write_config(
        &[
            (ALTMOUNT_PATHS_KEY, &paths_flag),
            (ALTMOUNT_STRM_KEY, &strm_flag),
        ],
        &[],
    )
    .await
    .unwrap();
    db.close().await;

    let (addr, cancel, server, database_url) = launch_at(db_path, None, [], false).await;
    use_provider(addr, &nntp).await;

    // 1. The STRM URL plays; a wrong key is refused.
    let (head, _) = exchange(
        addr,
        "GET /api/files/stream?path=/tv/1/1.mkv&download_key=wrong HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(head.starts_with("http/1.1 401 "), "{head}");
    let (head, body) = exchange(
        addr,
        &format!(
            "GET /api/files/stream?path=/tv/1/1.mkv&download_key={download_key} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    assert_eq!(body, data);

    // 2. A further live settings save keeps the STRM access.
    let (code, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let rev = serde_json::from_str::<Value>(&body).unwrap()["revision"].clone();
    let (code, body) = send(
        addr,
        &admin_request(
            "PATCH",
            "/api/v1/settings",
            &json!({"revision": rev, "changes": {"health": {"enabled": false}}}).to_string(),
        ),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let (head, body) = exchange(
        addr,
        &format!(
            "HEAD /api/files/stream?path=/tv/1/1.mkv&download_key={download_key} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    assert_eq!(body, b"");

    // 3. The old symlink path plays over `WebDAV` Basic auth past the UI, and the
    //    preserved `/.ids` link plays natively.
    let basic = base64::engine::general_purpose::STANDARD.encode("admin:pw");
    let (head, body) = exchange(
        addr,
        &format!(
            "GET /tv/1/1.mkv HTTP/1.1\r\nHost: x\r\nAuthorization: Basic {basic}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    assert_eq!(body, data);
    let (head, body) = exchange(
        addr,
        &format!(
            "GET /{} HTTP/1.1\r\nHost: x\r\nAuthorization: Basic {basic}\r\nConnection: close\r\n\r\n",
            preserved.ids_path()
        ),
    )
    .await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    assert_eq!(body, data);

    // 4. A graceful shutdown flushes both usage counters into `config`.
    cancel.cancel();
    server.await.unwrap().unwrap();
    let db = Db::connect(&database_url).await.unwrap();
    let config: std::collections::HashMap<String, String> =
        db.config().await.unwrap().into_iter().collect();
    let saved_paths: AltmountPaths = serde_json::from_str(&config[ALTMOUNT_PATHS_KEY]).unwrap();
    let saved_strm: AltmountStrm = serde_json::from_str(&config[ALTMOUNT_STRM_KEY]).unwrap();
    assert_eq!(saved_paths.uses, 1);
    assert!(saved_paths.last_used_ms.is_some());
    assert_eq!(saved_strm.uses, 2);
    assert!(saved_strm.last_used_ms.is_some());
    db.close().await;
}

#[tokio::test]
async fn nzb_preview_needs_the_admin_key_and_a_source() {
    let (addr, cancel, server, _) = start().await;
    let nzb = [("nzb", Some("job.nzb"), NZB)];
    assert_eq!(
        status(addr, &preview_request("", "", &nzb)).await,
        "HTTP/1.1 401 Unauthorized"
    );
    for request in [
        admin_request("POST", "/api/v1/nzb/preview", "{}"),
        preview_request(ADMIN_KEY, "", &[("name", None, "job.nzb")]),
        preview_request(ADMIN_KEY, "", &[("nzb", Some("job.nzb"), "<nzb/>")]),
        preview_request(ADMIN_KEY, "", &[("url", None, "ftp://h/x.nzb")]),
    ] {
        assert_eq!(status(addr, &request).await, "HTTP/1.1 400 Bad Request");
    }

    let spec = "GET /api/v1/openapi.json HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    let (_, body) = send(addr, spec).await;
    let spec: Value = serde_json::from_str(&body).unwrap();
    let operation = &spec["paths"]["/api/v1/nzb/preview"]["post"];
    assert_eq!(
        operation["requestBody"]["content"]["multipart/form-data"]["schema"]["$ref"],
        "#/components/schemas/PreviewUpload"
    );
    assert_eq!(
        operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/NzbPreview"
    );
    assert!(operation["responses"]["409"].is_object());
    assert_eq!(operation["parameters"][0]["name"], "probe");
    assert_eq!(operation["parameters"][0]["in"], "query");
    for name in [
        "NzbPreview",
        "PreviewAvailability",
        "InspectedFile",
        "InspectedArchive",
        "InspectDiagnostics",
    ] {
        let schema = &spec["components"]["schemas"][name];
        let required = schema["required"].as_array().unwrap();
        for field in schema["properties"].as_object().unwrap().keys() {
            assert!(
                required.iter().any(|value| value == field),
                "{name}.{field} must be required even when nullable"
            );
        }
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_nzb_preview_reports_files_without_storing_and_samples_availability_on_request() {
    use infinidysk_testkit::{LoopbackServer, post};

    let mut clip = vec![7u8; 4000];
    clip[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    let articles = post("c", "Clip.mkv", &clip, 1000);
    let nzb = nzb_release("Clip.mkv", &articles);
    let provider = LoopbackServer::start(articles).await.unwrap();
    let (addr, cancel, server, _) = start().await;
    use_provider(addr, &provider).await;

    let fields = [
        ("name", None, "Readable Release.nzb"),
        ("nzb", Some("job.nzb"), nzb.as_str()),
    ];
    let (code, body) = send(addr, &preview_request(ADMIN_KEY, "", &fields)).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["name"], "Readable Release");
    assert_eq!(report["declared_bytes"], 4000);
    assert_eq!(report["manifest_complete"], true);
    assert_eq!(
        report["files"],
        json!([{
            "raw_path": "Clip.mkv", "planned_name": "Readable Release.mkv", "size_bytes": 4000,
            "media_extension": "mkv", "name_source": "subject",
            "archive_set_id": null, "nesting_depth": 0,
        }])
    );
    assert_eq!(report["archives"], json!([]));
    assert_eq!(report["availability"], Value::Null);
    assert_eq!(
        provider.stat_commands(),
        0,
        "a preview without ?probe=1 asks no provider about availability"
    );

    let (code, body) = send(addr, &preview_request(ADMIN_KEY, "?probe=1", &fields)).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        report["availability"],
        json!({
            "articles": 3,
            "complete_files": 1,
            "missing_files": [],
            "unanswered_files": [],
            "truncated": false,
        })
    );
    assert!(
        provider.stat_commands() > 0,
        "the availability sample asked the provider"
    );

    for path in ["/api/v1/queue", "/api/v1/history"] {
        let (_, body) = send(addr, &admin_request("GET", path, "")).await;
        assert_eq!(body, "[]", "{path}");
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// Answers every HTTP request with `body` as `name.nzb`, until the returned token is
/// cancelled.
async fn serve_nzb(name: &'static str, body: Vec<u8>) -> (SocketAddr, CancellationToken) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                () = stop.cancelled() => break,
                accepted = listener.accept() => accepted,
            };
            let Ok((mut stream, _)) = accepted else {
                break;
            };
            let body = body.clone();
            tokio::spawn(async move {
                let mut head = [0u8; 2048];
                let _ = stream.read(&mut head).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\
                     Content-Disposition: attachment; filename=\"{name}\"\r\n\
                     Connection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            });
        }
    });
    (addr, cancel)
}

#[tokio::test]
async fn an_nzb_preview_fetches_a_url_and_reports_missing_articles() {
    use infinidysk_testkit::{LoopbackServer, post};

    let mut clip = vec![7u8; 4000];
    clip[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    let articles = post("c", "Clip.mkv", &clip, 1000);
    // `Gone.mkv` is listed by the NZB and posted nowhere.
    let mut nzb = nzb_release("Clip.mkv", &articles);
    nzb = nzb.replace(
        "</nzb>",
        "<file poster=\"p\" date=\"0\" subject=\"Gone.mkv\"><groups><group>a.b</group></groups>\
         <segments><segment bytes=\"100\" number=\"1\">gone-1@loopback</segment></segments></file></nzb>",
    );
    let provider = LoopbackServer::start(articles).await.unwrap();
    let (source, stop) = serve_nzb("Remote Release.nzb", nzb.into_bytes()).await;
    let (addr, cancel, server, _) = start_with(
        None,
        [(
            "INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE",
            "true".to_owned(),
        )],
    )
    .await;
    use_provider(addr, &provider).await;

    let url = format!("http://{source}/get/x.nzb");
    let (code, body) = send(
        addr,
        &preview_request(ADMIN_KEY, "?probe=1", &[("url", None, &url)]),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["name"], "Remote Release");
    let availability = &report["availability"];
    assert_eq!(
        availability["missing_files"],
        json!(["Gone.mkv"]),
        "{report}"
    );
    assert_eq!(availability["truncated"], false);

    for path in ["/api/v1/queue", "/api/v1/history"] {
        let (_, body) = send(addr, &admin_request("GET", path, "")).await;
        assert_eq!(body, "[]", "{path}");
    }
    stop.cancel();
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn overview_reports_indexer_scoreboard_and_api_usage() {
    let (addr, cancel, server, database_url) = start().await;

    // One enabled indexer with a hit limit and a fixed reset hour.
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["indexers"] = json!({
        "indexers": [{
            "name": "test-indexer",
            "url": "https://indexer.example/api",
            "apiKey": "k",
            "hitLimit": 100,
            "downloadLimit": 10,
            "hitLimitResetTime": 6,
        }]
    });
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");

    // A finished download attributed to that indexer lands in the scoreboard.
    let db = Db::connect(&database_url).await.unwrap();
    db.add_history(
        &HistoryEntry {
            id: JobId::new(),
            created_at: now_ms(),
            file_name: "job.nzb".into(),
            job_name: "job".into(),
            category: "tv".into(),
            status: JobStatus::Completed,
            total_bytes: 1_000,
            download_seconds: 20,
            fail_message: None,
            download_dir: None,
            nzb_blob: None,
            storage: None,
            indexer_name: Some("test-indexer".into()),
            external_id: None,
        },
        &[],
        &[],
    )
    .await
    .unwrap();

    // A direct play leaves no history row, only its watchdog attempt.
    db.watchdog_record(&infinidysk_db::watchdog::NewWatchdogEntry {
        click_id: "click".into(),
        attempted_at: now_ms(),
        content_type: "movie".into(),
        requested_title: "requested".into(),
        candidate_title: "candidate".into(),
        indexer_name: "test-indexer".into(),
        size: 1_000,
        rank_index: 0,
        result: infinidysk_db::watchdog::WatchdogOutcome::Streamed,
        fail_reason: None,
        duration_ms: 1,
        is_winner: true,
        provider_host: None,
        queue_item_id: None,
        content_group_key: None,
        client_label: None,
    })
    .await
    .unwrap();

    let (_, body) = send(
        addr,
        &admin_request("GET", "/api/v1/overview?window=24h", ""),
    )
    .await;
    let overview: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(overview["indexers"][0]["name"], "test-indexer");
    assert_eq!(overview["indexers"][0]["completed"], 1);
    assert_eq!(overview["indexers"][0]["failed"], 0);
    assert_eq!(overview["indexers"][0]["bytes_completed"], 1_000);
    assert_eq!(overview["indexers"][0]["avg_seconds"], 20);
    assert_eq!(overview["indexers"][0]["success_rate"], 1.0);
    assert_eq!(overview["indexers"][0]["direct_plays"], 1);
    assert_eq!(overview["indexer_api_usage"][0]["name"], "test-indexer");
    assert_eq!(overview["indexer_api_usage"][0]["api_hits"], 0);
    assert_eq!(overview["indexer_api_usage"][0]["api_hit_limit"], 100);
    assert_eq!(overview["indexer_api_usage"][0]["download_hits"], 0);
    assert_eq!(overview["indexer_api_usage"][0]["download_hit_limit"], 10);
    assert_eq!(overview["indexer_api_usage"][0]["reset_hour_utc"], 6);
    assert!(overview["indexer_api_usage"][0]["reset_at_ms"].is_i64());

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A Prometheus text line: a `# HELP`/`# TYPE` comment, or `name{labels} value`.
fn valid_prom_line(line: &str) -> bool {
    let name_ok = |n: &str| {
        n.starts_with("infinidysk_")
            && n[11..]
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    if let Some(rest) = line.strip_prefix("# HELP ") {
        return name_ok(rest.split_whitespace().next().unwrap_or(""));
    }
    if let Some(rest) = line.strip_prefix("# TYPE ") {
        let Some((name, kind)) = rest.split_once(' ') else {
            return false;
        };
        return name_ok(name)
            && matches!(
                kind,
                "counter" | "gauge" | "histogram" | "summary" | "untyped"
            );
    }
    let Some((metric, value)) = line.rsplit_once(' ') else {
        return false;
    };
    if value.parse::<f64>().is_err() {
        return false;
    }
    let name = metric.split('{').next().unwrap_or("");
    if !name_ok(name) {
        return false;
    }
    if let Some(labels) = metric
        .strip_prefix(name)
        .filter(|rest| rest.starts_with('{'))
    {
        let Some(inner) = labels.strip_prefix('{').and_then(|l| l.strip_suffix('}')) else {
            return false;
        };
        for pair in inner.split(',') {
            let Some((k, v)) = pair.split_once('=') else {
                return false;
            };
            if k.is_empty()
                || !k
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                || v.len() < 2
                || !v.starts_with('"')
                || !v.ends_with('"')
            {
                return false;
            }
        }
    }
    true
}

#[tokio::test]
async fn metrics_endpoint_serves_prometheus_text_only_when_switched_on() {
    let scrape = "GET /metrics HTTP/1.1\r\nHost: x\r\nConnection: close\r\nAuthorization: Bearer adminkey\r\n\r\n";
    // Off by default: 404 even with the admin key, 401 without one.
    let (addr, cancel, server, _) = start().await;
    assert_eq!(status(addr, scrape).await, "HTTP/1.1 404 Not Found");
    cancel.cancel();
    server.await.unwrap().unwrap();

    let (addr, cancel, server, _) = start_with(
        None,
        [
            ("INFINIDYSK__METRICS__PROMETHEUS", "true".to_owned()),
            (
                "INFINIDYSK__PERFORMANCE__DISK_CACHE_ENABLED",
                "true".to_owned(),
            ),
        ],
    )
    .await;
    let anonymous = "GET /metrics HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, anonymous).await, "HTTP/1.1 401 Unauthorized");
    // The sampler's first tick is immediate; retry briefly until the disk tier's
    // gauge has landed in a sample.
    let mut head = String::new();
    let mut body = String::new();
    for _ in 0..20 {
        let (h, b) = exchange(addr, scrape).await;
        head = h;
        body = String::from_utf8(b).unwrap();
        if body.contains("# TYPE infinidysk_disk_cache_bytes ") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-type: text/plain"), "{head}");
    // Families declare one `# TYPE <name> <kind>` line; histogram families carry their
    // `_bucket`/`_sum`/`_count` series under the base name.
    for family in [
        "infinidysk_served_bytes_total",
        "infinidysk_open_reads",
        "infinidysk_provider_requests_total",
        "infinidysk_provider_failed_requests_total",
        "infinidysk_provider_latency_seconds histogram",
        "infinidysk_cache_hits_total",
        "infinidysk_cache_misses_total",
        "infinidysk_segment_requests_total",
        "infinidysk_hedge_failovers_total",
        "infinidysk_disk_cache_bytes",
        "infinidysk_inflight_reads",
        "infinidysk_read_latency_seconds histogram",
    ] {
        assert!(
            body.contains(&format!("# TYPE {family}")),
            "missing {family}\n{body}"
        );
    }
    for outcome in ["hit", "miss", "hedge", "failover", "repair"] {
        assert!(
            body.contains(&format!(
                "infinidysk_segment_requests_total{{outcome=\"{outcome}\"}} "
            )),
            "missing outcome {outcome}\n{body}"
        );
    }
    for result in ["started", "won"] {
        assert!(
            body.contains(&format!(
                "infinidysk_hedge_failovers_total{{result=\"{result}\"}} "
            )),
            "missing hedge result {result}\n{body}"
        );
    }
    assert!(
        body.contains("infinidysk_disk_cache_bytes{state=\"used\"} "),
        "{body}"
    );
    assert!(
        body.contains("infinidysk_disk_cache_bytes{state=\"pinned\"} "),
        "{body}"
    );
    for d in ["fuse", "webdav", "play"] {
        assert!(
            body.contains(&format!(
                "infinidysk_served_bytes_total{{delivery=\"{d}\"}} "
            )),
            "missing served {d}\n{body}"
        );
        assert!(
            body.contains(&format!("infinidysk_inflight_reads{{delivery=\"{d}\"}} ")),
            "missing inflight {d}\n{body}"
        );
        assert!(
            body.contains(&format!(
                "infinidysk_read_latency_seconds_count{{delivery=\"{d}\"}} "
            )),
            "missing read count {d}\n{body}"
        );
        assert!(
            body.contains(&format!(
                "infinidysk_read_latency_seconds_bucket{{delivery=\"{d}\",le=\"+Inf\"}} "
            )),
            "missing read +Inf bucket {d}\n{body}"
        );
        assert!(
            body.contains(&format!(
                "infinidysk_read_latency_seconds_sum{{delivery=\"{d}\"}} "
            )),
            "missing read sum {d}\n{body}"
        );
    }
    for line in body.lines() {
        assert!(valid_prom_line(line), "bad exposition line: {line:?}");
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// Adds `n` files that need action in one download folder, oldest first.
async fn files_that_need_action(db: &infinidysk_db::Db, n: i64) -> Vec<ItemId> {
    use infinidysk_db::{HealthState, HealthStatus, Recheck};
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let dir = Item::child(&content, "needs-action", ItemKind::Directory).unwrap();
    let mut items = vec![dir.clone()];
    let mut blobs = Vec::new();
    for i in 0..n {
        let mut file = Item::child(&dir, &format!("f{i}.mkv"), ItemKind::NzbFile).unwrap();
        file.created_at = 1_000 + i;
        file.size = Some(2_000_000);
        let blob = infinidysk_core::BlobId::new();
        file.meta_blob = Some(blob);
        items.push(file);
        blobs.push((blob, b"meta".as_slice()));
    }
    db.insert(&items, &blobs).await.unwrap();
    let status = HealthStatus {
        state: HealthState::ActionNeeded,
        ..HealthStatus::default()
    };
    for file in &items[1..] {
        db.set_health(file.id, &status, Recheck::None)
            .await
            .unwrap();
    }
    items[1..].iter().map(|f| f.id).collect()
}

fn listed(page: &Value) -> Vec<String> {
    page["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["item_id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn lists_the_files_that_need_action_a_page_at_a_time() {
    let (addr, cancel, server, database_url) = start().await;
    // Answering means the server finished its migrations.
    let all = admin_request("GET", "/api/v1/health/action-needed", "");
    let (_, body) = send(addr, &all).await;
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((page["total"].as_u64(), listed(&page).len()), (Some(0), 0));
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let ids = files_that_need_action(&db, 3).await;

    let get = admin_request("GET", "/api/v1/health/action-needed?limit=2&offset=1", "");
    let (code, body) = send(addr, &get).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["total"], 3);
    assert_eq!(listed(&page), [ids[1].to_string(), ids[0].to_string()]);
    let file = &page["files"][0];
    assert_eq!(file["name"], "f1.mkv");
    assert_eq!(file["category"], "needs-action");
    assert_eq!(file["size_bytes"], 2_000_000);
    assert_eq!(file["added"], 1_001);
    assert_eq!(file["reason"], Value::Null);
    assert_eq!(file["requested"], Value::Null);
    assert_eq!(page["in_progress"], 0);

    // Select all reads every id in one answer, in list order.
    let get = admin_request("GET", "/api/v1/health/action-needed/ids", "");
    let (code, body) = send(addr, &get).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let all: Value = serde_json::from_str(&body).unwrap();
    let newest_first: Vec<_> = ids.iter().rev().map(ToString::to_string).collect();
    assert_eq!(all["ids"], serde_json::json!(newest_first));

    db.close().await;
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A list longer than one page: the default page size, Previous and Next over all of it, Select all
/// agreeing with what the pages walked, and a page past the end still answering.
#[tokio::test]
async fn pages_through_a_list_longer_than_one_page() {
    let (addr, cancel, server, database_url) = start().await;
    // Answering means the server finished its migrations.
    let all = admin_request("GET", "/api/v1/health/action-needed", "");
    assert_eq!(status(addr, &all).await, "HTTP/1.1 200 OK");
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let ids = files_that_need_action(&db, 120).await;
    let newest_first: Vec<String> = ids.iter().rev().map(ToString::to_string).collect();

    // Without a limit the first page is the default 50, newest first.
    let (_, body) = send(addr, &all).await;
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["total"], 120);
    assert_eq!(listed(&page), newest_first[..50].to_vec());

    // Every page the pager asks for: no gap, no repeat, and a short last one.
    let mut walked: Vec<String> = Vec::new();
    for offset in (0..120).step_by(50) {
        let request = admin_request(
            "GET",
            &format!("/api/v1/health/action-needed?offset={offset}"),
            "",
        );
        let (code, body) = send(addr, &request).await;
        assert_eq!(code, "HTTP/1.1 200 OK");
        let page: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(page["total"], 120);
        let rows = listed(&page);
        assert_eq!(rows.len(), 50.min(120 - offset), "page at offset {offset}");
        walked.extend(rows);
    }
    assert_eq!(walked, newest_first);

    // Select all answers with every id the pages walked, in the same order.
    let request = admin_request("GET", "/api/v1/health/action-needed/ids", "");
    let (code, body) = send(addr, &request).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let selected: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(selected["ids"], json!(newest_first));

    // A page past the end is empty instead of an error: files leave while the pager sits there.
    let request = admin_request("GET", "/api/v1/health/action-needed?offset=200", "");
    let (code, body) = send(addr, &request).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (page["total"].as_u64(), listed(&page).len()),
        (Some(120), 0)
    );

    db.close().await;
    cancel.cancel();
    server.await.unwrap().unwrap();
}

async fn set_state(db: &infinidysk_db::Db, id: ItemId, state: infinidysk_db::HealthState) {
    use infinidysk_db::{HealthStatus, Recheck};
    // Built on the file's status, so its `repair_request` guard matches.
    let (_, current) = db.health(id).await.unwrap().unwrap();
    let status = HealthStatus { state, ..current };
    assert!(db.set_health(id, &status, Recheck::None).await.unwrap());
}

async fn act(addr: SocketAddr, action: &str, ids: &[ItemId]) -> (String, Value) {
    let body = json!({ "action": action, "ids": ids.iter().map(|id| id.0).collect::<Vec<_>>() });
    let request = admin_request("POST", "/api/v1/health/action-needed", &body.to_string());
    let (code, body) = send(addr, &request).await;
    (code, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// Remove acts on the files the user confirmed, never on files that joined the list since:
/// a swap that keeps the count the same cannot redirect it.
#[tokio::test]
async fn acts_only_on_confirmed_files_that_still_need_action() {
    use infinidysk_db::HealthState;
    let (addr, cancel, server, database_url) = start().await;
    let all = admin_request("GET", "/api/v1/health/action-needed", "");
    assert_eq!(status(addr, &all).await, "HTTP/1.1 200 OK");
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let ids = files_that_need_action(&db, 94).await;
    let (confirmed, later) = (&ids[..93], ids[93]);
    set_state(&db, later, HealthState::Healthy).await;

    // While the dialog is open, one confirmed file recovers and another file joins.
    set_state(&db, confirmed[0], HealthState::Healthy).await;
    set_state(&db, later, HealthState::ActionNeeded).await;
    let (_, body) = send(addr, &all).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["total"], 93);

    let (code, result) = act(addr, "remove", confirmed).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert_eq!(
        result,
        json!({
            "applied": 92,
            "skipped": [{ "reason": "left_state", "files": 1 }],
            "unfinished": [],
            "error": null,
        })
    );
    assert!(
        db.item(confirmed[0]).await.unwrap().is_some(),
        "it recovered"
    );
    assert!(db.item(confirmed[1]).await.unwrap().is_none());
    assert!(
        db.item(later).await.unwrap().is_some(),
        "it was not confirmed"
    );
    let (_, body) = send(addr, &all).await;
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(listed(&page), [later.to_string()]);

    // Sending the same request again changes nothing.
    let (_, result) = act(addr, "remove", confirmed).await;
    assert_eq!(result["applied"], 0);
    assert_eq!(
        result["skipped"],
        json!([
            { "reason": "left_state", "files": 1 },
            { "reason": "not_found", "files": 92 },
        ])
    );

    // A re-check starts the file over; a repeated id counts once.
    let (_, result) = act(addr, "check", &[later, later]).await;
    assert_eq!(
        (
            result["applied"].as_u64(),
            result["skipped"].as_array().map(Vec::len)
        ),
        (Some(1), Some(0))
    );
    let (_, status) = db.health(later).await.unwrap().unwrap();
    assert_eq!(status.state, HealthState::Unchecked);
    let (_, body) = send(addr, &all).await;
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (page["total"].as_u64(), page["in_progress"].as_u64()),
        (Some(0), Some(1))
    );
    // It needs action again: the list says what was asked, and nothing is in progress.
    set_state(&db, later, HealthState::ActionNeeded).await;
    let (_, body) = send(addr, &all).await;
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["in_progress"], 0);
    assert_eq!(page["files"][0]["requested"]["action"], "check");
    assert!(page["files"][0]["requested"]["at"].as_i64().unwrap() > 0);

    // 1 to 1000 ids.
    let (code, _) = act(addr, "remove", &[]).await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request");
    let many = vec![later; 1001];
    let (code, _) = act(addr, "check", &many).await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request");

    db.close().await;
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A selection larger than one page is sent a batch at a time, as the Health page does: every file
/// leaves the list once, and a batch sent twice acts on nothing the second time.
#[tokio::test]
async fn rechecks_a_bulk_selection_a_batch_at_a_time() {
    let (addr, cancel, server, database_url) = start().await;
    let all = admin_request("GET", "/api/v1/health/action-needed", "");
    assert_eq!(status(addr, &all).await, "HTTP/1.1 200 OK");
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let ids = files_that_need_action(&db, 120).await;
    let (first, second) = ids.split_at(60);

    let (code, result) = act(addr, "check", first).await;
    assert_eq!(code, "HTTP/1.1 200 OK");
    assert_eq!(
        result,
        json!({ "applied": 60, "skipped": [], "unfinished": [], "error": null })
    );
    // The first batch is being re-checked; the second is still waiting, one page of it shown.
    let (_, body) = send(addr, &all).await;
    let page: Value = serde_json::from_str(&body).unwrap();
    let waiting: Vec<String> = second.iter().rev().map(ToString::to_string).collect();
    assert_eq!(
        (
            page["total"].as_u64(),
            page["in_progress"].as_u64(),
            listed(&page),
        ),
        (Some(60), Some(60), waiting[..50].to_vec())
    );

    // The second batch takes the rest, so the list is empty and both batches are in progress.
    let (_, result) = act(addr, "check", second).await;
    assert_eq!(result["applied"], 60);
    let (_, body) = send(addr, &all).await;
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (
            page["total"].as_u64(),
            page["in_progress"].as_u64(),
            listed(&page).len(),
        ),
        (Some(0), Some(120), 0)
    );

    // Sent again, the first batch touches nothing: every one of its files already left the state.
    let (_, result) = act(addr, "check", first).await;
    assert_eq!(result["applied"], 0);
    assert_eq!(
        result["skipped"],
        json!([{ "reason": "left_state", "files": 60 }])
    );

    db.close().await;
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// The health summary answers the file counts per state and, separately, the direct-play
/// reads that no state count can cover (#519).
#[tokio::test]
async fn the_health_summary_separates_library_counts_from_direct_play_reads() {
    let (addr, cancel, server, _) = start().await;
    let (code, body) = send(addr, &admin_request("GET", "/api/v1/health/summary", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let summary: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        summary["states"],
        json!([]),
        "an empty library counts nothing"
    );
    assert_eq!(
        summary["adhoc"],
        json!({
            "open": 0, "recent": 0, "served_bytes": 0, "stalled": 0, "stall_ms": 0,
            "reads": [],
        })
    );
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn pinning_a_folder_fills_the_pin_budget_and_names_what_did_not_fit() {
    // The pin budget is what the test is about, so the volume's own free-space floor (1 GB
    // plus the file) must not get in the way: with less than 3 GB free there is nothing to
    // test beyond that floor.
    let free = std::process::Command::new("df")
        .args(["--output=avail", "-B1"])
        .arg(std::env::temp_dir())
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.lines().nth(1)?.trim().parse::<u64>().ok());
    if free.is_none_or(|free| free < 3_000_000_000) {
        eprintln!("skipped: less than 3 GB free on the cache volume");
        return;
    }
    let (addr, cancel, server, database_url) = start_with(
        None,
        [
            (
                "INFINIDYSK__PERFORMANCE__DISK_CACHE_ENABLED",
                "true".to_owned(),
            ),
            ("INFINIDYSK__PERFORMANCE__PIN_CACHE_GB", "1".to_owned()),
        ],
    )
    .await;
    // The disk cache is on, so the server needs a moment: wait until the API answers (a
    // request cut off by the start panics its task) before opening the database beside it.
    let ready = admin_request("GET", "/api/v1/files?path=/", "");
    for _ in 0..200 {
        let reply = tokio::spawn({
            let ready = ready.clone();
            async move { send(addr, &ready).await }
        })
        .await;
        if reply.is_ok_and(|(code, _)| code == "HTTP/1.1 200 OK") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let music = Item::child(&content, "music", ItemKind::Directory).unwrap();
    let album = Item::child(&music, "album", ItemKind::Directory).unwrap();
    let file = |parent: &Item, name: &str, mb: u64| {
        let mut item = Item::child(parent, name, ItemKind::NzbFile).unwrap();
        item.meta_blob = Some(infinidysk_core::BlobId::new());
        item.size = Some(mb * 1_000_000);
        item
    };
    let items = [
        music.clone(),
        album.clone(),
        file(&album, "a.flac", 600),
        file(&album, "b.flac", 600),
        file(&music, "c.flac", 300),
    ];
    let blobs: Vec<(infinidysk_core::BlobId, &[u8])> = items
        .iter()
        .filter_map(|i| i.meta_blob.map(|b| (b, &[0_u8][..])))
        .collect();
    db.insert(&items, &blobs).await.unwrap();
    // Nothing pins by itself.
    assert_eq!(db.pinned_files().await.unwrap().len(), 0);

    let pin = |id: ItemId| admin_request("POST", &format!("/api/v1/files/{}/pin-folder", id.0), "");
    // A file is not a folder.
    assert_eq!(
        status(addr, &pin(items[2].id)).await,
        "HTTP/1.1 400 Bad Request"
    );
    let (code, body) = send(addr, &pin(music.id)).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    // Path order: a.flac (600) fits, b.flac (600) does not, c.flac (300) still does.
    assert_eq!(result["pinned"], 2, "{body}");
    assert_eq!(result["pinned_bytes"], 900_000_000_u64, "{body}");
    assert_eq!(result["skipped_total"], 1, "{body}");
    assert_eq!(
        result["skipped"][0]["path"], "/content/music/album/b.flac",
        "{body}"
    );
    assert_eq!(result["skipped"][0]["reason"], "budget", "{body}");
    let pinned: Vec<String> = db
        .pinned_files()
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert_eq!(pinned.len(), 2);
    assert!(pinned.contains(&"/content/music/album/a.flac".to_owned()));
    assert!(pinned.contains(&"/content/music/c.flac".to_owned()));

    // Again: what is pinned stays, the one that did not fit is named again.
    let (_, body) = send(addr, &pin(music.id)).await;
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["pinned"], 0, "{body}");
    assert_eq!(result["already_pinned"], 2, "{body}");
    assert_eq!(result["skipped_total"], 1, "{body}");

    // Unpinning one frees budget for the other.
    let unpin = admin_request(
        "DELETE",
        &format!("/api/v1/files/{}/pin", items[2].id.0),
        "",
    );
    assert_eq!(status(addr, &unpin).await, "HTTP/1.1 204 No Content");
    let (_, body) = send(addr, &pin(music.id)).await;
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["pinned"], 1, "{body}");
    assert_eq!(
        result["skipped_total"], 1,
        "a (600) is back, b still does not fit"
    );

    // A file is not a folder; a folder unpins everything pinned below it, in one go.
    let unpin_folder =
        |id: ItemId| admin_request("DELETE", &format!("/api/v1/files/{}/pin-folder", id.0), "");
    assert_eq!(
        status(addr, &unpin_folder(items[2].id)).await,
        "HTTP/1.1 400 Bad Request"
    );
    let (code, body) = send(addr, &unpin_folder(music.id)).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["unpinned"], 2, "{body}");
    assert_eq!(db.pinned_files().await.unwrap().len(), 0);
    let (_, body) = send(addr, &unpin_folder(music.id)).await;
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["unpinned"], 0);

    db.close().await;
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_monitoring_payload_is_versioned_authenticated_and_has_the_documented_shape() {
    let (addr, cancel, server, _) = start().await;
    // Like the rest of the admin API: no key, no answer; the API key works as header or bearer.
    let anonymous = "GET /api/v1/monitoring HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, anonymous).await, "HTTP/1.1 401 Unauthorized");
    let bearer = "GET /api/v1/monitoring HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
                  Authorization: Bearer adminkey\r\n\r\n";
    assert_eq!(status(addr, bearer).await, "HTTP/1.1 200 OK");

    let (code, body) = send(addr, &admin_request("GET", "/api/v1/monitoring", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let payload: Value = serde_json::from_str(&body).unwrap();
    // Consumers pin schema_version 1 and rely on these names. Fields may be added (extend
    // this list and the docs); none may be renamed, retyped or removed.
    let mut keys: Vec<&str> = payload
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "active_streams",
            "cache",
            "providers",
            "queue_depth",
            "schema_version",
            "uptime_seconds",
            "version"
        ],
        "{body}"
    );
    assert_eq!(payload["schema_version"], 1);
    assert!(payload["version"].as_str().is_some_and(|v| !v.is_empty()));
    for field in ["uptime_seconds", "active_streams", "queue_depth"] {
        assert!(payload[field].is_u64(), "{field}: {body}");
    }
    let mut cache: Vec<&str> = payload["cache"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    cache.sort_unstable();
    assert_eq!(cache, ["budget_mb", "pinned_mb", "used_mb"], "{body}");
    for field in ["used_mb", "pinned_mb", "budget_mb"] {
        assert!(payload["cache"][field].is_u64(), "{field}: {body}");
    }
    // No providers on a fresh install.
    assert_eq!(payload["providers"], json!([]), "{body}");
    // It never carries more than it names: no keys, hosts or ids.
    assert!(
        !body.contains("adminkey") && !body.contains("sabkey"),
        "{body}"
    );

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A feed server for the feed routes: an RSS feed of one release whose guid holds slashes,
/// and the NZB it links to.
async fn serve_feed() -> SocketAddr {
    use axum::routing::get;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rss = move || async move {
        format!(
            "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>t</title>\
             <item><title>Feed.Release.2160p</title><guid>urn:feed/item/1</guid>\
             <link>http://{addr}/getnzb/1.nzb</link></item>\
             <item><title>Feed.Release.720p</title><guid>urn:feed/item/2</guid>\
             <link>http://{addr}/getnzb/2.nzb</link></item></channel></rss>"
        )
    };
    let app = axum::Router::new()
        .route("/rss", get(rss))
        .route("/getnzb/1.nzb", get(|| async { NZB }));
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

#[tokio::test]
async fn feed_routes_list_matches_and_enqueue_through_the_import_path() {
    let feed = serve_feed().await;
    let (addr, cancel, server, _) = start().await;
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["network"]["fetch_allow_private"] = true.into();
    settings["feeds"] = json!([{
        "category": "tv", "url": format!("http://{feed}/rss"),
        "poll_interval_minutes": 5, "include_regex": "Feed.Release", "exclude_regex": "",
    }]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");

    // Saving the settings wakes the poller; the first list shows once the poll finished.
    let mut items = Value::Null;
    for _ in 0..50 {
        let (code, body) = send(
            addr,
            &admin_request("GET", "/api/v1/feeds/matches?category=tv", ""),
        )
        .await;
        assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
        items = serde_json::from_str::<Value>(&body).unwrap()["items"].clone();
        if !items.as_array().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(items.as_array().unwrap().len(), 2, "{items}");
    assert!(
        items
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["guid"] == "urn:feed/item/1")
    );

    // The settings document never carries the feed URL (it can hold an API key), and saving
    // it back unchanged keeps the stored one.
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    assert!(!body.contains("/rss"), "the feed URL is masked: {body}");
    let mut view = serde_json::from_str::<Value>(&body).unwrap();
    assert_eq!(view["settings"]["feeds"][0]["url"], "********");
    assert_ne!(view["settings"]["feeds"][0]["id"], "");
    let again = view["settings"].take();
    let put = admin_request("PUT", "/api/v1/settings", &again.to_string());
    assert_eq!(status(addr, &put).await, "HTTP/1.1 200 OK");

    let (_, body) = send(addr, &admin_request("GET", "/api/v1/feeds", "")).await;
    let view = serde_json::from_str::<Value>(&body).unwrap();
    assert_eq!(view["feeds"][0]["include_regex"], "Feed.Release");
    assert_eq!(view["feeds"][0]["error"], Value::Null);
    assert!(!body.contains("/rss"), "the feed URL is not shown: {body}");

    // Enqueueing goes through the queue and takes the release off the list.
    // The category may be spelled differently from the configured one.
    let enqueue = "/api/v1/feeds/urn%3Afeed%2Fitem%2F1/enqueue?category=TV";
    let (code, body) = send(addr, &admin_request("POST", enqueue, "")).await;
    assert_eq!(code, "HTTP/1.1 201 Created", "{body}");
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/queue", "")).await;
    assert!(body.contains("Feed.Release.2160p"), "{body}");
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/feeds/matches", "")).await;
    let rest = serde_json::from_str::<Value>(&body).unwrap()["items"].clone();
    assert_eq!(rest.as_array().unwrap().len(), 1, "{rest}");
    assert_eq!(rest[0]["guid"], "urn:feed/item/2");
    // An NZB that cannot be fetched is an error and the release stays listed.
    let broken = "/api/v1/feeds/urn%3Afeed%2Fitem%2F2/enqueue?category=tv";
    assert_eq!(
        status(addr, &admin_request("POST", broken, "")).await,
        "HTTP/1.1 500 Internal Server Error"
    );
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/feeds/matches", "")).await;
    let rest = serde_json::from_str::<Value>(&body).unwrap()["items"].clone();
    assert_eq!(rest.as_array().unwrap().len(), 1, "{rest}");
    // ... and no failed job piles up in the history from retrying it.
    for _ in 0..2 {
        status(addr, &admin_request("POST", broken, "")).await;
    }
    let (_, history) = send(addr, &admin_request("GET", "/api/v1/history", "")).await;
    assert!(!history.contains("Feed.Release.720p"), "{history}");
    // Twice is refused, and an item the list never showed is unknown.
    assert_eq!(
        status(addr, &admin_request("POST", enqueue, "")).await,
        "HTTP/1.1 409 Conflict"
    );
    let unknown = "/api/v1/feeds/nope/enqueue?category=tv";
    assert_eq!(
        status(addr, &admin_request("POST", unknown, "")).await,
        "HTTP/1.1 404 Not Found"
    );

    // The routes need the admin key.
    let anonymous = "GET /api/v1/feeds HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    assert_eq!(status(addr, anonymous).await, "HTTP/1.1 401 Unauthorized");

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// PAR2 repair is off by default, but a start still settles the claims a crash left open.
#[tokio::test]
async fn startup_settles_interrupted_repair_claims_with_par2_off() {
    use infinidysk_core::BlobId;
    use infinidysk_db::{Db, repair::Owner};

    let root = ShutdownTempDir::new("par2-interrupted");
    let path = root.0.join("app.sqlite");
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let parent = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let mut item = Item::child(&parent, "source.bin", ItemKind::NzbFile).unwrap();
    let (nzb, meta) = (BlobId::new(), BlobId::new());
    item.nzb_blob = Some(nzb);
    item.meta_blob = Some(meta);
    db.insert(&[item.clone()], &[(nzb, b"nzb"), (meta, b"meta")])
        .await
        .unwrap();
    let mut claims = Vec::new();
    for verify in [false, true] {
        db.request_par2(Owner::Item(item.id), verify, 10)
            .await
            .unwrap()
            .unwrap();
        claims.push(
            db.claim_par2_lane(10, verify, false, true)
                .await
                .unwrap()
                .unwrap(),
        );
    }
    db.close().await;

    let (addr, cancel, server, url) = launch_at(
        path,
        None,
        [
            ("INFINIDYSK__MOUNT__FUSE", "false".to_owned()),
            ("INFINIDYSK__HEALTH__ENABLED", "false".to_owned()),
        ],
        false,
    )
    .await;
    let request = admin_request("GET", "/api/v1/status", "");
    let code = tokio::time::timeout(Duration::from_secs(30), status(addr, &request))
        .await
        .unwrap();
    assert_eq!(code, "HTTP/1.1 200 OK");
    let db = Db::connect(&url).await.unwrap();
    let jobs = db.par2_jobs().await.unwrap();
    assert_eq!(jobs.len(), claims.len(), "startup queues no new work");
    for claim in claims {
        let job = jobs.iter().find(|job| job.id == claim.id).unwrap();
        assert_eq!((job.state, job.attempts, job.started_at), (4, 1, None));
        // One step closes the old claim; a second would be a new one.
        assert_eq!(job.claim_generation, claim.claim_generation + 1);
    }
    db.close().await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(30), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

struct ShutdownTempDir(std::path::PathBuf);

impl ShutdownTempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("infinidysk-{tag}-{}", ItemId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for ShutdownTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A graceful restart (`POST /api/v1/restart`) while both an active and a stalled `WebDAV`
/// playback connection are open still returns 202, drains playback cleanly, persists the
/// qualifying read time, clears the unread recording marker and preserves the observation
/// window across the next start.
#[tokio::test]
async fn graceful_restart_during_webdav_playback_keeps_unread_observation_window() {
    use infinidysk_core::{BlobId, FileMeta, NzbFile, Segment, Segments, blob};
    use infinidysk_testkit::{Corpus, LoopbackServer, post};

    const FLOOR_KEY: &str = "maintenance.unread_observed_since_ms";
    const RECORDING_KEY: &str = "maintenance.unread_recording";
    const FLOOR: &str = "1000";
    // 8 MiB: exceeds loopback TCP buffers for a stalled reader and streams many 256 KiB chunks.
    const ARTICLE: usize = 32 * 1024;
    const SEGMENTS: usize = 256;
    // `admin:pw`
    const BASIC: &str = "Basic YWRtaW46cHc=";

    let data = Corpus::generate(1025, SEGMENTS, ARTICLE).data;
    let articles = post("shut", "clip.mkv", &data, ARTICLE);
    let nntp = LoopbackServer::start(articles.clone()).await.unwrap();

    let home = ShutdownTempDir::new("unread-restart-playback");
    let db_path = home.0.join("app.sqlite");
    let db = infinidysk_db::Db::connect(&format!("sqlite:{}", db_path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let job = Item::child(&tv, "job", ItemKind::Directory).unwrap();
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
            sizes_trusted: true,
            ..Segments::default()
        },
        proof: None,
    });
    let blob_id = BlobId::new();
    let meta_bytes = blob::encode_meta(&meta).unwrap();
    let mut media = Item::child(&job, "clip.mkv", ItemKind::NzbFile).unwrap();
    media.size = Some(meta.size());
    media.meta_blob = Some(blob_id);
    db.insert(&[tv], &[]).await.unwrap();
    let history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "job.nzb".into(),
        job_name: "job".into(),
        category: "tv".into(),
        status: JobStatus::Completed,
        total_bytes: meta.size(),
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(job.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(&history, &[job, media.clone()], &[(blob_id, &meta_bytes)])
        .await
        .unwrap();
    db.write_config(&[(FLOOR_KEY, FLOOR)], &[RECORDING_KEY])
        .await
        .unwrap();
    db.close().await;

    let providers = json!([{
        "id": uuid::Uuid::now_v7(),
        "name": "loopback",
        "hostname": "127.0.0.1",
        "port": nntp.addr().port(),
        "tls": false,
        "username": "",
        "password": "",
        "max_connections": 4,
        "pipeline_depth": 4,
        "priority": 0,
        "enabled": true
    }])
    .to_string();
    let (addr, _cancel, server, database_url) = launch_at(
        db_path.clone(),
        None,
        [
            ("INFINIDYSK__PROVIDERS", providers.clone()),
            ("INFINIDYSK__MOUNT__FUSE", "false".to_owned()),
        ],
        false,
    )
    .await;

    let req = format!(
        "GET /content/tv/job/clip.mkv HTTP/1.1\r\nHost: x\r\nAuthorization: {BASIC}\r\nConnection: close\r\n\r\n"
    );

    // 1. Active playback: read headers + >1% of the 8 MiB file (qualifying read), then trickle.
    let mut active = TcpStream::connect(addr).await.unwrap();
    active.write_all(req.as_bytes()).await.unwrap();
    let mut initial = vec![0_u8; 128 * 1024];
    let mut got = 0;
    while got < initial.len() {
        let n = tokio::time::timeout(Duration::from_secs(5), active.read(&mut initial[got..]))
            .await
            .expect("active stream delivers initial bytes")
            .unwrap();
        assert!(n > 0, "active stream closed before initial read");
        got += n;
    }
    assert!(initial.starts_with(b"HTTP/1.1 200 OK\r\n"));
    // The trickle keeps the read open; once the server is gone, the rest drains at once.
    let server_gone = CancellationToken::new();
    let stop_trickle = server_gone.clone();
    let active_task = tokio::spawn(async move {
        let mut total = got;
        let mut buf = [0_u8; 16 * 1024];
        loop {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
                () = stop_trickle.cancelled() => {}
            }
            match active.read(&mut buf).await {
                Ok(0) | Err(_) => return total,
                Ok(n) => total += n,
            }
        }
    });

    // 2. Stalled playback: read only the status line, then stop draining the socket.
    let mut stalled = TcpStream::connect(addr).await.unwrap();
    stalled.write_all(req.as_bytes()).await.unwrap();
    let mut status_line = [0_u8; 15];
    tokio::time::timeout(Duration::from_secs(5), stalled.read_exact(&mut status_line))
        .await
        .expect("stalled stream receives status line")
        .unwrap();
    assert_eq!(&status_line, b"HTTP/1.1 200 OK");

    // Wait until both WebDAV reads are registered before restarting.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (code, body) = tokio::time::timeout_at(
            deadline.into(),
            send(addr, &admin_request("GET", "/api/v1/reads", "")),
        )
        .await
        .expect("reads request answered before the deadline");
        assert_eq!(code, "HTTP/1.1 200 OK");
        let reads: Vec<Value> = serde_json::from_str(&body).unwrap();
        if reads.len() == 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "expected 2 open reads, got {}",
            reads.len()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Trigger graceful restart; acknowledgement must still succeed with 202.
    let (code, _) = tokio::time::timeout(
        Duration::from_secs(10),
        send(addr, &admin_request("POST", "/api/v1/restart", "")),
    )
    .await
    .expect("restart request answered");
    assert_eq!(code, "HTTP/1.1 202 Accepted");

    let exit = tokio::time::timeout(Duration::from_secs(15), server)
        .await
        .expect("server stopped promptly during playback")
        .unwrap()
        .unwrap();
    assert_eq!(exit, Exit::Restart);
    server_gone.cancel();

    let active_bytes = tokio::time::timeout(Duration::from_secs(5), active_task)
        .await
        .expect("active playback connection ended")
        .unwrap();
    assert!(
        active_bytes < data.len(),
        "active stream should be interrupted before finishing all {} bytes (got {active_bytes})",
        data.len()
    );
    drop(stalled);

    // Check database state: marker cleared, floor preserved, qualifying read persisted.
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let config: std::collections::HashMap<String, String> =
        db.config().await.unwrap().into_iter().collect();
    assert_eq!(
        config.get(FLOOR_KEY).map(String::as_str),
        Some(FLOOR),
        "observation floor must survive graceful restart during playback"
    );
    assert!(
        !config.contains_key(RECORDING_KEY),
        "recording marker must be cleared after clean shutdown"
    );
    let saved_read = db.note_external_read(media.id, 1).await.unwrap();
    assert!(
        saved_read.is_some_and(|t| t > 1),
        "qualifying WebDAV read time must be saved before shutdown: {saved_read:?}"
    );
    db.close().await;

    // A subsequent start keeps the stored floor instead of restarting the window.
    let (addr2, cancel2, server2, _) = launch_at(
        db_path,
        None,
        [
            ("INFINIDYSK__PROVIDERS", providers),
            ("INFINIDYSK__MOUNT__FUSE", "false".to_owned()),
        ],
        false,
    )
    .await;
    // Wait until the second start has completed startup (including `Unread::load` and
    // `Unread::record`) and is serving HTTP before stopping it.
    let (ready_code, _) = tokio::time::timeout(
        Duration::from_secs(10),
        send(addr2, &admin_request("GET", "/api/v1/status", "")),
    )
    .await
    .expect("second start became ready");
    assert_eq!(ready_code, "HTTP/1.1 200 OK");
    cancel2.cancel();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), server2)
            .await
            .expect("second start stopped")
            .unwrap()
            .unwrap(),
        Exit::Stopped
    );
    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let config: std::collections::HashMap<String, String> =
        db.config().await.unwrap().into_iter().collect();
    assert_eq!(config.get(FLOOR_KEY).map(String::as_str), Some(FLOOR));
    assert!(!config.contains_key(RECORDING_KEY));
    db.close().await;
}

/// An unrelated slow HTTP request that outlives the 5 s HTTP drain does not reset the
/// remove-unread observation window when no tracked media read remains open.
#[tokio::test]
async fn unrelated_slow_http_request_past_drain_still_keeps_unread_window() {
    const FLOOR_KEY: &str = "maintenance.unread_observed_since_ms";
    const RECORDING_KEY: &str = "maintenance.unread_recording";
    const FLOOR: &str = "1000";
    // `admin:pw`
    const BASIC: &str = "Basic YWRtaW46cHc=";

    let home = ShutdownTempDir::new("unread-unrelated-http");
    let db_path = home.0.join("app.sqlite");
    let db = infinidysk_db::Db::connect(&format!("sqlite:{}", db_path.display()))
        .await
        .unwrap();
    db.write_config(&[(FLOOR_KEY, FLOOR)], &[RECORDING_KEY])
        .await
        .unwrap();
    db.close().await;

    let (addr, cancel, server, database_url) = launch_at(
        db_path,
        None,
        [("INFINIDYSK__MOUNT__FUSE", "false".to_owned())],
        false,
    )
    .await;

    // Hold open an unrelated PUT request body that never completes, forcing the 5 s HTTP
    // drain to time out without opening any VFS read session.
    let mut slow_upload = TcpStream::connect(addr).await.unwrap();
    slow_upload
        .write_all(
            format!(
                "PUT /nzbs/tv/slow.nzb HTTP/1.1\r\nHost: x\r\nAuthorization: {BASIC}\r\n\
                 Content-Length: 1000\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    // Confirm the server is accepting requests before triggering shutdown.
    let (ready_code, _) = tokio::time::timeout(
        Duration::from_secs(10),
        send(addr, &admin_request("GET", "/api/v1/status", "")),
    )
    .await
    .expect("status request answered");
    assert_eq!(ready_code, "HTTP/1.1 200 OK");

    let stopping = std::time::Instant::now();
    cancel.cancel();
    let exit = tokio::time::timeout(Duration::from_secs(15), server)
        .await
        .expect("server stopped after HTTP drain timeout")
        .unwrap()
        .unwrap();
    assert_eq!(exit, Exit::Stopped);
    // Only an in-flight request holds graceful shutdown for the whole 5 s drain; an idle or
    // undispatched connection closes at once. So this proves the drain deadline fired.
    assert!(
        stopping.elapsed() >= Duration::from_millis(4_500),
        "the slow PUT must hold shutdown until the HTTP drain deadline, stopped after {:?}",
        stopping.elapsed()
    );
    drop(slow_upload);

    let db = infinidysk_db::Db::connect(&database_url).await.unwrap();
    let config: std::collections::HashMap<String, String> =
        db.config().await.unwrap().into_iter().collect();
    assert_eq!(
        config.get(FLOOR_KEY).map(String::as_str),
        Some(FLOOR),
        "unrelated slow HTTP must not reset the observation window"
    );
    assert!(
        !config.contains_key(RECORDING_KEY),
        "recording marker must be cleared when no tracked reads remained open"
    );
    db.close().await;
}

#[tokio::test]
async fn every_answer_carries_the_baseline_security_headers() {
    let (addr, cancel, server, _) = start().await;
    let get = |path: &str, extra: &str| {
        format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{extra}\r\n")
    };
    let admin = "X-Api-Key: adminkey\r\n";
    let baseline = [
        "\r\nx-content-type-options: nosniff",
        "\r\nreferrer-policy: ",
        "\r\ncross-origin-opener-policy: same-origin",
        "\r\npermissions-policy: camera=()",
    ];
    // The page, an API answer, a refused play route and the SAB API.
    for (path, extra) in [
        ("/", ""),
        ("/api/v1/status", admin),
        ("/api/v1/status", ""),
        ("/adapters/addon/none/play/none.mkv", ""),
        ("/api?mode=version&apikey=sabkey", ""),
    ] {
        let (head, _) = exchange(addr, &get(path, extra)).await;
        for want in baseline {
            assert!(head.contains(want), "{path}: {want}\n{head}");
        }
    }
    // Pages and JSON answers also carry a policy and refuse framing.
    let (head, _) = exchange(addr, &get("/api/v1/status", admin)).await;
    assert!(head.contains("\r\ncontent-security-policy: "), "{head}");
    assert!(head.contains("\r\nx-frame-options: deny"), "{head}");
    let (page, _) = exchange(addr, &get("/", "")).await;
    if page.contains("content-type: text/html") {
        assert!(page.contains("\r\ncontent-security-policy: "), "{page}");
        assert!(page.contains("\r\nx-frame-options: deny"), "{page}");
    }
    // The SAB API answers Arr apps, not pages: no document policy.
    let (head, _) = exchange(addr, &get("/api?mode=version&apikey=sabkey", "")).await;
    assert!(!head.contains("content-security-policy"), "{head}");
    assert!(!head.contains("x-frame-options"), "{head}");

    // HSTS only when the request came in over TLS: a trusted proxy says so.
    let (plain, _) = exchange(addr, &get("/api/v1/status", admin)).await;
    assert!(!plain.contains("strict-transport-security"), "{plain}");
    let forwarded = format!("{admin}X-Forwarded-Proto: https\r\n");
    let (tls, _) = exchange(addr, &get("/api/v1/status", &forwarded)).await;
    assert!(
        tls.contains("\r\nstrict-transport-security: max-age=31536000; includesubdomains\r\n"),
        "{tls}"
    );
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_security_headers_can_be_switched_off_and_made_strict() {
    let get = "GET /api/v1/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Api-Key: adminkey\r\nX-Forwarded-Proto: https\r\n\r\n";
    let (addr, cancel, server, _) = start_with(
        None,
        [("INFINIDYSK__NETWORK__SECURITY_HEADERS", "off".to_owned())],
    )
    .await;
    let (head, _) = exchange(addr, get).await;
    for name in [
        "x-content-type-options",
        "strict-transport-security",
        "permissions-policy",
        "content-security-policy",
    ] {
        assert!(!head.contains(name), "{name}\n{head}");
    }
    cancel.cancel();
    server.await.unwrap().unwrap();

    let (addr, cancel, server, _) = start_with(
        None,
        [("INFINIDYSK__NETWORK__SECURITY_HEADERS", "strict".to_owned())],
    )
    .await;
    let (head, _) = exchange(addr, get).await;
    assert!(
        head.contains("max-age=31536000; includesubdomains; preload"),
        "{head}"
    );
    assert!(
        head.contains("\r\ncross-origin-resource-policy: same-origin"),
        "{head}"
    );
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A fake Overseerr: counts the request reads made with the key `seerrkey`.
async fn serve_seerr(reads: Arc<AtomicUsize>) -> SocketAddr {
    let app = axum::Router::new()
        .route(
            "/api/v1/user",
            axum::routing::get(|headers: axum::http::HeaderMap| async move {
                if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("seerrkey") {
                    return (axum::http::StatusCode::UNAUTHORIZED, Json(Value::Null));
                }
                (
                    axum::http::StatusCode::OK,
                    Json(json!({"pageInfo": {"pages": 1}, "results": [
                        {"id": 3, "displayName": "Ann", "email": "ann@example.invalid"},
                    ]})),
                )
            }),
        )
        .route(
            "/api/v1/request",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let reads = Arc::clone(&reads);
                async move {
                    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("seerrkey") {
                        return (axum::http::StatusCode::UNAUTHORIZED, Json(Value::Null));
                    }
                    reads.fetch_add(1, Ordering::SeqCst);
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({"pageInfo": {"pages": 1}, "results": [
                            {"id": 1, "type": "movie", "media": {"tmdbId": 1, "status": 3}},
                        ]})),
                    )
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

#[tokio::test]
async fn the_seerr_connection_test_restores_a_masked_key_and_never_echoes_secrets() {
    let reads = Arc::new(AtomicUsize::new(0));
    let seerr = serve_seerr(Arc::clone(&reads)).await;
    let (addr, cancel, server, _) = start_with(None, []).await;
    let (_, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["watchlists"] = json!([
        {"id": "req", "kind": "seerr", "name": "Requests", "profile_token": "p",
         "seerr_url": format!("http://{seerr}"), "seerr_api_key": "seerrkey"},
    ]);
    let put = admin_request("PUT", "/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");

    let test = |body: Value| admin_request("POST", "/api/v1/watchlists/test", &body.to_string());
    // A typed address and key.
    let (code, body) = send(
        addr,
        &test(json!({"seerr_url": format!("http://{seerr}"), "seerr_api_key": "seerrkey"})),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["requests"], 1);
    // A saved source, its key masked as the settings page holds it.
    let (code, body) = send(
        addr,
        &test(json!({"id": "req", "seerr_url": "", "seerr_api_key": "********"})),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["requests"], 1);
    // A wrong key is reported by name; neither it nor the address comes back.
    let (code, body) = send(
        addr,
        &test(json!({"seerr_url": format!("http://{seerr}"), "seerr_api_key": "wrong-key"})),
    )
    .await;
    assert_ne!(code, "HTTP/1.1 200 OK", "{body}");
    assert!(body.contains("refused the API key"), "{body}");
    assert!(
        !body.contains("wrong-key") && !body.contains(&seerr.to_string()),
        "{body}"
    );
    // The users of the instance, for mapping them to profiles: typed, and by saved id.
    let users =
        |body: Value| admin_request("POST", "/api/v1/watchlists/seerr-users", &body.to_string());
    let (code, body) = send(
        addr,
        &users(json!({"seerr_url": format!("http://{seerr}"), "seerr_api_key": "seerrkey"})),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["users"],
        json!([{"id": 3, "name": "Ann"}])
    );
    assert!(!body.contains("example.invalid"), "{body}");
    let (code, body) = send(
        addr,
        &users(json!({"id": "req", "seerr_api_key": "********"})),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let (code, body) = send(
        addr,
        &users(json!({"seerr_url": format!("http://{seerr}"), "seerr_api_key": "wrong-key"})),
    )
    .await;
    assert_ne!(code, "HTTP/1.1 200 OK", "{body}");
    assert!(!body.contains("wrong-key"), "{body}");
    // A masked key with no saved source to restore it from is not sent on.
    let (code, _) = send(
        addr,
        &test(json!({"seerr_url": format!("http://{seerr}"), "seerr_api_key": "********"})),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 400 Bad Request");
    let (code, _) = send(addr, &test(json!({"id": "nope"}))).await;
    assert_eq!(code, "HTTP/1.1 404 Not Found");

    cancel.cancel();
    server.await.unwrap().unwrap();
}

async fn wait_for_reads(reads: &AtomicUsize, at_least: usize) {
    for _ in 0..100 {
        if reads.load(Ordering::SeqCst) >= at_least {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("Seerr was read {} times", reads.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_seerr_webhook_below_the_url_base_wakes_its_watchlist_with_the_right_token_only() {
    let reads = Arc::new(AtomicUsize::new(0));
    let seerr = serve_seerr(Arc::clone(&reads)).await;
    let (addr, cancel, server, _) = start_with(
        None,
        [("INFINIDYSK__NETWORK__URL_BASE", "/neodysk/".to_owned())],
    )
    .await;
    let (_, body) = send(addr, &admin_request("GET", "/neodysk/api/v1/settings", "")).await;
    let mut settings = serde_json::from_str::<Value>(&body).unwrap()["settings"].take();
    settings["watchlists"] = json!([
        {"id": "req", "kind": "seerr", "name": "Requests", "profile_token": "p",
         "seerr_url": format!("http://{seerr}/"), "seerr_api_key": "seerrkey"},
        {"id": "md", "kind": "mdblist", "name": "List", "profile_token": "p",
         "list": "me/list", "mdblist_api_key": "k", "enabled": false},
    ]);
    let put = admin_request("PUT", "/neodysk/api/v1/settings", &settings.to_string());
    let (code, body) = send(addr, &put).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["settings"]["watchlists"][0]["hook_token"], "********");

    // The list shows where the hook lives; the token is revealed to an admin only.
    let (_, body) = send(
        addr,
        &admin_request("GET", "/neodysk/api/v1/watchlists", ""),
    )
    .await;
    let lists: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        lists["watchlists"][0]["hook_path"],
        "/api/v1/watchlists/req/hook"
    );
    assert!(
        lists["watchlists"][0]["hook_url"].is_null(),
        "no public URL set"
    );
    assert!(lists["watchlists"][1]["hook_path"].is_null());
    let (code, body) = send(
        addr,
        &admin_request(
            "GET",
            "/neodysk/api/v1/settings/keys/watchlists.req.hook_token",
            "",
        ),
    )
    .await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let token = serde_json::from_str::<Value>(&body).unwrap()["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(token.len(), 32);

    let hook = |id: &str, auth: Option<&str>, kind: &str| {
        let body = format!(r#"{{"notification_type":"{kind}","subject":"x"}}"#);
        let auth = auth.map_or(String::new(), |a| format!("Authorization: {a}\r\n"));
        format!(
            "POST /neodysk/api/v1/watchlists/{id}/hook HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
             {auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let bearer = format!("Bearer {token}");
    for (request, expected) in [
        (hook("req", None, "MEDIA_APPROVED"), "401 Unauthorized"),
        (
            hook("req", Some("Bearer wrong"), "MEDIA_APPROVED"),
            "401 Unauthorized",
        ),
        (
            hook("nope", Some(&bearer), "MEDIA_APPROVED"),
            "404 Not Found",
        ),
        (hook("md", Some(&bearer), "MEDIA_APPROVED"), "404 Not Found"),
    ] {
        assert_eq!(status(addr, &request).await, format!("HTTP/1.1 {expected}"));
    }

    // An approval wakes the source at once; Seerr's test button does not.
    assert_eq!(
        status(addr, &hook("req", Some(&bearer), "MEDIA_APPROVED")).await,
        "HTTP/1.1 204 No Content"
    );
    wait_for_reads(&reads, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after_first = reads.load(Ordering::SeqCst);
    assert_eq!(
        status(addr, &hook("req", Some(&token), "TEST_NOTIFICATION")).await,
        "HTTP/1.1 204 No Content"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(reads.load(Ordering::SeqCst), after_first);
    // The bare token works too, as Seerr sends its header field verbatim.
    assert_eq!(
        status(addr, &hook("req", Some(&token), "MEDIA_AUTO_APPROVED")).await,
        "HTTP/1.1 204 No Content"
    );
    wait_for_reads(&reads, after_first + 1).await;

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// A form-encoded admin `POST`; returns the status line and the JSON body.
async fn admin_form(addr: SocketAddr, path: &str, form: &str) -> (String, Value) {
    let (status, body) = send(
        addr,
        &format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Api-Key: adminkey\r\n\
             Content-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\n\r\n{form}",
            form.len()
        ),
    )
    .await;
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// #1131: a LAN indexer's own host is trusted by queue-from-URL and the preview, and by
/// nothing else. `127.0.0.1` is the indexer; `localhost` is another private host.
#[tokio::test]
async fn an_nzb_on_the_indexers_own_private_host_is_queued_and_previewed() {
    use axum::routing::get as route;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nzbs = listener.local_addr().unwrap();
    let elsewhere = format!("http://localhost:{}/job.nzb", nzbs.port());
    let target = elsewhere.clone();
    let router = axum::Router::new()
        .route("/job.nzb", route(|| async { NZB }))
        .route(
            "/away",
            route(move || async move { axum::response::Redirect::temporary(&target) }),
        )
        .route(
            "/metadata",
            route(|| async { axum::response::Redirect::temporary("http://169.254.169.254/x") }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await });
    let indexers = |enabled: bool| {
        format!(r#"[{{"name":"a","url":"http://{nzbs}","apiKey":"k","enabled":{enabled}}}]"#)
    };
    let (addr, cancel, server, database) =
        start_with(None, [("INFINIDYSK__INDEXERS__INDEXERS", indexers(true))]).await;
    let own = format!("http://{nzbs}/job.nzb");

    let (status, body) = admin_form(addr, "/api/v1/queue/from-url", &format!("url={own}")).await;
    assert_eq!(status, "HTTP/1.1 201 Created", "{body}");
    assert_eq!(body["ids"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["rejected"], json!([]));
    assert_eq!(body["error"], Value::Null);
    let request = preview_request(ADMIN_KEY, "", &[("url", None, &own)]);
    let (status, body) = send(addr, &request).await;
    assert_eq!(status, "HTTP/1.1 200 OK", "{body}");

    let private = "The URL points to a local or private address; Fetch NZBs from local \
                   addresses (network.fetch_allow_private) is off.";
    let metadata = "The URL points to a link-local or cloud-metadata address.";
    for (url, reason) in [
        (elsewhere, private),
        (format!("http://{nzbs}/away"), private),
        (format!("http://{nzbs}/metadata"), metadata),
    ] {
        let (status, body) =
            admin_form(addr, "/api/v1/queue/from-url", &format!("url={url}")).await;
        assert_eq!(status, "HTTP/1.1 201 Created", "{url} {body}");
        assert_eq!(body["ids"], json!([]), "{url}");
        assert_eq!(body["rejected"].as_array().unwrap().len(), 1, "{url}");
        assert_eq!(body["error"], json!(reason), "{url}");
        let request = preview_request(ADMIN_KEY, "", &[("url", None, &url)]);
        let (status, body) = send(addr, &request).await;
        assert_eq!(status, "HTTP/1.1 400 Bad Request", "{url} {body}");
    }

    // `addurl` gets no exception: a leaked SAB key must not reach into the LAN.
    let (_, body) = send(
        addr,
        &format!(
            "GET /api?mode=addurl&name={own}&apikey=sabkey HTTP/1.1\r\nHost: x\r\n\
             Connection: close\r\n\r\n"
        ),
    )
    .await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["nzo_ids"][0].clone();
    let db = Db::connect(&database).await.unwrap();
    let history = db.history().await.unwrap();
    let (job, _) = history
        .iter()
        .find(|(h, _)| h.id.to_string() == id.as_str().unwrap())
        .unwrap();
    assert_eq!(job.fail_message.as_deref(), Some(private));
    db.close().await;

    cancel.cancel();
    server.await.unwrap().unwrap();

    // A disabled indexer lends its host nothing.
    let (addr, cancel, server, _) =
        start_with(None, [("INFINIDYSK__INDEXERS__INDEXERS", indexers(false))]).await;
    let (_, body) = admin_form(addr, "/api/v1/queue/from-url", &format!("url={own}")).await;
    assert_eq!(body["error"], json!(private), "{body}");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// #1133: the indexer test tells success, a refused key, a page that is no Newznab API, a
/// silent host and a closed port apart, and echoes no key or URL.
#[tokio::test]
async fn an_indexer_is_tested_before_it_is_saved() {
    use axum::extract::Query;
    use axum::routing::get as route;
    use std::collections::HashMap;

    let newznab = |Query(q): Query<HashMap<String, String>>| async move {
        if q["t"] == "caps" {
            "<caps></caps>".to_owned()
        } else if q["apikey"] == "good" {
            "<rss version=\"2.0\"><channel></channel></rss>".to_owned()
        } else {
            format!(
                "<error code=\"100\" description=\"Incorrect user credentials {}\"/>",
                q["apikey"]
            )
        }
    };
    let router = axum::Router::new()
        .route("/api", route(newznab))
        .route("/page/api", route(|| async { "<html></html>" }))
        .route(
            "/slow/api",
            route(|| async { tokio::time::sleep(Duration::from_secs(30)).await }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let closed = {
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", gone.local_addr().unwrap())
    };
    let saved = format!(r#"[{{"name":"a","url":"{url}","apiKey":"good","enabled":true}}]"#);
    let (addr, cancel, server, _) =
        start_with(None, [("INFINIDYSK__INDEXERS__INDEXERS", saved)]).await;
    let test = |body: Value| async move {
        let request = admin_request("POST", "/api/v1/indexers/test", &body.to_string());
        let (status, body) = send(addr, &request).await;
        (status, serde_json::from_str::<Value>(&body).unwrap(), body)
    };

    for (indexer, outcome, reachable, key_accepted) in [
        (
            json!({"name": "a", "url": url, "apiKey": "good"}),
            "ok",
            true,
            json!(true),
        ),
        // A masked key is the saved key of the indexer with that name.
        (
            json!({"name": "a", "url": url, "apiKey": "********"}),
            "ok",
            true,
            json!(true),
        ),
        (
            json!({"name": "b", "url": url, "apiKey": "hunter2"}),
            "key_refused",
            true,
            json!(false),
        ),
        (
            json!({"name": "b", "url": format!("{url}/page"), "apiKey": "hunter2"}),
            "not_newznab",
            true,
            Value::Null,
        ),
        (
            json!({"name": "b", "url": format!("{url}/slow"), "apiKey": "hunter2", "timeoutSeconds": 1}),
            "timed_out",
            false,
            Value::Null,
        ),
        (
            json!({"name": "b", "url": closed, "apiKey": "hunter2"}),
            "unreachable",
            false,
            Value::Null,
        ),
    ] {
        let (status, body, raw) = test(indexer.clone()).await;
        assert_eq!(status, "HTTP/1.1 200 OK", "{indexer} {raw}");
        assert_eq!(body["outcome"], outcome, "{indexer} {raw}");
        assert_eq!(body["reachable"], json!(reachable), "{indexer} {raw}");
        assert_eq!(body["keyAccepted"], key_accepted, "{indexer} {raw}");
        assert!(
            !raw.contains("hunter2") && !raw.contains("127.0.0.1"),
            "{raw}"
        );
    }
    for refused in [
        json!({"name": "a", "url": "not a url", "apiKey": "k"}),
        json!({"name": "nobody", "url": url, "apiKey": "********"}),
    ] {
        let (status, _, _) = test(refused).await;
        assert_eq!(status, "HTTP/1.1 400 Bad Request");
    }

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// #1136: a saved Arr gets neodysk as its download client once, and never a second one.
#[tokio::test]
async fn an_arr_gets_one_download_client() {
    use axum::http::Method;

    let clients: Arc<Mutex<Vec<Value>>> = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let arr_url = format!("http://{}", listener.local_addr().unwrap());
    let held = Arc::clone(&clients);
    let arr = axum::Router::new().fallback(move |req: Request| {
        let held = Arc::clone(&held);
        async move {
            let (method, path) = (req.method().clone(), req.uri().path().to_owned());
            Json(match path.as_str() {
                "/api/v3/system/status" => json!({ "appName": "Sonarr", "version": "4.0.0" }),
                "/api/v3/downloadclient/schema" => json!([{
                    "implementation": "Sabnzbd",
                    "fields": [
                        { "name": "host" }, { "name": "port" }, { "name": "useSsl" },
                        { "name": "urlBase" }, { "name": "apiKey" }, { "name": "tvCategory" },
                    ],
                }]),
                "/api/v3/downloadclient" if method == Method::POST => {
                    let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                        .await
                        .unwrap();
                    let mut client: Value = serde_json::from_slice(&body).unwrap();
                    client["id"] = json!(7);
                    held.lock().unwrap().push(client.clone());
                    client
                }
                "/api/v3/downloadclient" => Value::from(held.lock().unwrap().clone()),
                _ => json!([]),
            })
        }
    });
    tokio::spawn(async move { axum::serve(listener, arr).await });

    let (addr, cancel, server, _) = start().await;
    let id = "00000000-0000-4000-8000-000000000001";
    let (_, view) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    let view: Value = serde_json::from_str(&view).unwrap();
    let changes = json!({ "arr_instances": [{ "id": id, "name": "s", "profile": "sonarr", "url": arr_url, "api_key": "k" }] });
    let patch = json!({ "revision": view["revision"], "changes": changes }).to_string();
    let saved = status(addr, &admin_request("PATCH", "/api/v1/settings", &patch)).await;
    assert!(saved.contains("200"), "{saved}");

    let path = format!("/api/v1/arr/{id}/download-client");
    let add = |category: &str| {
        let body = json!({ "host": "neodysk", "port": 3000, "use_ssl": false, "url_base": "", "category": category });
        admin_request("POST", &path, &body.to_string())
    };
    let (line, body) = send(addr, &add("nope")).await;
    assert!(line.contains("400"), "{line} {body}");
    let (line, body) = send(addr, &add("tv")).await;
    assert!(line.contains("200"), "{line} {body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({ "created": true, "name": "neodysk" })
    );
    assert!(!body.contains("sabkey"), "{body}");
    let (_, body) = send(addr, &add("tv")).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({ "created": false, "name": "neodysk" })
    );
    assert_eq!(clients.lock().unwrap().len(), 1);

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// #1141: one request acts on several queue or history entries and answers per id.
#[tokio::test]
async fn queue_actions_answer_per_id() {
    let (addr, cancel, server, _) = start().await;
    let act = |action: &str, ids: &[String]| {
        admin_request(
            "POST",
            "/api/v1/queue/actions",
            &json!({ "action": action, "ids": ids }).to_string(),
        )
    };
    // Held, so the upload stays waiting.
    let pause = admin_request("PUT", "/api/v1/queue/paused", r#"{"paused":true}"#);
    assert!(status(addr, &pause).await.contains("200"));
    let upload = format!(
        "--x\r\nContent-Disposition: form-data; name=\"nzb\"; filename=\"a.nzb\"\r\n\r\n{NZB}\r\n--x--\r\n"
    );
    let request = format!(
        "POST /api/v1/queue HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Api-Key: adminkey\r\n\
         Content-Type: multipart/form-data; boundary=x\r\nContent-Length: {}\r\n\r\n{upload}",
        upload.len()
    );
    let (line, body) = send(addr, &request).await;
    assert!(line.contains("201"), "{line} {body}");
    let job = serde_json::from_str::<Value>(&body).unwrap()["ids"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let unknown = "00000000-0000-4000-8000-000000000001".to_owned();

    for action in ["pause", "resume", "remove_queued"] {
        let (line, body) = send(
            addr,
            &act(action, &[job.clone(), unknown.clone(), job.clone()]),
        )
        .await;
        assert!(line.contains("200"), "{action}: {line} {body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["applied"], 1, "{action}: {body}");
        assert_eq!(
            body["failed"].as_array().unwrap().len(),
            1,
            "{action}: {body}"
        );
        assert_eq!(body["failed"][0]["id"], unknown.as_str(), "{action}");
    }
    let history = admin_request(
        "POST",
        "/api/v1/history/remove",
        &json!({ "ids": [unknown] }).to_string(),
    );
    for request in [act("retry", std::slice::from_ref(&unknown)), history] {
        let (_, body) = send(addr, &request).await;
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["applied"], 0, "{body}");
        assert!(body["failed"][0]["error"].is_string(), "{body}");
    }
    let many = vec![unknown; 1001];
    let (line, _) = send(addr, &act("retry", &many)).await;
    assert!(line.contains("400"), "{line}");

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// TMDB and one Newznab indexer in one server; `queries` keeps what the indexer was asked.
async fn serve_titles(queries: Arc<std::sync::Mutex<Vec<String>>>) -> SocketAddr {
    use axum::extract::RawQuery;
    use axum::routing::get;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rss = concat!(
        r#"<?xml version="1.0"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>"#,
        r#"<item><title>Paper.Harbor.S01E02.720p.WEB-DL</title><guid>a</guid><link>http://nzb.example/a.nzb</link><enclosure url="http://nzb.example/a.nzb" length="1000"/></item>"#,
        r#"<item><title>Paper.Harbor.S01E02.2160p.WEB-DL</title><guid>b</guid><link>http://nzb.example/b.nzb</link><enclosure url="http://nzb.example/b.nzb" length="9000"/></item>"#,
        r#"</channel></rss>"#
    );
    let app = axum::Router::new()
        .route(
            "/api",
            get(move |RawQuery(query): RawQuery| {
                queries.lock().unwrap().push(query.unwrap_or_default());
                async move { rss }
            }),
        )
        .route(
            "/3/search/multi",
            get(|| async {
                r#"{"results":[{"id":9,"media_type":"tv","name":"Paper Harbor","first_air_date":"2031-01-01","poster_path":"/p.jpg"}]}"#
            }),
        )
        .route(
            "/3/tv/9/external_ids",
            get(|| async { r#"{"imdb_id":"tt0000009"}"# }),
        )
        .route("/img/p.jpg", get(|| async { "jpeg bytes" }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

#[tokio::test]
async fn the_title_search_lists_the_releases_the_addon_lists() {
    let queries = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mock = serve_titles(Arc::clone(&queries)).await;
    let env = [
        ("INFINIDYSK_TMDB_URL", format!("http://{mock}/3")),
        ("INFINIDYSK_TMDB_IMAGE_URL", format!("http://{mock}/img")),
        ("INFINIDYSK__SEARCH__RESOLVERS_ENABLED", "false".to_owned()),
        (
            "INFINIDYSK__INDEXERS__INDEXERS",
            format!(r#"[{{"name":"a","url":"http://{mock}","apiKey":"k","enabled":true}}]"#),
        ),
        (
            "INFINIDYSK__PROFILES__PROFILES",
            r#"[{"token":"tok","name":"P"}]"#.to_owned(),
        ),
    ];

    // Off without a key: nothing is sent anywhere.
    let (addr, cancel, server, _) = start_with(None, env.clone()).await;
    let get = |path: &str| admin_request("GET", path, "");
    let (head, _) = send(addr, &get("/api/v1/titles?q=paper")).await;
    assert!(head.starts_with("HTTP/1.1 409"), "{head}");
    cancel.cancel();
    server.await.unwrap().unwrap();

    let mut env = env.to_vec();
    env.push(("INFINIDYSK__SEARCH__TMDB_API_KEY", "k3y".to_owned()));
    let (addr, cancel, server, _) = start_with(None, env).await;

    let (_, body) = send(addr, &get("/api/v1/settings")).await;
    assert!(!body.contains("k3y"), "the key is masked");

    let (head, body) = send(addr, &get("/api/v1/titles?q=paper")).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {body}");
    let found: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(found["titles"][0]["name"], "Paper Harbor");
    assert_eq!(found["titles"][0]["kind"], "series");

    let (head, body) = send(addr, &get("/api/v1/titles/poster/p.jpg")).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, "jpeg bytes");

    let (head, body) = send(
        addr,
        &get("/api/v1/titles/releases?kind=series&id=9&season=1&episode=2&profile=tok"),
    )
    .await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {body}");
    let releases: Value = serde_json::from_str(&body).unwrap();
    let titles = |list: &Value, field: &str| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|r| r[field].as_str().unwrap().to_owned())
            .collect()
    };
    let ours = titles(&releases["results"], "title");
    assert_eq!(ours.len(), 2, "{body}");
    assert_eq!(releases["results"][0]["resolution"], "2160p");
    let asked = queries.lock().unwrap().join("\n");
    assert!(asked.contains("season=1"), "{asked}");
    assert!(asked.contains("imdbid=0000009"), "{asked}");

    // The addon names the same releases in the same order.
    let (_, body) = send(
        addr,
        &get("/adapters/addon/tok/stream/series/tt0000009:1:2.json"),
    )
    .await;
    let streams: Value = serde_json::from_str(&body).unwrap();
    let listed = streams["streams"].as_array().unwrap();
    assert!(!listed.is_empty(), "{body}");
    for (stream, title) in listed.iter().zip(&ours) {
        assert!(stream.to_string().contains(title.as_str()), "{stream}");
    }

    let (head, _) = send(
        addr,
        &get("/api/v1/titles/releases?kind=series&id=9&profile=tok"),
    )
    .await;
    assert!(head.starts_with("HTTP/1.1 400"), "{head}");
    let (head, _) = send(
        addr,
        &get("/api/v1/titles/releases?kind=series&id=9&season=1&profile=nope"),
    )
    .await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// #1258: the server asks for a key, saves it at once and never replaces one.
#[tokio::test]
async fn an_availability_key_is_created_once_and_kept() {
    let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", service.local_addr().unwrap());
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = service.accept().await {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut request = [0; 2048];
            let _ = socket.read(&mut request).await;
            let body = r#"{"id":1,"name":"neodysk","token":"new-service-key"}"#;
            let reply = format!(
                "HTTP/1.1 201 Created\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let (addr, cancel, server, _) =
        start_with(None, [("INFINIDYSK__SEARCH__AVAILABILITY_URL", url)]).await;

    let create = admin_request("POST", "/api/v1/search/availability-key", "");
    let (status, body) = send(addr, &create).await;
    assert!(status.contains("200"), "{status} {body}");
    assert!(
        !body.contains("new-service-key"),
        "the key is masked: {body}"
    );
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        saved["settings"]["search"]["availability_api_key"], "********",
        "{body}"
    );

    let (status, body) = send(addr, &create).await;
    assert!(status.contains("400"), "{status} {body}");
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);

    cancel.cancel();
    server.await.unwrap().unwrap();
}

/// After a migration adds an index, `SQLite` analyses the whole table and holds the write
/// lock. On a large library that outlasts the busy timeout, and a startup write that times
/// out ends the process. So the statistics are complete before startup tasks write.
#[tokio::test]
async fn statistics_are_refreshed_before_startup_tasks_write() {
    use sqlx::Connection as _;

    let path = std::env::temp_dir().join(format!("infinidysk-app-{}.sqlite", ItemId::new()));
    let url = format!("sqlite:{}", path.display());
    let db = infinidysk_db::Db::connect(&url).await.unwrap();
    db.close().await;
    let mut conn = sqlx::SqliteConnection::connect(&url).await.unwrap();
    // As right after the migration, only the new index has no statistics. Every setting
    // startup stores notes whether the index has them by then.
    sqlx::raw_sql(
        "ANALYZE;
         DELETE FROM sqlite_stat1 WHERE idx = 'items_health_work';
         CREATE TABLE seen (analyzed INTEGER NOT NULL);
         CREATE TRIGGER note_statistics AFTER INSERT ON config BEGIN
             INSERT INTO seen SELECT EXISTS (
                 SELECT 1 FROM sqlite_stat1 WHERE idx = 'items_health_work');
         END;",
    )
    .execute(&mut conn)
    .await
    .unwrap();

    let (addr, cancel, server, _) = launch_at(path, None, [], false).await;
    let (code, body) = send(addr, &admin_request("GET", "/api/v1/settings", "")).await;
    assert_eq!(code, "HTTP/1.1 200 OK", "{body}");
    let seen: Vec<i64> = sqlx::query_scalar("SELECT analyzed FROM seen")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert!(!seen.is_empty(), "startup stored nothing");
    assert!(seen.iter().all(|analyzed| *analyzed == 1), "{seen:?}");
    conn.close().await.unwrap();
    cancel.cancel();
    server.await.unwrap().unwrap();
}
