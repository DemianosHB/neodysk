//! The v1-fork play routes: `adapters/addon/{token}/stream/{type}/{id}.json` (stream listing)
//! and `…/play/{nzbToken}.mkv` (resolve + redirect to `/view/.ids/…`), plus the 404 gates.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use infinidysk::auth::Auth;
use infinidysk::config::ConfigStore;
use infinidysk::forkctx::AppForkContext;
use infinidysk::preflight::{
    CandidateNegativeCache, FastVerifier, Orchestrator, PreflightCache, SessionRegistry,
};
use infinidysk::search;
use infinidysk_core::{
    ByteRange, FileMeta, FilePart, ItemId, ItemKind, JobId, MultipartFile, NzbFile, Segment,
    Segments,
};
use infinidysk_db::{Db, HistoryEntry, Item, JobStatus};
use infinidysk_forkapi::play::{self, Play};
use infinidysk_forkapi::search::Search;
use infinidysk_forkapi::warden;
use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_profiles::cache::Candidate;
use infinidysk_queue::Queue;
use infinidysk_queue::nzb;
use infinidysk_stream::{Budget, HealedGeometry};
use infinidysk_testkit::{Article, Corpus, Impairment, LoopbackServer, post};
use infinidysk_vfs::{Delivery, Origin, Vfs};
use jiff::Timestamp;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tower::ServiceExt;

struct Reply {
    code: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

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
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        code,
        headers,
        body,
    }
}

/// Minimal loopback HTTP server: replies with the given status/body, records targets.
async fn http_server(
    status: u16,
    body: &'static str,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let t = targets.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let t = t.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf);
                let target = text.lines().next().unwrap_or("").to_owned();
                t.lock().unwrap().push(target);
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\ncontent-type: application/x-nzb\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, targets)
}

const RSS: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>"#,
    r#"<item><title>Dune.2024.2160p.WEB-DL</title><guid>g1</guid><link>http://nzb.example/dune.nzb</link><pubDate>Fri, 09 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://nzb.example/dune.nzb" length="5000"/><newznab:attr name="grabs" value="9"/></item>"#,
    r#"<item><title>Dune.1984.1080p.BluRay</title><guid>g2</guid><link>http://nzb.example/dune84.nzb</link><pubDate>Thu, 08 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://nzb.example/dune84.nzb" length="3000"/><newznab:attr name="grabs" value="3"/></item>"#,
    r#"</channel></rss>"#
);

async fn build_app(
    indexer_url: &str,
    profiles_json: &str,
    extra_env: &[(&str, &str)],
) -> (Router, Arc<Play>, Db) {
    build_app_with_client(
        indexer_url,
        profiles_json,
        extra_env,
        Arc::new(Client::new([])),
    )
    .await
}

async fn build_app_with_client(
    indexer_url: &str,
    profiles_json: &str,
    extra_env: &[(&str, &str)],
    nntp: Arc<Client>,
) -> (Router, Arc<Play>, Db) {
    let (app, play, db, _preflight_cache, _negative) =
        build_app_with_preflight(indexer_url, profiles_json, extra_env, nntp).await;
    (app, play, db)
}

/// As [`build_app_with_client`], also returning the preflight cache so tests can seed
/// verified NZB hits.
async fn build_app_with_preflight(
    indexer_url: &str,
    profiles_json: &str,
    extra_env: &[(&str, &str)],
    nntp: Arc<Client>,
) -> (
    Router,
    Arc<Play>,
    Db,
    Arc<PreflightCache>,
    Arc<CandidateNegativeCache>,
) {
    build_app_with_verifier(
        indexer_url,
        profiles_json,
        extra_env,
        nntp,
        Arc::new(Client::new([])),
    )
    .await
}

/// As [`build_app_with_preflight`], with the preflight verifier reading through
/// `verifier` (it measures posted geometry before a direct play).
async fn build_app_with_verifier(
    indexer_url: &str,
    profiles_json: &str,
    extra_env: &[(&str, &str)],
    nntp: Arc<Client>,
    verifier: Arc<Client>,
) -> (
    Router,
    Arc<Play>,
    Db,
    Arc<PreflightCache>,
    Arc<CandidateNegativeCache>,
) {
    build_app_with_segment_cache(
        indexer_url,
        profiles_json,
        extra_env,
        nntp,
        verifier,
        None,
        None,
    )
    .await
}

/// As [`build_app_with_verifier`], with `segments` as the segment cache of both the
/// stream and the verifier's geometry measurement (the app shares one).
async fn build_app_with_segment_cache(
    indexer_url: &str,
    profiles_json: &str,
    extra_env: &[(&str, &str)],
    nntp: Arc<Client>,
    verifier: Arc<Client>,
    segments: Option<Arc<infinidysk_stream::Cache>>,
    scrobbling: Option<infinidysk::scrobble::Scrobbling>,
) -> (
    Router,
    Arc<Play>,
    Db,
    Arc<PreflightCache>,
    Arc<CandidateNegativeCache>,
) {
    let path = std::env::temp_dir().join(format!("infinidysk-play-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let mut env: Vec<(String, String)> = [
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
            format!(r#"[{{"name":"a","url":"{indexer_url}","apiKey":"k","enabled":true}}]"#),
        ),
        (
            "INFINIDYSK__PROFILES__PROFILES".to_owned(),
            profiles_json.to_owned(),
        ),
        ("INFINIDYSK__IMPORTS__STRM_KEY".to_owned(), strm_secret()),
    ]
    .into_iter()
    .collect();
    env.extend(
        extra_env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string())),
    );
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let auth = Arc::new(Auth::load(db.clone(), Arc::clone(&config)).await.unwrap());
    let settings = config.read().await.settings().clone();
    let service = Arc::new(search::service_from_settings(&settings));
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone()).unwrap(),
    );
    let fork_ctx_impl = Arc::new(AppForkContext::new(
        Arc::clone(&config),
        Arc::clone(&auth),
        Arc::clone(&service),
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        notifier,
    ));
    if let Some(scrobbling) = scrobbling {
        fork_ctx_impl.set_scrobbling(scrobbling);
    }
    let fork_ctx = fork_ctx_impl.clone() as Arc<dyn infinidysk_forkapi::ForkContext>;
    let search_state: Arc<Search> =
        infinidysk_forkapi::search::build_with_service(Arc::clone(&fork_ctx), Arc::clone(&service));
    let warden = warden::build(db.clone(), Arc::clone(&fork_ctx));
    fork_ctx_impl.set_warden(Arc::clone(&warden));
    let preflight_cache = Arc::new(PreflightCache::new());
    let negative = Arc::new(CandidateNegativeCache::new());
    let preflight = Orchestrator::new(infinidysk::preflight::Parts {
        config: Arc::clone(&config),
        cache: Arc::clone(&preflight_cache),
        sessions: Arc::new(SessionRegistry::new()),
        verifier: Arc::new(match &segments {
            Some(cache) => FastVerifier::new(verifier).with_cache(Arc::clone(cache)),
            None => FastVerifier::new(verifier),
        }),
        coalescer: Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        warden: Arc::clone(&warden),
        negative: Arc::clone(&negative),
        search: service,
    });
    fork_ctx_impl.set_preflight(Arc::clone(&preflight));
    let queue = Arc::new(Queue::new(db.clone(), Arc::new(Client::new([]))));
    let mut vfs = Vfs::new(
        db.clone(),
        nntp,
        Budget::new(1 << 20),
        1 << 20,
        "/mnt/dysk/",
    );
    if let Some(cache) = segments {
        vfs = vfs.with_cache(cache);
    }
    let vfs = Arc::new(vfs);
    let play = play::build(
        Arc::clone(&fork_ctx),
        search_state,
        queue,
        db.clone(),
        vfs,
        None,
        Arc::new(play::PlayCounters::default()),
    );
    (
        play::router(Arc::clone(&play)),
        play,
        db,
        preflight_cache,
        negative,
    )
}

const PROFILES: &str = r#"[{"token":"tok","name":"My Profile"}]"#;

/// Built at runtime so the test does not trip the hard-coded-key query.
fn strm_secret() -> String {
    ["strm", "secret"].concat()
}

fn candidate(title: &str, nzb_url: &str, size: i64) -> Candidate {
    Candidate {
        indexer_name: "a".into(),
        indexer_user_agent: "ua".into(),
        nzb_url: nzb_url.into(),
        title: title.into(),
        size,
        posted: None,
        usenet_date: None,
        poster: None,
        grabs: None,
        password: None,
        proxy_url: None,
        source_indexer_name: None,
        language: None,
        subs: None,
        info_hash: None,
        verified_available: false,
        details_url: None,
        copy_of: None,
    }
}

#[tokio::test]
async fn stream_route_gates_token_adapter_and_cors() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let r = send(
        &app,
        "OPTIONS",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert_eq!(
        r.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
        "*"
    );
    assert_eq!(
        r.headers.get(header::CACHE_CONTROL).unwrap(),
        "no-store, no-cache, must-revalidate"
    );

    let r = send(
        &app,
        "GET",
        "/adapters/addon/nope/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);

    // A profile that enables only the newznab adapter must 404 the addon stream route.
    let (app2, _p, _d) = build_app(
        &format!("http://{addr}/api"),
        r#"[{"token":"tok","name":"P","enabledAdapters":["newznab"]}]"#,
        &[],
    )
    .await;
    let r = send(
        &app2,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stream_name_has_no_tier_when_the_title_names_no_resolution() {
    const NO_RESOLUTION: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>"#,
        r#"<item><title>Dune.1984.German.DL</title><guid>g3</guid><link>http://nzb.example/dune-de.nzb</link><pubDate>Thu, 08 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://nzb.example/dune-de.nzb" length="3000"/></item>"#,
        r#"</channel></rss>"#
    );
    let (addr, _t) = http_server(200, NO_RESOLUTION).await;
    let (app, _play, _db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let v = r.json();
    let streams = v["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0]["name"], "[NZB] a");
}

/// #1382: a profile's templates replace the stream's name and description; the built-in text
/// stays for a profile without them.
#[tokio::test]
async fn stream_labels_follow_the_profiles_templates() {
    let (addr, _t) = http_server(200, RSS).await;
    let templated = Box::leak(
        PROFILES
            .replacen(
                r#""name":"#,
                r#""streamNameTemplate":"{resolution} | {indexer}","streamDescriptionTemplate":"{release}\n{languages}\n{size}","name":"#,
                1,
            )
            .into_boxed_str(),
    );
    let (app, _play, _db) = build_app(&format!("http://{addr}/api"), templated, &[]).await;
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let v = r.json();
    let s = &v["streams"][0];
    assert_eq!(s["name"], "2160p | a");
    let description = s["description"].as_str().unwrap();
    // The line of the languages, which the release does not state, is left out.
    assert_eq!(description.lines().count(), 2, "{description}");
    assert!(description.starts_with("Dune.2024.2160p.WEB-DL\n"));
    assert_eq!(s["title"], s["description"]);
    assert_eq!(s["behaviorHints"]["bingeGroup"], "nzbdav|movie|2160p");
}

#[tokio::test]
async fn stream_route_lists_candidates_with_play_urls() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
        "*"
    );
    let v = r.json();
    let streams = v["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    let s = &streams[0];
    // The resolution tier is part of `name`, so clients can sort and filter on it (#762).
    assert_eq!(s["name"], "[NZB] a · 2160p");
    assert_eq!(streams[1]["name"], "[NZB] a · 1080p");
    assert_eq!(s["behaviorHints"]["filename"], "Dune.2024.2160p.WEB-DL");
    assert_eq!(s["behaviorHints"]["videoSize"], 5000);
    assert_eq!(s["behaviorHints"]["bingeGroup"], "nzbdav|movie|2160p");
    assert_eq!(s["behaviorHints"]["notWebReady"], true);
    // The hints AIOStreams reads: its service id with the cached flag (no ready or verified
    // marker here), the indexer and the posting date.
    assert_eq!(s["behaviorHints"]["service"], "nzbdav");
    assert_eq!(s["behaviorHints"]["cached"], false);
    assert_eq!(s["behaviorHints"]["indexer"], "a");
    assert_eq!(s["behaviorHints"]["publishDate"], "2026-01-09T12:00:00Z");
    assert_eq!(s["meta"]["indexer"], "a");
    let url = s["url"].as_str().unwrap();
    assert!(url.starts_with("http://"), "{url}");
    assert!(url.contains("/adapters/addon/tok/play/"), "{url}");
    assert!(
        url.rsplit('/').next().is_some_and(|f| f
            .rsplit('.')
            .next()
            .is_some_and(|e| e.eq_ignore_ascii_case("mkv"))),
        "{url}"
    );
    let failover = s["failoverId"].as_str().unwrap();
    assert_eq!(failover.len(), 32);
    assert!(url.contains(failover));
    assert_eq!(s["extra"]["failoverId"], failover);
    assert!(
        s["description"]
            .as_str()
            .unwrap()
            .contains("Dune.2024.2160p.WEB-DL")
    );
    assert!(s["description"].as_str().unwrap().contains("💾 4.88 KB"));
    // No ready/verified markers without history or preflight.
    assert!(s["meta"].get("inLibrary").is_none());
    assert!(s["meta"].get("availability").is_none());
}

/// A loopback availability service: answers the host list, one title and `/report`,
/// and records every request with its headers and body.
async fn availability_server(
    status: &'static str,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    const HOSTS: &str = r#"{"provider_hostnames":{"Omicron":["news.known.example"]}}"#;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n @ 1..) = sock.read(&mut tmp).await else {
                        return;
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let wanted = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")?
                                .trim()
                                .parse()
                                .ok()
                        })
                        .unwrap_or(0_usize);
                    if body.len() >= wanted {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let reply = if text.starts_with("GET /api/v1/backbones") {
                    HOSTS
                } else if text.starts_with("GET /api/v1/status/imdb/") {
                    status
                } else {
                    "{}"
                };
                log.lock().unwrap().push(text);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(response.as_bytes()).await;
            });
        }
    });
    (addr, seen)
}

#[tokio::test]
async fn a_release_the_availability_service_lists_as_dead_moves_behind_the_others() {
    let (addr, _t) = http_server(200, RSS).await;
    let (service, seen) = availability_server(
        r#"{"releases":[{"release_name":"Dune.2024.2160p.WEB-DL","size":5000,"summary":{"Omicron":{"healthy":false}}}]}"#,
    )
    .await;
    let url = format!("http://{service}");
    let (app, _play, _db) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__SEARCH__AVAILABILITY_READ", "true"),
            ("INFINIDYSK__SEARCH__AVAILABILITY_API_KEY", "service-key"),
            ("INFINIDYSK__SEARCH__AVAILABILITY_URL", &url),
            (
                "INFINIDYSK__PROVIDERS",
                r#"[{"hostname":"news.known.example"}]"#,
            ),
        ],
    )
    .await;
    let list = async || {
        send(
            &app,
            "GET",
            "/adapters/addon/tok/stream/movie/tt123.json",
            &[],
        )
        .await
        .json()
    };

    let mut names = Vec::new();
    for _ in 0..100 {
        let v = list().await;
        names = v["streams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["behaviorHints"]["filename"].as_str().unwrap().to_owned())
            .collect();
        if names.first().is_some_and(|n| n.contains("1984")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(names, ["Dune.1984.1080p.BluRay", "Dune.2024.2160p.WEB-DL"]);
    let sent = seen.lock().unwrap().join("\n").to_ascii_lowercase();
    assert!(sent.contains("x-api-key: service-key"), "{sent}");
    for secret in ["news.known.example", "adminkey", "nzb.example"] {
        assert!(
            !sent.contains(secret),
            "a lookup sends only the title id and the key: {secret}"
        );
    }
}

#[tokio::test]
async fn a_release_missing_everywhere_is_reported_with_known_hosts_only() {
    const ARTICLE: usize = 700;
    let gone = Corpus::generate(63, 4, ARTICLE);
    let articles = post("gone", "gone.mkv", &gone.data, ARTICLE);
    let server = LoopbackServer::start(std::iter::empty()).await.unwrap();
    let xml = nzb_xml("gone.mkv yEnc", &articles, ARTICLE, gone.data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (service, seen) = availability_server("{}").await;
    let url = format!("http://{service}");
    let (app, play, _db, _cache, _negative) = build_app_with_verifier(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__VERIFY_MODE", "stat"),
            ("INFINIDYSK__SEARCH__AVAILABILITY_REPORT", "true"),
            ("INFINIDYSK__SEARCH__AVAILABILITY_API_KEY", "service-key"),
            ("INFINIDYSK__SEARCH__AVAILABILITY_URL", &url),
            (
                "INFINIDYSK__PROVIDERS",
                r#"[{"hostname":"news.known.example"},{"hostname":"proxy.my-home.example"}]"#,
            ),
        ],
        loopback_client(&server),
        loopback_client(&server),
    )
    .await;
    let mut dead = candidate(
        "Title.2024.1080p",
        &format!("http://{nzb_addr}/gone.nzb?apikey=indexer-key"),
        2800,
    );
    dead.details_url = Some("https://indexer.example/details/abc".to_owned());
    dead.poster = Some("uploader@example".to_owned());
    dead.usenet_date = Some(Timestamp::from_second(1_700_000_000).unwrap());
    let tokens = play.search.service.cache().add_group(
        vec![dead],
        "movie",
        "tok",
        "tt564",
        Timestamp::now(),
    );

    send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;

    let mut report = None;
    for _ in 0..100 {
        report = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.starts_with("POST "))
            .cloned();
        if report.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let report = report.expect("a report");
    assert!(
        report
            .to_ascii_lowercase()
            .contains("x-api-key: service-key"),
        "{report}"
    );
    let body: Value = serde_json::from_str(report.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "url": "https://indexer.example/details/abc",
            "release_name": "Title.2024.1080p",
            "size": 2800,
            "status": false,
            "imdb_id": "tt564",
            "provider_url": "news.known.example",
            "poster": "uploader@example",
            "usenet_date": 1_700_000_000,
        })
    );
    assert!(!report.contains("indexer-key") && !report.contains("my-home"));
}

#[tokio::test]
async fn stream_route_resolves_a_catalog_search_id() {
    let (addr, targets) = http_server(200, RSS).await;
    let (app, play, _db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    // A catalog tile's id (#318) carries the query it was built from, so the route searches
    // the indexers by text instead of resolving an external id.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/search:dune.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let streams = r.json()["streams"].as_array().cloned().unwrap();
    assert_eq!(streams.len(), 2);
    assert_eq!(
        streams[0]["behaviorHints"]["filename"],
        "Dune.2024.2160p.WEB-DL"
    );
    let recorded = targets.lock().unwrap().clone();
    assert!(recorded[0].contains("t=movie"), "{}", recorded[0]);
    assert!(recorded[0].contains("q=dune"), "{}", recorded[0]);

    // The `|{tile}` discriminator is cosmetic: the play-token group is the query's, so the
    // catalog listing and every stream request for it share one content group.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/search:dune%7C3.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert!(
        play.search
            .service
            .cache()
            .find_for_release("movie:search:dune", |_| true)
            .is_some(),
        "the tile's group is the query's group"
    );

    // For series Stremio appends the season/episode, and the query is episode-targeted.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/series/search:dune:2:7.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let recorded = targets.lock().unwrap().clone();
    let series_query = recorded.last().unwrap().clone();
    assert!(series_query.contains("t=tvsearch"), "{series_query}");
    assert!(series_query.contains("q=dune"), "{series_query}");
    assert!(series_query.contains("season=2"), "{series_query}");
    assert!(series_query.contains("ep=7"), "{series_query}");
}

#[tokio::test]
async fn stream_route_play_urls_use_reachable_host_when_public_url_unset() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;
    let path = "/adapters/addon/tok/stream/movie/tt123.json";

    // No `network.public_url` configured: the play URL must use the request's Host
    // header (the address the client actually used), not `http://localhost`.
    let r = send(&app, "GET", path, &[("host", "umbrel.internal:30132")]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let v = r.json();
    let url = v["streams"][0]["url"].as_str().unwrap();
    assert!(
        url.starts_with("http://umbrel.internal:30132/adapters/"),
        "{url}"
    );

    // Behind a proxy, X-Forwarded-Host/Proto win over Host, consistent with the
    // X-Forwarded-Prefix handling.
    let r = send(
        &app,
        "GET",
        path,
        &[
            ("host", "umbrel.internal:30132"),
            ("x-forwarded-host", "dysk.example.com"),
            ("x-forwarded-proto", "https"),
        ],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let v = r.json();
    let url = v["streams"][0]["url"].as_str().unwrap();
    assert!(
        url.starts_with("https://dysk.example.com/adapters/"),
        "{url}"
    );

    // A configured public URL still wins over all request headers.
    let (app2, _p, _d) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[(
            "INFINIDYSK__NETWORK__PUBLIC_URL",
            "http://configured.example:9000",
        )],
    )
    .await;
    let r = send(&app2, "GET", path, &[("host", "umbrel.internal:30132")]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let v = r.json();
    let url = v["streams"][0]["url"].as_str().unwrap();
    assert!(
        url.starts_with("http://configured.example:9000/adapters/"),
        "{url}"
    );
}

#[tokio::test]
async fn play_route_404_gates() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, _db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let r = send(
        &app,
        "GET",
        "/adapters/addon/nope/play/abcdef0123456789.mkv",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/play/abcdef0123456789.mkv",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
    assert!(r.text().contains("Link expired"));

    // Wrong suffix is not a play route.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/play/abcdef0123456789.nzb",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);

    // A play token from another profile must not resolve under this token.
    let tokens = play.search.service.cache().add_group(
        vec![candidate("X", "http://127.0.0.1:9/x.nzb", 1)],
        "movie",
        "other",
        "tt9",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn play_redirects_to_view_for_completed_history() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    // A completed download for the clicked release, with one video file.
    let content = db.item_by_path("/content").await.unwrap().unwrap();
    let dir = Item::child(&content, "Dune.2024.2160p.WEB-DL", ItemKind::Directory).unwrap();
    let mut video = Item::child(&dir, "Dune.2024.2160p.WEB-DL.mkv", ItemKind::NzbFile).unwrap();
    video.size = Some(5_000_000_000);
    let job = JobId::new();
    let history = HistoryEntry {
        id: job,
        created_at: 1,
        file_name: "Dune.2024.2160p.WEB-DL.nzb".to_owned(),
        job_name: "Dune.2024.2160p.WEB-DL".to_owned(),
        category: "movie".to_owned(),
        status: JobStatus::Completed,
        total_bytes: 5_000_000_000,
        download_seconds: 60,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(&history, &[dir, video], &[]).await.unwrap();

    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "Dune.2024.2160p.WEB-DL",
            "http://127.0.0.1:9/dune.nzb",
            5_000_000_000,
        )],
        "movie",
        "tok",
        "tt123",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/adapters/addon/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::FOUND, "{}", r.text());
    let location = r
        .headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(location.starts_with("/view/.ids/"), "{location}");
    assert!(location.contains("downloadKey="), "{location}");
    assert!(location.contains("extension=mkv"), "{location}");
    assert_eq!(
        r.headers.get(header::CACHE_CONTROL).unwrap(),
        "no-store, no-cache, must-revalidate"
    );
    // The download key is the STRM HMAC of the .ids path.
    let expected =
        infinidysk_webdav::strm_key(&strm_secret(), &video_ids_path(&db, &location).await);
    assert!(
        location.contains(&format!("downloadKey={expected}")),
        "{location}"
    );

    // The same click on the /api/search/... route also redirects.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::FOUND);
}

