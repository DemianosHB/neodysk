//! Watchlists (#800): a list is read, each title is handled once, the first read skips what
//! was already there unless asked, a title nothing is found for is given up after a few tries,
//! and a removed source is forgotten.

#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use futures_util::future::BoxFuture;
use infinidysk::config::{Secret, WatchlistKind, WatchlistSource};
use infinidysk::watchlists::item::ListItem;
use infinidysk::watchlists::{Endpoints, Handled, Handler, Watchlists};
use infinidysk_db::Db;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone)]
struct Served {
    body: Arc<Mutex<String>>,
    status: Arc<Mutex<u16>>,
}

async fn serve(served: Served) -> SocketAddr {
    async fn list(State(s): State<Served>) -> (StatusCode, String) {
        let status = StatusCode::from_u16(*s.status.lock().unwrap()).unwrap();
        (status, s.body.lock().unwrap().clone())
    }
    let app = Router::new()
        .route("/lists/{user}/{name}/items", get(list))
        .with_state(served);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

fn movies(ids: &[&str]) -> String {
    let rows: Vec<String> = ids
        .iter()
        .map(|id| format!(r#"{{"title":"Film {id}","imdb_id":"{id}","release_year":2020}}"#))
        .collect();
    format!(r#"{{"movies":[{}],"shows":[]}}"#, rows.join(","))
}

struct Fake {
    answer: Mutex<Handled>,
    calls: AtomicUsize,
}

impl Handler for Fake {
    fn handle<'a>(&'a self, _: &'a WatchlistSource, _: &'a ListItem) -> BoxFuture<'a, Handled> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
}

fn fake(answer: Handled) -> Arc<Fake> {
    Arc::new(Fake {
        answer: Mutex::new(answer),
        calls: AtomicUsize::new(0),
    })
}

async fn db() -> Db {
    Db::connect(&format!(
        "sqlite:{}",
        std::env::temp_dir()
            .join(format!("infinidysk-watchlists-{}.sqlite", Uuid::new_v4()))
            .display()
    ))
    .await
    .unwrap()
}

fn source(backlog: bool, limit: u32) -> WatchlistSource {
    WatchlistSource {
        id: "wl".to_owned(),
        kind: WatchlistKind::Mdblist,
        name: "list".to_owned(),
        profile_token: "p".to_owned(),
        list: "me/watch".to_owned(),
        mdblist_api_key: Secret("key".to_owned()),
        backlog,
        limit_per_run: limit,
        ..WatchlistSource::default()
    }
}

async fn setup() -> (Arc<Watchlists>, Db, Served) {
    let served = Served {
        body: Arc::new(Mutex::new(movies(&[]))),
        status: Arc::new(Mutex::new(200)),
    };
    let addr = serve(served.clone()).await;
    let db = db().await;
    let endpoints = Endpoints {
        mdblist: format!("http://{addr}"),
        ..Endpoints::default()
    };
    (
        Arc::new(Watchlists::with_endpoints(db.clone(), endpoints)),
        db,
        served,
    )
}

async fn states(db: &Db) -> Vec<(String, String)> {
    let mut rows: Vec<_> = db
        .watchlist_items("wl", 100)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.item_key, r.state))
        .collect();
    rows.sort();
    rows
}

#[tokio::test]
async fn the_first_read_skips_what_was_there_and_later_titles_are_handled_once() {
    let (lists, db, served) = setup().await;
    let handler = fake(Handled::Ready);
    let cancel = CancellationToken::new();
    let src = source(false, 20);
    *served.body.lock().unwrap() = movies(&["tt0000001", "tt0000002"]);
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 0);
    assert!(states(&db).await.iter().all(|(_, s)| s == "skipped"));

    *served.body.lock().unwrap() = movies(&["tt0000001", "tt0000002", "tt0000003"]);
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 1);
    let rows = states(&db).await;
    assert!(rows.contains(&("imdb:tt0000003".to_owned(), "ready".to_owned())));
}

#[tokio::test]
async fn a_backlog_is_worked_off_at_most_the_cap_per_run() {
    let (lists, db, served) = setup().await;
    let handler = fake(Handled::Queued);
    let cancel = CancellationToken::new();
    let src = source(true, 2);
    *served.body.lock().unwrap() = movies(&["tt0000001", "tt0000002", "tt0000003"]);
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 2);
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 3);
    assert!(states(&db).await.iter().all(|(_, s)| s == "queued"));
}

