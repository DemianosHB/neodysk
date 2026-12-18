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

/// A fake Overseerr serving `pages` of approved requests to the key `seerrkey`; records the
/// query of every read.
async fn seerr(pages: Vec<serde_json::Value>) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    use axum::extract::RawQuery;
    use axum::http::HeaderMap;
    use serde_json::json;

    let queries = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&queries);
    let total: usize = pages
        .iter()
        .filter_map(|p| p.as_array())
        .map(Vec::len)
        .sum();
    let pages = Arc::new(pages);
    let app = Router::new().route(
        "/api/v1/request",
        get(move |headers: HeaderMap, RawQuery(query): RawQuery| {
            let (seen, pages) = (Arc::clone(&seen), Arc::clone(&pages));
            async move {
                if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("seerrkey") {
                    return (StatusCode::UNAUTHORIZED, axum::Json(json!({})));
                }
                let query = query.unwrap_or_default();
                let skip: usize = query
                    .split('&')
                    .find_map(|p| p.strip_prefix("skip="))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                seen.lock().unwrap().push(query);
                let page = pages.get(skip / 100).cloned().unwrap_or_else(|| json!([]));
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "pageInfo": {"pages": pages.len(), "results": total},
                        "results": page,
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, queries)
}

fn seerr_source(addr: SocketAddr, key: &str) -> WatchlistSource {
    WatchlistSource {
        kind: WatchlistKind::Seerr,
        list: String::new(),
        mdblist_api_key: Secret::default(),
        seerr_url: format!("http://{addr}"),
        seerr_api_key: Secret(key.to_owned()),
        ..source(true, 20)
    }
}

#[tokio::test]
async fn approved_requests_are_handled_per_request_and_season() {
    use serde_json::json;

    let first: Vec<serde_json::Value> = (1..=100)
        .map(|id| json!({"id": id, "type": "movie", "media": {"tmdbId": id + 1000}}))
        .collect();
    let second = json!([
        // Two requests for one show, for different seasons: neither swallows the other.
        {"id": 201, "type": "tv", "media": {"tmdbId": 7, "tvdbId": 8},
         "seasons": [{"seasonNumber": 1}, {"seasonNumber": 2}]},
        {"id": 202, "type": "tv", "media": {"tmdbId": 7, "tvdbId": 8},
         "seasons": [{"seasonNumber": 3}]},
        {"id": 203, "type": "movie", "is4k": true, "media": {"tmdbId": 9}},
    ]);
    let (addr, queries) = seerr(vec![json!(first), second]).await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let handler = fake(Handled::Queued);
    let cancel = CancellationToken::new();
    let src = WatchlistSource {
        limit_per_run: 100,
        ..seerr_source(addr, "seerrkey")
    };
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();

    let queries = queries.lock().unwrap().clone();
    assert_eq!(queries.len(), 2, "{queries:?}");
    assert!(queries[0].contains("filter=approved"), "{queries:?}");
    assert!(queries[0].contains("sortDirection=desc"), "{queries:?}");
    assert!(queries[1].contains("skip=100"), "{queries:?}");
    let rows = db.watchlist_items("wl", 500).await.unwrap();
    let keys: Vec<&str> = rows.iter().map(|r| r.item_key.as_str()).collect();
    for key in [
        "seerr:1",
        "seerr:100",
        "seerr:201:s1",
        "seerr:201:s2",
        "seerr:202:s3",
    ] {
        assert!(keys.contains(&key), "{key}: {keys:?}");
    }
    assert!(!keys.contains(&"seerr:203"), "4K requests are skipped");
    assert_eq!(rows.len(), 103);
    // The run handles at most `limit_per_run` titles (first seen first, then by key); the
    // rest wait for the next run.
    assert_eq!(handler.calls.load(Ordering::SeqCst), 100);
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 103);
    let titled = db.watchlist_items("wl", 500).await.unwrap();
    assert!(titled.iter().all(|r| r.state == "queued"));
    assert!(titled.iter().any(|r| r.item_key == "seerr:201:s2"
        && r.title == "Request #201 (TMDB 7), season 2"
        && r.media_type == "show"));
}

#[tokio::test]
async fn a_refused_seerr_key_is_named_as_such() {
    let (addr, _) = seerr(Vec::new()).await;
    let lists = Arc::new(Watchlists::new(db().await));
    let error = lists
        .run_source(
            &seerr_source(addr, "wrong"),
            fake(Handled::Ready).as_ref(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("refused the API key"), "{error}");
    assert!(!error.to_string().contains("wrong"), "{error}");
}

#[tokio::test]
async fn the_connection_test_counts_the_approved_requests() {
    use infinidysk::watchlists::seerr::Seerr;
    use serde_json::json;

    let first: Vec<serde_json::Value> = (1..=100)
        .map(|id| json!({"id": id, "type": "movie", "media": {"tmdbId": id}}))
        .collect();
    let second = json!([{"id": 101, "type": "movie", "media": {"tmdbId": 101}}]);
    let (addr, queries) = seerr(vec![json!(first), second]).await;
    let base = format!("http://{addr}");
    let count = Seerr {
        base: &base,
        api_key: "seerrkey",
        keep_4k: false,
    }
    .check()
    .await
    .unwrap();
    assert_eq!(count, 101, "the whole list, from one page read");
    assert_eq!(queries.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_connection_test_names_a_refused_key_and_an_unreachable_host_without_either() {
    use infinidysk::watchlists::seerr::Seerr;

    let (addr, _) = seerr(Vec::new()).await;
    let base = format!("http://{addr}");
    let refused = Seerr {
        base: &base,
        api_key: "wrong-key",
        keep_4k: false,
    }
    .check()
    .await
    .unwrap_err()
    .to_string();
    assert!(refused.contains("refused the API key"), "{refused}");
    assert!(
        !refused.contains("wrong-key") && !refused.contains(&base),
        "{refused}"
    );

    // A port nothing listens on: bind one, then let it go.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let base = format!("http://{closed}");
    let unreachable = Seerr {
        base: &base,
        api_key: "seerrkey",
        keep_4k: false,
    }
    .check()
    .await
    .unwrap_err()
    .to_string();
    assert!(
        unreachable.contains("could not be reached"),
        "{unreachable}"
    );
    assert!(!unreachable.contains("seerrkey") && !unreachable.contains(&closed.to_string()));
}

/// Remembers which items it was asked to handle, 4K or not.
struct Recording(Mutex<Vec<(String, bool)>>);

impl Handler for Recording {
    fn handle<'a>(&'a self, _: &'a WatchlistSource, item: &'a ListItem) -> BoxFuture<'a, Handled> {
        self.0
            .lock()
            .unwrap()
            .push((item.key().unwrap_or_default(), item.is_4k));
        Box::pin(async { Handled::Queued })
    }
}

#[tokio::test]
async fn a_4k_request_is_handled_only_by_a_source_with_a_4k_profile() {
    use serde_json::json;

    let page = json!([
        {"id": 1, "type": "movie", "media": {"tmdbId": 1, "status": 3}},
        {"id": 2, "type": "movie", "is4k": true, "media": {"tmdbId": 2, "status": 5, "status4k": 3}},
        // The 4K copy is there already.
        {"id": 3, "type": "movie", "is4k": true, "media": {"tmdbId": 3, "status": 3, "status4k": 5}},
    ]);
    let (addr, _) = seerr(vec![page]).await;
    let lists = Arc::new(Watchlists::new(db().await));
    let cancel = CancellationToken::new();

    let without = Recording(Mutex::new(Vec::new()));
    lists
        .run_source(&seerr_source(addr, "seerrkey"), &without, &cancel)
        .await
        .unwrap();
    assert_eq!(*without.0.lock().unwrap(), [("seerr:1".to_owned(), false)]);

    let with_4k = WatchlistSource {
        id: "wl4k".to_owned(),
        profile_token_4k: "uhd".to_owned(),
        ..seerr_source(addr, "seerrkey")
    };
    let seen = Recording(Mutex::new(Vec::new()));
    lists.run_source(&with_4k, &seen, &cancel).await.unwrap();
    assert_eq!(
        *seen.0.lock().unwrap(),
        [("seerr:1".to_owned(), false), ("seerr:2".to_owned(), true)]
    );
}