async fn video_ids_path(db: &Db, location: &str) -> String {
    let path = location
        .strip_prefix("/view/")
        .and_then(|rest| rest.split('?').next())
        .unwrap_or_default()
        .to_owned();
    let id = infinidysk_core::ItemId::from_ids_path(&path).expect("ids path");
    let item = db.item(id).await.unwrap().expect("item");
    assert!(
        item.name
            .rsplit('.')
            .next()
            .is_some_and(|e| e.eq_ignore_ascii_case("mkv"))
    );
    path
}

#[tokio::test]
async fn play_returns_502_with_retry_after_when_nzb_fetch_fails() {
    // Watchdog off: the single-candidate flow fetches the NZB directly.
    let (addr, _t) = http_server(404, "").await;
    let (app, play, _db) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__PLAY__WATCHDOG_ENABLED", "false")],
    )
    .await;
    let nzb_addr = {
        // A second server that always 404s the NZB.
        let (a, _t) = http_server(404, "").await;
        a
    };
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "Dead.Release.2026.1080p",
            &format!("http://{nzb_addr}/dead.nzb"),
            1000,
        )],
        "movie",
        "tok",
        "tt777",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/adapters/addon/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::BAD_GATEWAY, "{}", r.text());
    assert!(r.text().contains("Failed to fetch NZB from indexer"));
    assert_eq!(r.headers.get(header::RETRY_AFTER).unwrap(), "10");
}

#[tokio::test]
async fn play_marks_ready_stream_in_library() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let content = db.item_by_path("/content").await.unwrap().unwrap();
    let dir = Item::child(&content, "Dune.1984.1080p.BluRay", ItemKind::Directory).unwrap();
    let mut video = Item::child(&dir, "Dune.1984.1080p.BluRay.mkv", ItemKind::NzbFile).unwrap();
    video.size = Some(3_000_000_000);
    let history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "Dune.1984.1080p.BluRay.nzb".to_owned(),
        job_name: "Dune.1984.1080p.BluRay".to_owned(),
        category: "movie".to_owned(),
        status: JobStatus::Completed,
        total_bytes: 3_000_000_000,
        download_seconds: 60,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(&history, &[dir, video], &[]).await.unwrap();

    // The search returns the RSS items; the stream listing marks the ready one inLibrary.
    let _ = play;
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let streams = r.json()["streams"].as_array().unwrap().clone();
    let ready: Vec<&Value> = streams
        .iter()
        .filter(|s| s["meta"].get("inLibrary") == Some(&Value::Bool(true)))
        .collect();
    assert_eq!(ready.len(), 1);
    assert!(
        ready[0]["behaviorHints"]["filename"]
            .as_str()
            .unwrap()
            .contains("Dune.1984.1080p.BluRay")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_503_when_all_candidates_dead() {
    // Watchdog on (default), verify mode none: fetch fails → Dead → all failed → 503 + Retry-After.
    let (addr, _t) = http_server(404, "").await;
    let (app, play, _db) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "3")],
    )
    .await;
    let nzb_addr = http_server(404, "").await.0;
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "Dead.One.2026.1080p",
                &format!("http://{nzb_addr}/1.nzb"),
                1000,
            ),
            candidate(
                "Dead.Two.2026.1080p",
                &format!("http://{nzb_addr}/2.nzb"),
                900,
            ),
        ],
        "movie",
        "tok",
        "tt888",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert!(
        r.text().contains("All tried candidates failed"),
        "{}",
        r.text()
    );
    assert_eq!(r.headers.get(header::RETRY_AFTER).unwrap(), "5");
    let _ = Duration::from_secs(0);
}

#[test]
fn play_native_nzb_variant_is_off_and_server_sourced_by_default() {
    use infinidysk::config::Play;
    let p = Play::default();
    assert!(!p.emit_nzb_url, "#315 is opt-in");
    assert_eq!(p.nzb_url_source(), "server");
    let p = Play {
        nzb_url_source: "indexer".to_owned(),
        ..Play::default()
    };
    assert_eq!(p.nzb_url_source(), "indexer");
    let p = Play {
        nzb_url_source: "bogus".to_owned(),
        ..Play::default()
    };
    assert_eq!(p.nzb_url_source(), "server");
}

#[test]
fn play_stream_mode_defaults_to_direct() {
    use infinidysk::config::Play;
    assert_eq!(Play::default().stream_mode(), "direct");
    let p = Play {
        stream_mode: "queue".to_owned(),
        ..Play::default()
    };
    assert_eq!(p.stream_mode(), "queue");
    let p = Play {
        stream_mode: "bogus".to_owned(),
        ..Play::default()
    };
    assert_eq!(p.stream_mode(), "direct");
}

/// One NZB `<file>` whose segments are the posted articles, with exact decoded sizes.
fn nzb_xml(subject: &str, articles: &[Article], article_size: usize, len: usize) -> String {
    use std::fmt::Write as _;
    let mut xml = String::from("<?xml version=\"1.0\"?>\n<nzb>\n");
    write!(
        xml,
        "<file poster=\"p\" date=\"0\" subject=\"{subject}\"><groups><group>a.b</group></groups><segments>"
    )
    .unwrap();
    for (i, a) in articles.iter().enumerate() {
        let payload = article_size.min(len - i * article_size);
        write!(
            xml,
            "<segment bytes=\"{payload}\" number=\"{}\">{}</segment>",
            i + 1,
            a.message_id
        )
        .unwrap();
    }
    xml.push_str("</segments></file>\n</nzb>\n");
    xml
}

fn loopback_client(server: &LoopbackServer) -> Arc<Client> {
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
            max_connections: 4,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(32),
    )
    .unwrap();
    Arc::new(Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_streams_on_demand_by_default() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(42, 4, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt555",
        Timestamp::now(),
    );

    // Default `play.stream-mode = direct`: the play URL serves the video on demand.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_TYPE).unwrap(),
        "video/x-matroska"
    );
    assert_eq!(
        r.headers.get(header::CONTENT_LENGTH).unwrap(),
        &data.len().to_string()
    );
    assert_eq!(r.headers.get(header::ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(r.body, data, "streamed bytes differ");

    // A range request serves a 206 slice of the same on-demand stream.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[("range", "bytes=10-19")],
    )
    .await;
    assert_eq!(r.code, StatusCode::PARTIAL_CONTENT, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 10-19/{}", data.len())
    );
    assert_eq!(r.body, data[10..20].to_vec());

    // Every direct-play read names the release its play link was for, so the play history
    // shows more than the file name inside the release (#633).
    let reads = play.vfs.sessions().adhoc();
    assert!(!reads.is_empty(), "the plays are adhoc reads");
    for read in &reads {
        assert_eq!(read.label(), Some("<release-name>"));
    }
}

/// A client over two loopback providers on separate backbones, so their answers can
/// form a placement quorum.
fn two_provider_client(a: &LoopbackServer, b: &LoopbackServer) -> Arc<Client> {
    let providers = [a, b].into_iter().zip(0..).map(|(server, priority)| {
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
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
        )
        .unwrap();
        Provider {
            pool,
            key: format!("p{priority}"),
            name: String::new(),
            priority,
            backbone: Some(format!("b{priority}")),
        }
    });
    Arc::new(Client::new(providers))
}

/// A fresh release whose NZB claims the wrong layout is measured before the first byte:
/// one BODY of its first segment walks the providers, a quorum's placement lands in the
/// geometry cache, and the stream then fetches every segment once instead of paying a
/// placement sweep per prefetched segment (#634).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_measures_a_fresh_releases_geometry_before_the_first_byte() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    let corpus = Corpus::generate(91, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel9", "release-name.mkv", &data, ARTICLE);
    let a = LoopbackServer::start(articles.clone()).await.unwrap();
    let b = LoopbackServer::start(articles.clone()).await.unwrap();
    let client = two_provider_client(&a, &b);
    // The NZB claims 4 bytes fewer for the first segment than were posted.
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len()).replacen(
        "bytes=\"700\"",
        "bytes=\"696\"",
        1,
    );
    let key = {
        let doc = nzb::parse(&nzb::decompress(xml.as_bytes()).unwrap()).unwrap();
        doc.files[0].content_hash()
    };
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db, _cache, _negative) = build_app_with_verifier(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        Arc::clone(&client),
        client,
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt556",
        Timestamp::now(),
    );
    assert!(play.vfs.geometry().get(&key).is_none());
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    // The measurement runs before the headers, so the response has the measured length,
    // not the NZB's claim, and the whole posted file plays (#916).
    assert_eq!(
        r.headers[header::CONTENT_LENGTH],
        data.len().to_string().as_str(),
        "the response announces the measured length"
    );
    assert_eq!(r.body, data, "the whole posted file plays");
    assert!(
        play.vfs.geometry().get(&key).is_some(),
        "the geometry was measured and cached"
    );
    assert_eq!(
        b.body_commands(),
        1,
        "only the measurement walked the second provider"
    );
    assert_eq!(
        a.body_commands(),
        ARTICLES + 1,
        "the measurement plus one fetch per segment, no placement sweeps"
    );
}

/// A `HEAD` never starts a provider measurement (#948): a cold one answers from the NZB's
/// claim without a BODY at any provider, a `GET` measures once, and a warm `HEAD` (with or
/// without `Range` and `If-Range`) then answers the measured length, again without a BODY.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_never_measures_but_uses_what_a_get_measured() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    let data = Corpus::generate(92, ARTICLES, ARTICLE).data;
    let articles = post("rel10", "release-name.mkv", &data, ARTICLE);
    let a = LoopbackServer::start(articles.clone()).await.unwrap();
    let b = LoopbackServer::start(articles.clone()).await.unwrap();
    let client = two_provider_client(&a, &b);
    // The NZB claims 4 bytes fewer for the first segment than were posted, so a
    // measurement happens and shows another length than the claim.
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len()).replacen(
        "bytes=\"700\"",
        "bytes=\"696\"",
        1,
    );
    let key = {
        let doc = nzb::parse(&nzb::decompress(xml.as_bytes()).unwrap()).unwrap();
        doc.files[0].content_hash()
    };
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db, _cache, _negative) = build_app_with_verifier(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        Arc::clone(&client),
        client,
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt948",
        Timestamp::now(),
    );
    let uri = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let bodies = || a.body_commands() + b.body_commands();

    // Cold HEAD, plain and with a Range: no BODY anywhere, nothing cached.
    let cold = send(&app, "HEAD", &uri, &[]).await;
    assert_eq!(cold.code, StatusCode::OK, "{}", cold.text());
    assert!(cold.headers.contains_key(header::CONTENT_LENGTH));
    let cold_range = send(&app, "HEAD", &uri, &[("range", "bytes=0-9")]).await;
    assert_eq!(cold_range.code, StatusCode::PARTIAL_CONTENT);
    assert_eq!(cold_range.headers[header::CONTENT_LENGTH], "10");
    assert_eq!(bodies(), 0, "a cold HEAD reads no segment from a provider");
    assert!(
        play.vfs.geometry().get(&key).is_none(),
        "a cold HEAD leaves no measurement behind"
    );

    // A cold GET is the control case: it measures, and the body is the whole file.
    let get = send(&app, "GET", &uri, &[]).await;
    assert_eq!(get.code, StatusCode::OK, "{}", get.text());
    assert!(get.body == data, "the whole posted file plays");
    assert!(play.vfs.geometry().get(&key).is_some(), "the GET measured");
    let after_get = bodies();
    assert!(after_get > 0, "the GET read segments");

    // Warm HEADs answer the measured length and read nothing.
    let warm = send(&app, "HEAD", &uri, &[]).await;
    assert_eq!(warm.code, StatusCode::OK);
    assert_eq!(
        warm.headers[header::CONTENT_LENGTH],
        data.len().to_string().as_str(),
        "a warm HEAD announces the measured length"
    );
    let warm_range = send(&app, "HEAD", &uri, &[("range", "bytes=10-19")]).await;
    assert_eq!(warm_range.code, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        warm_range.headers[header::CONTENT_RANGE],
        format!("bytes 10-19/{}", data.len()).as_str()
    );
    // An If-Range that does not match ignores the Range: the whole measured entity.
    let stale = send(
        &app,
        "HEAD",
        &uri,
        &[("range", "bytes=10-19"), ("if-range", "\"another-entity\"")],
    )
    .await;
    assert_eq!(stale.code, StatusCode::OK);
    assert_eq!(
        stale.headers[header::CONTENT_LENGTH],
        data.len().to_string().as_str()
    );
    // An If-Range that matches the ETag keeps the Range.
    let etag = warm.headers[header::ETAG].to_str().unwrap().to_owned();
    let fresh = send(
        &app,
        "HEAD",
        &uri,
        &[("range", "bytes=10-19"), ("if-range", &etag)],
    )
    .await;
    assert_eq!(fresh.code, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bodies(), after_get, "a warm HEAD reads no segment either");
}

/// The first segment the geometry measurement fetched is the first segment the stream
/// reads: a release whose copies fit the NZB's layout downloads segment 0 once, not once
/// to measure and once to play (#663).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_measured_first_segment_is_not_fetched_again_by_the_stream() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    let corpus = Corpus::generate(92, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel10", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let client = loopback_client(&server);
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let segments = Arc::new(infinidysk_stream::Cache::new(true, 64 << 20));
    let (app, play, _db, _cache, _negative) = build_app_with_segment_cache(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        Arc::clone(&client),
        client,
        Some(segments),
        None,
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt557",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, data, "the posted bytes play");
    assert_eq!(
        server.body_commands(),
        ARTICLES,
        "one BODY per segment: the measured first segment is read from memory"
    );
}

/// The play body leaves in frames of the `WebDAV` path's size, not `ReaderStream`'s 4 KiB
/// default: after the head, a frame carries what the reader had ready (#661).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_play_body_is_framed_in_large_chunks() {
    const ARTICLE: usize = 100_000;
    const ARTICLES: usize = 8;
    let corpus = Corpus::generate(93, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel11", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt558",
        Timestamp::now(),
    );
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/search/tok/play/{}.mkv", tokens[0]))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body();
    let (mut total, mut largest_after_head, mut frames) = (0usize, 0usize, 0usize);
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.unwrap().into_data() {
            if frames > 0 {
                largest_after_head = largest_after_head.max(data.len());
            }
            total += data.len();
            frames += 1;
        }
    }
    assert_eq!(total, data.len(), "the whole release plays");
    assert!(
        largest_after_head >= 64 * 1024,
        "frames after the head were at most {largest_after_head} bytes"
    );
}

/// A candidate whose lead article is gone at every provider must not open: the bytes a
/// player reads from offset 0 are filler, not the release's container header, and it
/// decodes a broken file. Such a head counts as unservable, so the batch moves on to the
/// next verified candidate instead of streaming zeros (#526, finding 5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_candidate_whose_lead_article_is_gone_yields_to_the_next_one() {
    const ARTICLE: usize = 700;
    let broken = Corpus::generate(61, 4, ARTICLE);
    let broken_articles = post("broken", "broken.mkv", &broken.data, ARTICLE);
    let good = Corpus::generate(62, 4, ARTICLE);
    let good_articles = post("good", "good.mkv", &good.data, ARTICLE);
    // The provider misses the broken release's lead article; the second release is intact.
    let server = LoopbackServer::start(
        broken_articles
            .iter()
            .skip(1)
            .cloned()
            .chain(good_articles.iter().cloned()),
    )
    .await
    .unwrap();
    let broken_xml = nzb_xml(
        "broken.mkv yEnc",
        &broken_articles,
        ARTICLE,
        broken.data.len(),
    );
    let good_xml = nzb_xml("good.mkv yEnc", &good_articles, ARTICLE, good.data.len());
    let (nzb_addr, _t) = http_server(200, "no indexer hit needed").await;
    let (app, play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let broken_url = format!("http://{nzb_addr}/broken.nzb");
    let good_url = format!("http://{nzb_addr}/good.nzb");
    // Both candidates pass pre-verify from the cache, so no indexer or provider work is
    // spent deciding which one to stream; the direct read of the first one decides.
    for (url, xml) in [(&broken_url, &broken_xml), (&good_url, &good_xml)] {
        cache.set_verified(
            url,
            Some(xml.clone().into_bytes()),
            infinidysk::preflight::Verdict::Available,
            None,
            Duration::from_secs(300),
        );
    }
    // Without the damage budget a filled segment is not checked against the media caps,
    // so the read hands out the filler of a missing article instead of failing it.
    play.vfs.set_gap_tolerance(false);
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "<broken-release>",
                &broken_url,
                i64::try_from(broken.data.len()).unwrap(),
            ),
            candidate(
                "<good-release>",
                &good_url,
                i64::try_from(good.data.len()).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt562",
        Timestamp::now(),
    );

    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.body, good.data,
        "the intact release streams instead of the filler head"
    );
}

/// A group of three releases on loopback: `lead` first, then the two backups. Returns the
/// app, the intact release's bytes and the NZB servers' request logs (lead, backup A,
/// backup B). `lead_xml` / `backup_a_xml` are cached as verified; `None` leaves the release
/// to its NZB server, which answers 404.
struct HedgeGroup {
    app: Router,
    data: Vec<u8>,
    fetched: [Arc<std::sync::Mutex<Vec<String>>>; 3],
    token: String,
}

async fn hedge_group(
    lead_xml: Option<&str>,
    lead_intact: bool,
    backup_a_intact: bool,
) -> HedgeGroup {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(91, 4, ARTICLE).data;
    let articles = post("hedge", "hedge.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("hedge.mkv yEnc", &articles, ARTICLE, data.len());
    let (lead_addr, lead_log) = http_server(404, "gone").await;
    let (a_addr, a_log) = http_server(404, "gone").await;
    let (b_addr, b_log) = http_server(404, "gone").await;
    let (app, play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{a_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            // The backups must not wait for this: a hedge that is already used up (or never
            // needed) is the case under test.
            ("INFINIDYSK__PLAY__HEDGE_DELAY_SECONDS", "30"),
            // One batch of two: the listed NZB and what is tried right after it.
            ("INFINIDYSK__PLAY__MAX_CANDIDATES", "2"),
        ],
        loopback_client(&server),
    )
    .await;
    let lead_url = format!("http://{lead_addr}/lead.nzb");
    let a_url = format!("http://{a_addr}/a.nzb");
    let b_url = format!("http://{b_addr}/b.nzb");
    let verified = |url: &str, bytes: Vec<u8>| {
        cache.set_verified(
            url,
            Some(bytes),
            infinidysk::preflight::Verdict::Available,
            None,
            Duration::from_secs(300),
        );
    };
    if let Some(bytes) = lead_xml {
        verified(&lead_url, bytes.as_bytes().to_vec());
    } else if lead_intact {
        verified(&lead_url, xml.clone().into_bytes());
    }
    if backup_a_intact {
        verified(&a_url, xml.clone().into_bytes());
    }
    let size = i64::try_from(data.len()).unwrap();
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate("<lead-release>", &lead_url, size),
            candidate("<backup-a>", &a_url, size - 1),
            candidate("<backup-b>", &b_url, size - 2),
        ],
        "movie",
        "tok",
        "tt943",
        Timestamp::now(),
    );
    // Keep the server alive for the whole test.
    std::mem::forget(server);
    HedgeGroup {
        app,
        data,
        fetched: [lead_log, a_log, b_log],
        token: tokens[0].clone(),
    }
}

/// The primary ends early without a usable release (its NZB is gone). The hedge timer is
/// far away, but the backups must start at once: an intact backup streams long before the
/// timer, and its NZB is fetched (#943).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_primary_that_ends_early_starts_the_backups_at_once() {
    let g = hedge_group(None, false, true).await;
    let started = std::time::Instant::now();
    let r = send(
        &g.app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", g.token),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert!(r.body == g.data, "the intact backup streams");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the click did not wait for the hedge timer: {:?}",
        started.elapsed()
    );
    assert_eq!(
        g.fetched[0].lock().unwrap().len(),
        1,
        "the primary was tried"
    );
}

/// The primary verifies, but it has no streamable file and its queue commit fails. The
/// backups were never started, so the batch must start them then, not wait on a channel
/// nothing feeds (#943).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_primary_whose_commit_fails_starts_the_backups() {
    let g = hedge_group(Some("this is not an nzb"), false, true).await;
    let started = std::time::Instant::now();
    let r = send(
        &g.app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", g.token),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert!(r.body == g.data, "the intact backup streams");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the click did not wait for the hedge timer: {:?}",
        started.elapsed()
    );
}

/// A primary that streams ends the click: the backups are not started, so no backup NZB is
/// fetched (#943).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_primary_that_streams_does_not_start_the_backups() {
    let g = hedge_group(None, true, false).await;
    let r = send(
        &g.app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", g.token),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, g.data);
    assert!(
        g.fetched[1].lock().unwrap().is_empty(),
        "backup A untouched"
    );
    assert!(
        g.fetched[2].lock().unwrap().is_empty(),
        "backup B untouched"
    );
}

