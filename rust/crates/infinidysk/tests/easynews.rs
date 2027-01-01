//! Easynews as a search source (#1262), against a loopback stub. Its own file: the known
//! accounts are process-wide, so a parallel test loading other settings would drop them.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infinidysk::auth::Auth;
use infinidysk::config::ConfigStore;
use infinidysk::forkctx::AppForkContext;
use infinidysk::search;
use infinidysk_core::ItemId;
use infinidysk_db::Db;
use infinidysk_forkapi::search::Search;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tower::ServiceExt;

struct Reply {
    code: StatusCode,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn send(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)]) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let code = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply { code, body }
}

/// [`build_app_with_indexers`] with more environment settings.
async fn build_app_with_env(
    indexers_json: &str,
    profiles_json: &str,
    more_env: &[(&str, &str)],
) -> (Router, Arc<Search>) {
    let path = std::env::temp_dir().join(format!("infinidysk-search-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let env = [
        (
            "INFINIDYSK__AUTH__API_KEY".to_owned(),
            "adminkey".to_owned(),
        ),
        (
            "INFINIDYSK__AUTH__SESSION_KEY".to_owned(),
            "signing".to_owned(),
        ),
        ("INFINIDYSK__SAB__API_KEY".to_owned(), "sabkey".to_owned()),
        (
            "INFINIDYSK__SEARCH__RESOLVERS_ENABLED".to_owned(),
            "false".to_owned(),
        ),
        (
            "INFINIDYSK__INDEXERS__INDEXERS".to_owned(),
            indexers_json.to_owned(),
        ),
        (
            "INFINIDYSK__PROFILES__PROFILES".to_owned(),
            profiles_json.to_owned(),
        ),
    ];
    let mut env = env.to_vec();
    env.extend(
        more_env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone()).unwrap(),
    );
    let auth = Arc::new(Auth::load(db.clone(), Arc::clone(&config)).await.unwrap());
    let settings = config.read().await.settings().clone();
    let service = Arc::new(search::service_from_settings(&settings));
    // #316: the addon profile picks persist, so the tests install the database like the app.
    service.install_db(db, jiff::Span::new().hours(24));
    let ctx = Arc::new(AppForkContext::new(
        config,
        auth,
        Arc::clone(&service),
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        notifier,
    ));
    let state = infinidysk_forkapi::search::build_with_service(ctx, service);
    (
        infinidysk_forkapi::search::router(Arc::clone(&state)),
        state,
    )
}

const PROFILES: &str = r#"[{"token":"tok","name":"My Profile"}]"#;

/// Loopback Easynews: a search answer, and the NZB for the form `POST`. Records each
/// request with its body.
async fn easynews_server() -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let t = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let t = t.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let head = loop {
                    let Ok(n @ 1..) = sock.read(&mut tmp).await else {
                        return;
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                        .unwrap_or(0_usize);
                    if body.len() >= length {
                        break head.to_owned();
                    }
                };
                t.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                let body = if head.starts_with("POST /2.0/api/dl-nzb ") {
                    "<nzb>stub</nzb>"
                } else {
                    r#"{"data":[{"0":"abc","10":"Dune.2024.1080p.WEB","11":".mkv","rawSize":900000000,"sig":"xyz"}]}"#
                };
                let out = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(out.as_bytes()).await;
            });
        }
    });
    (addr, seen)
}

/// #1262: an account is searched with its credentials, and the link of a result fetches
/// the NZB with the form `POST`, without credentials in the link.
#[tokio::test]
async fn an_easynews_account_is_searched_and_its_nzb_fetched() {
    let (addr, seen) = easynews_server().await;
    let indexers = format!(
        r#"[{{"name":"e","url":"http://{addr}","username":"someone","apiKey":"secretpass","enabled":true}}]"#
    );
    let (app, _state) = build_app_with_env(&indexers, PROFILES, &[]).await;

    let reply = send(
        &app,
        "GET",
        "/api/search-indexers?q=Dune",
        &[("x-api-key", "adminkey")],
    )
    .await;
    assert_eq!(reply.code, StatusCode::OK, "{}", reply.text());
    let listed = reply.text();
    assert!(listed.contains("Dune.2024.1080p.WEB"), "{listed}");
    assert!(!listed.contains("secretpass"), "{listed}");

    let search = seen.lock().unwrap()[0].clone();
    assert!(
        search.starts_with("GET /2.0/search/solr-search/?"),
        "{search}"
    );
    assert!(search.contains("gps=Dune"), "{search}");
    // base64 of "someone:secretpass"
    assert!(
        search.contains("Basic c29tZW9uZTpzZWNyZXRwYXNz"),
        "{search}"
    );

    let link =
        format!("http://{addr}/2.0/api/dl-nzb?hash=abc&name=Dune.2024.1080p.WEB&ext=.mkv&sig=xyz");
    let fetched = infinidysk_http::get_policed(
        &infinidysk_http::PolicedGet {
            url: &link,
            user_agent: "test",
            skip_tls_verification: false,
            proxy: None,
            policy: &infinidysk_http::policy::Policy::default(),
            trusted_host: Some("127.0.0.1"),
            max_bytes: 1000,
            timeout: std::time::Duration::from_secs(10),
            on_refusal: None,
        },
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(fetched.as_deref(), Some(b"<nzb>stub</nzb>".as_slice()));
    let post = seen.lock().unwrap().last().unwrap().clone();
    assert!(post.starts_with("POST /2.0/api/dl-nzb "), "{post}");
    assert!(post.contains("Basic c29tZW9uZTpzZWNyZXRwYXNz"), "{post}");
    assert!(
        post.ends_with("autoNZB=1&0%26sig%3Dxyz=abc%7CRHVuZS4yMDI0LjEwODBwLldFQg%3ALm1rdg&nameZipQ0=Dune.2024.1080p.WEB"),
        "{post}"
    );
}
