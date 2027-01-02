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

/// What the fake Simkl saw, and the account's last change.
#[derive(Clone)]
struct FakeSimkl {
    activity: Arc<Mutex<String>>,
    paths: Arc<Mutex<Vec<String>>>,
}

async fn simkl() -> (SocketAddr, FakeSimkl) {
    use axum::Json;
    use axum::extract::Request;
    use axum::routing::post;
    use serde_json::{Value, json};

    async fn read(State(s): State<FakeSimkl>, request: Request) -> (StatusCode, Json<Value>) {
        let path = request.uri().path().to_owned();
        let bearer = request.headers().get("authorization");
        if bearer.and_then(|v| v.to_str().ok()) != Some("Bearer sim") {
            return (StatusCode::UNAUTHORIZED, Json(Value::Null));
        }
        s.paths.lock().unwrap().push(path.clone());
        let answer = match path.as_str() {
            "/sync/activities" => json!({"all": s.activity.lock().unwrap().clone()}),
            "/sync/all-items/shows/plantowatch" => {
                json!({"shows": [{"show": {"title": "S", "ids": {"tvdb": "77"}}}]})
            }
            "/sync/all-items/movies/plantowatch" => {
                json!({"movies": [{"movie": {"title": "M", "ids": {"imdb": "tt0000009"}}}]})
            }
            "/sync/all-items/anime/plantowatch" => {
                json!({"anime": [{"show": {"title": "A", "ids": {"anilist": "42"}}}]})
            }
            _ => return (StatusCode::NOT_FOUND, Json(Value::Null)),
        };
        (StatusCode::OK, Json(answer))
    }

    let state = FakeSimkl {
        activity: Arc::new(Mutex::new("2027-01-01T00:00:00Z".to_owned())),
        paths: Arc::default(),
    };
    let app = Router::new()
        .route(
            "/oauth2/device",
            post(|body: String| async move {
                // A list is only read.
                assert!(!body.contains("write"), "{body}");
                Json(json!({"device_code": "d", "user_code": "WXYZ",
                    "verification_uri": "https://example.invalid/pin",
                    "expires_in": 900, "interval": 5}))
            }),
        )
        .route(
            "/oauth2/token",
            post(|| async {
                Json(json!({"access_token": "sim", "refresh_token": "r",
                    "expires_in": 604_800}))
            }),
        )
        .fallback(read)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, state)
}

#[tokio::test]
async fn a_simkl_list_is_read_again_only_after_the_account_changed() {
    let (addr, fake_simkl) = simkl().await;
    let db = db().await;
    let lists = Arc::new(Watchlists::with_endpoints(
        db.clone(),
        Endpoints {
            simkl: format!("http://{addr}"),
            ..Endpoints::default()
        },
    ));
    let src = WatchlistSource {
        kind: WatchlistKind::Simkl,
        simkl_client_id: "cid".to_owned(),
        ..source(true, 20)
    };
    let handler = fake(Handled::Ready);
    let cancel = CancellationToken::new();
    assert_eq!(
        lists.connect_start(&src).await.unwrap().verification_url,
        "https://example.invalid/pin"
    );
    assert_eq!(lists.connect_poll(&src).await.unwrap(), "connected");
    let reads = || {
        let paths = fake_simkl.paths.lock().unwrap();
        paths.iter().filter(|p| p.contains("all-items")).count()
    };

    for _ in 0..2 {
        lists
            .run_source(&src, handler.as_ref(), &cancel)
            .await
            .unwrap();
    }
    assert_eq!(reads(), 3);
    assert_eq!(
        states(&db).await,
        [
            ("anilist:42".to_owned(), "ready".to_owned()),
            ("imdb:tt0000009".to_owned(), "ready".to_owned()),
            ("tvdb:77".to_owned(), "ready".to_owned()),
        ]
    );

    "2027-01-02T00:00:00Z".clone_into(&mut fake_simkl.activity.lock().unwrap());
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(reads(), 6);
}