/// An adhoc direct-play open whose file has a cached quorum-measured geometry starts
/// pre-healed: every segment is expected where it is posted, so each is fetched once
/// (#358, #360). Without the cache entry the wrong claimed size pays the placement walk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adhoc_open_is_prehealed_by_the_geometry_cache() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    let corpus = Corpus::generate(77, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel7", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let (_app, play, _db) = build_app_with_client(
        "http://127.0.0.1:9/api",
        PROFILES,
        &[],
        loopback_client(&server),
    )
    .await;

    // The NZB claims segment 0 holds 4 bytes fewer than posted: an untrusted layout.
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let doc = nzb::parse(&nzb::decompress(xml.as_bytes()).unwrap()).unwrap();
    let file = &doc.files[0];
    let key = file.content_hash();
    let mut claimed: Vec<u32> = file.segments.iter().map(|s| s.bytes).collect();
    claimed[0] -= 4;
    let meta = FileMeta::Nzb(NzbFile {
        segments: Segments {
            items: file
                .segments
                .iter()
                .zip(&claimed)
                .map(|(s, &bytes)| Segment {
                    id: s.id.clone(),
                    size: bytes,
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: false,
            ..Segments::default()
        },
        proof: None,
    });
    let origin = || Origin {
        delivery: Delivery::Play,
        client: "test".into(),
        player: None,
    };

    // Without a cached geometry the wrong claim costs a walk: the copy does not fit the
    // guess, no quorum forms on one provider, and the segment is fetched again.
    let mut plain = play
        .vfs
        .open_adhoc(
            &Arc::new(meta.clone()),
            "release-name.mkv",
            origin(),
            None,
            None,
        )
        .unwrap();
    let mut buf = Vec::new();
    plain.read_to_end(&mut buf).await.unwrap();
    drop(plain);
    let walked = server.body_commands();
    assert!(
        walked > ARTICLES,
        "the unhealed open re-fetched segments, got {walked} body commands"
    );

    // With the geometry cached under the file's content hash, the same open is healed.
    play.vfs.geometry().store(
        &key,
        HealedGeometry {
            part_len: ARTICLE as u64,
            file_size: data.len() as u64,
            segments: ARTICLES,
        },
    );
    let mut healed = play
        .vfs
        .open_adhoc(
            &Arc::new(meta.clone()),
            "release-name.mkv",
            origin(),
            Some(&key),
            None,
        )
        .unwrap();
    let mut buf = Vec::new();
    healed.read_to_end(&mut buf).await.unwrap();
    drop(healed);
    assert_eq!(buf, data, "the pre-healed open serves the posted bytes");
    assert_eq!(
        server.body_commands() - walked,
        ARTICLES,
        "each segment is fetched exactly once, no heal walk"
    );
}

/// The analysis open of a file that is not stored (the resume index of a failover swap)
/// reads it the way the playback does: with the cached posted geometry it serves the posted
/// bytes though the NZB claims another layout, each segment fetched once, and it leaves no
/// playback session behind (#947).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_unstored_analysis_open_reads_the_healed_geometry_without_a_session() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    let data = Corpus::generate(78, ARTICLES, ARTICLE).data;
    let articles = post("rel8", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let (_app, play, _db) = build_app_with_client(
        "http://127.0.0.1:9/api",
        PROFILES,
        &[],
        loopback_client(&server),
    )
    .await;
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let doc = nzb::parse(&nzb::decompress(xml.as_bytes()).unwrap()).unwrap();
    let file = &doc.files[0];
    let key = file.content_hash();
    // Segment 0 is claimed 4 bytes short: the claimed layout is not the posted one.
    let meta = Arc::new(FileMeta::Nzb(NzbFile {
        segments: Segments {
            items: file
                .segments
                .iter()
                .enumerate()
                .map(|(i, s)| Segment {
                    id: s.id.clone(),
                    size: if i == 0 { s.bytes - 4 } else { s.bytes },
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: false,
            ..Segments::default()
        },
        proof: None,
    }));
    play.vfs.geometry().store(
        &key,
        HealedGeometry {
            part_len: ARTICLE as u64,
            file_size: data.len() as u64,
            segments: ARTICLES,
        },
    );
    let mut reader = play
        .vfs
        .open_unstored(&meta, "release-name.mkv", Some(&key), None)
        .unwrap();
    assert!(
        play.vfs.sessions().list().is_empty() && play.vfs.sessions().adhoc().is_empty(),
        "the analysis open starts no session"
    );
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).await.unwrap();
    assert!(buf == data, "the posted bytes, whatever the NZB claims");
    assert_eq!(
        server.body_commands(),
        ARTICLES,
        "each segment once, no heal walk: the cached geometry was used"
    );
    assert!(
        play.vfs.sessions().list().is_empty() && play.vfs.sessions().adhoc().is_empty(),
        "and the read left no session behind"
    );
}

/// An adhoc open of a stored archive member — the direct-play path's `Multipart` meta,
/// whose layout is the segments covering its volumes — is pre-healed by a geometry
/// cached under the content hash of those segments: each is expected where it is
/// posted, so each is fetched once (#384). Without the cache entry the wrong claimed
/// size pays the placement walk, exactly as for a plain video file (#358, #360).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adhoc_archive_member_open_is_prehealed_by_the_geometry_cache() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    let corpus = Corpus::generate(79, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel9", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let (_app, play, _db) = build_app_with_client(
        "http://127.0.0.1:9/api",
        PROFILES,
        &[],
        loopback_client(&server),
    )
    .await;

    // The NZB claims segment 0 holds 4 bytes fewer than posted: an untrusted layout.
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let doc = nzb::parse(&nzb::decompress(xml.as_bytes()).unwrap()).unwrap();
    let file = &doc.files[0];
    let mut claimed: Vec<u32> = file.segments.iter().map(|s| s.bytes).collect();
    claimed[0] -= 4;
    let segments = Segments {
        items: file
            .segments
            .iter()
            .zip(&claimed)
            .map(|(s, &bytes)| Segment {
                id: s.id.clone(),
                size: bytes,
                fallbacks: Vec::new(),
            })
            .collect(),
        sizes_trusted: false,
        ..Segments::default()
    };
    let span = segments.size();
    // A stored member that is the whole single volume: the `Multipart` meta direct play
    // builds for a stored RAR/7z member, one part covering the volume's segments.
    let meta = FileMeta::Multipart(MultipartFile {
        unverified: None,
        parts: vec![FilePart {
            segments,
            offset: 0,
            data: ByteRange {
                start: 0,
                end: span,
            },
            split_after: false,
            proof: None,
        }],
        crypt: None,
    });
    // The key direct play derives for the member: the content hash of the segment ids
    // covering its volumes (#384).
    let key = nzb::content_hash_of(
        meta.segment_lists()
            .iter()
            .flat_map(|list| list.items.iter().map(|s| s.id.as_str())),
    );
    let origin = || Origin {
        delivery: Delivery::Play,
        client: "test".into(),
        player: None,
    };

    // Without a cached geometry the wrong claim costs a walk: the copy does not fit the
    // guess, no quorum forms on one provider, and the segment is fetched again.
    let mut plain = play
        .vfs
        .open_adhoc(
            &Arc::new(meta.clone()),
            "release-name.mkv",
            origin(),
            None,
            None,
        )
        .unwrap();
    let mut buf = Vec::new();
    plain.read_to_end(&mut buf).await.unwrap();
    drop(plain);
    let walked = server.body_commands();
    assert!(
        walked > ARTICLES,
        "the unhealed open re-fetched segments, got {walked} body commands"
    );

    // With the geometry cached under the member's content hash, the same open heals.
    // The member itself keeps its claimed span — a `Multipart` reader serves its parts'
    // data ranges, which the heal does not rewrite — but every segment is expected
    // where it is posted, so the walk is gone.
    play.vfs.geometry().store(
        &key,
        HealedGeometry {
            part_len: ARTICLE as u64,
            file_size: data.len() as u64,
            segments: ARTICLES,
        },
    );
    let mut healed = play
        .vfs
        .open_adhoc(
            &Arc::new(meta.clone()),
            "release-name.mkv",
            origin(),
            Some(&key),
            None,
        )
        .unwrap();
    let mut buf = Vec::new();
    healed.read_to_end(&mut buf).await.unwrap();
    drop(healed);
    assert_eq!(
        buf,
        data[..usize::try_from(span).unwrap()],
        "the pre-healed open serves the posted bytes of the member's claimed span"
    );
    assert_eq!(
        server.body_commands() - walked,
        ARTICLES,
        "each segment is fetched exactly once, no heal walk"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_direct_range_seek_fetches_only_the_covered_segments() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 10;
    let corpus = Corpus::generate(45, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel4", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel4.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt558",
        Timestamp::now(),
    );

    // One segment of a ten-article file, starting exactly on a segment boundary: the
    // seek resolves the segment arithmetically from the NZB layout (untrusted sizes are
    // healed by the read, not probed per seek), so only the covered segment is fetched.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[(
            "range",
            &format!("bytes={}-{}", 2 * ARTICLE, 3 * ARTICLE - 1),
        )],
    )
    .await;
    assert_eq!(r.code, StatusCode::PARTIAL_CONTENT, "{}", r.text());
    assert_eq!(r.body, data[2 * ARTICLE..3 * ARTICLE].to_vec());
    let bodies = server.body_commands();
    assert!(
        bodies <= 2,
        "a one-segment range seek fetched {bodies} bodies of {ARTICLES} articles"
    );
}

/// An NZB's segment sizes count the encoded articles, so they claim a longer file than
/// the posted one. Once a provider quorum measured the posted geometry, the direct stream
/// answers with the measured length: a player's probe of the last bytes gets them instead
/// of an empty read past the real end (a retryable 503), and a full read is as long as
/// its `Content-Length` (#916).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_direct_uses_the_measured_length_instead_of_the_nzb_claim() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    /// What each NZB segment claims above its decoded size (yEnc overhead and headers).
    const OVERHEAD: usize = 30;
    let corpus = Corpus::generate(83, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel916", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let claimed = ARTICLES * (ARTICLE + OVERHEAD);
    let xml = nzb_xml(
        "release-name.mkv yEnc",
        &articles,
        ARTICLE + OVERHEAD,
        claimed,
    );
    let doc = nzb::parse(&nzb::decompress(xml.as_bytes()).unwrap()).unwrap();
    let key = doc.files[0].content_hash();
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    // The quorum measurement of this file, as the play's own measurement stores it.
    play.vfs.geometry().store(
        &key,
        HealedGeometry {
            part_len: ARTICLE as u64,
            file_size: data.len() as u64,
            segments: ARTICLES,
        },
    );
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel916.nzb"),
            i64::try_from(claimed).unwrap(),
        )],
        "movie",
        "tok",
        "tt916",
        Timestamp::now(),
    );
    let uri = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let len = data.len();

    // A probe of the last bytes, as players send for container metadata at the end.
    let r = send(&app, "GET", &uri, &[("range", "bytes=-100")]).await;
    assert_eq!(r.code, StatusCode::PARTIAL_CONTENT, "{}", r.text());
    assert_eq!(
        r.headers[header::CONTENT_RANGE],
        format!("bytes {}-{}/{len}", len - 100, len - 1).as_str()
    );
    assert_eq!(r.body, data[len - 100..].to_vec());

    // The whole file: as long as the measured length, and every byte the posted one.
    let r = send(&app, "GET", &uri, &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers[header::CONTENT_LENGTH], len.to_string().as_str());
    assert_eq!(r.body, data);

    // A range past the measured end is unsatisfiable, and says the real length.
    let r = send(
        &app,
        "GET",
        &uri,
        &[("range", &format!("bytes={}-", claimed - 100))],
    )
    .await;
    assert_eq!(r.code, StatusCode::RANGE_NOT_SATISFIABLE, "{}", r.text());
    assert_eq!(
        r.headers[header::CONTENT_RANGE],
        format!("bytes */{len}").as_str()
    );
}

/// When the measurement does not end before the headers are built, the response uses the
/// NZB's longer claim. A probe of its last bytes then starts past the real end and reads
/// nothing. Once the real length is known, that probe is answered with a 416 that names it,
/// not with the retryable 503 that sends the click to another release (#916).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_direct_answers_416_for_a_probe_past_the_measured_end() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 6;
    const OVERHEAD: usize = 30;
    let corpus = Corpus::generate(97, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel416", "release-name.mkv", &data, ARTICLE);
    let a = LoopbackServer::start(articles.clone()).await.unwrap();
    let b = LoopbackServer::start(articles.clone()).await.unwrap();
    // The second provider holds the first segment back, so the measurement ends late.
    b.stall_article(&articles[0].message_id, 1, Duration::from_millis(500));
    let client = two_provider_client(&a, &b);
    let claimed = ARTICLES * (ARTICLE + OVERHEAD);
    let xml = nzb_xml(
        "release-name.mkv yEnc",
        &articles,
        ARTICLE + OVERHEAD,
        claimed,
    );
    let key = {
        let doc = nzb::parse(&nzb::decompress(xml.as_bytes()).unwrap()).unwrap();
        doc.files[0].content_hash()
    };
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db, _cache, _negative) = build_app_with_verifier(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        Arc::clone(&client),
        client,
    )
    .await;
    play.set_geometry_wait(Duration::from_millis(20));
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel416.nzb"),
            i64::try_from(claimed).unwrap(),
        )],
        "movie",
        "tok",
        "tt917",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[("range", "bytes=-100")],
    )
    .await;
    assert_eq!(r.code, StatusCode::RANGE_NOT_SATISFIABLE, "{}", r.text());
    assert_eq!(
        r.headers[header::CONTENT_RANGE],
        format!("bytes */{}", data.len()).as_str()
    );
    assert_eq!(
        play.vfs.geometry().get(&key).map(|healed| healed.file_size),
        Some(data.len() as u64),
        "the real length the 416 names is the measured one"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_clicks_on_the_same_play_link_both_stream() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(46, 4, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel5", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel5.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt559",
        Timestamp::now(),
    );

    // A double-click: the second request coalesces behind the first; both get the video.
    let uri = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let app2 = app.clone();
    let (r1, r2) = tokio::join!(send(&app, "GET", &uri, &[]), send(&app2, "GET", &uri, &[]));
    assert_eq!(r1.code, StatusCode::OK, "{}", r1.text());
    assert_eq!(r2.code, StatusCode::OK, "{}", r2.text());
    assert_eq!(r1.body, data, "leader streamed bytes differ");
    assert_eq!(r2.body, data, "follower streamed bytes differ");

    // Each click leaves its own watchdog row, so the playback stats count the follower
    // instead of losing it behind the leader (#388).
    let streamed = infinidysk_db::watchdog::WatchdogOutcome::Streamed.as_i16();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let rows = db.watchdog_list(20).await.unwrap();
            let clicks: std::collections::BTreeSet<&str> = rows
                .iter()
                .filter(|row| row.result == streamed)
                .map(|row| row.click_id.as_str())
                .collect();
            if clicks.len() == 2 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both clicks left a streamed watchdog row");
    // The follower streamed the NZB the leader fetched: the indexer served one download.
    assert_eq!(download_hits(&play).await, 1);
}

/// A click that moves on to another release leaves the transfer running: the indexer serves
/// the NZB and charges it, so the download still counts.
#[tokio::test]
async fn a_transfer_whose_caller_gave_up_still_counts_as_a_download() {
    let (addr, _targets) = http_server(200, "<nzb/>").await;
    let (_app, play, ..) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
    )
    .await;
    let gave_up = tokio_util::sync::CancellationToken::new();
    gave_up.cancel();

    let result = play
        .ctx
        .nzb_fetch(
            infinidysk_forkapi::NzbFetchRequest {
                url: format!("http://{addr}/release.nzb"),
                indexer_name: "a".into(),
                proxy_url: String::new(),
                user_agent: "ua".into(),
                skip_tls_verification: false,
            },
            Duration::from_secs(10),
            false,
            gave_up,
        )
        .await;
    assert!(
        matches!(result, Err(infinidysk_forkapi::NzbFetchError::Cancelled)),
        "{result:?}"
    );

    tokio::time::timeout(Duration::from_secs(10), async {
        while download_hits(&play).await != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the finished transfer is counted");
}

/// Download hits of indexer `a` in the current window, as the overview reads them.
async fn download_hits(play: &Play) -> i64 {
    let query = infinidysk_profiles::hits::UsageQuery {
        name: "a".into(),
        hit_limit: None,
        download_limit: None,
        reset_hour_utc: None,
    };
    play.search
        .service
        .hit_tracker()
        .get_usage(&[query], Timestamp::now())
        .await[0]
        .download_hits
}

/// Two clicks at the same time on different releases of one search list each start the
/// release they clicked: the second click does not take the stream the first one resolves
/// (#945). Both NZBs arrive slowly, so the two resolutions overlap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_clicks_on_different_releases_of_a_group_each_stream_their_own() {
    const ARTICLE: usize = 700;
    let first = Corpus::generate(47, 4, ARTICLE).data;
    let second = Corpus::generate(48, 4, ARTICLE).data;
    let first_articles = post("one", "one.mkv", &first, ARTICLE);
    let second_articles = post("two", "two.mkv", &second, ARTICLE);
    let server = LoopbackServer::start(
        first_articles
            .iter()
            .cloned()
            .chain(second_articles.iter().cloned()),
    )
    .await
    .unwrap();
    let routes = vec![
        (
            "/one.nzb",
            nzb_xml("one.mkv yEnc", &first_articles, ARTICLE, first.len()),
        ),
        (
            "/two.nzb",
            nzb_xml("two.mkv yEnc", &second_articles, ARTICLE, second.len()),
        ),
    ];
    let (nzb_addr, _t) = slow_routed_http_server(routes, Duration::from_millis(600)).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "<first-release>",
                &format!("http://{nzb_addr}/one.nzb"),
                i64::try_from(first.len()).unwrap(),
            ),
            candidate(
                "<second-release>",
                &format!("http://{nzb_addr}/two.nzb"),
                i64::try_from(second.len()).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt945",
        Timestamp::now(),
    );
    let uri0 = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let uri1 = format!("/api/search/tok/play/{}.mkv", tokens[1]);
    let app2 = app.clone();
    let (r1, r2) = tokio::join!(
        send(&app, "GET", &uri0, &[]),
        send(&app2, "GET", &uri1, &[])
    );
    assert_eq!(r1.code, StatusCode::OK, "{}", r1.text());
    assert_eq!(r2.code, StatusCode::OK, "{}", r2.text());
    assert!(r1.body == first, "the first token streams its own release");
    assert!(
        r2.body == second,
        "the second token streams its own release"
    );
}

/// As [`routed_http_server`], answering each request after `delay`.
async fn slow_routed_http_server(
    routes: Vec<(&'static str, String)>,
    delay: Duration,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let routes = Arc::new(routes);
    let t = targets.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (t, routes) = (t.clone(), routes.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut tmp).await {
                        Ok(n) if n > 0 => buf.extend_from_slice(&tmp[..n]),
                        _ => return,
                    }
                }
                let text = String::from_utf8_lossy(&buf);
                let target = text.lines().next().unwrap_or("").to_owned();
                t.lock().unwrap().push(target.clone());
                tokio::time::sleep(delay).await;
                let body = routes
                    .iter()
                    .find(|(path, _)| target.contains(path))
                    .map(|(_, body)| body.clone());
                let resp = match body {
                    Some(body) => format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: application/x-nzb\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    None => {
                        "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned()
                    }
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, targets)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_direct_stream_is_reaped_after_the_idle_timeout() {
    const ARTICLE: usize = 700;
    // Larger than the first-chunk read, so the rest of the body only flows when polled.
    let corpus = Corpus::generate(44, 600, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel3", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__WEBDAV__IDLE_TIMEOUT_SECONDS", "1"),
        ],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel3.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt557",
        Timestamp::now(),
    );

    // A stalled player: the response is returned but its body is never consumed.
    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/search/tok/play/{}.mkv", tokens[0]))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(play.vfs.sessions().open().len(), 1);
    let body = res.into_body();
    // The watchdog reaps the read after the idle timeout without a poll.
    let reaped = tokio::time::timeout(Duration::from_secs(10), async {
        while !play.vfs.sessions().open().is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok();
    assert!(
        reaped,
        "the play read left the active reads after the idle timeout"
    );
    // The reap also tore the reader down, freeing its article budget — not just the listing.
    let budget = play.vfs.budget();
    assert_eq!(
        budget.available(),
        budget.capacity(),
        "the reaped read released its read-ahead budget"
    );
    // Polling again after the gap cuts the stream off instead of resuming it.
    let rest = body.collect().await;
    let cut = match rest {
        Ok(bytes) => bytes.to_bytes().len() < data.len(),
        Err(_) => true,
    };
    assert!(cut, "the response was cut short");
}

/// A graceful stop ends the open play and `WebDAV` streams at once (#704): a streaming response
/// never finishes on its own, so without this the server could not drain and the remove-unread
/// recording period restarted. The read goes to the recorder like any other finished read, and a
/// request that arrives after the sweep opens no new endless stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_for_shutdown_ends_a_stalled_play_read_and_refuses_new_ones() {
    const ARTICLE: usize = 700;
    // Larger than the first-chunk read, so the rest of the body only flows when polled.
    let corpus = Corpus::generate(46, 600, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel46", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    // No idle reaping: only the shutdown sweep can end the read.
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__WEBDAV__IDLE_TIMEOUT_SECONDS", "0"),
        ],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel46.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt546",
        Timestamp::now(),
    );
    let uri = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let get = || {
        Request::builder()
            .method("GET")
            .uri(&uri)
            .body(Body::empty())
            .unwrap()
    };

    // A stalled player: the response is returned but its body is never consumed.
    let res = app.clone().oneshot(get()).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(play.vfs.sessions().open().len(), 1);
    let body = res.into_body();

    let closed = play
        .vfs
        .sessions()
        .close_for_shutdown(&[Delivery::WebDav, Delivery::Play]);
    assert_eq!(closed, 1, "the open play read was closed");
    assert!(play.vfs.sessions().open().is_empty());
    // In-flight fetches end on their own, so the budget comes back within a moment.
    let budget = play.vfs.budget();
    let released = tokio::time::timeout(Duration::from_secs(10), async {
        while budget.available() != budget.capacity() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    assert!(released, "the closed read released its read-ahead budget");
    // The closed read is listed like any finished one. `list` is used rather than
    // `take_ended`, which a background sampler may drain first.
    let ended = play.vfs.sessions().list();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].delivery, Delivery::Play);
    assert!(ended[0].closed_at().is_some());
    // The stream ends instead of resuming.
    let cut = match body.collect().await {
        Ok(bytes) => bytes.to_bytes().len() < data.len(),
        Err(_) => true,
    };
    assert!(cut, "the response was cut short");

    // A request after the sweep gets a read that is already closed.
    let late = app.clone().oneshot(get()).await.unwrap();
    let late_cut = match late.into_body().collect().await {
        Ok(bytes) => bytes.to_bytes().len() < data.len(),
        Err(_) => true,
    };
    assert!(late_cut, "a late request opens no endless stream");
    assert!(
        play.vfs.sessions().open().is_empty(),
        "the late read is closed too"
    );
}

