//! Warden fork feature over HTTP: the SAB-style routes under /api/*, the export/import
//! round-trip, and the dead-fingerprint quorum logic, all on a local sqlite database.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use infinidysk::auth::Auth;
use infinidysk::config::ConfigStore;
use infinidysk::forkctx::AppForkContext;
use infinidysk_core::ItemId;
use infinidysk_db::Db;
use infinidysk_forkapi::warden::{self, Warden};
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tower::ServiceExt;

const KEY: &str = "adminkey";

/// A well-formed v1 fingerprint: `wd1:` plus 32 lowercase hex digits.
fn fp(c: char) -> String {
    format!("wd1:{}", c.to_string().repeat(32))
}

async fn app() -> (Router, Arc<Warden>, Db) {
    let path = std::env::temp_dir().join(format!("infinidysk-warden-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    db.warden_ensure_local_source().await.unwrap();
    let env = [("INFINIDYSK__AUTH__API_KEY".to_owned(), KEY.to_owned())];
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let auth = Arc::new(Auth::load(db.clone(), Arc::clone(&config)).await.unwrap());
    let settings = config.read().await.settings().clone();
    let service = Arc::new(infinidysk::search::service_from_settings(&settings));
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone()).unwrap(),
    );
    let ctx = Arc::new(AppForkContext::new(
        config,
        auth,
        service,
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        notifier,
    ));
    let warden = warden::build(db.clone(), ctx);
    (warden::router(Arc::clone(&warden)), warden, db)
}

async fn send(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-api-key", KEY)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let code = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (code, body)
}

#[tokio::test]
async fn routes_require_the_api_key() {
    let (app, _, _) = app().await;
    let req = Request::builder()
        .uri("/api/get-warden")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let (code, body) = send(&app, "GET", "/api/get-warden", Value::Null).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["status"], true);
    assert_eq!(body["localCount"], 0);
    assert_eq!(body["sources"][0]["id"], "local");
}