#[tokio::test]
async fn a_slow_down_holds_back_the_next_poll() {
    use axum::Json;
    use axum::routing::post;
    use serde_json::json;

    let polls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&polls);
    let app = Router::new()
        .route(
            "/oauth2/device",
            post(|| async {
                Json(json!({"device_code": "d", "user_code": "WXYZ",
                    "verification_uri": "https://example.invalid/pin",
                    "expires_in": 900, "interval": 5}))
            }),
        )
        .route(
            "/oauth2/token",
            post(move || {
                seen.fetch_add(1, Ordering::SeqCst);
                async { (StatusCode::BAD_REQUEST, Json(json!({"error": "slow_down"}))) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let lists = Watchlists::with_endpoints(
        db().await,
        Endpoints {
            simkl: format!("http://{addr}"),
            ..Endpoints::default()
        },
    );
    let src = WatchlistSource {
        kind: WatchlistKind::Simkl,
        simkl_client_id: "cid".to_owned(),
        ..source(true, 20)
    };
    lists.connect_start(&src).await.unwrap();
    for _ in 0..3 {
        assert_eq!(lists.connect_poll(&src).await.unwrap(), "pending");
    }
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn overlapping_polls_ask_the_service_once() {
    use axum::Json;
    use axum::routing::post;
    use serde_json::json;

    let polls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&polls);
    let app = Router::new()
        .route(
            "/oauth2/device",
            post(|| async {
                Json(json!({"device_code": "d", "user_code": "WXYZ",
                    "verification_uri": "https://example.invalid/pin",
                    "expires_in": 900, "interval": 5}))
            }),
        )
        .route(
            "/oauth2/token",
            post(move || {
                seen.fetch_add(1, Ordering::SeqCst);
                async {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "authorization_pending"})),
                    )
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let lists = Watchlists::with_endpoints(
        db().await,
        Endpoints {
            simkl: format!("http://{addr}"),
            ..Endpoints::default()
        },
    );
    let src = WatchlistSource {
        kind: WatchlistKind::Simkl,
        simkl_client_id: "cid".to_owned(),
        ..source(true, 20)
    };
    lists.connect_start(&src).await.unwrap();
    let (a, b) = tokio::join!(lists.connect_poll(&src), lists.connect_poll(&src));
    assert_eq!((a.unwrap(), b.unwrap()), ("pending", "pending"));
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_anilist_planning_list_needs_no_login() {
    use axum::Json;
    use axum::routing::post;
    use serde_json::{Value, json};

    let app = Router::new().route(
        "/",
        post(|Json(body): Json<Value>| async move {
            if body["variables"]["name"] != "me" {
                return (StatusCode::NOT_FOUND, Json(Value::Null));
            }
            let chunk = body["variables"]["chunk"].as_u64().unwrap_or(0);
            let entry = |id: u64, format: &str| {
                json!({"media": {"id": id, "format": format,
                    "title": {"english": null, "romaji": "R"}}})
            };
            // The same title again on a custom list.
            // A music video is neither a film nor a show.
            let lists = if chunk == 1 {
                json!([{"entries": [entry(1, "TV"), entry(3, "MUSIC")]},
                    {"entries": [entry(1, "TV")]}])
            } else {
                json!([{"entries": [entry(2, "MOVIE")]}])
            };
            (
                StatusCode::OK,
                Json(json!({"data": {"MediaListCollection":
                    {"hasNextChunk": chunk == 1, "lists": lists}}})),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let db = db().await;
    let lists = Watchlists::with_endpoints(
        db.clone(),
        Endpoints {
            anilist: format!("http://{addr}/"),
            ..Endpoints::default()
        },
    );
    let src = WatchlistSource {
        kind: WatchlistKind::Anilist,
        list: "me".to_owned(),
        ..source(true, 20)
    };
    let handler = fake(Handled::Ready);
    let cancel = CancellationToken::new();
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(handler.calls.load(Ordering::SeqCst), 2);

    let unknown = WatchlistSource {
        list: "nobody".to_owned(),
        ..src
    };
    let error = lists
        .run_source(&unknown, handler.as_ref(), &cancel)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("private"), "{error}");
}

/// A fake Overseerr serving `pages` of approved requests to the key `seerrkey`; records the
/// query of every read.
async fn seerr(pages: Vec<serde_json::Value>) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let (addr, queries, _) = seerr_declining(pages).await;
    (addr, queries)
}

/// The same fake, which also takes `POST /api/v1/request/{id}/decline` and records the ids.
async fn seerr_declining(
    pages: Vec<serde_json::Value>,
) -> (SocketAddr, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<u64>>>) {
    let (addr, queries, declines, _) = seerr_full(pages).await;
    (addr, queries, declines)
}

/// What the fake was told about a title: media id, status and the `is4k` flag of the body.
type Report = (u64, String, bool);

/// The same fake, which also takes `POST /api/v1/media/{id}/{status}` and records it.
async fn seerr_full(
    pages: Vec<serde_json::Value>,
) -> (
    SocketAddr,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<u64>>>,
    Arc<Mutex<Vec<Report>>>,
) {
    use axum::extract::{Path, RawQuery};
    use axum::http::HeaderMap;
    use axum::routing::post;
    use serde_json::json;

    let queries = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&queries);
    let declines = Arc::new(Mutex::new(Vec::new()));
    let declined = Arc::clone(&declines);
    let reports: Arc<Mutex<Vec<Report>>> = Arc::new(Mutex::new(Vec::new()));
    let reported = Arc::clone(&reports);
    let gone = Arc::clone(&declines);
    let total: usize = pages
        .iter()
        .filter_map(|p| p.as_array())
        .map(Vec::len)
        .sum();
    let pages = Arc::new(pages);
    let app = Router::new()
        .route(
            "/api/v1/user",
            get(|headers: HeaderMap| async move {
                if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("seerrkey") {
                    return (StatusCode::UNAUTHORIZED, axum::Json(json!({})));
                }
                (
                    StatusCode::OK,
                    axum::Json(json!({"pageInfo": {"pages": 1}, "results": [
                        {"id": 3, "displayName": "Ann", "email": "ann@example.invalid"},
                        {"id": 5, "email": "only-mail@example.invalid"},
                        {"displayName": "no id"},
                    ]})),
                )
            }),
        )
        .route(
            "/api/v1/media/{id}/{status}",
            post(
                move |headers: HeaderMap,
                      Path((id, status)): Path<(u64, String)>,
                      axum::Json(body): axum::Json<serde_json::Value>| {
                    let reported = Arc::clone(&reported);
                    async move {
                        if headers.get("x-api-key").and_then(|v| v.to_str().ok())
                            != Some("seerrkey")
                        {
                            return StatusCode::UNAUTHORIZED;
                        }
                        // A title the key may not report on.
                        if id == 99 {
                            return StatusCode::FORBIDDEN;
                        }
                        let is_4k = body["is4k"].as_bool().unwrap_or(false);
                        reported.lock().unwrap().push((id, status, is_4k));
                        StatusCode::OK
                    }
                },
            ),
        )
        .route(
            "/api/v1/request/{id}/decline",
            post(move |headers: HeaderMap, Path(id): Path<u64>| {
                let declined = Arc::clone(&declined);
                async move {
                    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("seerrkey") {
                        return StatusCode::UNAUTHORIZED;
                    }
                    declined.lock().unwrap().push(id);
                    StatusCode::OK
                }
            }),
        )
        .route(
            "/api/v1/request",
            get(move |headers: HeaderMap, RawQuery(query): RawQuery| {
                let (seen, pages, gone) =
                    (Arc::clone(&seen), Arc::clone(&pages), Arc::clone(&gone));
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
                    let mut page = pages.get(skip / 100).cloned().unwrap_or_else(|| json!([]));
                    // A declined request is no longer approved.
                    if let Some(list) = page.as_array_mut() {
                        let declined = gone.lock().unwrap();
                        list.retain(|r| !declined.contains(&r["id"].as_u64().unwrap_or(0)));
                    }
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
    (addr, queries, declines, reports)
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

/// Two requests the handler finds nothing for (a movie and a two-season show) and one it
/// queues, all read once, then the first two put in the `gave_up` state as three failed
/// searches would.
async fn given_up(src: &WatchlistSource, lists: &Arc<Watchlists>, db: &Db) -> Arc<Fake> {
    let queued = fake(Handled::Queued);
    lists
        .run_source(src, queued.as_ref(), &CancellationToken::new())
        .await
        .unwrap();
    for key in ["seerr:1", "seerr:2:s1", "seerr:2:s2"] {
        db.watchlist_outcome("wl", key, "gave_up", "No release found after 3 tries", 3, 1)
            .await
            .unwrap();
    }
    queued
}

fn requests() -> serde_json::Value {
    use serde_json::json;
    json!([
        {"id": 1, "type": "movie", "media": {"tmdbId": 1}},
        {"id": 2, "type": "tv", "media": {"tmdbId": 2, "tvdbId": 3},
         "seasons": [{"seasonNumber": 1}, {"seasonNumber": 2}]},
        {"id": 3, "type": "movie", "media": {"tmdbId": 4}},
    ])
}

#[tokio::test]
async fn a_given_up_request_is_declined_on_demand_and_only_when_every_season_gave_up() {
    use infinidysk::watchlists::DeclineError;

    let (addr, _, declines) = seerr_declining(vec![requests()]).await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let src = seerr_source(addr, "seerrkey");
    given_up(&src, &lists, &db).await;

    // A title that is not given up cannot be declined.
    assert!(matches!(
        lists.decline(&src, "seerr:3").await,
        Err(DeclineError::NotGivenUp(_))
    ));
    // One season still waiting holds the whole request back.
    db.watchlist_outcome("wl", "seerr:2:s2", "queued", "", 1, 2)
        .await
        .unwrap();
    assert!(matches!(
        lists.decline(&src, "seerr:2:s1").await,
        Err(DeclineError::NotGivenUp(_))
    ));
    assert!(declines.lock().unwrap().is_empty());
    assert_eq!(
        lists.decline(&src, "seerr:nope").await,
        Err(DeclineError::Unknown)
    );
    let other = WatchlistSource {
        kind: WatchlistKind::Mdblist,
        ..src.clone()
    };
    assert_eq!(
        lists.decline(&other, "seerr:1").await,
        Err(DeclineError::NotSeerr)
    );

    // The movie request is declined once; a second ask changes nothing.
    lists.decline(&src, "seerr:1").await.unwrap();
    lists.decline(&src, "seerr:1").await.unwrap();
    assert_eq!(*declines.lock().unwrap(), [1]);
    // A request that gave up season by season is declined as one request.
    db.watchlist_outcome("wl", "seerr:2:s2", "gave_up", "boom", 5, 3)
        .await
        .unwrap();
    lists.decline(&src, "seerr:2:s2").await.unwrap();
    assert_eq!(*declines.lock().unwrap(), [1, 2]);
    let rows = states(&db).await;
    for key in ["seerr:1", "seerr:2:s1", "seerr:2:s2"] {
        assert!(
            rows.contains(&(key.to_owned(), "declined".to_owned())),
            "{key}: {rows:?}"
        );
    }
    assert!(rows.contains(&("seerr:3".to_owned(), "queued".to_owned())));
}

#[tokio::test]
async fn a_source_that_declines_on_its_own_declines_only_requests_nothing_was_found_for() {
    let (addr, _, declines) = seerr_declining(vec![requests()]).await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let mut src = seerr_source(addr, "seerrkey");
    given_up(&src, &lists, &db).await;
    // Request 1 gave up for another reason (a failure), request 2 for lack of a release.
    db.watchlist_outcome(
        "wl",
        "seerr:1",
        "gave_up",
        "The search profile no longer exists",
        5,
        2,
    )
    .await
    .unwrap();

    let handler = fake(Handled::NotFound);
    let cancel = CancellationToken::new();
    // Off by default: a run declines nothing.
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert!(declines.lock().unwrap().is_empty());

    src.decline_given_up = true;
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(*declines.lock().unwrap(), [2]);
    // Nothing is declined twice.
    lists
        .run_source(&src, handler.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(*declines.lock().unwrap(), [2]);
    let rows = states(&db).await;
    assert!(
        rows.contains(&("seerr:1".to_owned(), "gave_up".to_owned())),
        "{rows:?}"
    );
    assert!(
        rows.contains(&("seerr:2:s1".to_owned(), "declined".to_owned())),
        "{rows:?}"
    );
}

#[tokio::test]
async fn a_declined_request_that_is_approved_again_is_handled_again() {
    let (addr, _, declines) = seerr_declining(vec![requests()]).await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let src = seerr_source(addr, "seerrkey");
    given_up(&src, &lists, &db).await;
    lists.decline(&src, "seerr:1").await.unwrap();
    assert_eq!(*declines.lock().unwrap(), [1]);

    // A run while Overseerr no longer lists it leaves the title declined.
    let quiet = fake(Handled::Queued);
    lists
        .run_source(&src, quiet.as_ref(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        states(&db)
            .await
            .contains(&("seerr:1".to_owned(), "declined".to_owned()))
    );
    assert_eq!(quiet.calls.load(Ordering::SeqCst), 0);

    // Another instance still lists request 1 as approved, as if it was approved anew.
    let (other, _) = seerr(vec![requests()]).await;
    let again = fake(Handled::Queued);
    let src = seerr_source(other, "seerrkey");
    lists
        .run_source(&src, again.as_ref(), &CancellationToken::new())
        .await
        .unwrap();
    let rows = states(&db).await;
    assert!(
        rows.contains(&("seerr:1".to_owned(), "queued".to_owned())),
        "{rows:?}"
    );
}

#[tokio::test]
async fn a_refused_key_stops_a_decline_without_marking_anything() {
    use infinidysk::watchlists::DeclineError;

    let (addr, _, declines) = seerr_declining(vec![requests()]).await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let src = seerr_source(addr, "seerrkey");
    given_up(&src, &lists, &db).await;
    let wrong = WatchlistSource {
        seerr_api_key: Secret("wrong-key".to_owned()),
        ..src
    };
    let Err(DeclineError::Source(error)) = lists.decline(&wrong, "seerr:1").await else {
        panic!("a refused key must fail the decline");
    };
    assert!(error.to_string().contains("refused the API key"), "{error}");
    assert!(!error.to_string().contains("wrong-key"));
    assert!(declines.lock().unwrap().is_empty());
    let rows = states(&db).await;
    assert!(
        rows.contains(&("seerr:1".to_owned(), "gave_up".to_owned())),
        "{rows:?}"
    );
}

#[tokio::test]
async fn a_queued_request_is_reported_as_processing_and_a_prepared_one_is_not() {
    use serde_json::json;

    let page = json!([
        {"id": 1, "type": "movie", "media": {"id": 11, "tmdbId": 1}},
        {"id": 2, "type": "movie", "is4k": true, "media": {"id": 12, "tmdbId": 2}},
        // No media id in the request: nothing to report against.
        {"id": 3, "type": "movie", "media": {"tmdbId": 3}},
    ]);
    let (addr, _, _, reports) = seerr_full(vec![page]).await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let cancel = CancellationToken::new();
    let src = WatchlistSource {
        profile_token_4k: "uhd".to_owned(),
        ..seerr_source(addr, "seerrkey")
    };

    // Prepared titles are not reported.
    let ready = fake(Handled::Ready);
    lists
        .run_source(&src, ready.as_ref(), &cancel)
        .await
        .unwrap();
    assert!(reports.lock().unwrap().is_empty());

    // A fresh source queues them: each is reported, the 4K copy as 4K.
    let db = self::db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let queued = fake(Handled::Queued);
    lists
        .run_source(&src, queued.as_ref(), &cancel)
        .await
        .unwrap();
    let mut seen = reports.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        [
            (11, "processing".to_owned(), false),
            (12, "processing".to_owned(), true)
        ]
    );
    let rows = db.watchlist_items("wl", 100).await.unwrap();
    let by = |key: &str| rows.iter().find(|r| r.item_key == key).unwrap();
    assert_eq!(
        (by("seerr:1").media_id, by("seerr:1").reported.as_str()),
        (11, "processing")
    );
    assert_eq!(
        (by("seerr:2").media_id, by("seerr:2").reported.as_str()),
        (12, "processing")
    );
    assert_eq!(
        (by("seerr:3").media_id, by("seerr:3").reported.as_str()),
        (0, "")
    );
    // Nothing is reported twice.
    lists
        .run_source(&src, queued.as_ref(), &cancel)
        .await
        .unwrap();
    assert_eq!(reports.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_refused_status_report_does_not_undo_the_queueing() {
    use serde_json::json;

    let page = json!([
        {"id": 1, "type": "movie", "media": {"id": 99, "tmdbId": 1}},
        {"id": 2, "type": "movie", "media": {"id": 12, "tmdbId": 2}},
    ]);
    let (addr, _, _, reports) = seerr_full(vec![page]).await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let queued = fake(Handled::Queued);
    lists
        .run_source(
            &seerr_source(addr, "seerrkey"),
            queued.as_ref(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    // Both are queued; only the second could be reported, and the refusal stopped nothing.
    assert_eq!(
        *reports.lock().unwrap(),
        [(12, "processing".to_owned(), false)]
    );
    let rows = db.watchlist_items("wl", 100).await.unwrap();
    let by = |key: &str| rows.iter().find(|r| r.item_key == key).unwrap();
    assert_eq!(
        (
            by("seerr:1").state.as_str(),
            by("seerr:1").reported.as_str()
        ),
        ("queued", "")
    );
    assert_eq!(
        (
            by("seerr:2").state.as_str(),
            by("seerr:2").reported.as_str()
        ),
        ("queued", "processing")
    );
}

#[tokio::test]
async fn the_users_of_an_instance_are_listed_by_name_and_a_refused_key_is_named() {
    use infinidysk::watchlists::seerr::{Seerr, SeerrUser};

    let (addr, _) = seerr(Vec::new()).await;
    let base = format!("http://{addr}");
    let users = Seerr {
        base: &base,
        api_key: "seerrkey",
        keep_4k: false,
    }
    .users()
    .await
    .unwrap();
    assert_eq!(
        users,
        [
            SeerrUser {
                id: 3,
                name: "Ann".to_owned()
            },
            SeerrUser {
                id: 5,
                name: "User #5".to_owned()
            },
        ],
        "no e-mail address is ever used as a name"
    );
    let refused = Seerr {
        base: &base,
        api_key: "wrong-key",
        keep_4k: false,
    }
    .users()
    .await
    .unwrap_err()
    .to_string();
    assert!(refused.contains("refused the API key"), "{refused}");
    assert!(!refused.contains("wrong-key"), "{refused}");
}

/// Remembers who asked for each item it was given.
struct Askers(Mutex<Vec<(String, Option<u64>)>>);

impl Handler for Askers {
    fn handle<'a>(&'a self, _: &'a WatchlistSource, item: &'a ListItem) -> BoxFuture<'a, Handled> {
        self.0
            .lock()
            .unwrap()
            .push((item.key().unwrap_or_default(), item.requested_by));
        Box::pin(async { Handled::Queued })
    }
}

#[tokio::test]
async fn each_request_carries_the_user_who_made_it() {
    use serde_json::json;

    let page = json!([
        {"id": 1, "type": "movie", "requestedBy": {"id": 3}, "media": {"tmdbId": 1}},
        {"id": 2, "type": "movie", "requestedBy": {"id": 5}, "media": {"tmdbId": 2}},
        {"id": 3, "type": "movie", "media": {"tmdbId": 3}},
    ]);
    let (addr, _) = seerr(vec![page]).await;
    let lists = Arc::new(Watchlists::new(db().await));
    let askers = Askers(Mutex::new(Vec::new()));
    lists
        .run_source(
            &seerr_source(addr, "seerrkey"),
            &askers,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut seen = askers.0.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        [
            ("seerr:1".to_owned(), Some(3)),
            ("seerr:2".to_owned(), Some(5)),
            ("seerr:3".to_owned(), None),
        ]
    );
}

#[tokio::test]
async fn a_report_that_failed_is_tried_again_on_the_next_run() {
    use serde_json::json;

    // The first server refuses the report for the title; the second accepts it.
    let (refusing, _, _, refused) = seerr_full(vec![json!([
        {"id": 1, "type": "movie", "media": {"id": 99, "tmdbId": 1}},
    ])])
    .await;
    let (accepting, _, _, accepted) = seerr_full(vec![json!([
        {"id": 1, "type": "movie", "media": {"id": 12, "tmdbId": 1}},
    ])])
    .await;
    let db = db().await;
    let lists = Arc::new(Watchlists::new(db.clone()));
    let queued = fake(Handled::Queued);
    let token = CancellationToken::new();
    lists
        .run_source(&seerr_source(refusing, "seerrkey"), queued.as_ref(), &token)
        .await
        .unwrap();
    assert!(refused.lock().unwrap().is_empty());
    let rows = db.watchlist_items("wl", 100).await.unwrap();
    assert_eq!(rows[0].reported, "");

    // The title is still queued, so the next run reports it, once.
    for _ in 0..2 {
        lists
            .run_source(
                &seerr_source(accepting, "seerrkey"),
                queued.as_ref(),
                &token,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        *accepted.lock().unwrap(),
        [(12, "processing".to_owned(), false)]
    );
    let rows = db.watchlist_items("wl", 100).await.unwrap();
    assert_eq!(rows[0].reported, "processing");
}