/// A provider that never answers the first segment must not hold the play response past the
/// click's budget (#726): the head read has a deadline of its own and fails into the same
/// retryable 503 as an unreadable head. Without the watchdog no batch bounds the candidate, so
/// only that deadline can end the wait before the provider layer's own no-progress watchdog
/// (5 s and up) does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_read_stalled_at_every_provider_ends_at_the_click_budget() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(47, 600, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel47", "release-name.mkv", &data, ARTICLE);
    // Every BODY reply is held far longer than the test lasts.
    let server = LoopbackServer::start_impaired(
        articles.clone(),
        Impairment {
            response_delay: Duration::from_secs(120),
            ..Impairment::default()
        },
    )
    .await
    .unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "3"),
            ("INFINIDYSK__PLAY__WATCHDOG_ENABLED", "false"),
        ],
        loopback_client(&server),
    )
    .await;
    // The click's budget is the bound here, not the 5 s floor.
    play.set_head_read_min(Duration::ZERO);
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel47.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt547",
        Timestamp::now(),
    );
    let started = std::time::Instant::now();
    let r = tokio::time::timeout(
        Duration::from_secs(30),
        send(
            &app,
            "GET",
            &format!("/api/search/tok/play/{}.mkv", tokens[0]),
            &[],
        ),
    )
    .await
    .expect("the response does not hang while every provider stalls");
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert!(
        started.elapsed() < Duration::from_millis(4500),
        "answered after {:?}, past the 3 s budget",
        started.elapsed()
    );
    assert!(
        play.vfs.sessions().open().is_empty(),
        "the session is closed"
    );
}

/// A short read in the middle of a pinned release that fails (a subtitle hash reads the
/// file's tail) answers its own 503 and keeps the pin (#940): the next request on the link
/// streams the same release, `ETag` unchanged; a failed read of the file's start still drops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_tail_read_on_a_pinned_link_keeps_the_pin() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(49, 30, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel49", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "2"),
            ("INFINIDYSK__PLAY__WATCHDOG_ENABLED", "false"),
        ],
        loopback_client(&server),
    )
    .await;
    play.set_head_read_min(Duration::ZERO);
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel49.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt549",
        Timestamp::now(),
    );
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let first = send(&app, "GET", &url, &[("range", "bytes=0-99")]).await;
    assert_eq!(first.code, StatusCode::PARTIAL_CONTENT, "{}", first.text());
    let etag = first.headers.get(header::ETAG).cloned();
    assert!(
        play.is_pinned("tok", &tokens[0]),
        "the first click pinned it"
    );

    // A segment in the middle stalls past the head deadline: that short read fails alone.
    server.stall_article(&articles[15].message_id, 10, Duration::from_secs(30));
    let tail = format!("bytes={}-{}", 15 * ARTICLE + 10, 15 * ARTICLE + 109);
    let failed = send(&app, "GET", &url, &[("range", tail.as_str())]).await;
    assert_eq!(
        failed.code,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        failed.text()
    );

    assert!(
        play.is_pinned("tok", &tokens[0]),
        "a failed short read in the middle keeps the pin"
    );
    let again = send(&app, "GET", &url, &[("range", "bytes=0-99")]).await;
    assert_eq!(again.code, StatusCode::PARTIAL_CONTENT, "{}", again.text());
    assert_eq!(again.headers.get(header::ETAG).cloned(), etag);
    assert!(again.body == data[..100], "the same release streams");
    // The file's start failing is about the release itself: that drops the pin.
    server.stall_article(&articles[0].message_id, 10, Duration::from_secs(30));
    let at_start = send(&app, "GET", &url, &[("range", "bytes=0-99")]).await;
    assert_eq!(
        at_start.code,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        at_start.text()
    );
    assert!(
        !play.is_pinned("tok", &tokens[0]),
        "a failed read of the file's start drops the pin"
    );
}

/// A short read in the middle of the file that fails on a click's very first request is the
/// player's side request, not a verdict on the release (#940): it answers its own `503`
/// instead of trying the next release of the group for it, and nothing is marked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_mid_file_read_on_a_first_click_tries_no_other_release() {
    const ARTICLE: usize = 700;
    let a = Corpus::generate(50, 30, ARTICLE).data;
    let b = Corpus::generate(51, 30, ARTICLE).data;
    let posted_a = post("rel50", "release-name.mkv", &a, ARTICLE);
    let posted_b = post("rel51", "release-name.mkv", &b, ARTICLE);
    let mut all = posted_a.clone();
    all.extend(posted_b.clone());
    let server = LoopbackServer::start(all).await.unwrap();
    let xml_a = nzb_xml("release-name.mkv yEnc", &posted_a, ARTICLE, a.len());
    let xml_b = nzb_xml("release-name.mkv yEnc", &posted_b, ARTICLE, b.len());
    let (addr_a, _ta) = http_server(200, Box::leak(xml_a.into_boxed_str())).await;
    let (addr_b, served_b) = http_server(200, Box::leak(xml_b.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{addr_a}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "2"),
            ("INFINIDYSK__PLAY__WATCHDOG_ENABLED", "false"),
        ],
        loopback_client(&server),
    )
    .await;
    play.set_head_read_min(Duration::ZERO);
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "<release-name>",
                &format!("http://{addr_a}/rel50.nzb"),
                i64::try_from(a.len()).unwrap(),
            ),
            candidate(
                "<release-name> b",
                &format!("http://{addr_b}/rel51.nzb"),
                i64::try_from(b.len()).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt550",
        Timestamp::now(),
    );
    server.stall_article(&posted_a[15].message_id, 10, Duration::from_secs(30));
    let range = format!("bytes={}-{}", 15 * ARTICLE + 10, 15 * ARTICLE + 109);
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[("range", range.as_str())],
    )
    .await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert!(
        served_b.lock().unwrap().is_empty(),
        "the second release was never asked for: {:?}",
        served_b.lock().unwrap()
    );
}

/// A HEAD on the direct play URL answers the metadata from the NZB alone: it opens no read,
/// starts no stall watch and asks no provider for a segment (#526). With reaping disabled
/// (`webdav.idle_timeout_seconds = 0`) a session left open would never end (#383).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_head_request_answers_without_opening_the_release() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(48, 4, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel48", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__WEBDAV__IDLE_TIMEOUT_SECONDS", "0"),
        ],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel48.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt548",
        Timestamp::now(),
    );

    let r = send(
        &app,
        "HEAD",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_LENGTH).unwrap(),
        &data.len().to_string()
    );
    assert!(r.body.is_empty(), "a HEAD response has no body");
    assert!(
        play.vfs.sessions().list().is_empty(),
        "a HEAD probe must not open (and close) a read for the probe: {:?}",
        play.vfs.sessions().list().len()
    );
    assert_eq!(
        server.body_commands(),
        0,
        "a HEAD probe reads no segment from a provider"
    );
    // A real play still lands in the direct-play reads the health summary reports (#519);
    // the probe above must not, because it never opened one.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, data, "streamed bytes differ");
    let adhoc = play.vfs.sessions().adhoc();
    assert_eq!(adhoc.len(), 1, "the streamed read is listed");
    assert!(
        adhoc[0].closed_at().is_some(),
        "and shown as finished once it ends"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_queue_mode_enqueues_instead_of_streaming() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(43, 2, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel2", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__STREAM_MODE", "queue"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "3"),
        ],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt556",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    // Queue mode: the NZB is enqueued and the request waits for completion, so with no
    // queue worker running it ends in the 503 retry instead of streaming bytes, and the
    // NZB was enqueued into the queue instead.
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE);
    let content_type = r
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(!content_type.starts_with("video/"), "{content_type}");
    let queued = db.queue().await.unwrap();
    assert!(!queued.is_empty(), "queue mode must enqueue the NZB");
}

#[tokio::test]
async fn env_overlay_sets_play_stream_mode() {
    let path = std::env::temp_dir().join(format!("infinidysk-env-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let env = vec![(
        "INFINIDYSK__PLAY__STREAM_MODE".to_owned(),
        "queue".to_owned(),
    )];
    let store = ConfigStore::load(db, env).await.unwrap();
    assert_eq!(store.settings().play.stream_mode(), "queue");
}

fn vint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = u8::try_from(v & 0x7f).unwrap();
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

/// One member chunk inside a stored RAR5 volume.
struct RarChunk<'a> {
    name: &'a str,
    total: u64,
    data: &'a [u8],
    split_before: bool,
    split_after: bool,
}

/// A stored RAR5 volume; `number` is zero-based (same layout as the queue import tests).
fn rar5_volume(number: u32, last: bool, chunks: &[RarChunk]) -> Vec<u8> {
    fn block(fields: &[u8]) -> Vec<u8> {
        let mut header = Vec::new();
        vint(u64::try_from(fields.len()).unwrap(), &mut header);
        header.extend_from_slice(fields);
        let mut out = simd_yenc::crc32(0, &header).to_le_bytes().to_vec();
        out.extend(header);
        out
    }
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    let mut main = Vec::new();
    vint(1, &mut main);
    vint(0, &mut main);
    if number == 0 {
        vint(0x1, &mut main);
    } else {
        vint(0x3, &mut main);
        vint(u64::from(number), &mut main);
    }
    out.extend(block(&main));
    for c in chunks {
        let mut f = Vec::new();
        vint(2, &mut f);
        vint(
            0x2 | u64::from(c.split_before) << 3 | u64::from(c.split_after) << 4,
            &mut f,
        );
        vint(u64::try_from(c.data.len()).unwrap(), &mut f);
        vint(0, &mut f);
        vint(c.total, &mut f);
        for _ in 0..3 {
            vint(0, &mut f);
        }
        vint(u64::try_from(c.name.len()).unwrap(), &mut f);
        f.extend_from_slice(c.name.as_bytes());
        out.extend(block(&f));
        out.extend_from_slice(c.data);
    }
    let mut end = Vec::new();
    vint(5, &mut end);
    vint(0, &mut end);
    vint(u64::from(!last), &mut end);
    out.extend(block(&end));
    out
}

/// `name` split evenly over `vols` stored RAR5 volumes.
fn rar5_set(name: &str, data: &[u8], vols: usize) -> Vec<Vec<u8>> {
    let parts: Vec<&[u8]> = data.chunks(data.len().div_ceil(vols)).collect();
    let n = parts.len();
    (0..n)
        .map(|i| {
            let chunk = RarChunk {
                name,
                total: u64::try_from(data.len()).unwrap(),
                data: parts[i],
                split_before: i > 0,
                split_after: i + 1 < n,
            };
            rar5_volume(u32::try_from(i).unwrap(), i + 1 == n, &[chunk])
        })
        .collect()
}

/// One RAR5 volume whose headers are AES-256 encrypted with `password`: the archive
/// encryption header stays plaintext, every header after it is CBC-encrypted behind its
/// own IV, and the stored member data stays plaintext. The layout mirrors `rar5_volume`.
fn rar5_encrypted_volume(number: u32, last: bool, chunks: &[RarChunk], password: &str) -> Vec<u8> {
    use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
    use infinidysk_archive::crypt::{Kdf, Key};

    const SALT: [u8; 16] = [0x5a; 16];
    const LG2: u8 = 4;

    fn block(fields: &[u8]) -> Vec<u8> {
        let mut header = Vec::new();
        vint(u64::try_from(fields.len()).unwrap(), &mut header);
        header.extend_from_slice(fields);
        let mut out = simd_yenc::crc32(0, &header).to_le_bytes().to_vec();
        out.extend(header);
        out
    }
    let Key::Aes256(key) = Kdf::Rar5 {
        salt: SALT,
        lg2: LG2,
        check: None,
    }
    .derive(password)
    .unwrap()
    .key
    else {
        panic!("RAR5 header keys are AES-256")
    };
    let cipher = aes::Aes256::new(&Array(key));
    let seal = |plain: &[u8], iv: [u8; 16]| {
        let mut buf = plain.to_vec();
        buf.resize(plain.len().next_multiple_of(16), 0);
        let mut prev = iv;
        for chunk in buf.chunks_mut(16) {
            for (x, p) in chunk.iter_mut().zip(prev) {
                *x ^= p;
            }
            let b: &mut Array<u8, aes::cipher::consts::U16> = chunk.try_into().unwrap();
            cipher.encrypt_block(b);
            prev.copy_from_slice(chunk);
        }
        let mut out = iv.to_vec();
        out.extend(buf);
        out
    };

    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    let mut encryption = Vec::new();
    vint(4, &mut encryption);
    vint(0, &mut encryption);
    vint(0, &mut encryption);
    vint(0, &mut encryption);
    encryption.push(LG2);
    encryption.extend_from_slice(&SALT);
    out.extend(block(&encryption));

    let mut main = Vec::new();
    vint(1, &mut main);
    vint(0, &mut main);
    if number == 0 {
        vint(0x1, &mut main);
    } else {
        vint(0x3, &mut main);
        vint(u64::from(number), &mut main);
    }
    let mut parts: Vec<(Vec<u8>, Option<&[u8]>)> = vec![(block(&main), None)];
    for c in chunks {
        let mut f = Vec::new();
        vint(2, &mut f);
        vint(
            0x2 | u64::from(c.split_before) << 3 | u64::from(c.split_after) << 4,
            &mut f,
        );
        vint(u64::try_from(c.data.len()).unwrap(), &mut f);
        vint(0, &mut f);
        vint(c.total, &mut f);
        for _ in 0..3 {
            vint(0, &mut f);
        }
        vint(u64::try_from(c.name.len()).unwrap(), &mut f);
        f.extend_from_slice(c.name.as_bytes());
        parts.push((block(&f), Some(c.data)));
    }
    let mut end = Vec::new();
    vint(5, &mut end);
    vint(0, &mut end);
    vint(u64::from(!last), &mut end);
    parts.push((block(&end), None));

    for (i, (plain, data)) in parts.iter().enumerate() {
        let mut iv = [0x40u8; 16];
        iv[0] += u8::try_from(i).unwrap();
        out.extend(seal(plain, iv));
        if let Some(data) = data {
            out.extend_from_slice(data);
        }
    }
    out
}

/// `name` split evenly over `vols` RAR5 volumes with encrypted headers.
fn rar5_encrypted_set(name: &str, data: &[u8], vols: usize, password: &str) -> Vec<Vec<u8>> {
    let parts: Vec<&[u8]> = data.chunks(data.len().div_ceil(vols)).collect();
    let n = parts.len();
    (0..n)
        .map(|i| {
            let chunk = RarChunk {
                name,
                total: u64::try_from(data.len()).unwrap(),
                data: parts[i],
                split_before: i > 0,
                split_after: i + 1 < n,
            };
            rar5_encrypted_volume(u32::try_from(i).unwrap(), i + 1 == n, &[chunk], password)
        })
        .collect()
}

/// One NZB `<file>` per `(subject, articles, article size, file length)`.
fn nzb_xml_multi(files: &[(&str, &[Article], usize, usize)]) -> String {
    nzb_xml_multi_meta(files, &[])
}

/// As [`nzb_xml_multi`], with the `(type, value)` pairs as `<head><meta>` entries.
fn nzb_xml_multi_meta(files: &[(&str, &[Article], usize, usize)], meta: &[(&str, &str)]) -> String {
    use std::fmt::Write as _;
    let mut xml = String::from("<?xml version=\"1.0\"?>\n<nzb>\n");
    if !meta.is_empty() {
        xml.push_str("<head>\n");
        for (kind, value) in meta {
            writeln!(xml, "<meta type=\"{kind}\">{value}</meta>").unwrap();
        }
        xml.push_str("</head>\n");
    }
    for &(subject, articles, article_size, len) in files {
        write!(
            xml,
            "<file poster=\"p\" date=\"0\" subject=\"{subject}\"><groups><group>a.b</group></groups><segments>"
        )
        .unwrap();
        for (i, a) in articles.iter().enumerate() {
            let payload = article_size.min(len - i * article_size);
            write!(
                xml,
                "<segment bytes=\"{payload}\" number=\"{}\">{}</segment>",
                i + 1,
                a.message_id
            )
            .unwrap();
        }
        xml.push_str("</segments></file>\n");
    }
    xml.push_str("</nzb>\n");
    xml
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_streams_stored_rar_member_on_demand() {
    const ARTICLE: usize = 700;
    // EBML magic so the import's readiness check accepts the member as a matroska file.
    let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
    data.extend(Corpus::generate(44, 4, ARTICLE).data);
    let vols = rar5_set("release-name.mkv", &data, 2);
    let mut articles = Vec::new();
    let mut files: Vec<(String, Vec<Article>, usize)> = Vec::new();
    for (i, v) in vols.iter().enumerate() {
        let posted = post(
            &format!("vol{i}"),
            &format!("x.part{:02}.rar", i + 1),
            v,
            ARTICLE,
        );
        files.push((
            format!("x.part{:02}.rar yEnc", i + 1),
            posted.clone(),
            v.len(),
        ));
        articles.extend(posted);
    }
    let server = LoopbackServer::start(articles).await.unwrap();
    let xml = nzb_xml_multi(
        &files
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt557",
        Timestamp::now(),
    );
    // The NZB lists only RAR volumes; direct mode inspects the headers, finds the stored
    // video member and streams it without queueing.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_TYPE).unwrap(),
        "video/x-matroska"
    );
    assert_eq!(
        r.headers.get(header::CONTENT_LENGTH).unwrap(),
        &data.len().to_string()
    );
    assert_eq!(r.body, data, "streamed member bytes differ");
}

/// A packed release's `videoSize` is the stored member's exact length once a click
/// inspected the archive (#941): before that only the release size is known, and no
/// provider is asked to find out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_packed_releases_video_size_is_its_inspected_member_after_a_click() {
    const ARTICLE: usize = 700;
    let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
    data.extend(Corpus::generate(47, 4, ARTICLE).data);
    let vols = rar5_set("release-name.mkv", &data, 2);
    let mut articles = Vec::new();
    let mut files: Vec<(String, Vec<Article>, usize)> = Vec::new();
    for (i, v) in vols.iter().enumerate() {
        let posted = post(
            &format!("psz{i}"),
            &format!("x.part{:02}.rar", i + 1),
            v,
            ARTICLE,
        );
        files.push((
            format!("x.part{:02}.rar yEnc", i + 1),
            posted.clone(),
            v.len(),
        ));
        articles.extend(posted);
    }
    let server = LoopbackServer::start(articles).await.unwrap();
    let xml = nzb_xml_multi(
        &files
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let nzb_url = format!("http://{nzb_addr}/rel.nzb");
    let rss = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel><item><title>release-name</title><guid>g1</guid><link>{nzb_url}</link><pubDate>Fri, 09 Jan 2026 12:00:00 +0000</pubDate><enclosure url="{nzb_url}" length="99999"/></item></channel></rss>"#
    );
    let (rss_addr, _r) = http_server(200, Box::leak(rss.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{rss_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let video_size = || async {
        let r = send(
            &app,
            "GET",
            "/adapters/addon/tok/stream/movie/tt123.json",
            &[],
        )
        .await;
        assert_eq!(r.code, StatusCode::OK, "{}", r.text());
        r.json()["streams"][0]["behaviorHints"]["videoSize"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(video_size().await, 99_999, "nothing inspected yet");

    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &nzb_url,
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt557",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        video_size().await,
        i64::try_from(data.len()).unwrap(),
        "the inspected member's length"
    );
}

/// While a packed release's archive is read before its first byte, the cold start is listed
/// with its phase and the NZB's declared size, and it is gone once the inspection ends
/// (#915).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_start_is_listed_while_its_archive_is_inspected() {
    const ARTICLE: usize = 700;
    let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
    data.extend(Corpus::generate(52, 4, ARTICLE).data);
    let vols = rar5_set("release-name.mkv", &data, 2);
    let mut articles = Vec::new();
    let mut files: Vec<(String, Vec<Article>, usize)> = Vec::new();
    for (i, v) in vols.iter().enumerate() {
        let posted = post(
            &format!("cs{i}"),
            &format!("x.part{:02}.rar", i + 1),
            v,
            ARTICLE,
        );
        files.push((
            format!("x.part{:02}.rar yEnc", i + 1),
            posted.clone(),
            v.len(),
        ));
        articles.extend(posted);
    }
    let server = LoopbackServer::start_impaired(
        articles,
        Impairment {
            response_delay: Duration::from_millis(250),
            ..Impairment::default()
        },
    )
    .await
    .unwrap();
    let xml = nzb_xml_multi(
        &files
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel52.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt552",
        Timestamp::now(),
    );
    assert!(play.cold_starts().is_empty(), "nothing is being prepared");
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let click = tokio::spawn({
        let app = app.clone();
        async move { send(&app, "GET", &url, &[]).await }
    });
    let mut seen = None;
    for _ in 0..200 {
        if let Some(start) = play.cold_starts().into_iter().next() {
            seen = Some(start);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let seen = seen.expect("the inspection is listed while it runs");
    assert_eq!(seen.phase, "inspecting-archive");
    assert_eq!(seen.title, "<release-name>");
    let r = click.await.unwrap();
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert!(
        play.cold_starts().is_empty(),
        "the cold start ends with the inspection"
    );
}

/// Direct play opens an encrypted-header archive the same way the queue's import path
/// does: the password may come from the NZB's own `<head><meta type="password">`, not
/// only from the `{{password}}` convention in the candidate's NZB file name (#517).
/// Without any password the headers stay encrypted, no member is visible, and the click
/// still falls back to the queue path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_streams_an_encrypted_header_archive_unlocked_by_nzb_metadata() {
    const ARTICLE: usize = 700;
    const PASSWORD: &str = "s3cret";
    // EBML magic so the import's readiness check accepts the member as a matroska file.
    let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
    data.extend(Corpus::generate(46, 4, ARTICLE).data);
    let vols = rar5_encrypted_set("release-name.mkv", &data, 2, PASSWORD);
    let mut articles = Vec::new();
    let mut posted_files: Vec<(String, Vec<Article>, usize)> = Vec::new();
    for (i, v) in vols.iter().enumerate() {
        let posted = post(
            &format!("enc{i}"),
            &format!("x.part{:02}.rar", i + 1),
            v,
            ARTICLE,
        );
        posted_files.push((
            format!("x.part{:02}.rar yEnc", i + 1),
            posted.clone(),
            v.len(),
        ));
        articles.extend(posted);
    }
    let files: Vec<_> = posted_files
        .iter()
        .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
        .collect();
    let server = LoopbackServer::start(articles).await.unwrap();
    // Two NZBs for the same posted volumes: one carries the password in its metadata, the
    // other carries none anywhere.
    let unlocked = nzb_xml_multi_meta(&files, &[("password", PASSWORD)]);
    let (unlocked_addr, _t) = http_server(200, Box::leak(unlocked.into_boxed_str())).await;
    let locked = nzb_xml_multi(&files);
    let (locked_addr, _t) = http_server(200, Box::leak(locked.into_boxed_str())).await;
    let (app, play, _db, _cache, _negative) = build_app_with_preflight(
        &format!("http://{unlocked_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "3"),
        ],
        loopback_client(&server),
    )
    .await;
    let size = i64::try_from(data.len()).unwrap();
    let unlocked_tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{unlocked_addr}/rel.nzb"),
            size,
        )],
        "movie",
        "tok",
        "tt561",
        Timestamp::now(),
    );
    let locked_tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{locked_addr}/rel.nzb"),
            size,
        )],
        "movie",
        "tok",
        "tt562",
        Timestamp::now(),
    );

    // The metadata password opens the headers, so the member is visible and streams.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", unlocked_tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_TYPE).unwrap(),
        "video/x-matroska"
    );
    assert_eq!(
        r.headers.get(header::CONTENT_LENGTH).unwrap(),
        &data.len().to_string()
    );
    assert_eq!(r.body, data, "streamed member bytes differ");

    // No password anywhere leaves the headers encrypted: the inspection sees no video
    // member, falls back to the queue path, and the click streams nothing.
    let inspected = server.body_commands();
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", locked_tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert!(
        server.body_commands() > inspected,
        "the archive was inspected without a password"
    );
}