#[tokio::test]
async fn a_title_nothing_is_found_for_waits_a_day_before_the_next_try() {
    let (lists, db, served) = setup().await;
    let handler = fake(Handled::NotFound);
    let cancel = CancellationToken::new();
    let src = source(true, 20);
    *served.body.lock().unwrap() = movies(&["tt0000001"]);
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 1);
    assert_eq!(states(&db).await[0].1, "not_found");
    // An explicit retry puts it back to be tried at the next run.
    assert!(db.watchlist_retry("wl", "imdb:tt0000001").await.unwrap());
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_refused_key_fails_the_run_and_a_removed_source_is_forgotten() {
    let (lists, db, served) = setup().await;
    let handler = fake(Handled::Ready);
    let cancel = CancellationToken::new();
    let src = source(true, 20);
    *served.status.lock().unwrap() = 403;
    let error = lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap_err();
    assert!(!error.to_string().contains("key"), "{error}");
    *served.status.lock().unwrap() = 200;
    *served.body.lock().unwrap() = movies(&["tt0000001"]);
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(db.watchlist_source_ids().await.unwrap(), ["wl"]);

    // The scheduler forgets a source that left the settings.
    let handler: Arc<dyn Handler> = handler;
    lists.run_due(&[], &handler, Instant::now(), &cancel).await;
    let store = infinidysk::config::ConfigStore::load(db.clone(), Vec::new())
        .await
        .unwrap();
    let config = Arc::new(tokio::sync::RwLock::new(store));
    let run = tokio::spawn(Arc::clone(&lists).run(config, handler, cancel.clone()));
    lists.wake();
    for _ in 0..50 {
        if db.watchlist_source_ids().await.unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    cancel.cancel();
    run.await.unwrap();
    assert_eq!(db.watchlist_items("wl", 100).await.unwrap().len(), 0);
}

#[tokio::test]
async fn tokens_are_kept_until_disconnected_and_unseen_titles_are_pruned() {
    let db = db().await;
    assert!(db.watchlist_auth("wl").await.unwrap().is_none());
    let auth = infinidysk_db::WatchlistAuthRow {
        access_token: "a".to_owned(),
        refresh_token: "r".to_owned(),
        expires_at: 5,
    };
    db.set_watchlist_auth("wl", &auth, 1).await.unwrap();
    assert_eq!(
        db.watchlist_auth("wl")
            .await
            .unwrap()
            .unwrap()
            .refresh_token,
        "r"
    );
    db.clear_watchlist_auth("wl").await.unwrap();
    assert!(db.watchlist_auth("wl").await.unwrap().is_none());

    db.watchlist_seen("wl", "imdb:tt1", "Old", "movie", 10)
        .await
        .unwrap();
    db.watchlist_seen("wl", "imdb:tt2", "New", "movie", 100)
        .await
        .unwrap();
    assert_eq!(db.watchlist_prune("wl", 50).await.unwrap(), 1);
    assert_eq!(db.watchlist_items("wl", 100).await.unwrap().len(), 1);
}

/// A fake Plex: the PIN is approved on the second check, the watchlist needs the token.
async fn plex() -> (SocketAddr, Arc<AtomicUsize>) {
    use axum::Json;
    use axum::extract::Path;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use serde_json::{Value, json};

    let checks = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&checks);
    let app = Router::new()
        .route(
            "/api/v2/pins",
            post(|| async { Json(json!({"id": 42, "code": "ABCD", "expiresIn": 600})) }),
        )
        .route(
            "/api/v2/pins/{id}",
            get(move |Path(id): Path<String>| {
                let seen = Arc::clone(&seen);
                async move {
                    if id != "42" {
                        return (StatusCode::NOT_FOUND, Json(Value::Null));
                    }
                    let token = (seen.fetch_add(1, Ordering::SeqCst) >= 1).then_some("tok");
                    (StatusCode::OK, Json(json!({"id": 42, "authToken": token})))
                }
            }),
        )
        .route(
            "/library/sections/watchlist/all",
            get(|headers: HeaderMap| async move {
                if headers.get("x-plex-token").and_then(|v| v.to_str().ok()) != Some("tok") {
                    return (StatusCode::UNAUTHORIZED, Json(Value::Null));
                }
                (
                    StatusCode::OK,
                    Json(json!({"MediaContainer": {"totalSize": 2, "Metadata": [
                        {"type": "movie", "title": "Film", "year": 2020,
                         "Guid": [{"id": "imdb://tt0000009"}]},
                        {"type": "show", "title": "Show",
                         "Guid": [{"id": "tvdb://77"}]},
                    ]}})),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, checks)
}

#[tokio::test]
async fn a_plex_login_by_pin_unlocks_the_watchlist() {
    let (addr, _) = plex().await;
    let db = db().await;
    let lists = Arc::new(Watchlists::with_endpoints(
        db.clone(),
        Endpoints {
            plex: format!("http://{addr}"),
            plex_discover: format!("http://{addr}"),
            ..Endpoints::default()
        },
    ));
    let src = WatchlistSource {
        kind: WatchlistKind::Plex,
        ..source(true, 20)
    };
    let handler = fake(Handled::Ready);
    let cancel = CancellationToken::new();

    // Not connected yet: the run says so instead of reading anything.
    let error = lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("reconnect"), "{error}");

    let start = lists.connect_start(&src).await.unwrap();
    assert_eq!(
        (start.user_code.as_str(), start.verification_url.as_str()),
        ("ABCD", "https://plex.tv/link")
    );
    assert_eq!(lists.connect_poll(&src).await.unwrap(), "pending");
    assert_eq!(lists.connect_poll(&src).await.unwrap(), "connected");
    assert_eq!(
        db.watchlist_auth("wl").await.unwrap().unwrap().access_token,
        "tok"
    );

    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    // The show has no IMDb id; it is remembered by its TVDB id.
    let rows = states(&db).await;
    assert!(
        rows.contains(&("imdb:tt0000009".to_owned(), "ready".to_owned())),
        "{rows:?}"
    );
    assert!(
        rows.contains(&("tvdb:77".to_owned(), "ready".to_owned())),
        "{rows:?}"
    );
}