#[tokio::test]
async fn source_lifecycle_over_http() {
    let (app, _, _) = app().await;

    let (code, body) = send(
        &app,
        "POST",
        "/api/warden-source-add",
        json!({"kind": "bogus", "name": "X"}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(body["status"], json!(false));

    let (code, body) = send(
        &app,
        "POST",
        "/api/warden-source-add",
        json!({"name": "  ", "url": "https://dead.example/list", "trust": "observe", "refreshHours": 9999}),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let id = body["id"].as_str().unwrap().to_owned();

    let (_, body) = send(&app, "GET", "/api/warden-sources", Value::Null).await;
    let added = body["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(added["name"], "Untitled", "blank name falls back");
    assert_eq!(added["trust"], "observe");
    assert_eq!(added["refreshHours"], 24 * 365, "clamped to the max");

    let (code, _) = send(
        &app,
        "POST",
        "/api/warden-source-update",
        json!({"id": "missing", "name": "x"}),
    )
    .await;
    assert_eq!(code, StatusCode::NOT_FOUND);

    let (code, body) = send(
        &app,
        "POST",
        "/api/warden-source-update",
        json!({"id": id, "enabled": false, "trust": "corroborate"}),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["status"], json!(true));

    let (code, _) = send(
        &app,
        "POST",
        "/api/warden-source-remove",
        json!({"id": "local"}),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::BAD_REQUEST,
        "the local source is protected"
    );

    let (code, body) = send(&app, "POST", "/api/warden-source-remove", json!({"id": id})).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["status"], json!(true));
}

#[tokio::test]
async fn export_import_roundtrip_and_rejections() {
    let (app, warden, db) = app().await;
    warden.mark_dead(Some(&fp('a'))).await;

    let (_, exported) = send(&app, "GET", "/api/warden-export", Value::Null).await;
    assert_eq!(exported["version"], 1);
    assert_eq!(exported["entries"].as_array().unwrap().len(), 1);

    let (code, body) = send(&app, "POST", "/api/warden-import", exported).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["status"], json!(true));
    assert_eq!(body["entries"], json!(1));
    assert_eq!(db.warden_local_count().await.unwrap(), 1);

    let (code, body) = send(&app, "POST", "/api/warden-import", json!({"nope": true})).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(body["status"], json!(false));

    let (code, body) = send(
        &app,
        "POST",
        "/api/warden-import",
        json!({"version": 2, "exportedAt": 0, "sources": [], "entries": []}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(body["status"], json!(false));

    let (_, bundle) = send(&app, "GET", "/api/warden-sources-export", Value::Null).await;
    assert_eq!(bundle["version"], 1);
    assert_eq!(bundle["sources"].as_array().unwrap().len(), 0);

    let (code, body) = send(
        &app,
        "POST",
        "/api/warden-sources-import",
        json!({
            "version": 1,
            "sources": [
                {"name": "One", "url": "https://one.example/w"},
                {"name": "Two", "url": "https://ONE.example/w", "trust": "observe"},
            ]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["status"], json!(true));
    assert_eq!(body["added"], json!(1));
    assert_eq!(body["skipped"], json!(1));

    let (code, _) = send(&app, "POST", "/api/warden-sources-import", json!([])).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);

    let (code, _) = send(
        &app,
        "POST",
        "/api/warden-sources-import",
        json!({"version": 2, "sources": []}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);

    for bad in [
        json!({"name": "", "url": "https://one.example/w"}),
        json!({"name": "One", "url": "not a url"}),
        json!({"name": "One", "url": "ftp://one.example/w"}),
        json!({"name": "One"}),
    ] {
        let (code, body) = send(
            &app,
            "POST",
            "/api/warden-sources-import",
            json!({"version": 1, "sources": [bad]}),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(body["status"], json!(false));
    }

    let too_many = json!({
        "version": 1,
        "sources": (0..1001)
            .map(|i| json!({"name": format!("S{i}"), "url": "https://one.example/w"}))
            .collect::<Vec<_>>()
    });
    let (code, _) = send(&app, "POST", "/api/warden-sources-import", too_many).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn dead_detection_uses_full_trust_quorum_and_the_cached_mirror() {
    let (_, warden, db) = app().await;
    let dead = fp('b');
    let alive = fp('c');

    assert!(!warden.is_dead_anywhere(Some(&dead)).await);
    assert!(!warden.is_dead_anywhere(None).await);
    assert!(!warden.is_dead_anywhere(Some("")).await);

    warden.mark_dead(Some("wd1:TOO-UPPERCASE")).await;
    assert!(
        !warden.is_dead_cached(Some("wd1:TOO-UPPERCASE")),
        "invalid fps are never marked"
    );

    warden.mark_dead(Some(&dead)).await;
    assert!(
        warden.is_dead_cached(Some(&dead)),
        "the mirror follows local marks"
    );
    assert!(
        warden.is_dead_anywhere(Some(&dead)).await,
        "local source is full trust"
    );
    assert!(!warden.is_dead_anywhere(Some(&alive)).await);

    db.warden_add_source(
        "s1",
        "remote",
        "One",
        Some("https://s1.example/w"),
        "corroborate",
        24,
    )
    .await
    .unwrap();
    db.warden_add_source(
        "s2",
        "remote",
        "Two",
        Some("https://s2.example/w"),
        "corroborate",
        24,
    )
    .await
    .unwrap();
    db.warden_set_source_entries("s1", &[(alive.clone(), 1, 1, "x".into())], 10, 1)
        .await
        .unwrap();
    assert!(
        !warden.is_dead_anywhere(Some(&alive)).await,
        "one corroboration is below quorum 2"
    );
    db.warden_set_source_entries("s2", &[(alive.clone(), 1, 1, "x".into())], 10, 1)
        .await
        .unwrap();
    assert!(
        warden.is_dead_anywhere(Some(&alive)).await,
        "two corroborations reach quorum"
    );
}

/// A minimal HTTP server that answers every request with a fixed warden bundle JSON.
async fn bundle_server(body: &'static str, etag: &'static str) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\netag: {etag}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    port
}

#[tokio::test]
async fn refresh_due_sources_fetches_bundles_and_marks_them_ok() {
    let (_, warden, db) = app().await;
    let dead = fp('d');
    let body =
        format!(r#"{{"entries":[{{"fp":"{dead}","deadAt":100,"n":2,"backbones":"a.example"}}]}}"#);
    let body: &'static str = Box::leak(body.into_boxed_str());
    let port = bundle_server(body, "\"v1\"").await;

    db.warden_add_source(
        "s1",
        "remote",
        "One",
        Some(&format!("http://127.0.0.1:{port}/w")),
        "corroborate",
        24,
    )
    .await
    .unwrap();
    warden
        .refresh_due_sources(&tokio_util::sync::CancellationToken::new())
        .await;

    let entries = db.warden_entries_of("s1").await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].fp, dead);
    assert_eq!(
        (entries[0].n, entries[0].backbones.as_str()),
        (2, "a.example")
    );
    let s = db
        .warden_get_sources()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == "s1")
        .unwrap();
    assert_eq!(s.status.as_deref(), Some("ok"));
    assert!(s.last_checked > 0);
    assert!(
        !warden.is_dead_anywhere(Some(&dead)).await,
        "one corroboration is below quorum 2"
    );

    // A source that cannot be reached is marked with the error, not ok.
    let dead_port = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    };
    db.warden_add_source(
        "s2",
        "remote",
        "Two",
        Some(&format!("http://127.0.0.1:{dead_port}/w")),
        "full",
        24,
    )
    .await
    .unwrap();
    warden
        .refresh_due_sources(&tokio_util::sync::CancellationToken::new())
        .await;
    let s2 = db
        .warden_get_sources()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == "s2")
        .unwrap();
    assert!(
        s2.status.unwrap_or_default().starts_with("error:"),
        "failed fetch records the error"
    );
}