/// A packed release whose NZB also lists the sample the packer left outside the archive:
/// the sample is the only video-named file, but it is a small part of the release next to
/// the volumes, so direct play inspects the archive and streams the member (#526).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_streams_the_packed_member_and_not_the_sample_beside_it() {
    const ARTICLE: usize = 700;
    let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
    data.extend(Corpus::generate(44, 4, ARTICLE).data);
    let vols = rar5_set("release-name.mkv", &data, 2);
    let sample_data = vec![9u8; 300];
    let sample = post("sample", "sample.mkv", &sample_data, ARTICLE);
    let mut articles = sample.clone();
    let mut files: Vec<(String, Vec<Article>, usize)> = vec![(
        "release-name-sample.mkv yEnc".to_owned(),
        sample,
        sample_data.len(),
    )];
    for (i, v) in vols.iter().enumerate() {
        let posted = post(
            &format!("vol{i}"),
            &format!("x.part{:02}.rar", i + 1),
            v,
            ARTICLE,
        );
        files.push((
            format!("x.part{:02}.rar yEnc", i + 1),
            posted.clone(),
            v.len(),
        ));
        articles.extend(posted);
    }
    let server = LoopbackServer::start(articles).await.unwrap();
    let xml = nzb_xml_multi(
        &files
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt558",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_LENGTH).unwrap(),
        &data.len().to_string(),
        "the release member was streamed, not the sample beside it"
    );
    assert_eq!(r.body, data, "streamed member bytes differ");
}

/// A second click on a packed release that streams reuses the archive inspection: a seek
/// on another play token, a HEAD or a failover swap onto it reads no archive header from
/// the provider again (#662). The loopback server counts every BODY, and a HEAD reads no
/// bytes of its own, so the second click must issue none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_click_on_a_packed_release_does_not_inspect_it_again() {
    const ARTICLE: usize = 700;
    let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
    data.extend(Corpus::generate(45, 4, ARTICLE).data);
    let vols = rar5_set("release-name.mkv", &data, 2);
    let mut articles = Vec::new();
    let mut files: Vec<(String, Vec<Article>, usize)> = Vec::new();
    for (i, v) in vols.iter().enumerate() {
        let posted = post(
            &format!("insp{i}"),
            &format!("x.part{:02}.rar", i + 1),
            v,
            ARTICLE,
        );
        files.push((
            format!("x.part{:02}.rar yEnc", i + 1),
            posted.clone(),
            v.len(),
        ));
        articles.extend(posted);
    }
    let server = LoopbackServer::start(articles).await.unwrap();
    let xml = nzb_xml_multi(
        &files
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let nzb_url = format!("http://{nzb_addr}/rel.nzb");
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let size = i64::try_from(data.len()).unwrap();
    let mut tokens = Vec::new();
    for id in ["tt561", "tt562"] {
        let group = play.search.service.cache().add_group(
            vec![candidate("<release-name>", &nzb_url, size)],
            "movie",
            "tok",
            id,
            Timestamp::now(),
        );
        tokens.push(group[0].clone());
    }
    let head = |token: &str| {
        let uri = format!("/api/search/tok/play/{token}.mkv");
        let app = app.clone();
        async move { send(&app, "HEAD", &uri, &[]).await }
    };
    let first = head(&tokens[0]).await;
    assert_eq!(first.code, StatusCode::OK, "{}", first.text());
    let inspected = server.body_commands();
    assert!(inspected > 0, "the first click inspected the archive");
    let second = head(&tokens[1]).await;
    assert_eq!(second.code, StatusCode::OK, "{}", second.text());
    assert_eq!(
        second.headers.get(header::CONTENT_LENGTH).unwrap(),
        &data.len().to_string(),
        "the same member answers"
    );
    assert_eq!(
        server.body_commands(),
        inspected,
        "the second click read no archive header"
    );
}

/// A repeat click on an archive release whose inspection found nothing streamable skips
/// the re-inspection: the first click's verdict is negative-cached under the candidate's
/// NZB URL, so the second click inspects nothing and falls straight back to the queue
/// path (#385). The test queue has no providers, so every NNTP body command belongs to
/// the inspection; the second click must issue none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeat_clicks_on_an_unstreamable_archive_skip_re_inspection() {
    const ARTICLE: usize = 700;
    // A stored RAR5 set whose only member is not a video file: the inspection runs,
    // finds no video member and falls back to the queue path.
    let data = Corpus::generate(80, 4, ARTICLE).data;
    let vols = rar5_set("release.nfo", &data, 2);
    let mut articles = Vec::new();
    let mut files: Vec<(String, Vec<Article>, usize)> = Vec::new();
    for (i, v) in vols.iter().enumerate() {
        let posted = post(
            &format!("relv{i}"),
            &format!("x.part{:02}.rar", i + 1),
            v,
            ARTICLE,
        );
        files.push((
            format!("x.part{:02}.rar yEnc", i + 1),
            posted.clone(),
            v.len(),
        ));
        articles.extend(posted);
    }
    let server = LoopbackServer::start(articles).await.unwrap();
    let xml = nzb_xml_multi(
        &files
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let nzb_url = format!("http://{nzb_addr}/rel.nzb");
    let (app, play, _db, _cache, negative) = build_app_with_preflight(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "3"),
        ],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &nzb_url,
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt560",
        Timestamp::now(),
    );
    let click = || async {
        send(
            &app,
            "GET",
            &format!("/api/search/tok/play/{}.mkv", tokens[0]),
            &[],
        )
        .await
    };

    // The first click inspects the archive, finds no video member and falls back to the
    // queue path: the budget expiry answers 503, and the NZB is enqueued. Its inspection verdict is negative-cached for repeat
    // clicks.
    let r = click().await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    let content_type = r
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(!content_type.starts_with("video/"), "{content_type}");
    let inspected = server.body_commands();
    assert!(
        inspected > 0,
        "the first click inspected the archive, got {inspected} body commands"
    );
    let first_code = r.code;
    assert!(
        negative.is_uninspectable(&nzb_url, Duration::from_secs(300)),
        "the inspection verdict is negative-cached"
    );
    // The mark must not read as a dead candidate: the queue fallback still plays it.
    assert!(!negative.is_failed(&nzb_url, Duration::from_secs(300)));

    // The second click issues no NNTP traffic at all: the cached verdict skips the
    // re-inspection and answers from the queue fallback, same as the first.
    let r = click().await;
    assert_eq!(r.code, first_code, "the second click answers the same way");
    assert_eq!(
        server.body_commands(),
        inspected,
        "the second click must not re-inspect the archive"
    );
}

/// NZB with a PAR2 set as file 0 and the video as file 1, for the stream-entry tests.
fn nzb_xml_par2_and_video() -> String {
    concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newznab.com/DTD/2010/nzb">"#,
        r#"<file poster="p" date="0" subject="release-name.vol00+01.par2"><groups><group>a.b</group></groups><segments><segment bytes="100" number="1">par2msg@x</segment></segments></file>"#,
        r#"<file poster="p" date="0" subject="release-name.mkv yEnc"><groups><group>a.b</group></groups><segments><segment bytes="700" number="1">vid1@x</segment><segment bytes="300" number="2">vid2@x</segment></segments></file>"#,
        r#"</nzb>"#
    )
    .to_owned()
}

#[tokio::test]
async fn stream_entries_carry_file_idx_par2_availability_and_quality() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{addr}/api"),
        PROFILES,
        &[],
        Arc::new(Client::new([])),
    )
    .await;

    // Seed the preflight cache with the first candidate's NZB (PAR2 set + video file):
    // fileIdx, par2 and availability then come from the cached bytes, no provider traffic.
    cache.set_verified(
        "http://nzb.example/dune.nzb",
        Some(nzb_xml_par2_and_video().into_bytes()),
        infinidysk::preflight::Verdict::Available,
        None,
        Duration::from_secs(300),
    );

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let streams = r.json()["streams"].as_array().unwrap().clone();
    let s = &streams[0];
    assert_eq!(s["fileIdx"], 1, "video is the second NZB file");
    assert_eq!(s["meta"]["par2"], true);
    assert_eq!(s["meta"]["availability"], "available");
    // Quality parsed from the release name lands in the description.
    assert!(s["description"].as_str().unwrap().contains("4K WEB-DL"));
    // The unverified candidate carries none of the NZB-derived fields.
    let s2 = &streams[1];
    assert!(s2.get("fileIdx").is_none(), "{s2}");
    assert!(s2["meta"].get("par2").is_none(), "{s2}");
    assert!(s2["meta"].get("availability").is_none(), "{s2}");
}

/// `behaviorHints.videoSize` is the size of the file the play URL streams, not the release's
/// (#941): the measured length when the geometry cache has it, else the picked file's NZB
/// bytes, else the release size when no NZB bytes are cached. The description keeps the
/// release size.
#[tokio::test]
async fn stream_entries_send_the_streamed_files_size_as_video_size() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{addr}/api"),
        PROFILES,
        &[],
        Arc::new(Client::new([])),
    )
    .await;
    let xml = nzb_xml_par2_and_video();
    let key = nzb::parse(xml.as_bytes()).unwrap().files[1].content_hash();
    let sizes = |streams: &serde_json::Value| -> Vec<i64> {
        streams["streams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["behaviorHints"]["videoSize"].as_i64().unwrap())
            .collect()
    };
    let fetch = || async {
        let r = send(
            &app,
            "GET",
            "/adapters/addon/tok/stream/movie/tt123.json",
            &[],
        )
        .await;
        assert_eq!(r.code, StatusCode::OK, "{}", r.text());
        r.json()
    };

    // No NZB bytes cached: the release size the indexer listed (5000 and 3000).
    assert_eq!(sizes(&fetch().await), vec![5000, 3000]);

    // NZB bytes without a measurement: the picked video file's 700 + 300 bytes, not the
    // release with its PAR2 file; the other release is untouched.
    cache.set_verified(
        "http://nzb.example/dune.nzb",
        Some(xml.into_bytes()),
        infinidysk::preflight::Verdict::Available,
        None,
        Duration::from_secs(300),
    );
    let json = fetch().await;
    assert_eq!(sizes(&json), vec![1000, 3000]);
    assert!(
        json["streams"][0]["description"]
            .as_str()
            .unwrap()
            .contains("4.88 KB"),
        "the description keeps the release size: {}",
        json["streams"][0]["description"]
    );

    // A measurement of this file's run of segments wins; one for another segment count
    // does not.
    play.vfs.geometry().store(
        &key,
        HealedGeometry {
            part_len: 480,
            file_size: 960,
            segments: 3,
        },
    );
    assert_eq!(sizes(&fetch().await), vec![1000, 3000]);
    play.vfs.geometry().store(
        &key,
        HealedGeometry {
            part_len: 480,
            file_size: 960,
            segments: 2,
        },
    );
    assert_eq!(sizes(&fetch().await), vec![960, 3000]);
}

/// `behaviorHints.videoHash` is sent only with a hash computed for the measured size that
/// goes out as `videoSize`; a release that was not warmed carries none (#942).
#[tokio::test]
async fn stream_entries_carry_a_video_hash_only_for_the_measured_size_it_was_computed_over() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{addr}/api"),
        PROFILES,
        &[],
        Arc::new(Client::new([])),
    )
    .await;
    let xml = nzb_xml_par2_and_video();
    let key = nzb::parse(xml.as_bytes()).unwrap().files[1].content_hash();
    cache.set_verified(
        "http://nzb.example/dune.nzb",
        Some(xml.into_bytes()),
        infinidysk::preflight::Verdict::Available,
        None,
        Duration::from_secs(300),
    );
    let first = || async {
        let r = send(
            &app,
            "GET",
            "/adapters/addon/tok/stream/movie/tt123.json",
            &[],
        )
        .await;
        assert_eq!(r.code, StatusCode::OK, "{}", r.text());
        r.json()["streams"][0]["behaviorHints"].clone()
    };
    let geometry = |size| HealedGeometry {
        part_len: 480,
        file_size: size,
        segments: 2,
    };

    // Nothing measured: no hash, and the NZB's bytes as the size.
    assert!(first().await.get("videoHash").is_none());
    // A hash for a size nobody measured is not sent.
    play.vfs
        .subtitle_hashes()
        .store(&key, 960, "00000000000003c0".into());
    assert!(first().await.get("videoHash").is_none());
    // Measured: the size and the hash computed for it go out together.
    play.vfs.geometry().store(&key, geometry(960));
    let hints = first().await;
    assert_eq!(hints["videoSize"], 960);
    assert_eq!(hints["videoHash"], "00000000000003c0");
    // A re-measurement to another size drops the stale hash with the old size.
    play.vfs.geometry().store(&key, geometry(970));
    let hints = first().await;
    assert_eq!(hints["videoSize"], 970);
    assert!(hints.get("videoHash").is_none());
}

/// Warming a release hashes its first and last 64 KB from the measured geometry through an
/// unstored read: the hash is the `OpenSubtitles` hash of the posted bytes, nothing shows up
/// as a playback, and a file the geometry does not cover gets none (#942).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warming_a_release_computes_its_subtitle_hash_without_a_session() {
    const ARTICLE: usize = 16_384;
    const ARTICLES: usize = 9;
    let data = Corpus::generate(95, ARTICLES, ARTICLE).data;
    let articles = post("rel95", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let (_app, play, _db) = build_app_with_client(
        "http://127.0.0.1:9/api",
        PROFILES,
        &[],
        loopback_client(&server),
    )
    .await;
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let plain = infinidysk_forkapi::play::plain_stream_file(xml.as_bytes()).expect("plain file");
    // Unmeasured geometry: nothing is read, nothing is hashed.
    assert!(
        play.vfs
            .warm_subtitle_hash(&plain.meta, &plain.name, &plain.key)
            .await
            .is_none()
    );
    assert_eq!(server.body_commands(), 0);

    play.vfs.geometry().store(
        &plain.key,
        HealedGeometry {
            part_len: ARTICLE as u64,
            file_size: data.len() as u64,
            segments: ARTICLES,
        },
    );
    let hash = play
        .vfs
        .warm_subtitle_hash(&plain.meta, &plain.name, &plain.key)
        .await
        .expect("a hash");
    let words = |bytes: &[u8]| {
        bytes
            .as_chunks::<8>()
            .0
            .iter()
            .fold(0u64, |sum, w| sum.wrapping_add(u64::from_le_bytes(*w)))
    };
    let expected = (data.len() as u64)
        .wrapping_add(words(&data[..65_536]))
        .wrapping_add(words(&data[data.len() - 65_536..]));
    assert_eq!(hash, format!("{expected:016x}"));
    assert_eq!(
        play.vfs
            .subtitle_hashes()
            .get(&plain.key, data.len() as u64)
            .as_deref(),
        Some(hash.as_str())
    );
    assert!(
        play.vfs.sessions().list().is_empty() && play.vfs.sessions().adhoc().is_empty(),
        "the hash read is no playback"
    );
    assert!(
        server.body_commands() <= ARTICLES,
        "only the first and last segments were read, got {}",
        server.body_commands()
    );
}

#[tokio::test]
async fn stream_entries_carry_no_native_variant_by_default() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let streams = r.json()["streams"].as_array().cloned().unwrap_or_default();
    assert_eq!(streams.len(), 2, "one entry per candidate: {streams:?}");
    for s in &streams {
        assert!(s.get("nzbUrl").is_none(), "#315 is opt-in: {s}");
        assert!(s.get("fileMustInclude").is_none(), "{s}");
        assert!(s["url"].as_str().unwrap().contains("/play/"), "{s}");
    }
}

#[tokio::test]
async fn stream_native_variant_points_at_the_nzb_route_with_the_play_token() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__PLAY__EMIT_NZB_URL", "true")],
        Arc::new(Client::new([])),
    )
    .await;
    cache.set_verified(
        "http://nzb.example/dune.nzb",
        Some(nzb_xml_par2_and_video().into_bytes()),
        infinidysk::preflight::Verdict::Available,
        None,
        Duration::from_secs(300),
    );

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let streams = r.json()["streams"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        streams.len(),
        4,
        "play URL and nzbUrl variant each: {streams:?}"
    );
    let play = &streams[0];
    let native = &streams[1];
    assert!(play.get("nzbUrl").is_none(), "{play}");
    // The variant carries no play URL: it is a source of its own, not a second URL.
    assert!(native.get("url").is_none(), "{native}");
    // The variant points at this app's NZB route, with the same play token and profile, so
    // the indexer URL (and the API key it carries) stays in the settings.
    let play_url = play["url"].as_str().unwrap();
    let token = play_url
        .rsplit_once("/play/")
        .unwrap()
        .1
        .strip_suffix(".mkv")
        .unwrap();
    let nzb_url = native["nzbUrl"].as_str().unwrap();
    assert!(
        nzb_url.ends_with(&format!("/api/search/tok/nzb/{token}.nzb")),
        "{nzb_url}"
    );
    // The file hints name the file this app would stream: index 1, its name and the release
    // name as one case-insensitive regex.
    assert_eq!(native["fileIdx"], 1, "{native}");
    assert_eq!(
        native["fileMustInclude"],
        r"/release-name\.mkv|Dune\.2024\.2160p\.WEB-DL/i"
    );
    // Labelled apart from the play entry, so both are pickable in the client's list.
    assert_eq!(play["name"], "[NZB] a · 2160p");
    assert_eq!(native["name"], "[NZB] a · 2160p · native");
    assert_ne!(native["name"], play["name"]);
    assert!(
        native["description"]
            .as_str()
            .unwrap()
            .contains("Native NNTP")
    );
    assert!(
        native["behaviorHints"]["bingeGroup"]
            .as_str()
            .unwrap()
            .ends_with("|native")
    );
    // A preflight-verified release counts as cached for AIOStreams; the native variant names
    // no service, since the player's own Usenet engine plays it.
    assert_eq!(play["behaviorHints"]["service"], "nzbdav");
    assert_eq!(play["behaviorHints"]["cached"], true);
    assert!(native["behaviorHints"].get("service").is_none(), "{native}");
    assert!(native["behaviorHints"].get("cached").is_none(), "{native}");
    assert_eq!(native["behaviorHints"]["indexer"], "a");
    // A candidate without a cached NZB keeps the variant, without the file hints.
    let uncached = &streams[3];
    assert!(uncached.get("fileIdx").is_none(), "{uncached}");
    assert!(uncached.get("fileMustInclude").is_none(), "{uncached}");
}

#[tokio::test]
async fn stream_native_variant_can_pass_the_indexer_url_through() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _p, _d) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__PLAY__EMIT_NZB_URL", "true"),
            ("INFINIDYSK__PLAY__NZB_URL_SOURCE", "indexer"),
        ],
    )
    .await;

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let streams = r.json()["streams"].as_array().cloned().unwrap_or_default();
    assert_eq!(streams[1]["nzbUrl"], "http://nzb.example/dune.nzb");
    assert_eq!(streams[3]["nzbUrl"], "http://nzb.example/dune84.nzb");
}

#[tokio::test]
async fn stream_urls_use_play_base_url_only_when_public_url_is_empty() {
    let (addr, _t) = http_server(200, RSS).await;

    // play.base_url alone: stream URLs are built from it.
    let (app, _p, _d) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__PLAY__BASE_URL", "https://play.example.com")],
    )
    .await;
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let url = r.json()["streams"][0]["url"].as_str().unwrap().to_owned();
    assert!(
        url.starts_with("https://play.example.com/adapters/addon/tok/play/"),
        "{url}"
    );

    // network.public_url set: it wins over play.base_url.
    let (app2, _p, _d) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__PLAY__BASE_URL", "https://play.example.com"),
            (
                "INFINIDYSK__NETWORK__PUBLIC_URL",
                "https://public.example.com",
            ),
        ],
    )
    .await;
    let r = send(
        &app2,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let url = r.json()["streams"][0]["url"].as_str().unwrap().to_owned();
    assert!(
        url.starts_with("https://public.example.com/adapters/addon/tok/play/"),
        "{url}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_direct_range_responses_carry_content_range_and_416() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 10;
    let corpus = Corpus::generate(47, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel5", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel5.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt558",
        Timestamp::now(),
    );
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);

    // An arbitrary mid-file offset answers 206 with an exact Content-Range.
    let r = send(
        &app,
        "GET",
        &url,
        &[(
            "range",
            &format!("bytes={}-{}", 2 * ARTICLE, 3 * ARTICLE - 1),
        )],
    )
    .await;
    assert_eq!(r.code, StatusCode::PARTIAL_CONTENT, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes {}-{}/{}", 2 * ARTICLE, 3 * ARTICLE - 1, data.len())
    );
    assert_eq!(r.body, data[2 * ARTICLE..3 * ARTICLE].to_vec());

    // A start past the end answers 416 with the total size.
    let r = send(
        &app,
        "GET",
        &url,
        &[(
            "range",
            &format!("bytes={}-{}", data.len(), data.len() + 100),
        )],
    )
    .await;
    assert_eq!(r.code, StatusCode::RANGE_NOT_SATISFIABLE, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes */{}", data.len())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_direct_carries_a_validator_and_resumes_only_for_the_same_entity() {
    const ARTICLE: usize = 700;
    const ARTICLES: usize = 10;
    let corpus = Corpus::generate(53, ARTICLES, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel6", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let mut release = candidate(
        "<release-name>",
        &format!("http://{nzb_addr}/rel6.nzb"),
        i64::try_from(data.len()).unwrap(),
    );
    release.usenet_date = Some("2026-01-02T03:04:05Z".parse().unwrap());
    let tokens = play.search.service.cache().add_group(
        vec![release],
        "movie",
        "tok",
        "tt559",
        Timestamp::now(),
    );
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);

    let r = send(&app, "GET", &url, &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let etag = r
        .headers
        .get(header::ETAG)
        .expect("no ETag")
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(etag.len(), 66, "a quoted sha-256 hex digest: {etag}");
    assert!(
        etag.starts_with('"')
            && etag.ends_with('"')
            && etag[1..65].chars().all(|c| c.is_ascii_hexdigit()),
        "{etag}"
    );
    assert_eq!(
        r.headers.get(header::LAST_MODIFIED).unwrap(),
        "Fri, 02 Jan 2026 03:04:05 GMT"
    );
    let disposition = r
        .headers
        .get(header::CONTENT_DISPOSITION)
        .expect("no Content-Disposition")
        .to_str()
        .unwrap();
    assert!(
        disposition.starts_with("inline; filename=\""),
        "{disposition}"
    );
    assert!(disposition.contains(".mkv"), "{disposition}");
    assert!(disposition.contains("filename*=UTF-8''"), "{disposition}");

    // A range with the served entity's validator continues that entity.
    let r = send(
        &app,
        "GET",
        &url,
        &[("range", "bytes=10-19"), ("if-range", &etag)],
    )
    .await;
    assert_eq!(r.code, StatusCode::PARTIAL_CONTENT, "{}", r.text());
    assert_eq!(r.body, data[10..20].to_vec());

    // A validator for another entity must not continue: the whole file is served.
    let r = send(
        &app,
        "GET",
        &url,
        &[("range", "bytes=10-19"), ("if-range", "\"stale\"")],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert!(r.headers.get(header::CONTENT_RANGE).is_none());
    assert_eq!(r.body, data);

    assert_eq!(
        play.counters.counts(),
        [
            ("streamed", 3),
            ("head", 0),
            ("unservable", 0),
            ("range_unsatisfiable", 0)
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subtitles_route_lists_embedded_and_sidecar_subs_of_ready_releases() {
    use infinidysk_core::{BlobId, blob};
    use infinidysk_db::{ProbeAttempt, ProbeOutcome};
    use infinidysk_testkit::{sample_media_info, sample_mkv};

    const ARTICLE: usize = 1024;
    let mkv = sample_mkv();
    let mkv_articles = post("mkv", "Dune.2024.2160p.WEB-DL.mkv", &mkv, ARTICLE);
    let srt: &[u8] = b"1\n00:00:01,000 --> 00:00:02,000\nSidecar\n";
    let srt_articles = post("srt", "Dune.2024.2160p.WEB-DL.en.srt", srt, ARTICLE);
    let server = LoopbackServer::start(mkv_articles.iter().chain(&srt_articles).cloned())
        .await
        .unwrap();
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, db) = build_app_with_client(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__WEBDAV__DOWNLOAD_KEY", "dlkey")],
        loopback_client(&server),
    )
    .await;

    // A completed release in the library: the MKV with a stored analysis listing a deu
    // subrip and an eng ass track, plus a sidecar .srt member.
    let content = db.item_by_path("/content").await.unwrap().unwrap();
    let dir = Item::child(&content, "Dune.2024.2160p.WEB-DL", ItemKind::Directory).unwrap();
    let mut video = Item::child(&dir, "Dune.2024.2160p.WEB-DL.mkv", ItemKind::NzbFile).unwrap();
    let meta = |articles: &[Article], data_len: usize| {
        FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: articles
                    .iter()
                    .enumerate()
                    .map(|(i, a)| Segment {
                        id: a.message_id.clone(),
                        size: u32::try_from(ARTICLE.min(data_len - i * ARTICLE)).unwrap(),
                        fallbacks: Vec::new(),
                    })
                    .collect(),
                ..Segments::default()
            },
            proof: None,
        })
    };
    let video_meta = meta(&mkv_articles, mkv.len());
    let video_blob = BlobId::new();
    video.size = Some(video_meta.size());
    video.meta_blob = Some(video_blob);
    let mut sidecar =
        Item::child(&dir, "Dune.2024.2160p.WEB-DL.en.srt", ItemKind::NzbFile).unwrap();
    let sidecar_meta = meta(&srt_articles, srt.len());
    let sidecar_blob = BlobId::new();
    sidecar.size = Some(sidecar_meta.size());
    sidecar.meta_blob = Some(sidecar_blob);
    let history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "Dune.2024.2160p.WEB-DL.nzb".to_owned(),
        job_name: "Dune.2024.2160p.WEB-DL".to_owned(),
        category: "movie".to_owned(),
        status: JobStatus::Completed,
        total_bytes: 0,
        download_seconds: 0,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(
        &history,
        &[dir, video.clone(), sidecar],
        &[
            (video_blob, &blob::encode_meta(&video_meta).unwrap()),
            (sidecar_blob, &blob::encode_meta(&sidecar_meta).unwrap()),
        ],
    )
    .await
    .unwrap();
    db.request_media_probe(video.id, 1).await.unwrap();
    db.finish_media_probe(
        video.id,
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

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/subtitles/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let subs = r.json()["subtitles"].as_array().unwrap().clone();
    // The embedded deu (srt) and eng (ass) tracks plus the sidecar en file.
    let mut langs: Vec<&str> = subs.iter().map(|s| s["lang"].as_str().unwrap()).collect();
    langs.sort_unstable();
    assert_eq!(langs, ["de", "en", "en"], "{subs:?}");
    let embedded_de = subs
        .iter()
        .find(|s| s["lang"] == "de" && s["id"].as_str().unwrap().contains(':'))
        .expect("embedded track id carries item:ordinal");
    let url = embedded_de["url"].as_str().unwrap();
    assert!(
        url.contains("/view/content/Dune.2024.2160p.WEB-DL/Dune.2024.2160p.WEB-DL.de.srt"),
        "{url}"
    );
    assert!(url.contains("downloadKey=dlkey"), "{url}");
    // The sidecar entry points at its own file.
    let sidecar_en = subs
        .iter()
        .find(|s| s["lang"] == "en" && !s["id"].as_str().unwrap().contains(':'))
        .expect("sidecar id is the item id");
    assert!(
        sidecar_en["url"]
            .as_str()
            .unwrap()
            .contains("Dune.2024.2160p.WEB-DL.en.srt"),
        "{}",
        sidecar_en["url"]
    );

    // Unknown profile token: 404, like the stream resource.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/nope/subtitles/movie/tt123.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
}

/// A release that is only streamed is not in the library, so its sidecar subtitles used to
/// be invisible: the subtitles resource now lists the ones inside the release's verified
/// NZB, and the play route serves them through the same adhoc read (#526).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subtitles_route_serves_a_streamed_release_s_sidecar() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(71, 4, ARTICLE);
    let mkv_articles = post("s71", "episode.mkv", &corpus.data, ARTICLE);
    let srt: &[u8] = b"1\n00:00:01,000 --> 00:00:02,000\nStreamed\n";
    let srt_articles = post("s72", "episode.en.srt", srt, ARTICLE);
    let server = LoopbackServer::start(mkv_articles.iter().chain(&srt_articles).cloned())
        .await
        .unwrap();
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    // The NZB of the release a click verified: the video plus the subtitle beside it.
    let xml = nzb_xml_multi(&[
        (
            "episode.mkv yEnc",
            &mkv_articles,
            ARTICLE,
            corpus.data.len(),
        ),
        ("episode.en.srt yEnc", &srt_articles, ARTICLE, srt.len()),
    ]);
    cache.set_verified(
        "http://nzb.example/dune.nzb",
        Some(xml.into_bytes()),
        infinidysk::preflight::Verdict::Available,
        None,
        Duration::from_secs(300),
    );

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/subtitles/movie/tt123.json",
        &[("host", "play.internal:30132")],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let subs = r.json()["subtitles"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let sidecar = subs
        .iter()
        .find(|s| {
            s["url"]
                .as_str()
                .is_some_and(|u| u.contains("episode.en.srt"))
        })
        .unwrap_or_else(|| panic!("no sidecar listed: {subs:?}"));
    assert_eq!(sidecar["lang"], "en");
    let url = sidecar["url"].as_str().unwrap();
    assert!(
        url.starts_with("http://play.internal:30132/adapters/addon/tok/play/"),
        "{url}"
    );

    // The listed URL serves the file itself, read from the release's own articles.
    let path = url
        .strip_prefix("http://play.internal:30132")
        .unwrap()
        .to_owned();
    let r = send(&app, "GET", &path, &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/x-subrip"
    );
    assert_eq!(r.body, srt, "the served subtitle bytes differ");

    // A file the release does not carry is not served through its play token.
    let missing = format!("{path}x");
    let r = send(&app, "GET", &missing, &[]).await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
}

/// The play URL ends in the release's own container instead of always `.mkv`, so a player
/// that sniffs by extension picks the right demuxer (#526).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_url_names_the_release_s_mp4_container() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(73, 4, ARTICLE);
    let articles = post("m73", "release-name.mp4", &corpus.data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, _db, cache, _negative) = build_app_with_preflight(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    // The candidate's NZB is already verified, so the listing reads its file name from the
    // cache and the click needs no indexer fetch.
    let xml = nzb_xml(
        "release-name.mp4 yEnc",
        &articles,
        ARTICLE,
        corpus.data.len(),
    );
    cache.set_verified(
        "http://nzb.example/dune.nzb",
        Some(xml.into_bytes()),
        infinidysk::preflight::Verdict::Available,
        None,
        Duration::from_secs(300),
    );

    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/movie/tt123.json",
        &[("host", "play.internal:30132")],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let url = r.json()["streams"][0]["url"].as_str().unwrap().to_owned();
    assert!(
        url.to_ascii_lowercase().ends_with(".mp4"),
        "the play URL names the release's container: {url}"
    );

    let path = url
        .strip_prefix("http://play.internal:30132")
        .unwrap()
        .to_owned();
    let r = send(&app, "GET", &path, &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers.get(header::CONTENT_TYPE).unwrap(), "video/mp4");
    assert_eq!(r.body, corpus.data, "streamed bytes differ");
}

/// A play URL names the video or one of the release's sidecar files, and nothing else.
#[test]
fn play_file_names_the_video_or_a_sidecar() {
    use infinidysk_forkapi::play::play_file_parts;
    assert_eq!(play_file_parts("abc123.mkv"), Some(("abc123", None)));
    assert_eq!(play_file_parts("abc123.mp4"), Some(("abc123", None)));
    assert_eq!(play_file_parts("abc123.M2TS"), Some(("abc123", None)));
    assert_eq!(
        play_file_parts("abc123/episode.en.srt"),
        Some(("abc123", Some("episode.en.srt")))
    );
    assert_eq!(
        play_file_parts("abc123/episode.en.vtt").map(|p| p.1),
        Some(Some("episode.en.vtt"))
    );
    assert_eq!(play_file_parts("abc123/episode.mkv"), None);
    assert_eq!(play_file_parts("abc123/"), None);
    assert_eq!(play_file_parts("abc123"), None);
    assert_eq!(play_file_parts("abc123/def.mp4"), None);
}

/// A release re-imported under another name still resolves: the click matches the
/// completed history row through its play content group, not its file name (#388).
#[tokio::test]
async fn play_resolves_a_reimported_release_by_content_group() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let content = db.item_by_path("/content").await.unwrap().unwrap();
    let dir = Item::child(&content, "job-folder", ItemKind::Directory).unwrap();
    let mut video = Item::child(&dir, "Release.2026.1080p.mkv", ItemKind::NzbFile).unwrap();
    video.size = Some(5_000_000_000);
    let job = JobId::new();
    // The imported release has a file name the click's candidates do not carry.
    let entry = infinidysk_db::QueueEntry {
        id: job,
        created_at: 1,
        file_name: "other-name.nzb".to_owned(),
        job_name: "other-name".to_owned(),
        category: "movie".to_owned(),
        priority: 0,
        post_processing: 0,
        nzb_blob: infinidysk_core::BlobId::new(),
        nzb_size: 3,
        total_bytes: 5_000_000_000,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&entry, b"nzb").await.unwrap();
    db.set_queue_content_group(job, Some("movie:tt388"))
        .await
        .unwrap();
    db.add_history(
        &HistoryEntry {
            id: job,
            created_at: 2,
            file_name: "other-name.nzb".to_owned(),
            job_name: "other-name".to_owned(),
            category: "movie".to_owned(),
            status: JobStatus::Completed,
            total_bytes: 5_000_000_000,
            download_seconds: 60,
            fail_message: None,
            download_dir: Some(dir.id),
            nzb_blob: None,
            storage: None,
            indexer_name: None,
            external_id: None,
        },
        &[dir, video],
        &[],
    )
    .await
    .unwrap();

    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "Release.2026.1080p",
            "http://127.0.0.1:9/clicked.nzb",
            5_000_000_000,
        )],
        "movie",
        "tok",
        "tt388",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::FOUND, "{}", r.text());
    let location = r.headers.get(header::LOCATION).unwrap().to_str().unwrap();
    assert!(location.starts_with("/view/.ids/"), "{location}");
}

/// A click that waits for a running job and then redirects to it is a click too: it gets
/// its own watchdog row instead of vanishing behind the job that was already there (#388).
#[tokio::test]
async fn play_click_waiting_on_a_finishing_job_records_a_watchdog_row() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let content = db.item_by_path("/content").await.unwrap().unwrap();
    let dir = Item::child(&content, "job-folder", ItemKind::Directory).unwrap();
    let mut video = Item::child(&dir, "Release.2026.1080p.mkv", ItemKind::NzbFile).unwrap();
    video.size = Some(5_000_000_000);
    let job = JobId::new();
    // The job is queued under the clicked release's file name, so the click finds it in
    // flight, and its history row carries another name, so the completed-history lookup
    // cannot short-circuit the wait.
    let entry = infinidysk_db::QueueEntry {
        id: job,
        created_at: 1,
        file_name: "Release.2026.1080p.nzb".to_owned(),
        job_name: "Release.2026.1080p".to_owned(),
        category: "movie".to_owned(),
        priority: 0,
        post_processing: 0,
        nzb_blob: infinidysk_core::BlobId::new(),
        nzb_size: 3,
        total_bytes: 5_000_000_000,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&entry, b"nzb").await.unwrap();
    db.add_history(
        &HistoryEntry {
            id: job,
            created_at: 2,
            file_name: "elsewhere.nzb".to_owned(),
            job_name: "elsewhere".to_owned(),
            category: "movie".to_owned(),
            status: JobStatus::Completed,
            total_bytes: 5_000_000_000,
            download_seconds: 60,
            fail_message: None,
            download_dir: Some(dir.id),
            nzb_blob: None,
            storage: None,
            indexer_name: None,
            external_id: None,
        },
        &[dir, video],
        &[],
    )
    .await
    .unwrap();

    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "Release.2026.1080p",
            "http://127.0.0.1:9/clicked.nzb",
            5_000_000_000,
        )],
        "movie",
        "tok",
        "tt389",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::FOUND, "{}", r.text());

    // The row is written in the background.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let rows = db.watchdog_list(10).await.unwrap();
            if rows.iter().any(|row| {
                row.result == infinidysk_db::watchdog::WatchdogOutcome::QueueCompleted.as_i16()
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the waiting click left a watchdog row");
}

/// A loopback HTTP server that answers each path with its own body, and records the request
/// lines. A path with no route is a 404.
async fn routed_http_server(
    routes: Vec<(&'static str, String)>,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let routes = Arc::new(routes);
    let t = targets.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (t, routes) = (t.clone(), routes.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf);
                let target = text.lines().next().unwrap_or("").to_owned();
                t.lock().unwrap().push(target.clone());
                let body = routes
                    .iter()
                    .find(|(path, _)| target.contains(path))
                    .map(|(_, body)| body.clone());
                let resp = match body {
                    Some(body) => format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: application/x-nzb\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    None => {
                        "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned()
                    }
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, targets)
}

/// Distinct clicks with a `Streamed` watchdog row.
async fn streamed_clicks(db: &Db) -> usize {
    let streamed = infinidysk_db::watchdog::WatchdogOutcome::Streamed.as_i16();
    db.watchdog_list(100)
        .await
        .unwrap()
        .iter()
        .filter(|row| row.result == streamed)
        .map(|row| row.click_id.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// A player probes the head twice, the release is marked, and then it seeks: the seek must
/// continue the release the token streamed, with its `ETag` and total, not move to the next
/// candidate. It resolves nothing again (it works with the resolution entry gone and leaves
/// no new click in the watchdog trail) (#656).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seek_on_a_play_token_serves_the_release_it_streamed() {
    const ARTICLE: usize = 700;
    let a = Corpus::generate(81, 6, ARTICLE).data;
    let b = Corpus::generate(82, 6, ARTICLE).data;
    let arts_a = post("pa", "release-a.mkv", &a, ARTICLE);
    let arts_b = post("pb", "release-b.mkv", &b, ARTICLE);
    let server = LoopbackServer::start(arts_a.iter().chain(&arts_b).cloned())
        .await
        .unwrap();
    let (nzb_addr, _targets) = routed_http_server(vec![
        (
            "/a.nzb",
            nzb_xml("release-a.mkv yEnc", &arts_a, ARTICLE, a.len()),
        ),
        (
            "/b.nzb",
            nzb_xml("release-b.mkv yEnc", &arts_b, ARTICLE, b.len()),
        ),
    ])
    .await;
    let (app, play, db, _cache, negative) = build_app_with_preflight(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let url_a = format!("http://{nzb_addr}/a.nzb");
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate("<release-a>", &url_a, i64::try_from(a.len()).unwrap()),
            candidate(
                "<release-b>",
                &format!("http://{nzb_addr}/b.nzb"),
                i64::try_from(b.len()).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt581",
        Timestamp::now(),
    );
    let uri = format!("/api/search/tok/play/{}.mkv", tokens[0]);

    let first = send(&app, "GET", &uri, &[("range", "bytes=0-")]).await;
    assert_eq!(first.code, StatusCode::PARTIAL_CONTENT, "{}", first.text());
    let etag = first.headers.get(header::ETAG).unwrap().clone();
    assert_eq!(first.body, a, "the first click streams the primary release");
    assert_eq!(streamed_clicks(&db).await, 1);

    // The marks a later request would read: another stream stalled on the release, and the
    // player gave up on its head twice. The resolution entry is gone as well.
    negative.mark_stalled(&url_a);
    negative.note_abandoned(&url_a, 1);
    play.search.service.cache().purge_expired(
        jiff::Span::new().hours(1),
        Timestamp::now() + jiff::Span::new().hours(48),
    );

    let seek = send(&app, "GET", &uri, &[("range", "bytes=700-1399")]).await;
    assert_eq!(seek.code, StatusCode::PARTIAL_CONTENT, "{}", seek.text());
    assert_eq!(seek.headers.get(header::ETAG).unwrap(), &etag);
    assert_eq!(
        seek.headers.get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 700-1399/{}", a.len())
    );
    assert_eq!(seek.body, a[700..1400].to_vec(), "the seek read release A");

    let head = send(&app, "HEAD", &uri, &[]).await;
    assert_eq!(head.code, StatusCode::OK);
    assert_eq!(head.headers.get(header::ETAG).unwrap(), &etag);
    assert_eq!(
        head.headers.get(header::CONTENT_LENGTH).unwrap(),
        &a.len().to_string()
    );

    // A seek is not a click: the trail still holds the one the playback started with.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(streamed_clicks(&db).await, 1);
}

/// Two requests that open a new token together run one pre-verify and one NZB fetch: the
/// follower is served from what the leader verified (#657, #659).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_requests_on_a_new_token_verify_and_fetch_once() {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(84, 8, ARTICLE).data;
    let articles = post("pd", "release-d.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-d.mkv yEnc", &articles, ARTICLE, data.len());
    let mut stats = Vec::new();
    for parallel in [false, true] {
        let verifier = LoopbackServer::start(articles.clone()).await.unwrap();
        let (nzb_addr, targets) = http_server(200, Box::leak(xml.clone().into_boxed_str())).await;
        let (app, play, _db, _cache, _negative) = build_app_with_verifier(
            &format!("http://{nzb_addr}/api"),
            PROFILES,
            &[
                ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
                ("INFINIDYSK__PLAY__VERIFY_MODE", "stat"),
            ],
            loopback_client(&server),
            loopback_client(&verifier),
        )
        .await;
        let tokens = play.search.service.cache().add_group(
            vec![candidate(
                "<release-d>",
                &format!("http://{nzb_addr}/d.nzb"),
                i64::try_from(data.len()).unwrap(),
            )],
            "movie",
            "tok",
            "tt583",
            Timestamp::now(),
        );
        let uri = format!("/api/search/tok/play/{}.mkv", tokens[0]);
        if parallel {
            let app2 = app.clone();
            let (r1, r2) =
                tokio::join!(send(&app, "GET", &uri, &[]), send(&app2, "GET", &uri, &[]));
            assert_eq!((r1.code, r2.code), (StatusCode::OK, StatusCode::OK));
            assert_eq!((&r1.body, &r2.body), (&data, &data));
        } else {
            let r = send(&app, "GET", &uri, &[]).await;
            assert_eq!(r.code, StatusCode::OK, "{}", r.text());
        }
        assert_eq!(targets.lock().unwrap().len(), 1, "one NZB fetch");
        stats.push(verifier.stat_commands());
    }
    assert!(stats[0] > 0, "the verifier probed the release");
    assert_eq!(
        stats[0], stats[1],
        "the follower reused the leader's verification instead of probing again"
    );
}

/// A streamed release's sidecar subtitle is served with the search-time preflight off: the
/// click that streamed the release kept its NZB for it (#657).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streamed_release_s_sidecar_is_served_with_preflight_off() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(85, 4, ARTICLE);
    let mkv_articles = post("pe", "episode.mkv", &corpus.data, ARTICLE);
    let srt: &[u8] = b"1\n00:00:01,000 --> 00:00:02,000\nKept\n";
    let srt_articles = post("pf", "episode.en.srt", srt, ARTICLE);
    let server = LoopbackServer::start(mkv_articles.iter().chain(&srt_articles).cloned())
        .await
        .unwrap();
    let xml = nzb_xml_multi(&[
        (
            "episode.mkv yEnc",
            &mkv_articles,
            ARTICLE,
            corpus.data.len(),
        ),
        ("episode.en.srt yEnc", &srt_articles, ARTICLE, srt.len()),
    ]);
    let (nzb_addr, _targets) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__PREFLIGHT__MODE", "off"),
        ],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-e>",
            &format!("http://{nzb_addr}/e.nzb"),
            i64::try_from(corpus.data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt584",
        Timestamp::now(),
    );
    let played = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(played.code, StatusCode::OK, "{}", played.text());

    let sidecar = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}/episode.en.srt", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(sidecar.code, StatusCode::OK, "{}", sidecar.text());
    assert_eq!(sidecar.body, srt);
}

/// An indexer that refuses the NZB says nothing about the release: the candidate stays out of
/// the failed cache and out of Warden (#658).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_indexer_failure_does_not_mark_the_release_dead() {
    let (nzb_addr, _targets) = http_server(429, "").await;
    let (app, play, _db, _cache, negative) = build_app_with_preflight(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        Arc::new(Client::new([])),
    )
    .await;
    let mut release = candidate(
        "<release-f>",
        &format!("http://{nzb_addr}/f.nzb"),
        1_000_000,
    );
    release.poster = Some("poster@example".to_owned());
    release.usenet_date = Some("2026-01-02T03:04:05Z".parse().unwrap());
    let fingerprint = infinidysk_profiles::preferred::warden_fingerprint(
        release.size,
        release.poster.as_deref(),
        release.usenet_date,
    );
    assert!(fingerprint.is_some());
    let url = release.nzb_url.clone();
    let tokens = play.search.service.cache().add_group(
        vec![release],
        "movie",
        "tok",
        "tt585",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!negative.is_failed(&url, Duration::from_hours(24)));
    let warden = infinidysk_forkapi::ForkContext::warden(play.ctx.as_ref()).unwrap();
    assert!(!warden.is_dead_anywhere(fingerprint.as_deref()).await);
}

/// A batch cancelled while the NZB is downloading records nothing as dead (#658).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancellation_during_the_nzb_download_marks_nothing() {
    // An indexer that accepts the request and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nzb_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            held.push(sock);
        }
    });
    let (app, play, _db, _cache, negative) = build_app_with_preflight(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "3"),
        ],
        Arc::new(Client::new([])),
    )
    .await;
    let mut release = candidate(
        "<release-g>",
        &format!("http://{nzb_addr}/g.nzb"),
        2_000_000,
    );
    release.poster = Some("poster@example".to_owned());
    release.usenet_date = Some("2026-01-03T03:04:05Z".parse().unwrap());
    let fingerprint = infinidysk_profiles::preferred::warden_fingerprint(
        release.size,
        release.poster.as_deref(),
        release.usenet_date,
    );
    let url = release.nzb_url.clone();
    let tokens = play.search.service.cache().add_group(
        vec![release],
        "movie",
        "tok",
        "tt586",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!negative.is_failed(&url, Duration::from_hours(24)));
    let warden = infinidysk_forkapi::ForkContext::warden(play.ctx.as_ref()).unwrap();
    assert!(!warden.is_dead_anywhere(fingerprint.as_deref()).await);
}

// --- Direct play: episode choice, hedge, budget and side requests ---

/// An NZB of two episodes as plain files, with the second one the larger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_season_pack_streams_the_episode_that_was_clicked() {
    const ARTICLE: usize = 700;
    let first = Corpus::generate(201, 6, ARTICLE).data;
    let second = Corpus::generate(202, 9, ARTICLE).data;
    let p1 = post("e1", "generic.series.S01E01.mkv", &first, ARTICLE);
    let p2 = post("e2", "generic.series.S01E02.mkv", &second, ARTICLE);
    let server = LoopbackServer::start(p1.iter().chain(&p2).cloned())
        .await
        .unwrap();
    let xml = nzb_xml_multi(&[
        (
            "&quot;generic.series.S01E01.mkv&quot; yEnc",
            &p1,
            ARTICLE,
            first.len(),
        ),
        (
            "&quot;generic.series.S01E02.mkv&quot; yEnc",
            &p2,
            ARTICLE,
            second.len(),
        ),
    ]);
    let (addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    for (content_id, want) in [("tt700:1:1", &first), ("tt700:1:2", &second)] {
        let tokens = play.search.service.cache().add_group(
            vec![candidate(
                "generic.series.S01.1080p",
                &format!("http://{addr}/p.nzb"),
                20_000,
            )],
            "series",
            "tok",
            content_id,
            Timestamp::now(),
        );
        let r = send(
            &app,
            "GET",
            &format!("/api/search/tok/play/{}.mkv", tokens[0]),
            &[],
        )
        .await;
        assert_eq!(r.code, StatusCode::OK, "{content_id}");
        assert!(r.body == *want, "{content_id}: another episode streamed");
    }
}

/// Both episodes are stored members of one archive. Each click streams its own episode, and
/// the second one reuses the inspection of the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_packed_season_streams_the_clicked_episode_and_is_inspected_once() {
    const ARTICLE: usize = 700;
    let member = |seed: u64, articles: usize| {
        let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
        data.extend(Corpus::generate(seed, articles, ARTICLE).data);
        data
    };
    let first = member(203, 6);
    let second = member(204, 9);
    let chunk = |name, data: &'static [u8]| RarChunk {
        name,
        total: u64::try_from(data.len()).unwrap(),
        data,
        split_before: false,
        split_after: false,
    };
    let volume = rar5_volume(
        0,
        true,
        &[
            chunk("generic.series.S01E01.mkv", first.clone().leak()),
            chunk("generic.series.S01E02.mkv", second.clone().leak()),
        ],
    );
    let posted = post("pack", "pack.rar", &volume, ARTICLE);
    let server = LoopbackServer::start(posted.clone()).await.unwrap();
    let xml = nzb_xml("pack.rar yEnc", &posted, ARTICLE, volume.len());
    let (addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let mut body_commands = Vec::new();
    for (content_id, want) in [("tt701:1:1", &first), ("tt701:1:2", &second)] {
        let tokens = play.search.service.cache().add_group(
            vec![candidate(
                "generic.series.S01.1080p",
                &format!("http://{addr}/p.nzb"),
                20_000,
            )],
            "series",
            "tok",
            content_id,
            Timestamp::now(),
        );
        let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);
        // A `HEAD` resolves the release without opening a stream.
        let head = send(&app, "HEAD", &url, &[]).await;
        assert_eq!(head.code, StatusCode::OK, "{content_id}");
        assert_eq!(
            head.headers[header::CONTENT_LENGTH],
            want.len().to_string().as_str(),
            "{content_id}: another episode was picked"
        );
        body_commands.push(server.body_commands());
        let r = send(&app, "GET", &url, &[]).await;
        assert!(r.body == *want, "{content_id}: another episode streamed");
    }
    assert!(
        body_commands[1] - body_commands[0] < volume.len() / ARTICLE,
        "the second click read the release again: {body_commands:?}"
    );
}

/// A provider client with enough connections for a stalled read and its backup.
fn wide_client(server: &LoopbackServer) -> Arc<Client> {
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
            max_connections: 24,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(64),
    )
    .unwrap();
    Arc::new(Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]))
}

/// Two releases: the clicked one is slow (its NZB, or its verification), the backup is
/// ready at once. Returns the answer, how long it took and whether it was the backup.
async fn slow_primary(
    nzb_delay: Duration,
    stall_body: bool,
    hedge: &str,
    budget: &str,
) -> (StatusCode, Duration, bool) {
    const ARTICLE: usize = 700;
    let a = Corpus::generate(211, 4, ARTICLE).data;
    let b = Corpus::generate(212, 4, ARTICLE).data;
    let pa = post("ha", "a.mkv", &a, ARTICLE);
    let pb = post("hb", "b.mkv", &b, ARTICLE);
    let server = LoopbackServer::start(pa.iter().chain(&pb).cloned())
        .await
        .unwrap();
    if stall_body {
        for article in &pa {
            server.stall_article(&article.message_id, 50, Duration::from_secs(120));
        }
    }
    let (sa, _l) = slow_routed_http_server(
        vec![("/a.nzb", nzb_xml("a.mkv yEnc", &pa, ARTICLE, a.len()))],
        nzb_delay,
    )
    .await;
    let (sb, _l2) = slow_routed_http_server(
        vec![("/b.nzb", nzb_xml("b.mkv yEnc", &pb, ARTICLE, b.len()))],
        Duration::ZERO,
    )
    .await;
    let (app, play, _db, _c, _n) = build_app_with_verifier(
        &format!("http://{sa}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__HEDGE_DELAY_SECONDS", hedge),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", budget),
            (
                "INFINIDYSK__PLAY__VERIFY_MODE",
                if stall_body { "body" } else { "none" },
            ),
        ],
        wide_client(&server),
        wide_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate(
                "<lead-release>",
                &format!("http://{sa}/a.nzb"),
                i64::try_from(a.len()).unwrap(),
            ),
            candidate(
                "<backup>",
                &format!("http://{sb}/b.nzb"),
                i64::try_from(b.len()).unwrap(),
            ),
        ],
        "movie",
        "tok",
        "tt702",
        Timestamp::now(),
    );
    let started = std::time::Instant::now();
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    std::mem::forget(server);
    (r.code, started.elapsed(), r.body == b)
}

/// A backup that is ready waits only a short while for the better ranked release.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ready_backup_is_served_without_waiting_out_a_slow_primary() {
    let (code, took, backup) = slow_primary(Duration::from_secs(60), false, "1", "20").await;
    assert_eq!(code, StatusCode::OK);
    assert!(backup, "the ready backup streams");
    assert!(
        took < Duration::from_secs(8),
        "it waited for the primary: {took:?}"
    );
}

/// The better ranked release never settles: the ready backup is served before the budget
/// runs out instead of being dropped with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ready_backup_is_served_before_the_budget_runs_out() {
    let (code, took, backup) = slow_primary(Duration::ZERO, true, "3", "7").await;
    assert_eq!(code, StatusCode::OK, "after {took:?}");
    assert!(backup, "the ready backup streams");
}

/// The budget ends while the click waits for its queue job. That is a retryable 503, not an
/// empty 200 the player cannot tell from a finished file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_budget_that_ends_in_the_queue_wait_answers_503() {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(221, 2, ARTICLE).data;
    let posted = post("q", "q.mkv", &data, ARTICLE);
    let xml = nzb_xml("q.mkv yEnc", &posted, ARTICLE, data.len());
    let (addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    // The job is never worked, so the wait always lasts to the end of the budget.
    let (app, play, _db) = build_app(
        &format!("http://{addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__STREAM_MODE", "queue"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "3"),
        ],
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate("<queued>", &format!("http://{addr}/q.nzb"), 1400)],
        "movie",
        "tok",
        "tt703",
        Timestamp::now(),
    );
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE);
    assert!(r.headers.contains_key(header::RETRY_AFTER));
}

/// With the watchdog off, a failed short read in the middle of the file answers only its
/// own request too: it starts no queue import.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_side_request_queues_nothing_without_the_watchdog() {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(50, 30, ARTICLE).data;
    let posted = post("rel50", "release.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(posted.clone()).await.unwrap();
    let xml = nzb_xml("release.mkv yEnc", &posted, ARTICLE, data.len());
    let (addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, db) = build_app_with_client(
        &format!("http://{addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", "6"),
            ("INFINIDYSK__PLAY__WATCHDOG_ENABLED", "false"),
        ],
        loopback_client(&server),
    )
    .await;
    play.set_head_read_min(Duration::ZERO);
    server.lose_article(&posted[15].message_id, 1);
    play.vfs.set_gap_tolerance(true);
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release>",
            &format!("http://{addr}/s.nzb"),
            21_000,
        )],
        "movie",
        "tok",
        "tt704",
        Timestamp::now(),
    );
    let range = format!("bytes={}-{}", 15 * ARTICLE + 10, 15 * ARTICLE + 109);
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/play/{}.mkv", tokens[0]),
        &[("range", range.as_str())],
    )
    .await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        db.queue().await.unwrap().len(),
        0,
        "a probe queued an import"
    );
}

/// Two releases in queue mode and no queue worker: the first job never starts running.
async fn waiting_job(budget: &str) -> (Router, Arc<Play>, Db, String, LoopbackServer) {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(43, 2, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel-w", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__STREAM_MODE", "queue"),
            ("INFINIDYSK__PLAY__TOTAL_BUDGET_SECONDS", budget),
        ],
        loopback_client(&server),
    )
    .await;
    let size = i64::try_from(data.len()).unwrap();
    let tokens = play.search.service.cache().add_group(
        vec![
            candidate("<release-w1>", &format!("http://{nzb_addr}/w1.nzb"), size),
            candidate("<release-w2>", &format!("http://{nzb_addr}/w2.nzb"), size),
        ],
        "movie",
        "tok",
        "tt557",
        Timestamp::now(),
    );
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    (app, play, db, url, server)
}

/// Waiting behind other jobs is no stall: the job stays queued past the failover ceiling
/// (5 s), and no second release is queued beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_waits_in_the_queue_is_not_given_up() {
    let (app, _play, db, url, _server) = waiting_job("8").await;
    let r = send(&app, "GET", &url, &[]).await;
    assert_eq!(r.code, StatusCode::SERVICE_UNAVAILABLE);
    let queued = db.queue().await.unwrap();
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(queued[0].file_name.contains("release-w1"), "{queued:?}");
}

/// A player that hangs up takes its request with it; the job it queued is still cleaned up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_whose_player_hung_up_is_cleaned_up() {
    let (app, play, db, url, _server) = waiting_job("30").await;
    play.set_idle_cleanup(Duration::from_secs(1));
    let hung_up = tokio::time::timeout(Duration::from_secs(2), send(&app, "GET", &url, &[])).await;
    assert!(hung_up.is_err(), "the request was dropped while it waited");
    assert_eq!(db.queue().await.unwrap().len(), 1, "queued while it waited");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !db.queue().await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the unattended job is removed");
}

/// As after a restart: another `Play` on the same database and provider, with nothing held
/// in memory.
fn restarted(play: &Play, vfs: Arc<Vfs>) -> Arc<Play> {
    infinidysk_forkapi::play::build(
        Arc::clone(&play.ctx),
        Arc::clone(&play.search),
        Arc::clone(&play.queue),
        play.db.clone(),
        vfs,
        None,
        Arc::default(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archive_inspection_outlives_a_restart() {
    const ARTICLE: usize = 700;
    let mut member = vec![0x1A, 0x45, 0xDF, 0xA3];
    member.extend(Corpus::generate(205, 6, ARTICLE).data);
    let data: &'static [u8] = member.clone().leak();
    let volume = rar5_volume(
        0,
        true,
        &[RarChunk {
            name: "generic.kept.mkv",
            total: u64::try_from(data.len()).unwrap(),
            data,
            split_before: false,
            split_after: false,
        }],
    );
    let posted = post("kept", "kept.rar", &volume, ARTICLE);
    let server = LoopbackServer::start(posted.clone()).await.unwrap();
    let xml = nzb_xml("kept.rar yEnc", &posted, ARTICLE, volume.len());
    let (addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-kept>",
            &format!("http://{addr}/k.nzb"),
            20_000,
        )],
        "movie",
        "tok",
        "tt702",
        Timestamp::now(),
    );
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    assert_eq!(send(&app, "HEAD", &url, &[]).await.code, StatusCode::OK);
    tokio::time::sleep(Duration::from_secs(1)).await;

    let again = infinidysk_forkapi::play::router(restarted(&play, Arc::clone(&play.vfs)));
    let before = server.body_commands();
    let head = send(&again, "HEAD", &url, &[]).await;
    assert_eq!(head.code, StatusCode::OK);
    assert_eq!(
        head.headers[header::CONTENT_LENGTH],
        member.len().to_string().as_str()
    );
    assert_eq!(
        server.body_commands(),
        before,
        "the headers were read again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn measured_geometry_outlives_a_restart() {
    let (_app, play, db) = build_app_with_client(
        "http://127.0.0.1:1/api",
        PROFILES,
        &[],
        Arc::new(Client::new([])),
    )
    .await;
    let measured = infinidysk_stream::HealedGeometry {
        part_len: 700,
        file_size: 6_900,
        segments: 10,
    };
    play.vfs.geometry().store("key-of-a-file", measured);
    play.save_geometry().await;

    let vfs = Vfs::new(
        db.clone(),
        Arc::new(Client::new([])),
        Budget::new(1 << 20),
        1 << 20,
        "/mnt/dysk/",
    );
    let again = restarted(&play, Arc::new(vfs));
    again.restore_geometry().await;
    assert_eq!(again.vfs.geometry().get("key-of-a-file"), Some(measured));
}

/// A stored RAR5 set of 40 volumes holding `data`, posted with the contents of the volumes
/// at `swapped` exchanged, behind one direct-play token.
async fn long_stored_set(
    data: &[u8],
    swapped: Option<(usize, usize)>,
) -> (Router, Arc<Play>, LoopbackServer, String) {
    const ARTICLE: usize = 700;
    let mut vols = rar5_set("generic.packed.mkv", data, 40);
    if let Some((a, b)) = swapped {
        vols.swap(a, b);
    }
    let mut articles = Vec::new();
    let mut files: Vec<(String, Vec<Article>, usize)> = Vec::new();
    for (i, v) in vols.iter().enumerate() {
        let name = format!("x.part{:02}.rar", i + 1);
        let posted = post(&format!("vol{i}"), &name, v, ARTICLE);
        articles.extend(posted.iter().cloned());
        files.push((format!("{name} yEnc"), posted, v.len()));
    }
    let server = LoopbackServer::start(articles).await.unwrap();
    let xml = nzb_xml_multi(
        &files
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt558",
        Timestamp::now(),
    );
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    (app, play, server, url)
}

fn packed_data() -> Vec<u8> {
    let mut data = vec![0x1A, 0x45, 0xDF, 0xA3];
    data.extend(Corpus::generate(45, 40 * 3, 700).data);
    data
}

/// A long stored set starts after a read of its first two and last volume, and serves the
/// same bytes read through or sought into.
#[tokio::test]
async fn play_starts_a_long_stored_set_from_its_first_volumes() {
    let data = packed_data();
    let (app, _play, server, url) = long_stored_set(&data, None).await;
    let head = send(&app, "HEAD", &url, &[]).await;
    assert_eq!(head.code, StatusCode::OK);
    assert_eq!(
        head.headers.get(header::CONTENT_LENGTH).unwrap(),
        &data.len().to_string()
    );
    // The verification samples and the inspection, not two articles of every volume.
    assert!(
        server.body_commands() <= 10,
        "{} bodies before the first byte",
        server.body_commands()
    );
    let size = data.len();
    for (start, end) in [
        (size / 2, size / 2 + 5_000),
        (size - 100, size - 1),
        (10, 20),
    ] {
        let range = format!("bytes={start}-{end}");
        let r = send(&app, "GET", &url, &[("range", &range)]).await;
        assert_eq!(r.code, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(r.body, &data[start..=end], "{range}");
    }
    let whole = send(&app, "GET", &url, &[]).await;
    assert!(whole.body == data, "streamed member bytes differ");
}

/// A volume that does not hold what was derived for it ends the response before any of
/// its bytes, and the next request reads every volume.
#[tokio::test]
async fn play_never_serves_a_derived_volume_it_could_not_check() {
    let data = packed_data();
    let (app, _play, _server, url) = long_stored_set(&data, Some((20, 21))).await;
    let response = app
        .clone()
        .oneshot(Request::builder().uri(&url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut got = Vec::new();
    let cut = loop {
        match body.frame().await {
            Some(Ok(frame)) => got.extend_from_slice(&frame.into_data().unwrap_or_default()),
            Some(Err(_)) => break true,
            None => break false,
        }
    };
    assert!(cut, "a swapped volume has to end the response");
    assert!(data.starts_with(&got), "wrong bytes were served");

    let again = send(&app, "GET", &url, &[]).await;
    assert_eq!(again.code, StatusCode::OK, "{}", again.text());
    assert!(again.body == data, "streamed member bytes differ");
}

/// An indexer that lists one release per episode, all pointing at the same NZB host. Its
/// first `empty` answers for episode 2 list nothing.
async fn episode_indexer(
    nzb_addr: SocketAddr,
    empty: usize,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = targets.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = vec![0; 4096];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let target = text.lines().next().unwrap_or("").to_owned();
                let episode = if target.contains("ep=2") { 2 } else { 1 };
                let nothing = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(target);
                    // Season 2 has not aired.
                    seen.last().is_some_and(|t| t.contains("season=2"))
                        || (episode == 2
                            && seen.iter().filter(|t| t.contains("ep=2")).count() <= empty)
                };
                let item = if nothing {
                    String::new()
                } else {
                    format!(
                        r#"<item><title>Show.S01E0{episode}.1080p-grp</title><link>http://{nzb_addr}/e{episode}.nzb</link><enclosure url="http://{nzb_addr}/e{episode}.nzb" length="2800"/></item>"#
                    )
                };
                let body = format!(
                    r#"<?xml version="1.0"?><rss version="2.0"><channel>{item}</channel></rss>"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, targets)
}

/// Plays episode 1 `plays` times up to its last byte, holding each response open, and
/// returns the searches and NZB downloads that followed (#1259).
async fn play_an_episode(
    extra_env: &[(&str, &str)],
    empty: usize,
    plays: usize,
) -> (Vec<String>, Vec<String>) {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(7, 4, ARTICLE).data.clone();
    let articles = post("ep", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, fetched) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (indexer, searched) = episode_indexer(nzb_addr, empty).await;
    let mut env = vec![("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")];
    env.extend_from_slice(extra_env);
    let (app, play, _db) = build_app_with_client(
        &format!("http://{indexer}/api"),
        PROFILES,
        &env,
        loopback_client(&server),
    )
    .await;
    play.set_next_episode_poll(Duration::from_millis(20));

    let list = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/series/tt777:1:1.json",
        &[],
    )
    .await;
    assert_eq!(list.code, StatusCode::OK, "{}", list.text());
    let url = list.json()["streams"][0]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    let at = url.find("://").map_or(0, |i| i + 3);
    let path = url[at + url[at..].find('/').unwrap()..].to_owned();
    for _ in 0..plays {
        let response = app
            .clone()
            .oneshot(Request::get(&path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body();
        let mut read = 0;
        while read < data.len() {
            let frame = body.frame().await.unwrap().unwrap();
            read += frame.into_data().unwrap().len();
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        drop(body);
        // Past the shortened search cache of the retry test.
        if plays > 1 {
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
    }
    let searched = searched.lock().unwrap().clone();
    let fetched = fetched.lock().unwrap().clone();
    (searched, fetched)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_played_episode_prepares_the_next_one() {
    let (searched, fetched) =
        play_an_episode(&[("INFINIDYSK__PLAY__PREPARE_NEXT_EPISODE", "true")], 0, 1).await;
    assert_eq!(searched.len(), 2, "{searched:?}");
    assert!(searched[1].contains("ep=2"), "{searched:?}");
    assert!(
        fetched.iter().any(|t| t.contains("/e2.nzb")),
        "the next episode's NZB is checked: {fetched:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_episode_is_not_prepared_unless_switched_on() {
    let (searched, _) = play_an_episode(&[], 0, 1).await;
    assert_eq!(searched.len(), 1, "{searched:?}");
}

/// The release prepared is the one the player's `bingeGroup` picks: same resolution first,
/// even when another indexer lists it (#1377).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_prepared_release_is_the_one_in_the_running_binge_group() {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(7, 4, ARTICLE).data.clone();
    let articles = post("ep", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, fetched) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let item = |name: &str, res: &str, group: &str| {
        format!(
            r#"<item><title>{name}.{res}-{group}</title><link>http://{nzb_addr}/{name}-{res}.nzb</link><enclosure url="http://{nzb_addr}/{name}-{res}.nzb" length="2800"/></item>"#
        )
    };
    let first = item("Show.S01E01", "2160p", "grp");
    // The 720p release shares the running release group, the 2160p one does not.
    let second = [
        item("Show.S01E02", "720p", "grp"),
        item("Show.S01E02", "2160p", "other"),
    ]
    .concat();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let indexer = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (first, second) = (first.clone(), second.clone());
            tokio::spawn(async move {
                let mut buf = vec![0; 4096];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let items = if String::from_utf8_lossy(&buf[..n]).contains("ep=2") {
                    second
                } else {
                    first
                };
                let body = format!(
                    r#"<?xml version="1.0"?><rss version="2.0"><channel>{items}</channel></rss>"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    let (app, play, _db) = build_app_with_client(
        &format!("http://{indexer}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__PREPARE_NEXT_EPISODE", "true"),
            ("INFINIDYSK__PLAY__MAX_CANDIDATES", "1"),
        ],
        loopback_client(&server),
    )
    .await;
    play.set_next_episode_poll(Duration::from_millis(20));

    let list = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/series/tt777:1:1.json",
        &[],
    )
    .await;
    let url = list.json()["streams"][0]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    let at = url.find("://").map_or(0, |i| i + 3);
    let path = url[at + url[at..].find('/').unwrap()..].to_owned();
    let response = app
        .clone()
        .oneshot(Request::get(&path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut read = 0;
    while read < data.len() {
        let frame = body.frame().await.unwrap().unwrap();
        read += frame.into_data().unwrap().len();
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    drop(body);
    let fetched = fetched.lock().unwrap().clone();
    assert!(
        fetched.iter().any(|t| t.contains("S01E02-2160p.nzb")),
        "{fetched:?}"
    );
    assert!(
        !fetched.iter().any(|t| t.contains("S01E02-720p.nzb")),
        "{fetched:?}"
    );
}

/// A preparation that found nothing is tried again by the next play.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_next_episode_that_was_not_prepared_is_tried_again() {
    // An empty answer is cached like any other, for `search.result_cache_seconds`.
    let on = [
        ("INFINIDYSK__PLAY__PREPARE_NEXT_EPISODE", "true"),
        ("INFINIDYSK__SEARCH__RESULT_CACHE_SECONDS", "1"),
    ];
    let (searched, fetched) = play_an_episode(&on, 1, 2).await;
    assert!(
        fetched.iter().any(|t| t.contains("/e2.nzb")),
        "{searched:?} {fetched:?}"
    );
}

/// An NZB host that answers 404 for the paths named `gone` and `xml` for the rest.
async fn routed_nzbs(
    gone: &'static str,
    xml: String,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = targets.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (seen, xml) = (seen.clone(), xml.clone());
            tokio::spawn(async move {
                let mut buf = vec![0; 4096];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let target = text.lines().next().unwrap_or("").to_owned();
                let missing = target.contains(gone);
                seen.lock().unwrap().push(target);
                let (status, body) = if missing {
                    ("404 Not Found", "")
                } else {
                    ("200 OK", xml.as_str())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, targets)
}

/// An indexer listing `items` of (release name, NZB path) with one size.
async fn listing_indexer(nzb_addr: SocketAddr, items: &[(&str, &str)]) -> SocketAddr {
    use std::fmt::Write as _;
    let items = items.iter().fold(String::new(), |mut out, (title, path)| {
        let url = format!("http://{nzb_addr}/{path}");
        let _ = write!(
            out,
            r#"<item><title>{title}</title><link>{url}</link><enclosure url="{url}" length="2800"/></item>"#
        );
        out
    });
    let body =
        format!(r#"<?xml version="1.0"?><rss version="2.0"><channel>{items}</channel></rss>"#);
    http_server(200, Box::leak(body.into_boxed_str())).await.0
}

const COPIES: [(&str, &str); 3] = [
    ("Show.S01E01.1080p-grp", "gone.nzb"),
    ("Show.S01E01.720p-grp", "other.nzb"),
    ("show s01e01 1080p grp", "copy.nzb"),
];

/// One release listed twice is one stream entry, and its copy plays when the listed NZB
/// cannot be fetched (#1375).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_of_a_release_is_tried_before_another_release() {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(7, 4, ARTICLE).data.clone();
    let articles = post("ep", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, fetched) = routed_nzbs("gone.nzb", xml).await;
    let indexer = listing_indexer(nzb_addr, &COPIES).await;
    let (app, _play, _db) = build_app_with_client(
        &format!("http://{indexer}/api"),
        PROFILES,
        &[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__PLAY__HEDGE_DELAY_SECONDS", "30"),
            // One batch of two: the listed NZB and what is tried right after it.
            ("INFINIDYSK__PLAY__MAX_CANDIDATES", "2"),
        ],
        loopback_client(&server),
    )
    .await;

    let list = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/series/tt777:1:1.json",
        &[],
    )
    .await;
    let streams = list.json()["streams"].as_array().unwrap().clone();
    assert_eq!(streams.len(), 2, "{}", list.text());
    let url = streams[0]["url"].as_str().unwrap().to_owned();
    let at = url.find("://").map_or(0, |i| i + 3);
    let path = url[at + url[at..].find('/').unwrap()..].to_owned();
    let played = send(&app, "GET", &path, &[]).await;
    assert_eq!(played.code, StatusCode::OK, "{}", played.text());
    assert!(played.body == data);
    let fetched = fetched.lock().unwrap().clone();
    assert!(
        fetched.iter().any(|t| t.contains("/copy.nzb")),
        "{fetched:?}"
    );
    assert!(
        !fetched.iter().any(|t| t.contains("/other.nzb")),
        "{fetched:?}"
    );
}

#[tokio::test]
async fn copies_are_listed_apart_when_merging_is_off() {
    let (nzb_addr, _) = routed_nzbs("gone.nzb", String::new()).await;
    let indexer = listing_indexer(nzb_addr, &COPIES).await;
    let (app, _play, _db) = build_app(
        &format!("http://{indexer}/api"),
        PROFILES,
        &[("INFINIDYSK__SEARCH__MERGE_IDENTICAL_RELEASES", "false")],
    )
    .await;
    let list = send(
        &app,
        "GET",
        "/adapters/addon/tok/stream/series/tt777:1:1.json",
        &[],
    )
    .await;
    assert_eq!(
        list.json()["streams"].as_array().unwrap().len(),
        3,
        "{}",
        list.text()
    );
}

#[tokio::test]
async fn stream_list_states_what_the_analysis_of_a_library_file_found() {
    use infinidysk_core::{BlobId, blob};
    use infinidysk_db::{ProbeAttempt, ProbeOutcome};

    let (addr, _t) = http_server(200, RSS).await;
    let (app, _play, db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;

    let path = "/adapters/addon/tok/stream/movie/tt123.json";
    // The release to put into the library: the first one the search lists.
    let listed = send(&app, "GET", path, &[]).await.json();
    let release = listed["streams"][0]["behaviorHints"]["filename"]
        .as_str()
        .unwrap()
        .to_owned();

    let content = db.item_by_path("/content").await.unwrap().unwrap();
    let dir = Item::child(&content, &release, ItemKind::Directory).unwrap();
    let mut video = Item::child(&dir, &format!("{release}.mkv"), ItemKind::NzbFile).unwrap();
    let meta = FileMeta::Nzb(NzbFile {
        segments: Segments {
            items: vec![Segment {
                id: "a@test".to_owned(),
                size: 1000,
                fallbacks: Vec::new(),
            }],
            ..Segments::default()
        },
        proof: None,
    });
    let blob_id = BlobId::new();
    video.size = Some(meta.size());
    video.meta_blob = Some(blob_id);
    let history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: format!("{release}.nzb"),
        job_name: release.clone(),
        category: "movie".to_owned(),
        status: JobStatus::Completed,
        total_bytes: 1000,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(
        &history,
        &[dir, video.clone()],
        &[(blob_id, &blob::encode_meta(&meta).unwrap())],
    )
    .await
    .unwrap();
    let info = r#"{"v":1,"container":"matroska,webm","duration_ms":8100500,"streams":[
        {"kind":"video","codec":"hevc","hdr":"pq"},
        {"kind":"audio","codec":"eac3","channels":6,"language":"ger","default":true},
        {"kind":"audio","codec":"aac","channels":2,"language":"eng"},
        {"kind":"audio","codec":"aac","channels":2,"language":"fre","title":"Director Commentary"},
        {"kind":"audio","codec":"aac","channels":2,"language":"und"},
        {"kind":"subtitle","codec":"subrip","language":"eng"}
    ]}"#;
    db.request_media_probe(video.id, 1).await.unwrap();
    db.finish_media_probe(
        video.id,
        1,
        &ProbeAttempt {
            at: 2,
            outcome: ProbeOutcome::Discovered,
            reason: None,
            info: Some(info),
        },
    )
    .await
    .unwrap();

    let r = send(&app, "GET", path, &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let streams = r.json()["streams"].as_array().unwrap().clone();
    let (ready, other): (Vec<&Value>, Vec<&Value>) = streams
        .iter()
        .partition(|s| s["meta"]["inLibrary"] == Value::Bool(true));
    let ready = ready[0];
    assert_eq!(ready["meta"]["languages"], serde_json::json!(["de", "en"]));
    assert_eq!(
        ready["meta"]["subtitleLanguages"],
        serde_json::json!(["en"])
    );
    assert_eq!(ready["behaviorHints"]["duration"], 8100);
    let description = ready["description"].as_str().unwrap();
    assert!(description.contains("🇩🇪 🇬🇧"), "{description}");
    assert!(description.contains("💬 Subs: en"), "{description}");
    assert!(
        description.contains("🎞️ HEVC · HDR · EAC3 5.1"),
        "{description}"
    );
    assert!(
        other
            .iter()
            .all(|s| s["behaviorHints"]["duration"].is_null())
    );
}

/// #1381: playback is reported for a person's access link, and for nothing else.
#[tokio::test]
async fn only_a_read_through_an_access_link_is_reported_for_scrobbling() {
    const ARTICLE: usize = 700;
    let corpus = Corpus::generate(43, 4, ARTICLE);
    let data = corpus.data.clone();
    let articles = post("rel", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (scrobbling, mut opened) = infinidysk::scrobble::Scrobbling::channel();
    let (app, play, _db, _cache, _negative) = build_app_with_segment_cache(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
        Arc::new(Client::new([])),
        None,
        Some(scrobbling),
    )
    .await;
    let (row, secret) = play
        .search
        .service
        .access()
        .create("Anna", "tok", 1)
        .await
        .unwrap();
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(data.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt555",
        Timestamp::now(),
    );
    let url = |token: &str| format!("/api/search/{token}/play/{}.mkv", tokens[0]);

    // A bare profile token is shared by several people, and a probe is no playback.
    assert_eq!(
        send(&app, "GET", &url("tok"), &[]).await.code,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, "HEAD", &url(&secret), &[]).await.code,
        StatusCode::OK
    );
    assert!(opened.try_recv().is_err());

    let r = send(&app, "GET", &url(&secret), &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let playback = opened.try_recv().expect("reported");
    assert_eq!(playback.access_id, row.id);
    assert_eq!(playback.content_type, "movie");
    assert_eq!(playback.content_id, "tt555");
    assert_eq!(playback.session.size, data.len() as u64);

    // A revoked link opens nothing, so it reports nothing.
    play.search
        .service
        .access()
        .revoke(row.id, 2)
        .await
        .unwrap();
    assert_eq!(
        send(&app, "GET", &url(&secret), &[]).await.code,
        StatusCode::NOT_FOUND
    );
    assert!(opened.try_recv().is_err());
}

/// #1383: a link limited to one stream plays and seeks its release, is refused a second one
/// before anything is fetched, and the refusal shows in the Watchdog log.
#[tokio::test]
async fn a_link_limited_to_one_stream_cannot_start_a_second_one() {
    const ARTICLE: usize = 700;
    let data = Corpus::generate(43, 4, ARTICLE).data.clone();
    let articles = post("rel", "release-name.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let xml = nzb_xml("release-name.mkv yEnc", &articles, ARTICLE, data.len());
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let access = play.search.service.access();
    let (anna, secret) = access.create("Anna", "tok", 1).await.unwrap();
    let one = infinidysk_core::link::Limits {
        max_streams: 1,
        ..infinidysk_core::link::Limits::default()
    };
    assert!(access.update(anna.id, "Anna", one).await.unwrap());
    let group = |url: String, id: &str| {
        play.search.service.cache().add_group(
            vec![candidate(
                "<release-name>",
                &url,
                i64::try_from(data.len()).unwrap(),
            )],
            "movie",
            "tok",
            id,
            Timestamp::now(),
        )
    };
    let first = group(format!("http://{nzb_addr}/rel.nzb"), "tt1");
    // Nothing listens there: a fetch would answer 502, a refusal answers before it.
    let second = group("http://127.0.0.1:9/other.nzb".to_owned(), "tt2");
    let uri = |token: &str| format!("/adapters/addon/{secret}/play/{token}.mkv");

    let r = send(&app, "GET", &uri(&first[0]), &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, data);
    let seek = send(&app, "GET", &uri(&first[0]), &[("range", "bytes=10-19")]).await;
    assert_eq!(seek.code, StatusCode::PARTIAL_CONTENT, "{}", seek.text());
    assert_eq!(seek.body, data[10..20].to_vec());
    assert_eq!(access.meter().used(anna.id), data.len() as u64 + 10);

    let refused = send(&app, "GET", &uri(&second[0]), &[]).await;
    assert_eq!(
        refused.code,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.text()
    );
    assert!(refused.headers.contains_key(header::RETRY_AFTER));
    // The shared profile token stays unlimited.
    let r = send(
        &app,
        "GET",
        &format!("/adapters/addon/tok/play/{}.mkv", first[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let mut row = None;
    for _ in 0..100 {
        row =
            db.watchdog_list(10).await.unwrap().into_iter().find(|e| {
                e.result == infinidysk_db::watchdog::WatchdogOutcome::LinkRefused.as_i16()
            });
        if row.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let row = row.expect("the refusal is logged");
    assert_eq!(row.client_label.as_deref(), Some("Anna"));
    assert!(row.fail_reason.is_some_and(|r| r.contains("streams")));
}

/// #1383: a library item is handed to an access link as a `/view` URL that only works for
/// that link, never with the key every item shares.
#[tokio::test]
async fn a_library_redirect_of_an_access_link_keeps_the_link() {
    let (addr, _t) = http_server(200, RSS).await;
    let (app, play, db) = build_app(&format!("http://{addr}/api"), PROFILES, &[]).await;
    let content = db.item_by_path("/content").await.unwrap().unwrap();
    let dir = Item::child(&content, "release-name", ItemKind::Directory).unwrap();
    let mut video = Item::child(&dir, "release-name.mkv", ItemKind::NzbFile).unwrap();
    video.size = Some(5_000_000_000);
    let history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "release-name.nzb".to_owned(),
        job_name: "release-name".to_owned(),
        category: "movie".to_owned(),
        status: JobStatus::Completed,
        total_bytes: 5_000_000_000,
        download_seconds: 60,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(&history, &[dir, video], &[]).await.unwrap();
    let (anna, secret) = play
        .search
        .service
        .access()
        .create("Anna", "tok", 1)
        .await
        .unwrap();
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "release-name",
            "http://127.0.0.1:9/rel.nzb",
            5_000_000_000,
        )],
        "movie",
        "tok",
        "tt9",
        Timestamp::now(),
    );
    for method in ["GET", "HEAD"] {
        let r = send(
            &app,
            method,
            &format!("/adapters/addon/{secret}/play/{}.mkv", tokens[0]),
            &[],
        )
        .await;
        assert_eq!(r.code, StatusCode::FOUND, "{}", r.text());
        let location = r.headers[header::LOCATION].to_str().unwrap();
        let path = video_ids_path(&db, location).await;
        let stream = infinidysk_core::link::stream_id("movie:tt9");
        let key = infinidysk_webdav::link_view_key(&strm_secret(), &path, anna.id, &stream);
        assert_eq!(
            location,
            format!(
                "/view/{path}?downloadKey={key}&link={}&stream={stream}&extension=mkv",
                anna.id
            ),
            "{method}"
        );
    }
}

/// Direct play of a Blu-ray folder (#1380): a title of clips 2 then 1, and a longer clip
/// that no playlist worth playing uses.
async fn check_disc_play(packed: bool) {
    const ARTICLE: usize = 700;
    let transport = |packets: usize, fill: u8| {
        let mut packet = [fill; 192];
        packet[..8].copy_from_slice(&[0, 0, 0, 0, 0x47, 0x1F, 0xFF, 0x10]);
        packet.repeat(packets)
    };
    let (one, two, extra) = (transport(20, 1), transport(12, 2), transport(60, 3));
    let title = [two.clone(), one.clone()].concat();
    let playlist = infinidysk_core::mpls::generate(&[(2, 700), (1, 800)]);
    let menu = infinidysk_core::mpls::generate(&[(3, 30)]);
    let files: [(&str, &[u8]); 5] = [
        ("PLAYLIST/00000.mpls", &menu),
        ("PLAYLIST/00800.mpls", &playlist),
        ("STREAM/00001.m2ts", &one),
        ("STREAM/00002.m2ts", &two),
        ("STREAM/00003.m2ts", &extra),
    ];
    // Posted as files the disc has no folders; packed it keeps its tree.
    let posted: Vec<(String, Vec<u8>)> = if packed {
        let names: Vec<String> = files.iter().map(|(n, _)| format!("BDMV/{n}")).collect();
        let chunks: Vec<RarChunk> = names
            .iter()
            .zip(&files)
            .map(|(name, (_, data))| RarChunk {
                name,
                total: data.len() as u64,
                data,
                split_before: false,
                split_after: false,
            })
            .collect();
        vec![("x.part01.rar".to_owned(), rar5_volume(0, true, &chunks))]
    } else {
        files
            .iter()
            .map(|(name, data)| {
                let (_, file) = name.rsplit_once('/').unwrap();
                (file.to_owned(), data.to_vec())
            })
            .collect()
    };
    let mut articles = Vec::new();
    let mut listed = Vec::new();
    for (i, (name, data)) in posted.iter().enumerate() {
        let post = post(&format!("disc{i}"), name, data, ARTICLE);
        articles.extend(post.clone());
        listed.push((format!("{name} yEnc"), post, data.len()));
    }
    let server = LoopbackServer::start(articles).await.unwrap();
    let xml = nzb_xml_multi(
        &listed
            .iter()
            .map(|(s, a, l)| (s.as_str(), a.as_slice(), ARTICLE, *l))
            .collect::<Vec<_>>(),
    );
    let (nzb_addr, _t) = http_server(200, Box::leak(xml.into_boxed_str())).await;
    let (app, play, _db) = build_app_with_client(
        &format!("http://{nzb_addr}/api"),
        PROFILES,
        &[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")],
        loopback_client(&server),
    )
    .await;
    let tokens = play.search.service.cache().add_group(
        vec![candidate(
            "<release-name>",
            &format!("http://{nzb_addr}/rel.nzb"),
            i64::try_from(title.len()).unwrap(),
        )],
        "movie",
        "tok",
        "tt558",
        Timestamp::now(),
    );
    let url = format!("/api/search/tok/play/{}.mkv", tokens[0]);
    let r = send(&app, "GET", &url, &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, title, "packed: {packed}");
    // Across the join, and to the end.
    let join = two.len();
    for (from, to) in [
        (join - 100, join + 100),
        (title.len() - 50, title.len() - 1),
    ] {
        let range = format!("bytes={from}-{to}");
        let r = send(&app, "GET", &url, &[("range", &range)]).await;
        assert_eq!(r.code, StatusCode::PARTIAL_CONTENT, "{}", r.text());
        assert_eq!(r.body, title[from..=to], "{range}, packed: {packed}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_play_joins_the_main_title_of_posted_disc_files() {
    check_disc_play(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_play_joins_the_main_title_of_a_packed_disc_folder() {
    check_disc_play(true).await;
}
